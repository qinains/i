use serde_json::Value;
use std::{
    collections::VecDeque,
    fmt::Write,
    sync::{Arc, OnceLock},
};

pub(super) const FRAME_LIMIT: usize = 256 * 1024;
pub(super) const LIMIT: usize = 48;

#[derive(Clone)]
pub(super) struct ToolLog {
    pub input_note: Option<(&'static str, String)>,
    entries: VecDeque<Tool>,
    next: usize,
    capacity: usize,
}
impl Default for ToolLog {
    fn default() -> Self {
        Self {
            entries: VecDeque::new(),
            next: 0,
            capacity: LIMIT,
            input_note: None,
        }
    }
}
#[derive(Clone)]
struct Tool {
    number: usize,
    call: Value,
    summary: String,
    // A group may be archived and opened while its last call is still running.
    outcome: Arc<OnceLock<(String, Option<Value>)>>,
}

impl Tool {
    fn state(&self) -> &str {
        self.outcome.get().map_or(" [running]", |o| o.0.as_str())
    }
    fn result(&self) -> Option<&Value> {
        self.outcome.get()?.1.as_ref()
    }
}

fn safe(text: &str) -> String {
    let mut result = String::with_capacity(text.len());
    for ch in text.chars() {
        if ch.is_control() && !matches!(ch, '\n' | '\t') {
            result.extend(ch.escape_default());
        } else {
            result.push(ch);
        }
    }
    result
}

fn summary(call: &Value) -> String {
    let args: Value =
        serde_json::from_str(call["arguments"].as_str().unwrap_or("")).unwrap_or_default();
    let target = args["description"]
        .as_str()
        .filter(|s| call["name"] == "shell" && !s.trim().is_empty())
        .or_else(|| call["subject"].as_str().filter(|s| !s.is_empty()))
        .or(args["command"]
            .as_str()
            .or(args["path"].as_str())
            .or(args["files"][0]["path"].as_str())
            .or(args["query"].as_str()))
        .unwrap_or("")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let name = safe(
        &call["name"]
            .as_str()
            .unwrap_or("tool")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" "),
    );
    if target.is_empty() {
        return name;
    }
    format!(
        "{name} · {}{}",
        safe(&target[..target.floor_char_boundary(110)]),
        if target.len() > 110 { "..." } else { "" }
    )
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

fn result_state(call: &Value, result: &Value) -> String {
    let display = &result["display"];
    let output = display["output"]
        .as_str()
        .or(result["text"].as_str())
        .unwrap_or_default();
    if call["name"] == "shell" {
        let header = i_protocol::shell_status_header(output).unwrap_or_default();
        if header.contains("cancelled: true") {
            return " [cancelled]".into();
        }
        if header.contains("timed_out: true") {
            return " [timeout]".into();
        }
        if header.starts_with("signal:") {
            return " [signal]".into();
        }
        let code = display["exit_code"]
            .as_i64()
            .or_else(|| i_protocol::shell_status(output).0.map(i64::from));
        if let Some(code) = code.filter(|&code| code != 0) {
            if code == 1
                && display["truncated"] != true
                && output
                    .split_once("\nstderr:\n")
                    .is_some_and(|(_, err)| err.trim().is_empty())
                && let Some(args) = call["arguments"]
                    .as_str()
                    .and_then(|s| serde_json::from_str::<Value>(s).ok())
                && let Some(program) = args["command"].as_str().and_then(last_search)
            {
                return format!(" [last {program}: no match, exit 1]");
            }
            return format!(" [exit {code}]");
        }
    }
    if display["failed"] == true
        || output.starts_with("ERROR:")
        || result["text"]
            .as_str()
            .is_some_and(|s| s.starts_with("ERROR:"))
    {
        return format!(" [{}]", crate::labels::UI.failed);
    }
    String::new()
}

impl ToolLog {
    pub fn command(&self, number: usize) -> Option<String> {
        let call = &self
            .entries
            .iter()
            .find(|t| t.number == number && t.call["name"] == "shell")?
            .call;
        let args: Value = serde_json::from_str(call["arguments"].as_str()?).ok()?;
        Some(args["command"].as_str()?.to_owned())
    }
    pub fn from_archive(events: &[Value]) -> Self {
        let mut log = Self {
            capacity: events.len().max(1),
            ..Self::default()
        };
        for event in events {
            log.apply(event.clone());
        }
        log.interrupt_pending();
        log
    }
    pub fn last_number(&self) -> usize {
        self.next
    }

    pub fn snapshot_since(&self, number: usize) -> Self {
        Self {
            entries: self
                .entries
                .iter()
                .filter(|call| call.number > number)
                .cloned()
                .collect(),
            next: self.next,
            capacity: self.capacity,
            input_note: None,
        }
    }

    pub fn apply(&mut self, event: Value) -> Option<String> {
        match event["type"].as_str() {
            Some("tool") => {
                if self.entries.len() >= self.capacity {
                    self.entries.pop_front();
                }
                self.next += 1;
                let summary = summary(&event);
                let label = format!("  #{} {}", self.next, summary);
                self.entries.push_back(Tool {
                    number: self.next,
                    call: event,
                    summary,
                    outcome: Arc::default(),
                });
                Some(label)
            }
            Some("tool_result") => {
                let id = &event["id"];
                if let Some(call) = self
                    .entries
                    .iter_mut()
                    .rev()
                    .find(|tool| tool.outcome.get().is_none() && tool.call["id"] == *id)
                {
                    let _ = call
                        .outcome
                        .set((result_state(&call.call, &event), Some(event)));
                }
                None
            }
            _ => None,
        }
    }
    pub fn interrupt_pending(&mut self) {
        for tool in &mut self.entries {
            tool.outcome.get_or_init(|| (" [interrupted]".into(), None));
        }
    }
    pub fn list(&self) -> Vec<(usize, String)> {
        self.list_since(0)
            .map(|(number, _, label)| (number, label))
            .collect()
    }

    pub fn list_since(
        &self,
        number: usize,
    ) -> impl DoubleEndedIterator<Item = (usize, u64, String)> + ExactSizeIterator + '_ {
        // Entries are a contiguous suffix, including after eviction or snapshotting.
        let count = self.next.saturating_sub(number).min(self.entries.len());
        self.entries
            .range(self.entries.len() - count..)
            .rev()
            .map(|tool| {
                (
                    tool.number,
                    tool.call["step"].as_u64().unwrap_or_default(),
                    match tool.summary.split_once(" · ") {
                        Some((name, target)) => {
                            format!("#{} {name}{} · {target}", tool.number, tool.state())
                        }
                        None => format!("#{} {}{}", tool.number, tool.summary, tool.state()),
                    },
                )
            })
    }
    pub fn details(&self, number: usize, color: bool) -> Option<String> {
        let tool = self.entries.iter().find(|tool| tool.number == number)?;
        let raw = tool.call["arguments"].as_str().unwrap_or_default();
        let mut args = serde_json::from_str::<Value>(raw).ok();
        let mut described = false;
        let command = args
            .as_mut()
            .and_then(Value::as_object_mut)
            .and_then(|fields| {
                if tool.call["name"] == "shell" && fields.get("command")?.is_string() {
                    if fields
                        .get("description")
                        .and_then(Value::as_str)
                        .is_some_and(|s| !s.trim().is_empty())
                    {
                        fields.remove("description");
                        described = true;
                    }
                    fields.remove("command")
                } else {
                    None
                }
            });
        let mut body = format!(
            "#{} {}\n",
            tool.number,
            if command.is_some() && !described {
                "shell".into()
            } else {
                tool.summary.clone()
            }
        );
        if let Some(result) = tool.result()
            && let Some(path) = result["display"]["diff"]["path"].as_str()
        {
            diff(&mut body, path, &result["display"]["diff"], color);
        } else if matches!(tool.call["name"].as_str(), Some("edit" | "write"))
            && tool.result().is_some()
        {
            let _ = writeln!(body, "  Changes: no diff was saved for this call.");
        }
        if let Some(Value::String(text)) = &command {
            let _ = writeln!(body, "  Shell command:");
            indented(&mut body, text);
        }
        if command.is_none()
            || args
                .as_ref()
                .and_then(Value::as_object)
                .is_some_and(|fields| !fields.is_empty())
        {
            let _ = writeln!(body, "  Arguments:");
            let formatted = args
                .as_ref()
                .and_then(|value| serde_json::to_string_pretty(value).ok());
            indented(&mut body, formatted.as_deref().unwrap_or(raw));
        }
        if let Some(result) = tool.result() {
            let display = &result["display"];
            if let Some(ms) = display["elapsed_ms"].as_u64() {
                let exit = display["exit_code"]
                    .as_i64()
                    .map(|code| format!(" · Exit {code}"))
                    .unwrap_or_default();
                let _ = writeln!(body, "  Duration: {ms} ms{exit}");
            }
            let _ = writeln!(body, "  {}:", crate::labels::UI.result);
            indented(
                &mut body,
                display["output"]
                    .as_str()
                    .or(result["text"].as_str())
                    .unwrap_or_default(),
            );
            if display["truncated"] == true
                && let Some(archive) = result["text"].as_str().and_then(archive_id)
            {
                let _ = writeln!(body, "    Continue with /outputs {}", safe(archive));
            }
        } else {
            let _ = writeln!(
                body,
                "  {}",
                if tool.outcome.get().is_some() {
                    "Interrupted; no result recorded."
                } else {
                    "Waiting for result..."
                }
            );
        }
        Some(body)
    }
}

fn archive_id(text: &str) -> Option<&str> {
    let (_, tail) = text.split_once("[Tool output ")?;
    let (id, _) = tail.split_once(':')?;
    (!id.is_empty() && id.len() <= 96 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))
        .then_some(id)
}

fn indented(body: &mut String, value: &str) {
    for line in value.split('\n') {
        let _ = writeln!(body, "    {}", safe(line));
    }
}

fn diff(body: &mut String, path: &str, diff: &Value, color: bool) {
    let _ = writeln!(body, "  Changes: {}", safe(path));
    for row in diff["rows"].as_array().into_iter().flatten() {
        let (mark, style) = match row["kind"].as_str() {
            Some("add") => ('+', "\x1b[32m"),
            Some("remove") => ('-', "\x1b[31m"),
            Some("context") => (' ', ""),
            _ => {
                let _ = writeln!(body, "                 ...");
                continue;
            }
        };
        let old = row["old"]
            .as_u64()
            .map(|n| n.to_string())
            .unwrap_or_default();
        let new = row["new"]
            .as_u64()
            .map(|n| n.to_string())
            .unwrap_or_default();
        let line = safe(row["text"].as_str().unwrap_or_default());
        let (style, reset) = if color && !style.is_empty() {
            (style, "\x1b[0m")
        } else {
            ("", "")
        };
        let _ = writeln!(body, "    {style}{old:>5} {new:>5} {mark} {line}{reset}");
        if row["no_newline"] == true {
            let _ = writeln!(body, "                 No newline at end of file");
        }
    }
    if diff["omitted"] == true {
        let _ = writeln!(body, "    Diff unavailable for this file size or format.");
    } else if diff["truncated"] == true {
        let _ = writeln!(body, "    ... More changes omitted from this preview.");
    } else if diff["rows"].as_array().is_some_and(Vec::is_empty) {
        let _ = writeln!(
            body,
            "    {}",
            if diff["new_file"] == true {
                "Created an empty file."
            } else {
                "No text changes."
            }
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn final_search_miss_does_not_hide_other_shell_failures() {
        let state = |cmd: &str, code: i32, stderr: &str| {
            let args = json!({"command":cmd});
            let output =
                format!("status: exit status: {code}\nstdout:\nearlier output\nstderr:\n{stderr}");
            result_state(
                &json!({"name":"shell","arguments":args.to_string()}),
                &json!({"display":{"output":output,"failed":true}}),
            )
        };
        let cmd = "cd relay; sed -n '1,2p;5,8p' file; rg -n 'host|readFileSync' file";
        assert_eq!(state(cmd, 1, ""), " [last rg: no match, exit 1]");
        assert_eq!(state(cmd, 1, "permission denied"), " [exit 1]");
        assert_eq!(state(cmd, 2, ""), " [exit 2]");
        for cmd in [
            "rg x | false",
            "false && rg x",
            "echo '; rg x'",
            "rg x; false",
            "false # ; rg x",
        ] {
            assert_eq!(state(cmd, 1, ""), " [exit 1]");
        }
    }
    #[test]
    fn shell_status_precedes_the_command_and_ignores_stdout() {
        for (header, expected) in [
            ("exit status: 1", " [exit 1]"),
            ("exit status: 127", " [exit 127]"),
            ("signal: 9; timed_out: true", " [timeout]"),
            ("signal: 9; cancelled: true", " [cancelled]"),
            ("signal: 9", " [signal]"),
            ("exit status: 0", ""),
        ] {
            let args = json!({"command":format!("rg {}", "x".repeat(300))});
            let output = format!(
                "[Tool output abc]\nstatus: {header}\nstdout:\nstatus: exit status: 1; timed_out: true"
            );
            let log = ToolLog::from_archive(&[
                json!({"type":"tool","id":"a","name":"shell","arguments":args.to_string()}),
                json!({"type":"tool_result","id":"a","display":{"output":output}}),
            ]);
            assert!(
                log.list()[0]
                    .1
                    .starts_with(&format!("#1 shell{expected} · rg "))
            );
        }
    }
    #[test]
    fn groups_current_results_without_treating_tool_output_as_terminal_commands() {
        let mut log = ToolLog::default();
        assert!(log.apply(json!({"type":"tool","id":"a","name":"shell","arguments":"{\"command\":\"echo hi\"}"})).unwrap().contains("echo hi"));
        log.apply(json!({"type":"tool_result","id":"a","display":{"output":"text\u{1b}[2J"}}));
        let details = log.details(1, true).unwrap();
        assert!(
            details.contains(&format!(
                "Shell command:\n    echo hi\n  {}:",
                crate::labels::UI.result
            )) && !details.contains("\u{1b}")
        );
        assert!(!details.contains("Arguments:"));
        log.apply(json!({"type":"tool","id":"a","name":"edit","arguments":"{}"}));
        log.interrupt_pending();
        assert!(log.details(2, false).unwrap().contains("Interrupted"));
    }

    #[test]
    fn archived_shell_commands_keep_literal_lines_and_extra_options() {
        let args = json!({"command":"cd 'a b'\necho \"hello\"\u{1b}[2J","timeout_seconds":10,"description":"Check output"});
        let log = ToolLog::from_archive(&[
            json!({"type":"tool","id":"a","name":"shell","arguments":args.to_string()}),
        ]);
        let detail = log.details(1, false).unwrap();
        assert_eq!(detail.matches("Check output").count(), 1);
        assert!(detail.contains("    cd 'a b'\n    echo \"hello\""));
        assert!(detail.contains("\"timeout_seconds\": 10"));
        assert!(!detail.contains('\u{1b}') && !detail.contains("\"command\":"));
    }
}
