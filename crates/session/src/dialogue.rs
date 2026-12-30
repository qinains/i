use crate::image_markers::{self, Marker};
use crate::session_log::index::Index;
use serde_json::{Value, json};
use std::collections::HashMap;

#[cfg(test)]
mod tests;

pub const ASYNC_CHANNEL: &str = "I_CONSOLE_ASYNC_QUESTIONS";
pub const MAX_PENDING: usize = 3;
pub const MAX_REVIEW: usize = 64;

pub fn question_id() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

/// A tool request alone is not evidence that a question was actually issued.
pub fn saved_async_question(call: &Value, output: &str) -> Option<Value> {
    let f = &call["function"];
    if f["name"] != "ask_user_async" || output.len() > 1024 {
        return None;
    }
    let ack: Value = serde_json::from_str(output).ok()?;
    let id = ack["question_id"].as_str()?;
    if ack["accepted"] != true
        || ack["status"] != "pending"
        || uuid::Uuid::parse_str(id).ok()?.simple().to_string() != id
    {
        return None;
    }
    let args = f["arguments"].as_str().filter(|s| s.len() <= 16384)?;
    let mut spec = i_protocol::question::validate_async(&serde_json::from_str(args).ok()?).ok()?;
    spec["id"] = json!(id);
    Some(spec)
}

#[derive(Default)]
pub struct QuestionScan {
    pub questions: Vec<Value>,
    pub partial: bool,
    pub results: usize,
}

/// Match accepted IDs only within this turn, without reading unrelated tool outputs.
pub fn turn_questions(index: &Index, end: usize) -> anyhow::Result<QuestionScan> {
    scan_questions(index, end, false)
}

/// Historical questions are for explicit review only. Never feed them back to
/// the current worker or let them block startup of an unrelated task.
pub fn review_questions(index: &Index, end: usize) -> anyhow::Result<QuestionScan> {
    scan_questions(index, end, true)
}

fn scan_questions(index: &Index, mut end: usize, historical: bool) -> anyhow::Result<QuestionScan> {
    let mut scan = QuestionScan::default();
    let mut answered = std::collections::HashSet::new();
    let mut reviewed = HashMap::<String, Value>::new();
    let mut budget = Index::DIALOGUE_PAGE_BYTES * if historical { 8 } else { 1 };
    for n in (0..end).rev() {
        if index.is_tool_output(n) {
            scan.results += 1;
            continue;
        }
        let Some(left) = budget.checked_sub(index.record_bytes(n).unwrap_or(usize::MAX)) else {
            scan.partial = true;
            break;
        };
        budget = left;
        let row = index.read(n)?;
        if row["role"] == "user" {
            if let Some(id) = row["_steering_id"].as_str() {
                if row["_i_local_input"] == true {
                    answered.insert(id.to_owned());
                }
            } else if row["_i_verification"] != true && row["_i_tool_images"] != true {
                if !historical {
                    break;
                }
                if row["_i_local_input"] == true
                    && let Some(ids) = row["_i_reviewed_inputs"].as_array()
                    && let Some(text) = row["content"].as_str()
                {
                    for part in text.split("\n\n") {
                        if let Some(event) = answer_event(part)
                            && ids.contains(&event["question_id"])
                        {
                            let id = event["question_id"].as_str().unwrap();
                            reviewed.entry(id.to_owned()).or_insert(event);
                        }
                    }
                }
            }
        }
        if let Some(calls) = row["tool_calls"].as_array() {
            for call in calls.iter().rev().take(128) {
                if call["function"]["name"] != "ask_user_async" {
                    continue;
                }
                let Some(id) = call["id"].as_str() else {
                    continue;
                };
                let ids = [id];
                let mut matches = index.matching_tool_results(n + 1..end, &ids);
                if let Some(output) = matches.next().transpose()?
                    && matches.next().is_none()
                    && let Some(spec) = output["content"]
                        .as_str()
                        .and_then(|output| saved_async_question(call, output))
                    && let Some(id) = spec["id"].as_str()
                    && !answered.contains(id)
                    && !reviewed
                        .get(id)
                        .is_some_and(|event| question_reply(&spec, event).is_some())
                {
                    if scan.questions.len() == MAX_REVIEW {
                        scan.partial = true;
                        return Ok(scan);
                    }
                    scan.questions.push(spec);
                }
            }
        }
        end = n;
    }
    Ok(scan)
}

pub fn reviewed_reply(
    index: &Index,
    end: usize,
    text: &str,
    ids: &[String],
) -> anyhow::Result<Option<String>> {
    matched_reply(index, end, text, None, ids)
}

pub(crate) fn matched_reply(
    index: &Index,
    end: usize,
    text: &str,
    expected: Option<&str>,
    ids: &[String],
) -> anyhow::Result<Option<String>> {
    if expected.is_none() && ids.is_empty() {
        return Ok(None);
    }
    if text.len() > 8192 * MAX_REVIEW || !text.starts_with('{') || !text.contains("\"question_id\"")
    {
        return Ok(None);
    }
    // /restore joins held drafts with a blank line. Never hide edited text or
    // combine distinct answers into one choice, even if they look like JSON.
    let mut replies = Vec::new();
    let mut pending = scan_questions(index, end, expected.is_none())?.questions;
    for paragraph in text.split("\n\n") {
        if replies.len() >= MAX_REVIEW || (expected.is_some() && !replies.is_empty()) {
            return Ok(None);
        }
        let Some(reply) = match_answer(&mut pending, paragraph, expected, ids) else {
            return Ok(None);
        };
        replies.push(reply);
    }
    Ok(Some(replies.join("\n\n")))
}

fn match_answer(
    pending: &mut Vec<Value>,
    text: &str,
    expected: Option<&str>,
    ids: &[String],
) -> Option<String> {
    let event = answer_event(text)?;
    if !expected.map_or_else(
        || ids.iter().any(|id| event["question_id"] == *id),
        |id| event["question_id"] == id,
    ) {
        return None;
    }
    let n = pending
        .iter()
        .position(|spec| spec["id"] == event["question_id"])?;
    question_reply(&pending.swap_remove(n), &event)
}

fn answer_event(text: &str) -> Option<Value> {
    if !text.starts_with('{') || text.len() > 8192 || !text.contains("\"question_id\"") {
        return None;
    }
    let fields = serde_json::from_str::<serde_json::Map<String, Value>>(text).ok()?;
    if !fields
        .keys()
        .all(|key| matches!(key.as_str(), "question_id" | "type" | "choice" | "text"))
    {
        return None;
    }
    let event = Value::Object(fields);
    if !event["question_id"].is_string()
        || !matches!(
            event["type"].as_str(),
            Some("question_answered" | "question_skipped")
        )
        || (event["type"] == "question_skipped"
            && (event.get("choice").is_some() || event.get("text").is_some()))
    {
        return None;
    }
    Some(event)
}

/// Keep only display-safe recovery data in the index, not commands or outputs.
pub(crate) fn recovery_details(journal: &Value) -> Vec<Value> {
    let mut details = Vec::new();
    for (i, row) in journal["calls"]
        .as_array()
        .into_iter()
        .flatten()
        .take(128)
        .enumerate()
    {
        let call = &journal["assistant"]["tool_calls"][i];
        let mut detail = json!({});
        if call["id"].is_string() && call["id"] == row["id"] {
            if let Some(name) = call["function"]["name"].as_str().filter(|s| {
                !s.is_empty()
                    && s.len() <= 64
                    && s.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"_-.".contains(&b))
            }) {
                detail["name"] = json!(name);
            }
            if row["status"] == "finished"
                && let Some(output) = row["result"]["output"].as_str()
            {
                if row["result"]["_i_output_pending"] == true {
                    detail["receipt_only"] =
                        json!(crate::steering::saved_tool_event(&row["result"]));
                } else if output.starts_with("SKIPPED:")
                    && row["result"]["_i_harness_outcome"].is_null()
                {
                    detail["skipped"] = json!(true);
                } else if let Some(spec) = saved_async_question(call, output) {
                    detail["question"] = spec;
                }
            }
        }
        details.push(detail);
    }
    details
}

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
        || !i_protocol::question::display_safe(text)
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

fn label(value: &Value) -> Option<&str> {
    value
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.len() <= 2048 && i_protocol::question::display_safe(s))
}

pub fn question_prompt(spec: &Value) -> Option<String> {
    let mut line = format!("? {}", label(&spec["question"])?);
    for (i, option) in spec["options"]
        .as_array()
        .into_iter()
        .flatten()
        .take(6)
        .enumerate()
    {
        line.push_str(&format!(
            "\n  {}. {}",
            (b'A' + i as u8) as char,
            label(option)?
        ));
    }
    Some(line)
}

/// Render a confirmed result, never the editable draft or the pending tool ack.
pub fn question_reply(spec: &Value, event: &Value) -> Option<String> {
    let question = label(&spec["question"])?;
    let (answer, note) = match event.get("type") {
        None => (label(&event["answer"])?, event.get("supplement")),
        Some(kind) if kind == "question_skipped" => ("[Skipped]", None),
        Some(kind) if kind == "question_answered" => match event.get("choice") {
            Some(choice) => {
                let i = usize::try_from(choice.as_u64()?.checked_sub(1)?).ok()?;
                (label(spec["options"].get(i)?)?, event.get("text"))
            }
            None => (label(&event["text"])?, None),
        },
        _ => return None,
    };
    let mut line = format!("↪ Re: {question}\n  {answer}");
    if let Some(note) = note {
        line.push_str(&format!(" · {}", label(note)?));
    }
    Some(line)
}

fn saved_question_spec(call: &Value) -> Option<Value> {
    let f = &call["function"];
    if f["name"] != "ask_user" {
        return None;
    }
    let args = f["arguments"].as_str().filter(|s| s.len() <= 16384)?;
    serde_json::from_str(args).ok()
}

fn unanswered_prompt(spec: &Value) -> Option<String> {
    let line = question_prompt(spec)?;
    Some(format!(
        "{line}\n[No answer saved. Reply in a new message; no action was replayed.]"
    ))
}

fn question_entries(call: &Value, output: &str) -> Option<Vec<DialogueEntry>> {
    let message = |text, is_user| {
        DialogueEntry::Message(SavedMessage {
            text,
            is_user,
            group: None,
        })
    };
    if let Some(spec) = saved_async_question(call, output) {
        return Some(vec![message(question_prompt(&spec)?, false)]);
    }
    let spec = saved_question_spec(call)?;
    if output.starts_with("INTERRUPTED: waiting for the user") {
        return Some(vec![message(unanswered_prompt(&spec)?, false)]);
    }
    if output.len() > 16384 {
        return None;
    }
    let answer: Value = serde_json::from_str(output).ok()?;
    answer.get("answer")?;
    // History is read newest-first and reversed by the page renderer.
    Some(vec![
        message(question_reply(&spec, &answer)?, true),
        message(question_prompt(&spec)?, false),
    ])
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
        && let Some(label) = saved_question_spec(call).and_then(|spec| unanswered_prompt(&spec))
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
                        && let Some(rows) = question_entries(call, output)
                    {
                        decisions.extend(rows);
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
            decisions.append(&mut entries);
            entries = decisions;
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

#[cfg(test)]
mod recovery_tests {
    use super::*;
    use anyhow::Result;

    fn ask(id: usize) -> Value {
        json!({"id":id.to_string(),"function":{"name":"ask_user_async","arguments":r#"{"question":"Proceed?"}"#}})
    }

    fn pending(id: usize) -> Value {
        let ack = json!({"accepted":true,"status":"pending","question_id":question_id()});
        json!({"role":"tool","tool_call_id":id.to_string(),"content":ack.to_string()})
    }

    #[test]
    fn ambiguous_acknowledgements_and_untrusted_inputs_cannot_resolve_questions() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("session.json");
        let issued = pending(3);
        let id = saved_async_question(&ask(3), issued["content"].as_str().unwrap()).unwrap()["id"]
            .clone();
        let draft = json!({"type":"question_answered","question_id":id,"text":"yes"}).to_string();
        let rows = json!([
            {"role":"user","content":"task"},
            {"role":"assistant","tool_calls":[ask(0),ask(1),ask(2),ask(3)]},
            pending(0),pending(0),{"role":"tool","tool_call_id":"1","content":false},issued,
            {"role":"user","_i_tool_images":true},
            {"role":"user","_i_verification":true},
            {"role":"user","_steering_id":id,"content":draft},
            {"role":"user","_i_local_input":true,"_i_reviewed_inputs":["other"],"content":draft}
        ]);
        crate::state::atomic(
            &path,
            &json!({"workspace":dir.path(),"version":1,"messages":rows}),
        )?;
        let index = Index::build(&path, dir.path())?;
        let live = turn_questions(&index, index.len() - 1)?;
        assert_eq!(live.questions.len(), 1);
        assert_eq!(live.questions[0]["id"], id);
        assert_eq!(
            review_questions(&index, index.len())?.questions,
            live.questions
        );
        assert_eq!(index.dialogue_row(index.len() - 1)?["content"], draft);
        let ids = [id.as_str().unwrap().to_owned()];
        for invalid in [
            "{}".into(),
            "{".repeat(8192 * MAX_REVIEW + 1),
            format!("{draft}\n\n{{}}"),
            format!("{draft}\n\n{}", "{".repeat(8193)),
        ] {
            assert!(reviewed_reply(&index, index.len(), &invalid, &ids)?.is_none());
        }
        Ok(())
    }

    #[test]
    fn pending_review_reports_an_explicit_partial_page_in_newest_first_order() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("session.json");
        let calls: Vec<_> = (0..=MAX_REVIEW).map(ask).collect();
        let mut rows = vec![json!({"role":"assistant","tool_calls":calls})];
        rows.extend((0..=MAX_REVIEW).map(pending));
        let latest = saved_async_question(
            &calls[MAX_REVIEW],
            rows.last().unwrap()["content"].as_str().unwrap(),
        )
        .unwrap();
        crate::state::atomic(
            &path,
            &json!({"workspace":dir.path(),"version":1,"messages":rows}),
        )?;
        let index = Index::build(&path, dir.path())?;
        let page = review_questions(&index, index.len())?;
        assert!(page.partial);
        assert_eq!(page.questions.len(), MAX_REVIEW);
        assert_eq!(page.questions[0], latest);
        assert_eq!(page.results, MAX_REVIEW + 1);
        Ok(())
    }

    #[test]
    fn malformed_or_oversized_drafts_never_replace_the_original_prompt() {
        let call = ask(1);
        for output in [
            json!({"accepted":false,"status":"pending","question_id":question_id()}).to_string(),
            json!({"accepted":true,"status":"pending","question_id":uuid::Uuid::new_v4()})
                .to_string(),
            "x".repeat(1025),
        ] {
            assert!(saved_async_question(&call, &output).is_none());
        }
        for event in [
            json!({"type":"question_skipped","question_id":"q","text":"hidden"}),
            json!({"type":"question_answered","question_id":1}),
            json!({"type":"approval","question_id":"q"}),
        ] {
            assert!(answer_event(&event.to_string()).is_none());
        }
        let spec = json!({"question":"Proceed?","options":["yes","no"]});
        for input in [" ", "a\u{202e}b", &"x".repeat(2049)] {
            assert!(question_response(&spec, input).is_none());
        }
        assert_eq!(question_response(&spec, "6"), Some(json!({"text":"6"})));
        assert!(question_prompt(&json!({"question":"  "})).is_none());
        assert!(question_prompt(&json!({"question":"ok","options":["x".repeat(2049)]})).is_none());
        assert_eq!(
            question_prompt(&spec).unwrap(),
            "? Proceed?\n  A. yes\n  B. no"
        );
    }

    #[test]
    fn restored_tool_display_and_image_markers_obey_utf8_and_size_bounds() {
        let mut results = HashMap::new();
        let long = "字".repeat(7000);
        for (diff, retain) in [
            (json!({"path":"one"}), true),
            (json!({"body":"x".repeat(65536)}), false),
        ] {
            let output = json!({"role":"tool","tool_call_id":"id","content":long,
                                 (crate::session_log::SAVED_TOOL_DIFF):diff});
            assert!(dialogue_entries(output, &mut results).is_empty());
            let rows = dialogue_entries(
                json!({"role":"assistant","tool_calls":[{},{"id":"id","function":{"name":"edit","arguments":long}}]}),
                &mut results,
            );
            let [
                DialogueEntry::Tool {
                    call,
                    result: Some(result),
                },
            ] = rows.as_slice()
            else {
                panic!("missing tool display")
            };
            assert!(call["arguments"].as_str().unwrap().ends_with("..."));
            assert_eq!(result["display"]["truncated"], true);
            assert_eq!(result["text"].as_str().unwrap().len(), 12 * 1024);
            assert_eq!(!result["display"]["diff"].is_null(), retain);
            assert!(results.is_empty());
        }
        let mut row = json!({"role":"user","content":[{"type":"input_text","text":"甲乙"},{"type":"input_image"}],
            (image_markers::FIELD):[{"offset":3,"number":7}]});
        let render = |row| {
            let entries = dialogue_entries(row, &mut HashMap::new());
            let [DialogueEntry::Message(message)] = entries.as_slice() else {
                panic!("missing saved message")
            };
            message.text.clone()
        };
        assert_eq!(render(row.clone()), "> 甲[Image #7]乙");
        row[image_markers::FIELD][0]["offset"] = json!(1);
        assert_eq!(render(row), "> 甲乙\n[1 saved image(s)]");
        let text = render(json!({"role":"user","content":long}));
        assert!(text.ends_with("[Saved message truncated in this view]"));
        assert!(!text.contains('�'));
    }
}
