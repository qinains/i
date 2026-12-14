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

const SNAPSHOT_MAX: usize = 64 * 1024 * 1024;
const LOG_TARGET: usize = 4 * 1024 * 1024;
const LOG_MAX: usize = 64 * 1024 * 1024;
const RECORD_TARGET: u64 = 128;
pub use i_context_budget::SAVED_TOOL_DIFF;
pub mod index;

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
    match change {
        Change::Commit {
            keep,
            tail,
            folds,
            seed,
        } => {
            let messages = state["messages"]
                .as_array_mut()
                .context("missing session messages")?;
            ensure!(keep <= messages.len(), "invalid session commit prefix");
            messages.truncate(keep);
            messages.extend(tail);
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
                    state["context_undo"] = previous;
                }
                state["context_folds"] = folds;
            }
            state.as_object_mut().unwrap().remove("journal");
        }
        Change::Batch { value } => state["journal"] = value,
        Change::Tool { id, status, result } => {
            let item = state["journal"]["calls"]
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
            item["status"] = json!(status);
            if let Some(result) = result {
                item["result"] = result;
            }
        }
        Change::Archived { outputs } => {
            for (id, result) in outputs {
                ensure!(
                    state["journal"]["calls"]
                        .as_array()
                        .is_some_and(|calls| calls
                            .iter()
                            .any(|call| call["id"] == id && call["status"] == "finished")),
                    "archived result is not finished"
                );
                apply(
                    state,
                    Change::Tool {
                        id,
                        status: "finished".into(),
                        result: Some(result),
                    },
                )?;
            }
        }
        Change::TaskCard { card } => {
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
            state["session_meter"] = serde_json::to_value(totals)?;
            if let Some(key) = completed {
                state["completed_turn_key"] = json!(key);
            }
        }
        Change::PrivateContextUsed => state["private_context_used"] = json!(true),
        Change::UndoContext => {
            let previous = state
                .as_object_mut()
                .context("invalid session checkpoint")?
                .remove("context_undo")
                .context("no previous context projection")?;
            state["context_folds"] = previous;
        }
        Change::FileMutation { value } => {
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
    for _ in 0..3 {
        let mut state: Value = serde_json::from_slice(&bytes(path, SNAPSHOT_MAX)?)
            .context("parse session snapshot")?;
        ensure!(
            state["version"] == 1 && state["messages"].is_array(),
            "invalid session snapshot"
        );
        let Some(generation) = state.get("log_generation") else {
            if hydrate_images {
                super::session_images::convert(path, &mut state, false)?;
            }
            return Ok(Loaded {
                state,
                log: None,
                seq: 0,
                end: 0,
            });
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
            apply(&mut state, record.change)?;
            seq = record.seq;
            end += line.len() + 1;
        }
        if hydrate_images {
            super::session_images::convert(path, &mut state, false)?;
        }
        return Ok(Loaded {
            state,
            log: Some(log),
            seq,
            end,
        });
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
    path: PathBuf,
    loaded: Loaded,
    message_bytes: usize,
    poisoned: bool,
    #[cfg(test)]
    interrupt_payload: bool,
}

fn message_len(value: &Value) -> usize {
    value.to_string().len() + 1
}

impl Writer {
    pub fn state(&self) -> &Value {
        &self.loaded.state
    }

    pub fn open(path: &Path, workspace: &Path) -> Result<Self> {
        ensure!(workspace.to_str().is_some(), "invalid workspace path");
        let loaded = if path.try_exists()? {
            load(path, true)?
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
        let message_bytes = loaded.state["messages"]
            .as_array()
            .unwrap()
            .iter()
            .map(message_len)
            .sum();
        Ok(Self {
            path: path.into(),
            loaded,
            message_bytes,
            poisoned: false,
            #[cfg(test)]
            interrupt_payload: false,
        })
    }

    fn snapshot(&mut self, mut state: Value) -> Result<()> {
        let started = std::time::Instant::now();
        let generation = uuid::Uuid::new_v4().simple().to_string();
        let new_log = log_path(&self.path, &generation)?;
        state["log_generation"] = json!(generation);
        let mut temp = tempfile::NamedTempFile::new_in(parent(&self.path))?;
        let mut encoded = state.clone();
        super::session_images::convert(&self.path, &mut encoded, true)?;
        serde_json::to_writer(&mut temp, &encoded)?;
        let bytes = temp.as_file().metadata()?.len();
        ensure!(
            bytes <= SNAPSHOT_MAX as u64,
            "session checkpoint exceeds 64 MiB"
        );
        temp.as_file().sync_all()?;
        let log = tempfile::NamedTempFile::new_in(parent(&self.path))?;
        log.as_file().sync_all()?;
        log.persist_noclobber(&new_log)?;
        sync_parent(&self.path)?;
        self.poisoned = true;
        temp.persist(&self.path)?;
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
        ensure!(
            !self.poisoned,
            "session log must be reopened after a write failure"
        );
        let record = Record {
            seq: self.loaded.seq + 1,
            change,
        };
        let mut encoded = serde_json::to_value(&record)?;
        super::session_images::convert(&self.path, &mut encoded, true)?;
        let mut frame = vec![b' '; 65];
        serde_json::to_writer(&mut frame, &encoded)?;
        let digest = Sha256::digest(&frame[65..]);
        write!(&mut frame[..64], "{digest:x}")?;
        frame.push(b'\n');
        let length = frame.len();
        if self.loaded.log.is_none()
            || (rotate && (self.loaded.end + length > LOG_TARGET || record.seq > RECORD_TARGET))
        {
            let mut state = self.loaded.state.clone();
            apply(&mut state, record.change)?;
            return self.snapshot(state);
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
        // Validate the transition before publishing a checksummed record.
        apply(&mut self.loaded.state, record.change)?;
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
        if self.interrupt_payload {
            file.write_all(&frame[..65])?;
            return Err(io::Error::from(io::ErrorKind::StorageFull).into());
        }
        file.write_all(&frame)?;
        file.sync_all()?;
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
        let keep = previous
            .iter()
            .zip(history)
            .take_while(|(a, b)| a == b)
            .count();
        let folds = (self
            .loaded
            .state
            .get("context_folds")
            .unwrap_or(&Value::Null)
            != folds)
            .then(|| folds.clone());
        if self.loaded.log.is_some()
            && self.loaded.state["journal"].is_null()
            && keep == previous.len()
            && keep == history.len()
            && folds.is_none()
        {
            return Ok(());
        }
        let size = self.message_bytes - previous[keep..].iter().map(message_len).sum::<usize>()
            + history[keep..].iter().map(message_len).sum::<usize>();
        ensure!(
            size <= self.message_bytes.max(SNAPSHOT_MAX - 1024),
            "session transcript exceeds 64 MiB"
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
        if self.message_bytes < SNAPSHOT_MAX * 4 / 5 && size >= SNAPSHOT_MAX * 4 / 5 {
            eprintln!(
                "[session transcript reached 80% of 64 MiB; consider starting a new session]"
            );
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
        self.append(Change::Archived { outputs }, false)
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
    pub fn file_change(&mut self, value: Value) -> Result<()> {
        self.append(Change::FileMutation { value }, true)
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
    fn full_disk_mid_frame_does_not_acknowledge_uncommitted_state() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("session.json");
        let mut writer = Writer::open(&path, dir.path())?;
        let rows = [
            json!({"role":"user","content":"first"}),
            json!({"role":"assistant","content":"second"}),
        ];
        writer.commit(&rows[..1], &Value::Null)?;
        writer.interrupt_payload = true;
        let err = writer.commit(&rows, &Value::Null).unwrap_err();
        assert_eq!(
            err.downcast_ref::<io::Error>().unwrap().kind(),
            io::ErrorKind::StorageFull
        );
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
}
