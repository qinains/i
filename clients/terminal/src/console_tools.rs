use i_protocol::tool_outcome::{Outcome, classify};
use serde_json::Value;
use std::{
    collections::VecDeque,
    fmt::Write,
    sync::{Arc, OnceLock},
};

pub(super) const FRAME_LIMIT: usize = 256 * 1024;
pub(super) const LIMIT: usize = 48;

// The stderr reader must keep draining control frames (notably approvals) even
// when the UI is paused. Only compact the display stream, and only on overflow.
#[derive(Default)]
pub(super) struct ToolViews {
    // A compacted step belongs before the next retained event, not at the start
    // of the batch. Keep it out of the wire format and out of result matching.
    pub frames: VecDeque<(Option<u64>, Value)>,
    pending_step: Option<u64>,
    pub skipped: usize,
    pub folds: usize,
}

impl ToolViews {
    pub fn push(&mut self, event: Value) {
        self.frames.push_back((self.pending_step.take(), event));
        if self.frames.len() <= LIMIT * 2 {
            return;
        }
        if let Some(i) = self
            .frames
            .iter()
            .position(|(_, e)| !matches!(e["type"].as_str(), Some("tool" | "tool_result")))
        {
            self.remove(i);
            return;
        }

        let calls = self.frames.iter().filter(|(_, e)| e["type"] == "tool");
        if calls.count() > LIMIT {
            // Evict the oldest call and its result, which may not be adjacent.
            let i = self
                .frames
                .iter()
                .position(|(_, e)| e["type"] == "tool")
                .unwrap();
            let call = self.remove(i);
            self.skipped += 1;
            if let Some(offset) = self
                .frames
                .iter()
                .skip(i)
                .position(|(_, e)| e["type"] == "tool_result" && e["id"] == call["id"])
            {
                self.remove(i + offset);
            }
        } else {
            // More results than slots: prefer results of calls still on screen
            // over late completions for calls that have already rolled off.
            let mut pending = std::collections::HashSet::new();
            let i = self
                .frames
                .iter()
                .position(|(_, e)| {
                    if e["type"] == "tool" {
                        pending.insert(&e["id"]);
                        false
                    } else {
                        !pending.remove(&e["id"])
                    }
                })
                .unwrap();
            self.remove(i);
        }
    }

    fn remove(&mut self, i: usize) -> Value {
        let (mut step, event) = self.frames.remove(i).unwrap();
        if event["type"] == "step" {
            step = event["step"].as_u64().or(step);
        } else if event["type"] == "lifecycle" && event["phase"] == "context.folded" {
            self.folds += 1;
        }
        let next = self
            .frames
            .get_mut(i)
            .map_or(&mut self.pending_step, |(s, _)| s);
        *next = next.or(step);
        event
    }

    pub fn into_events(self) -> VecDeque<Value> {
        let mut events = VecDeque::with_capacity(self.frames.len());
        let step = |n| serde_json::json!({"type":"step", "step":n});
        for (before, event) in self.frames {
            events.extend(before.map(step));
            events.push_back(event);
        }
        events.extend(self.pending_step.map(step));
        events
    }
}

#[derive(Clone)]
pub(super) struct ToolLog {
    pub changes_only: bool,
    preview: String,
    pub input_note: Option<(&'static str, String)>,
    entries: VecDeque<Tool>,
    next: usize,
    capacity: usize,
}
impl Default for ToolLog {
    fn default() -> Self {
        Self {
            changes_only: false,
            entries: VecDeque::new(),
            preview: String::new(),
            next: 0,
            capacity: LIMIT,
            input_note: None,
        }
    }
}
#[derive(Clone)]
struct Tool {
    progress: Option<Arc<str>>,
    number: usize,
    call: Value,
    summary: String,
    // A group may be archived and opened while its last call is still running.
    outcome: Arc<OnceLock<Settlement>>,
}

struct Settlement {
    status: Outcome,
    result: Option<Value>,
}

impl Tool {
    fn state(&self) -> String {
        self.outcome.get().map_or_else(
            || {
                format!(
                    " [{}]",
                    crate::console::tool_phase_label(
                        self.call["name"].as_str().unwrap_or_default()
                    )
                )
            },
            |o| outcome_label(o.status),
        )
    }
    fn result(&self) -> Option<&Value> {
        self.outcome.get()?.result.as_ref()
    }
}

pub(crate) fn safe(text: &str) -> String {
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

pub(crate) fn group_title(count: usize, saved: bool) -> String {
    let index = 2 * usize::from(saved) + usize::from(count != 1);
    crate::labels::GROUP[index].replace("{count}", &count.to_string())
}

pub(crate) fn summary(call: &Value) -> String {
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

fn status(call: &Value, result: &Value) -> Outcome {
    if result["interrupted"] == true {
        return Outcome::Interrupted;
    }
    classify(
        call["name"].as_str().unwrap_or_default(),
        &call["arguments"],
        &result["display"],
        result["text"].as_str().unwrap_or_default(),
        result["failed"] == true,
    )
}

fn outcome_label(status: Outcome) -> String {
    let [cancelled, interrupted, timeout, signal, exit, no_match, ..] = &*crate::labels::OUTCOME;
    match status {
        Outcome::Done => String::new(),
        Outcome::Cancelled => format!(" [{cancelled}]"),
        Outcome::Interrupted => format!(" [{interrupted}]"),
        Outcome::Timeout => format!(" [{timeout}]"),
        Outcome::Signal => format!(" [{signal}]"),
        Outcome::Exit(code) => format!(" [{exit} {code}]"),
        Outcome::NoMatch(program) => format!(" [{}]", no_match.replace("{tool}", program)),
        Outcome::Failed => format!(" [{}]", crate::labels::UI.failed),
    }
}

// A user message can split the display group before its last call settles.
// Retain only diff payloads, never the command, arguments or stdout.
#[derive(Default)]
pub(super) struct TurnChanges {
    files: std::collections::BTreeMap<String, Vec<Value>>,
    bytes: usize,
    partial: bool,
}

impl TurnChanges {
    pub fn record(&mut self, number: usize, changes: &Value) {
        for item in file_diffs(changes) {
            let Some(path) = item["path"].as_str() else {
                continue;
            };
            if path.is_empty()
                || path.len() > 1024
                || self.files.len() >= 128 && !self.files.contains_key(path)
            {
                self.partial = true;
                continue;
            }
            let rows = self.files.entry(path.to_owned()).or_default();
            let size = item.to_string().len() + 32;
            if self.bytes + size > 512 * 1024 || rows.len() >= 128 {
                self.partial = true;
                if rows.is_empty() {
                    rows.push(serde_json::json!({"source":number,"path":path,"omitted":true}));
                }
                continue;
            }
            let mut item = item.clone();
            item["source"] = serde_json::json!(number);
            self.bytes += size;
            rows.push(item);
        }
    }

    pub fn snapshot(&self) -> Option<ToolLog> {
        if self.files.is_empty() {
            return None;
        }
        let files = self.files.values().flatten().cloned().collect();
        let outcome = OnceLock::new();
        let mut result = Value::Null;
        result["display"]["diff"]["files"] = Value::Array(files);
        let _ = outcome.set(Settlement {
            status: Outcome::Done,
            result: Some(result),
        });
        let tool = Tool {
            progress: None,
            number: 1,
            call: Value::Null,
            summary: crate::labels::WORK[1].clone(),
            outcome: Arc::new(outcome),
        };
        Some(ToolLog {
            changes_only: true,
            next: 1,
            entries: VecDeque::from([tool]),
            preview: if self.partial {
                "…".into()
            } else {
                String::new()
            },
            ..Default::default()
        })
    }
}

impl ToolLog {
    pub fn changes_title(&self, open: bool) -> String {
        format!(
            "  {} {}{}{}",
            if open { "▾" } else { "▸" },
            crate::labels::WORK[1],
            self.changes_since(0),
            self.preview
        )
    }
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
            if event["type"] == "tool"
                && let Some(progress) = event["_progress"].as_str()
            {
                log.attach_progress(progress.into());
            }
        }
        log.interrupt_pending();
        log
    }
    pub fn last_number(&self) -> usize {
        self.next
    }

    pub fn skip_evicted(&mut self, skipped: usize) {
        // If any calls were skipped, the incoming suffix fills the entire log.
        self.next += skipped;
    }

    pub fn snapshot_since(&self, number: usize) -> Self {
        Self {
            changes_only: self.changes_only,
            preview: String::new(),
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
            Some("shell_preview") => {
                if self
                    .entries
                    .back()
                    .is_some_and(|t| t.call["name"] == "shell" && t.outcome.get().is_none())
                {
                    self.preview
                        .push_str(&safe(event["delta"].as_str().unwrap_or_default()));
                    let start = self
                        .preview
                        .ceil_char_boundary(self.preview.len().saturating_sub(6000));
                    self.preview.drain(..start);
                }
                None
            }
            Some("tool") => {
                self.preview.clear();
                if self.entries.len() >= self.capacity {
                    self.entries.pop_front();
                }
                self.next += 1;
                let summary = summary(&event);
                let label = format!("  #{} {}", self.next, summary);
                self.entries.push_back(Tool {
                    progress: None,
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
                    let _ = call.outcome.set(Settlement {
                        status: status(&call.call, &event),
                        result: Some(event),
                    });
                }
                None
            }
            _ => None,
        }
    }
    pub fn attach_progress(&mut self, text: Arc<str>) {
        if let Some(tool) = self.entries.back_mut() {
            tool.progress = Some(text);
        }
    }
    pub fn settled_success(&self, number: usize) -> bool {
        self.entries.iter().any(|t| {
            t.number == number
                && t.outcome
                    .get()
                    .is_some_and(|o| matches!(o.status, Outcome::Done | Outcome::NoMatch(_)))
        })
    }
    pub fn pending_number(&self, id: &Value) -> Option<usize> {
        self.entries
            .iter()
            .rev()
            .find(|t| t.outcome.get().is_none() && t.call["id"] == *id)
            .map(|t| t.number)
    }

    pub fn file_entries_since(&self, start: usize) -> Vec<(usize, usize, String)> {
        let mut files = std::collections::BTreeMap::new();
        for tool in self.entries.iter().filter(|t| t.number > start) {
            if let Some(result) = tool.result() {
                for (i, item) in file_diffs(&result["display"]["diff"]).iter().enumerate() {
                    if let Some(path) = item["path"].as_str() {
                        files.insert(path, (tool.number, i));
                    }
                }
            }
        }
        files
            .into_iter()
            .map(|(path, (id, i))| (id, i, safe(path).replace(['\n', '\t'], " ")))
            .collect()
    }

    pub fn remap_file(&self, old: &Self, (id, index): (usize, usize)) -> Option<(usize, usize)> {
        fn diffs(log: &ToolLog, id: usize) -> Option<&Value> {
            log.entries.iter().find(|t| t.number == id)?.result()
        }
        let path = file_diffs(&diffs(old, id)?["display"]["diff"]).get(index)?["path"].as_str()?;
        let index = file_diffs(&diffs(self, id)?["display"]["diff"])
            .iter()
            .position(|f| f["path"] == path)?;
        Some((id, index))
    }

    pub fn file_details(
        &self,
        start: usize,
        id: usize,
        index: usize,
    ) -> Option<(String, impl Iterator<Item = String> + '_)> {
        let result = self.entries.iter().find(|t| t.number == id)?.result()?;
        let path = file_diffs(&result["display"]["diff"]).get(index)?["path"].as_str()?;
        let chunks = self
            .entries
            .iter()
            .filter(move |t| t.number > start)
            .flat_map(move |tool| {
                tool.result()
                    .into_iter()
                    .flat_map(|r| file_diffs(&r["display"]["diff"]))
                    .filter(move |d| d["path"] == path)
                    .map(move |change| {
                        let number = if self.changes_only {
                            change["source"].as_u64().unwrap_or_default() as usize
                        } else {
                            tool.number
                        };
                        let mut body = String::new();
                        diff(&mut body, &format!("#{number} {path}"), change, false);
                        body
                    })
            });
        Some((safe(path).replace(['\n', '\t'], " "), chunks))
    }

    pub fn changes_since(&self, start: usize) -> String {
        let mut files = std::collections::BTreeSet::new();
        let (mut adds, mut removes, mut partial) = (0u64, 0u64, false);
        for tool in self.entries.iter().rev().take_while(|t| t.number > start) {
            let Some(changes) = tool.result().and_then(|r| r["display"].get("diff")) else {
                continue;
            };
            for diff in file_diffs(changes) {
                let Some(path) = diff["path"].as_str() else {
                    continue;
                };
                files.insert(path);
                if let (Some(a), Some(d)) = (diff["added"].as_u64(), diff["removed"].as_u64()) {
                    adds = adds.saturating_add(a);
                    removes = removes.saturating_add(d);
                    continue;
                }
                partial |= diff["truncated"] == true || diff["omitted"] == true;
                for row in diff["rows"].as_array().into_iter().flatten() {
                    match row["kind"].as_str() {
                        Some("add") => adds = adds.saturating_add(1),
                        Some("remove") => removes = removes.saturating_add(1),
                        _ => {}
                    }
                }
            }
        }
        if files.is_empty() {
            return String::new();
        }
        let name = if files.len() == 1 {
            safe(files.first().unwrap()).replace(['\n', '\t'], " ")
        } else {
            format!("{} {}", files.len(), crate::labels::WORK[3])
        };
        format!(
            " · {name} +{adds} -{removes}{}",
            if partial { "…" } else { "" }
        )
    }
    pub fn latest_failed(&self) -> Option<usize> {
        let t = self.entries.back()?;
        (t.outcome.get()?.status.state() == "Failed").then_some(t.number)
    }
    // Shell timing frames carry no call ID. Never guess between concurrent shells.
    pub fn pending_shell_number(&self) -> Option<usize> {
        let mut shells = self
            .entries
            .iter()
            .rev()
            .filter(|t| t.call["name"] == "shell" && t.outcome.get().is_none());
        let first = shells.next()?;
        shells.next().is_none().then_some(first.number)
    }
    pub fn live_shell(&self, id: usize) -> bool {
        self.entries.back().is_some_and(|t| {
            t.number == id && t.call["name"] == "shell" && t.outcome.get().is_none()
        })
    }
    pub fn interrupt_pending(&mut self) {
        for tool in &mut self.entries {
            tool.outcome.get_or_init(|| Settlement {
                status: Outcome::Interrupted,
                result: None,
            });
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
        if let Some(progress) = &tool.progress {
            indented(&mut body, progress);
        }
        if let Some(result) = tool.result() {
            let files = file_diffs(&result["display"]["diff"]);
            if matches!(tool.call["name"].as_str(), Some("edit" | "write"))
                && !files.iter().any(|item| item["path"].is_string())
            {
                let _ = writeln!(
                    body,
                    "  {}: {}",
                    crate::labels::WORK[1],
                    crate::labels::DIFF[4]
                );
            }
            for item in files {
                if let Some(path) = item["path"].as_str() {
                    diff(&mut body, path, item, color);
                }
            }
        } else if tool.call["name"] == "edit"
            && tool.outcome.get().is_none()
            && let Some(edits) = args.as_ref().and_then(|a| a["edits"].as_array())
        {
            // These are requested replacements, not the result of reading a file.
            let _ = writeln!(
                body,
                "  {}: [{}]",
                crate::labels::WORK[1],
                crate::labels::WORK[2]
            );
            let mut rows = 0;
            'preview: for edit in edits {
                for (key, mark) in [("old", '-'), ("new", '+')] {
                    for line in edit[key].as_str().unwrap_or_default().lines() {
                        if rows == 64 {
                            let _ = writeln!(body, "                 ...");
                            break 'preview;
                        }
                        let _ = writeln!(body, "                {mark} {}", safe(line));
                        rows += 1;
                    }
                }
            }
        }
        if let Some(Value::String(text)) = &command {
            let _ = writeln!(body, "  {}:", crate::labels::ACTIVITY.shell_command);
            indented(&mut body, text);
        }
        if command.is_none()
            || args
                .as_ref()
                .and_then(Value::as_object)
                .is_some_and(|fields| !fields.is_empty())
        {
            let _ = writeln!(body, "  {}:", crate::labels::CONTEXT[4]);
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
                    .map(|code| format!(" · {} {code}", crate::labels::OUTCOME[4]))
                    .unwrap_or_default();
                let _ = writeln!(
                    body,
                    "  {}: {ms} {}{exit}",
                    crate::labels::OUTCOME[6],
                    crate::labels::UI.timing.millisecond
                );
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
                let _ = writeln!(body, "    → /outputs {}", safe(archive));
            }
        } else if self.live_shell(number) && !self.preview.is_empty() {
            indented(&mut body, &self.preview);
        } else {
            let _ = writeln!(
                body,
                "  {}",
                if tool.outcome.get().is_some() {
                    &crate::labels::OUTCOME[8]
                } else {
                    &crate::labels::OUTCOME[7]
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

fn file_diffs(value: &Value) -> &[Value] {
    value["files"]
        .as_array()
        .map_or_else(|| std::slice::from_ref(value), Vec::as_slice)
}

fn diff(body: &mut String, path: &str, diff: &Value, color: bool) {
    if diff["status"] == "R"
        && let Some(from) = diff["from"].as_str()
    {
        let _ = writeln!(
            body,
            "  {}: R {} → {}",
            crate::labels::WORK[1],
            safe(from).replace(['\n', '\t'], " "),
            safe(path).replace(['\n', '\t'], " ")
        );
        return;
    }
    let status = match diff["status"].as_str() {
        Some("A") => "A ",
        Some("D") => "D ",
        Some("M") => "M ",
        _ => "",
    };
    let _ = writeln!(
        body,
        "  {}: {status}{}",
        crate::labels::WORK[1],
        safe(path).replace(['\n', '\t'], " ")
    );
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
            let _ = writeln!(body, "                 {}", crate::labels::DIFF[5]);
        }
    }
    if diff["omitted"] == true {
        let _ = writeln!(body, "    {}", crate::labels::DIFF[6]);
    } else if diff["truncated"] == true {
        let _ = writeln!(body, "    ... {}", crate::labels::DIFF[7]);
    } else if diff["rows"].as_array().is_some_and(Vec::is_empty) {
        let _ = writeln!(
            body,
            "    {}",
            if diff["status"] == "D" {
                &crate::labels::DIFF[8]
            } else if diff["new_file"] == true {
                &crate::labels::DIFF[9]
            } else {
                &crate::labels::DIFF[10]
            }
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn restored_tool_results_do_not_accept_late_outputs_or_invalid_archive_links() {
        let call = json!({"type":"tool","id":"a","name":"shell","_progress":"checking",
            "arguments":r#"{"command":"echo ok","description":" "}"#});
        for (id, valid) in [
            ("pack-42", true),
            ("", false),
            ("x/y", false),
            (&"x".repeat(97), false),
        ] {
            let result = json!({"type":"tool_result","id":"a","text":format!("[Tool output {id}: ...]"),
                "display":{"output":"snippet","truncated":true}});
            let mut log = ToolLog::from_archive(&[call.clone(), result]);
            assert_eq!(log.command(1).as_deref(), Some("echo ok"));
            assert!(log.command(2).is_none());
            let before = log.details(1, false).unwrap();
            assert!(before.contains("checking") && before.contains("snippet"));
            assert_eq!(before.contains("/outputs "), valid);
            log.apply(json!({"type":"shell_preview","delta":"late"}));
            log.apply(json!({"type":"tool_result","id":"a","text":"ERROR: late"}));
            assert_eq!(log.details(1, false).unwrap(), before);
            assert!(log.settled_success(1));
        }
        let mut log = ToolLog::from_archive(&[call]);
        log.apply(json!({"type":"tool_result","id":"a","text":"late success"}));
        assert!(!log.settled_success(1));
        assert!(!log.details(1, false).unwrap().contains("late success"));
        assert!(log.list()[0].1.contains(&crate::labels::OUTCOME[1]));
        log.apply(json!({"type":"tool","id":"b","name":"read","arguments":"{}"}));
        log.apply(json!({"type":"tool_result","id":"b","interrupted":true}));
        assert!(!log.settled_success(2));
        assert!(log.command(2).is_none());
    }

    #[test]
    fn turn_summary_retains_earlier_changes_when_file_row_or_byte_limits_are_reached() {
        let mut changes = TurnChanges::default();
        changes.record(
            1,
            &json!({"files":[{},{"path":""},{"path":"x".repeat(1025)}]}),
        );
        assert!(changes.snapshot().is_none());
        changes.record(
            2,
            &json!({"path":"large","rows":[{"text":"a".repeat(512*1024)}]}),
        );
        for n in 0..128 {
            changes.record(
                3,
                &json!({"path":format!("file-{n:03}"),"added":1,"removed":2}),
            );
        }
        for n in 0..128 {
            changes.record(n + 4, &json!({"path":"file-000","added":1,"removed":0}));
        }
        let log = changes.snapshot().unwrap();
        let files = log.file_entries_since(0);
        assert_eq!(files.len(), 128);
        assert_eq!(files[126].2, "file-126");
        assert_eq!(log.file_details(0, 1, 0).unwrap().1.count(), 128);
        let (id, index, path) = files.last().unwrap();
        assert_eq!(path, "large");
        let omitted = log.file_details(0, *id, *index).unwrap().1.next().unwrap();
        assert!(omitted.contains(&crate::labels::DIFF[6]) && !omitted.contains("aaaa"));
        assert!(log.changes_title(false).contains("+254 -254…"));
    }

    #[test]
    fn result_diff_distinguishes_partial_renames_empty_files_and_truncated_edits() {
        let mut log = ToolLog::default();
        let args = json!({"edits":[{"old":"old\n".repeat(65),"new":"unused"}]});
        log.apply(json!({"type":"tool","name":"edit","id":"e","arguments":args.to_string()}));
        assert_eq!(
            log.details(1, false).unwrap().matches("- old\n").count(),
            64
        );
        assert!(log.changes_since(0).is_empty());
        let files = json!([
            {},{"path":"new","from":"old\nname","status":"R"},
            {"path":"deleted","status":"D","rows":[]},
            {"path":"added","status":"A","new_file":true,"rows":[]},
            {"path":"modified","status":"M","rows":[]},
            {"path":"other","status":"R","truncated":true,"rows":[
                {"kind":"add","text":"up","no_newline":true},{"kind":"remove","text":"down"},
                {"kind":"context","text":"around"},{"kind":"gap"}]}
        ]);
        log.apply(json!({"type":"tool_result","id":"e","display":{"diff":{"files":files}}}));
        let detail = log.details(1, true).unwrap();
        assert!(detail.contains("R old name → new"));
        assert!(detail.contains("\x1b[32m") && detail.contains("\x1b[31m"));
        assert!(detail.contains("around") && !detail.contains("- old\n"));
        for index in [5, 7, 8, 9, 10] {
            assert!(detail.contains(&crate::labels::DIFF[index]));
        }
        assert!(log.changes_since(0).ends_with("+1 -1…"));
        assert_eq!(log.file_entries_since(0).len(), 5);
        assert!(log.file_entries_since(1).is_empty());
        let (name, mut chunks) = log.file_details(0, 1, 5).unwrap();
        assert_eq!(name, "other");
        assert!(chunks.next().unwrap().contains("#1 other"));
    }

    #[test]
    fn live_shell_preview_is_bounded_and_replaced_on_failure() {
        let mut log = ToolLog::default();
        log.apply(json!({"type":"tool","id":"a","name":"shell","arguments":"{}"}));
        log.apply(
            json!({"type":"shell_preview","delta":format!("{}\x1b[2Jtail","文".repeat(5000))}),
        );
        let preview = log.details(1, false).unwrap();
        assert!(preview.len() < 6200 && preview.contains("tail") && !preview.contains('\x1b'));
        log.apply(json!({"type":"tool_result","id":"a","text":"ERROR: failed"}));
        assert_eq!(log.latest_failed(), Some(1));
        assert!(!log.details(1, false).unwrap().contains("tail"));
    }
    #[test]
    fn final_search_miss_does_not_hide_other_shell_failures() {
        let state = |cmd: &str, code: i32, stderr: &str| {
            let args = json!({"command":cmd});
            let output =
                format!("status: exit status: {code}\nstdout:\nearlier output\nstderr:\n{stderr}");
            status(
                &json!({"name":"shell","arguments":args.to_string()}),
                &json!({"display":{"output":output,"failed":true}}),
            )
        };
        let cmd = "cd relay; sed -n '1,2p;5,8p' file; rg -n 'host|readFileSync' file";
        assert_eq!(state(cmd, 1, ""), Outcome::NoMatch("rg"));
        assert_eq!(state(cmd, 1, "permission denied"), Outcome::Exit(1));
        assert_eq!(state(cmd, 2, ""), Outcome::Exit(2));
        for cmd in [
            "rg x | false",
            "false && rg x",
            "echo '; rg x'",
            "rg x; false",
            "false # ; rg x",
        ] {
            assert_eq!(state(cmd, 1, ""), Outcome::Exit(1));
        }
    }
    #[test]
    fn shell_status_precedes_the_command_and_ignores_stdout() {
        for (header, expected) in [
            ("exit status: 1", Outcome::Exit(1)),
            ("exit status: 127", Outcome::Exit(127)),
            ("signal: 9; timed_out: true", Outcome::Timeout),
            ("signal: 9; cancelled: true", Outcome::Cancelled),
            ("signal: 9", Outcome::Signal),
            ("exit status: 0", Outcome::Done),
        ] {
            let expected = outcome_label(expected);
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
    fn localized_edit_separates_requested_preview_from_missing_result_diff() {
        let mut log = ToolLog::default();
        log.apply(json!({"type":"tool","id":"a","name":"edit","arguments":r#"{"edits":[{"old":"old","new":"new"}]}"#}));
        let preview = log.details(1, false).unwrap();
        assert!(preview.contains(&format!(
            "  {}: [{}]",
            crate::labels::WORK[1],
            crate::labels::WORK[2]
        )));
        log.apply(
            json!({"type":"tool_result","id":"a","display":{"output":"unchanged","elapsed_ms":10}}),
        );
        let result = log.details(1, false).unwrap();
        assert!(result.contains(&format!(
            "  {}: {}",
            crate::labels::WORK[1],
            crate::labels::DIFF[4]
        )));
        assert!(result.contains(&format!(
            "  {}: 10 {}",
            crate::labels::OUTCOME[6],
            crate::labels::UI.timing.millisecond
        )));
        assert!(!result.contains("+ new"));
    }

    #[test]
    fn groups_current_results_without_treating_tool_output_as_terminal_commands() {
        let mut log = ToolLog::default();
        assert!(log.apply(json!({"type":"tool","id":"a","name":"shell","arguments":"{\"command\":\"echo hi\"}"})).unwrap().contains("echo hi"));
        log.apply(json!({"type":"tool_result","id":"a","display":{"output":"text\u{1b}[2J"}}));
        let details = log.details(1, true).unwrap();
        assert!(
            details.contains(&format!(
                "{}:\n    echo hi\n  {}:",
                crate::labels::ACTIVITY.shell_command,
                crate::labels::UI.result
            )) && !details.contains("\u{1b}")
        );
        assert!(!details.contains(&format!("  {}:", crate::labels::CONTEXT[4])));
        log.apply(json!({"type":"tool","id":"a","name":"edit","arguments":"{}"}));
        log.interrupt_pending();
        assert!(
            log.details(2, false)
                .unwrap()
                .contains(&crate::labels::OUTCOME[8])
        );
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
