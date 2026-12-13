use serde_json::Value;
use std::{collections::VecDeque, fmt::Write};

pub(super) const FRAME_LIMIT: usize = 256 * 1024;
pub(super) const LIMIT: usize = 48;

#[derive(Clone)]
pub(super) struct ToolLog {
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
        }
    }
}
#[derive(Clone)]
struct Tool {
    number: usize,
    call: Value,
    result: Option<Value>,
    interrupted: bool,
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
    let target = call["subject"]
        .as_str()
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

impl ToolLog {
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
        }
    }

    pub fn apply(&mut self, event: Value) -> Option<String> {
        match event["type"].as_str() {
            Some("tool") => {
                if self.entries.len() >= self.capacity {
                    self.entries.pop_front();
                }
                self.next += 1;
                let label = format!("  #{} {}", self.next, summary(&event));
                self.entries.push_back(Tool {
                    number: self.next,
                    call: event,
                    result: None,
                    interrupted: false,
                });
                Some(label)
            }
            Some("tool_result") => {
                let id = &event["id"];
                if let Some(call) = self.entries.iter_mut().rev().find(|tool| {
                    tool.result.is_none() && !tool.interrupted && tool.call["id"] == *id
                }) {
                    call.result = Some(event);
                }
                None
            }
            _ => None,
        }
    }
    pub fn interrupt_pending(&mut self) {
        for tool in &mut self.entries {
            if tool.result.is_none() {
                tool.interrupted = true;
            }
        }
    }
    pub fn list(&self) -> Vec<(usize, String)> {
        self.list_since(0)
            .into_iter()
            .map(|(number, _, label)| (number, label))
            .collect()
    }

    pub fn list_since(&self, number: usize) -> Vec<(usize, u64, String)> {
        self.entries
            .iter()
            .rev()
            .take_while(|tool| tool.number > number)
            .map(|tool| {
                (
                    tool.number,
                    tool.call["step"].as_u64().unwrap_or_default(),
                    format!(
                        "#{} {}{}",
                        tool.number,
                        summary(&tool.call),
                        if tool.interrupted {
                            " [interrupted]"
                        } else if tool.result.is_none() {
                            " [running]"
                        } else if tool
                            .result
                            .as_ref()
                            .and_then(|result| result["text"].as_str())
                            .is_some_and(|text| text.starts_with("ERROR:"))
                        {
                            " [failed]"
                        } else {
                            ""
                        }
                    ),
                )
            })
            .collect()
    }
    pub fn details(&self, number: usize, color: bool) -> Option<String> {
        let tool = self.entries.iter().find(|tool| tool.number == number)?;
        let mut body = format!("#{} {}\n", tool.number, summary(&tool.call));
        if let Some(result) = &tool.result
            && let Some(path) = result["display"]["diff"]["path"].as_str()
        {
            diff(&mut body, path, &result["display"]["diff"], color);
        } else if tool.call["name"] == "shell" {
            let _ = writeln!(
                body,
                "  Changes: shell calls do not record a structured diff."
            );
        } else if matches!(tool.call["name"].as_str(), Some("edit" | "write"))
            && tool.result.is_some()
        {
            let _ = writeln!(body, "  Changes: no diff was saved for this call.");
        }
        let _ = writeln!(body, "  Arguments:");
        let raw = tool.call["arguments"].as_str().unwrap_or_default();
        let formatted = serde_json::from_str::<Value>(raw)
            .ok()
            .and_then(|value| serde_json::to_string_pretty(&value).ok());
        indented(&mut body, formatted.as_deref().unwrap_or(raw));
        if let Some(result) = &tool.result {
            let display = &result["display"];
            let _ = writeln!(body, "  Result:");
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
                if tool.interrupted {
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
    fn groups_current_results_without_treating_tool_output_as_terminal_commands() {
        let mut log = ToolLog::default();
        assert!(log.apply(json!({"type":"tool","id":"a","name":"shell","arguments":"{\"command\":\"echo hi\"}"})).unwrap().contains("echo hi"));
        log.apply(json!({"type":"tool_result","id":"a","display":{"output":"text\u{1b}[2J"}}));
        let details = log.details(1, true).unwrap();
        assert!(details.contains("\"command\": \"echo hi\"") && !details.contains("\u{1b}"));
        log.apply(json!({"type":"tool","id":"a","name":"edit","arguments":"{}"}));
        log.interrupt_pending();
        assert!(log.details(2, false).unwrap().contains("Interrupted"));
    }
}
