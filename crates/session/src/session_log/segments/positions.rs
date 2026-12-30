//! Disposable byte ranges for immutable blocks. The locked snapshot, not SQLite,
//! authenticates both the source bytes and the offset table.
use super::*;
use rusqlite::{Connection, OpenFlags, params};
pub(super) const NAME: &str = "positions-v1.sqlite";
const MAX_ROWS: usize = 1_000_000;

// Keep at most MAX_ROWS anchors, even for a legacy block made of tiny rows.
// A stride of one preserves the on-disk v1 offset format byte for byte.
fn ranges(raw: &[u8], count: usize) -> Result<Vec<u8>> {
    use serde::de::{Error, SeqAccess, Visitor};
    struct Anchors {
        base: usize,
        count: usize,
    }
    impl<'de> Visitor<'de> for Anchors {
        type Value = Vec<u8>;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("a message array")
        }
        fn visit_seq<S: SeqAccess<'de>>(self, mut seq: S) -> Result<Self::Value, S::Error> {
            let stride = self.count.div_ceil(MAX_ROWS);
            let mut table = Vec::with_capacity(self.count.div_ceil(stride) * 8);
            let mut n = 0usize;
            while let Some(row) = seq.next_element::<&serde_json::value::RawValue>()? {
                if n == self.count {
                    return Err(S::Error::custom("excess segment rows"));
                }
                if n.is_multiple_of(stride) {
                    let text = row.get();
                    let start = text.as_ptr() as usize - self.base;
                    table.extend_from_slice(&(start as u32).to_le_bytes());
                    table.extend_from_slice(&((start + text.len()) as u32).to_le_bytes());
                }
                n += 1;
            }
            if n != self.count {
                return Err(S::Error::custom("segment row count mismatch"));
            }
            Ok(table)
        }
    }
    ensure!(count > 0 && raw.len() <= MAX_PART, "invalid segment bounds");
    let mut de = serde_json::Deserializer::from_slice(raw);
    let table = serde::Deserializer::deserialize_seq(
        &mut de,
        Anchors {
            base: raw.as_ptr() as usize,
            count,
        },
    )?;
    de.end()?;
    Ok(table)
}
fn digest(table: &[u8]) -> String {
    format!("{:x}", Sha256::digest(table))
}
pub(super) fn checksum(raw: &[u8], count: usize) -> Result<Option<String>> {
    Ok(Some(digest(&ranges(raw, count)?)))
}

/// The caller holds the session lock. Never mutate the prior index in place.
pub fn rebuild_positions(path: &Path, workspace: &Path) -> Result<usize> {
    let (active, parts) = load_window(path, false, true)?;
    ensure!(
        belongs_to(&active.state, workspace),
        "session workspace mismatch"
    );
    ensure!(
        parts.iter().any(|p| p.positions.is_some()),
        "no eligible sealed blocks; history unchanged"
    );
    let folder = dir(path, false)?;
    let dest = folder.join(NAME);
    if dest.try_exists()? {
        ensure!(
            fs::symlink_metadata(&dest)?.is_file(),
            "invalid position cache"
        );
    }
    let tmp = tempfile::NamedTempFile::new_in(&folder)?;
    let mut db = Connection::open(tmp.path())?;
    db.execute_batch("PRAGMA journal_mode=OFF; PRAGMA temp_store=MEMORY; CREATE TABLE spans(hash TEXT PRIMARY KEY, offsets BLOB NOT NULL, raw_size INTEGER NOT NULL, checksum TEXT NOT NULL, row_count INTEGER NOT NULL) WITHOUT ROWID;")?;
    let tx = db.transaction()?;
    let mut built = 0;
    for part in parts {
        let Some(expected) = &part.positions else {
            continue;
        };
        // Deduplicate decompression, never the manifest checks. Fetch only
        // metadata, not the potentially multi-megabyte offset table.
        use rusqlite::OptionalExtension;
        let prior = tx
            .query_row(
                "SELECT raw_size, row_count, checksum FROM spans WHERE hash=?1",
                [&part.hash],
                |r| {
                    Ok((
                        r.get::<_, usize>(0)?,
                        r.get::<_, usize>(1)?,
                        r.get::<_, String>(2)?,
                    ))
                },
            )
            .optional()?;
        if let Some((size, count, checksum)) = prior {
            ensure!(
                size == part.size && count == part.count && checksum == *expected,
                "conflicting segment metadata"
            );
            continue;
        }
        let table = ranges(&part.read(path)?, part.count)?;
        ensure!(digest(&table) == *expected, "position checksum mismatch");
        tx.execute(
            "INSERT INTO spans VALUES(?1,?2,?3,?4,?5)",
            params![part.hash, table, part.size, expected, part.count],
        )?;
        built += 1;
    }
    tx.commit()?;
    db.close().map_err(|(_, err)| err)?;
    tmp.as_file().sync_all()?;
    tmp.persist(&dest)?;
    sync_parent(&dest)?;
    Ok(built)
}

pub(super) fn open(path: &Path) -> Result<Connection> {
    let file = dir(path, false)?.join(NAME);
    ensure!(
        fs::symlink_metadata(&file)?.is_file(),
        "invalid position cache"
    );
    let db = Connection::open_with_flags(
        file,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    db.busy_timeout(std::time::Duration::ZERO)?;
    db.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA query_only=ON;")?;
    ensure!(
        db.query_row(
            "SELECT type FROM sqlite_schema WHERE name='spans'",
            [],
            |r| r.get::<_, String>(0)
        )? == "table",
        "invalid cache schema"
    );
    Ok(db)
}

fn offsets(db: &Connection, part: &Part) -> Result<Vec<u8>> {
    let expected = part.positions.as_ref().context("legacy block")?;
    // Dense v1 caches have no row_count column. Sparse anchor counts alone
    // cannot distinguish adjacent lengths, so require an exact match there.
    let stride = part.count.div_ceil(MAX_ROWS);
    let bytes = part.count.div_ceil(stride) * 8;
    let table: Vec<u8> = if stride == 1 {
        db.query_row(
            "SELECT offsets FROM spans WHERE hash=?1 AND length(offsets)=?2",
            params![part.hash, bytes],
            |r| r.get(0),
        )?
    } else {
        db.query_row(
            "SELECT offsets FROM spans WHERE hash=?1 AND length(offsets)=?2 AND row_count=?3",
            params![part.hash, bytes, part.count],
            |r| r.get(0),
        )?
    };
    ensure!(
        table.len() == bytes && digest(&table) == *expected,
        "invalid position cache"
    );
    Ok(table)
}

// Keep only the verified bytes and one bounded table. No persistent cache
// is required; missing, obsolete and corrupt tables are rebuilt in memory.
pub(super) struct Block {
    raw: Vec<u8>,
    table: Vec<u8>,
    stride: usize,
}
impl Block {
    pub(super) fn load(path: &Path, part: &Part) -> Result<Self> {
        Self::with_cache(path, part, &std::cell::OnceCell::new())
    }
    // Full verification must derive row boundaries independently of SQLite,
    // even if the cached table matches the manifest's position digest.
    pub(super) fn verify(path: &Path, part: &Part) -> Result<Self> {
        let raw = part.read(path)?;
        let table = ranges(&raw, part.count)?;
        if let Some(expected) = &part.positions {
            ensure!(digest(&table) == *expected, "position checksum mismatch");
        }
        Ok(Self {
            raw,
            table,
            stride: part.count.div_ceil(MAX_ROWS),
        })
    }
    pub(super) fn with_cache(
        path: &Path,
        part: &Part,
        cache: &std::cell::OnceCell<Option<Connection>>,
    ) -> Result<Self> {
        let raw = part.read(path)?;
        let table = match part
            .positions
            .as_ref()
            .and_then(|_| cache.get_or_init(|| open(path).ok()).as_ref())
            .and_then(|db| offsets(db, part).ok())
        {
            Some(table) => table,
            None => ranges(&raw, part.count)?,
        };
        Ok(Self {
            raw,
            table,
            stride: part.count.div_ceil(MAX_ROWS),
        })
    }
    pub(super) fn read(&self, i: usize) -> Result<Value> {
        let mut result = None;
        self.visit(i..i + 1, |_, row| {
            result = Some(row);
            Ok(true)
        })?;
        result.context("missing row")
    }

    pub(super) fn visit(
        &self,
        range: std::ops::Range<usize>,
        mut visit: impl FnMut(usize, Value) -> Result<bool>,
    ) -> Result<bool> {
        // Dense tables retain per-row bounds checks. For sparse tables only
        // the first anchor can precede the requested window.
        let mut tail: &[u8] = &[];
        for i in range.start / self.stride * self.stride..range.end {
            if i % self.stride == 0 {
                let index = i / self.stride * 8;
                let bytes = self.table.get(index..index + 8).context("missing anchor")?;
                let start = u32::from_le_bytes(bytes[..4].try_into()?) as usize;
                let end = u32::from_le_bytes(bytes[4..].try_into()?) as usize;
                let selected = self.raw.get(start..end).context("invalid row bounds")?;
                tail = &self.raw[end..];
                if i >= range.start && !visit(i, serde_json::from_slice(selected)?)? {
                    return Ok(false);
                }
            } else {
                let comma = tail
                    .iter()
                    .position(|b| *b == b',')
                    .context("missing separator")?;
                let de = serde_json::Deserializer::from_slice(&tail[comma + 1..]);
                if i < range.start {
                    let mut skipped = de.into_iter::<&serde_json::value::RawValue>();
                    skipped.next().context("missing row")??;
                    tail = &tail[comma + 1 + skipped.byte_offset()..];
                    continue;
                }
                let mut rows = de.into_iter::<Value>();
                let row = rows.next().context("missing row")??;
                tail = &tail[comma + 1 + rows.byte_offset()..];
                if !visit(i, row)? {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }
}

#[test]
fn positions_rebuild_and_fallback() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let canonical = dunce::canonicalize(tmp.path())?;
    let root = canonical.as_path();
    let path = root.join("page.json");
    let mut writer = Writer::open_for_turn(&path, root)?;
    let tail = json!({"role":"user","content":"tail"});
    writer.commit(std::slice::from_ref(&tail), &Value::Null)?;
    let mut state = writer.state().clone();
    drop(writer);
    let rows = (0..100)
        .map(|i| json!({"role":"user", "content":format!("中文 secret-body-{i}\n\"")}))
        .collect::<Vec<_>>();
    let part = Part::save(&path, &rows)?;
    let mut old = part.clone();
    old.positions = None;
    state["version"] = json!(2);
    state["segments"] = json!([old, part, part]);
    state["messages"] = json!([tail]);
    let snapshot = serde_json::to_vec(&state)?;
    fs::write(&path, &snapshot)?;
    let check = || -> Result<()> {
        let checkpoint = Checkpoint::open(&path, root)?;
        for i in [299, 0, 100, 300, 199] {
            assert_eq!(
                checkpoint.read(i)?,
                if i == 300 {
                    tail.clone()
                } else {
                    rows[i % 100].clone()
                }
            );
        }
        let mut results = Vec::new();
        assert_eq!(
            visit_history(&path, root, 199, 3, |i, v| {
                results.push((i, v.clone()));
                Ok(())
            })?,
            301
        );
        assert_eq!(
            results,
            vec![
                (199, rows[99].clone()),
                (200, rows[0].clone()),
                (201, rows[1].clone())
            ]
        );
        Ok(())
    };
    check()?;
    assert!(rebuild_positions(&path, &root.join("other")).is_err());
    assert_eq!(rebuild_positions(&path, root)?, 1);
    let file = dir(&path, false)?.join(NAME);
    let data = fs::read(&file)?;
    for (field, invalid) in [
        ("positions", json!("0".repeat(64))),
        ("count", json!(part.count - 1)),
        ("size", json!(part.size - 1)),
    ] {
        let mut bad = state.clone();
        bad["segments"][2][field] = invalid;
        let bytes = serde_json::to_vec(&bad)?;
        fs::write(&path, &bytes)?;
        let error = rebuild_positions(&path, root).unwrap_err();
        assert!(
            error.to_string().contains("conflicting segment metadata"),
            "{error}"
        );
        assert_eq!(fs::read(&file)?, data);
        assert_eq!(fs::read(&path)?, bytes);
    }
    fs::write(&path, &snapshot)?;

    // A valid digest over an invalid table must not hide a missing row.
    let mut duplicates = offsets(&open(&path)?, &part)?;
    duplicates.copy_within(0..8, 8);
    let mut altered = state.clone();
    altered["segments"][1]["positions"] = json!(digest(&duplicates));
    let changed = serde_json::to_vec(&altered)?;
    fs::write(&path, &changed)?;
    let verify = || visit_history(&path, root, 0, usize::MAX, |_, _| Ok(()));
    assert!(verify().is_err());
    Connection::open(&file)?.execute("UPDATE spans SET offsets=?1", [&duplicates])?;
    let corrupt = fs::read(&file)?;
    let err = verify().unwrap_err();
    assert!(err.to_string().contains("position checksum mismatch"));
    assert_eq!(fs::read(&path)?, changed);
    assert_eq!(fs::read(&file)?, corrupt);
    fs::write(&path, &snapshot)?;
    assert_eq!(verify()?, 301);
    assert_eq!(fs::read(&file)?, corrupt);
    fs::write(&file, &data)?;
    assert_eq!(verify()?, 301);
    assert!(!data.windows(11).any(|s| s == b"secret-body"));
    assert_eq!(
        (33..35)
            .map(|i| Block::load(&path, &part)?.read(i))
            .collect::<Result<Vec<_>>>()?,
        rows[33..35]
    );
    check()?;
    Connection::open(&file)?.execute("UPDATE spans SET offsets=zeroblob(800)", [])?;
    assert!(offsets(&open(&path)?, &part).is_err());
    check()?;
    Connection::open(&file)?.execute("DELETE FROM spans", [])?;
    assert!(offsets(&open(&path)?, &part).is_err());
    check()?;
    fs::write(&file, b"corrupt")?;
    check()?;
    assert_eq!(rebuild_positions(&path, root)?, 1);
    let prior = fs::read(&file)?;
    let block = dir(&path, false)?.join(format!("{}.zst", part.hash));
    fs::write(block, b"bad")?;
    assert!(rebuild_positions(&path, root).is_err());
    assert_eq!(fs::read(&file)?, prior);
    assert!(check().is_err());
    assert_eq!(fs::read(&path)?, snapshot);
    remove_segments(&path)?;
    assert!(!file.exists());
    Ok(())
}

#[test]
fn oversized_legacy_checkpoint_keeps_count_guard() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("legacy.json");
    let mut rows = vec![Value::Null; MAX_ROWS + 2];
    rows[MAX_ROWS + 1] = json!({"text":"a,b", "parts":[1,2]});
    let mut part = Part::save(&path, &rows)?;
    let block = Block::load(&path, &part)?;
    assert_eq!(block.read(MAX_ROWS + 1)?, rows[MAX_ROWS + 1]);
    assert!(block.table.len() <= MAX_ROWS * 8);
    assert!(ranges(b"{}", 1).is_err());
    assert!(ranges(b"[]", 0).is_err());
    let raw = br#"[0 , {"parts":[1,2],"text":"a,b"} ,
 3]"#
    .to_vec();
    let mut sparse = Block {
        table: ranges(&raw, 3)?[..8].to_vec(),
        raw,
        stride: 3,
    };
    assert_eq!(sparse.read(2)?, json!(3));
    // Skipped JSON need not fit serde_json::Value (e.g. legacy huge numbers).
    let raw = b"[0,1e999,3]".to_vec();
    let legacy = Block {
        table: ranges(&raw, 3)?[..8].to_vec(),
        raw,
        stride: 3,
    };
    assert_eq!(legacy.read(2)?, json!(3));
    assert!(legacy.read(1).is_err());
    let mut seen = Vec::new();
    assert!(sparse.visit(1..3, |i, v| {
        seen.push((i, v.clone()));
        Ok(true)
    })?);
    assert_eq!(
        seen,
        [(1, json!({"parts":[1,2],"text":"a,b"})), (2, json!(3))]
    );
    assert!(!sparse.visit(0..3, |i, _| {
        assert_eq!(i, 0);
        Ok(false)
    })?);
    assert!(sparse.visit(2..3, |_, _| anyhow::bail!("stop")).is_err());
    assert!(sparse.visit(1..4, |_, _| Ok(true)).is_err());
    assert!(!sparse.visit(1..3, |_, _| Ok(false))?);
    let mut count = 0;
    assert!(block.visit(MAX_ROWS - 3..MAX_ROWS + 2, |i, v| {
        assert_eq!(v, rows[i]);
        count += 1;
        Ok(true)
    })?);
    assert_eq!(count, 5);
    sparse.table[4..8].copy_from_slice(&u32::MAX.to_le_bytes());
    assert!(sparse.read(0).is_err());
    assert!(ranges(b"[1] trailing", 1).is_err());
    // The original legacy path must also work without any manifest digest.
    part.positions = None;
    assert!(Block::verify(&path, &part).is_ok());
    assert_eq!(Block::load(&path, &part)?.read(MAX_ROWS)?, Value::Null);
    part.count += 1;
    assert!(Block::load(&path, &part).is_err());
    part.count = 1;
    assert!(Block::load(&path, &part).is_err());
    Ok(())
}

#[test]
fn sparse_index_checks_exact_count_even_with_the_same_anchor_count() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = dunce::canonicalize(tmp.path())?;
    let path = root.join("sparse.json");
    let mut state = Writer::open_for_turn(&path, &root)?.state().clone();
    let count = MAX_ROWS + 2;
    let mut rows = vec![Value::Null; count];
    rows[count - 1] = json!({"content":"last"});
    let part = Part::save(&path, &rows)?;
    assert!(part.positions.is_some());
    drop(rows);
    state["version"] = json!(2);
    state["segments"] = json!([part, part]);
    let snapshot = serde_json::to_vec(&state)?;
    fs::write(&path, &snapshot)?;
    assert_eq!(rebuild_positions(&path, &root)?, 1);
    let db = open(&path)?;
    assert_eq!(offsets(&db, &part)?.len(), count / 2 * 8);
    let read = || Block::load(&path, &part)?.read(count - 1);
    assert_eq!(read()?["content"], "last");
    let mut bad = part.clone();
    bad.count -= 1;
    assert!(offsets(&db, &bad).is_err());
    drop(db);
    let file = dir(&path, false)?.join(NAME);
    let before = fs::read(&file)?;
    state["segments"][1] = json!(bad);
    fs::write(&path, serde_json::to_vec(&state)?)?;
    assert!(
        rebuild_positions(&path, &root)
            .unwrap_err()
            .to_string()
            .contains("conflicting segment metadata")
    );
    assert_eq!(fs::read(&file)?, before);
    fs::write(&path, &snapshot)?;
    Connection::open(&file)?.execute("UPDATE spans SET offsets=zeroblob(length(offsets))", [])?;
    assert!(offsets(&open(&path)?, &part).is_err());
    assert_eq!(read()?["content"], "last");
    assert_eq!(fs::read(&path)?, snapshot);
    Ok(())
}
