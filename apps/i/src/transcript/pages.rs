//! Private accepted state only. The model's editable file stays ordinary JSON.
use super::{MAX, digest, read, replace_snapshot};
use anyhow::{Result, ensure};
use std::{collections::HashSet, fs, path::Path};

const PAGE: usize = 64 * 1024;
const MIN_PAGE: usize = PAGE / 4;
const FIXED: &[u8] = b"{\"accepted_pages_v1\":";
const VARIABLE: &[u8] = b"{\"accepted_pages_v2\":";

// A wrapping left shift forgets older bytes, so an insertion need not
// invalidate every page after it. SHA-256, not this hash, verifies contents.
const GEAR: [u32; 256] = {
    let mut table = [0; 256];
    let mut n = 0;
    let mut x = 0x9e37_79b9u32;
    while n < table.len() {
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        table[n] = x;
        n += 1;
    }
    table
};

fn chunks(mut rest: &[u8]) -> impl Iterator<Item = &[u8]> {
    std::iter::from_fn(move || {
        if rest.is_empty() {
            return None;
        }
        let end = rest.len().min(PAGE);
        let mut size = end;
        if end > MIN_PAGE {
            let mut rolling = 0u32;
            for (offset, byte) in rest[MIN_PAGE - 32..end].iter().enumerate() {
                rolling = rolling.wrapping_mul(2).wrapping_add(GEAR[*byte as usize]);
                if offset >= 31 && rolling & 0x3fff == 0 {
                    size = MIN_PAGE + offset - 31;
                    break;
                }
            }
        }
        let (page, tail) = rest.split_at(size);
        rest = tail;
        Some(page)
    })
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Index {
    #[serde(rename = "accepted_pages_v2", alias = "accepted_pages_v1")]
    keys: Vec<String>,
    bytes: usize,
    hash: String,
}

fn valid_key(key: &str) -> bool {
    key.len() == 64
        && key
            .bytes()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
}

fn load_index(raw: &[u8]) -> Result<Index> {
    let index: Index = serde_json::from_slice(raw)?;
    ensure!(
        (1..=MAX).contains(&index.bytes)
            && (index.bytes.div_ceil(PAGE)..=index.bytes.div_ceil(MIN_PAGE))
                .contains(&index.keys.len())
            && index.keys.iter().all(|s| valid_key(s)),
        "invalid accepted snapshot index"
    );
    Ok(index)
}

fn page(path: &Path) -> Result<Vec<u8>> {
    ensure!(fs::symlink_metadata(path)?.is_file(), "not a regular page");
    i_session::state::read_bounded(path, PAGE)
}

pub(super) fn load(path: &Path) -> Result<Vec<u8>> {
    let raw = read(path)?;
    let fixed = raw.starts_with(FIXED);
    if !fixed && !raw.starts_with(VARIABLE) {
        return Ok(raw);
    }
    let index = load_index(&raw)?;
    let dir = path.with_extension("pages");
    ensure!(
        fs::symlink_metadata(&dir)?.is_dir(),
        "invalid page directory"
    );
    let mut bytes = Vec::with_capacity(index.bytes);
    for key in index.keys {
        let part = page(&dir.join(&key))?;
        let remaining = index.bytes - bytes.len();
        ensure!(
            !part.is_empty()
                && part.len() <= remaining
                && (part.len() == remaining || part.len() >= if fixed { PAGE } else { MIN_PAGE })
                && digest(&part) == key,
            "damaged accepted snapshot page"
        );
        bytes.extend_from_slice(&part);
    }
    ensure!(
        bytes.len() == index.bytes && digest(&bytes) == index.hash,
        "wrong accepted snapshot digest"
    );
    Ok(bytes)
}

pub(super) fn save(path: &Path, bytes: &[u8]) -> Result<usize> {
    ensure!(bytes.len() <= MAX, "accepted snapshot too large");
    let dir = path.with_extension("pages");
    if !dir.try_exists()? {
        // Accept and turn completion may seal the very same projection.
        // Don't rewrite a small snapshot or migrate a large one just to
        // persist identical bytes on volumes without reflinks.
        if fs::symlink_metadata(path).is_ok_and(|m| m.is_file() && m.len() == bytes.len() as u64)
            && read(path).is_ok_and(|current| current == bytes)
        {
            return Ok(0);
        }
        if bytes.len() < 4 * PAGE || !path.try_exists()? {
            return replace_snapshot(path, bytes);
        }
        if let Some(n) = i_session::state::try_replace_cloned(path, bytes)? {
            return Ok(n);
        }
    }
    save_pages(path, bytes)
}

// Under the session writer lock: publish immutable pages first, then replace
// the index. A failed stage leaves the previous generation readable.
fn save_pages(path: &Path, bytes: &[u8]) -> Result<usize> {
    let dir = path.with_extension("pages");
    if !dir.try_exists()? {
        fs::create_dir(&dir)?;
    }
    ensure!(
        fs::symlink_metadata(&dir)?.is_dir(),
        "invalid page directory"
    );
    let mut keys = Vec::new();
    let mut written = 0;
    for chunk in chunks(bytes) {
        let key = digest(chunk);
        let target = dir.join(&key);
        if !page(&target).is_ok_and(|old| old == chunk) {
            // Never follow a link when repairing a corrupt or missing page.
            if target.try_exists()? {
                ensure!(
                    fs::symlink_metadata(&target)?.is_file(),
                    "invalid page target"
                );
            }
            written += replace_snapshot(&target, chunk)?;
        }
        keys.push(key);
    }
    let index = Index {
        keys,
        bytes: bytes.len(),
        hash: digest(bytes),
    };
    let raw = serde_json::to_vec(&index)?;
    if !read(path).is_ok_and(|old| old == raw) {
        written += replace_snapshot(path, &raw)?;
    }
    let keep: HashSet<_> = index.keys.into_iter().collect();
    if let Ok(entries) = fs::read_dir(&dir) {
        for entry in entries.flatten() {
            if let Ok(key) = entry.file_name().into_string()
                && valid_key(&key)
                && !keep.contains(&key)
                && entry.file_type().is_ok_and(|ty| ty.is_file())
                && page(&entry.path()).is_ok_and(|bytes| digest(&bytes) == key)
            {
                let _ = fs::remove_file(entry.path());
            }
        }
    }
    Ok(written)
}

#[test]
fn repeated_seals_skip_writes_and_still_repair_same_size_corruption() -> Result<()> {
    let root = tempfile::tempdir()?;
    for len in [2048, 8 * PAGE] {
        let path = root.path().join(format!("{len}.json"));
        let bytes = vec![b'x'; len];
        assert_eq!(save(&path, &bytes)?, len);
        for _ in 0..16 {
            assert_eq!(save(&path, &bytes)?, 0);
        }
        assert!(!path.with_extension("pages").exists());
        fs::write(&path, vec![b'y'; len])?;
        assert!(save(&path, &bytes)? > 0);
        assert_eq!(load(&path)?, bytes);
    }
    Ok(())
}

#[test]
fn variable_pages_resynchronize_after_insertions_and_load_fixed_indexes() -> Result<()> {
    let root = tempfile::tempdir()?;
    let path = root.path().join("transcript.last_good.json");
    let dir = path.with_extension("pages");
    fs::create_dir(&dir)?;
    let mut seed = 42u32;
    let mut data: Vec<_> = (0..64 * PAGE)
        .map(|_| {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            b'a' + ((seed >> 24) % 26) as u8
        })
        .collect();
    let mut keys = Vec::new();
    for part in data.chunks(PAGE) {
        let key = digest(part);
        fs::write(dir.join(&key), part)?;
        keys.push(key);
    }
    let old = serde_json::json!({"accepted_pages_v1":keys,"bytes":data.len(),"hash":digest(&data)});
    fs::write(&path, serde_json::to_vec(&old)?)?;
    assert_eq!(load(&path)?, data);
    save_pages(&path, &data)?;
    let mut total = 0;
    for i in 0..8 {
        data.splice(i * 128..i * 128, b"inserted".iter().copied());
        data.extend_from_slice(b"tail");
        let written = save_pages(&path, &data)?;
        assert!(written < data.len() / 8, "wrote {written} bytes");
        total += written;
        assert_eq!(load(&path)?, data);
    }
    eprintln!(
        "8 updates: {total} staged bytes, {} snapshot bytes",
        data.len()
    );
    assert_eq!(save_pages(&path, &data)?, 0);
    Ok(())
}

#[test]
fn no_clone_sparse_edits_and_recovery() -> Result<()> {
    let root = tempfile::tempdir()?;
    let path = root.path().join("transcript.last_good.json");
    let mut data = vec![b'x'; 16 * PAGE];
    for (n, chunk) in data.chunks_mut(PAGE).enumerate() {
        chunk[0] = n as u8;
    }
    replace_snapshot(&path, &data)?;
    assert_eq!(load(&path)?, data);
    save_pages(&path, &data)?;
    assert_eq!(save_pages(&path, &data)?, 0);
    for i in 1..=12 {
        data[8] = i;
        data.extend_from_slice(&[i; 64]);
        assert!(save_pages(&path, &data)? < 2 * PAGE);
        assert_eq!(load(&path)?, data);
    }
    let dir = path.with_extension("pages");
    assert_eq!(fs::read_dir(&dir)?.count(), 17);
    let first = dir.join(digest(&data[..PAGE]));
    fs::write(&first, "wrong")?;
    assert!(load(&path).is_err());
    save_pages(&path, &data)?;
    let bad = vec![b'z'; PAGE];
    fs::create_dir(dir.join(digest(&bad)))?;
    assert!(save_pages(&path, &bad).is_err());
    assert_eq!(load(&path)?, data);
    Ok(())
}
