//! Immutable content-addressed message arrays. The snapshot is the only commit point.
use super::*;
mod positions;
pub use positions::rebuild_positions;
const TARGET: usize = 16 * 1024 * 1024;
const MAX_PART: usize = SNAPSHOT_MAX;
// Full-history consumers still allocate JSON values. Bound expansion independently of disk size.
pub const FULL_MAX: usize = 512 * 1024 * 1024;
#[derive(Serialize, Deserialize, Clone, PartialEq)]
pub(super) struct Part {
    hash: String,
    size: usize,
    pub count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    positions: Option<String>,
}
fn directory(path: &Path) -> Result<PathBuf> {
    let mut name = path
        .file_name()
        .context("missing session name")?
        .to_os_string();
    name.push(".segments");
    Ok(path.with_file_name(name))
}
fn dir(path: &Path, create: bool) -> Result<PathBuf> {
    let d = directory(path)?;
    if create && !d.try_exists()? {
        create_private_dir(&d)?;
    }
    ensure!(
        fs::symlink_metadata(&d)?.is_dir(),
        "invalid session segment directory"
    );
    Ok(d)
}
pub(super) fn validate(version: u64, parts: &[Part]) -> Result<usize> {
    ensure!(
        (version == 1 && parts.is_empty()) || (version == 2 && !parts.is_empty()),
        "invalid segmented snapshot version"
    );
    let mut total = 0usize;
    let mut count = 0usize;
    for p in parts {
        ensure!(
            p.hash.len() == 64
                && p.hash.bytes().all(|b| b.is_ascii_hexdigit())
                && (1..=MAX_PART).contains(&p.size)
                && p.count > 0
                && p.count <= p.size,
            "invalid session segment"
        );
        total = total.checked_add(p.size).context("segment size overflow")?;
        count = count
            .checked_add(p.count)
            .context("segment count overflow")?;
    }

    Ok(total)
}
#[cfg(test)]
thread_local! { static BLOCK_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) }; }
impl Part {
    pub fn read(&self, path: &Path) -> Result<Vec<u8>> {
        #[cfg(test)]
        BLOCK_READS.with(|n| n.set(n.get() + 1));
        let file = dir(path, false)?.join(format!("{}.zst", self.hash));
        let compressed = bytes(&file, self.size + 1024 * 1024)?;
        let mut reader = zstd::stream::read::Decoder::new(&compressed[..])?;
        reader.window_log_max(27)?;
        let mut data = Vec::new();
        reader.take(self.size as u64 + 1).read_to_end(&mut data)?;
        ensure!(
            data.len() == self.size && format!("{:x}", Sha256::digest(&data)) == self.hash,
            "session segment checksum mismatch"
        );
        Ok(data)
    }
    fn save(path: &Path, rows: &[Value]) -> Result<Self> {
        let data = serde_json::to_vec(rows)?;
        ensure!(
            data.len() <= MAX_PART,
            "individual session message exceeds segment limit"
        );
        let part = Self {
            hash: format!("{:x}", Sha256::digest(&data)),
            size: data.len(),
            count: rows.len(),
            positions: positions::checksum(&data, rows.len())?,
        };
        let d = dir(path, true)?;
        let dest = d.join(format!("{}.zst", part.hash));
        if !dest.try_exists()? {
            let mut tmp = tempfile::NamedTempFile::new_in(&d)?;
            zstd::stream::copy_encode(&data[..], &mut tmp, 3)?;
            tmp.as_file().sync_all()?;
            tmp.persist_noclobber(&dest)?;
            sync_parent(&dest)?;
        }
        ensure!(
            part.read(path)? == data,
            "session segment verification failed"
        );
        Ok(part)
    }
}
// Preserve both files from the same locked generation before upgrading v1.
fn backup(path: &Path) -> Result<()> {
    if !path.try_exists()? {
        return Ok(());
    }
    let d = dir(path, true)?;
    let dst = d.join("original");
    if dst.try_exists()? {
        ensure!(
            fs::symlink_metadata(dst)?.is_dir(),
            "invalid original snapshot directory"
        );
        return Ok(());
    }
    let tmp = tempfile::tempdir_in(&d)?;
    let copy = |src: &Path, limit| -> Result<()> {
        let data = bytes(src, limit)?;
        let out = tmp
            .path()
            .join(src.file_name().context("missing filename")?);
        let mut file = File::create_new(&out)?;
        file.write_all(&data)?;
        file.sync_all()?;
        ensure!(
            bytes(&out, limit)? == data,
            "session backup failed verification"
        );
        Ok(())
    };
    #[derive(Deserialize)]
    struct Prior {
        version: u64,
        log_generation: Option<String>,
    }
    let prior: Prior = serde_json::from_slice(&bytes(path, SNAPSHOT_MAX)?)?;
    if prior.version == 2 {
        return Ok(());
    }
    copy(path, SNAPSHOT_MAX)?;
    if let Some(id) = prior.log_generation {
        copy(&log_path(path, &id)?, LOG_MAX)?;
    }
    sync_parent(&tmp.path().join("snapshot"))?;
    fs::rename(tmp.path(), &dst)?;
    sync_parent(&dst)
}
pub fn split(path: &Path, state: &mut Value) -> Result<()> {
    ensure!(
        state["version"] == 1 && state.get("segments").is_none(),
        "expected a complete v1 checkpoint"
    );
    extend(path, state, Vec::new())
}

pub(super) fn extend(path: &Path, state: &mut Value, mut parts: Vec<Part>) -> Result<()> {
    let rows = state["messages"]
        .as_array_mut()
        .context("missing messages")?;
    let mut start = 0;
    let mut size = 1;
    let mut ranges = Vec::new();
    let mut total = 0;
    for (i, row) in rows.iter().enumerate() {
        let len = message_len(row);
        if size + len > TARGET && i > start && row["role"] != "tool" {
            ranges.push(start..i);
            start = i;
            size = 1;
        }
        size += len;
        total += len;
    }
    if !ranges.is_empty() && total >= 2 * TARGET {
        if parts.is_empty() {
            backup(path)?;
        }
        for range in ranges {
            parts.push(Part::save(path, &rows[range])?);
        }
        rows.drain(..start);
    }
    if parts.is_empty() {
        return Ok(());
    }
    validate(2, &parts)?;
    state["version"] = json!(2);
    state["segments"] = serde_json::to_value(parts)?;
    Ok(())
}
pub(super) fn expand(path: &Path, state: &mut Value) -> Result<()> {
    if state["version"] != 2 {
        ensure!(
            state.get("segments").is_none(),
            "unexpected archive references"
        );
        return Ok(());
    }
    let parts: Vec<Part> = serde_json::from_value(state["segments"].take())?;
    ensure!(
        validate(2, &parts)? <= FULL_MAX,
        "full-history operation exceeds memory guard; use paged history"
    );
    let mut rows = Vec::new();
    for part in parts {
        let chunk: Vec<Value> = serde_json::from_slice(&part.read(path)?)?;
        ensure!(chunk.len() == part.count, "session segment count mismatch");
        rows.extend(chunk);
    }
    rows.append(
        state["messages"]
            .as_array_mut()
            .context("missing active messages")?,
    );
    state["messages"] = Value::Array(rows);
    state.as_object_mut().unwrap().remove("segments");
    state["version"] = json!(1);
    Ok(())
}

// Only remove recognized archive files on explicit session deletion.
pub fn remove_segments(path: &Path) -> Result<()> {
    let d = directory(path)?;
    if !d.try_exists()? {
        return Ok(());
    }
    let d = dir(path, false)?;
    let original = d.join("original");
    if original.try_exists()? {
        ensure!(
            fs::symlink_metadata(&original)?.is_dir(),
            "invalid original snapshot directory"
        );
        let file = original.join(path.file_name().context("missing session name")?);
        if file.try_exists()? {
            let state: Value = serde_json::from_slice(&bytes(&file, SNAPSHOT_MAX)?)?;
            if let Some(id) = state["log_generation"].as_str() {
                let log = log_path(&file, id)?;
                if log.try_exists()? {
                    fs::remove_file(log)?;
                }
            }
            fs::remove_file(file)?;
        }
        fs::remove_dir(original)?;
    }
    for entry in fs::read_dir(&d)? {
        let entry = entry?;
        let name = entry.file_name();
        if entry.file_type()?.is_file()
            && (name == positions::NAME
                || name
                    .to_str()
                    .and_then(|n| n.strip_suffix(".zst"))
                    .is_some_and(|hash| {
                        hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit())
                    }))
        {
            fs::remove_file(entry.path())?;
        }
    }
    fs::remove_dir(d)?;
    Ok(())
}

#[test]
fn migrate_with_journal_past_128_mib_and_fail_closed() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("test.json");
    let mut history = vec![json!({"role":"user","content":"first"})];
    let mut writer = Writer::open(&path, tmp.path())?;
    writer.commit(&history, &Value::Null)?;
    writer.record_turn(&json!({"resources":{"requests":1}}), None)?;
    let before = inspect(&path)?;
    for i in 0..130 {
        history.push(json!({"role":"user","content":format!("{i}:{}","x".repeat(1024*1024))}));
    }
    writer.commit(&history, &json!({"1":"fold"}))?;
    drop(writer);
    let archive = dir(&path, false)?;
    assert_eq!(inspect(&archive.join("original/test.json"))?, before);
    let active = bytes(&path, SNAPSHOT_MAX)?;
    assert!(active.len() < TARGET);
    let manifest: Value = serde_json::from_slice(&active)?;
    let parts = manifest["segments"].as_array().unwrap();
    eprintln!(
        "segments={} active={} messages={}",
        parts.len(),
        active.len(),
        history.len()
    );
    assert!(parts.len() >= 8);
    let mut writer = Writer::open_for_turn(&path, tmp.path())?;
    history.push(json!({"role":"assistant","content":"last"}));
    writer.commit(&history, &json!({"1":"fold"}))?;
    drop(writer);
    let after = inspect(&path)?;
    assert_eq!(after["messages"].as_array().unwrap(), &history);
    assert_eq!(after["session_meter"], before["session_meter"]);
    assert_eq!(after["context_folds"]["1"], "fold");
    drop(after);
    let idx = index::Index::build(&path, tmp.path())?;
    for pos in [0, 32, 129, 131] {
        assert_eq!(idx.read(pos)?, history[pos]);
    }
    let blob = archive.join(format!("{}.zst", parts[0]["hash"].as_str().unwrap()));
    fs::write(&blob, b"truncated")?;
    assert!(Writer::open(&path, tmp.path()).is_err());
    assert!(index::Index::build(&path, tmp.path()).is_err());
    assert_eq!(bytes(&path, SNAPSHOT_MAX)?, active);
    assert_eq!(inspect(&archive.join("original/test.json"))?, before);
    fs::remove_file(&path)?;
    remove_segments(&path)?;
    assert!(!archive.exists());
    Ok(())
}

/// Checkpoint reader for reverse walks. Keep only the active journal and one
/// archive block, never an offset table for every historical message.
pub struct Checkpoint<'a> {
    path: &'a Path,
    ends: Vec<(usize, Part)>,
    runs: Vec<(usize, uuid::Uuid)>,
    active: Vec<Value>,
    size: usize,
    cache: std::cell::RefCell<Option<(usize, positions::Block)>>,
    pub interrupted: bool,
}
impl<'a> Checkpoint<'a> {
    pub fn open(path: &'a Path, workspace: &Path) -> Result<Self> {
        let (mut loaded, parts) = load_window(path, false, true)?;
        ensure!(
            belongs_to(&loaded.state, workspace),
            "session workspace mismatch"
        );
        let interrupted = !loaded.state["journal"].is_null();
        let active = std::mem::take(
            loaded.state["messages"]
                .as_array_mut()
                .context("missing active history")?,
        );
        let mut size = 0usize;
        let mut ends = Vec::with_capacity(parts.len());
        for part in parts {
            size = size
                .checked_add(part.count)
                .context("history length overflow")?;
            ends.push((size, part));
        }
        size = size
            .checked_add(active.len())
            .context("history length overflow")?;
        let runs: Vec<(usize, uuid::Uuid)> = loaded
            .state
            .as_object_mut()
            .context("missing checkpoint")?
            .remove("message_runs")
            .map(serde_json::from_value)
            .transpose()?
            .unwrap_or_default();
        ensure!(
            runs.windows(2).all(|pair| pair[0].0 < pair[1].0)
                && runs.last().is_none_or(|r| r.0 <= size),
            "invalid checkpoint message IDs"
        );
        Ok(Self {
            path,
            runs,
            ends,
            active,
            size,
            cache: Default::default(),
            interrupted,
        })
    }
    pub fn message_id(&self, n: usize) -> Option<String> {
        super::index::position_id(&self.runs, self.size, n)
    }
    pub fn len(&self) -> usize {
        self.size
    }
    pub fn is_empty(&self) -> bool {
        self.size == 0
    }
    pub fn read(&self, pos: usize) -> Result<Value> {
        ensure!(pos < self.size, "invalid checkpoint position");
        let base = self.size - self.active.len();
        if pos >= base {
            return Ok(self.active[pos - base].clone());
        }
        let idx = self.ends.partition_point(|(end, _)| *end <= pos);
        let (end, part) = &self.ends[idx];
        let mut cache = self.cache.borrow_mut();
        // The locked snapshot can reference the same immutable blob at many
        // logical offsets. Never share a decode across different metadata.
        if cache
            .as_ref()
            .is_none_or(|(id, _)| *id != idx && self.ends[*id].1 != *part)
        {
            *cache = None;
            *cache = Some((idx, positions::Block::load(self.path, part)?));
        }
        cache
            .as_ref()
            .context("missing checkpoint segment")?
            .1
            .read(pos - (end - part.count))
    }
}

/// Stream selected rows from a locked generation. Never read an unrelated archive body.
/// The cursor is a zero-based absolute message position, not a byte offset.
pub fn visit_history(
    path: &Path,
    workspace: &Path,
    start: usize,
    limit: usize,
    mut visit: impl FnMut(usize, &Value) -> Result<()>,
) -> Result<usize> {
    visit_history_until(path, workspace, start, limit, |pos, row| {
        visit(pos, row)?;
        Ok(true)
    })
}

/// Returning false stops decoding immediately. The total includes unvisited
/// entries from the manifest and does not attest to their integrity.
/// A full scan (0, usize::MAX) rederives offsets for each visited block.
pub fn visit_history_until(
    path: &Path,
    workspace: &Path,
    start: usize,
    limit: usize,
    mut visit: impl FnMut(usize, &Value) -> Result<bool>,
) -> Result<usize> {
    let (active, parts) = load_window(path, false, true)?;
    ensure!(
        belongs_to(&active.state, workspace),
        "session workspace mismatch"
    );
    let stop = start.saturating_add(limit);
    let mut offset = 0usize;
    let cache = std::cell::OnceCell::new();
    let mut more = limit > 0;
    for part in parts {
        let end = offset
            .checked_add(part.count)
            .context("history length overflow")?;
        if more && offset < stop && end > start {
            let block = if start == 0 && limit == usize::MAX {
                positions::Block::verify(path, &part)?
            } else {
                positions::Block::with_cache(path, &part, &cache)?
            };
            let range = start.saturating_sub(offset)..(stop - offset).min(part.count);
            more = block.visit(range, |i, row| visit(offset + i, &row))?;
        }
        offset = end;
    }
    let tail = active.state["messages"]
        .as_array()
        .context("missing active history")?;
    if more {
        let lo = start.saturating_sub(offset).min(tail.len());
        let hi = stop.saturating_sub(offset).min(tail.len());
        for (i, row) in tail[lo..hi].iter().enumerate() {
            if !visit(offset + lo + i, row)? {
                break;
            }
        }
    }
    offset
        .checked_add(tail.len())
        .context("history length overflow")
}

#[test]
fn large_logical_history_keeps_prefix_out_of_rotation() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let path = root.join("test.json");
    let mut writer = Writer::open_for_turn(&path, root)?;
    let system = json!({"role":"system","content":"original"});
    let user = json!({"role":"user","content":"last"});
    writer.commit(&[system.clone(), user.clone()], &Value::Null)?;
    let mut state = writer.state().clone();
    drop(writer);
    // Repeated content is stored once. Exercise >100 GiB of logical history without filling disk.
    let row = json!({"role":"user","content":"q".repeat(10240)});
    let block = Part::save(&path, &vec![row.clone(); 1024])?;
    let first = Part::save(&path, std::slice::from_ref(&system))?;
    let mut parts = vec![first];
    parts.extend(std::iter::repeat_n(block.clone(), 10240));
    let total = validate(2, &parts)?;
    let n = 1 + 10240 * 1024;
    state["version"] = json!(2);
    state["segments"] = serde_json::to_value(&parts)?;
    state["messages"] = json!([user]);
    fs::write(&path, serde_json::to_vec(&state)?)?;
    let (loaded, _) = load_window(&path, false, true)?;
    let mut writer = Writer {
        path: path.clone(),
        loaded,
        hidden: n,
        lazy_images: true,
        poisoned: false,
        seal: None,
        image_refs: Default::default(),
        message_bytes: total + message_len(&user),
        rewind_turn: uuid::Uuid::new_v4(),
        rewind_index: 0,
        fault: None,
    };
    let digest = "a".repeat(64);
    writer.seal_working_copy(digest.clone());
    writer.record_turn(&json!({"resources":{"requests":1}}), None)?;
    drop(writer);
    let mut writer =
        Writer::resume_suffix(&path, root, &digest).context("large history seal missing")?;
    assert_eq!(writer.hidden_rows(), n);
    let tail = json!({"role":"user","content":"z".repeat(LOG_TARGET+1)});
    writer.commit(&[system, tail.clone()], &Value::Null)?;
    writer.seal_working_copy(digest.clone());
    writer.record_turn(&json!({"resources":{"requests":1}}), None)?;
    drop(writer);
    assert_eq!(
        Writer::resume_suffix(&path, root, &digest)
            .unwrap()
            .hidden_rows(),
        n + 1
    );
    let mut seen = Vec::new();
    let count = visit_history(&path, root, n - 1, 3, |_, v| {
        seen.push(v.clone());
        Ok(())
    })?;
    let checkpoint = Checkpoint::open(&path, root)?;
    assert_eq!(checkpoint.len(), n + 2);
    assert!(!checkpoint.interrupted);
    assert!(checkpoint.read(n + 2).is_err());
    assert!(Checkpoint::open(&path, &root.join("wrong")).is_err());
    for (pos, value) in (n - 1..n + 2).rev().zip(seen.iter().rev()) {
        assert_eq!(&checkpoint.read(pos)?, value);
    }
    assert_eq!(seen, vec![row, user, tail]);
    assert_eq!(count, n + 2);
    assert!(inspect(&path).is_err());
    let physical = fs::metadata(&path)?.len()
        + fs::read_dir(dir(&path, false)?)?
            .map(|e| e.unwrap().metadata().unwrap().len())
            .sum::<u64>();
    eprintln!("logical={total} messages={count} snapshot_and_segments={physical}");
    Ok(())
}

#[test]
fn full_page_stops_before_missing_block_but_verify_fails() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let path = root.join("page.json");
    let mut writer = Writer::open_for_turn(&path, root)?;
    let row = json!({"role":"user","content":"match"});
    writer.commit(std::slice::from_ref(&row), &Value::Null)?;
    let mut state = writer.state().clone();
    drop(writer);
    let first = Part::save(&path, &vec![row.clone(); 51])?;
    let mut missing = first.clone();
    missing.hash = "a".repeat(64);
    state["version"] = json!(2);
    state["segments"] = json!([first, missing]);
    state["messages"] = json!([row]);
    fs::write(&path, serde_json::to_vec(&state)?)?;
    let mut seen = Vec::new();
    let total = visit_history_until(&path, root, 0, 4096, |i, _| {
        seen.push(i);
        Ok(seen.len() < 50)
    })?;
    assert_eq!(seen, (0..50).collect::<Vec<_>>());
    assert_eq!(total, 103);
    visit_history(&path, root, 50, 1, |i, _| {
        assert_eq!(i, 50);
        Ok(())
    })?;
    assert!(visit_history(&path, root, 0, usize::MAX, |_, _| Ok(())).is_err());
    Ok(())
}

#[test]
fn checkpoint_dense_block_lookup() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let path = root.join("dense.json");
    let mut writer = Writer::open_for_turn(&path, root)?;
    let tail = json!({"role":"user","content":"tail"});
    writer.commit(std::slice::from_ref(&tail), &Value::Null)?;
    let mut state = writer.state().clone();
    drop(writer);
    // Build the fixture without allocating the full decoded array, so RSS
    // measures the checkpoint reader rather than setup.
    let count = 200_000;
    let raw = format!(
        r#"[{}{{"role":"user","content":"末条"}}]"#,
        r#"{"role":"user","content":"文本"},"#.repeat(count - 1)
    )
    .into_bytes();
    let part = Part {
        hash: format!("{:x}", Sha256::digest(&raw)),
        size: raw.len(),
        count,
        positions: positions::checksum(&raw, count)?,
    };
    let file = dir(&path, true)?.join(format!("{}.zst", part.hash));
    fs::write(&file, zstd::stream::encode_all(raw.as_slice(), 3)?)?;
    eprintln!(
        "messages={count} raw={} stored={}",
        raw.len(),
        file.metadata()?.len()
    );
    drop(raw);
    state["version"] = json!(2);
    state["segments"] = json!([part]);
    let snapshot = serde_json::to_vec(&state)?;
    fs::write(&path, &snapshot)?;
    let mut seen = 0;
    assert_eq!(
        visit_history_until(&path, root, count - 3, 4096, |i, v| {
            assert_eq!(i, count - 3 + seen);
            assert_eq!(v["content"], if i == count - 1 { "末条" } else { "文本" });
            seen += 1;
            Ok(seen < 3)
        })?,
        count + 1
    );
    assert_eq!(seen, 3);
    let mut verified = 0;
    visit_history(&path, root, 0, usize::MAX, |_, _| {
        verified += 1;
        Ok(())
    })?;
    assert_eq!(verified, count + 1);
    let mut last = None;
    visit_history_until(&path, root, count, 1, |i, _| {
        last = Some(i);
        Ok(false)
    })?;
    assert_eq!(last, Some(count));
    assert!(visit_history(&path, root, count - 1, 2, |_, _| bail!("stop")).is_err());
    rebuild_positions(&path, root)?;
    let history = Checkpoint::open(&path, root)?;
    assert_eq!(history.read(count)?, tail);
    assert_eq!(history.read(count - 1)?["content"], "末条");
    for i in (0..count - 1).rev().step_by(101) {
        assert_eq!(history.read(i)?["content"], "文本");
    }
    assert_eq!(fs::read(&path)?, snapshot);
    Ok(())
}

#[test]
fn checkpoint_reuses_only_identical_manifest_entries() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let path = root.join("repeat.json");
    let mut writer = Writer::open_for_turn(&path, root)?;
    let row = json!({"role":"user","content":"first"});
    let last = json!({"role":"user","content":"last"});
    writer.commit(std::slice::from_ref(&row), &Value::Null)?;
    let mut state = writer.state().clone();
    drop(writer);
    let part = Part::save(&path, &[row.clone(), last.clone()])?;
    state["version"] = json!(2);
    state["segments"] = json!(vec![part.clone(); 256]);
    fs::write(&path, serde_json::to_vec(&state)?)?;
    let history = Checkpoint::open(&path, root)?;
    BLOCK_READS.with(|n| n.set(0));
    for i in (0..512).rev() {
        assert_eq!(&history.read(i)?, if i % 2 == 0 { &row } else { &last });
    }
    assert_eq!(BLOCK_READS.with(|n| n.get()), 1);
    BLOCK_READS.with(|n| n.set(0));
    visit_history(&path, root, 0, usize::MAX, |_, _| Ok(()))?;
    assert_eq!(BLOCK_READS.with(|n| n.get()), 256);
    for field in ["count", "size", "hash", "positions"] {
        state["segments"] = json!([part, part]);
        state["segments"][1][field] = match field {
            "count" => json!(1),
            "size" => json!(part.size + 1),
            _ => json!("b".repeat(64)),
        };
        fs::write(&path, serde_json::to_vec(&state)?)?;
        let history = Checkpoint::open(&path, root)?;
        BLOCK_READS.with(|n| n.set(0));
        assert_eq!(history.read(0)?, row);
        let next = history.read(2);
        if field == "positions" {
            assert_eq!(next?, row);
        } else {
            assert!(next.is_err(), "{field}");
        }
        assert_eq!(BLOCK_READS.with(|n| n.get()), 2, "{field}");
        assert!(visit_history(&path, root, 0, usize::MAX, |_, _| Ok(())).is_err());
    }
    Ok(())
}

#[test]
fn checkpoint_validates_message_runs_against_segments_and_tail_before_reading_blocks() -> Result<()>
{
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let path = root.join("runs.json");
    let mut writer = Writer::open_for_turn(&path, root)?;
    let tail = json!({"role":"assistant","content":"tail"});
    writer.commit(std::slice::from_ref(&tail), &Value::Null)?;
    let mut state = writer.state().clone();
    drop(writer);
    let part = Part::save(&path, &[json!({"role":"user","content":"first"})])?;
    state["version"] = json!(2);
    state["segments"] = json!([part]);
    let first = uuid::Uuid::new_v4();
    let next = uuid::Uuid::new_v4();
    state["message_runs"] = json!([[0, first], [1, next]]);
    fs::write(&path, serde_json::to_vec(&state)?)?;
    let history = Checkpoint::open(&path, root)?;
    assert_ne!(history.message_id(0), history.message_id(1));
    assert_eq!(history.message_id(2), None);
    for (a, b) in [(1, 0), (1, 1), (0, 3)] {
        state["message_runs"] = json!([[a, first], [b, next]]);
        let bytes = serde_json::to_vec(&state)?;
        fs::write(&path, &bytes)?;
        BLOCK_READS.with(|n| n.set(0));
        let error = Checkpoint::open(&path, root)
            .err()
            .context("accepted bad run")?;
        assert!(error.to_string().contains("invalid checkpoint message IDs"));
        assert_eq!(BLOCK_READS.with(|n| n.get()), 0);
        assert_eq!(fs::read(&path)?, bytes);
    }
    assert_eq!(history.read(0)?["content"], "first");
    assert_eq!(history.read(1)?, tail);
    Ok(())
}

#[test]
fn malformed_manifests_are_rejected_before_block_io() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("guard.json");
    let good = json!({"hash":"a".repeat(64), "size":12, "count":1});
    let part: Part = serde_json::from_value(good.clone())?;
    assert!(validate(1, std::slice::from_ref(&part)).is_err());
    assert!(validate(2, &[]).is_err());
    assert!(validate(3, &[part]).is_err());
    let mut bad = vec![(2, json!([])), (1, json!([good])), (3, json!([good]))];
    for (field, value) in [
        ("hash", json!("abc")),
        ("hash", json!("z".repeat(64))),
        ("size", json!(0)),
        ("size", json!(MAX_PART + 1)),
        ("count", json!(0)),
        ("count", json!(13)),
    ] {
        let mut part = good.clone();
        part[field] = value;
        bad.push((2, json!([good, part])));
    }
    let mut large = good.clone();
    large["size"] = json!(MAX_PART);
    bad.push((2, json!(vec![large; FULL_MAX / MAX_PART + 1])));
    BLOCK_READS.with(|n| n.set(0));
    for (version, segments) in bad {
        let state = json!({"version":version,"messages":[],"segments":segments});
        let bytes = serde_json::to_vec(&state)?;
        fs::write(&path, &bytes)?;
        assert!(inspect(&path).is_err(), "{state}");
        assert!(split(&path, &mut state.clone()).is_err());
        assert_eq!(fs::read(&path)?, bytes);
    }
    assert_eq!(BLOCK_READS.with(|n| n.get()), 0);
    assert!(!directory(&path)?.try_exists()?);
    Ok(())
}

#[test]
fn migration_backup_is_atomic_preserves_the_original_and_cleans_only_its_copy() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("migrate.json");
    let generation = "a".repeat(32);
    let log = log_path(&path, &generation)?;
    let snapshot =
        serde_json::to_vec(&json!({"version":1,"messages":[],"log_generation":generation}))?;
    let archive = directory(&path)?;
    let original = archive.join("original");
    let saved = original.join("migrate.json");
    let saved_log = log_path(&saved, &generation)?;
    fs::write(&path, &snapshot)?;
    assert!(backup(&path).is_err());
    assert_eq!(fs::read_dir(&archive)?.count(), 0);
    assert_eq!(fs::read(&path)?, snapshot);
    fs::write(&log, b"first")?;
    backup(&path)?;
    fs::write(&log, b"later")?;
    backup(&path)?;
    assert_eq!(fs::read(&saved)?, snapshot);
    assert_eq!(fs::read(&saved_log)?, b"first");
    fs::remove_file(saved_log)?;
    remove_segments(&path)?;
    assert!(!archive.try_exists()?);
    assert_eq!(fs::read(&path)?, snapshot);
    assert_eq!(fs::read(&log)?, b"later");

    fs::write(&path, br#"{"version":1,"messages":[]}"#)?;
    backup(&path)?;
    assert_eq!(fs::read(&saved)?, fs::read(&path)?);
    remove_segments(&path)?;
    fs::create_dir_all(&original)?;
    remove_segments(&path)?;
    assert!(!archive.try_exists()?);
    Ok(())
}

#[test]
fn segment_cleanup_leaves_unrecognized_files_alone() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("cleanup.json");
    let d = dir(&path, true)?;
    let named_dir = d.join(format!("{}.zst", "b".repeat(64)));
    fs::create_dir(&named_dir)?;
    fs::write(named_dir.join("notes"), b"keep")?;
    let unrelated = d.join("manual.zst");
    fs::write(&unrelated, b"keep")?;
    let cache = d.join(positions::NAME);
    fs::write(&cache, b"cache")?;
    let block = d.join(format!("{}.zst", "a".repeat(64)));
    fs::write(&block, b"block")?;
    assert!(remove_segments(&path).is_err());
    assert_eq!(fs::read(unrelated)?, b"keep");
    assert_eq!(fs::read(named_dir.join("notes"))?, b"keep");
    assert!(!cache.exists() && !block.exists());
    Ok(())
}
