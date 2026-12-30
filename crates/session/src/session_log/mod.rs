//! Native session snapshots and a bounded, generation-scoped write-ahead log.
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

pub const SNAPSHOT_MAX: usize = 128 * 1024 * 1024;
const LOG_TARGET: usize = 4 * 1024 * 1024;
const LOG_MAX: usize = 64 * 1024 * 1024;
const RECORD_TARGET: u64 = 128;
// Large sessions should not rewrite a multi-MiB snapshot for a few KiB of
// small updates. Keep the byte limit and cap replay work independently.
fn rotation_due(seq: u64, bytes: usize, snapshot: usize) -> bool {
    bytes > LOG_TARGET || seq > 4096 || (seq > RECORD_TARGET && bytes >= snapshot / 4)
}
pub use i_context_budget::SAVED_TOOL_DIFF;
mod effect;
pub mod index;
mod resume;
mod segments;
pub use segments::{
    Checkpoint, FULL_MAX, rebuild_positions, remove_segments, split as segment_snapshot,
    visit_history, visit_history_until,
};

#[derive(Deserialize, Serialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum Change {
    Commit {
        seed: Option<uuid::Uuid>,
        keep: usize,
        tail: Vec<Value>,
        folds: Option<Value>,
    },
    Batch {
        value: Value,
    },
    Tool {
        id: String,
        status: String,
        result: Option<Value>,
    },
    Archived {
        outputs: Vec<(String, Value)>,
    },
    TaskCard {
        card: Option<Value>,
    },
    Forked {
        parent: String,
        through: usize,
        anchor: Option<String>,
    },
    Meter {
        totals: super::session_meter::Totals,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        completed: Option<uuid::Uuid>,
    },
    PrivateContextUsed,
    UndoContext,
    #[serde(rename = "file_change")]
    FileMutation {
        value: Value,
    },
}

#[derive(Deserialize, Serialize)]
struct Record {
    seq: u64,
    change: Change,
}

fn log_path(path: &Path, generation: &str) -> Result<PathBuf> {
    ensure!(
        generation.len() == 32 && generation.bytes().all(|b| b.is_ascii_hexdigit()),
        "invalid session log generation"
    );
    let mut name = path
        .file_name()
        .context("missing session filename")?
        .to_os_string();
    name.push(format!(".journal-{generation}"));
    Ok(path.with_file_name(name))
}

fn parent(path: &Path) -> &Path {
    path.parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

pub(super) fn create_private_dir(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new().mode(0o700).create(path)?;
    }
    #[cfg(not(unix))]
    fs::create_dir(path)?;
    sync_parent(path)
}

pub(super) fn sync_parent(path: &Path) -> Result<()> {
    #[cfg(unix)]
    File::open(parent(path))?.sync_all()?;
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

pub(super) fn bytes(path: &Path, max: usize) -> Result<Vec<u8>> {
    ensure!(
        fs::symlink_metadata(path)?.is_file(),
        "expected a regular session file"
    );
    let mut data = Vec::new();
    File::open(path)?
        .take(max as u64 + 1)
        .read_to_end(&mut data)?;
    ensure!(data.len() <= max, "session storage exceeds its size limit");
    Ok(data)
}

fn apply(state: &mut Value, change: Change) -> Result<()> {
    apply_after(state, change, || Ok(()))
}

// Validate first, then publish exactly once before changing the live view.
// Do not clone the transcript to roll back failed journal writes.
fn apply_after(
    state: &mut Value,
    change: Change,
    publish: impl FnOnce() -> Result<()>,
) -> Result<()> {
    apply_offset(state, change, 0, publish)
}

// WAL positions and message IDs are global even when immutable segments stay on disk.
fn apply_offset(
    state: &mut Value,
    change: Change,
    base: usize,
    publish: impl FnOnce() -> Result<()>,
) -> Result<()> {
    ensure!(state.is_object(), "invalid session checkpoint");
    match change {
        Change::Commit {
            keep,
            tail,
            folds,
            seed,
        } => {
            if seed.is_some() {
                ensure!(
                    state.get("message_runs").is_none_or(Value::is_array),
                    "invalid message IDs"
                );
            }
            let messages = state["messages"]
                .as_array_mut()
                .context("missing session messages")?;
            let local = keep
                .checked_sub(base)
                .context("commit replaces an immutable segment")?;
            ensure!(local <= messages.len(), "invalid session commit prefix");
            let replaced = local < messages.len();
            publish()?;
            messages.truncate(local);
            messages.extend(tail);
            if replaced {
                state.as_object_mut().unwrap().remove("older_projections");
            }
            if let Some(seed) = seed {
                let runs = state
                    .as_object_mut()
                    .unwrap()
                    .entry("message_runs")
                    .or_insert_with(|| json!([]))
                    .as_array_mut()
                    .context("invalid message IDs")?;
                while runs
                    .last()
                    .is_some_and(|r| r[0].as_u64().is_some_and(|start| start >= keep as u64))
                {
                    runs.pop();
                }
                runs.push(json!([keep, seed]));
            }
            if let Some(folds) = folds {
                let previous = state.get("context_folds").cloned().unwrap_or(Value::Null);
                if previous != folds
                    && (!previous.is_null()
                        || folds.as_object().is_some_and(|rows| !rows.is_empty()))
                {
                    if !replaced
                        && let Some(old) = state.as_object_mut().unwrap().remove("context_undo")
                    {
                        let mut versions = state
                            .as_object_mut()
                            .unwrap()
                            .remove("older_projections")
                            .unwrap_or(json!([]));
                        if let Some(rows) = versions.as_array_mut() {
                            rows.push(old);
                            rows.drain(..rows.len().saturating_sub(3));
                            while !rows.is_empty()
                                && rows.iter().map(message_len).sum::<usize>() > 512 * 1024
                            {
                                rows.remove(0);
                            }
                            state["older_projections"] = versions;
                        }
                    }
                    state["context_undo"] = previous;
                }
                state["context_folds"] = folds;
            }
            state.as_object_mut().unwrap().remove("journal");
        }
        Change::Batch { value } => {
            publish()?;
            state["journal"] = value;
        }
        Change::Tool { id, status, result } => {
            let item = state
                .get_mut("journal")
                .and_then(|journal| journal.get_mut("calls"))
                .context("missing session tool batch")?
                .as_array_mut()
                .context("missing session tool batch")?
                .iter_mut()
                .find(|item| item["id"] == id)
                .context("unknown session tool call")?;
            ensure!(
                matches!(
                    (item["status"].as_str(), status.as_str()),
                    (
                        Some("pending"),
                        "waiting_approval" | "waiting_user" | "executing" | "finished"
                    ) | (
                        Some("waiting_approval"),
                        "waiting_approval" | "waiting_user" | "executing" | "finished"
                    ) | (Some("waiting_user" | "executing" | "finished"), "finished")
                ),
                "invalid session tool transition"
            );
            publish()?;
            item["status"] = json!(status);
            if let Some(result) = result {
                item["result"] = result;
            }
        }
        Change::Archived { outputs } => {
            let calls = state
                .get_mut("journal")
                .and_then(|journal| journal.get_mut("calls"))
                .and_then(Value::as_array_mut)
                .context("missing session tool batch")?;
            let updates = outputs
                .into_iter()
                .map(|(id, result)| {
                    let index = calls
                        .iter()
                        .position(|call| call["id"] == id && call["status"] == "finished")
                        .context("archived result is not finished")?;
                    Ok((index, result))
                })
                .collect::<Result<Vec<_>>>()?;
            publish()?;
            for (index, result) in updates {
                calls[index]["result"] = result;
            }
        }
        Change::Forked {
            parent,
            through,
            anchor,
        } => {
            ensure!(
                state["fork_origin"].is_null(),
                "thread already has an origin"
            );
            publish()?;
            state["fork_origin"] = json!({"parent":parent,"through":through,"anchor":anchor});
        }
        Change::TaskCard { card } => {
            publish()?;
            if let Some(card) = card {
                state["task_card"] = card;
            } else {
                state
                    .as_object_mut()
                    .context("invalid session state")?
                    .remove("task_card");
            }
        }
        Change::Meter { totals, completed } => {
            let meter = serde_json::to_value(totals)?;
            publish()?;
            state["session_meter"] = meter;
            if let Some(key) = completed {
                state["completed_turn_key"] = json!(key);
            }
        }
        Change::PrivateContextUsed => {
            publish()?;
            state["private_context_used"] = json!(true);
        }
        Change::UndoContext => {
            ensure!(
                state.get("context_undo").is_some(),
                "no previous context projection"
            );
            publish()?;
            let previous = state
                .as_object_mut()
                .context("invalid session checkpoint")?
                .remove("context_undo")
                .context("no previous context projection")?;
            state["context_folds"] = previous;
            if let Some(old) = state
                .get_mut("older_projections")
                .and_then(Value::as_array_mut)
                .and_then(Vec::pop)
            {
                state["context_undo"] = old;
            }
        }
        Change::FileMutation { value } => {
            ensure!(
                state["file_changes"].is_null() || state["file_changes"].is_array(),
                "invalid file change history"
            );
            publish()?;
            if state["file_changes"].is_null() {
                state["file_changes"] = json!([]);
            }
            let changes = state["file_changes"]
                .as_array_mut()
                .context("invalid file change history")?;
            changes.push(value);
            if changes.len() > 8 {
                changes.remove(0);
            }
        }
    }
    Ok(())
}

struct Loaded {
    state: Value,
    log: Option<PathBuf>,
    seq: u64,
    end: usize,
}

fn load(path: &Path, hydrate_images: bool) -> Result<Loaded> {
    load_window(path, hydrate_images, false).map(|(loaded, _)| loaded)
}
fn load_window(
    path: &Path,
    hydrate_images: bool,
    window: bool,
) -> Result<(Loaded, Vec<segments::Part>)> {
    for _ in 0..3 {
        let mut state: Value = serde_json::from_slice(&bytes(path, SNAPSHOT_MAX)?)
            .context("parse session snapshot")?;
        let parts: Vec<segments::Part> = if window && state["version"] == 2 {
            let parts = serde_json::from_value::<Vec<segments::Part>>(
                state
                    .as_object_mut()
                    .unwrap()
                    .remove("segments")
                    .context("missing segments")?,
            )?;
            segments::validate(2, &parts)?;
            state["version"] = json!(1);
            parts
        } else {
            segments::expand(path, &mut state)?;
            Vec::new()
        };
        let base = parts.iter().map(|p| p.count).sum::<usize>();
        ensure!(
            state["version"] == 1 && state["messages"].is_array(),
            "invalid session snapshot"
        );
        let Some(generation) = state.get("log_generation") else {
            if hydrate_images {
                super::session_images::convert(path, &mut state, false)?;
            }
            return Ok((
                Loaded {
                    state,
                    log: None,
                    seq: 0,
                    end: 0,
                },
                parts,
            ));
        };
        let log = log_path(
            path,
            generation
                .as_str()
                .context("invalid session log generation")?,
        )?;
        let data = match bytes(&log, LOG_MAX) {
            Ok(data) => data,
            Err(error)
                if error
                    .downcast_ref::<io::Error>()
                    .is_some_and(|e| e.kind() == io::ErrorKind::NotFound) =>
            {
                continue;
            }
            Err(error) => return Err(error),
        };
        let mut seq: u64 = 0;
        let mut end = 0;
        for line in data.split_inclusive(|&byte| byte == b'\n') {
            let Some(line) = line.strip_suffix(b"\n") else {
                break;
            };
            let content = checked_body(line)?;
            let record: Record =
                serde_json::from_slice(content).context("parse session log entry")?;
            ensure!(
                record.seq == seq + 1,
                "missing or reordered session log entry"
            );
            apply_offset(&mut state, record.change, base, || Ok(()))?;
            seq = record.seq;
            end += line.len() + 1;
        }
        if hydrate_images {
            super::session_images::convert(path, &mut state, false)?;
        }
        return Ok((
            Loaded {
                state,
                log: Some(log),
                seq,
                end,
            },
            parts,
        ));
    }
    bail!("session log missing or snapshot changed while reading");
}

pub fn read(path: &Path) -> Result<Value> {
    Ok(load(path, true)?.state)
}

pub fn inspect(path: &Path) -> Result<Value> {
    Ok(load(path, false)?.state)
}

pub fn belongs_to(state: &Value, workspace: &Path) -> bool {
    workspace
        .to_str()
        .is_some_and(|path| state["workspace"].as_str() == Some(path))
}

// Display only. Never use cached state for admission, billing or recovery.
type Stamp = (std::time::SystemTime, u64);
fn stamp(path: &Path) -> Option<Stamp> {
    let meta = fs::symlink_metadata(path).ok()?;
    meta.is_file()
        .then_some((meta.modified().ok()?, meta.len()))
}

/// Cheap display hint only. A writer must still acquire the lock and reopen.
/// Cache the generation path so idle polls only stat the snapshot and journal.
pub struct DisplayWatch {
    pending: bool,
    path: PathBuf,
    snapshot: Option<Stamp>,
    log: Option<PathBuf>,
    tail: Option<Stamp>,
}

impl DisplayWatch {
    pub fn new(path: &Path) -> Self {
        let snapshot = stamp(path);
        let log = snapshot
            .and_then(|_| resume::generation(path))
            .and_then(|id| log_path(path, &id).ok());
        let tail = log.as_deref().and_then(stamp);
        Self {
            pending: is_busy(path).unwrap_or(false),
            path: path.to_owned(),
            snapshot,
            log,
            tail,
        }
    }

    pub fn changed(&mut self, path: &Path) -> bool {
        if self.path != path {
            *self = Self::new(path);
            return false;
        }
        let snapshot = stamp(path);
        let tail = self.log.as_deref().and_then(stamp);
        if snapshot.is_none() || (!self.pending && snapshot == self.snapshot && tail == self.tail) {
            return false;
        }
        if is_busy(path).unwrap_or(true) {
            return false;
        }
        *self = Self::new(path);
        true
    }
}

pub(super) struct DisplayRevision {
    path: PathBuf,
    snapshot: Stamp,
    journal: Option<(PathBuf, Stamp)>,
}

impl DisplayRevision {
    pub fn current(&self, path: &Path) -> bool {
        self.path == path
            && stamp(path) == Some(self.snapshot)
            && self
                .journal
                .as_ref()
                .is_none_or(|(log, expected)| stamp(log) == Some(*expected))
    }
}

pub(super) fn display_meter(path: &Path) -> Option<super::session_meter::Totals> {
    let index = index::Index::shared(path, None).ok()?;
    serde_json::from_value(index.metadata.get("session_meter")?.clone()).ok()
}

/// Check the existing writer guard without creating a lock directory or file.
pub fn is_busy(path: &Path) -> Result<bool> {
    let parent = path.parent().context("session path needs a parent")?;
    let directory = parent.join(".i-session-locks");
    let lock = directory.join(path.file_name().context("session filename required")?);
    for (candidate, directory) in [(directory.as_path(), true), (lock.as_path(), false)] {
        match fs::symlink_metadata(candidate) {
            Ok(meta) => ensure!(
                if directory {
                    meta.is_dir()
                } else {
                    meta.is_file()
                },
                "expected a regular session lock entry"
            ),
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(error.into()),
        }
    }
    let file = OpenOptions::new().read(true).write(true).open(lock)?;
    match file.try_lock() {
        Ok(()) => {
            file.unlock()?;
            Ok(false)
        }
        Err(fs::TryLockError::WouldBlock) => Ok(true),
        Err(fs::TryLockError::Error(error)) => Err(error.into()),
    }
}

/// The caller holds the session lock for the lifetime of the writer.
pub struct Writer {
    rewind_turn: uuid::Uuid,
    rewind_index: usize,
    hidden: usize,
    seal: Option<String>,
    lazy_images: bool,
    image_refs: std::collections::BTreeSet<String>,
    path: PathBuf,
    loaded: Loaded,
    message_bytes: usize,
    poisoned: bool,
    #[cfg(test)]
    fault: Option<tests::WriteFault>,
}

fn message_len(value: &Value) -> usize {
    value.to_string().len() + 1
}

impl Writer {
    pub fn requires_reopen(&self) -> bool {
        self.poisoned
    }

    pub fn state(&self) -> &Value {
        &self.loaded.state
    }

    pub fn open(path: &Path, workspace: &Path) -> Result<Self> {
        Self::open_inner(path, workspace, false)
    }

    pub fn open_for_turn(path: &Path, workspace: &Path) -> Result<Self> {
        Self::open_inner(path, workspace, true)
    }

    fn open_inner(path: &Path, workspace: &Path, lazy: bool) -> Result<Self> {
        ensure!(workspace.to_str().is_some(), "invalid workspace path");
        let mut loaded = if path.try_exists()? {
            load(path, !lazy)?
        } else {
            Loaded {
                state: json!({"version":1,"workspace":workspace,"messages":[]}),
                log: None,
                seq: 0,
                end: 0,
            }
        };
        ensure!(
            belongs_to(&loaded.state, workspace),
            "session workspace mismatch"
        );
        // Recovery validates unfinished tool images as data URLs.
        if lazy && let Some(journal) = loaded.state.get_mut("journal") {
            super::session_images::convert(path, journal, false)?;
        }
        let image_refs = loaded.state["messages"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|m| m["content"].as_array().into_iter().flatten())
            .filter(|part| part["type"] == "image_url")
            .filter_map(|part| {
                part.pointer("/image_url/url/_i_image_blob")?
                    .as_str()
                    .map(str::to_owned)
            })
            .collect();
        let message_bytes = loaded.state["messages"]
            .as_array()
            .unwrap()
            .iter()
            .map(message_len)
            .sum();
        Ok(Self {
            rewind_turn: uuid::Uuid::new_v4(),
            rewind_index: 0,
            hidden: 0,
            seal: None,
            lazy_images: lazy,
            image_refs,
            path: path.into(),
            loaded,
            message_bytes,
            poisoned: false,
            #[cfg(test)]
            fault: None,
        })
    }

    pub fn contains_image(&self, id: &str) -> bool {
        self.image_refs.contains(id)
    }

    pub fn capture_images(&mut self, message: &mut Value) -> Result<()> {
        if self.lazy_images && message["content"].is_array() {
            super::session_images::convert_known(&self.path, message, true, &self.image_refs)?;
            self.image_refs.extend(
                message["content"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|part| part["type"] == "image_url")
                    .filter_map(|part| {
                        part.pointer("/image_url/url/_i_image_blob")?
                            .as_str()
                            .map(str::to_owned)
                    }),
            );
        }
        Ok(())
    }

    pub fn outgoing<'a>(&self, history: &'a [Value]) -> Result<std::borrow::Cow<'a, [Value]>> {
        if !history
            .iter()
            .flat_map(|m| m["content"].as_array().into_iter().flatten())
            .any(|part| part.pointer("/image_url/url/_i_image_blob").is_some())
        {
            return Ok(std::borrow::Cow::Borrowed(history));
        }
        ensure!(
            !self.image_refs.is_empty(),
            "unexpected session image reference"
        );
        let mut request = Value::Array(history.to_vec());
        super::session_images::convert_known(&self.path, &mut request, false, &self.image_refs)?;
        let Value::Array(rows) = request else {
            unreachable!()
        };
        Ok(std::borrow::Cow::Owned(rows))
    }

    fn snapshot(&mut self, mut state: Value, parts: Vec<segments::Part>) -> Result<()> {
        let started = std::time::Instant::now();
        let generation = uuid::Uuid::new_v4().simple().to_string();
        let new_log = log_path(&self.path, &generation)?;
        state["log_generation"] = json!(generation);
        let mut temp = tempfile::NamedTempFile::new_in(parent(&self.path))?;
        let mut encoded = state.clone();
        super::session_images::convert_known(&self.path, &mut encoded, true, &self.image_refs)?;
        segments::extend(&self.path, &mut encoded, parts)?;
        {
            let mut buffer = io::BufWriter::with_capacity(64 * 1024, &mut temp);
            serde_json::to_writer(&mut buffer, &encoded)?;
            buffer.flush()?;
        }
        let bytes = temp.as_file().metadata()?.len();
        ensure!(
            bytes <= SNAPSHOT_MAX as u64,
            "session checkpoint exceeds 128 MiB"
        );
        temp.as_file().sync_all()?;
        let log = tempfile::NamedTempFile::new_in(parent(&self.path))?;
        log.as_file().sync_all()?;
        log.persist_noclobber(&new_log)?;
        sync_parent(&self.path)?;
        self.poisoned = true;
        // A live index can still hold the old snapshot open on Windows.
        crate::state::persist_atomic(temp, &self.path).context("replace session snapshot")?;
        sync_parent(&self.path)?;
        let old_log = self.loaded.log.take();
        self.loaded = Loaded {
            state,
            log: Some(new_log),
            seq: 0,
            end: 0,
        };
        self.poisoned = false;
        // On systems without directory sync, retain the previous generation
        // rather than deleting an older snapshot's recovery path.
        #[cfg(unix)]
        if let Some(old) = old_log {
            let _ = fs::remove_file(old);
        }
        #[cfg(not(unix))]
        let _ = old_log;
        if started.elapsed().as_millis() >= 100
            && !(std::env::var_os("I_CONSOLE_TOOL_DETAILS").is_some()
                && std::env::var_os("I_APPROVAL_TOKEN").is_some())
        {
            eprintln!(
                "[session snapshot: {bytes} bytes in {} ms]",
                started.elapsed().as_millis()
            );
        }
        Ok(())
    }

    fn append(&mut self, change: Change, rotate: bool) -> Result<()> {
        let _worker = crate::steering::checkpoint_guard()?;
        ensure!(
            !self.poisoned,
            "session log must be reopened after a write failure"
        );
        let record = Record {
            seq: self.loaded.seq + 1,
            change,
        };
        let mut encoded = serde_json::to_value(&record)?;
        if self.hidden != 0
            && let Change::Commit { keep, .. } = &record.change
        {
            ensure!(*keep > 0, "cannot replace archived prefix");
            encoded["change"]["keep"] = json!(self.hidden + keep);
        }
        if matches!(record.change, Change::Meter { .. })
            && let Some(seal) = self.take_seal()
        {
            encoded["working_seal"] = seal;
        }
        super::session_images::convert_known(&self.path, &mut encoded, true, &self.image_refs)?;
        let mut frame = vec![b' '; 65];
        serde_json::to_writer(&mut frame, &encoded)?;
        let digest = Sha256::digest(&frame[65..]);
        write!(&mut frame[..64], "{digest:x}")?;
        frame.push(b'\n');
        let length = frame.len();
        if self.loaded.log.is_none()
            || (rotate
                && rotation_due(record.seq, self.loaded.end + length, self.message_bytes)
                && (encoded.get("working_seal").is_none() || self.loaded.end + length > LOG_MAX))
        {
            let mut state = self.loaded.state.clone();
            apply(&mut state, record.change)?;
            if self.hidden != 0 {
                let (mut full, parts) = load_window(&self.path, false, true)?;
                let base = parts.iter().map(|p| p.count).sum::<usize>();
                ensure!(
                    full.log == self.loaded.log
                        && full.seq == self.loaded.seq
                        && full.state["messages"]
                            .as_array()
                            .and_then(|v| base.checked_add(v.len()))
                            == Some(
                                self.hidden
                                    + self.loaded.state["messages"].as_array().unwrap().len()
                            ),
                    "session changed before rotation"
                );
                apply_offset(
                    &mut full.state,
                    serde_json::from_value(encoded["change"].take())?,
                    base,
                    || Ok(()),
                )?;
                self.snapshot(full.state, parts)?;
                state["log_generation"] = self.loaded.state["log_generation"].clone();
                self.loaded.state = state;
                return Ok(());
            }
            return self.snapshot(state, Vec::new());
        }
        ensure!(
            self.loaded.end + length <= LOG_MAX,
            "session log quota exceeded"
        );
        let log = self.loaded.log.as_ref().unwrap();
        ensure!(
            fs::symlink_metadata(log)?.is_file(),
            "expected regular session log"
        );
        let mut file = OpenOptions::new().write(true).open(log)?;
        use std::io::{Seek, SeekFrom};
        self.poisoned = true;
        apply_after(&mut self.loaded.state, record.change, || {
            // Discard only an incomplete suffix left by a prior interruption.
            let current = file.metadata()?.len();
            ensure!(
                current >= self.loaded.end as u64,
                "session log unexpectedly shortened"
            );
            if current > self.loaded.end as u64 {
                file.set_len(self.loaded.end as u64)?;
            }
            file.seek(SeekFrom::Start(self.loaded.end as u64))?;
            #[cfg(test)]
            match self.fault {
                Some(tests::WriteFault::DiskFull) => {
                    file.write_all(&frame[..65])?;
                    return Err(io::Error::from(io::ErrorKind::StorageFull).into());
                }
                Some(tests::WriteFault::MidFrame) => {
                    file.write_all(&frame[..65 + (length - 65) / 2])?;
                    tests::await_kill(&self.path)?;
                }
                _ => {}
            }
            file.write_all(&frame)?;
            file.sync_all()?;
            #[cfg(test)]
            if matches!(self.fault, Some(tests::WriteFault::AfterSync)) {
                tests::await_kill(&self.path)?;
            }
            Ok(())
        })?;
        self.loaded.seq = record.seq;
        self.loaded.end += length;
        self.poisoned = false;
        Ok(())
    }

    pub fn commit(&mut self, history: &[Value], folds: &Value) -> Result<()> {
        ensure!(
            !self.poisoned,
            "session log must be reopened after a write failure"
        );
        let previous = self.loaded.state["messages"].as_array().unwrap();
        let system_slot = usize::from(self.hidden != 0);
        ensure!(history.len() >= system_slot, "missing system slot");
        let keep = system_slot
            + previous[system_slot..]
                .iter()
                .zip(&history[system_slot..])
                .take_while(|(a, b)| a == b)
                .count();
        let current = &self.loaded.state["context_folds"];
        // A null WAL field means "unchanged" to both readers. Encode an
        // explicit clear as the empty projection returned by fold_snapshot().
        let folds = if self.hidden != 0 || current == folds {
            None
        } else if folds.is_null() {
            (!current.as_object().is_some_and(serde_json::Map::is_empty)).then(|| json!({}))
        } else {
            Some(folds.clone())
        };
        if self.loaded.log.is_some()
            && self.loaded.state["journal"].is_null()
            && keep == previous.len()
            && keep == history.len()
            && folds.is_none()
        {
            return Ok(());
        }
        let size = self
            .message_bytes
            .checked_sub(previous[keep..].iter().map(message_len).sum::<usize>())
            .and_then(|v| v.checked_add(history[keep..].iter().map(message_len).sum::<usize>()))
            .context("invalid transcript byte count")?;
        ensure!(
            self.hidden != 0 || size <= self.message_bytes.max(segments::FULL_MAX - 1024),
            "full-history memory guard reached; previous checkpoint retained"
        );
        self.append(
            Change::Commit {
                seed: (keep != previous.len() || self.loaded.state["message_runs"].is_null())
                    .then(uuid::Uuid::new_v4),
                keep,
                tail: history[keep..].to_vec(),
                folds,
            },
            true,
        )?;
        if self.hidden == 0
            && self.message_bytes < segments::FULL_MAX * 4 / 5
            && size >= segments::FULL_MAX * 4 / 5
        {
            eprintln!("[full-history memory guard reached 80%; consider starting a new session]");
        }
        self.message_bytes = size;
        // The console sorts sessions by the snapshot's modification time.
        if let Ok(file) = OpenOptions::new().write(true).open(&self.path) {
            let _ = file.set_modified(std::time::SystemTime::now());
        }
        Ok(())
    }

    pub fn begin(&mut self, journal: &Value) -> Result<()> {
        self.append(
            Change::Batch {
                value: journal.clone(),
            },
            true,
        )
    }

    pub fn tool(&mut self, id: &str, status: &str, result: Option<&Value>) -> Result<()> {
        effect::validate(self.state(), id, status, result, false)?;
        self.append(
            Change::Tool {
                id: id.into(),
                status: status.into(),
                result: result.cloned(),
            },
            false,
        )
    }

    pub fn archived(&mut self, outputs: Vec<(String, Value)>) -> Result<()> {
        if outputs.is_empty() {
            return Ok(());
        }
        let mut unique = std::collections::HashSet::new();
        for (id, result) in &outputs {
            ensure!(unique.insert(id), "duplicate archive result");
            effect::validate(self.state(), id, "finished", Some(result), true)?;
        }
        self.append(Change::Archived { outputs }, false)
    }

    pub fn forked(&mut self, parent: String, through: usize, anchor: Option<String>) -> Result<()> {
        self.append(
            Change::Forked {
                parent,
                through,
                anchor,
            },
            true,
        )
    }
    pub fn set_task_card(&mut self, card: Option<Value>) -> Result<()> {
        self.append(Change::TaskCard { card }, true)
    }

    pub fn record_usage(&mut self, usage: &Value) -> Result<()> {
        self.record_turn(usage, None)
    }

    pub fn record_turn(&mut self, usage: &Value, completed: Option<&str>) -> Result<()> {
        let completed = completed.map(uuid::Uuid::parse_str).transpose()?;
        if usage["resources"]["requests"].as_u64().unwrap_or(0) == 0 {
            return Ok(());
        }
        let mut totals: super::session_meter::Totals = self
            .state()
            .get("session_meter")
            .map(|value| serde_json::from_value(value.clone()))
            .transpose()?
            .unwrap_or_default();
        totals.add(usage);
        self.append(Change::Meter { totals, completed }, true)
    }

    pub fn mark_private_context(&mut self) -> Result<()> {
        if self.loaded.state["private_context_used"] != true {
            self.append(Change::PrivateContextUsed, true)?;
        }
        Ok(())
    }
    pub fn undo_context(&mut self) -> Result<()> {
        self.append(Change::UndoContext, true)
    }
    pub fn file_change(&mut self, mut value: Value) -> Result<()> {
        ensure!(value.is_object(), "invalid file change");
        value["turn"] = json!(self.rewind_turn.simple().to_string());
        value["position"] = json!(self.rewind_index);
        self.append(Change::FileMutation { value }, true)?;
        self.rewind_index += 1;
        Ok(())
    }
}

fn remove_other_logs(path: &Path, keep: Option<&Path>) -> Result<()> {
    let prefix = format!(
        "{}.journal-",
        path.file_name()
            .context("missing session filename")?
            .to_string_lossy()
    );
    for entry in fs::read_dir(parent(path))? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(suffix) = name.to_str().and_then(|name| name.strip_prefix(&prefix)) else {
            continue;
        };
        if suffix.len() == 32
            && suffix.bytes().all(|b| b.is_ascii_hexdigit())
            && Some(entry.path().as_path()) != keep
            && entry.file_type()?.is_file()
        {
            fs::remove_file(entry.path())?;
        }
    }
    Ok(())
}

pub fn remove_log(path: &Path) -> Result<()> {
    sync_parent(path)?;
    remove_other_logs(path, None)
}

fn checked_body(line: &[u8]) -> Result<&[u8]> {
    ensure!(
        line.len() > 65 && line[64] == b' ',
        "damaged session log entry"
    );
    let content = &line[65..];
    ensure!(
        format!("{:x}", Sha256::digest(content)).as_bytes() == &line[..64],
        "session log checksum mismatch"
    );
    Ok(content)
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) enum WriteFault {
        DiskFull,
        MidFrame,
        AfterSync,
    }

    pub(super) fn await_kill(path: &Path) -> Result<()> {
        fs::write(path.with_extension("ready"), b"")?;
        std::thread::sleep(std::time::Duration::from_secs(30));
        bail!("parent did not terminate the writer")
    }

    #[test]
    fn cleared_projection_stays_cleared_after_reopening_the_journal() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("session.json");
        let history = [json!({"role":"user","content":"task"})];
        let prior = json!({"image_folds":{"0:0":"earlier"}});
        let mut writer = Writer::open(&path, dir.path())?;
        writer.commit(&history, &prior)?;
        writer.commit(&history, &Value::Null)?;
        assert_eq!(writer.state()["context_folds"], json!({}));
        let end = writer.loaded.end;
        writer.commit(&history, &Value::Null)?;
        assert_eq!(writer.loaded.end, end);
        assert_eq!(writer.state(), &read(&path)?);
        let stats = index::Index::build(&path, dir.path())?.projection_stats()?;
        assert_eq!(stats.folded_images, 0);
        drop(writer);
        let mut reopened = Writer::open(&path, dir.path())?;
        reopened.undo_context()?;
        assert_eq!(read(&path)?["context_folds"], prior);
        Ok(())
    }

    #[test]
    fn recovery_limits_undo_history_without_losing_the_latest_projection() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("session.json");
        let mut writer = Writer::open(&path, dir.path())?;
        let rows = [json!({"role":"user","content":"current"})];
        let keep = json!({"1":"keep"});
        writer.commit(&rows, &json!({"1":"x".repeat(512*1024)}))?;
        writer.commit(&rows, &keep)?;
        writer.commit(&rows, &json!({"2":"latest"}))?;
        assert_eq!(writer.state()["older_projections"], json!([]));
        writer.archived(vec![])?;
        drop(writer);
        let mut reopened = Writer::open(&path, dir.path())?;
        reopened.undo_context()?;
        let restored = read(&path)?;
        assert_eq!(restored["context_folds"], keep);
        assert_eq!(restored["messages"], json!(rows));
        assert!(reopened.undo_context().is_err());
        assert_eq!(read(&path)?, restored);
        assert_eq!(reopened.state(), &restored);
        Ok(())
    }

    #[test]
    fn recovery_display_waits_for_the_writer_and_never_creates_locks() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("session.json");
        let locks = dir.path().join(".i-session-locks");
        let mut watch = DisplayWatch::new(&path);
        assert!(!watch.changed(&path));
        assert!(!locks.exists());
        let mut writer = Writer::open(&path, dir.path())?;
        writer.commit(&[json!({"role":"user","content":"current"})], &Value::Null)?;
        assert!(watch.changed(&path));
        assert!(!watch.changed(&path));
        fs::create_dir(&locks)?;
        let entry = locks.join("session.json");
        let guard = File::create_new(&entry)?;
        guard.lock()?;
        writer.record_usage(&json!({"resources":{"requests":1}}))?;
        assert!(!watch.changed(&path));
        guard.unlock()?;
        assert!(watch.changed(&path));
        assert!(!watch.changed(&path));
        assert!(!watch.changed(&dir.path().join("another.json")));
        drop(guard);
        fs::remove_file(&entry)?;
        fs::create_dir(&entry)?;
        assert!(is_busy(&path).is_err());
        assert!(entry.is_dir());
        Ok(())
    }

    #[test]
    fn recovery_rejects_invalid_generation_and_shape_without_rewriting_snapshot() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("invalid.json");
        let valid = json!({"workspace":dir.path(),"version":1,"messages":[]});
        for (key, value) in [
            ("messages", json!("damaged")),
            ("log_generation", json!("short")),
            ("log_generation", json!("z".repeat(32))),
            ("log_generation", json!(42)),
        ] {
            let mut invalid = valid.clone();
            invalid[key] = value;
            let bytes = serde_json::to_vec(&invalid)?;
            fs::write(&path, &bytes)?;
            assert!(Writer::open(&path, dir.path()).is_err(), "{invalid}");
            assert_eq!(fs::read(&path)?, bytes);
        }
        assert_eq!(fs::read_dir(dir.path())?.count(), 1);
        Ok(())
    }

    #[test]
    fn recovered_tool_result_crosses_legacy_limit_and_reopens() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("session.json");
        let mut history: Vec<_> = (0..63)
            .map(|_| json!({"role":"user","content":"x".repeat(1024 * 1024)}))
            .collect();
        history.push(json!({"role":"assistant","tool_calls":[{"id":"once","type":"function","function":{"name":"read","arguments":"{}"}}]}));
        let mut writer = Writer::open(&path, dir.path())?;
        writer.commit(&history, &Value::Null)?;
        history.push(
            json!({"role":"tool","tool_call_id":"once","content":"y".repeat(2 * 1024 * 1024)}),
        );
        writer.commit(&history, &Value::Null)?;
        drop(writer);
        let mut writer = Writer::open(&path, dir.path())?;
        history.push(json!({"role":"user","content":"z".repeat(LOG_TARGET)}));
        writer.commit(&history, &Value::Null)?;
        drop(writer);
        assert!(fs::metadata(&path)?.len() < 32 * 1024 * 1024);
        let idx = index::Index::build(&path, dir.path())?;
        assert_eq!(idx.len(), history.len());
        assert_eq!(idx.read(0)?, history[0]);
        assert_eq!(idx.read(64)?, history[64]);
        assert_eq!(idx.user_positions().len(), 64);
        assert_eq!(read(&path)?["messages"].as_array().unwrap(), &history);
        Ok(())
    }

    #[test]
    fn legacy_snapshot_migrates_while_a_reader_still_holds_the_old_file() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("session.json");
        let first = json!({"role":"user","content":"original"});
        let legacy = json!({"version":1,"workspace":dir.path(),"messages":[first]});
        fs::write(&path, serde_json::to_vec(&legacy)?)?;
        // The console's cached index keeps a reader open during the first checkpoint.
        let reader = index::Index::build(&path, dir.path())?;
        let mut writer = Writer::open_for_turn(&path, dir.path())?;
        let history = [first, json!({"role":"assistant","content":"saved once"})];
        writer.commit(&history, &Value::Null)?;
        assert!(!writer.requires_reopen());
        assert_eq!(reader.len(), 1);
        assert_eq!(reader.read(0)?, history[0]);
        let reopened = Writer::open(&path, dir.path())?;
        assert_eq!(reopened.state()["messages"], json!(history));
        assert!(reopened.loaded.log.unwrap().is_file());
        Ok(())
    }

    #[test]
    fn rejected_snapshot_replacement_keeps_the_destination_and_requires_reopen() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("session.json");
        let mut writer = Writer::open(&path, dir.path())?;
        let history = [json!({"role":"user","content":"retry once"})];
        fs::create_dir(&path)?;
        let protected = path.join("draft");
        fs::write(&protected, b"unchanged")?;
        let error = writer.commit(&history, &Value::Null).unwrap_err();
        assert!(writer.requires_reopen());
        assert_eq!(writer.state()["messages"], json!([]));
        assert_eq!(fs::read(&protected)?, b"unchanged");
        fs::remove_file(protected)?;
        fs::remove_dir(&path)?;
        assert!(writer.commit(&history, &Value::Null).is_err());
        assert!(!path.exists());
        let mut reopened = Writer::open(&path, dir.path())?;
        reopened.commit(&history, &Value::Null)?;
        assert_eq!(read(&path)?["messages"], json!(history));
        assert_eq!(error.to_string(), "replace session snapshot");
        assert!(error.downcast_ref::<io::Error>().is_some());
        Ok(())
    }

    #[test]
    fn legacy_snapshot_rotates_and_reopens_without_losing_history() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.json");
        let mut history = vec![json!({"role":"user","content":"legacy"})];
        fs::write(
            &path,
            json!({"version":1,"workspace":dir.path(),"messages":history,"extra":"preserve"})
                .to_string(),
        )
        .unwrap();
        let start = std::time::Instant::now();
        let mut writer = Writer::open(&path, dir.path()).unwrap();
        let mut written = 0;
        let mut full = 0;
        for i in 0..=RECORD_TARGET * 2 + 2 {
            history.push(json!({"role":"user","content":format!("row {i} {}", "x".repeat(512))}));
            let last = writer.loaded.end;
            writer.commit(&history, &Value::Null).unwrap();
            full += writer.message_bytes;
            written += if writer.loaded.end > last {
                writer.loaded.end - last
            } else {
                fs::metadata(&path).unwrap().len() as usize
            };
            if i % 41 == 0 {
                drop(writer);
                writer = Writer::open(&path, dir.path()).unwrap();
                assert_eq!(writer.state()["messages"].as_array().unwrap(), &history);
            }
        }
        let recovered = read(&path).unwrap();
        assert_eq!(recovered["extra"], "preserve");
        assert_eq!(recovered["messages"].as_array().unwrap(), &history);
        assert!(written < full / 10);
        println!(
            "rows={} written={written} full_message_bytes={full} elapsed_ms={}",
            history.len(),
            start.elapsed().as_millis()
        );
    }

    #[test]
    fn display_meter_invalidates_on_journal_only_append() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.json");
        let mut writer = Writer::open(&path, dir.path()).unwrap();
        writer
            .commit(&[json!({"role":"user","content":"task"})], &Value::Null)
            .unwrap();
        for input in [23, 41] {
            writer
                .record_usage(&json!({"resources":{"requests":1,"last_usage":{"input":input}}}))
                .unwrap();
            for _ in 0..2 {
                assert_eq!(display_meter(&path).unwrap().last_input, Some(input));
            }
        }
        fs::remove_file(&path).unwrap();
        assert!(display_meter(&path).is_none());
    }

    #[test]
    fn meter_survives_reopen_without_changing_messages() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.json");
        let rows = [json!({"role":"user","content":"task"})];
        for n in 1..=2 {
            let mut writer = Writer::open(&path, dir.path()).unwrap();
            writer.commit(&rows, &Value::Null).unwrap();
            writer
                .record_usage(&json!({"resources":{"requests":2,"last_usage":{"input":130}}}))
                .unwrap();
            drop(writer);
            let state = read(&path).unwrap();
            assert_eq!(state["session_meter"]["requests"], 2 * n);
            assert_eq!(state["messages"], json!(rows));
            assert_eq!(
                crate::session_meter::Totals::read(&path)
                    .unwrap()
                    .last_input,
                Some(130)
            );
        }
    }

    #[test]
    fn snapshots_and_journals_share_one_image_blob_and_read_back_identical_history() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.json");
        let image =
            json!({"type":"image_url","image_url":{"url":"data:image/png;base64,example-fixture"}});
        let mut history = vec![json!({"role":"user","content":[image]})];
        let mut writer = Writer::open(&path, dir.path()).unwrap();
        writer.commit(&history, &Value::Null).unwrap();
        history.push(json!({"role":"user","content":[image]}));
        writer.commit(&history, &Value::Null).unwrap();
        assert!(
            !fs::read_to_string(&path)
                .unwrap()
                .contains("example-fixture")
        );
        let log = writer.loaded.log.clone().unwrap();
        assert!(!fs::read_to_string(log).unwrap().contains("example-fixture"));
        let archived = inspect(&path).unwrap();
        let a = &archived["messages"][0]["content"][0]["image_url"]["url"];
        let b = &archived["messages"][1]["content"][0]["image_url"]["url"];
        assert!(a["_i_image_blob"].is_string());
        assert_eq!(a, b);
        assert_eq!(
            fs::read_dir(path.with_file_name("session.json.blobs"))
                .unwrap()
                .count(),
            1
        );
        assert_eq!(read(&path).unwrap()["messages"], json!(history));
    }

    fn batch() -> Value {
        json!({"calls":[{"id":"read","status":"pending"}]})
    }

    #[test]
    fn killed_tool_writer_recovers_only_complete_results() -> Result<()> {
        use std::time::{Duration, Instant};
        const CHILD: &str = "I_TEST_KILL_TOOL_WRITER";
        if let Ok(phase) = std::env::var(CHILD) {
            let root = std::env::current_dir()?.canonicalize()?;
            let mut writer = Writer::open(&root.join("session.json"), &root)?;
            writer.fault = Some(match phase.as_str() {
                "partial" => WriteFault::MidFrame,
                "synced" => WriteFault::AfterSync,
                _ => bail!("invalid test phase"),
            });
            writer.tool("read", "finished", Some(&json!("done")))?;
            bail!("writer acknowledged the result before termination");
        }

        for phase in ["partial", "synced"] {
            let dir = tempfile::tempdir()?;
            let root = dir.path().canonicalize()?;
            let path = root.join("session.json");
            let mut writer = Writer::open(&path, &root)?;
            writer.commit(&[json!({"role":"user","content":"task"})], &Value::Null)?;
            writer.begin(&batch())?;
            writer.tool("read", "executing", None)?;
            drop(writer);
            let prior = index::Index::shared(&path, Some(&root))?;
            let mut child = std::process::Command::new(std::env::current_exe()?)
                .arg("killed_tool_writer_recovers_only_complete_results")
                .current_dir(&root)
                .env(CHILD, phase)
                .spawn()?;
            let ready = path.with_extension("ready");
            let start = Instant::now();
            while !ready.exists() && start.elapsed() < Duration::from_secs(15) {
                ensure!(child.try_wait()?.is_none(), "writer exited before {phase}");
                std::thread::sleep(Duration::from_millis(10));
            }
            child.kill()?;
            let status = child.wait()?;
            ensure!(ready.exists() && !status.success(), "missed {phase} stop");
            #[cfg(unix)]
            assert_eq!(
                std::os::unix::process::ExitStatusExt::signal(&status),
                Some(9)
            );

            let recovered = index::Index::shared(&path, Some(&root))?;
            let writer = Writer::open(&path, &root)?;
            let expected = if phase == "partial" {
                json!([{"id":"read","status":"executing"}])
            } else {
                json!([{"id":"read","status":"finished","result":"done"}])
            };
            assert_eq!(prior.metadata["journal"]["calls"][0]["status"], "executing");
            assert_eq!(
                recovered.metadata["journal"]["calls"],
                json!([{"status":expected[0]["status"]}])
            );
            assert_eq!(writer.state()["journal"]["calls"], expected);
            assert_eq!(recovered.user_positions(), &[0]);
        }
        Ok(())
    }

    #[test]
    fn abrupt_writer_exit_preserves_uncertain_tool_without_replay() -> Result<()> {
        const CHILD: &str = "I_TEST_INTERRUPTED_WRITER";
        if std::env::var_os(CHILD).is_some() {
            let root = std::env::current_dir()?.canonicalize()?;
            let path = root.join("interrupted.json");
            ensure!(!path.try_exists()?, "fixture already exists");
            let mut writer = Writer::open(&path, &root)?;
            writer.commit(&[json!({"role":"user","content":"task"})], &Value::Null)?;
            writer.begin(&batch())?;
            writer.tool("read", "executing", None)?;
            // No unwinding, shutdown hooks or final checkpoint.
            std::process::exit(42);
        }
        let dir = tempfile::tempdir()?;
        let root = dir.path().canonicalize()?;
        let status = std::process::Command::new(std::env::current_exe()?)
            .arg("--exact")
            .arg("session_log::tests::abrupt_writer_exit_preserves_uncertain_tool_without_replay")
            .current_dir(&root)
            .env(CHILD, "1")
            .status()?;
        assert_eq!(status.code(), Some(42));
        let path = root.join("interrupted.json");
        let index = index::Index::shared(&path, Some(&root))?;
        assert_eq!(index.metadata["journal"]["calls"][0]["status"], "executing");
        let writer = Writer::open(&path, &root)?;
        assert_eq!(writer.state()["journal"]["calls"][0]["status"], "executing");
        assert_eq!(writer.state()["messages"].as_array().unwrap().len(), 1);
        Ok(())
    }

    #[test]
    fn reopen_ignores_only_unfinished_tail_and_keeps_old_snapshot_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.json");
        let mut writer = Writer::open(&path, dir.path()).unwrap();
        let history = [json!({"role":"user","content":"x".repeat(1024 * 1024)})];
        writer.commit(&history, &Value::Null).unwrap();
        let before = fs::read(&path).unwrap();
        writer.begin(&batch()).unwrap();
        writer.tool("read", "waiting_approval", None).unwrap();
        let log = writer.loaded.log.clone().unwrap();
        drop(writer);
        OpenOptions::new()
            .append(true)
            .open(&log)
            .unwrap()
            .write_all(b"partial")
            .unwrap();
        assert_eq!(
            read(&path).unwrap()["journal"]["calls"][0]["status"],
            "waiting_approval"
        );
        let mut writer = Writer::open(&path, dir.path()).unwrap();
        writer.tool("read", "executing", None).unwrap();
        assert_eq!(
            read(&path).unwrap()["journal"]["calls"][0]["status"],
            "executing"
        );
        assert_eq!(fs::read(&path).unwrap(), before);
        assert!(fs::metadata(&log).unwrap().len() < 1024);
        drop(writer);
        OpenOptions::new()
            .append(true)
            .open(&log)
            .unwrap()
            .write_all(b"corrupt\n")
            .unwrap();
        assert!(read(&path).is_err());
    }

    #[test]
    fn interrupted_append_at_every_byte_preserves_the_committed_prefix() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("session.json");
        let rows = [
            json!({"role":"user","content":"first"}),
            json!({"role":"assistant","content":"second"}),
            json!({"role":"user","content":"third \u{1f642}"}),
        ];
        let mut writer = Writer::open(&path, dir.path())?;
        writer.commit(&rows[..1], &Value::Null)?;
        writer.commit(&rows[..2], &Value::Null)?;
        let log = writer.loaded.log.clone().unwrap();
        let start = fs::metadata(&log)?.len() as usize;
        writer.commit(&rows, &Value::Null)?;
        drop(writer);
        let complete = fs::read(&log)?;
        assert!(complete.len() > start);
        for end in start..complete.len() {
            fs::write(&log, &complete[..end])?;
            assert_eq!(read(&path)?["messages"], json!(&rows[..2]), "cut at {end}");
        }
        let mut writer = Writer::open(&path, dir.path())?;
        writer.commit(&rows, &Value::Null)?;
        assert_eq!(read(&path)?["messages"], json!(rows));
        Ok(())
    }

    #[test]
    fn abrupt_writer_exit_after_partial_frame_preserves_reader_and_retry_order() -> Result<()> {
        const CHILD: &str = "I_TEST_PARTIAL_SESSION_CHILD";
        let rows = [
            json!({"role":"user","content":"first"}),
            json!({"role":"assistant","content":"committed"}),
            json!({"role":"user","content":"retry once"}),
        ];
        if let Some(root) = std::env::var_os(CHILD) {
            let root = PathBuf::from(root);
            let mut writer = Writer::open(&root.join("session.json"), &root)?;
            writer.commit(&rows[..2], &Value::Null)?;
            writer.fault = Some(WriteFault::DiskFull);
            let err = writer.commit(&rows, &Value::Null).unwrap_err();
            assert_eq!(
                err.downcast_ref::<io::Error>().unwrap().kind(),
                io::ErrorKind::StorageFull
            );
            // No unwinding or writer cleanup before the parent reopens the log.
            std::process::exit(73);
        }

        let dir = tempfile::tempdir()?;
        let path = dir.path().join("session.json");
        let mut writer = Writer::open(&path, dir.path())?;
        writer.commit(&rows[..1], &Value::Null)?;
        drop(writer);
        let original = index::Index::shared(&path, None)?;
        let status = std::process::Command::new(std::env::current_exe()?)
            .arg("abrupt_writer_exit_after_partial_frame_preserves_reader_and_retry_order")
            .env(CHILD, dir.path())
            .status()?;
        assert_eq!(status.code(), Some(73));
        assert_eq!(original.len(), 1);
        assert_eq!(original.read(0)?, rows[0]);
        let recovered = index::Index::shared(&path, None)?;
        assert_eq!(recovered.len(), 2);
        assert_eq!(recovered.user_positions(), &[0]);
        assert_eq!(read(&path)?["messages"], json!(&rows[..2]));
        let mut writer = Writer::open(&path, dir.path())?;
        writer.commit(&rows, &Value::Null)?;
        writer.commit(&rows, &Value::Null)?;
        drop(writer);
        assert_eq!(recovered.read(1)?, rows[1]);
        let current = index::Index::shared(&path, None)?;
        assert_eq!(current.user_positions(), &[0, 2]);
        assert_eq!(read(&path)?["messages"], json!(rows));
        Ok(())
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn kernel_file_limit_interrupts_append_without_publishing_the_tail() -> Result<()> {
        const CHILD: &str = "I_TEST_LIMITED_SESSION_CHILD";
        let rows = [
            json!({"role":"user","content":"first"}),
            json!({"role":"assistant","content":"committed"}),
            json!({"role":"user","content":"x".repeat(32 * 1024)}),
        ];
        if let Some(root) = std::env::var_os(CHILD) {
            use rustix::process::{Resource, Rlimit, getrlimit, setrlimit};
            let root = PathBuf::from(root);
            let mut writer = Writer::open(&root.join("session.json"), &root)?;
            // Restrict only the journal write, not exit-time LLVM profile writes.
            let original = getrlimit(Resource::Fsize);
            setrlimit(
                Resource::Fsize,
                Rlimit {
                    current: Some(8192),
                    ..original
                },
            )?;
            let result = writer.commit(&rows, &Value::Null);
            setrlimit(Resource::Fsize, original)?;
            assert_eq!(getrlimit(Resource::Fsize), original);
            let err = result.unwrap_err();
            assert_eq!(
                err.downcast_ref::<io::Error>().unwrap().kind(),
                io::ErrorKind::FileTooLarge
            );
            assert_eq!(writer.state()["messages"], json!(&rows[..2]));
            assert!(writer.requires_reopen());
            assert!(writer.commit(&rows, &Value::Null).is_err());
            std::process::exit(73);
        }
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("session.json");
        let mut writer = Writer::open(&path, dir.path())?;
        writer.commit(&rows[..1], &Value::Null)?;
        writer.commit(&rows[..2], &Value::Null)?;
        let log = writer.loaded.log.clone().unwrap();
        let committed = fs::read(&log)?;
        drop(writer);
        // Confine RLIMIT_FSIZE and SIGXFSZ handling to the child; exercise
        // the real write_all path without exhausting the host filesystem.
        let status = std::process::Command::new("/bin/sh")
            .args(["-ec", r#"trap '' XFSZ; exec "$@""#, "limited-writer"])
            .arg(std::env::current_exe()?)
            .arg("kernel_file_limit_interrupts_append_without_publishing_the_tail")
            .env(CHILD, dir.path())
            .stdout(std::process::Stdio::null())
            .status()?;
        assert_eq!(status.code(), Some(73));
        let partial = fs::read(&log)?;
        assert!(partial.starts_with(&committed) && partial.len() > committed.len());
        assert!(!partial.ends_with(b"\n"));
        assert_eq!(read(&path)?["messages"], json!(&rows[..2]));
        assert_eq!(index::Index::shared(&path, None)?.user_positions(), &[0]);
        let mut writer = Writer::open(&path, dir.path())?;
        writer.commit(&rows, &Value::Null)?;
        writer.commit(&rows, &Value::Null)?;
        drop(writer);
        assert_eq!(read(&path)?["messages"], json!(rows));
        assert_eq!(index::Index::shared(&path, None)?.user_positions(), &[0, 2]);
        Ok(())
    }

    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "mounts a private 16 MiB temporary disk image"]
    fn full_volume_recovers_committed_history_without_replay() -> Result<()> {
        use std::{os::unix::fs::MetadataExt, process::Command};

        let tmp = tempfile::tempdir()?;
        let image = tmp.path().join("fixture.dmg");
        let mount = tmp.path().join("volume");
        fs::create_dir(&mount)?;
        let hdi = || Command::new("/usr/bin/hdiutil");
        ensure!(
            hdi()
                .args([
                    "create", "-size", "16m", "-fs", "HFS+", "-volname", "i-test", "-layout",
                    "NONE"
                ])
                .arg(&image)
                .status()?
                .success(),
            "cannot create fixture"
        );
        ensure!(
            hdi()
                .args(["attach", "-nobrowse", "-noautoopen", "-mountpoint"])
                .arg(&mount)
                .arg(&image)
                .status()?
                .success(),
            "cannot mount fixture"
        );
        // Exit the reader thread before detach: Index::shared retains the
        // latest reader (and its open files) in thread-local storage.
        let check = || -> Result<()> {
            ensure!(
                mount.metadata()?.dev() != tmp.path().metadata()?.dev(),
                "not an isolated volume"
            );
            let path = mount.join("session.json");
            let rows = [
                json!({"role":"user","content":"first"}),
                json!({"role":"assistant","content":"committed"}),
                json!({"role":"user","content":"x".repeat(256 * 1024)}),
            ];
            let mut writer = Writer::open(&path, &mount)?;
            writer.commit(&rows[..1], &Value::Null)?;
            writer.commit(&rows[..2], &Value::Null)?;
            let original = index::Index::shared(&path, None)?;
            let ballast = mount.join("ballast");
            // Bound even the failure case independently of the volume size.
            let err = io::copy(
                &mut io::repeat(1).take(32 * 1024 * 1024),
                &mut fs::File::create_new(&ballast)?,
            )
            .unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::StorageFull);
            let error = writer.commit(&rows, &Value::Null).unwrap_err();
            assert_eq!(
                error.downcast_ref::<io::Error>().unwrap().kind(),
                io::ErrorKind::StorageFull
            );
            assert_eq!(writer.state()["messages"], json!(&rows[..2]));
            drop(writer);
            assert_eq!(read(&path)?["messages"], json!(&rows[..2]));
            assert_eq!(index::Index::shared(&path, None)?.user_positions(), &[0]);
            fs::remove_file(ballast)?;
            let mut writer = Writer::open(&path, &mount)?;
            writer.commit(&rows, &Value::Null)?;
            writer.commit(&rows, &Value::Null)?;
            assert_eq!(original.len(), 2);
            assert_eq!(original.read(1)?, rows[1]);
            assert_eq!(read(&path)?["messages"], json!(rows));
            assert_eq!(index::Index::shared(&path, None)?.user_positions(), &[0, 2]);
            Ok(())
        };
        let result = std::thread::scope(|scope| scope.spawn(check).join());
        if !hdi()
            .arg("detach")
            .arg(&mount)
            .status()
            .is_ok_and(|s| s.success())
        {
            bail!("detach fixture manually; kept {}", tmp.keep().display());
        }
        result.unwrap_or_else(|panic| std::panic::resume_unwind(panic))
    }

    #[test]
    fn full_disk_mid_frame_does_not_acknowledge_uncommitted_state() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("session.json");
        let mut writer = Writer::open(&path, dir.path())?;
        let rows = [
            json!({"role":"user","content":"first"}),
            json!({"role":"assistant","content":"second"}),
        ];
        writer.commit(&rows[..1], &Value::Null)?;
        writer.fault = Some(WriteFault::DiskFull);
        let err = writer.commit(&rows, &Value::Null).unwrap_err();
        assert_eq!(
            err.downcast_ref::<io::Error>().unwrap().kind(),
            io::ErrorKind::StorageFull
        );
        assert_eq!(writer.state()["messages"], json!(&rows[..1]));
        assert!(writer.commit(&rows, &Value::Null).is_err());
        drop(writer);
        assert_eq!(index::Index::shared(&path, None)?.len(), 1);
        let mut writer = Writer::open(&path, dir.path())?;
        writer.commit(&rows, &Value::Null)?;
        assert_eq!(read(&path)?["messages"], json!(rows));
        assert_eq!(index::Index::shared(&path, None)?.len(), 2);
        Ok(())
    }

    #[test]
    fn failed_sync_never_publishes_a_partial_transition() {
        let initial = json!({
            "messages":[{"role":"user","content":"keep"}],
            "journal":{"calls":[{"id":"read","status":"finished","result":"original"}]},
            "context_undo":{"1":"previous"}
        });
        for change in [
            Change::Commit {
                seed: Some(uuid::Uuid::new_v4()),
                keep: 0,
                tail: vec![],
                folds: None,
            },
            Change::Batch { value: batch() },
            Change::Tool {
                id: "read".into(),
                status: "finished".into(),
                result: Some(json!("updated")),
            },
            Change::Archived {
                outputs: vec![("read".into(), json!("archived"))],
            },
            Change::TaskCard {
                card: Some(json!({})),
            },
            Change::Meter {
                totals: Default::default(),
                completed: Some(uuid::Uuid::new_v4()),
            },
            Change::PrivateContextUsed,
            Change::UndoContext,
            Change::FileMutation { value: json!({}) },
        ] {
            let mut state = initial.clone();
            let err = apply_after(&mut state, change, || bail!("sync failed")).unwrap_err();
            assert_eq!(err.to_string(), "sync failed");
            assert_eq!(state, initial);
        }
        let mut state = initial.clone();
        let invalid = Change::Archived {
            outputs: vec![
                ("read".into(), json!("archived")),
                ("absent".into(), json!("missing")),
            ],
        };
        assert!(apply_after(&mut state, invalid, || panic!("invalid batch published")).is_err());
        assert_eq!(state, initial);
    }

    #[test]
    fn archive_finalizes_a_preview_once_and_as_a_batch() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("session.json");
        let mut writer = Writer::open(&path, dir.path())?;
        writer.begin(&batch())?;
        writer.tool("read", "executing", None)?;
        let keyed = |key: &str| json!({"output":"preview","_i_harness_outcome":"tool_finished", (key):true});
        for marker in ["_i_output_pending", "_i_archive_pending"] {
            writer.tool("read", "finished", Some(&keyed(marker)))?;
        }
        let result = (
            "read".to_string(),
            json!({"output":"saved","_i_harness_outcome":"tool_finished"}),
        );
        let before = read(&path)?;
        assert!(
            writer
                .archived(vec![result.clone(), result.clone()])
                .is_err()
        );
        assert!(
            writer
                .archived(vec![result.clone(), ("bad".to_string(), json!({}))])
                .is_err()
        );
        assert_eq!(read(&path)?, before);
        writer.archived(vec![result.clone()])?;
        assert!(writer.archived(vec![result]).is_err());
        assert_eq!(
            read(&path)?["journal"]["calls"][0]["result"]["output"],
            "saved"
        );
        Ok(())
    }

    #[test]
    fn async_safety_finished_receipt_is_not_an_upsert() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("session.json");
        let mut writer = Writer::open(&path, dir.path())?;
        writer.begin(&batch())?;
        let original = json!({"output":"original"});
        writer.tool("read", "finished", Some(&original))?;
        let before = read(&path)?;
        assert!(
            writer
                .tool("read", "finished", Some(&json!({"output":"late"})))
                .is_err()
        );
        assert!(writer.archived(vec![("read".into(), original)]).is_err());
        assert_eq!(read(&path)?, before);
        assert_eq!(writer.state(), &before);
        Ok(())
    }

    #[test]
    fn failed_finish_keeps_executing_visible_until_reopen() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("session.json");
        let mut writer = Writer::open(&path, dir.path())?;
        writer.begin(&batch())?;
        writer.tool("read", "executing", None)?;
        writer.fault = Some(WriteFault::DiskFull);
        assert!(
            writer
                .tool("read", "finished", Some(&json!("done")))
                .is_err()
        );
        let call = &writer.state()["journal"]["calls"][0];
        assert_eq!(call["status"], "executing");
        assert!(call.get("result").is_none());
        assert_eq!(writer.state(), &read(&path)?);
        Ok(())
    }

    #[test]
    fn repeated_storage_failures_keep_live_readers_and_user_index_consistent() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("session.json");
        let mut rows = vec![json!({"role":"user","content":"start"})];
        Writer::open(&path, dir.path())?.commit(&rows, &Value::Null)?;
        for n in 1..=16 {
            let snapshot = index::Index::shared(&path, None)?;
            let role = if n % 2 == 0 { "user" } else { "assistant" };
            rows.push(json!({"role":role,"content":format!("恢复 {n}")}));
            for _ in 0..3 {
                let mut writer = Writer::open(&path, dir.path())?;
                writer.fault = Some(WriteFault::DiskFull);
                let err = writer.commit(&rows, &Value::Null).unwrap_err();
                assert_eq!(
                    err.downcast_ref::<io::Error>().unwrap().kind(),
                    io::ErrorKind::StorageFull
                );
                drop(writer);
                assert_eq!(index::Index::shared(&path, None)?.len(), n);
                assert_eq!(snapshot.read(n - 1)?, rows[n - 1]);
            }
            Writer::open(&path, dir.path())?.commit(&rows, &Value::Null)?;
            let current = index::Index::shared(&path, None)?;
            assert_eq!(current.len(), n + 1);
            assert_eq!(
                current.user_positions(),
                (0..=n as u32).step_by(2).collect::<Vec<_>>()
            );
            assert_eq!(read(&path)?["messages"], json!(rows));
        }
        Ok(())
    }

    #[test]
    fn large_session_small_appends_do_not_rewrite_snapshot() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("session.json");
        let mut writer = Writer::open(&path, dir.path())?;
        let mut rows = vec![json!({"role":"user","content":"x".repeat(1024*1024)})];
        writer.commit(&rows, &Value::Null)?;
        let first = writer.loaded.log.clone();
        for i in 0..256 {
            rows.push(json!({"role":"assistant","content":i.to_string()}));
            writer.commit(&rows, &Value::Null)?;
        }
        assert_eq!(writer.loaded.log, first);
        assert!(writer.loaded.end < 128 * 1024);
        println!(
            "snapshot={} appended={} rows=256",
            fs::metadata(&path)?.len(),
            writer.loaded.end
        );
        drop(writer);
        assert_eq!(read(&path)?["messages"], json!(rows));
        assert!(rotation_due(4097, 100, SNAPSHOT_MAX));
        assert!(rotation_due(3, LOG_TARGET + 1, SNAPSHOT_MAX));
        Ok(())
    }

    #[test]
    fn rotation_includes_prior_tail_and_never_replays_previous_generation() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.json");
        let mut writer = Writer::open(&path, dir.path()).unwrap();
        let mut history = vec![json!({"role":"user","content":"original"})];
        writer.commit(&history, &Value::Null).unwrap();
        let first = writer.loaded.log.clone().unwrap();
        for i in 0..=RECORD_TARGET {
            history.push(json!({"role":"assistant","content":i.to_string()}));
            writer.commit(&history, &Value::Null).unwrap();
        }
        assert_ne!(writer.loaded.log.as_deref(), Some(first.as_path()));
        assert_eq!(read(&path).unwrap()["messages"], json!(history));
        let stale = log_path(&path, "00000000000000000000000000000000").unwrap();
        fs::write(&stale, b"old generation").unwrap();
        drop(writer);
        let reopened = Writer::open(&path, dir.path()).unwrap();
        assert!(stale.exists());
        assert_eq!(reopened.loaded.state["messages"], json!(history));
    }

    #[test]
    fn lazy_image_recovery_rejects_foreign_and_damaged_blobs() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let path = root.join("session.json");
        let url = "data:image/png;base64,AA==";
        let id = i_protocol::image_blob_id(url);
        let original =
            json!({"role":"user","content":[{"type":"image_url","image_url":{"url":url}}]});
        let mut row = original.clone();
        let mut writer = Writer::open_for_turn(&path, root)?;
        assert!(matches!(
            writer.outgoing(&[json!({"role":"user","content":"text"})])?,
            std::borrow::Cow::Borrowed(_)
        ));
        writer.capture_images(&mut row)?;
        assert!(writer.contains_image(&id));
        assert_eq!(row["content"][0]["image_url"]["url"]["_i_image_blob"], id);
        let history = [row];
        writer.commit(&history, &Value::Null)?;
        drop(writer);
        let other = root.join("other.json");
        let mut unrelated = Writer::open_for_turn(&other, root)?;
        assert!(unrelated.outgoing(&history).is_err());
        let mut foreign = history[0].clone();
        assert!(unrelated.capture_images(&mut foreign).is_err());
        assert_eq!(foreign, history[0]);
        assert!(!unrelated.contains_image(&id) && !other.exists());
        assert!(!root.join("other.json.blobs").exists());

        let before = inspect(&path)?;
        let blob = root.join("session.json.blobs").join(format!("{id}.img"));
        fs::write(&blob, url.replace("AA==", "AQ=="))?;
        let reopened = Writer::open_for_turn(&path, root)?;
        assert!(reopened.contains_image(&id));
        assert!(reopened.outgoing(&history).is_err());
        assert!(read(&path).is_err());
        assert_eq!(inspect(&path)?, before);
        fs::write(blob, url)?;
        assert_eq!(reopened.outgoing(&history)?.as_ref(), &[original]);
        assert_eq!(inspect(&path)?, before);
        Ok(())
    }

    #[test]
    fn interrupted_rewind_entry_does_not_evict_the_oldest_saved_change() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("session.json");
        let mut writer = Writer::open(&path, dir.path())?;
        writer.commit(&[], &Value::Null)?;
        assert!(writer.file_change(Value::Null).is_err());
        for n in 0..8 {
            writer.file_change(json!({"path":format!("edit-{n}"),"turn":"stale","position":99}))?;
        }
        let before = inspect(&path)?;
        let entries = before["file_changes"].as_array().unwrap();
        assert_eq!(entries.len(), 8);
        let turn = entries[0]["turn"].as_str().unwrap();
        assert_ne!(turn, "stale");
        for (n, entry) in entries.iter().enumerate() {
            assert_eq!(entry["turn"], turn);
            assert_eq!(entry["position"], n);
        }
        writer.fault = Some(WriteFault::DiskFull);
        let change = json!({"path":"last"});
        assert!(crate::state::storage::full(
            &writer.file_change(change.clone()).unwrap_err()
        ));
        assert!(writer.requires_reopen());
        assert_eq!(writer.state(), &before);
        drop(writer);
        assert_eq!(inspect(&path)?, before);
        Writer::open(&path, dir.path())?.file_change(change)?;
        let after = inspect(&path)?;
        let saved = after["file_changes"].as_array().unwrap();
        assert_eq!(saved.len(), 8);
        assert_eq!(saved[..7], entries[1..]);
        assert_eq!(saved[7]["path"], "last");
        assert_eq!(saved[7]["position"], 0);
        assert_ne!(saved[7]["turn"], turn);
        Ok(())
    }

    #[test]
    fn retiring_a_journal_preserves_the_active_generation_and_user_files() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("rotate.json");
        let mut writer = Writer::open(&path, dir.path())?;
        writer.commit(&[json!({"role":"user","content":"first"})], &Value::Null)?;
        writer.mark_private_context()?;
        let active = writer.loaded.log.clone().unwrap();
        drop(writer);
        let state = inspect(&path)?;
        let archived = log_path(&path, &"A".repeat(32))?;
        fs::copy(&active, &archived)?;
        let folder = log_path(&path, &"b".repeat(32))?;
        fs::create_dir(&folder)?;
        let keep = [
            folder.join("notes"),
            dir.path().join("rotate.json.journal-old"),
            dir.path()
                .join(format!("rotate.json.journal-{}", "z".repeat(32))),
            log_path(&dir.path().join("other.json"), &"c".repeat(32))?,
        ];
        for file in &keep {
            fs::write(file, b"unrelated")?;
        }
        remove_other_logs(&path, Some(&active))?;
        assert!(!archived.try_exists()?);
        assert_eq!(inspect(&path)?, state);
        remove_log(&path)?;
        assert!(!active.try_exists()?);
        for file in keep {
            assert_eq!(fs::read(file)?, b"unrelated");
        }
        Ok(())
    }

    #[test]
    fn missing_journal_never_falls_back_to_stale_fork_metadata() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("fork.json");
        let mut writer = Writer::open(&path, dir.path())?;
        writer.commit(&[], &Value::Null)?;
        writer.forked("parent".into(), 0, None)?;
        writer.set_task_card(Some(json!({"goal":"fixture"})))?;
        let log = writer.loaded.log.clone().unwrap();
        let stale = log_path(&path, &"a".repeat(32))?;
        fs::copy(&log, &stale)?;
        writer.set_task_card(None)?;
        writer.mark_private_context()?;
        let bytes = fs::read(&log)?;
        writer.mark_private_context()?;
        assert!(writer.forked("replacement".into(), 1, None).is_err());
        assert_eq!(fs::read(&log)?, bytes);
        drop(writer);
        let snapshot = fs::read(&path)?;
        fs::remove_file(&log)?;
        assert!(Writer::open(&path, dir.path()).is_err());
        assert!(inspect(&path).is_err());
        assert_eq!(fs::read(&path)?, snapshot);
        assert!(!log.exists() && stale.exists());
        // Unlike a missing generation during rotation, a directory in its place
        // is a hard failure. Neither reader may repair it with the older fork.
        let saved_stale = fs::read(&stale)?;
        fs::create_dir(&log)?;
        let unrelated = log.join("unrelated");
        fs::write(&unrelated, b"keep")?;
        assert!(
            inspect(&path)
                .unwrap_err()
                .to_string()
                .contains("regular session file")
        );
        assert!(Writer::open(&path, dir.path()).is_err());
        assert_eq!(fs::read(&unrelated)?, b"keep");
        assert_eq!(fs::read(&path)?, snapshot);
        assert_eq!(fs::read(&stale)?, saved_stale);
        fs::remove_file(unrelated)?;
        fs::remove_dir(&log)?;
        fs::write(log, bytes)?;
        let state = inspect(&path)?;
        assert_eq!(state["fork_origin"]["parent"], "parent");
        assert_eq!(state["private_context_used"], true);
        assert!(state.get("task_card").is_none());
        Ok(())
    }
}
