//! Read-only CLI and Share projection. Keep open generation handles, not a second transcript.
use super::{DisplayRevision, LOG_MAX, SNAPSHOT_MAX, apply, log_path, stamp};
use anyhow::{Context, Result, bail, ensure};
use serde::{
    Deserialize,
    de::{Error, SeqAccess, Visitor},
};

const MAX_MESSAGES: usize = 1_000_000;

struct Messages<'a>(Vec<&'a RawValue>);
impl<'de: 'a, 'a> Deserialize<'de> for Messages<'a> {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Bounded;
        impl<'de> Visitor<'de> for Bounded {
            type Value = Messages<'de>;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("a bounded array of messages")
            }
            fn visit_seq<S: SeqAccess<'de>>(self, mut seq: S) -> Result<Self::Value, S::Error> {
                let mut entries = Vec::new();
                while let Some(entry) = seq.next_element()? {
                    if entries.len() == MAX_MESSAGES {
                        return Err(S::Error::custom("too many history messages"));
                    }
                    entries.push(entry);
                }
                Ok(Messages(entries))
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
    session_meter: Option<&'a RawValue>,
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

fn append(spans: &mut Vec<Span>, source: &[u8], Messages(messages): Messages<'_>) -> Result<()> {
    ensure!(
        spans.len() + messages.len() <= MAX_MESSAGES,
        "too many history messages"
    );
    // Avoid doubling a near-million-row index for a small journal append.
    if spans.len() + messages.len() > spans.capacity() {
        let slack = (spans.len() / 4).min(4096);
        spans.reserve_exact((messages.len() + slack).min(MAX_MESSAGES - spans.len()));
    }
    for message in messages {
        let bytes = message.get().as_bytes();
        let start = bytes.as_ptr() as usize - source.as_ptr() as usize;
        ensure!(start + bytes.len() <= source.len(), "invalid message range");
        spans.push(Span {
            start: start.try_into()?,
            len: bytes.len().try_into()?,
            hash: fingerprint(bytes),
        });
    }
    Ok(())
}

pub struct Index {
    snapshot: Mutex<File>,
    journal: Option<Mutex<File>>,
    workspace: String,
    pub metadata: Value,
    // A commit can only retain a prefix and replace its suffix. All rows
    // from the original snapshot therefore precede all journal rows.
    snapshot_count: usize,
    spans: Vec<Span>,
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

impl Index {
    #[cfg(test)]
    pub fn retained_span_bytes(&self) -> usize {
        self.spans.capacity() * std::mem::size_of::<Span>()
    }
    pub fn message_id(&self, n: usize) -> Option<String> {
        if n >= self.len() {
            return None;
        }
        let i = self.runs.partition_point(|(start, _)| *start <= n);
        let (start, seed) = self.runs.get(i.checked_sub(1)?)?;
        Some(format!("{}:{}", seed.simple(), n - start))
    }
    pub fn is_empty(&self) -> bool {
        self.spans.is_empty()
    }
    pub fn len(&self) -> usize {
        self.spans.len()
    }
    pub fn read(&self, position: usize) -> Result<Value> {
        let span = self
            .spans
            .get(position)
            .context("invalid session position")?;
        let file = if position >= self.snapshot_count {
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
                header.version == 1 && workspace.is_none_or(|w| Path::new(&header.workspace) == w),
                "invalid session or workspace"
            );
            let mut state = json!({});
            for (name, value) in [
                ("journal", header.journal),
                ("task_card", header.task_card),
                ("session_meter", header.session_meter),
            ] {
                if let Some(raw) = value {
                    check_shape(raw.get().as_bytes())?;
                    state[name] = serde_json::from_str(raw.get())?;
                }
            }
            let mut spans = Vec::new();
            append(&mut spans, &bytes, header.messages)?;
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
                            ensure!(keep <= spans.len(), "invalid session commit prefix");
                            spans.truncate(keep);
                            snapshot_count = snapshot_count.min(keep);
                            if let Some(seed) = patch.seed {
                                runs.truncate(runs.partition_point(|(start, _)| *start < keep));
                                runs.push((keep, seed));
                            }
                            append(
                                &mut spans,
                                &data,
                                patch.tail.context("missing commit tail")?,
                            )?;
                            state.as_object_mut().unwrap().remove("journal");
                        }
                        "batch" | "archived" | "tool" | "task_card" | "meter" => {
                            check_shape(frame.change.get().as_bytes())?;
                            apply(&mut state, serde_json::from_str(frame.change.get())?)?
                        }
                        "private_context_used" | "undo_context" | "file_change" => {}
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
            if let Some(journal) = state.get_mut("journal") {
                let statuses=journal["calls"].as_array().map(|calls|calls.iter().map(|c|json!({"status":c.get("status").cloned().unwrap_or(json!("pending"))})).collect::<Vec<_>>());
                *journal = json!({"calls":statuses});
            }
            return Ok(Self {
                snapshot: Mutex::new(snapshot),
                journal: journal.map(Mutex::new),
                workspace: workspace_name,
                metadata: state,
                snapshot_count,
                spans,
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
        assert_eq!(next.read(0).unwrap()["content"], "second");
        assert_eq!(initial.read(0).unwrap()["content"], "first");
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
        eprintln!(
            "messages={count} write={write:?} first={first:?} reuse={:?} retained_spans={} logical_read={read} logical_written={written}",
            start.elapsed(),
            index.retained_span_bytes()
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
