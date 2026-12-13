//! Opt-in console capability. Both ends validate the same narrow request.
#[cfg(feature = "background")]
mod jobs;
use anyhow::{Result, ensure};
#[cfg(all(unix, feature = "background"))]
pub use jobs::Detached;
#[cfg(feature = "background")]
pub use jobs::Terminals;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub const TOOL: &str = "background_terminal";

#[test]
fn reject_extra_fields_and_multiline_input() {
    assert!(Action::parse(&json!({"action":"list","command":"pwd"})).is_err());
    assert!(Action::parse(&json!({"action":"send","job":1,"line":"one\ntwo"})).is_err());
}
pub const ENV: &str = "I_CONSOLE_BACKGROUND_TERMINAL";

pub fn enabled() -> bool {
    std::env::var(ENV).as_deref() == Ok("1")
        && std::env::var_os("I_CONSOLE_SHARED_TASK").is_none()
        && std::env::var_os("I_APPROVAL_TOKEN").is_some()
}

pub fn schema() -> Value {
    json!({"type":"function","function":{"name":TOOL,
        "description":"Local unsandboxed PTYs. Start with command, list, tail or stop by job, send one line by job. Use wait by job for exit status and log instead of polling. Only model-created jobs. Do not send secrets.",
        "parameters":{"type":"object","properties":{
            "action":{"type":"string","enum":["start","list","tail","send","wait","stop"]},
            "command":{"type":"string"},"job":{"type":"integer","minimum":1},"line":{"type":"string"}
        },"required":["action"],"additionalProperties":false}}})
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Action {
    Start { command: String },
    List {},
    Tail { job: u64 },
    Wait { job: u64 },
    Send { job: u64, line: String },
    Stop { job: u64 },
}

impl Action {
    pub fn parse(args: &Value) -> Result<Self> {
        let action: Self = serde_json::from_value(args.clone())?;
        if let Self::Start { command } = &action {
            ensure!(
                !command.trim().is_empty() && command.trim() == command,
                "expected a nonempty trimmed command"
            );
        }
        if let Self::Start { command: text } | Self::Send { line: text, .. } = &action {
            ensure!(
                text.len() <= 4096 && !text.chars().any(char::is_control),
                "expected a single line up to 4096 bytes"
            );
        }
        Ok(action)
    }

    pub fn shell_input(&self) -> Option<&str> {
        match self {
            Self::Start { command } => Some(command),
            Self::Send { line, .. } => Some(line),
            _ => None,
        }
    }
}
