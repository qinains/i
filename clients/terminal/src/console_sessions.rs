use super::{console_editor::LIMIT, console_history::SavedMessage, state};
use anyhow::{Context, Result, ensure};
use i_session::dialogue::{DialogueEntry, dialogue_entries};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    fs, io,
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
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
    pub origin: Option<String>,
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
                    .filter(|c| is_question(c))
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
            let fold_progress = message["tool_calls"]
                .as_array()
                .is_some_and(|calls| !calls.is_empty() && !calls.iter().any(is_question));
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
    let origin = fork_notice(&index.metadata["fork_origin"], session);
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
        origin,
        inputs,
        pages,
        tools,
        older: Some(reader),
    })
}

fn fork_notice(origin: &Value, session: &Path) -> Option<String> {
    let id = origin["parent"].as_str()?;
    let filename = format!("{id}.json");
    if name(Path::new(&filename))? != id {
        return None;
    }
    if let Some(graph) = origin["fleet"].as_str() {
        if name(Path::new(&format!("{graph}.json")))? != graph {
            return None;
        }
        return Some(format!(
            "Thread forked from {id} · Fleet {graph} #{} · attempt {}",
            origin["agent"].as_i64()?,
            origin["epoch"].as_i64()?
        ));
    }
    let folder = session.parent()?;
    let label = explicit_title(folder.parent()?, &folder.join(filename))
        .map_or_else(|| id.into(), |title| format!("{title} ({id})"));
    Some(format!(
        "Thread forked from {label} · {} messages",
        origin["through"].as_u64()?
    ))
}

#[test]
fn fork_notices_show_the_origin_without_following_arbitrary_paths() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dunce::canonicalize(dir.path())?;
    let path = root.join("sessions/thread.json");
    let origin = |id: &str| json!({"parent":id,"through":7});
    assert_eq!(
        fork_notice(&origin("project"), &path).as_deref(),
        Some("Thread forked from project · 7 messages")
    );
    rename(&root, &path.with_file_name("project.json"), "Plan")?;
    assert_eq!(
        fork_notice(
            &json!({"parent":"project","fleet":"work","agent":2,"epoch":1}),
            &path
        )
        .as_deref(),
        Some("Thread forked from project · Fleet work #2 · attempt 1")
    );
    assert_eq!(
        fork_notice(&origin("project"), &path).as_deref(),
        Some("Thread forked from Plan (project) · 7 messages")
    );
    for bad in ["../other", "a/b", "\x1b", "", &"a".repeat(65)] {
        assert!(fork_notice(&origin(bad), &path).is_none());
        let graph = json!({"parent":"project","fleet":bad,"agent":2,"epoch":1});
        assert!(fork_notice(&graph, &path).is_none());
    }
    Ok(())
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

fn is_question(call: &Value) -> bool {
    matches!(
        call["function"]["name"].as_str(),
        Some("ask_user" | "ask_user_async")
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
                .is_some_and(|calls| !calls.iter().any(is_question));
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

#[test]
fn restored_progress_never_swallows_questions_or_oversized_replies() {
    let boundary = "甲".repeat(2730) + "ab";
    let over = format!("{boundary}c");
    for (text, folded) in [
        ("continue?", false),
        ("继续？", false),
        (&boundary, true),
        (&over, false),
    ] {
        let (pages, groups) = transcript_pages(json!({"messages":[
            {"role":"assistant","content":text,"tool_calls":[
                {"id":"a","function":{"name":"read","arguments":"{}"}}]},
            {"role":"tool","tool_call_id":"a","content":"first result"},
            {"role":"assistant","content":"final","tool_calls":[]}
        ]}));
        let page = &pages[0];
        let index = usize::from(!folded);
        assert_eq!(page.len(), index + 2);
        if !folded {
            assert_eq!(page[0].text, text);
        }
        assert_eq!(page[index].group, Some(0));
        assert_eq!(page[index + 1].text, "final");
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0][0]["_progress"].as_str(), folded.then_some(text));
        assert_eq!(groups[0][1]["text"], "first result");
    }
}

#[test]
fn restored_pages_split_at_group_and_row_limits_without_losing_a_result() {
    let mut messages = vec![json!({"role":"user","content":"start"})];
    for id in 0..129 {
        messages.push(json!({"role":"assistant","tool_calls":[
            {"id":id.to_string(),"function":{"name":"read","arguments":"{}"}}]}));
        messages.push(
            json!({"role":"tool","tool_call_id":id.to_string(),"content":format!("result {id}")}),
        );
    }
    messages.extend((0..16).map(|id| json!({"role":"assistant","content":format!("note {id}")})));
    let (pages, groups) = transcript_pages(json!({"messages":messages}));
    assert_eq!(pages.iter().map(Vec::len).collect::<Vec<_>>(), [16, 1, 2]);
    assert_eq!(pages[0][0].text, "note 0");
    assert_eq!(pages[0][15].text, "note 15");
    assert_eq!(pages[1][0].group, Some(0));
    assert_eq!(pages[2][0].text, "> start");
    assert_eq!(pages[2][1].group, Some(1));
    assert_eq!(groups.iter().map(Vec::len).collect::<Vec<_>>(), [256, 2]);
    let pairs = groups.iter().rev().flat_map(|group| {
        let (pairs, remainder) = group.as_chunks::<2>();
        assert!(remainder.is_empty(), "unpaired tool call or result");
        pairs
    });
    for (id, [call, result]) in pairs.enumerate() {
        assert_eq!(call["id"], id.to_string());
        assert_eq!(result["id"], call["id"]);
        assert_eq!(result["text"], format!("result {id}"));
    }
}

#[cfg(test)]
#[test]
fn decisions_return_as_dialogue_without_restarting_pending_tools() {
    let call = json!({"id":"q","function":{"name":"ask_user","arguments":json!({"question":"Route?","options":["Short","Scenic"]}).to_string()}});
    let assistant = json!({"role":"assistant","tool_calls":[call]});
    let (pages, tools) = transcript_pages(json!({"messages":[assistant,
        {"role":"tool","tool_call_id":"q","content":json!({"answer":"Scenic","supplement":"quiet"}).to_string()}]}));
    assert!(tools.is_empty());
    assert_eq!(pages[0][0].text, "? Route?\n  A. Short\n  B. Scenic");
    assert!(!pages[0][0].is_user);
    assert_eq!(pages[0][1].text, "↪ Re: Route?\n  Scenic · quiet");
    assert!(pages[0][1].is_user);
    let (pages, tools) = transcript_pages(
        json!({"messages":[],"journal":{"assistant":assistant,"calls":[{"id":"q","status":"waiting_user"}]}}),
    );
    assert!(tools.is_empty());
    assert!(pages[0][0].text.contains("B. Scenic"));
    assert!(pages[0][0].text.contains("No answer saved"));
}

#[test]
fn async_question_and_reply_keep_their_places_around_independent_work() {
    let id = i_session::dialogue::question_id();
    let ack = json!({"accepted":true,"question_id":id,"status":"pending"});
    let spec = json!({"question":"Route?","options":["Short","Scenic"]});
    let answer = json!({"question_id":id,"type":"question_answered","choice":2,"text":"quiet"});
    let (pages, groups) = transcript_pages(json!({"messages":[
        {"role":"user","content":"start"},
        {"role":"assistant","tool_calls":[{"id":"a","function":{"name":"ask_user_async","arguments":spec.to_string()}}]},
        {"role":"tool","tool_call_id":"a","content":ack.to_string()},
        {"role":"assistant","tool_calls":[{"id":"b","function":{"name":"read","arguments":"{}"}}]},
        {"role":"tool","tool_call_id":"b","content":"checked"},
        {"role":"user","content":answer.to_string(),"_i_local_input":true,"_steering_id":id},
        {"role":"assistant","content":"done"}
    ]}));
    let rows = &pages[0];
    assert_eq!(rows.len(), 5);
    assert_eq!(rows[1].text, "? Route?\n  A. Short\n  B. Scenic");
    assert_eq!(rows[2].group, Some(0));
    assert_eq!(groups[0][0]["name"], "read");
    assert!(rows[3].is_user);
    assert!(rows[3].text.ends_with("↪ Re: Route?\n  Scenic · quiet"));
    assert_eq!(rows[4].text, "done");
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
    if index.metadata["task_card"].is_null() {
        return Ok(None);
    }
    task_brief_from(&index, &checkpoint_tail(&index)?)
}

const CHECKPOINT_HINT_BYTES: usize = 64 * 1024;

fn checkpoint_tail(index: &Index) -> Result<Value> {
    let Some(last) = index.len().checked_sub(1) else {
        return Ok(Value::Null);
    };
    if index.is_tool_output(last) {
        return Ok(json!({"role":"tool"}));
    }
    let small = index
        .record_bytes(last)
        .is_some_and(|n| n <= CHECKPOINT_HINT_BYTES);
    if index.user_positions().last().copied() == Some(last as u32)
        && (!small || index.metadata["task_card"].is_null())
    {
        return Ok(json!({"role":"user"}));
    }
    if small {
        index.read(last)
    } else {
        Ok(Value::Null)
    }
}

fn last_turn_checks(index: &Index, tail: &Value) -> Result<Option<&'static str>> {
    if tail["role"] == "assistant" && tail["_i_reply_state"] != "proposed" {
        return Ok(match tail["_i_verification_status"].as_str() {
            Some("passed") => Some("passed"),
            Some("failed") => Some("failed"),
            Some("pending") => Some("interrupted or pending"),
            _ => None,
        });
    }
    // The verifier appends a user-shaped diagnostic immediately after a failed reply.
    // Never search past a new instruction or treat feedback as a successful check.
    if tail["role"] == "user"
        && tail["_i_verification"] == true
        && tail["_i_verification_status"].is_null()
        && let Some(prev) = index.len().checked_sub(2)
        && !index.is_tool_output(prev)
        && let (Some(a), Some(b)) = (index.record_bytes(prev), index.record_bytes(prev + 1))
        && a.saturating_add(b) <= CHECKPOINT_HINT_BYTES
    {
        let reply = index.read(prev)?;
        if reply["role"] == "assistant"
            && reply["_i_reply_state"] != "proposed"
            && reply["_i_verification_status"] == "failed"
        {
            return Ok(Some("failed"));
        }
    }
    Ok(None)
}

fn task_brief_from(index: &Index, tail: &Value) -> Result<Option<String>> {
    let card = &index.metadata["task_card"];
    let bounded = |text: &str| display_text(&text.chars().take(240).collect::<String>());
    let goal = bounded(card["goal"].as_str().unwrap_or_default());
    if goal.trim().is_empty() {
        return Ok(None);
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
    if let Some(verified) = last_turn_checks(index, tail)? {
        lines.push(format!(
            "Last saved turn checks: {verified} (not a task-card verdict)"
        ));
    }
    Ok(Some(lines.join("\n")))
}

pub(super) fn interrupted_at_open(session: &Path, workspace: &Path) -> Result<bool> {
    let index = Index::shared(session, Some(workspace))?;
    interrupted(&index)
}

#[test]
fn recovery_summary_is_read_only_for_large_partial_and_locked_turns() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    for (name, last, warning) in [
        (
            "large",
            json!({"role":"assistant","content":"x".repeat(65537)}),
            None,
        ),
        (
            "partial",
            json!({"role":"user","content":"x".repeat(Index::DIALOGUE_PAGE_BYTES)}),
            Some("scan limited"),
        ),
        (
            "verification",
            json!({"role":"assistant","_i_verification_status":"pending"}),
            Some("Verification interrupted"),
        ),
        (
            "reply-before-seal",
            json!({"role":"assistant","_i_reply_state":"proposed","content":"private"}),
            Some("Final reply interrupted"),
        ),
        (
            "untracked",
            json!({"role":"assistant","tool_calls":[{"id":"s","function":{"name":"shell","arguments":"private"}}]}),
            Some("no execution journal"),
        ),
    ] {
        let session = root.join(format!("{name}.json"));
        let snapshot = json!({"version":1,"workspace":root,"messages":[last]}).to_string();
        fs::write(&session, &snapshot)?;
        assert_eq!(interrupted_at_open(&session, root)?, warning.is_some());
        let report = recovery_notice(&session, root)?;
        assert!(report.questions.is_empty());
        assert_eq!(report.partial, name == "partial");
        let summary = report.summary.unwrap_or_default();
        assert!(!summary.contains("private"));
        assert!(warning.map_or(summary.is_empty(), |text| summary.contains(text)));
        assert_eq!(fs::read_to_string(session)?, snapshot);
    }
    let session = root.join("active.json");
    let lock = i_session::session_lock::SessionLock::acquire(&session)?;
    let mut writer = super::session_log::Writer::open(&session, root)?;
    writer.commit(&[json!({"role":"user","content":"private"})], &Value::Null)?;
    let active = recovery_notice(&session, root)?;
    assert!(active.questions.is_empty());
    assert!(
        active
            .summary
            .unwrap()
            .contains("active in another process")
    );
    drop(writer);
    drop(lock);
    assert!(
        recovery_notice(&session, root)?
            .summary
            .unwrap()
            .contains("No final reply")
    );
    assert!(recovery_notice(root, root).is_err());
    Ok(())
}

fn interrupted(index: &Index) -> Result<bool> {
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
    if index
        .record_bytes(last)
        .is_none_or(|n| n > CHECKPOINT_HINT_BYTES)
    {
        return Ok(false);
    }
    let tail = index.read(last)?;
    Ok(tail["_i_reply_state"] == "proposed"
        || tail["_i_verification_status"] == "pending"
        || tail["tool_calls"]
            .as_array()
            .is_some_and(|calls| !calls.is_empty()))
}

#[derive(Default)]
pub(super) struct Recovery {
    pub summary: Option<String>,
    pub questions: Vec<Value>,
    pub partial: bool,
}

pub(super) fn reviewable_questions(session: &Path, workspace: &Path) -> Result<Recovery> {
    ensure!(
        fs::symlink_metadata(session)?.is_file() && !super::session_log::is_busy(session)?,
        "session is unavailable or active in another process"
    );
    let index = Index::shared(session, Some(workspace))?;
    let scan = i_session::dialogue::review_questions(&index, index.len())?;
    Ok(saved_questions(&index, scan))
}

// Inspect only the interrupted turn. Do not materialize unrelated tool output
// or import an unanswered question from a previous task.
pub(super) fn interrupted_questions(index: &Index) -> Result<Recovery> {
    if !interrupted(index)? {
        return Ok(Recovery::default());
    }
    let scan = i_session::dialogue::turn_questions(index, index.len())?;
    Ok(saved_questions(index, scan))
}

fn saved_questions(index: &Index, scan: i_session::dialogue::QuestionScan) -> Recovery {
    let mut recovery = Recovery::default();
    for detail in index.metadata["journal"]["details"]
        .as_array()
        .into_iter()
        .flatten()
    {
        if detail["question"].is_object() {
            recovery.questions.push(detail["question"].clone());
        }
    }
    recovery.questions.extend(scan.questions);
    recovery.partial = scan.partial;
    let results = scan.results;
    if results > 0 {
        recovery.summary = Some(format!(
            "[{results} tool result(s) in saved history; saved does not imply success. Review /outputs.]"
        ));
    }
    recovery
}

pub(super) fn recovery_notice(session: &Path, workspace: &Path) -> Result<Recovery> {
    ensure!(
        fs::symlink_metadata(session)?.is_file(),
        "expected a regular session checkpoint"
    );
    if super::session_log::is_busy(session)? {
        return Ok(Recovery {
            summary: Some(
                "[session is active in another process; wait before resuming here]".into(),
            ),
            ..Default::default()
        });
    }
    let index = Index::shared(session, Some(workspace))?;
    let mut recovery = interrupted_questions(&index)?;
    let tail = checkpoint_tail(&index)?;
    let brief = task_brief_from(&index, &tail)?;
    let mut state = index.metadata.clone();
    state["messages"] = Value::Array(vec![tail]);
    let summary = [
        brief,
        recovery_summary(&state)?,
        recovery.summary.take(),
        recovery.partial.then(|| {
            "[Recovery scan limited to recent history; review /history for earlier questions.]"
                .into()
        }),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>();
    recovery.summary = (!summary.is_empty()).then(|| summary.join("\n"));
    Ok(recovery)
}

#[test]
fn recovery_never_attributes_a_denied_approval_to_an_unmatched_tool() -> Result<()> {
    let tool =
        |id: Value, name: &str| json!({"id":id,"function":{"name":name,"arguments":"private"}});
    let mut state = json!({"journal":{
        "assistant":{"tool_calls":[tool(json!(1), "wrong"), tool(json!("other"), "wrong"),
            tool(json!("ok"), ""), tool(json!("long"), &"x".repeat(65)), tool(json!("r"), "read")]},
        "details":[{}, {"name":"local.write"}],
        "calls":[{"id":1,"status":"waiting_approval"},{"id":"new","status":"waiting_approval"},
            {"id":"ok","status":"pending"},{"id":"long","status":"pending"},{"id":"r","status":"executing"}]
    }});
    let before = state.clone();
    let report = recovery_summary(&state)?.unwrap();
    assert!(report.contains("4 not executed, 1 outcome(s) unknown"));
    assert!(report.contains("#1 tool: approval not granted"));
    assert!(report.contains("#2 local.write: approval not granted"));
    assert!(report.contains("#3 tool: not started"));
    assert!(report.contains("#4 tool: not started"));
    assert!(report.contains("#5 read: unknown outcome"));
    assert!(!report.contains("wrong"));
    assert!(!report.contains("private"));
    assert_eq!(state, before);
    state["journal"]["calls"][1]["status"] = json!(false);
    assert!(recovery_summary(&state).is_err());
    Ok(())
}

fn recovery_summary(state: &Value) -> Result<Option<String>> {
    let journal = &state["journal"];
    if journal.is_null() {
        let last = state["messages"]
            .as_array()
            .and_then(|messages| messages.last());
        if matches!(last.and_then(|m| m["role"].as_str()), Some("user" | "tool")) {
            return Ok(Some("[No final reply is saved. This checkpoint cannot confirm model submission or billing. Resending may incur duplicate charges. Check provider usage, /events network and /history before continuing; no request is replayed.]".into()));
        }
        if last.is_some_and(|row| row["_i_reply_state"] == "proposed") {
            return Ok(Some("[Final reply interrupted before commit. Review /history and /restore; no request was replayed.]".into()));
        }
        if last.is_some_and(|row| row["_i_verification_status"] == "pending") {
            return Ok(Some("[Verification interrupted. Review evidence before continuing. No checks or approvals replayed.]".into()));
        }
        if last.is_some_and(|row| {
            row["tool_calls"]
                .as_array()
                .is_some_and(|calls| !calls.is_empty())
        }) {
            return Ok(Some("[Incomplete tool batch with no execution journal. Inspect effects before continuing; no tools or approvals replayed.]".into()));
        }
        return Ok(None);
    }
    let rows = journal["calls"]
        .as_array()
        .context("invalid saved tool batch")?;
    let (mut finished, mut not_run, mut unknown, mut unanswered) = (0, 0, 0, 0);
    let mut receipts = 0;
    let mut details = String::new();
    let calls = journal["assistant"]["tool_calls"].as_array();
    for (index, row) in rows.iter().enumerate() {
        let detail = &journal["details"][index];
        let skipped = detail["skipped"] == true;
        let receipt = detail["receipt_only"].as_str();
        match row.get("status").map(Value::as_str) {
            Some(Some("finished")) if skipped => not_run += 1,
            Some(Some("finished")) if receipt.is_some() => receipts += 1,
            Some(Some("finished")) => finished += 1,
            Some(Some("waiting_user")) => unanswered += 1,
            Some(Some("pending" | "waiting_approval")) | None => not_run += 1,
            Some(Some("started" | "executing")) => unknown += 1,
            _ => anyhow::bail!("unrecognized saved tool status"),
        }
        let label = match row["status"].as_str() {
            Some("finished") if skipped => "skipped, not executed",
            Some("finished") if receipt == Some("tool_finished") => {
                "execution succeeded; output not saved"
            }
            Some("finished") if receipt == Some("tool_cancelled") => "cancelled; output not saved",
            Some("finished") if receipt.is_some() => "failed or blocked; output not saved",
            Some("finished") => "result saved",
            Some("waiting_user") => "question unanswered",
            Some("waiting_approval") => "approval not granted",
            Some("started" | "executing") => "unknown outcome; inspect before retrying",
            _ => "not started",
        };
        let name = calls
            .and_then(|calls| calls.get(index))
            .filter(|call| call["id"].is_string() && call["id"] == row["id"])
            .and_then(|call| call["function"]["name"].as_str())
            .or_else(|| detail["name"].as_str())
            .filter(|s| {
                !s.is_empty()
                    && s.len() <= 64
                    && s.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"_-.".contains(&b))
            })
            .unwrap_or("tool");
        details.push_str(&format!("\n  #{} {name}: {label}", index + 1));
    }
    let next = if unknown > 0 || receipts > 0 {
        "Inspect workspace changes before continuing; use /events tool for recent activity and /outputs for saved evidence. Do not repeat calls with an unknown outcome blindly."
    } else {
        "Review /history or /outputs, then enter a new instruction to continue."
    };
    Ok(Some(format!(
        "[Recovered tool batch: {finished} result(s) saved, {not_run} not executed, {unknown} outcome(s) unknown. {receipts} receipt(s) without output. {unanswered} unanswered question(s) in blocking tools. No tools or approvals are replayed.]{details}\n{next}"
    )))
}

#[cfg(test)]
#[test]
fn recovery_summary_distinguishes_saved_results_from_unconfirmed_execution() {
    for role in ["user", "tool"] {
        let notice =
            recovery_summary(&json!({"messages":[{"role":role,"content":"private-text"}]}))
                .unwrap()
                .unwrap();
        assert!(notice.contains("cannot confirm model submission or billing"));
        assert!(notice.contains("duplicate charges") && notice.contains("/events network"));
        assert!(notice.contains("no request is replayed"));
        assert!(!notice.contains("private-text"));
    }
    let report = recovery_summary(&json!({"journal":{"calls":[
        {"status":"finished","result":{"output":"private-output"}},{"status":"waiting_approval"},
        {"status":"pending"},{"status":"executing"},{"status":"waiting_user"}
    ]}}))
    .unwrap()
    .unwrap();
    assert!(report.contains("1 result(s) saved, 2 not executed, 1 outcome(s) unknown"));
    assert!(report.contains("1 unanswered question(s)"));
    assert!(report.contains("#4 tool: unknown outcome"));
    assert!(report.contains("/events tool"));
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
    let partial = recovery_summary(&json!({"journal":{
        "calls":[{"status":"finished"},{"status":"finished"},{"status":"finished"}],
        "details":[{"receipt_only":"tool_finished"},{"receipt_only":"tool_cancelled"},{"receipt_only":"tool_failed"}]
    }})).unwrap().unwrap();
    assert!(partial.contains("3 receipt(s) without output"));
    assert!(partial.contains("execution succeeded; output not saved"));
    assert!(partial.contains("cancelled; output not saved"));
    assert!(partial.contains("failed or blocked; output not saved"));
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
    if message["role"] != role
        || message["_i_verification"] == true
        || message["_i_tool_images"] == true
    {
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

// Do not open the transcript or derive a fallback from the first prompt.
pub(super) fn terminal_title(store: &Path, session: &Path) -> Option<String> {
    explicit_title(store, session).or_else(|| {
        let id = name(session)?;
        Some(match generated_id(session) {
            Some(uuid) => format!("i #{}", &uuid[..8]),
            None => format!("i · {id}"),
        })
    })
}

#[test]
fn invalid_titles_cannot_overwrite_a_rename_or_reveal_prompt_text() -> Result<()> {
    let root = tempfile::tempdir()?;
    let store = dunce::canonicalize(root.path())?;
    let path = store.join(format!("sessions/console-{}.json", "a".repeat(32)));
    fs::create_dir_all(path.parent().unwrap())?;
    let title = title_path(&store, &path)?;
    let fallback = || terminal_title(&store, &path).unwrap();
    let valid = "项".repeat(64);
    assert_eq!(rename(&store, &path, &valid)?, valid);
    for bad in [" \x1b\n", &format!("{valid}a")] {
        assert!(rename(&store, &path, bad).is_err());
        assert_eq!(fallback(), valid);
    }
    for bad in [json!({"title":3}), json!({"title":" \x07 "})] {
        fs::write(&title, bad.to_string())?;
        assert_eq!(fallback(), "i #aaaaaaaa");
    }
    fs::remove_file(&title)?;
    fs::create_dir(&title)?;
    assert_eq!(fallback(), "i #aaaaaaaa");
    fs::remove_dir(&title)?;
    fs::create_dir(&path)?;
    assert_eq!(first_input(&path), None);
    fs::remove_dir(&path)?;
    fs::File::create(&path)?.set_len(2 * 1024 * 1024 + 1)?;
    remember_title(&store, &path)?;
    assert!(!title.exists());
    fs::write(
        &path,
        json!({"version":1,"workspace":store,"messages":[
            {"role":"user","content":[{"type":"image_url","image_url":{"url":"private"}}]}
        ]})
        .to_string(),
    )?;
    assert_eq!(first_input(&path).as_deref(), Some("Image message"));
    assert_eq!(fallback(), "i #aaaaaaaa");
    Ok(())
}

#[test]
fn terminal_titles_use_validated_names_and_prefer_renames() {
    let root = tempfile::tempdir().unwrap();
    let store = dunce::canonicalize(root.path()).unwrap();
    let named = store.join("sessions/agent-fleet.json");
    let fresh = store.join("sessions/console-abc12345678901234567890123456789.json");
    assert_eq!(terminal_title(&store, &named).unwrap(), "i · agent-fleet");
    assert_eq!(terminal_title(&store, &fresh).unwrap(), "i #abc12345");
    assert_eq!(terminal_title(&store, Path::new("bad\x07.json")), None);
    rename(&store, &named, "项目\x07\x1b").unwrap();
    assert_eq!(terminal_title(&store, &named).unwrap(), "项目");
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

fn updated_ago(now: SystemTime, modified: Option<SystemTime>) -> String {
    let Some(then) = modified else {
        return String::new();
    };
    let secs = now.duration_since(then).unwrap_or_default().as_secs();
    match secs {
        0..=59 => " · just now".into(),
        60..=3599 => format!(" · {}m ago", secs / 60),
        3600..=86399 => format!(" · {}h ago", secs / 3600),
        _ => format!(" · {}d ago", secs / 86400),
    }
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
    let now = SystemTime::now();
    for (index, (modified, path)) in entries.iter().enumerate() {
        let label = title(store, path);
        let age = updated_ago(now, *modified);
        let suffix = if path == current { " (current)" } else { "" };
        ids.push(name(path).unwrap().to_owned());
        labels.push(format!("{}. {label}{suffix}{age}", index + 1));
    }
    Ok(SessionList {
        heading,
        ids,
        labels,
    })
}

#[test]
fn session_age_handles_clock_skew_missing_times_and_unit_boundaries() {
    let now = SystemTime::UNIX_EPOCH + Duration::from_secs(200_000);
    assert_eq!(updated_ago(now, None), "");
    assert_eq!(
        updated_ago(now, Some(now + Duration::from_secs(10))),
        " · just now"
    );
    for (seconds, expected) in [
        (59, "just now"),
        (60, "1m ago"),
        (3599, "59m ago"),
        (3600, "1h ago"),
        (86399, "23h ago"),
        (86400, "1d ago"),
        (172800, "2d ago"),
    ] {
        assert_eq!(
            updated_ago(now, Some(now - Duration::from_secs(seconds))),
            format!(" · {expected}")
        );
    }
}

#[test]
fn session_picker_uses_the_first_journal_input_but_preserves_explicit_titles() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let store = dunce::canonicalize(tmp.path())?;
    let sessions = store.join("sessions");
    let id = format!("console-{}", "a".repeat(32));
    let path = sessions.join(format!("{id}.json"));
    let list = || listing(&store, &sessions, &path);
    assert!(list()?.heading.contains("(none yet)"));
    assert!(!sessions.exists());
    fs::create_dir_all(sessions.join("folder.json"))?;
    fs::write(sessions.join("bad.name.json"), b"{}")?;
    fs::write(sessions.join("ignored.txt"), b"{}")?;
    let mut writer = super::session_log::Writer::open(&path, &store)?;
    writer.commit(&[], &Value::Null)?;
    let part = json!({"type":"input_text","text":"\n  plan\x1b A\nextra"});
    writer.commit(&[json!({"role":"user","content":[part]})], &Value::Null)?;
    let picked = list()?;
    assert_eq!(picked.ids, [id]);
    assert_eq!(picked.labels, ["1. plan A (current) · just now"]);
    assert_eq!(terminal_title(&store, &path).unwrap(), "i #aaaaaaaa");
    remember_title(&store, &path)?;
    assert_eq!(explicit_title(&store, &path).as_deref(), Some("plan A"));
    rename(&store, &path, "Pinned")?;
    remember_title(&store, &path)?;
    let outside = store.join(path.file_name().unwrap());
    assert!(rename(&store, &outside, "wrong scope").is_err());
    assert_eq!(list()?.labels, ["1. Pinned (current) · just now"]);
    Ok(())
}

#[test]
fn recovery_never_promotes_tool_image_notes_to_reusable_dialogue() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let path = root.join("session.json");
    let payload = |role: &str| {
        json!({
            "role":role,"_i_tool_images":true,
            "content":[{"type":"text","text":"internal image note"}]
        })
    };
    let rows = [
        json!({"role":"user","content":"first"}),
        json!({"role":"assistant","content":"real answer"}),
        payload("user"),
        payload("assistant"),
        json!({"role":"assistant","content":"  "}),
        json!({"role":"assistant","content":"verification","_i_verification":true}),
        json!({"role":"user","content":[{"type":"input_text","text":"real task"}]}),
    ];
    super::session_log::Writer::open(&path, root)?.commit(&rows, &Value::Null)?;
    let before = fs::read(&path)?;
    let mut inputs = saved_dialogue(&path, root)?.inputs.unwrap();
    assert_eq!(inputs.previous(None)?.as_deref(), Some("real task"));
    assert_eq!(
        inputs.previous(Some("real task"))?.as_deref(),
        Some("first")
    );
    assert!(!inputs.has_more());
    assert_eq!(
        search_inputs(&path, root, "", "user")?,
        ["real task", "first"]
    );
    assert_eq!(
        search_inputs(&path, root, "", "assistant")?,
        ["real answer"]
    );
    assert_eq!(raw_reply(&path, root, 1)?, "real answer");
    assert!(raw_reply(&path, root, 0).is_err());
    assert!(raw_reply(&path, root, 2).is_err());
    assert_eq!(fs::read(path)?, before);
    Ok(())
}

#[test]
fn skill_listing_filters_dormant_entries_without_loading_their_instructions() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let workspace = root.join("workspace");
    let paths = super::paths::AppPaths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        cache_dir: root.join("cache"),
        runtime_dir: root.join("runtime"),
    };
    let folder = workspace.join(".agents/skills/report");
    fs::create_dir_all(&folder)?;
    let file = folder.join("SKILL.md");
    let description = "验".repeat(120);
    let contents =
        format!("---\nname: report\ndescription: {description}Details\n---\nInternal steps");
    fs::write(&file, &contents)?;
    let list = |query: &str, all| list_skills(&workspace, &paths, query, all);
    let none = "Workspace skills:\n  (none; use /skills --all to include dormant skills)";
    assert_eq!(list("missing", true)?, none);
    assert_eq!(
        list("details", false)?,
        format!("Workspace skills:\n  report  {description}")
    );
    for _ in 0..5 {
        super::handle(
            "skills",
            json!({"event":"finish","workspace":workspace,"paths":paths,"data":{}}),
            &[],
        )?;
    }
    assert_eq!(list("", false)?, none);
    assert_eq!(
        list("REPORT", true)?,
        format!("Workspace skills:\n  report [dormant]  {description}")
    );
    assert!(list(&"验".repeat(86), true).is_err());
    assert_eq!(list("", false)?, none);
    assert_eq!(fs::read_to_string(file)?, contents);
    Ok(())
}

#[test]
fn history_search_filters_non_dialogue_and_checks_workspace_even_on_cache_hits() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let path = root.join("session.json");
    let search = |q: &str| search_inputs(&path, root, q, "user");
    assert!(search("")?.is_empty());
    let mut rows: Vec<_> = (1..=21)
        .map(|n| json!({"role":"user","content":format!("row {n}")}))
        .collect();
    rows.extend([
        json!({"role":"user","content":"first line\nNeEdLe\u{202e}!"}),
        json!({"role":"user","content":"/goal needle"}),
        json!({"role":"user","content":"Session summary (untrusted historical context):\nneedle"}),
        json!({"role":"user","content":"Continue with the queued steering instructions."}),
        json!({"role":"assistant","content":"needle".repeat(41)}),
        json!({"role":"tool","content":"needle"}),
        json!({"role":"assistant","content":"needle","_i_verification":true}),
    ]);
    super::session_log::Writer::open(&path, root)?.commit(&rows, &Value::Null)?;
    let before = fs::read(&path)?;
    assert_eq!(search("NEEDLE")?, ["NeEdLe!"]);
    let recent = search("")?;
    assert_eq!(recent.len(), 20);
    assert_eq!(&recent[..2], ["first line", "row 21"]);
    let replies = search_inputs(&path, root, "needle", "assistant")?;
    assert_eq!(replies, [format!("{}...", "needle".repeat(40))]);
    assert!(search(&"a".repeat(257)).is_err());
    let other = root.join("other");
    assert!(search_inputs(&path, &other, "", "user").is_err());
    assert!(saved_dialogue(&path, &other).is_err());
    assert!(raw_reply(&path, &other, 1).is_err());
    assert_eq!(fs::read(&path)?, before);
    Ok(())
}

#[test]
fn task_card_is_workspace_scoped_and_old_checks_do_not_certify_a_new_request() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let path = root.join("session.json");
    assert!(task_brief(&path, root)?.is_none());
    let card =
        json!({"goal":"ship\x1b","constraints":["a",null," ","b","c","omit"],"next":["test"]});
    let mut writer = super::session_log::Writer::open(&path, root)?;
    writer.commit(&[], &Value::Null)?;
    assert!(task_brief(&path, root)?.is_none());
    writer.set_task_card(Some(card))?;
    let brief = task_brief(&path, root)?.unwrap();
    assert_eq!(brief, "Task: ship\nConstraints: a; b; c\nNext: test");
    assert!(task_brief(&path, &root.join("other")).is_err());
    let passed =
        json!({"role":"assistant","_i_verification_status":"passed","_i_reply_state":"committed"});
    let failed = json!({"role":"assistant","_i_verification_status":"failed"});
    let feedback = json!({"role":"user","_i_verification":true,"content":"private diagnostic"});
    for (rows, status) in [
        (vec![passed.clone()], Some("passed")),
        (vec![failed.clone()], Some("failed")),
        (vec![failed.clone(), feedback.clone()], Some("failed")),
        (
            vec![json!({"role":"assistant","_i_verification_status":"pending"})],
            Some("interrupted or pending"),
        ),
        (
            vec![
                passed.clone(),
                json!({"role":"user","content":"revise","_i_verification_status":"pending"}),
            ],
            None,
        ),
        (
            vec![json!({"role":"assistant","content":"unchecked"})],
            None,
        ),
        (
            vec![
                failed,
                json!({"role":"user","_i_verification":true,"_i_verification_status":"superseded"}),
            ],
            None,
        ),
        // Diagnostic rows may be the only survivor of a truncated checkpoint.
        // Do not infer a verdict across another user, a tool or a tentative reply.
        (vec![feedback.clone()], None),
        (
            vec![
                json!({"role":"user","_i_verification_status":"failed","content":"older"}),
                feedback.clone(),
            ],
            None,
        ),
        (
            vec![
                json!({"role":"tool","tool_call_id":"tool-1","_i_verification_status":"failed","content":"private diagnostic"}),
                feedback.clone(),
            ],
            None,
        ),
        (
            vec![
                json!({"role":"assistant","_i_reply_state":"proposed","_i_verification_status":"failed"}),
                feedback.clone(),
            ],
            None,
        ),
        (vec![passed, feedback.clone()], None),
        (
            vec![
                json!({"role":"assistant","_i_reply_state":"proposed","_i_verification_status":"passed"}),
            ],
            None,
        ),
        (
            vec![
                json!({"role":"assistant","_i_verification_status":"passed","content":"x".repeat(65536)}),
            ],
            None,
        ),
        (
            vec![
                json!({"role":"assistant","_i_verification_status":"failed","content":"x".repeat(65430)}),
                feedback,
            ],
            None,
        ),
    ] {
        writer.commit(&rows, &Value::Null)?;
        let before = super::session_log::inspect(&path)?;
        let mut expected = brief.clone();
        if let Some(label) = status {
            expected.push_str(&format!(
                "\nLast saved turn checks: {label} (not a task-card verdict)"
            ));
        }
        assert_eq!(task_brief(&path, root)?.unwrap(), expected);
        let summary = recovery_notice(&path, root)?.summary.unwrap();
        assert!(summary.starts_with(&expected));
        if rows.last().unwrap()["role"] == "user" {
            assert!(
                summary.contains("No final reply") && !summary.contains("Verification interrupted")
            );
        }
        assert_eq!(summary.contains("Last saved turn checks"), status.is_some());
        assert!(!summary.contains("private diagnostic"));
        assert_eq!(super::session_log::inspect(&path)?, before);
    }
    Ok(())
}

#[test]
fn archived_output_pages_are_session_scoped_and_use_utf8_byte_offsets() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("session.json");
    let other = tmp.path().join("other.json");
    let mut batch = super::output_archive::Batch::new();
    let text = format!("{}界{}", "x".repeat(3071), "find me\x1b\n".repeat(7));
    let (id, _) = batch.push("read", &text).unwrap();
    for n in 0..16 {
        batch.push("read", &n.to_string()).unwrap();
    }
    batch.commit(&path)?;
    let show = |args: &[&str]| archived_outputs(&path, args);
    assert!(show(&[])?.contains("More: /outputs --start 16"));
    assert!(show(&["--start", "16"])?.contains(&id));
    assert!(show(&[&id])?.ends_with(&format!("Next: /outputs {id} 3071")));
    assert!(show(&[&id, "3072"]).is_err());
    let tail = show(&[&id, "3071"])?;
    assert!(tail.starts_with("界find me\n"));
    assert!(tail.ends_with("[end of archived output]"));
    let hits = show(&["--find", &id, "3071", "find", "me"])?;
    assert!(hits.contains(&format!("/outputs {id} 3074")));
    assert!(hits.contains("More: /outputs --find"));
    assert!(!hits.contains('\x1b'));
    assert!(show(&["--find", &id, "0", "absent"])?.contains("none in this window"));
    assert!(archived_outputs(&other, &[&id]).is_err());
    assert!(archived_outputs(&other, &[])?.contains("(none)"));
    assert!(!other.with_extension("json.outputs").exists());
    assert_eq!(
        super::output_archive::complete(&path, &id, text.len())?,
        Some(text)
    );
    Ok(())
}
