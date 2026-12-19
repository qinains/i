//! Presentation only: a search miss still has a nonzero process exit code.
use serde_json::{Value, json};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Done,
    Interrupted,
    Cancelled,
    Timeout,
    Signal,
    Exit(i64),
    NoMatch(&'static str),
    Failed,
}

impl Outcome {
    pub fn state(self) -> &'static str {
        match self {
            Self::Done => "Done",
            Self::NoMatch(_) => "NoMatch",
            Self::Interrupted | Self::Cancelled => "Interrupted",
            _ => "Failed",
        }
    }
}

pub fn classify(
    name: &str,
    arguments: &Value,
    display: &Value,
    text: &str,
    failed: bool,
) -> Outcome {
    let output = display["output"].as_str().unwrap_or(text);
    if output.starts_with("INTERRUPTED:")
        || output == "ERROR: cancelled"
        || output.starts_with("SKIPPED: New user instructions arrived before this tool started.")
    {
        return Outcome::Interrupted;
    }
    if name == "shell" {
        let header = crate::shell_status_header(output).unwrap_or_default();
        if header.contains("cancelled: true") {
            return Outcome::Cancelled;
        }
        if header.contains("timed_out: true") {
            return Outcome::Timeout;
        }
        if header.starts_with("signal:") {
            return Outcome::Signal;
        }
        let code = display["exit_code"]
            .as_i64()
            .or_else(|| crate::shell_status(output).0.map(i64::from));
        if let Some(code) = code.filter(|n| *n != 0) {
            if code == 1
                && display["truncated"] != true
                && !output.starts_with("[Tool output ")
                && output
                    .split_once("\nstderr:\n")
                    .is_some_and(|(_, err)| err.trim().is_empty())
                && let Some(program) = search_program(arguments)
            {
                return Outcome::NoMatch(program);
            }
            return Outcome::Exit(code);
        }
    }
    if failed
        || display["failed"] == true
        || output.starts_with("ERROR:")
        || text.starts_with("ERROR:")
    {
        Outcome::Failed
    } else {
        Outcome::Done
    }
}

pub fn annotate(name: &str, arguments: &Value, display: &mut Value, text: &str) {
    if !display.is_object() {
        *display = json!({});
    }
    if name == "shell" {
        let (exit, ms, _) = crate::shell_status(display["output"].as_str().unwrap_or(text));
        if display["exit_code"].is_null() && exit.is_some() {
            display["exit_code"] = json!(exit);
        }
        if display["elapsed_ms"].is_null() && ms.is_some() {
            display["elapsed_ms"] = json!(ms);
        }
    }
    let outcome = classify(name, arguments, display, text, false);
    display["outcome"] = json!(outcome.state());
}

#[test]
fn shared_outcome_contract() {
    let rows: Vec<Value> = serde_json::from_str(include_str!("tool-outcomes.json")).unwrap();
    for row in rows {
        let mut display = row["display"].clone();
        let args = &row["arguments"];
        let name = row["name"].as_str().unwrap();
        let text = row["text"].as_str().unwrap();
        annotate(name, args, &mut display, text);
        assert_eq!(display["outcome"], row["expected"], "{row}");
        assert_eq!(
            classify(name, &json!(args.to_string()), &display, text, false).state(),
            row["expected"],
            "{row}"
        );
    }
}

fn search_program(arguments: &Value) -> Option<&'static str> {
    if let Some(raw) = arguments.as_str() {
        let parsed: Value = serde_json::from_str(raw).ok()?;
        last_search(parsed["command"].as_str()?)
    } else {
        last_search(arguments["command"].as_str()?)
    }
}

// Interpret only a simple final search. Pipelines, conditionals and redirections
// can make exit 1 belong to a different command.
fn last_search(command: &str) -> Option<&'static str> {
    let mut quoted = false;
    let mut start = 0;
    for (i, c) in command.char_indices() {
        match c {
            '\'' => quoted = !quoted,
            _ if quoted => {}
            ';' => start = i + 1,
            '|' | '&' | '<' | '>' | '\n' | '"' | '\\' | '$' | '`' | '#' | '(' | ')' => return None,
            _ => {}
        }
    }
    if quoted {
        return None;
    }
    let mut words = command[start..].split_ascii_whitespace();
    let program = words.next()?;
    words.next()?;
    match program {
        "rg" => Some("rg"),
        "grep" => Some("grep"),
        _ => None,
    }
}
