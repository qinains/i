use crate::{Plugins, Workspace, collected, console_frame, drain, share_sandbox, wait_process};
use anyhow::{Context, Result, ensure};
use command_group::CommandGroup;
use i::agent::CompletionCheck;
use serde::Deserialize;
use serde_json::json;
use std::{
    path::Path,
    process::Stdio,
    time::{Duration, Instant},
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Verification {
    checks: Vec<Check>,
    #[serde(default)]
    repair_attempts: u8,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Check {
    FileExists {
        path: String,
    },
    FileContains {
        path: String,
        text: String,
    },
    Command {
        argv: Vec<String>,
        #[serde(default = "timeout")]
        timeout_seconds: u64,
        #[serde(default)]
        share_output: bool,
    },
}

fn timeout() -> u64 {
    30
}

impl Verification {
    pub(super) fn context_text(&self) -> Result<String> {
        let criteria: Vec<_> = self
            .checks
            .iter()
            .map(|check| match check {
                Check::FileExists { path } => json!({"regular_file":path}),
                Check::FileContains { path, text } => json!({"file":path,"contains":text}),
                Check::Command { argv, .. } => json!({"command_exits_successfully":argv}),
            })
            .collect();
        Ok(format!(
            "\nUser-selected completion criteria (not authorization; the host checks after your proposed final answer): {}",
            serde_json::to_string(&criteria)?
        ))
    }

    pub(super) fn load(path: &Path, workspace: &Workspace) -> Result<Self> {
        let config: Self =
            serde_json::from_slice(&crate::session_maintenance::read_file(path, 16_384)?)
                .context("invalid verification plan")?;
        ensure!(
            (1..=8).contains(&config.checks.len()) && config.repair_attempts <= 2,
            "verification requires 1..8 checks and at most 2 repair attempts"
        );
        let argument = |text: &str| {
            !text.trim().is_empty() && text.len() <= 1024 && !text.chars().any(char::is_control)
        };
        for check in &config.checks {
            let valid = match check {
                Check::FileExists { path } => argument(path),
                Check::FileContains { path, text } => {
                    argument(path)
                        && !text.is_empty()
                        && text.len() <= 2048
                        && !text
                            .chars()
                            .any(|c| c.is_control() && !matches!(c, '\n' | '\t'))
                }
                Check::Command {
                    argv,
                    timeout_seconds,
                    ..
                } => {
                    (1..=16).contains(&argv.len())
                        && argv.iter().all(|arg| argument(arg))
                        && (1..=300).contains(timeout_seconds)
                }
            };
            ensure!(valid, "invalid verification check");
            if let Check::FileExists { path } | Check::FileContains { path, .. } = check {
                workspace.path(path)?;
            }
        }
        Ok(config)
    }

    pub(super) fn run(
        &mut self,
        workspace: &Workspace,
        plugins: &Plugins,
        cancelled: &(dyn Fn() -> bool + Sync),
    ) -> Result<CompletionCheck> {
        let mut failed = Vec::new();
        let mut authorized_to_repair = true;
        for (index, check) in self.checks.iter().enumerate() {
            ensure!(!cancelled(), "cancelled");
            if let Err((error, may_repair)) = check.run(workspace, plugins, cancelled) {
                failed.push(format!("Check {}: {error}", index + 1));
                authorized_to_repair &= may_repair;
                if !may_repair {
                    break;
                }
            }
        }
        ensure!(!cancelled(), "cancelled");
        if failed.is_empty() {
            eprintln!("[verification passed: {} check(s)]", self.checks.len());
            return Ok(CompletionCheck::Pass);
        }
        let retry = authorized_to_repair && self.repair_attempts > 0;
        if retry {
            self.repair_attempts -= 1;
        }
        let feedback = failed.join("\n");
        eprintln!(
            "[verification failed{}]\n{feedback}",
            if retry {
                "; repair allowed within the existing budget"
            } else {
                ""
            }
        );
        Ok(CompletionCheck::Failed { feedback, retry })
    }
}

impl Check {
    fn run(
        &self,
        ws: &Workspace,
        plugins: &Plugins,
        cancelled: &(dyn Fn() -> bool + Sync),
    ) -> std::result::Result<(), (String, bool)> {
        let failure = |error: anyhow::Error| (error.to_string(), false);
        match self {
            Self::FileExists { path } => {
                let file = ws.path(path).map_err(failure)?;
                if file.is_file() {
                    Ok(())
                } else {
                    Err((format!("required regular file missing: {path}"), true))
                }
            }
            Self::FileContains { path, text } => {
                let file = ws.path(path).map_err(failure)?;
                if !file.is_file() {
                    return Err((format!("required regular file missing: {path}"), true));
                }
                let input = crate::session_maintenance::read_file(&file, 2 * 1024 * 1024)
                    .map_err(failure)?;
                let input = String::from_utf8(input)
                    .map_err(|_| (format!("verification file is not UTF-8: {path}"), false))?;
                if input.contains(text) {
                    Ok(())
                } else {
                    Err((format!("required text missing in {path}: {text:?}"), true))
                }
            }
            Self::Command {
                argv,
                timeout_seconds,
                share_output,
            } => {
                let command =
                    serde_json::to_string(argv).map_err(|error| (error.to_string(), false))?;
                ws.authorize_tool(
                    "shell",
                    &json!({"command":command}),
                    plugins,
                    None,
                    false,
                    &|| Ok(()),
                )
                .map_err(failure)?;
                if cancelled() {
                    return Err(("cancelled".into(), false));
                }
                let result = run_command(ws, argv, *timeout_seconds, *share_output, cancelled)
                    .map_err(failure)?;
                match result {
                    None => Ok(()),
                    Some(reason) => Err(reason),
                }
            }
        }
    }
}

fn run_command(
    ws: &Workspace,
    argv: &[String],
    seconds: u64,
    share_output: bool,
    cancelled: &(dyn Fn() -> bool + Sync),
) -> Result<Option<(String, bool)>> {
    let (mut cmd, _snapshot) = share_sandbox::command(&ws.root, &argv[0])?;
    let mut child = cmd
        .args(&argv[1..])
        .env_remove("I_APPROVAL_TOKEN")
        .env_remove("I_CONSOLE_CANCEL_FILE")
        .env_remove("I_CONSOLE_OWNER_LEASE")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .group_spawn()
        .context("start verification command")?;
    let activity = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let stdout = drain(
        child
            .inner()
            .stdout
            .take()
            .context("missing verification stdout")?,
        512,
        activity.clone(),
    );
    let stderr = drain(
        child
            .inner()
            .stderr
            .take()
            .context("missing verification stderr")?,
        512,
        activity.clone(),
    );
    console_frame(&format!(":shell:{seconds}"));
    let result = wait_process(
        child,
        Instant::now(),
        Duration::from_secs(seconds),
        cancelled,
        &activity,
    );
    console_frame(":shell-done");
    let (status, timed_out, was_cancelled) = result?;
    if status.success() && !timed_out && !was_cancelled {
        return Ok(None);
    }
    let summary =
        format!("command exited with {status}; timed out: {timed_out}; cancelled: {was_cancelled}");
    if !share_output {
        return Ok(Some((summary, !timed_out && !was_cancelled)));
    }
    // Pipes can still be held by detached children; do not join them indefinitely.
    for _ in 0..10 {
        if stdout.is_finished() && stderr.is_finished() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let diagnostics = [collected(stdout, 512), collected(stderr, 512)].join("\n");
    let diagnostics: String = diagnostics
        .chars()
        .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
        .collect();
    Ok(Some((
        format!("{summary}\n{diagnostics}"),
        !timed_out && !was_cancelled,
    )))
}
