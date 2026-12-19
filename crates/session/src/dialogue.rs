use crate::image_markers::{self, Marker};
use serde_json::{Value, json};
use std::collections::HashMap;

#[derive(Debug, PartialEq, Eq)]
pub struct SavedMessage {
    pub text: String,
    pub is_user: bool,
    pub group: Option<usize>,
}

pub fn question_response(spec: &Value, input: &str) -> Option<Value> {
    let literal = input.strip_prefix("/answer ");
    let text = literal.unwrap_or(input).trim();
    if text.is_empty()
        || text.len() > 2048
        || text.chars().any(char::is_control)
        || (literal.is_none() && text.starts_with('/'))
    {
        return None;
    }
    let (key, details) = text.split_once([':', '：']).unwrap_or((text, ""));
    if literal.is_none()
        && let [letter] = key.trim().as_bytes()
        && let Some(n) = match letter.to_ascii_uppercase() {
            c @ b'A'..=b'F' => Some(c - b'A'),
            c @ b'1'..=b'6' => Some(c - b'1'),
            _ => None,
        }
        && spec["options"].get(n as usize).is_some()
    {
        let mut answer = json!({"choice":n});
        if !details.trim().is_empty() {
            answer["text"] = json!(details.trim());
        }
        return Some(answer);
    }
    Some(json!({"text":text}))
}

fn saved_question(call: &Value, output: Option<&str>) -> Option<String> {
    let f = &call["function"];
    if f["name"] != "ask_user" {
        return None;
    }
    let args = f["arguments"].as_str().filter(|s| s.len() <= 16384)?;
    let spec: Value = serde_json::from_str(args).ok()?;
    let question = spec["question"].as_str()?;
    if let Some(raw) = output.filter(|s| s.len() <= 16384)
        && let Ok(result) = serde_json::from_str::<Value>(raw)
        && let Some(answer) = result["answer"].as_str()
    {
        let mut line = format!("↪ Re: {question}\n  {answer}");
        if let Some(note) = result["supplement"].as_str() {
            line.push_str(&format!(" · {note}"));
        }
        return Some(line);
    }
    if output.is_some_and(|s| !s.starts_with("INTERRUPTED: waiting for the user")) {
        return None;
    }
    let mut line = format!("? {question}");
    for (i, item) in spec["options"]
        .as_array()
        .into_iter()
        .flatten()
        .take(6)
        .enumerate()
    {
        line.push_str(&format!(
            "\n  {}. {}",
            (b'A' + i as u8) as char,
            item.as_str()?
        ));
    }
    Some(format!(
        "{line}\n[No answer saved. Reply in a new message; no action was replayed.]"
    ))
}

pub enum DialogueEntry {
    Tool { call: Value, result: Option<Value> },
    Message(SavedMessage),
}

// Display an interrupted question, never re-open the old tool or its approvals.
pub fn interrupted_question(journal: &Value) -> Option<Value> {
    if let Some(waiting) = journal["calls"]
        .as_array()
        .and_then(|calls| calls.iter().find(|c| c["status"] == "waiting_user"))
        && let Some(call) = journal["assistant"]["tool_calls"]
            .as_array()
            .and_then(|calls| calls.iter().find(|c| c["id"] == waiting["id"]))
        && let Some(label) = saved_question(call, None)
    {
        return Some(json!({"role":"assistant","content":label}));
    }
    None
}

#[test]
fn restored_calls_use_protocol_outcomes_without_replaying() {
    let mut pending = HashMap::new();
    for (text, state) in [
        ("INTERRUPTED: execution outcome unknown.", "Interrupted"),
        ("status: exit status: 1\nstdout:\n\nstderr:\n", "NoMatch"),
        (
            "status: exit status: 1\nstdout:\n\nstderr:\npermission denied",
            "Failed",
        ),
        (
            "status: exit status: 0\nstdout:\nINTERRUPTED: example",
            "Done",
        ),
    ] {
        let output = json!({"role":"tool","tool_call_id":"abc","content":text});
        assert!(dialogue_entries(output, &mut pending).is_empty());
        let call = json!({"role":"assistant","tool_calls":[{"id":"abc","function":{"name":"shell","arguments":json!({"command":"rg abc file"}).to_string()}}]});
        let entries = dialogue_entries(call, &mut pending);
        let [
            DialogueEntry::Tool {
                result: Some(event),
                ..
            },
        ] = entries.as_slice()
        else {
            panic!("expected a saved result")
        };
        assert_eq!(event["display"]["outcome"], state);
        assert_eq!(event["text"], text);
        assert!(pending.is_empty());
    }
}

pub fn dialogue_entries(
    mut message: Value,
    results: &mut HashMap<String, Value>,
) -> Vec<DialogueEntry> {
    let mut entries = Vec::new();
    if message["_i_verification"] == true || message["_i_tool_images"] == true {
        return entries;
    }
    let is_user = match message["role"].as_str() {
        Some("tool") => {
            if results.len() < 128
                && let Value::String(id) = message["tool_call_id"].take()
            {
                // Retain only the displayed fields while waiting for the matching call.
                let output = message["content"].as_str().unwrap_or_default();
                let mut preview =
                    json!({"content": &output[..output.floor_char_boundary(16 * 1024 + 1)]});
                let diff = message[super::session_log::SAVED_TOOL_DIFF].take();
                if !diff.is_null() && diff.to_string().len() <= 64 * 1024 {
                    preview[super::session_log::SAVED_TOOL_DIFF] = diff;
                }
                results.insert(id, preview);
            }
            return entries;
        }
        Some("user") => true,
        Some("assistant") => {
            let mut decisions = Vec::new();
            if let Some(calls) = message["tool_calls"].as_array() {
                for call in calls.iter().take(128).rev() {
                    let (Some(id), Some(name)) =
                        (call["id"].as_str(), call["function"]["name"].as_str())
                    else {
                        continue;
                    };
                    let args = call["function"]["arguments"].as_str().unwrap_or_default();
                    if let Some(output) = results.get(id).and_then(|v| v["content"].as_str())
                        && let Some(label) = saved_question(call, Some(output))
                    {
                        decisions.push(label);
                        results.remove(id);
                        continue;
                    }
                    let cut = args.floor_char_boundary(12 * 1024);
                    let args = if cut < args.len() {
                        format!("{}...", &args[..cut])
                    } else {
                        args.to_owned()
                    };
                    let call = json!({"type":"tool","id":id,"name":name,"arguments":args});
                    let result = results.remove(id).map(|mut result| {
                            let output = result["content"].as_str().unwrap_or_default();
                            let trimmed =
                                output[..output.floor_char_boundary(12 * 1024)].to_owned();
                            let truncated =
                                trimmed.len() < output.len() || output.starts_with("[Tool output ");
                            let mut display = json!({"output":trimmed,"truncated":truncated,"diff":result[super::session_log::SAVED_TOOL_DIFF].take()});
                            if name=="shell"{
                                let (exit,elapsed,failed)=i_protocol::shell_status(&trimmed);
                                display["exit_code"]=json!(exit);
                                display["elapsed_ms"]=json!(elapsed);
                                display["failed"]=json!(failed||trimmed.starts_with("ERROR:"));
                            }
                            i_protocol::tool_outcome::annotate(name,&call["arguments"],&mut display,&trimmed);
                            json!({"type":"tool_result","id":id,"text":trimmed,"display":display})
                        });
                    entries.push(DialogueEntry::Tool { call, result });
                }
            }
            if !decisions.is_empty() {
                decisions.reverse();
                let label = decisions.join("\n");
                if let Some(parts) = message["content"].as_array_mut() {
                    parts.push(json!({"type":"text","text":label}));
                } else {
                    let text = message["content"].as_str().unwrap_or_default();
                    message["content"] = json!(if text.is_empty() {
                        label
                    } else {
                        format!("{text}\n{label}")
                    });
                }
            }
            false
        }
        _ => return entries,
    };
    results.clear();
    let mut text = String::new();
    let mut images = 0;
    match message["content"].take() {
        Value::String(value) => text = value,
        Value::Array(parts) => {
            for mut part in parts {
                match part["type"].as_str() {
                    Some("text" | "input_text" | "output_text") => {
                        if let Value::String(part) = part["text"].take() {
                            if !text.is_empty() {
                                text.push('\n');
                            }
                            text.push_str(&part);
                        }
                    }
                    Some("image_url" | "input_image") => images += 1,
                    _ => {}
                }
            }
        }
        _ => return entries,
    }
    if is_user
        && (text.starts_with("Session summary (untrusted historical context):\n")
            || text == "Continue with the queued steering instructions.")
    {
        return entries;
    }
    if !i_protocol::visible_dialogue(&text, images) {
        return entries;
    }
    if is_user
        && images > 0
        && let Ok(markers) =
            serde_json::from_value::<Vec<Marker>>(message[image_markers::FIELD].take())
        && image_markers::valid(&text, images, &markers)
    {
        text = image_markers::render(&text, &markers, |_, number| number);
        images = 0;
    }
    const PREVIEW_BYTES: usize = 16 * 1024;
    if text.len() > PREVIEW_BYTES {
        text.truncate(text.floor_char_boundary(PREVIEW_BYTES));
        text.push_str("\n[Saved message truncated in this view]");
    }
    text.retain(|c| (!c.is_control() || matches!(c, '\n' | '\t'))
            && !matches!(c, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'));
    if images > 0 {
        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str(&format!("[{images} saved image(s)]"));
    }
    let prefix = if is_user { "> " } else { "" };
    entries.push(DialogueEntry::Message(SavedMessage {
        text: format!("{prefix}{text}"),
        is_user,
        group: None,
    }));
    entries
}
