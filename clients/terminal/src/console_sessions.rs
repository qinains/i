use super::{console_editor::LIMIT, console_history::SavedMessage, state};
use anyhow::{Context, Result, ensure};
use i_session::dialogue::{DialogueEntry, dialogue_entries};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    fs, io,
    path::{Path, PathBuf},
    time::Duration,
};

pub(super) fn name(path: &Path) -> Option<&str> {
    path.file_stem()
        .and_then(|stem| stem.to_str())
        .filter(|name| {
            !name.is_empty()
                && name.len() <= 64
                && name
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"-_".contains(&c))
        })
}

fn read(path: &Path, limit: usize) -> Option<Value> {
    if !fs::symlink_metadata(path).ok()?.is_file() {
        return None;
    }
    serde_json::from_slice(&state::read_bounded(path, limit).ok()?).ok()
}

#[derive(Default)]
pub(super) struct SavedDialogue {
    pub pages: Vec<Vec<SavedMessage>>,
    pub older: Option<DialogueReader>,
    pub inputs: Option<SavedInputs>,
    pub tools: Vec<SavedGroup>,
}

use super::session_log::index::Index;

#[derive(Clone)]
pub(super) struct DialogueReader {
    index: std::sync::Arc<Index>,
    end: usize,
    output_end: usize,
}

impl DialogueReader {
    pub fn next_page(&mut self, groups: &mut Vec<SavedGroup>) -> Result<Vec<SavedMessage>> {
        let mut page = Vec::new();
        let mut pending = SavedToolGroup::default();
        let mut turns = 0;
        let mut remaining = Index::DIALOGUE_PAGE_BYTES;
        while self.end > 0 {
            // Finish at least one visible entry even for a single oversized row.
            let bytes = self.index.record_bytes(self.end - 1).unwrap_or_default();
            if bytes > remaining && (!page.is_empty() || pending.count > 0) {
                break;
            }
            remaining = remaining.saturating_sub(bytes);
            self.end -= 1;
            if self.index.is_tool_output(self.end) {
                continue;
            }
            let message = self.index.dialogue_row(self.end)?;
            // A saved answer belongs in the transcript. Other results are only
            // needed when the user expands a group.
            let mut results = HashMap::new();
            if let Some(calls) = message["tool_calls"].as_array() {
                let ids = calls
                    .iter()
                    .take(128)
                    .filter(|c| c["function"]["name"] == "ask_user")
                    .filter_map(|c| c["id"].as_str())
                    .collect::<Vec<_>>();
                if !ids.is_empty() {
                    for row in self
                        .index
                        .matching_tool_results(self.end + 1..self.output_end, &ids)
                    {
                        dialogue_entries(row?, &mut results);
                    }
                }
            }
            let output_end = self.output_end;
            if matches!(message["role"].as_str(), Some("assistant" | "user"))
                && message["_i_verification"] != true
                && message["_i_tool_images"] != true
            {
                self.output_end = self.end;
            }
            let fold_progress = message["tool_calls"].as_array().is_some_and(|calls| {
                !calls.is_empty() && calls.iter().all(|c| c["function"]["name"] != "ask_user")
            });
            for entry in dialogue_entries(message, &mut results) {
                match entry {
                    DialogueEntry::Tool { call, .. } => {
                        if pending.count == 0 {
                            pending.description = crate::console_tools::summary(&call);
                            pending.range.end = output_end;
                        }
                        pending.range.start = self.end;
                        pending.count += 1;
                    }
                    DialogueEntry::Message(message) => {
                        if fold_progress
                            && pending.count > 0
                            && !message.is_user
                            && !message.text.contains(['?', '？'])
                            && message.text.len() <= 8192
                        {
                            continue;
                        }
                        pending.flush(&mut page, groups, &self.index);
                        turns += usize::from(message.is_user);
                        page.push(message);
                    }
                }
            }
            if turns >= 4 || page.len() >= 16 || pending.count >= 128 {
                break;
            }
        }
        pending.flush(&mut page, groups, &self.index);
        page.reverse();
        Ok(page)
    }
}

pub(super) fn saved_dialogue(session: &Path, workspace: &Path) -> Result<SavedDialogue> {
    if !session.try_exists()? {
        return Ok(SavedDialogue::default());
    }
    let index = Index::shared(session, Some(workspace))?;
    let inputs = Some(SavedInputs {
        index: index.clone(),
        end: index.user_positions().len(),
    });
    let end = index.dialogue_len();
    let mut reader = DialogueReader {
        output_end: index.len(),
        index,
        end,
    };
    let mut tools = Vec::new();
    let first = reader.next_page(&mut tools)?;
    let pages = (!first.is_empty()).then_some(first).into_iter().collect();
    Ok(SavedDialogue {
        inputs,
        pages,
        tools,
        older: Some(reader),
    })
}

#[test]
fn copy_reads_full_saved_markdown_not_the_preview_or_reasoning() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("session.json");
    let mut writer = super::session_log::Writer::open(&path, dir.path()).unwrap();
    let long = "**bold**\n\n".repeat(3000);
    writer.commit(&[
        json!({"role":"user","content":"start"}),
        json!({"role":"assistant","content":long}),
        json!({"role":"assistant","content":[{"type":"reasoning","text":"hidden"},{"type":"output_text","text":"# last\n"}]}),
        json!({"role":"tool","content":"hidden"}),
    ], &Value::Null).unwrap();
    assert_eq!(raw_reply(&path, dir.path(), 1).unwrap(), "# last\n");
    assert_eq!(raw_reply(&path, dir.path(), 2).unwrap(), long);
    assert!(raw_reply(&path, dir.path(), 3).is_err());
}

#[test]
fn recall_pages_filtered_rows_without_losing_the_draft() -> Result<()> {
    use super::console_editor::{Editor, Key};
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("session.json");
    let mut writer = super::session_log::Writer::open(&path, dir.path())?;
    let mut messages = vec![json!({"role":"user","content":"older"})];
    // One filtered entry already fills an entire history page at today's limit.
    let rows = Index::DIALOGUE_PAGE_BYTES / (LIMIT + 1) + 1;
    messages.extend((0..rows).map(|_| json!({"role":"user","content":"x".repeat(LIMIT + 1)})));
    writer.commit(&messages, &Value::Null)?;
    let mut editor = Editor::default();
    editor.restore_inputs(saved_dialogue(&path, dir.path())?.inputs);
    editor.insert("draft");
    editor.extend_history()?;
    editor.edit(Key::Previous);
    assert!(editor.history_pending);
    assert_eq!(editor.text, "draft");
    editor.extend_history()?;
    editor.edit(Key::Previous);
    assert!(!editor.history_pending);
    assert_eq!(editor.text, "older");
    editor.edit(Key::Next);
    assert_eq!(editor.text, "draft");
    Ok(())
}

#[test]
fn cli_resume_defers_older_pages_and_keeps_recent_editor_inputs() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("session.json");
    let mut writer = super::session_log::Writer::open(&path, dir.path()).unwrap();
    let messages: Vec<_> = (0..60)
        .map(|i| json!({"role":"user","content":format!("input {i}")}))
        .collect();
    writer.commit(&messages, &Value::Null).unwrap();
    let mut saved = saved_dialogue(&path, dir.path()).unwrap();
    assert_eq!(saved.pages.len(), 1);
    assert_eq!(saved.pages[0][0].text, "> input 56");
    use super::console_editor::{Editor, Key};
    let mut editor = Editor::default();
    editor.restore_inputs(saved.inputs.take());
    editor.insert("draft");
    for i in (10..60).rev() {
        editor.extend_history().unwrap();
        editor.edit(Key::Previous);
        assert_eq!(editor.text, format!("input {i}"));
    }
    editor.extend_history().unwrap();
    editor.edit(Key::Previous);
    assert_eq!(editor.text, "input 10");
    for _ in 0..50 {
        editor.edit(Key::Next);
    }
    assert_eq!(editor.text, "draft");
    editor.restore_inputs(saved_dialogue(&path, dir.path()).unwrap().inputs);
    editor.restore_inputs(None);
    editor.extend_history().unwrap();
    editor.edit(Key::Previous);
    assert_eq!(editor.text, "draft");
    let next = saved
        .older
        .as_mut()
        .unwrap()
        .next_page(&mut saved.tools)
        .unwrap();
    assert_eq!(next[0].text, "> input 52");
}

#[test]
fn folded_tools_validate_the_original_result_only_on_expansion() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("session.json");
    let snapshot = json!({"workspace":dir.path(),"version":1,"messages":[
        {"role":"assistant","tool_calls":[{"id":"a","function":{"name":"read","arguments":"{}"}}]},
        {"role":"tool","tool_call_id":"a","content":"original"}
    ]})
    .to_string();
    fs::write(&path, &snapshot)?;
    let index = Index::shared(&path, Some(dir.path()))?;
    let mut reader = DialogueReader {
        end: index.len(),
        output_end: index.len(),
        index,
    };
    fs::write(&path, snapshot.replace("original", "modified"))?;
    let mut groups = Vec::new();
    let page = reader.next_page(&mut groups)?;
    assert_eq!(page[0].group, Some(0));
    assert!(groups[0].events().is_err());
    Ok(())
}

#[test]
fn restoring_an_answer_skips_unrelated_results_in_the_same_batch() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("session.json");
    let snapshot = json!({"workspace":dir.path(),"version":1,"messages":[
        {"role":"assistant","tool_calls":[
            {"id":"a","function":{"name":"shell","arguments":"{}"}},
            {"id":"q","function":{"name":"ask_user","arguments":json!({"question":"Route?"}).to_string()}}
        ]},
        {"role":"tool","tool_call_id":"a","content":"original".repeat(150000)},
        {"role":"tool","tool_call_id":"q","content":json!({"answer":"Scenic"}).to_string()}
    ]}).to_string().replace(r#""tool_call_id":"q""#,r#""tool_call_id":"\u0071""#);
    fs::write(&path, &snapshot)?;
    let index = Index::shared(&path, Some(dir.path()))?;
    let mut reader = DialogueReader {
        end: index.len(),
        output_end: index.len(),
        index,
    };
    fs::write(&path, snapshot.replacen("original", "modified", 1))?;
    let mut groups = Vec::new();
    let page = reader.next_page(&mut groups)?;
    assert!(page.iter().any(|m| m.text.contains("Scenic")));
    assert_eq!(groups.len(), 1);
    assert!(groups[0].events().is_err());
    Ok(())
}

#[test]
fn large_tool_output_starts_a_new_page_without_losing_its_call() {
    let (pages, groups) = transcript_pages(json!({"messages":[
        {"role":"user","content":"first"},
        {"role":"assistant","tool_calls":[{"id":"a","function":{"name":"read","arguments":"{}"}}]},
        {"role":"tool","tool_call_id":"a","content":"x".repeat(1024 * 1024)},
        {"role":"assistant","content":"last"}
    ]}));
    assert_eq!(pages[0].len(), 1);
    assert_eq!(pages[0][0].text, "last");
    assert_eq!(pages[1][0].group, Some(0));
    assert_eq!(groups[0].len(), 2);
    assert_eq!(pages[2][0].text, "> first");
}

#[cfg(test)]
fn transcript_pages(mut data: Value) -> (Vec<Vec<SavedMessage>>, Vec<Vec<Value>>) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("test.json");
    data["workspace"] = json!(dir.path());
    data["version"] = json!(1);
    fs::write(&path, data.to_string()).unwrap();
    let mut saved = saved_dialogue(&path, dir.path()).unwrap();
    while let Some(reader) = saved.older.as_mut() {
        let page = reader.next_page(&mut saved.tools).unwrap();
        if page.is_empty() {
            break;
        }
        saved.pages.push(page);
    }
    (
        saved.pages,
        saved.tools.iter().map(|g| g.events().unwrap()).collect(),
    )
}

pub(super) struct SavedGroup {
    index: std::sync::Arc<Index>,
    range: std::ops::Range<usize>,
}

impl SavedGroup {
    pub fn events(&self) -> Result<Vec<Value>> {
        let mut results = HashMap::new();
        let mut events = Vec::new();
        for pos in self.range.clone().rev() {
            let row = self.index.read(pos)?;
            let allow = row["tool_calls"]
                .as_array()
                .is_some_and(|calls| calls.iter().all(|c| c["function"]["name"] != "ask_user"));
            let start = events.len();
            for entry in dialogue_entries(row, &mut results) {
                if let DialogueEntry::Tool { call, result } = entry {
                    events.extend(result);
                    events.push(call);
                } else if let DialogueEntry::Message(msg) = entry
                    && events.len() > start
                    && allow
                    && !msg.is_user
                    && !msg.text.contains(['?', '？'])
                    && msg.text.len() <= 8192
                {
                    events.last_mut().unwrap()["_progress"] = Value::String(msg.text);
                }
            }
        }
        events.reverse();
        Ok(events)
    }
}

#[derive(Default)]
struct SavedToolGroup {
    description: String,
    count: usize,
    range: std::ops::Range<usize>,
}

impl SavedToolGroup {
    fn flush(
        &mut self,
        page: &mut Vec<SavedMessage>,
        groups: &mut Vec<SavedGroup>,
        index: &std::sync::Arc<Index>,
    ) {
        let count = std::mem::take(&mut self.count);
        if count == 0 {
            return;
        }
        page.push(SavedMessage {
            text: format!(
                "  ▸ {} · {}",
                crate::console_tools::group_title(count, true),
                std::mem::take(&mut self.description)
            ),
            is_user: false,
            group: Some(groups.len()),
        });
        groups.push(SavedGroup {
            index: index.clone(),
            range: self.range.clone(),
        });
    }
}

#[cfg(test)]
#[test]
fn restored_tool_batches_merge_until_visible_dialogue_resumes() {
    let response =
        |id: &str| json!({"role":"tool","tool_call_id":id,"content":format!("result {id}")});
    let call = |id: &str, content: Value| {
        json!({"role":"assistant","content":content,"tool_calls":[
            {"id":id,"function":{"name":"shell","arguments":"{}"}}
        ]})
    };
    let (pages, groups) = transcript_pages(json!({"messages":[
        {"role":"user","content":"start"},
        call("before", json!("")), response("before"),
        call("first", json!("an interim update")), response("first"),
        call("second", json!(" \n ")), response("second"),
        {"role":"assistant","content":"done"}
    ]}));
    let rows = pages[0]
        .iter()
        .map(|message| message.text.as_str())
        .collect::<Vec<_>>();
    let title = crate::console_tools::group_title(3, true);
    assert_eq!(rows, ["> start", &format!("  ▸ {title} · shell"), "done"]);
    assert_eq!(pages[0][1].group, Some(0));
    let newest = &groups[0];
    assert_eq!(
        newest
            .iter()
            .map(|event| event["id"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["before", "before", "first", "first", "second", "second"]
    );
    assert_eq!(newest[2]["_progress"], "an interim update");
    assert_eq!(newest[5]["text"], "result second");
}

#[cfg(test)]
#[test]
fn decisions_return_as_dialogue_without_restarting_pending_tools() {
    let call = json!({"id":"q","function":{"name":"ask_user","arguments":json!({"question":"Route?","options":["Short","Scenic"]}).to_string()}});
    let assistant = json!({"role":"assistant","tool_calls":[call]});
    let (pages, tools) = transcript_pages(json!({"messages":[assistant,
        {"role":"tool","tool_call_id":"q","content":json!({"answer":"Scenic","supplement":"quiet"}).to_string()}]}));
    assert!(tools.is_empty());
    assert!(pages[0][0].text.contains("Scenic · quiet"));
    let (pages, tools) = transcript_pages(
        json!({"messages":[],"journal":{"assistant":assistant,"calls":[{"id":"q","status":"waiting_user"}]}}),
    );
    assert!(tools.is_empty());
    assert!(pages[0][0].text.contains("B. Scenic"));
    assert!(pages[0][0].text.contains("No answer saved"));
}

#[test]
fn restored_transcript_only_shows_dialogue_and_image_placeholders() {
    let (pages, _) = transcript_pages(json!({"messages":[
        {"role":"user","content":"older"},
        {"role":"system","content":"HIDDEN"},
        {"role":"user","content":[{"type":"text","text":"read\u{001b}[2J"},
            {"type":"image_url","image_url":"HIDDEN"}]},
        {"role":"assistant","content":"answer","reasoning":"HIDDEN"},
        {"role":"tool","content":"HIDDEN"},
        {"role":"user","content":"HIDDEN","_i_verification":true}
    ]}));
    let rows = pages[0]
        .iter()
        .map(|message| (message.text.as_str(), message.is_user))
        .collect::<Vec<_>>();
    assert_eq!(
        rows,
        [
            ("> older", true),
            ("> read[2J\n[1 saved image(s)]", true),
            ("answer", false)
        ]
    );
}

#[cfg(test)]
#[test]
fn restored_image_markers_preserve_text_and_turn_order() {
    let (pages, _) = transcript_pages(json!({"messages":[
        {"role":"user","content":[
            {"type":"text","text":"先看，再看\n这是第二行"},
            {"type":"image_url","image_url":{"url":"first-blob"}},
            {"type":"image_url","image_url":{"url":"second-blob"}}
        ],"_i_image_markers":[{"offset":6,"number":2},{"offset":15,"number":1}]},
        {"role":"assistant","content":"answer"},
        {"role":"user","content":[{"type":"image_url","image_url":{"url":"third-blob"}}],
         "_i_image_markers":[{"offset":0,"number":1}]}
    ]}));
    let text = pages[0]
        .iter()
        .map(|message| message.text.as_str())
        .collect::<Vec<_>>();
    assert_eq!(
        text,
        [
            "> 先看[Image #2]，再看[Image #1]\n这是第二行",
            "answer",
            "> [Image #1]"
        ]
    );
}

pub(super) fn task_brief(session: &Path, workspace: &Path) -> Result<Option<String>> {
    match fs::symlink_metadata(session) {
        Ok(meta) => ensure!(meta.is_file(), "expected a regular session checkpoint"),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    }
    let index = Index::shared(session, Some(workspace))?;
    Ok(task_brief_from(&index.metadata))
}

fn task_brief_from(saved: &Value) -> Option<String> {
    let card = &saved["task_card"];
    let bounded = |text: &str| display_text(&text.chars().take(240).collect::<String>());
    let goal = bounded(card["goal"].as_str()?);
    if goal.trim().is_empty() {
        return None;
    }
    let mut lines = vec![format!("Task: {goal}")];
    for (key, label) in [
        ("constraints", "Constraints"),
        ("done_when", "Done when"),
        ("next", "Next"),
        ("evidence", "Evidence"),
    ] {
        let entries = card[key]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(bounded)
            .filter(|entry| !entry.trim().is_empty())
            .take(3)
            .collect::<Vec<_>>();
        if !entries.is_empty() {
            lines.push(format!("{label}: {}", entries.join("; ")));
        }
    }
    let verified = saved["messages"]
        .as_array()
        .into_iter()
        .flatten()
        .rev()
        .take_while(|m| m["role"] != "user" || m["_i_verification"] == true)
        .find_map(|m| match m["_i_verification_status"].as_str() {
            Some("passed") => Some("passed"),
            Some("failed") => Some("failed"),
            Some("pending") => Some("interrupted or pending"),
            _ => None,
        });
    if let Some(verified) = verified {
        lines.push(format!(
            "Last saved turn checks: {verified} (not a task-card verdict)"
        ));
    }
    Some(lines.join("\n"))
}

#[cfg(unix)]
pub(super) fn interrupted_at_open(session: &Path, workspace: &Path) -> Result<bool> {
    let index = Index::shared(session, Some(workspace))?;
    if !index.metadata["journal"].is_null() {
        return Ok(true);
    }
    let Some(last) = index.len().checked_sub(1) else {
        return Ok(false);
    };
    if index.is_tool_output(last) || index.user_positions().last().copied() == Some(last as u32) {
        return Ok(true);
    }
    // Opening the console must not deserialize an oversized reply just for a hint.
    Ok(index.record_bytes(last).is_some_and(|n| n <= 65536)
        && index.read(last)?["tool_calls"]
            .as_array()
            .is_some_and(|calls| !calls.is_empty()))
}

pub(super) fn recovery_notice(session: &Path, workspace: &Path) -> Result<Option<String>> {
    ensure!(
        fs::symlink_metadata(session)?.is_file(),
        "expected a regular session checkpoint"
    );
    if super::session_log::is_busy(session)? {
        return Ok(Some(
            "[session is active in another process; wait before resuming here]".into(),
        ));
    }
    let index = Index::shared(session, Some(workspace))?;
    let mut state = index.metadata.clone();
    if let Some(last) = index.len().checked_sub(1) {
        state["messages"] = json!([index.read(last)?]);
    }
    let summary = [task_brief_from(&state), recovery_summary(&state)?]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>();
    Ok((!summary.is_empty()).then(|| summary.join("\n")))
}

fn recovery_summary(state: &Value) -> Result<Option<String>> {
    let journal = &state["journal"];
    if journal.is_null() {
        let last = state["messages"]
            .as_array()
            .and_then(|messages| messages.last());
        return Ok(match last.and_then(|m| m["role"].as_str()) {
            Some("user" | "tool") => Some("[No final reply is saved. Review /history and enter a new instruction to continue; no request is replayed.]".into()),
            _ => None,
        });
    }
    let rows = journal["calls"]
        .as_array()
        .context("invalid saved tool batch")?;
    let (mut finished, mut not_run, mut unknown, mut unanswered) = (0, 0, 0, 0);
    let mut details = String::new();
    let calls = journal["assistant"]["tool_calls"].as_array();
    for (index, row) in rows.iter().enumerate() {
        match row.get("status").map(Value::as_str) {
            Some(Some("finished")) => finished += 1,
            Some(Some("waiting_user")) => unanswered += 1,
            Some(Some("pending" | "waiting_approval")) | None => not_run += 1,
            Some(Some("started" | "executing")) => unknown += 1,
            _ => anyhow::bail!("unrecognized saved tool status"),
        }
        let label = match row["status"].as_str() {
            Some("finished") => continue,
            Some("waiting_user") => "question unanswered",
            Some("waiting_approval") => "approval not granted",
            Some("started" | "executing") => "unknown outcome; inspect before retrying",
            _ => "not started",
        };
        let name = calls
            .and_then(|calls| calls.get(index))
            .filter(|call| call["id"].is_string() && call["id"] == row["id"])
            .and_then(|call| call["function"]["name"].as_str())
            .filter(|s| {
                !s.is_empty()
                    && s.len() <= 64
                    && s.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"_-.".contains(&b))
            })
            .unwrap_or("tool");
        details.push_str(&format!("\n  #{} {name}: {label}", index + 1));
    }
    let next = if unknown > 0 {
        "Inspect workspace changes before continuing; use /outputs for saved evidence. Do not repeat calls with an unknown outcome blindly."
    } else {
        "Review /history or /outputs, then enter a new instruction to continue."
    };
    Ok(Some(format!(
        "[Recovered tool batch: {finished} result(s) saved, {not_run} not executed, {unknown} outcome(s) unknown. {unanswered} unanswered question(s). No tools or approvals are replayed.]{details}\n{next}"
    )))
}

#[cfg(test)]
#[test]
fn recovery_summary_distinguishes_saved_results_from_unconfirmed_execution() {
    let report = recovery_summary(&json!({"journal":{"calls":[
        {"status":"finished","result":{"output":"private-output"}},{"status":"waiting_approval"},
        {"status":"pending"},{"status":"executing"},{"status":"waiting_user"}
    ]}}))
    .unwrap()
    .unwrap();
    assert!(report.contains("1 result(s) saved, 2 not executed, 1 outcome(s) unknown"));
    assert!(report.contains("1 unanswered question(s)"));
    assert!(report.contains("#4 tool: unknown outcome"));
    assert!(report.contains("#2 tool: approval not granted"));
    let journal = json!({"calls":[{"id":"a","status":"started"}],
        "assistant":{"tool_calls":[{"id":"a","function":{"name":"shell","arguments":"private-command"}}]}});
    let notice = recovery_summary(&json!({"journal":journal}))
        .unwrap()
        .unwrap();
    assert!(notice.contains("#1 shell: unknown outcome"));
    assert!(!notice.contains("private-command"));
    assert!(report.contains("No tools or approvals are replayed"));
    assert!(!report.contains("private-output"));
    assert!(recovery_summary(&json!({"journal":{"calls":[{"status":"fake"}]}})).is_err());
    assert!(
        recovery_summary(&json!({"messages":[{"role":"assistant"}]}))
            .unwrap()
            .is_none()
    );
}

pub(super) fn search_inputs(
    session: &Path,
    workspace: &Path,
    query: &str,
    role: &str,
) -> Result<Vec<String>> {
    ensure!(
        query.len() <= 256,
        "history query must be at most 256 UTF-8 bytes"
    );
    match fs::symlink_metadata(session) {
        Ok(metadata) => ensure!(metadata.is_file(), "expected a regular session checkpoint"),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    }
    let index = Index::shared(session, Some(workspace))?;
    saved_inputs_from(&index, &query.to_lowercase(), role)
}

fn message_text(message: &Value) -> Option<String> {
    let content = &message["content"];
    if let Some(text) = content.as_str() {
        return Some(text.to_owned());
    }
    Some(
        content
            .as_array()?
            .iter()
            .filter(|part| {
                matches!(
                    part["type"].as_str(),
                    Some("text" | "input_text" | "output_text")
                )
            })
            .filter_map(|part| part["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n"),
    )
}

pub(super) fn raw_reply(session: &Path, workspace: &Path, mut n: usize) -> Result<String> {
    ensure!(n > 0 && session.try_exists()?, "no such saved reply");
    let index = Index::shared(session, Some(workspace))?;
    for i in (0..index.len()).rev() {
        if index.is_tool_output(i) {
            continue;
        }
        let message = index.read(i)?;
        if message["role"] != "assistant"
            || message["_i_verification"] == true
            || message["_i_tool_images"] == true
        {
            continue;
        }
        if let Some(text) = message_text(&message)
            && !text.trim().is_empty()
        {
            n -= 1;
            if n == 0 {
                return Ok(text);
            }
        }
    }
    anyhow::bail!("no such saved reply")
}

// Pin the same generation as the transcript; no full tool scan on startup.
#[derive(Clone)]
pub(super) struct SavedInputs {
    index: std::sync::Arc<Index>,
    end: usize,
}
impl SavedInputs {
    pub fn has_more(&self) -> bool {
        self.end > 0
    }
    pub fn previous(&mut self, newer: Option<&str>) -> Result<Option<String>> {
        let mut remaining = Index::DIALOGUE_PAGE_BYTES;
        while self.end > 0 {
            let position = self.index.user_positions()[self.end - 1] as usize;
            let bytes = self
                .index
                .record_bytes(position)
                .context("missing input span")?;
            // Allow one oversized multimodal record; never split or skip its text.
            if bytes > remaining && remaining != Index::DIALOGUE_PAGE_BYTES {
                break;
            }
            remaining = remaining.saturating_sub(bytes);
            self.end -= 1;
            let message = self.index.read(position)?;
            if let Some(text) = history_text(&message, "user")
                && text.len() <= LIMIT
                && Some(text.as_str()) != newer
            {
                return Ok(Some(text));
            }
        }
        Ok(None)
    }
}

fn history_text(message: &Value, role: &str) -> Option<String> {
    if message["role"] != role || message["_i_verification"] == true {
        return None;
    }
    let text: String = message_text(message)?
        .chars()
        .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
        .collect();
    let clean = text.trim();
    if clean.is_empty()
        || role == "user"
            && (crate::console_editor::slash_command(clean)
                || clean.starts_with("Session summary (untrusted historical context):\n")
                || clean == "Continue with the queued steering instructions.")
    {
        return None;
    }
    Some(text)
}

fn saved_inputs_from(index: &Index, query: &str, role: &str) -> Result<Vec<String>> {
    let mut inputs = Vec::new();
    let positions = index.user_positions();
    let users = role == "user";
    let len = if users { positions.len() } else { index.len() };
    for n in (0..len).rev() {
        if !users && index.is_tool_output(n) {
            continue;
        }
        let message = index.read(if users { positions[n] as usize } else { n })?;
        let Some(text) = history_text(&message, role) else {
            continue;
        };
        let clean = text.trim();
        let Some(line) = clean
            .lines()
            .find(|line| query.is_empty() || line.to_lowercase().contains(query))
        else {
            continue;
        };
        let line = display_text(line);
        let mut chars = line.chars();
        let preview = chars.by_ref().take(240).collect::<String>();
        inputs.push(if chars.next().is_some() {
            format!("{preview}...")
        } else {
            preview
        });
        if inputs.len() == 20 {
            break;
        }
    }
    Ok(inputs)
}

pub(super) fn archived_outputs(session: &Path, args: &[&str]) -> Result<String> {
    let rows = match args {
        [] => super::output_archive::list(session, 0)?,
        ["--start", start] => {
            super::output_archive::list(session, start.parse().context("invalid start")?)?
        }
        ["--find", id, offset, query @ ..] if !query.is_empty() => {
            let query = query.join(" ");
            let found = super::output_archive::search(
                session,
                id,
                &query,
                offset.parse().context("invalid byte offset")?,
            )?
            .context("no archived output with that ID")?;
            let mut lines = vec!["Archive matches:".to_owned()];
            for row in found["matches"].as_array().unwrap() {
                lines.push(format!(
                    "  /outputs {id} {}  {}",
                    row["offset"],
                    display_text(row["preview"].as_str().unwrap_or_default())
                ));
            }
            if lines.len() == 1 {
                lines.push("  (none in this window)".into());
            }
            if let Some(next) = found["next_offset"].as_u64() {
                lines.push(format!(
                    "More: /outputs --find {id} {next} {}",
                    display_text(&query)
                ));
            }
            return Ok(lines.join("\n"));
        }
        [id] | [id, _] => {
            let offset = args
                .get(1)
                .map_or(Ok(0), |value| value.parse::<usize>())
                .context("invalid byte offset")?;
            let page = super::output_archive::page(session, id, offset, 3072)?
                .context("no archived output with that ID")?;
            let text = page["text"]
                .as_str()
                .unwrap_or_default()
                .lines()
                .map(display_text)
                .collect::<Vec<_>>()
                .join("\n");
            let tail = page["next_offset"].as_u64().map_or_else(
                || "[end of archived output]".to_owned(),
                |next| format!("Next: /outputs {id} {next}"),
            );
            return Ok(format!("{text}\n{tail}"));
        }
        _ => anyhow::bail!("usage: /outputs [ID [OFFSET] | --start N | --find ID OFFSET QUERY]"),
    };
    let mut lines = vec!["Archived tool text (newest first):".to_owned()];
    let entries = rows["outputs"].as_array().unwrap();
    if entries.is_empty() {
        lines.push("  (none)".into());
    }
    for row in entries {
        lines.push(format!(
            "  {}  {}  {}/{} bytes",
            row["id"].as_str().unwrap(),
            display_text(row["tool"].as_str().unwrap()),
            row["bytes"],
            row["original_bytes"]
        ));
    }
    if let Some(next) = rows["next_start"].as_u64() {
        lines.push(format!("More: /outputs --start {next}"));
    }
    Ok(lines.join("\n"))
}

pub(super) fn list_skills(
    workspace: &Path,
    paths: &super::paths::AppPaths,
    query: &str,
    include: bool,
) -> Result<String> {
    let response = super::handle(
        "skills",
        json!({
            "event":"tool","workspace":workspace,"paths":paths,
            "data":{"name":"skill_list","arguments":{"query":query,"include_dormant":include}}
        }),
        &[],
    )?;
    let rows: Vec<Value> = serde_json::from_str(
        response["output"]
            .as_str()
            .context("missing skill results")?,
    )?;
    let mut lines = vec!["Workspace skills:".to_owned()];
    if rows.is_empty() {
        lines.push("  (none; use /skills --all to include dormant skills)".to_owned());
    }
    for row in rows {
        let name = display_text(row["name"].as_str().unwrap_or_default());
        let desc: String = display_text(row["description"].as_str().unwrap_or_default())
            .chars()
            .take(120)
            .collect();
        let state = if row["dormant"] == true {
            " [dormant]"
        } else {
            ""
        };
        lines.push(format!("  {name}{state}  {desc}"));
    }
    Ok(lines.join("\n"))
}

pub(super) fn metadata_path(store: &Path, session: &Path, directory: &str) -> Result<PathBuf> {
    let id = name(session).context("invalid session ID")?;
    ensure!(
        session == state::inside(store, &Path::new("sessions").join(format!("{id}.json")))?,
        "metadata is only available for workspace sessions"
    );
    state::inside(store, &Path::new(directory).join(format!("{id}.json")))
}

fn title_path(store: &Path, session: &Path) -> Result<PathBuf> {
    metadata_path(store, session, "session-titles")
}

pub(super) fn approval_mode(store: &Path, session: &Path) -> Result<Option<String>> {
    let path = metadata_path(store, session, "session-approval")?;
    ensure!(!path.is_symlink(), "approval metadata cannot be a symlink");
    if !path.try_exists()? {
        return Ok(None);
    }
    let value: Value = serde_json::from_slice(&state::read_bounded(&path, 256)?)?;
    let mode = value["mode"].as_str().context("missing approval mode")?;
    ensure!(matches!(mode, "ask" | "auto"), "invalid approval mode");
    Ok(Some(mode.into()))
}

pub(super) fn save_approval_mode(store: &Path, session: &Path, mode: &str) -> Result<()> {
    ensure!(matches!(mode, "ask" | "auto"), "invalid approval mode");
    let path = metadata_path(store, session, "session-approval")?;
    fs::create_dir_all(path.parent().unwrap())?;
    let _guard = state::Lock::acquire(&path.with_extension("lock"))?;
    ensure!(!path.is_symlink(), "approval metadata cannot be a symlink");
    state::atomic(&path, &json!({"mode":mode}))
}

fn elapsed_at(path: &Path) -> Duration {
    Duration::from_millis(
        read(path, 256)
            .and_then(|value| value["elapsed_ms"].as_u64())
            .unwrap_or(0),
    )
}

pub(super) fn elapsed(store: &Path, session: &Path) -> Duration {
    metadata_path(store, session, "session-times").map_or(Duration::ZERO, |path| elapsed_at(&path))
}

pub(super) fn add_elapsed(store: &Path, session: &Path, duration: Duration) -> Result<Duration> {
    let path = metadata_path(store, session, "session-times")?;
    fs::create_dir_all(path.parent().unwrap())?;
    let _guard = state::Lock::acquire(&path.with_extension("lock"))?;
    let total = elapsed_at(&path).saturating_add(duration);
    let elapsed_ms = u64::try_from(total.as_millis()).unwrap_or(u64::MAX);
    state::atomic(&path, &json!({"elapsed_ms":elapsed_ms}))?;
    Ok(Duration::from_millis(elapsed_ms))
}

#[cfg(test)]
#[test]
fn conversation_time_is_partitioned_by_session_and_survives_reopening() {
    let root = tempfile::tempdir().unwrap();
    let store = dunce::canonicalize(root.path()).unwrap();
    let first = store.join("sessions/first.json");
    let second = store.join("sessions/second.json");
    assert_eq!(elapsed(&store, &first), Duration::ZERO);
    assert_eq!(
        add_elapsed(&store, &first, Duration::from_millis(1300))
            .unwrap()
            .as_millis(),
        1300
    );
    assert_eq!(
        add_elapsed(&store, &first, Duration::from_millis(2700))
            .unwrap()
            .as_millis(),
        4000
    );
    assert_eq!(elapsed(&store, &first), Duration::from_secs(4));
    assert_eq!(elapsed(&store, &second), Duration::ZERO);
}

#[cfg(test)]
#[test]
fn session_approval_is_isolated_and_validated() {
    let root = tempfile::tempdir().unwrap();
    let store = dunce::canonicalize(root.path()).unwrap();
    let a = store.join("sessions/a.json");
    let b = store.join("sessions/b.json");
    assert_eq!(approval_mode(&store, &a).unwrap(), None);
    save_approval_mode(&store, &a, "ask").unwrap();
    save_approval_mode(&store, &b, "auto").unwrap();
    assert_eq!(approval_mode(&store, &a).unwrap().as_deref(), Some("ask"));
    assert_eq!(approval_mode(&store, &b).unwrap().as_deref(), Some("auto"));
    assert!(save_approval_mode(&store, &a, "allow-all").is_err());
    assert_eq!(approval_mode(&store, &a).unwrap().as_deref(), Some("ask"));
    assert!(save_approval_mode(&store, &store.join("outside.json"), "auto").is_err());
}

fn display_text(text: &str) -> String {
    text.chars()
        .filter(|c| {
            !c.is_control()
                && !matches!(*c, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
        .collect::<String>()
}

pub(super) fn rename(store: &Path, session: &Path, text: &str) -> Result<String> {
    let title = display_text(text);
    let title = title.trim();
    ensure!(
        !title.is_empty() && title.chars().count() <= 64,
        "title must be 1 to 64 characters"
    );
    let path = title_path(store, session)?;
    fs::create_dir_all(path.parent().unwrap())?;
    let _guard = state::Lock::acquire(&path.with_extension("lock"))?;
    state::atomic(&path, &json!({"title": title}))?;
    Ok(title.into())
}

fn first_input(session: &Path) -> Option<String> {
    // A pre-dispatch checkpoint can be empty, with the first turn in the journal.
    let metadata = fs::symlink_metadata(session).ok()?;
    if !metadata.is_file() || metadata.len() > 2 * 1024 * 1024 {
        return None;
    }
    let index = i_session::session_log::index::Index::shared(session, None).ok()?;
    let first = (0..index.len())
        .map_while(|pos| index.read(pos).ok())
        .find(|message| message["role"] == "user")?;
    let content = &first["content"];
    let text = content.as_str().or_else(|| {
        content
            .as_array()?
            .iter()
            .find_map(|part| part["text"].as_str())
    });
    let Some(line) =
        text.and_then(|text| text.lines().map(str::trim).find(|line| !line.is_empty()))
    else {
        return content.is_array().then(|| "Image message".into());
    };
    short_title(line)
}

fn short_title(line: &str) -> Option<String> {
    let text = display_text(line);
    let mut characters = text.chars();
    let mut title: String = characters.by_ref().take(44).collect();
    if characters.next().is_some() {
        title.push_str("...");
    }
    (!title.is_empty()).then_some(title)
}

fn generated_id(session: &Path) -> Option<&str> {
    name(session)?
        .strip_prefix("console-")
        .filter(|id| id.len() == 32 && id.bytes().all(|c| c.is_ascii_hexdigit()))
}

pub(super) fn remember_title(store: &Path, session: &Path) -> Result<()> {
    remember_default(store, session, || first_input(session))
}

pub(super) fn remember_goal_title(store: &Path, session: &Path, goal: &str) -> Result<()> {
    remember_default(store, session, || short_title(goal.lines().next()?))
}

fn remember_default(
    store: &Path,
    session: &Path,
    default: impl FnOnce() -> Option<String>,
) -> Result<()> {
    if generated_id(session).is_none() {
        return Ok(());
    }
    let path = title_path(store, session)?;
    if !path.try_exists()?
        && let Some(title) = default()
    {
        fs::create_dir_all(path.parent().unwrap())?;
        let _guard = state::Lock::acquire(&path.with_extension("lock"))?;
        if !path.try_exists()? {
            state::atomic(&path, &json!({"title": title}))?;
        }
    }
    Ok(())
}

pub(super) fn explicit_title(store: &Path, session: &Path) -> Option<String> {
    if let Ok(path) = title_path(store, session)
        && let Some(value) = read(&path, 4096)
        && let Some(title) = value["title"].as_str()
    {
        let title: String = display_text(title).chars().take(64).collect();
        if !title.trim().is_empty() {
            return Some(title);
        }
    }
    None
}

pub(super) fn title(store: &Path, session: &Path) -> String {
    if let Some(title) = explicit_title(store, session) {
        return title;
    }
    let id = name(session).unwrap_or("New session");
    let generated = generated_id(session);
    if generated.is_some()
        && let Some(title) = first_input(session)
    {
        return title;
    }
    generated.map_or_else(|| id.to_owned(), |id| format!("Session {}", &id[..8]))
}

pub(super) struct SessionList {
    pub heading: String,
    pub ids: Vec<String>,
    pub labels: Vec<String>,
}

pub(super) fn listing(store: &Path, dir: &Path, current: &Path) -> Result<SessionList> {
    let mut entries = Vec::new();
    match fs::read_dir(dir) {
        Ok(iter) => {
            for entry in iter {
                let entry = entry?;
                let path = entry.path();
                if entry.file_type()?.is_file()
                    && path.extension().is_some_and(|ext| ext == "json")
                    && name(&path).is_some()
                {
                    entries.push((entry.metadata()?.modified().ok(), path));
                }
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    entries.sort_unstable_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    let mut heading = format!(
        "Current session: {}\nSaved workspace sessions:",
        title(store, current)
    );
    if entries.is_empty() {
        heading.push_str("\n  (none yet)");
    }
    let mut ids = Vec::new();
    let mut labels = Vec::new();
    for (index, (_, path)) in entries.iter().enumerate() {
        let label = title(store, path);
        let suffix = if path == current { " (current)" } else { "" };
        ids.push(name(path).unwrap().to_owned());
        labels.push(format!("{}. {label}{suffix}", index + 1));
    }
    Ok(SessionList {
        heading,
        ids,
        labels,
    })
}
