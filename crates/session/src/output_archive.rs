//! Private, session-scoped text packs. The model-visible transcript never embeds a pack.
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    ffi::OsString,
    fs::{self, File},
    io::{BufRead, BufReader, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

const BATCH_BYTES: usize = 8 * 1024 * 1024;
const SESSION_BYTES: u64 = 64 * 1024 * 1024;
const MAX_PACKS: usize = 512;
const MAX_ITEMS: usize = 64;
const HEADER_BYTES: usize = 64 * 1024;

#[derive(Deserialize, Serialize)]
struct Entry {
    #[serde(default)]
    fingerprint: Option<[u8; 32]>,
    tool: String,
    bytes: usize,
    original_bytes: usize,
}

pub struct Batch {
    key: String,
    entries: Vec<(Entry, String)>,
    bytes: usize,
}

impl Batch {
    pub fn new() -> Self {
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        Self {
            key: format!("{timestamp:032x}-{}", uuid::Uuid::new_v4().simple()),
            entries: Vec::new(),
            bytes: 0,
        }
    }

    /// Reuse storage only after execution; never treat an input signature as a result.
    pub fn store(&mut self, session: &Path, tool: &str, text: &str) -> Option<(String, usize)> {
        recent(session, tool, text)
            .ok()
            .flatten()
            .or_else(|| self.push(tool, text))
    }

    pub fn push(&mut self, tool: &str, text: &str) -> Option<(String, usize)> {
        if let Some(index) = self
            .entries
            .iter()
            .position(|(e, prior)| e.tool == tool && e.bytes == e.original_bytes && prior == text)
        {
            return Some((format!("{}-{index}", self.key), text.len()));
        }
        if self.entries.len() >= MAX_ITEMS || text.is_empty() || self.bytes >= BATCH_BYTES {
            return None;
        }
        let len = text.floor_char_boundary(text.len().min(BATCH_BYTES - self.bytes));
        if len == 0 {
            return None;
        }
        let id = format!("{}-{}", self.key, self.entries.len());
        self.bytes += len;
        let tool = tool.chars().filter(|c| !c.is_control()).take(64).collect();
        self.entries.push((
            Entry {
                fingerprint: (len == text.len()).then(|| Sha256::digest(text).into()),
                tool,
                bytes: len,
                original_bytes: text.len(),
            },
            text[..len].to_owned(),
        ));
        Some((id, len))
    }

    pub fn commit(self, session: &Path) -> Result<bool> {
        if self.entries.is_empty() {
            return Ok(false);
        }
        let directory = directory(session, true)?.context("missing archive directory")?;
        let packs = packs(&directory)?;
        let used = packs.iter().map(|(_, bytes)| bytes).sum::<u64>();
        let header = serde_json::to_vec(
            &self
                .entries
                .iter()
                .map(|(entry, _)| entry)
                .collect::<Vec<_>>(),
        )?;
        let next = used.saturating_add((self.bytes + header.len() + 1) as u64);
        ensure!(
            header.len() < HEADER_BYTES,
            "tool output archive header is too large"
        );
        ensure!(
            packs.len() < MAX_PACKS && next <= SESSION_BYTES,
            "tool output archive is full; existing entries retained"
        );
        let mut file = tempfile::NamedTempFile::new_in(&directory)?;
        file.write_all(&header)?;
        file.write_all(b"\n")?;
        for (_, text) in &self.entries {
            file.write_all(text.as_bytes())?;
        }
        file.as_file().sync_all()?;
        file.persist_noclobber(directory.join(format!("{}.out", self.key)))?;
        #[cfg(unix)]
        File::open(&directory)?.sync_all()?;
        FINGERPRINTS.with_borrow_mut(|memo| {
            if let Some(index) = memo.as_mut().filter(|x| x.dir == directory) {
                index.insert(&self.key, self.entries.iter().map(|(entry, _)| entry));
            }
        });
        Ok(
            (used < SESSION_BYTES * 4 / 5 && next >= SESSION_BYTES * 4 / 5)
                || packs.len() + 1 == MAX_PACKS * 4 / 5,
        )
    }
}

impl Default for Batch {
    fn default() -> Self {
        Self::new()
    }
}

fn directory(session: &Path, create: bool) -> Result<Option<PathBuf>> {
    let mut name = OsString::from(session.file_name().context("missing session filename")?);
    name.push(".outputs");
    let path = session.with_file_name(name);
    match fs::symlink_metadata(&path) {
        Ok(meta) => ensure!(
            meta.is_dir(),
            "tool output archive is not a regular directory"
        ),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound && !create => return Ok(None),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            super::session_log::create_private_dir(&path)?;
        }
        Err(error) => return Err(error.into()),
    }
    Ok(Some(path))
}

fn valid_key(key: &str) -> bool {
    key.split_once('-').is_some_and(|(time, nonce)| {
        [time, nonce].iter().all(|part| {
            part.len() == 32
                && part
                    .bytes()
                    .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
        })
    })
}

pub fn valid_pack_name(name: &str) -> bool {
    name.strip_suffix(".out").is_some_and(valid_key)
}

// Keep ID-based authorization and lookup on the same canonical spelling.
fn parse_id(id: &str) -> Option<(&str, usize)> {
    let (key, raw) = id.rsplit_once('-')?;
    let index = raw.parse::<usize>().ok()?;
    (valid_key(key) && index < MAX_ITEMS && raw == index.to_string()).then_some((key, index))
}

pub fn pack_files(session: &Path) -> Result<Vec<PathBuf>> {
    let Some(directory) = directory(session, false)? else {
        return Ok(Vec::new());
    };
    let files = packs(&directory)?;
    ensure!(
        files.iter().map(|(_, size)| size).sum::<u64>() <= SESSION_BYTES,
        "tool output archive exceeds its quota"
    );
    files
        .into_iter()
        .map(|(key, _)| {
            open_pack(&directory, &key)?;
            Ok(directory.join(format!("{key}.out")))
        })
        .collect()
}

pub fn copy_referenced(source: &Path, destination: &Path, outputs: &[Value]) -> Result<()> {
    let Some(source) = directory(source, false)? else {
        return Ok(());
    };
    let mut keys = std::collections::BTreeMap::<&str, std::collections::BTreeSet<usize>>::new();
    for id in outputs.iter().filter_map(Value::as_str) {
        if let Some((key, index)) = parse_id(id) {
            keys.entry(key).or_default().insert(index);
        }
    }
    let available = packs(&source)?;
    let selected = available
        .iter()
        .filter(|(key, _)| keys.contains_key(key.as_str()))
        .collect::<Vec<_>>();
    if selected.is_empty() {
        return Ok(());
    }
    ensure!(
        selected.iter().map(|(_, size)| *size).sum::<u64>() <= SESSION_BYTES,
        "archive exceeds quota"
    );
    let status = directory(destination, true)?.context("missing destination archive")?;
    for (key, _) in selected {
        let (mut reader, entries, _) = open_pack(&source, key)?;
        let keep = &keys[key.as_str()];
        let header: Vec<_> = entries
            .iter()
            .enumerate()
            .map(|(index, entry)| {
                if keep.contains(&index) {
                    json!(entry)
                } else {
                    json!({"tool":"","bytes":0,"original_bytes":0})
                }
            })
            .collect();
        let name = format!("{key}.out");
        let mut temp = tempfile::NamedTempFile::new_in(&status)?;
        serde_json::to_writer(&mut temp, &header)?;
        temp.write_all(b"\n")?;
        for (index, entry) in entries.into_iter().enumerate() {
            if keep.contains(&index) {
                ensure!(
                    std::io::copy(&mut reader.by_ref().take(entry.bytes as u64), &mut temp)?
                        == entry.bytes as u64,
                    "truncated archive"
                );
            } else {
                reader.seek(SeekFrom::Current(entry.bytes as i64))?;
            }
        }
        temp.as_file().sync_all()?;
        temp.persist_noclobber(status.join(name))?;
    }
    #[cfg(unix)]
    File::open(status)?.sync_all()?;
    Ok(())
}

fn packs(path: &Path) -> Result<Vec<(String, u64)>> {
    let mut names = Vec::new();
    for row in fs::read_dir(path)? {
        let row = row?;
        let name = row.file_name();
        let Some(key) = name
            .to_str()
            .and_then(|name| name.strip_suffix(".out"))
            .filter(|key| valid_key(key))
        else {
            continue;
        };
        ensure!(
            row.file_type()?.is_file(),
            "invalid tool output archive entry"
        );
        let metadata = row.metadata()?;
        names.push((key.to_owned(), metadata.len()));
        ensure!(
            names.len() <= MAX_PACKS,
            "too many tool output archive packs"
        );
    }
    names.sort_unstable_by(|a, b| b.0.cmp(&a.0));
    Ok(names)
}

#[derive(Default)]
struct Fingerprints {
    dir: PathBuf,
    locations: std::collections::HashMap<(String, [u8; 32]), (String, usize)>,
}
thread_local! {
    static FINGERPRINTS: std::cell::RefCell<Option<Fingerprints>> = const { std::cell::RefCell::new(None) };
}
impl Fingerprints {
    fn insert<'a>(&mut self, key: &str, entries: impl Iterator<Item = &'a Entry>) {
        for (index, e) in entries.enumerate() {
            if let Some(hash) = e.fingerprint
                && e.bytes == e.original_bytes
            {
                if self.locations.len() >= 4096 {
                    self.locations.clear();
                }
                self.locations
                    .insert((e.tool.clone(), hash), (key.to_owned(), index));
            }
        }
    }
}

fn recent(session: &Path, tool: &str, text: &str) -> Result<Option<(String, usize)>> {
    if text.is_empty() || text.len() > BATCH_BYTES {
        return Ok(None);
    }
    let Some(dir) = directory(session, false)? else {
        return Ok(None);
    };
    let location = FINGERPRINTS.with_borrow_mut(|memo| -> Result<_> {
        if memo.as_ref().is_none_or(|x| x.dir != dir) {
            let mut index = Fingerprints {
                dir: dir.clone(),
                ..Default::default()
            };
            for (key, _) in packs(&dir)?.into_iter().rev() {
                if let Ok((_, entries, _)) = open_pack(&dir, &key) {
                    index.insert(&key, entries.iter());
                }
            }
            *memo = Some(index);
        }
        Ok(memo
            .as_ref()
            .unwrap()
            .locations
            .get(&(tool.to_owned(), Sha256::digest(text).into()))
            .cloned())
    })?;
    let Some((key, index)) = location else {
        return Ok(None);
    };
    // A fingerprint is only a hint: the pack may have changed since indexing.
    let (mut file, entries, header) = open_pack(&dir, &key)?;
    let Some(e) = entries.get(index) else {
        return Ok(None);
    };
    if e.tool != tool || e.bytes != text.len() || e.bytes != e.original_bytes {
        return Ok(None);
    }
    let offset = header + entries[..index].iter().map(|e| e.bytes).sum::<usize>();
    file.seek(SeekFrom::Start(offset as u64))?;
    let mut buffer = [0; 16384];
    for chunk in text.as_bytes().chunks(buffer.len()) {
        file.read_exact(&mut buffer[..chunk.len()])?;
        if &buffer[..chunk.len()] != chunk {
            return Ok(None);
        }
    }
    Ok(Some((format!("{key}-{index}"), text.len())))
}

fn open_pack(directory: &Path, key: &str) -> Result<(BufReader<File>, Vec<Entry>, usize)> {
    ensure!(valid_key(key), "invalid output archive key");
    let path = directory.join(format!("{key}.out"));
    let metadata = fs::symlink_metadata(&path)?;
    ensure!(
        metadata.is_file() && metadata.len() <= (HEADER_BYTES + BATCH_BYTES) as u64,
        "invalid archive file"
    );
    let mut reader = BufReader::new(File::open(path)?);
    let mut header = Vec::new();
    reader
        .by_ref()
        .take(HEADER_BYTES as u64)
        .read_until(b'\n', &mut header)?;
    ensure!(
        header.last() == Some(&b'\n'),
        "missing output archive header"
    );
    let entries: Vec<Entry> = serde_json::from_slice(&header)?;
    ensure!(
        entries.len() <= MAX_ITEMS
            && entries.iter().all(|entry| entry.bytes <= BATCH_BYTES
                && entry.bytes <= entry.original_bytes
                && entry.tool.chars().count() <= 64
                && entry.tool.chars().all(|c| !c.is_control()))
            && entries.iter().map(|r| r.bytes as u64).sum::<u64>() + header.len() as u64
                == metadata.len(),
        "invalid archive metadata"
    );
    Ok((reader, entries, header.len()))
}

pub fn list(session: &Path, start: usize) -> Result<Value> {
    let Some(directory) = directory(session, false)? else {
        return Ok(json!({"outputs":[],"next_start":null}));
    };
    let mut seen = 0;
    let mut outputs = Vec::new();
    for (key, _) in packs(&directory)? {
        let (_, entries, _) = open_pack(&directory, &key)?;
        for (index, entry) in entries.into_iter().enumerate().rev() {
            if entry.bytes == 0 {
                continue;
            }
            if seen >= start {
                if outputs.len() == 16 {
                    return Ok(json!({"outputs":outputs,"next_start":seen}));
                }
                outputs.push(json!({"id":format!("{key}-{index}"),"tool":entry.tool,
                    "bytes":entry.bytes,"original_bytes":entry.original_bytes}));
            }
            seen += 1;
        }
    }
    Ok(json!({"outputs":outputs,"next_start":null}))
}

pub fn remove(session: &Path) -> Result<()> {
    let Some(directory) = directory(session, false)? else {
        return Ok(());
    };
    for (key, _) in packs(&directory)? {
        fs::remove_file(directory.join(format!("{key}.out")))?;
    }
    match fs::remove_dir(directory) {
        Err(error) if error.kind() == std::io::ErrorKind::DirectoryNotEmpty => Ok(()),
        result => result.map_err(Into::into),
    }
}

/// A script must not silently compute over an incomplete archive prefix.
pub fn complete(session: &Path, id: &str, limit: usize) -> Result<Option<String>> {
    Ok(read_window(session, id, Some(0), limit, true)?.map(|(text, _)| text))
}

pub fn page(session: &Path, id: &str, offset: usize, limit: usize) -> Result<Option<Value>> {
    ensure!((4..=8192).contains(&limit), "limit must be 4..8192 bytes");
    Ok(
        window(session, id, Some(offset), limit)?.map(|(text, size)| {
            let end = offset + text.len();
            json!({"text":text,"next_offset":(end < size).then_some(end)})
        }),
    )
}
pub fn tail(session: &Path, id: &str, limit: usize) -> Result<Option<Value>> {
    ensure!((4..=8192).contains(&limit), "limit must be 4..8192 bytes");
    Ok(window(session, id, None, limit)?
        .map(|(text, size)| json!({"offset":size-text.len(),"text":text,"next_offset":null})))
}

pub fn search(session: &Path, id: &str, query: &str, offset: usize) -> Result<Option<Value>> {
    ensure!(
        !query.is_empty() && query.len() <= 256,
        "query must be 1..256 UTF-8 bytes"
    );
    // Search the bounded entry locally; only matches should need another tool call.
    let Some((text, _)) = window(session, id, Some(offset), BATCH_BYTES)? else {
        return Ok(None);
    };
    Ok(Some(i_protocol::output_matches(id, &text, query, offset)?))
}

fn window(
    session: &Path,
    id: &str,
    offset: Option<usize>,
    limit: usize,
) -> Result<Option<(String, usize)>> {
    read_window(session, id, offset, limit, false)
}

fn read_window(
    session: &Path,
    id: &str,
    offset: Option<usize>,
    limit: usize,
    complete: bool,
) -> Result<Option<(String, usize)>> {
    let Some((key, index)) = parse_id(id) else {
        return Ok(None);
    };
    let Some(directory) = directory(session, false)? else {
        return Ok(None);
    };
    let (mut reader, entries, header_bytes) = match open_pack(&directory, key) {
        Err(error)
            if error
                .downcast_ref::<std::io::Error>()
                .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound) =>
        {
            return Ok(None);
        }
        other => other?,
    };
    let entry = entries.get(index).context("output not found")?;
    if complete {
        ensure!(
            entry.bytes == entry.original_bytes && entry.bytes <= limit,
            "output incomplete or exceeds input limit"
        );
    }
    if entry.bytes == 0 {
        return Ok(None);
    }
    let tail = offset.is_none();
    let offset = offset.unwrap_or_else(|| entry.bytes.saturating_sub(limit));
    ensure!(offset <= entry.bytes, "invalid output offset");
    let base = header_bytes
        + entries[..index]
            .iter()
            .map(|entry| entry.bytes)
            .sum::<usize>();
    reader.seek(SeekFrom::Start((base + offset) as u64))?;
    let mut raw = vec![0; limit.min(entry.bytes - offset)];
    reader.read_exact(&mut raw)?;
    if tail {
        let skip = raw.iter().take_while(|b| **b & 0xc0 == 0x80).count();
        raw.drain(..skip);
    }
    let text = match String::from_utf8(raw) {
        Ok(text) => text,
        Err(error) if !complete && error.utf8_error().error_len().is_none() => {
            let end = error.utf8_error().valid_up_to();
            let mut raw = error.into_bytes();
            raw.truncate(end);
            String::from_utf8(raw)?
        }
        Err(_) => anyhow::bail!("use a valid UTF-8 byte offset from next_offset"),
    };
    if complete && let Some(expected) = entry.fingerprint {
        let actual: [u8; 32] = Sha256::digest(text.as_bytes()).into();
        ensure!(actual == expected, "output fingerprint mismatch");
    }
    Ok(Some((text, entry.bytes)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn archive_reuses_identical_entries_and_reads_complete_tail_characters() {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("session.json");
        let text = "discard\nbefore\nneedle\nafter\n你你";
        let mut batch = Batch::new();
        let (id, _) = batch.push("shell", text).unwrap();
        assert_eq!(batch.push("shell", text).unwrap().0, id);
        batch.commit(&file).unwrap();
        let page = tail(&file, &id, 4).unwrap().unwrap();
        assert_eq!(page["text"], "你");
        assert_eq!(page["offset"], text.len() - 3);
        let rows = search(&file, &id, "needle", 0).unwrap().unwrap();
        assert_eq!(rows["matches"][0]["preview"], "before\nneedle\nafter");
    }

    #[test]
    fn complete_inputs_reject_aliases_partial_outputs_and_over_budget_reads() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.json");
        let mut batch = Batch::new();
        let (id, _) = batch.push("read", "hello").unwrap();
        let (partial, _) = batch.push("read", "partial").unwrap();
        batch.entries[1].0.original_bytes += 1;
        batch.commit(&path).unwrap();
        assert_eq!(complete(&path, &id, 5).unwrap().as_deref(), Some("hello"));
        assert!(complete(&path, &id, 4).is_err());
        assert!(complete(&path, &partial, 8).is_err());
        for alias in ["00", "+0"] {
            let other = format!("{}{alias}", id.strip_suffix('0').unwrap());
            assert!(complete(&path, &other, 5).unwrap().is_none());
            assert!(page(&path, &other, 0, 5).unwrap().is_none());
        }
    }

    #[test]
    fn identical_complete_results_reuse_recent_packs_only_in_one_session() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.json");
        let text = "a".repeat(20000);
        let mut batch = Batch::new();
        let id = batch.store(&path, "read", &text).unwrap();
        batch.commit(&path).unwrap();
        let mut next = Batch::new();
        assert_eq!(next.store(&path, "read", &text).unwrap(), id);
        assert!(next.entries.is_empty());
        for i in 0..10 {
            let mut other = Batch::new();
            other.push("read", &format!("other-{i}"));
            other.commit(&path).unwrap();
        }
        assert_eq!(next.store(&path, "read", &text).unwrap(), id);
        FINGERPRINTS.with_borrow_mut(|x| *x = None);
        assert_eq!(next.store(&path, "read", &text).unwrap(), id);
        assert_ne!(next.store(&path, "read", &"b".repeat(20000)).unwrap(), id);
        assert_ne!(next.store(&path, "shell", &text).unwrap(), id);
        assert_ne!(
            Batch::new()
                .store(&dir.path().join("t.json"), "read", &text)
                .unwrap(),
            id
        );
    }

    #[test]
    fn search_matches_across_scan_windows_with_offsets_valid_for_reading() {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("session.json");
        let pattern = "\u{53d1}\u{73b0} cutoff";
        let text = format!("{}{pattern} after", "x".repeat(65534));
        let mut batch = Batch::new();
        let (id, _) = batch.push("shell", &text).unwrap();
        batch.commit(&file).unwrap();
        let found = search(&file, &id, pattern, 0).unwrap().unwrap();
        assert_eq!(found["next_offset"], Value::Null);
        assert_eq!(found["matches"][0]["offset"], 65534);
        assert!(search(&file, &id, pattern, 65535).is_err());
        assert!(
            page(&file, &id, 65534, 40).unwrap().unwrap()["text"]
                .as_str()
                .unwrap()
                .starts_with(pattern)
        );
    }

    #[test]
    fn search_pages_matches_not_empty_spans() {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("session.json");
        let pattern = "\u{53d1}\u{73b0}";
        let text = format!("{}{}{pattern}", pattern.repeat(6), "x".repeat(1024 * 1024));
        let mut batch = Batch::new();
        let (id, _) = batch.push("shell", &text).unwrap();
        batch.commit(&file).unwrap();
        let result = |q, offset| search(&file, &id, q, offset).unwrap().unwrap();
        let missing = result("absent", 0);
        assert_eq!(missing["matches"], json!([]));
        assert!(missing["next_offset"].is_null());
        let last = text.len() - pattern.len();
        let first = result(pattern, 0);
        assert_eq!(first["matches"].as_array().unwrap().len(), 6);
        assert_eq!(first["next_offset"], last);
        let next = result(pattern, last);
        assert_eq!(next["matches"], json!([{"offset":last,"preview":pattern}]));
        assert!(next["next_offset"].is_null());
        let tail = result(pattern, pattern.len() * 6);
        assert_eq!(tail["matches"][0]["offset"], last);
        assert!(tail["next_offset"].is_null());
    }

    #[test]
    fn a_single_pack_is_scoped_to_its_session_and_pages_utf8() {
        let root = tempfile::tempdir().unwrap();
        let first = root.path().join("first.json");
        let other = root.path().join("other.json");
        let mut batch = Batch::new();
        let (id, _) = batch.push("read", "a你é").unwrap();
        let (second, _) = batch.push("shell", "another entry").unwrap();
        assert!(page(&first, &id, 0, 4).unwrap().is_none());
        batch.commit(&first).unwrap();
        let rows = list(&first, 0).unwrap();
        assert_eq!(rows["outputs"][0]["id"], second);
        assert_eq!(rows["outputs"][1]["id"], id);
        assert_eq!(
            packs(&directory(&first, false).unwrap().unwrap())
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            page(&first, &id, 0, 4).unwrap().unwrap(),
            json!({"text":"a你","next_offset":4})
        );
        assert_eq!(
            page(&first, &id, 4, 4).unwrap().unwrap(),
            json!({"text":"é","next_offset":null})
        );
        assert!(page(&first, &id, 2, 4).is_err());
        assert!(page(&other, &id, 0, 4).unwrap().is_none());
        assert!(page(&first, "../escape-0", 0, 4).unwrap().is_none());
        remove(&first).unwrap();
        assert!(page(&first, &id, 0, 4).unwrap().is_none());
    }

    #[cfg(unix)]
    #[test]
    fn archive_rejects_a_symlink_directory() {
        let root = tempfile::tempdir().unwrap();
        let session = root.path().join("session.json");
        let target = root.path().join("other");
        fs::create_dir(&target).unwrap();
        std::os::unix::fs::symlink(&target, root.path().join("session.json.outputs")).unwrap();
        let mut batch = Batch::new();
        batch.push("read", "private");
        assert!(batch.commit(&session).is_err());
        assert!(list(&session, 0).is_err());
        assert!(target.read_dir().unwrap().next().is_none());
    }
}
