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
pub const SESSION_BYTES: u64 = 128 * 1024 * 1024;
pub const MAX_PACKS: usize = 4096;
// Bound copy-on-write of the active pack to the average session storage
// budget per pack. A large result must not be recopied for every tiny result.
const MERGE_BYTES: u64 = SESSION_BYTES / MAX_PACKS as u64;
const MAX_ITEMS: usize = 64;
const HEADER_BYTES: usize = 64 * 1024;

#[derive(Deserialize, Serialize)]
struct Entry {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    zstd_bytes: Option<usize>,
    #[serde(default)]
    fingerprint: Option<[u8; 32]>,
    tool: String,
    bytes: usize,
    original_bytes: usize,
}

impl Entry {
    fn stored(&self) -> usize {
        self.zstd_bytes.unwrap_or(self.bytes)
    }

    fn decode(&self, reader: &mut impl Read) -> Result<Vec<u8>> {
        let mut raw = vec![0; self.stored()];
        reader.read_exact(&mut raw)?;
        if self.zstd_bytes.is_some() {
            let mut decoder = zstd::bulk::Decompressor::new()?;
            decoder.window_log_max(23)?;
            raw = decoder.decompress(&raw, self.bytes)?;
            ensure!(raw.len() == self.bytes, "invalid compressed output size");
        }
        Ok(raw)
    }
}

pub struct Batch {
    key: String,
    prefix: Option<(PathBuf, u64)>,
    single: bool,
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
            prefix: None,
            single: false,
            entries: Vec::new(),
            bytes: 0,
        }
    }

    /// Multi-call batches need the full 8 MiB budget for later outputs.
    pub fn for_calls(count: usize) -> Self {
        Self {
            single: count == 1,
            ..Self::new()
        }
    }

    /// Reuse storage only after execution; never treat an input signature as a result.
    pub fn store(&mut self, session: &Path, tool: &str, text: &str) -> Option<(String, usize)> {
        if let Ok(Some(found)) = recent(session, tool, text) {
            return Some(found);
        }
        if self.single
            && self.entries.is_empty()
            && !text.is_empty()
            && text.len() as u64 <= MERGE_BYTES
        {
            // An unavailable or unsuitable tail never prevents creating a fresh pack.
            let _ = self.load_tail(session);
        }
        self.push(tool, text)
    }

    // The session writer lock serializes commits. Keep the old indices (including
    // holes in forked sessions) so all previously published IDs remain stable.
    fn load_tail(&mut self, session: &Path) -> Result<()> {
        let Some(dir) = directory(session, false)? else {
            return Ok(());
        };
        let Some((key, size)) = packs(&dir)?.into_iter().next() else {
            return Ok(());
        };
        if size > MERGE_BYTES || key >= self.key {
            return Ok(());
        }
        let (mut reader, entries, _) = open_pack(&dir, &key)?;
        if entries.len() >= 16 || entries.iter().any(|e| e.zstd_bytes.is_some()) {
            return Ok(());
        }
        let mut prior = Vec::new();
        for entry in entries {
            let mut raw = vec![0; entry.bytes];
            reader.read_exact(&mut raw)?;
            prior.push((entry, String::from_utf8(raw)?));
        }
        self.prefix = Some((dir, size));
        self.key = key;
        self.bytes = prior.iter().map(|(e, _)| e.bytes).sum();
        self.entries = prior;
        Ok(())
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
                zstd_bytes: None,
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
        let replaced = if let Some((dir, size)) = &self.prefix {
            ensure!(
                *dir == directory
                    && packs
                        .first()
                        .is_some_and(|(k, n)| k == &self.key && n == size),
                "archive changed during batch"
            );
            *size
        } else {
            0
        };
        let count = packs.len() + usize::from(self.prefix.is_none());
        let mut next = (used - replaced).saturating_add((self.bytes + header.len() + 1) as u64);
        if next >= SESSION_BYTES * 4 / 5 || count >= MAX_PACKS * 4 / 5 {
            next -= compact_cold(&directory, &packs, next);
        }
        ensure!(
            header.len() < HEADER_BYTES,
            "tool output archive header is too large"
        );
        ensure!(
            count <= MAX_PACKS && next <= SESSION_BYTES,
            "tool output archive full ({} of {MAX_PACKS} packs, {used} of {SESSION_BYTES} bytes used); existing entries retained; start a new session with /new",
            packs.len()
        );
        let mut file = tempfile::NamedTempFile::new_in(&directory)?;
        file.write_all(&header)?;
        file.write_all(b"\n")?;
        for (_, text) in &self.entries {
            file.write_all(text.as_bytes())?;
        }
        file.as_file().sync_all()?;
        let path = directory.join(format!("{}.out", self.key));
        if self.prefix.is_some() {
            file.persist(path)?;
        } else {
            file.persist_noclobber(path)?;
        }
        #[cfg(unix)]
        File::open(&directory)?.sync_all()?;
        FINGERPRINTS.with_borrow_mut(|memo| {
            if let Some(index) = memo.as_mut().filter(|x| x.dir == directory) {
                index.insert(&self.key, self.entries.iter().map(|(entry, _)| entry));
            }
        });
        Ok(
            (used < SESSION_BYTES * 4 / 5 && next >= SESSION_BYTES * 4 / 5)
                || (self.prefix.is_none() && count == MAX_PACKS * 4 / 5),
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
                    std::io::copy(&mut reader.by_ref().take(entry.stored() as u64), &mut temp)?
                        == entry.stored() as u64,
                    "truncated archive"
                );
            } else {
                reader.seek(SeekFrom::Current(entry.stored() as i64))?;
            }
        }
        temp.as_file().sync_all()?;
        temp.persist_noclobber(status.join(name))?;
    }
    #[cfg(unix)]
    File::open(status)?.sync_all()?;
    Ok(())
}

// Run only under the session writer lock. Never touch the two newest packs.
// Bound normal maintenance per checkpoint, even for incompressible archives.
fn compact_cold(dir: &Path, packs: &[(String, u64)], projected: u64) -> u64 {
    thread_local! {
        static CURSOR: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    }
    let cold = packs.len().saturating_sub(2);
    let mut saved = 0;
    for step in 0..cold {
        if step >= 4 && projected - saved <= SESSION_BYTES {
            break;
        }
        let i = CURSOR.with(|cursor| {
            let i = cursor.get() % cold;
            cursor.set(i + 1);
            i
        });
        let (key, size) = &packs[packs.len() - 1 - i];
        if *size >= 1024 {
            saved += compress_pack(dir, key, *size).unwrap_or(0);
        }
    }
    saved
}

fn compress_pack(dir: &Path, key: &str, size: u64) -> Result<u64> {
    let (mut reader, mut entries, _) = open_pack(dir, key)?;
    if entries.iter().any(|e| e.zstd_bytes.is_some()) {
        return Ok(0);
    }
    let mut payload = Vec::new();
    for entry in &mut entries {
        let raw = entry.decode(&mut reader)?;
        if raw.len() >= 512 {
            let compressed = zstd::bulk::compress(&raw, 1)?;
            if compressed.len() + 64 < raw.len() {
                entry.zstd_bytes = Some(compressed.len());
                payload.extend_from_slice(&compressed);
                continue;
            }
        }
        payload.extend_from_slice(&raw);
    }
    drop(reader);
    let header = serde_json::to_vec(&entries)?;
    let new_size = (header.len() + 1 + payload.len()) as u64;
    if header.len() >= HEADER_BYTES || new_size + 64 >= size {
        return Ok(0);
    }
    let mut temp = tempfile::NamedTempFile::new_in(dir)?;
    temp.write_all(&header)?;
    temp.write_all(b"\n")?;
    temp.write_all(&payload)?;
    temp.as_file().sync_all()?;
    temp.persist(dir.join(format!("{key}.out")))?;
    Ok(size - new_size)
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
    let offset = header + entries[..index].iter().map(Entry::stored).sum::<usize>();
    file.seek(SeekFrom::Start(offset as u64))?;
    if e.zstd_bytes.is_some() {
        return Ok((e.decode(&mut file)? == text.as_bytes())
            .then(|| (format!("{key}-{index}"), text.len())));
    }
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
                && entry.zstd_bytes.is_none_or(|n| n > 0 && n < entry.bytes)
                && entry.bytes <= entry.original_bytes
                && entry.tool.chars().count() <= 64
                && entry.tool.chars().all(|c| !c.is_control()))
            && entries.iter().map(|r| r.bytes as u64).sum::<u64>() <= BATCH_BYTES as u64
            && entries.iter().map(|r| r.stored() as u64).sum::<u64>() + header.len() as u64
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
    let base = header_bytes + entries[..index].iter().map(Entry::stored).sum::<usize>();
    // A tail can start inside a four-byte character. Keep enough preceding
    // bytes to distinguish that case from orphaned continuation bytes.
    let prefix = if tail { offset.min(3) } else { 0 };
    let start = offset - prefix;
    let mut raw = vec![0; prefix + limit.min(entry.bytes - offset)];
    if entry.zstd_bytes.is_some() {
        reader.seek(SeekFrom::Start(base as u64))?;
        let decoded = entry.decode(&mut reader)?;
        let end = start + raw.len();
        raw.copy_from_slice(&decoded[start..end]);
    } else {
        reader.seek(SeekFrom::Start((base + start) as u64))?;
        reader.read_exact(&mut raw)?;
    }
    // Only a page boundary can split a code point. An incomplete final
    // character is corruption; truncating it can return the same cursor forever.
    let more = raw.len() < entry.bytes - start;
    if prefix != 0 {
        let skip = raw[prefix..]
            .iter()
            .take(3)
            .take_while(|b| **b & 0xc0 == 0x80)
            .count();
        ensure!(
            skip == 0 || (0..prefix).any(|i| std::str::from_utf8(&raw[i..prefix + skip]).is_ok()),
            "invalid UTF-8 in archived output"
        );
        raw.drain(..prefix + skip);
    }
    let text = match String::from_utf8(raw) {
        Ok(text) => text,
        Err(error) if more && !complete && error.utf8_error().error_len().is_none() => {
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
    fn cold_packs_preserve_offsets_reuse_and_fork_isolation() {
        let root = tempfile::tempdir().unwrap();
        let session = root.path().join("s.json");
        let mut batch = Batch::new();
        let text = format!("{}needle", "你".repeat(4096));
        let (id, _) = batch.push("read", &text).unwrap();
        let (other, _) = batch.push("read", "second").unwrap();
        batch.commit(&session).unwrap();
        for n in 0..2 {
            let mut hot = Batch::new();
            hot.push("shell", &format!("{n}{}", "x".repeat(4096)))
                .unwrap();
            hot.commit(&session).unwrap();
        }
        let dir = directory(&session, false).unwrap().unwrap();
        let before = packs(&dir).unwrap();
        assert!(compact_cold(&dir, &before, SESSION_BYTES) > 8000);
        assert_eq!(packs(&dir).unwrap()[..2], before[..2]);
        assert_eq!(complete(&session, &id, text.len()).unwrap().unwrap(), text);
        assert_eq!(
            page(&session, &other, 0, 6).unwrap().unwrap()["text"],
            "second"
        );
        assert_eq!(tail(&session, &id, 6).unwrap().unwrap()["text"], "needle");
        assert_eq!(
            search(&session, &id, "needle", 0).unwrap().unwrap()["matches"][0]["offset"],
            12288
        );
        assert_eq!(Batch::new().store(&session, "read", &text).unwrap().0, id);
        let fork = root.path().join("fork.json");
        copy_referenced(&session, &fork, &[json!(id)]).unwrap();
        assert_eq!(complete(&fork, &id, text.len()).unwrap().unwrap(), text);
        assert!(page(&fork, &other, 0, 6).unwrap().is_none());
    }

    #[test]
    fn invalid_pack_blocks_commit_and_cleanup_without_touching_existing_outputs() -> Result<()> {
        let root = tempfile::tempdir()?;
        let path = root.path().join("s.json");
        let mut saved = Batch::new();
        let (id, _) = saved.push("read", "keep me").unwrap();
        saved.commit(&path)?;
        let dir = directory(&path, false)?.unwrap();
        let invalid = dir.join(format!("{}.out", Batch::new().key));
        fs::create_dir(&invalid)?;
        fs::write(invalid.join("unrelated"), b"preserve")?;
        let mut batch = Batch::new();
        let (missing, _) = batch.push("read", "not stored").unwrap();
        for err in [batch.commit(&path).unwrap_err(), remove(&path).unwrap_err()] {
            assert!(
                err.to_string()
                    .contains("invalid tool output archive entry")
            );
        }
        assert_eq!(fs::read(invalid.join("unrelated"))?, b"preserve");
        assert!(complete(&path, &missing, 20)?.is_none());
        assert_eq!(complete(&path, &id, 20)?.as_deref(), Some("keep me"));
        Ok(())
    }

    #[test]
    fn compression_skips_incompressible_data_and_keeps_mixed_pack_readable() -> Result<()> {
        let root = tempfile::tempdir()?;
        let path = root.path().join("s.json");
        let dir = directory(&path, true)?.unwrap();
        // High-entropy ASCII at the 512-byte threshold cannot save the required
        // 64 bytes. Only the repeated entry should be rewritten as zstd.
        let mut batch = Batch::new();
        let key = batch.key.clone();
        let text = (0u64..16)
            .flat_map(|n| Sha256::digest(n.to_le_bytes()))
            .map(|byte| char::from(byte & 0x7f))
            .collect::<String>();
        let (first, _) = batch.push("read", &text).unwrap();
        let repeated = "abc".repeat(4096);
        let (second, _) = batch.push("read", &repeated).unwrap();
        batch.commit(&path)?;
        let file = dir.join(format!("{key}.out"));
        let old_size = file.metadata()?.len();
        let saved = compress_pack(&dir, &key, old_size)?;
        assert!(saved > 0);
        let bytes = fs::read(&file)?;
        assert_eq!(bytes.len() as u64 + saved, old_size);
        let (_, entries, _) = open_pack(&dir, &key)?;
        assert!(entries[0].zstd_bytes.is_none());
        assert!(entries[1].zstd_bytes.is_some());
        assert_eq!(compress_pack(&dir, &key, old_size - saved)?, 0);
        assert_eq!(fs::read(&file)?, bytes);
        assert_eq!(complete(&path, &first, text.len())?, Some(text));
        assert_eq!(complete(&path, &second, repeated.len())?, Some(repeated));
        Ok(())
    }

    #[test]
    fn quota_counts_unreadable_packs_and_rejects_new_ids_without_losing_old_ones() -> Result<()> {
        let root = tempfile::tempdir()?;
        let path = root.path().join("s.json");
        let dir = directory(&path, true)?.unwrap();
        // Sparse, invalid pack: maintenance cannot reclaim it by decoding it.
        let filler = File::create_new(dir.join(format!("{}.out", Batch::new().key)))?;
        filler.set_len(SESSION_BYTES * 4 / 5 - 1)?;
        let mut batch = Batch::for_calls(1);
        let (id, _) = batch.store(&path, "read", "keep me").unwrap();
        assert!(batch.commit(&path)?, "notify when crossing the threshold");
        let mut second = Batch::new();
        let (other, _) = second.push("read", "newer").unwrap();
        assert!(!second.commit(&path)?, "do not notify twice");
        filler.set_len(SESSION_BYTES)?;
        let before = packs(&dir)?;
        let mut rejected = Batch::new();
        let (missing, _) = rejected.push("read", "no space").unwrap();
        let error = rejected.commit(&path).unwrap_err();
        assert!(error.to_string().contains("archive full"));
        assert_eq!(packs(&dir)?, before);
        assert!(complete(&path, &missing, 20)?.is_none());
        assert_eq!(complete(&path, &id, 20)?.as_deref(), Some("keep me"));
        assert_eq!(complete(&path, &other, 20)?.as_deref(), Some("newer"));
        Ok(())
    }

    #[test]
    fn normal_maintenance_bounds_work_and_avoids_rewriting_cold_or_tiny_packs() -> Result<()> {
        let root = tempfile::tempdir()?;
        let path = root.path().join("cold.json");
        let dir = directory(&path, true)?.unwrap();
        let mut records = Vec::new();
        for n in 0..8 {
            let mut batch = Batch::new();
            batch.key = format!("{n:032x}-{n:032x}");
            let text = format!("{n}{}", "界".repeat(1024));
            let (id, _) = batch.push("read", &text).unwrap();
            records.push((id, text));
            batch.commit(&path)?;
        }
        let before = packs(&dir)?;
        let saved = compact_cold(&dir, &before, SESSION_BYTES);
        let middle = packs(&dir)?;
        assert_eq!(before[..2], middle[..2]);
        assert_eq!(
            middle
                .iter()
                .zip(&before)
                .filter(|(a, b)| a.1 < b.1)
                .count(),
            4
        );
        assert!(saved > 0);
        // Under pressure, visit the entire cold set, including already compressed packs.
        assert!(compact_cold(&dir, &middle, SESSION_BYTES * 2) > 0);
        let after = packs(&dir)?;
        assert_eq!(before[..2], after[..2]);
        for (key, size) in &after[2..] {
            assert_eq!(compress_pack(&dir, key, *size)?, 0);
        }
        for (id, text) in records {
            assert_eq!(complete(&path, &id, text.len())?, Some(text));
        }
        let mut small = Batch::new();
        let key = small.key.clone();
        small.push("read", "short").unwrap();
        small.commit(&path)?;
        let file = dir.join(format!("{key}.out"));
        let bytes = fs::read(&file)?;
        assert_eq!(compress_pack(&dir, &key, bytes.len() as u64)?, 0);
        assert_eq!(fs::read(file)?, bytes);
        Ok(())
    }

    #[test]
    fn exhausted_batches_do_not_split_utf8_or_claim_a_truncated_result_is_complete() -> Result<()> {
        let root = tempfile::tempdir()?;
        let path = root.path().join("full.json");
        let mut batch = Batch::new();
        assert!(batch.store(&path, "read", "").is_none());
        let long = format!("{}界", "a".repeat(BATCH_BYTES - 1));
        let (id, n) = batch.store(&path, "read", &long).unwrap();
        assert_eq!(n, BATCH_BYTES - 1);
        assert!(batch.push("read", "界").is_none());
        let last = batch.push("read", "!").unwrap();
        assert!(batch.push("read", "?").is_none());
        assert_eq!(batch.push("read", "!").unwrap(), last);
        batch.commit(&path)?;
        assert!(complete(&path, &id, long.len()).is_err());
        assert_eq!(tail(&path, &id, 4)?.unwrap()["text"], "aaaa");
        assert_eq!(complete(&path, &last.0, 1)?.as_deref(), Some("!"));
        let mut many = Batch::new();
        for i in 0..MAX_ITEMS {
            assert!(many.push("read", &i.to_string()).is_some());
        }
        assert!(many.push("read", "overflow").is_none());
        assert!(many.push("read", "0").is_some());
        Ok(())
    }

    #[test]
    fn small_append_does_not_replace_large_pack() -> Result<()> {
        let root = tempfile::tempdir()?;
        let session = root.path().join("s.json");
        let mut batch = Batch::for_calls(1);
        let text = "a".repeat(128 * 1024);
        let id = batch.store(&session, "shell", &text).unwrap().0;
        batch.commit(&session)?;
        let mut next = Batch::for_calls(1);
        next.store(&session, "shell", "small").unwrap();
        assert!(next.prefix.is_none());
        next.commit(&session)?;
        assert_eq!(complete(&session, &id, text.len())?, Some(text));
        Ok(())
    }

    #[test]
    fn small_results_share_packs_after_the_old_limit_and_keep_ids() {
        let root = tempfile::tempdir().unwrap();
        let session = root.path().join("s.json");
        let dir = directory(&session, true).unwrap().unwrap();
        for n in 0..512 {
            let key = format!("{n:032x}-{n:032x}");
            fs::write(
                dir.join(format!("{key}.out")),
                b"[{\"tool\":\"read\",\"bytes\":3,\"original_bytes\":3}]\nold",
            )
            .unwrap();
        }
        let old = list(&session, 0).unwrap()["outputs"][0]["id"]
            .as_str()
            .unwrap()
            .to_owned();
        let mut ids = Vec::new();
        for n in 0..32 {
            let mut batch = Batch::for_calls(1);
            let text = format!("result-{n}");
            let (id, _) = batch.store(&session, "shell", &text).unwrap();
            batch.commit(&session).unwrap();
            ids.push((id, text));
        }
        assert_eq!(pack_files(&session).unwrap().len(), 514);
        assert_eq!(complete(&session, &old, 3).unwrap().unwrap(), "old");
        for (id, text) in &ids {
            assert_eq!(complete(&session, id, 100).unwrap().as_ref(), Some(text));
        }
        let fork = root.path().join("fork.json");
        copy_referenced(&session, &fork, &[json!(ids[0].0)]).unwrap();
        assert!(page(&fork, &old, 0, 16).unwrap().is_none());
        assert_eq!(complete(&fork, &ids[0].0, 100).unwrap().unwrap(), ids[0].1);
        let mut multi = Batch::for_calls(2);
        multi.store(&session, "shell", "first").unwrap();
        assert_eq!(multi.entries.len(), 1);
    }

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

    #[test]
    fn damaged_headers_cannot_publish_a_fork_or_change_the_source() -> Result<()> {
        let root = tempfile::tempdir()?;
        let path = root.path().join("s.json");
        let fork = root.path().join("fork.json");
        let key = Batch::new().key;
        let id = format!("{key}-0");
        let pack = directory(&path, true)?.unwrap().join(format!("{key}.out"));
        let row = |n| json!({"tool":"read","bytes":n,"original_bytes":n});
        let compressed =
            json!({"tool":"read","bytes":BATCH_BYTES,"original_bytes":BATCH_BYTES,"zstd_bytes":1});
        for header in [
            json!(vec![row(0); MAX_ITEMS + 1]),
            json!([row(BATCH_BYTES + 1)]),
            json!([{"tool":"read","bytes":2,"original_bytes":2,"zstd_bytes":0}]),
            json!([{"tool":"read","bytes":2,"original_bytes":2,"zstd_bytes":2}]),
            json!([{"tool":"read","bytes":2,"original_bytes":1}]),
            json!([{"tool":"x".repeat(65),"bytes":2,"original_bytes":2}]),
            json!([{"tool":"x\n","bytes":2,"original_bytes":2}]),
            json!([compressed, compressed]),
            json!([row(3)]),
        ] {
            let contents = format!("{header}\nxx");
            fs::write(&pack, &contents)?;
            assert!(complete(&path, &id, BATCH_BYTES).is_err());
            assert!(copy_referenced(&path, &fork, &[json!(id)]).is_err());
            assert!(pack_files(&fork)?.is_empty());
            assert_eq!(fs::read_to_string(&pack)?, contents);
        }
        fs::write(&pack, b"[]")?;
        assert!(list(&path, 0).is_err());
        Ok(())
    }

    #[test]
    fn warm_fingerprint_never_substitutes_for_checking_the_stored_result() -> Result<()> {
        let root = tempfile::tempdir()?;
        let path = root.path().join("s.json");
        let mut batch = Batch::new();
        let saved = batch.push("read", "alpha").unwrap();
        batch.commit(&path)?;
        let pack = &pack_files(&path)?[0];
        let original = fs::read_to_string(pack)?;
        let recent_read = || recent(&path, "read", "alpha");
        assert_eq!(recent_read()?.as_ref(), Some(&saved));
        for changed in [
            "[]\n".into(),
            original.replace("read", "shell"),
            "[{\"tool\":\"read\",\"bytes\":4,\"original_bytes\":4}]\nbeta".into(),
            original.replace("\"original_bytes\":5", "\"original_bytes\":6"),
            original.replace("alpha", "bravo"),
        ] {
            fs::write(pack, changed)?;
            assert!(recent_read()?.is_none());
        }
        assert!(
            complete(&path, &saved.0, 5)
                .unwrap_err()
                .to_string()
                .contains("fingerprint")
        );
        fs::write(pack, original)?;
        assert_eq!(recent_read()?, Some(saved));
        Ok(())
    }

    #[test]
    fn stale_or_cross_session_tail_cannot_overwrite_a_committed_append() -> Result<()> {
        let root = tempfile::tempdir()?;
        let path = root.path().join("s.json");
        let fork = root.path().join("fork.json");
        let mut initial = Batch::for_calls(1);
        initial.key = format!("{:032x}-{:032x}", 0, 0);
        let old = initial.store(&path, "read", "first").unwrap().0;
        initial.commit(&path)?;
        let append = |text: &str| {
            let mut batch = Batch::for_calls(1);
            let id = batch.store(&path, "read", text).unwrap().0;
            assert!(batch.prefix.is_some());
            (batch, id)
        };
        let (winner, id) = append("second");
        let (stale, _) = append("late");
        let (wrong_session, _) = append("other");
        assert!(wrong_session.commit(&fork).is_err());
        assert!(pack_files(&fork)?.is_empty());
        winner.commit(&path)?;
        assert!(stale.commit(&path).is_err());
        assert_eq!(complete(&path, &old, 8)?.as_deref(), Some("first"));
        assert_eq!(complete(&path, &id, 8)?.as_deref(), Some("second"));
        assert_eq!(list(&path, 0)?["outputs"].as_array().unwrap().len(), 2);
        Ok(())
    }

    #[test]
    fn sparse_fork_paginates_only_live_entries_and_cleanup_ignores_unrelated_files() -> Result<()> {
        let root = tempfile::tempdir()?;
        let path = root.path().join("s.json");
        let fork = root.path().join("fork.json");
        let mut batch = Batch::for_calls(1);
        assert!(batch.store(&path, "read", "").is_none());
        assert!(!Batch::default().commit(&path)?);
        copy_referenced(&path, &fork, &[])?;
        remove(&path)?;
        let key = batch.key.clone();
        let mut keep = Vec::new();
        for i in 0..MAX_ITEMS {
            let (id, _) = batch.store(&path, "read", &format!("abc你-{i}")).unwrap();
            if i % 2 == 0 {
                keep.push(json!(id));
            }
        }
        assert!(batch.push("shell", "overflow").is_none());
        batch.commit(&path)?;
        let aliases = [
            Value::Null,
            json!("invalid-0"),
            json!(format!("{key}-00")),
            json!(format!("{key}-{MAX_ITEMS}")),
        ];
        copy_referenced(&path, &fork, &aliases)?;
        assert!(directory(&fork, false)?.is_none());
        copy_referenced(&path, &fork, &keep)?;
        let rows = list(&fork, 0)?;
        assert_eq!(rows["next_start"], 16);
        let rest = list(&fork, 16)?;
        assert_eq!(rest["next_start"], Value::Null);
        let live = [&rows, &rest]
            .into_iter()
            .flat_map(|page| page["outputs"].as_array().unwrap());
        assert!(live.map(|row| &row["id"]).eq(keep.iter().rev()));
        let id = keep[0].as_str().unwrap();
        assert!(search(&fork, id, "", 0).is_err());
        assert!(search(&fork, id, &"x".repeat(257), 0).is_err());
        let dir = directory(&fork, false)?.unwrap();
        fs::write(dir.join("not-a-pack.out"), "keep")?;
        remove(&fork)?;
        assert!(search(&fork, id, "abc", 0)?.is_none());
        assert_eq!(fs::read_to_string(dir.join("not-a-pack.out"))?, "keep");
        assert!(complete(&path, id, 8)?.is_some());
        Ok(())
    }

    #[test]
    fn tail_skips_only_a_split_utf8_prefix_not_corrupt_input() -> Result<()> {
        let root = tempfile::tempdir()?;
        let path = root.path().join("s.json");
        let mut batch = Batch::new();
        let (id, _) = batch.push("read", "𐍈!").unwrap();
        batch.commit(&path)?;
        assert_eq!(
            tail(&path, &id, 4)?,
            Some(json!({"text":"!", "offset":4, "next_offset":null}))
        );
        let pack = &pack_files(&path)?[0];
        let mut bytes = fs::read(pack)?;
        let start = bytes.len() - 5;
        bytes[start] = 0x80;
        fs::write(pack, &bytes)?;
        assert!(tail(&path, &id, 5).is_err());
        bytes[start] = b'a';
        fs::write(pack, &bytes)?;
        assert!(tail(&path, &id, 4).is_err());
        bytes[start..].fill(0x80);
        fs::write(pack, &bytes)?;
        assert!(tail(&path, &id, 4).is_err());
        assert_eq!(fs::read(pack)?, bytes);
        Ok(())
    }

    #[test]
    fn invalid_utf8_at_entry_end_cannot_return_a_stalled_page() -> Result<()> {
        let root = tempfile::tempdir()?;
        let path = root.path().join("s.json");
        let mut batch = Batch::new();
        let (id, _) = batch.push("read", "abc你").unwrap();
        let (damaged, _) = batch.push("read", "abc!").unwrap();
        batch.commit(&path)?;
        let pack = &pack_files(&path)?[0];
        let mut bytes = fs::read(pack)?;
        *bytes.last_mut().unwrap() = 0xe4;
        fs::write(pack, &bytes)?;
        assert_eq!(
            page(&path, &id, 0, 4)?,
            Some(json!({"text":"abc","next_offset":3}))
        );
        assert_eq!(
            page(&path, &id, 3, 4)?,
            Some(json!({"text":"你","next_offset":null}))
        );
        assert_eq!(complete(&path, &id, 6)?.as_deref(), Some("abc你"));
        assert!(complete(&path, &damaged, 4).is_err());
        assert!(page(&path, &damaged, 3, 4).is_err());
        assert!(page(&path, &damaged, 0, 4).is_err());
        assert!(search(&path, &damaged, "abc", 0).is_err());
        assert!(tail(&path, &damaged, 4).is_err());
        assert_eq!(fs::read(pack)?, bytes);
        Ok(())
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
