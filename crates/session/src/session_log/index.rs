//! Read-only CLI and Share projection. Keep open generation handles, not a second transcript.
use super::{DisplayRevision, LOG_MAX, SNAPSHOT_MAX, apply, log_path, stamp};
use anyhow::{Context, Result, bail, ensure};
use serde::{
    Deserialize,
    de::{Error, SeqAccess, Visitor},
};

const MAX_MESSAGES: usize = 1_000_000;

// Build spans as the array is decoded. One borrowed anchor lets us relocate
// the whole array into its file without retaining a fat pointer per row.
struct Messages<'a> {
    anchor: Option<&'a RawValue>,
    spans: Vec<Span>,
}

impl Messages<'_> {
    fn locate(mut self, source: &[u8], roles: &mut Roles, keep: usize) -> Result<Vec<Span>> {
        roles
            .users
            .truncate(roles.users.partition_point(|&n| (n as usize) < keep));
        roles
            .tools
            .truncate(roles.tools.partition_point(|&(n, _)| (n as usize) < keep));
        if let Some(first) = self.anchor {
            let base = (first.get().as_ptr() as usize)
                .checked_sub(source.as_ptr() as usize)
                .filter(|&n| n < source.len())
                .context("invalid message anchor")?;
            for (n, span) in self.spans.iter_mut().enumerate() {
                let start = base + span.start as usize;
                ensure!(
                    start + span.len as usize <= source.len(),
                    "invalid message range"
                );
                span.start = start.try_into()?;
                let raw = &source[start..start + span.len as usize];
                roles.push(raw, (keep + n).try_into()?);
            }
        }
        Ok(self.spans)
    }
}
#[derive(Default)]
struct Roles {
    users: Vec<u32>,
    tools: Vec<(u32, u32)>,
}

// A negative filter only. The caller still matches the full ID on the validated row.
fn tool_key(id: &str) -> u32 {
    use std::hash::{DefaultHasher, Hasher};
    let mut hash = DefaultHasher::new();
    hash.write(id.as_bytes());
    hash.finish() as u32
}

impl Roles {
    fn push(&mut self, bytes: &[u8], position: u32) {
        #[derive(Deserialize)]
        struct Role<'a> {
            role: String,
            #[serde(borrow)]
            tool_call_id: Option<&'a RawValue>,
        }
        let Ok(raw) = std::str::from_utf8(bytes) else {
            return;
        };
        if !raw.contains(r#""user""#) && !raw.contains(r#""tool""#) && !raw.contains(r"\u") {
            return;
        }
        if let Ok(row) = serde_json::from_str::<Role>(raw) {
            match row.role.as_str() {
                "user" => self.users.push(position),
                "tool" => {
                    let key = row.tool_call_id.and_then(|id| {
                        let raw = id.get();
                        if !raw.contains('\\') {
                            return Some(tool_key(raw.strip_prefix('"')?.strip_suffix('"')?));
                        }
                        serde_json::from_str::<String>(raw)
                            .ok()
                            .map(|id| tool_key(&id))
                    });
                    self.tools.push((position, key.unwrap_or_default()));
                }
                _ => {}
            }
        }
    }
}

impl<'de: 'a, 'a> Deserialize<'de> for Messages<'a> {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Bounded;
        impl<'de> Visitor<'de> for Bounded {
            type Value = Messages<'de>;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("a bounded array of messages")
            }
            fn visit_seq<S: SeqAccess<'de>>(self, mut seq: S) -> Result<Self::Value, S::Error> {
                let mut spans = Vec::new();
                let mut anchor = None;
                while let Some(entry) = seq.next_element::<&'de RawValue>()? {
                    if spans.len() == MAX_MESSAGES {
                        return Err(S::Error::custom("too many history messages"));
                    }
                    let first = anchor.get_or_insert(entry);
                    let bytes = entry.get().as_bytes();
                    let offset = (bytes.as_ptr() as usize)
                        .checked_sub(first.get().as_ptr() as usize)
                        .ok_or_else(|| S::Error::custom("invalid message order"))?;
                    if spans.len() == spans.capacity() && spans.len() >= 65536 {
                        spans.reserve_exact(65536.min(MAX_MESSAGES - spans.len()));
                    }
                    spans.push(Span {
                        start: offset.try_into().map_err(S::Error::custom)?,
                        len: bytes.len().try_into().map_err(S::Error::custom)?,
                        hash: fingerprint(bytes),
                    });
                }
                Ok(Messages { anchor, spans })
            }
        }
        d.deserialize_seq(Bounded)
    }
}
use serde_json::{Value, json, value::RawValue};
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::Path,
    sync::{Arc, Mutex},
};

#[derive(Deserialize)]
struct Header<'a> {
    version: u64,
    #[serde(default)]
    segments: Vec<super::segments::Part>,
    workspace: String,
    log_generation: Option<String>,
    #[serde(default)]
    message_runs: Vec<(usize, uuid::Uuid)>,
    #[serde(borrow)]
    messages: Messages<'a>,
    #[serde(borrow)]
    journal: Option<&'a RawValue>,
    #[serde(borrow)]
    task_card: Option<&'a RawValue>,
    #[serde(borrow)]
    fork_origin: Option<&'a RawValue>,
    #[serde(borrow)]
    session_meter: Option<&'a RawValue>,
    #[serde(borrow)]
    context_folds: Option<&'a RawValue>,
    #[serde(borrow)]
    context_undo: Option<&'a RawValue>,
    #[serde(default, borrow)]
    older_projections: Vec<&'a RawValue>,
}

#[derive(Deserialize)]
struct Frame<'a> {
    seq: u64,
    #[serde(borrow)]
    change: &'a RawValue,
}

#[derive(Deserialize)]
struct Patch<'a> {
    op: &'a str,
    keep: Option<usize>,
    seed: Option<uuid::Uuid>,
    #[serde(borrow)]
    tail: Option<Messages<'a>>,
    #[serde(borrow)]
    folds: Option<&'a RawValue>,
}

fn fold_span(raw: &RawValue, source: &[u8], journal: bool) -> (Span, bool) {
    let bytes = raw.get().as_bytes();
    let offset = bytes.as_ptr() as usize - source.as_ptr() as usize;
    (
        Span {
            start: offset as u32,
            len: bytes.len() as u32,
            hash: fingerprint(bytes),
        },
        journal,
    )
}

struct Span {
    start: u32,
    len: u32,
    hash: [u8; 16],
}

// Limit container expansion before constructing a serde_json::Value. Count
// separators outside strings, so large logs and inline images remain readable.
fn check_shape(bytes: &[u8]) -> Result<()> {
    let (mut string, mut escape, mut nodes) = (false, false, 0);
    for &byte in bytes {
        match byte {
            _ if escape => escape = false,
            b'\\' if string => escape = true,
            b'"' => string = !string,
            b'[' | b'{' | b',' | b':' if !string => {
                nodes += 1;
                ensure!(nodes <= 65536, "history record too complex to display");
            }
            _ => {}
        }
    }
    Ok(())
}

fn fingerprint(bytes: &[u8]) -> [u8; 16] {
    Sha256::digest(bytes)[..16].try_into().unwrap()
}

fn append(
    spans: &mut Vec<Span>,
    roles: &mut Roles,
    source: &[u8],
    messages: Messages<'_>,
) -> Result<()> {
    let messages = messages.locate(source, roles, spans.len())?;
    ensure!(
        spans.len() + messages.len() <= MAX_MESSAGES,
        "too many history messages"
    );
    if spans.is_empty() {
        *spans = messages;
        return Ok(());
    }
    // Avoid doubling a near-million-row index for a small journal append.
    if spans.len() + messages.len() > spans.capacity() {
        let slack = (spans.len() / 4).min(4096);
        spans.reserve_exact((messages.len() + slack).min(MAX_MESSAGES - spans.len()));
    }
    spans.extend(messages);
    Ok(())
}

pub struct Index {
    folds: Option<(Span, bool)>,
    snapshot: Mutex<File>,
    path: std::path::PathBuf,
    parts: Vec<(usize, super::segments::Part)>,
    cache: Mutex<Option<(usize, Vec<u8>)>>,
    journal: Option<Mutex<File>>,
    workspace: String,
    pub metadata: Value,
    // The public display index deliberately strips call IDs and result payloads.
    pub(crate) tool_receipts: std::collections::HashMap<String, i_protocol::harness::HarnessEvent>,
    // A commit can only retain a prefix and replace its suffix. All rows
    // from the original snapshot therefore precede all journal rows.
    snapshot_count: usize,
    spans: Vec<Span>,
    roles: Roles,
    runs: Vec<(usize, uuid::Uuid)>,
    pub(crate) revision: Option<DisplayRevision>,
    pub question: Option<Value>,
}

fn open(path: &Path, limit: usize) -> Result<(File, Vec<u8>)> {
    ensure!(
        std::fs::symlink_metadata(path)?.is_file(),
        "expected a regular session file"
    );
    let mut file = File::open(path)?;
    let len = file.metadata()?.len();
    ensure!(
        len <= limit as u64,
        "session storage exceeds its size limit"
    );
    let mut bytes = vec![0; len as usize];
    file.read_exact(&mut bytes)?;
    Ok((file, bytes))
}

pub(super) fn position_id(runs: &[(usize, uuid::Uuid)], len: usize, n: usize) -> Option<String> {
    if n >= len {
        return None;
    }
    let i = runs.partition_point(|(start, _)| *start <= n);
    let (start, seed) = runs.get(i.checked_sub(1)?)?;
    Some(format!("{}:{}", seed.simple(), n - start))
}

impl Index {
    #[cfg(test)]
    pub fn retained_span_bytes(&self) -> usize {
        self.spans.capacity() * std::mem::size_of::<Span>()
    }
    pub fn message_id(&self, n: usize) -> Option<String> {
        position_id(&self.runs, self.len(), n)
    }
    pub fn is_empty(&self) -> bool {
        self.spans.is_empty()
    }
    pub fn len(&self) -> usize {
        self.spans.len()
    }
    // The interrupted question is a display-only row; never add it to the
    // model history or let it shift persistent message IDs.
    pub fn dialogue_len(&self) -> usize {
        self.len() + usize::from(self.question.is_some())
    }
    pub fn dialogue_row(&self, position: usize) -> Result<Value> {
        if position == self.len() {
            return self
                .question
                .clone()
                .context("missing interrupted question");
        }
        let mut row = self.read(position)?;
        if row["role"] == "user"
            && row["_i_local_input"] == true
            && let Some(text) = row["content"].as_str()
            && let Some(reply) = crate::dialogue::matched_reply(
                self,
                position,
                text,
                row["_steering_id"].as_str(),
                &serde_json::from_value::<Vec<String>>(row["_i_reviewed_inputs"].clone())
                    .unwrap_or_default(),
            )?
        {
            row["content"] = Value::String(reply);
        }
        Ok(row)
    }
    /// Soft source byte budget. Readers finish at least one visible entry,
    /// keeping tool calls and their results together across page boundaries.
    pub const DIALOGUE_PAGE_BYTES: usize = 1024 * 1024;

    pub fn record_bytes(&self, position: usize) -> Option<usize> {
        self.spans.get(position).map(|s| s.len as usize)
    }
    pub fn user_positions(&self) -> &[u32] {
        &self.roles.users
    }
    pub fn is_tool_output(&self, position: usize) -> bool {
        u32::try_from(position)
            .is_ok_and(|n| self.roles.tools.binary_search_by_key(&n, |t| t.0).is_ok())
    }
    pub fn matching_tool_results<'a>(
        &'a self,
        range: std::ops::Range<usize>,
        ids: &'a [&str],
    ) -> impl Iterator<Item = Result<Value>> + 'a {
        let keys = ids.iter().map(|id| tool_key(id)).collect::<Vec<_>>();
        let tools = &self.roles.tools;
        let start = tools.partition_point(|&(pos, _)| (pos as usize) < range.start);
        let end = tools.partition_point(|&(pos, _)| (pos as usize) < range.end);
        tools[start.min(end)..end]
            .iter()
            .rev()
            .filter(move |(_, key)| keys.contains(key))
            .map(|&(position, _)| self.read(position as usize))
            .filter(move |row| match row {
                Ok(row) => row["tool_call_id"]
                    .as_str()
                    .is_some_and(|id| ids.contains(&id)),
                Err(_) => true,
            })
    }
    pub fn read(&self, position: usize) -> Result<Value> {
        let span = self
            .spans
            .get(position)
            .context("invalid session position")?;
        if position < self.snapshot_count {
            let i = self.parts.partition_point(|(end, _)| *end <= position);
            if let Some((_, part)) = self.parts.get(i) {
                let mut cache = self
                    .cache
                    .lock()
                    .map_err(|_| anyhow::anyhow!("session segment unavailable"))?;
                if cache.as_ref().is_none_or(|(id, _)| *id != i) {
                    *cache = Some((i, part.read(&self.path)?));
                }
                let data = &cache.as_ref().unwrap().1;
                let start = span.start as usize;
                let raw = data
                    .get(start..start + span.len as usize)
                    .context("invalid archived message")?;
                ensure!(fingerprint(raw) == span.hash, "archived message changed");
                check_shape(raw)?;
                return Ok(serde_json::from_slice(raw)?);
            }
        }
        self.read_span(span, position >= self.snapshot_count)
    }
    pub fn projection_stats(&self) -> Result<i_context_budget::ProjectionStats> {
        let folds = match &self.folds {
            Some((span, journal)) => self.read_span(span, *journal)?,
            None => Value::Null,
        };
        Ok(i_context_budget::ProjectionStats::from_snapshot(
            self.len(),
            &folds,
        ))
    }
    fn read_span(&self, span: &Span, journal: bool) -> Result<Value> {
        let file = if journal {
            self.journal.as_ref().context("missing journal")?
        } else {
            &self.snapshot
        };
        let mut bytes = vec![0; span.len as usize];
        {
            let mut file = file
                .lock()
                .map_err(|_| anyhow::anyhow!("history file unavailable"))?;
            file.seek(SeekFrom::Start(span.start.into()))?;
            file.read_exact(&mut bytes)?;
        }
        ensure!(
            fingerprint(&bytes) == span.hash,
            "session message changed during pagination"
        );
        check_shape(&bytes)?;
        Ok(serde_json::from_slice(&bytes)?)
    }

    pub fn build(path: &Path, workspace: &Path) -> Result<Self> {
        Self::scan(path, Some(workspace))
    }
    // The console and footer live on the same thread. Keep only the most
    // recent revision here; Share manages its own multi-reader lifetime.
    pub fn shared(path: &Path, workspace: Option<&Path>) -> Result<Arc<Self>> {
        thread_local! {
            static LAST: std::cell::RefCell<Option<Arc<Index>>> = const {std::cell::RefCell::new(None)};
        }
        if let Some(hit) = LAST.with_borrow(|slot| {
            slot.as_ref()
                .filter(|idx| idx.revision.as_ref().is_some_and(|r| r.current(path)))
                .cloned()
        }) {
            ensure!(
                workspace.is_none_or(|w| Path::new(&hit.workspace) == w),
                "invalid session or workspace"
            );
            return Ok(hit);
        }
        let index = Arc::new(Self::scan(path, workspace)?);
        LAST.set(index.revision.as_ref().map(|_| index.clone()));
        Ok(index)
    }
    fn scan(path: &Path, workspace: Option<&Path>) -> Result<Self> {
        for _ in 0..3 {
            let before = stamp(path).context("missing session snapshot")?;
            let (snapshot, bytes) = open(path, SNAPSHOT_MAX)?;
            let header: Header = serde_json::from_slice(&bytes)?;
            ensure!(
                workspace.is_none_or(|w| Path::new(&header.workspace) == w),
                "invalid session or workspace"
            );
            let mut state = json!({});
            for (name, value) in [
                ("journal", header.journal),
                ("task_card", header.task_card),
                ("fork_origin", header.fork_origin),
                ("session_meter", header.session_meter),
            ] {
                if let Some(raw) = value {
                    check_shape(raw.get().as_bytes())?;
                    state[name] = serde_json::from_str(raw.get())?;
                }
            }
            let mut folds = header
                .context_folds
                .map(|raw| fold_span(raw, &bytes, false));
            let mut undo = header.context_undo.map(|raw| fold_span(raw, &bytes, false));
            let mut older: Vec<_> = header
                .older_projections
                .iter()
                .map(|raw| Some(fold_span(raw, &bytes, false)))
                .collect();
            let mut roles = Roles::default();
            ensure!(
                super::segments::validate(header.version, &header.segments)? <= super::FULL_MAX
                    && header.segments.iter().map(|p| p.count).sum::<usize>() <= MAX_MESSAGES,
                "history too large for full display index; use --sessions page"
            );
            let mut parts = Vec::new();
            let mut spans = Vec::new();
            for part in header.segments {
                let data = part.read(path)?;
                let rows: Messages = serde_json::from_slice(&data)?;
                ensure!(
                    rows.spans.len() == part.count,
                    "session segment count mismatch"
                );
                append(&mut spans, &mut roles, &data, rows)?;
                parts.push((spans.len(), part));
            }
            append(&mut spans, &mut roles, &bytes, header.messages)?;
            let mut snapshot_count = spans.len();
            let workspace_name = header.workspace;
            let mut runs = header.message_runs;
            ensure!(
                runs.windows(2).all(|pair| pair[0].0 < pair[1].0)
                    && runs.last().is_none_or(|r| r.0 <= spans.len()),
                "invalid message ID ranges"
            );
            let generation = header.log_generation;
            drop(bytes);
            let mut journal = None;
            let mut revision = None;
            if let Some(generation) = generation {
                let log = log_path(path, &generation)?;
                let (file, data) = match open(&log, LOG_MAX) {
                    Err(e)
                        if e.downcast_ref::<std::io::Error>()
                            .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound) =>
                    {
                        continue;
                    }
                    other => other?,
                };
                let mut end = 0;
                for (i, line) in data.split_inclusive(|&b| b == b'\n').enumerate() {
                    let Some(line) = line.strip_suffix(b"\n") else {
                        break;
                    };
                    let frame: Frame = serde_json::from_slice(super::checked_body(line)?)?;
                    ensure!(
                        frame.seq == i as u64 + 1,
                        "missing or reordered session log entry"
                    );
                    let patch: Patch = serde_json::from_str(frame.change.get())?;
                    match patch.op {
                        "commit" => {
                            let keep = patch.keep.context("missing commit prefix")?;
                            if keep < spans.len() {
                                older.clear();
                            }
                            if let Some(raw) = patch.folds {
                                if keep == spans.len() {
                                    older.push(undo.take());
                                    older.drain(..older.len().saturating_sub(3));
                                }
                                undo = folds.replace(fold_span(raw, &data, true));
                            }
                            ensure!(keep <= spans.len(), "invalid session commit prefix");
                            spans.truncate(keep);
                            snapshot_count = snapshot_count.min(keep);
                            if let Some(seed) = patch.seed {
                                runs.truncate(runs.partition_point(|(start, _)| *start < keep));
                                runs.push((keep, seed));
                            }
                            append(
                                &mut spans,
                                &mut roles,
                                &data,
                                patch.tail.context("missing commit tail")?,
                            )?;
                            state.as_object_mut().unwrap().remove("journal");
                        }
                        "batch" | "archived" | "tool" | "task_card" | "meter" | "forked" => {
                            check_shape(frame.change.get().as_bytes())?;
                            apply(&mut state, serde_json::from_str(frame.change.get())?)?
                        }
                        "undo_context" => {
                            folds = undo.take();
                            undo = older.pop().flatten();
                        }
                        "private_context_used" | "file_change" => {}
                        _ => bail!("unknown session log entry"),
                    }
                    end += line.len() + 1;
                }
                journal = Some(file);
                if let Some(current) = stamp(&log)
                    && current.1 == end as u64
                {
                    revision = Some(DisplayRevision {
                        path: path.to_path_buf(),
                        snapshot: before,
                        journal: Some((log, current)),
                    });
                }
            } else {
                revision = Some(DisplayRevision {
                    path: path.to_path_buf(),
                    snapshot: before,
                    journal: None,
                });
            }
            if stamp(path) != Some(before) {
                continue;
            }
            let question = crate::dialogue::interrupted_question(&state["journal"]);
            let tool_receipts = state["journal"]["calls"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|call| {
                    use i_protocol::harness::HarnessEvent as E;
                    let id = call["id"].as_str()?;
                    let event = match call["status"].as_str() {
                        Some("finished") => crate::steering::saved_tool_event(&call["result"]),
                        Some("waiting_user") => E::ToolCancelled,
                        Some("waiting_approval" | "pending") => E::ToolSkipped,
                        _ => E::ToolUnknown,
                    };
                    Some((id.to_owned(), event))
                })
                .collect();
            if let Some(journal) = state.get_mut("journal").filter(|row| !row.is_null()) {
                let details = crate::dialogue::recovery_details(journal);
                let statuses=journal["calls"].as_array().map(|calls|calls.iter().map(|c|json!({"status":c.get("status").cloned().unwrap_or(json!("pending"))})).collect::<Vec<_>>());
                *journal = json!({"calls":statuses,"details":details});
            }
            return Ok(Self {
                folds,
                snapshot: Mutex::new(snapshot),
                parts,
                path: path.into(),
                cache: Mutex::new(None),
                journal: journal.map(Mutex::new),
                workspace: workspace_name,
                metadata: state,
                tool_receipts,
                snapshot_count,
                spans,
                roles,
                runs,
                revision,
                question,
            });
        }
        bail!("session changed during indexing")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn projection_stats_track_snapshot_commit_and_undo_without_disclosing_content() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("session.json");
        let mut writer = super::super::Writer::open(&path, dir.path())?;
        let history = [json!({"role":"user","content":"private"})];
        let stats = || Index::build(&path, dir.path())?.projection_stats();
        writer.commit(&history, &json!({"image_folds":{"1:0":"private"}}))?;
        let before = stats()?;
        assert_eq!(before.folded_images, 1);
        writer.commit(
            &history,
            &json!({"2":"private","prefix_summary":{"cut":2,"note":"private"}}),
        )?;
        let changed = stats()?;
        assert_eq!(changed.folded_images, 0);
        assert_eq!(changed.folded_tool_batches, 1);
        assert_eq!(changed.summary_cut, Some(2));
        assert!(!serde_json::to_string(&changed)?.contains("private"));
        writer.commit(&history, &json!({"3":"private"}))?;
        writer.undo_context()?;
        assert_eq!(stats()?, changed);
        writer.undo_context()?;
        assert_eq!(stats()?, before);
        assert_eq!(
            super::super::read(&path)?["context_folds"]["image_folds"]["1:0"],
            "private"
        );
        Ok(())
    }
    #[test]
    fn shared_readers_reuse_only_the_same_workspace_and_revision() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.json");
        let mut writer = super::super::Writer::open(&path, dir.path()).unwrap();
        writer
            .commit(&[json!({"role":"user","content":"first"})], &Value::Null)
            .unwrap();
        let initial = Index::shared(&path, Some(dir.path())).unwrap();
        assert!(Arc::ptr_eq(&initial, &Index::shared(&path, None).unwrap()));
        assert!(Index::shared(&path, Some(&dir.path().join("other"))).is_err());
        writer
            .commit(&[json!({"role":"user","content":"second"})], &Value::Null)
            .unwrap();
        let next = Index::shared(&path, Some(dir.path())).unwrap();
        assert!(!Arc::ptr_eq(&initial, &next));
        assert_ne!(initial.message_id(0), next.message_id(0));
        let checkpoint = super::super::Checkpoint::open(&path, dir.path()).unwrap();
        assert_eq!(checkpoint.message_id(0), next.message_id(0));
        assert_eq!(checkpoint.message_id(1), None);
        assert_eq!(next.read(0).unwrap()["content"], "second");
        assert_eq!(initial.read(0).unwrap()["content"], "first");
    }

    #[test]
    fn interrupted_batch_retains_outcomes_but_not_private_payloads_in_display_metadata()
    -> Result<()> {
        use i_protocol::harness::HarnessEvent as E;
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("session.json");
        let cases = [
            ("finished", E::ToolFailed),
            ("waiting_user", E::ToolCancelled),
            ("waiting_approval", E::ToolSkipped),
            ("pending", E::ToolSkipped),
            ("executing", E::ToolUnknown),
        ];
        let mut calls = Vec::new();
        let mut results = Vec::new();
        for (status, _) in cases {
            let id = format!("private-{status}");
            calls.push(json!({"id":id,"function":{"name":"read","arguments":"private-path"}}));
            results.push(json!({"id":id,"status":status}));
        }
        results[0]["result"] = json!({"output":"private-text","_i_harness_outcome":"tool_failed"});
        results.push(json!({}));
        let snapshot = serde_json::to_vec(&json!({
            "version":1,"workspace":dir.path(),"messages":[],
            "journal":{"assistant":{"tool_calls":calls},"calls":results}
        }))?;
        std::fs::write(&path, &snapshot)?;
        let index = Index::build(&path, dir.path())?;
        assert_eq!(index.tool_receipts.len(), cases.len());
        let journal = &index.metadata["journal"];
        for (n, (status, outcome)) in cases.into_iter().enumerate() {
            assert_eq!(index.tool_receipts[&format!("private-{status}")], outcome);
            assert_eq!(journal["calls"][n], json!({"status":status}));
            assert_eq!(journal["details"][n]["name"], "read");
        }
        assert_eq!(journal["calls"][cases.len()], json!({"status":"pending"}));
        assert!(!index.metadata.to_string().contains("private-"));
        assert_eq!(index.dialogue_len(), 0);
        assert!(index.dialogue_row(0).is_err());
        assert_eq!(std::fs::read(path)?, snapshot);
        Ok(())
    }

    #[test]
    fn incomplete_frame_is_not_cached_and_invalid_commits_do_not_replace_the_prefix() -> Result<()>
    {
        use std::fs;
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("session.json");
        let generation = uuid::Uuid::new_v4().simple().to_string();
        let log = super::super::log_path(&path, &generation)?;
        let snapshot = serde_json::to_vec(&json!({"version":1,"workspace":dir.path(),
            "log_generation":generation,"messages":[{"role":"user","content":"first"}]}))?;
        fs::write(&path, &snapshot)?;
        let load = || Index::shared(&path, Some(dir.path()));
        assert!(load().is_err());
        let frame = |seq: usize, change: Value| {
            let body = json!({"seq":seq,"change":change}).to_string();
            format!("{:x} {body}\n", Sha256::digest(body.as_bytes()))
        };
        let commit = json!({"op":"commit","keep":1,"tail":[{"role":"assistant","content":"回答"}]});
        let data = frame(1, commit.clone());
        fs::write(&log, &data.as_bytes()[..data.len() - 1])?;
        let partial = load()?;
        assert_eq!(partial.len(), 1);
        assert!(partial.revision.is_none());
        assert!(partial.read(1).is_err());
        for (seq, change, reason) in [
            (2, commit, "missing or reordered"),
            (1, json!({"op":"unknown"}), "unknown session log entry"),
            (1, json!({"op":"commit","tail":[]}), "missing commit prefix"),
            (
                1,
                json!({"op":"commit","keep":2,"tail":[]}),
                "invalid session commit prefix",
            ),
            (1, json!({"op":"commit","keep":0}), "missing commit tail"),
        ] {
            let bad = frame(seq, change);
            fs::write(&log, &bad)?;
            let error = load().err().context("invalid log was accepted")?;
            assert!(error.to_string().contains(reason), "{error}");
            assert_eq!(fs::read_to_string(&log)?, bad);
            assert_eq!(partial.read(0)?["content"], "first");
        }
        fs::write(&log, data)?;
        let complete = load()?;
        assert_eq!(complete.len(), 2);
        assert_eq!(complete.read(1)?["content"], "回答");
        assert!(Arc::ptr_eq(&complete, &load()?));
        assert_eq!(fs::read(path)?, snapshot);
        Ok(())
    }

    #[test]
    fn user_positions_follow_replaced_and_deleted_suffixes() -> Result<()> {
        let mut roles = Roles::default();
        roles.push(br#"{"role":"u\u0073er"}"#, 0);
        roles.push(br#"{"role":"tool","data":{"role":"user"}}"#, 1);
        assert_eq!(roles.users, [0]);
        assert_eq!(roles.tools, [(1, 0)]);
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("session.json");
        let mut writer = super::super::Writer::open(&path, dir.path())?;
        for (roles, expected) in [
            ("utuu", vec![0, 2, 3]),
            ("uttuu", vec![0, 3, 4]),
            ("ut", vec![0]),
            ("tu", vec![1]),
        ] {
            let rows: Vec<_> = roles
                .chars()
                .map(|c| {
                    let role = if c == 'u' { "user" } else { "tool" };
                    json!({"role": role, "content": "user"})
                })
                .collect();
            writer.commit(&rows, &Value::Null)?;
            let index = Index::build(&path, dir.path())?;
            assert_eq!(index.user_positions(), expected);
            for (i, role) in roles.chars().enumerate() {
                assert_eq!(index.is_tool_output(i), role == 't');
            }
        }
        Ok(())
    }

    #[test]
    fn restoring_multimodal_rows_decodes_escaped_ids_without_inventing_user_input() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("session.json");
        let local = json!({"role":"user", "_i_local_input":true,
            "content":[{"type":"text", "text":"question"}]});
        let id = "step\"a\\b";
        let answer = json!({"role":"tool", "tool_call_id":id, "content":"done"});
        let snapshot = json!({"version":1, "workspace":dir.path(), "messages":[
            {"content":"user"}, local, {"role":"assistant", "content":"tool"},
            {"role":"tool","tool_call_id":7},answer
        ]});
        std::fs::write(&path, serde_json::to_vec(&snapshot)?)?;
        let index = Index::build(&path, dir.path())?;
        assert_eq!(index.user_positions(), &[1]);
        assert_eq!(index.dialogue_row(1)?, local);
        assert_eq!(index.matching_tool_results(0..4, &[id]).count(), 0);
        assert_eq!(index.matching_tool_results(0..5, &["7"]).count(), 0);
        assert_eq!(
            index
                .matching_tool_results(0..5, &[id])
                .collect::<Result<Vec<_>>>()?,
            [answer]
        );
        Ok(())
    }

    #[test]
    fn invalid_message_ranges_never_replace_a_readable_index_or_rewrite_the_snapshot() -> Result<()>
    {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("session.json");
        let first = uuid::Uuid::from_u128(1);
        let last = uuid::Uuid::from_u128(2);
        let mut snapshot = json!({"version":1, "workspace":dir.path(),
            "messages":[{"role":"user","content":"one"},{"role":"assistant","content":"two"}],
            "message_runs":[[0,first],[1,last]]});
        let original = serde_json::to_vec(&snapshot)?;
        std::fs::write(&path, &original)?;
        let prior = Index::shared(&path, Some(dir.path()))?;
        assert_eq!(prior.message_id(0), Some(format!("{}:0", first.simple())));
        assert_eq!(prior.message_id(1), Some(format!("{}:0", last.simple())));
        for (start, end) in [(1, 0), (0, 0), (0, 3)] {
            snapshot["message_runs"] = json!([[start, first], [end, last]]);
            let corrupt = serde_json::to_vec_pretty(&snapshot)?;
            let next = dir.path().join("replacement");
            std::fs::write(&next, &corrupt)?;
            std::fs::rename(next, &path)?;
            let err = Index::shared(&path, Some(dir.path()))
                .err()
                .context("invalid ranges were accepted")?;
            assert!(err.to_string().contains("invalid message ID ranges"));
            assert_eq!(std::fs::read(&path)?, corrupt);
            assert_eq!(prior.read(1)?["content"], "two");
        }
        std::fs::write(&path, original)?;
        let restored = Index::shared(&path, Some(dir.path()))?;
        assert_eq!(restored.message_id(1), prior.message_id(1));
        assert_eq!(restored.read(0)?, prior.read(0)?);
        Ok(())
    }

    #[test]
    fn answer_filter_rechecks_ids_and_tracks_replaced_journal_rows() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("session.json");
        let mut writer = super::super::Writer::open(&path, dir.path())?;
        let result = |id: &str| json!({"role":"tool","tool_call_id":id,"content":id});
        writer.commit(&[result("old"), result("gone")], &Value::Null)?;
        writer.commit(&[result("old"), result("new")], &Value::Null)?;
        let mut index = Index::build(&path, dir.path())?;
        assert_eq!(index.matching_tool_results(0..2, &["gone"]).count(), 0);
        assert_eq!(index.matching_tool_results(0..1, &["new"]).count(), 0);
        index.roles.tools[0].1 = tool_key("new"); // Simulate a hash collision.
        let rows = index
            .matching_tool_results(0..2, &["new"])
            .collect::<Result<Vec<_>>>()?;
        assert_eq!(rows, [result("new")]);
        Ok(())
    }

    #[test]
    fn snapshot_boundary_only_moves_left_across_journal_edits() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("session.json");
        let mut writer = super::super::Writer::open(&path, dir.path())?;
        for (text, boundary) in [("abc", 3), ("abcd", 3), ("axy", 1), ("axyz", 1), ("q", 0)] {
            let rows: Vec<_> = text
                .chars()
                .map(|c| json!({"role":"user","content":c}))
                .collect();
            writer.commit(&rows, &Value::Null)?;
            let index = Index::build(&path, dir.path())?;
            assert_eq!(index.snapshot_count, boundary);
            assert_eq!(index.len(), rows.len());
            for (i, row) in rows.iter().enumerate() {
                assert_eq!(&index.read(i)?, row);
            }
        }
        Ok(())
    }

    #[test]
    fn original_rows_stay_readable_across_concurrent_suffix_replacements() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("session.json");
        let mut writer = super::super::Writer::open(&path, dir.path())?;
        let rows: Vec<_> = (0..96)
            .map(
                |n| json!({"role":"user","content":format!("第{n}条\n[{{}}] \"{}", "x".repeat(n))}),
            )
            .collect();
        writer.commit(&rows[..32], &Value::Null)?;
        writer.commit(&rows, &Value::Null)?;
        let pinned = Index::shared(&path, Some(dir.path()))?;
        std::thread::scope(|scope| -> Result<()> {
            let read = || -> Result<()> {
                for (i, row) in rows.iter().enumerate().rev() {
                    assert_eq!(&pinned.read(i)?, row);
                }
                Ok(())
            };
            let other = scope.spawn(read);
            for keep in [80, 31, 0] {
                let mut next = rows[..keep].to_vec();
                next.push(json!({"role":"assistant","content":format!("suffix-{keep}")}));
                writer.commit(&next, &Value::Null)?;
                let current = Index::shared(&path, Some(dir.path()))?;
                assert_eq!(current.len(), keep + 1);
                assert_eq!(current.read(keep)?, next[keep]);
            }
            other.join().unwrap()?;
            read()
        })
    }

    #[test]
    #[ignore = "manual session scale benchmark; run in a separate process"]
    fn measure_session_restore() -> Result<()> {
        use std::{io::Write, time::Instant};
        let count: usize = std::env::var("I_BENCH_MESSAGES")?.parse()?;
        ensure!((32..=MAX_MESSAGES).contains(&count), "invalid size");
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("bench.json");
        let mut file = std::io::BufWriter::new(File::create(&path)?);
        let start = Instant::now();
        write!(
            file,
            r#"{{"version":1,"workspace":{},"messages":["#,
            json!(dir.path())
        )?;
        for i in 0..count {
            let role = if i % 2 == 0 { "user" } else { "assistant" };
            write!(
                file,
                r#"{}{{"role":"{role}","content":"message-{i:06}"}}"#,
                if i == 0 { "" } else { "," }
            )?;
        }
        file.write_all(b"]}")?;
        file.flush()?;
        file.get_ref().sync_all()?;
        let written = file.get_ref().metadata()?.len();
        drop(file);
        let write = start.elapsed();
        let start = Instant::now();
        let index = Index::shared(&path, Some(dir.path()))?;
        assert_eq!(index.len(), count);
        let mut read = written;
        for i in count - 32..count {
            let row = index.read(i)?;
            assert_eq!(row["content"], format!("message-{i:06}"));
            read += serde_json::to_vec(&row)?.len() as u64;
        }
        let first = start.elapsed();
        let start = Instant::now();
        assert!(Arc::ptr_eq(&index, &Index::shared(&path, None)?));
        let reuse = start.elapsed();
        let users = index.user_positions();
        assert_eq!(users.len(), count.div_ceil(2));
        assert!(users.iter().copied().eq((0..count as u32).step_by(2)));
        let user_bytes = index.roles.users.capacity() * std::mem::size_of::<u32>();
        if count == MAX_MESSAGES {
            assert!(index.retained_span_bytes() <= 24 * MAX_MESSAGES);
            assert!(user_bytes <= 2 * 1024 * 1024);
        }
        // Check sparse reads far outside the last page on a shared handle.
        // Keep this separate from cold indexing and same-thread reuse.
        let start = Instant::now();
        read += std::thread::scope(|scope| -> Result<u64> {
            let readers: Vec<_> = (0..4)
                .map(|lane| {
                    let index = &index;
                    scope.spawn(move || -> Result<u64> {
                        let mut bytes = 0;
                        for sample in 0..64 {
                            let i = (sample * 4 + lane) * (count - 1) / 255;
                            let row = index.read(i)?;
                            assert_eq!(row["content"], format!("message-{i:06}"));
                            bytes += serde_json::to_vec(&row)?.len() as u64;
                        }
                        Ok(bytes)
                    })
                })
                .collect();
            readers.into_iter().map(|r| r.join().unwrap()).sum()
        })?;
        eprintln!(
            "messages={count} write={write:?} first={first:?} reuse={reuse:?} retained_spans={} logical_read={read} logical_written={written} shared_reads_256_us={} user_positions={} user_index_bytes={user_bytes}",
            index.retained_span_bytes(),
            start.elapsed().as_micros(),
            users.len()
        );
        Ok(())
    }

    #[test]
    fn bounded_records_and_changed_sources_are_rejected() {
        assert!(check_shape(&vec![b','; 65537]).is_err());
        assert!(check_shape(format!(r#""{}""#, ",".repeat(70000)).as_bytes()).is_ok());
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.json");
        let text=json!({"version":1,"workspace":dir.path(),"messages":[{"role":"user","content":"before"}]}).to_string();
        std::fs::write(&path, &text).unwrap();
        let index = Index::build(&path, dir.path()).unwrap();
        std::fs::write(&path, text.replace("before", "change")).unwrap();
        assert!(index.read(0).is_err());
    }
}
