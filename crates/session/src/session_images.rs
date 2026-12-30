//! Session-local immutable image payloads. Checkpoints and journals keep references.
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};

const ITEM_MAX: usize = 12 * 1024 * 1024;
const POOL_MAX: u64 = 64 * 1024 * 1024;

fn directory(session: &Path) -> Result<PathBuf> {
    let mut name = session
        .file_name()
        .context("missing session filename")?
        .to_os_string();
    name.push(".blobs");
    Ok(session.with_file_name(name))
}

fn dir(session: &Path, create: bool) -> Result<Option<PathBuf>> {
    let path = directory(session)?;
    match fs::symlink_metadata(&path) {
        Ok(meta) => ensure!(meta.is_dir(), "expected a regular session blob directory"),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            if !create {
                return Ok(None);
            }
            super::session_log::create_private_dir(&path)?;
        }
        Err(error) => return Err(error.into()),
    }
    Ok(Some(path))
}

fn valid_digest(hash: &str) -> bool {
    hash.len() == 64 && hash.bytes().all(|b| matches!(b,b'0'..=b'9'|b'a'..=b'f'))
}

fn pool(session: &Path) -> Result<Vec<(PathBuf, u64)>> {
    let Some(path) = dir(session, false)? else {
        return Ok(Vec::new());
    };
    let mut found = Vec::new();
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        if entry
            .file_name()
            .to_str()
            .and_then(|name| name.strip_suffix(".img"))
            .is_some_and(valid_digest)
        {
            ensure!(entry.file_type()?.is_file(), "invalid session image blob");
            found.push((entry.path(), entry.metadata()?.len()));
            ensure!(found.len() <= 1024, "too many session image blobs");
        }
    }
    Ok(found)
}

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn store(session: &Path, url: &str) -> Result<String> {
    ensure!(url.len() <= ITEM_MAX, "image payload too large");
    let hash = i_protocol::image_blob_id(url);
    let path = dir(session, true)?.context("session blob directory missing")?;
    let file = path.join(format!("{hash}.img"));
    match fs::symlink_metadata(&file) {
        Ok(meta) => {
            ensure!(
                meta.is_file()
                    && meta.len() == url.len() as u64
                    && super::session_log::bytes(&file, url.len())? == url.as_bytes(),
                "damaged session image blob"
            );
            return Ok(hash);
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    let files = pool(session)?;
    ensure!(
        files.len() < 1024
            && files.iter().map(|(_, size)| size).sum::<u64>() + url.len() as u64 <= POOL_MAX,
        "session image blob quota exceeded; start a new session"
    );
    let mut temp = tempfile::NamedTempFile::new_in(path)?;
    temp.write_all(url.as_bytes())?;
    temp.as_file().sync_all()?;
    temp.persist_noclobber(&file)?;
    super::session_log::sync_parent(&file)?;
    Ok(hash)
}

fn blob_path(session: &Path, hash: &str) -> Result<PathBuf> {
    ensure!(valid_digest(hash), "invalid session image reference");
    let directory = dir(session, false)?.context("session image blob directory is missing")?;
    Ok(directory.join(format!("{hash}.img")))
}

pub(crate) const PART: usize = 192 * 1024;

#[derive(Default)]
pub(crate) struct VerifiedImage {
    start: usize,
    len: usize,
    parts: Vec<[u8; 32]>,
}

impl VerifiedImage {
    pub fn read(
        &mut self,
        session: &Path,
        hash: &str,
        offset: usize,
        original: bool,
    ) -> Result<(String, bool)> {
        use std::io::{Read, Seek, SeekFrom};
        ensure!(
            offset.is_multiple_of(PART) && (original || offset == 0),
            "invalid image offset"
        );
        if self.parts.is_empty() || !original {
            let url = resolve(session, hash)?;
            let (_, payload) = url
                .split_once(";base64,")
                .context("unknown image encoding")?;
            ensure!(
                payload.is_ascii() && offset < payload.len(),
                "invalid image data"
            );
            self.start = url.len() - payload.len();
            self.len = payload.len();
            self.parts = payload
                .as_bytes()
                .chunks(PART)
                .map(|p| Sha256::digest(p).into())
                .collect();
            let end = if original {
                (offset + PART).min(self.len)
            } else {
                self.len
            };
            return Ok((payload[offset..end].to_owned(), end < self.len));
        }
        let expected = self
            .parts
            .get(offset / PART)
            .context("invalid image offset")?;
        let path = blob_path(session, hash)?;
        ensure!(
            fs::symlink_metadata(&path)?.is_file(),
            "expected regular image file"
        );
        let mut file = fs::File::open(path)?;
        ensure!(
            file.metadata()?.len() == (self.start + self.len) as u64,
            "image length changed"
        );
        file.seek(SeekFrom::Start((self.start + offset) as u64))?;
        let mut bytes = vec![0; PART.min(self.len - offset)];
        file.read_exact(&mut bytes)?;
        ensure!(
            <[u8; 32]>::from(Sha256::digest(&bytes)) == *expected,
            "image chunk changed"
        );
        Ok((String::from_utf8(bytes)?, offset + PART < self.len))
    }
}

fn resolve(session: &Path, hash: &str) -> Result<String> {
    let data = super::session_log::bytes(&blob_path(session, hash)?, ITEM_MAX)?;
    ensure!(digest(&data) == hash, "damaged session image blob");
    Ok(String::from_utf8(data)?)
}

pub(super) fn convert(session: &Path, value: &mut Value, write: bool) -> Result<()> {
    convert_known(session, value, write, &Default::default())
}

pub(super) fn convert_known(
    session: &Path,
    value: &mut Value,
    write: bool,
    known: &std::collections::BTreeSet<String>,
) -> Result<()> {
    fn visit(value: &mut Value, action: &mut impl FnMut(&mut Value) -> Result<()>) -> Result<()> {
        if value["type"] == "image_url"
            && let Some(url) = value.pointer_mut("/image_url/url")
        {
            return action(url);
        }
        match value {
            Value::Array(parts) => {
                for item in parts {
                    visit(item, action)?;
                }
            }
            Value::Object(fields) => {
                for (key, item) in fields {
                    if matches!(
                        key.as_str(),
                        "messages"
                            | "content"
                            | "journal"
                            | "calls"
                            | "result"
                            | "images"
                            | "tail"
                            | "change"
                            | "outputs"
                            | "value"
                    ) {
                        visit(item, action)?;
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }
    let mut resolved = std::collections::BTreeMap::<String, String>::new();
    visit(value, &mut |url| {
        if write {
            if let Some(text) = url.as_str().filter(|text| text.starts_with("data:image/")) {
                *url = json!({"_i_image_blob": store(session,text)?});
            } else {
                ensure!(
                    url.get("_i_image_blob")
                        .is_none_or(|v| v.as_str().is_some_and(|id| known.contains(id))),
                    "unexpected session image reference"
                );
            }
        } else if let Some(reference) = url.get("_i_image_blob") {
            let hash = reference
                .as_str()
                .context("invalid session image reference")?;
            ensure!(
                known.is_empty() || known.contains(hash),
                "unknown session image"
            );
            if !resolved.contains_key(hash) {
                resolved.insert(hash.to_owned(), resolve(session, hash)?);
            }
            *url = json!(resolved[hash]);
        }
        Ok(())
    })
}

/// Only complete, recognizable objects from a healthy, idle session qualify.
/// The caller must scan again under the session lock before unlinking.
pub fn unreferenced(
    session: &Path,
    workspace: &Path,
    age: std::time::Duration,
) -> Result<Vec<(PathBuf, u64)>> {
    ensure!(
        fs::symlink_metadata(session)?.is_file(),
        "not a regular snapshot"
    );
    let state = super::session_log::inspect(session)?;
    ensure!(
        super::session_log::belongs_to(&state, workspace)
            && state["log_generation"].is_string()
            && state["journal"].is_null(),
        "session cannot be collected"
    );
    let mut referenced = std::collections::BTreeSet::new();
    let mut stack = vec![&state];
    while let Some(value) = stack.pop() {
        match value {
            Value::Object(map) => {
                if let Some(reference) = map.get("_i_image_blob") {
                    let hash = reference
                        .as_str()
                        .filter(|h| valid_digest(h))
                        .context("invalid image reference")?;
                    referenced.insert(hash);
                }
                stack.extend(map.values());
            }
            Value::Array(values) => stack.extend(values),
            _ => {}
        }
    }
    let files = pool(session)?;
    ensure!(
        files
            .iter()
            .try_fold(0u64, |sum, (_, n)| sum.checked_add(*n))
            .is_some_and(|sum| sum <= POOL_MAX),
        "invalid session image pool size"
    );
    let mut candidates = Vec::new();
    for (path, size) in files {
        let hash = path
            .file_stem()
            .and_then(|n| n.to_str())
            .context("invalid image path")?;
        if referenced.contains(hash) || size > ITEM_MAX as u64 {
            continue;
        }
        let meta = fs::symlink_metadata(&path)?;
        if !meta.is_file() || meta.modified()?.elapsed().unwrap_or_default() < age {
            continue;
        }
        let data = super::session_log::bytes(&path, ITEM_MAX)?;
        if data.starts_with(b"data:image/") && digest(&data) == hash {
            candidates.push((path, size));
        }
    }
    // Validate each live digest once without hydrating the entire transcript.
    for hash in referenced {
        resolve(session, hash)?;
    }
    Ok(candidates)
}

pub fn remove(session: &Path) -> Result<()> {
    let Some(directory) = dir(session, false)? else {
        return Ok(());
    };
    for (path, _) in pool(session)? {
        fs::remove_file(path)?;
    }
    match fs::remove_dir(directory) {
        Err(error) if error.kind() == std::io::ErrorKind::DirectoryNotEmpty => Ok(()),
        result => result.map_err(Into::into),
    }
}

#[test]
fn original_chunks_verify_only_the_requested_range_after_first_read() {
    use std::io::{Seek, SeekFrom};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("session.json");
    let header = "data:image/png;base64,";
    let url = format!("{header}{}end!", "A".repeat(PART));
    let hash = store(&path, &url).unwrap();
    let mut image = VerifiedImage::default();
    let (first, more) = image.read(&path, &hash, 0, true).unwrap();
    assert!(more);
    assert_eq!(first.len(), PART);
    let mut file = fs::OpenOptions::new()
        .write(true)
        .open(blob_path(&path, &hash).unwrap())
        .unwrap();
    file.seek(SeekFrom::Start(header.len() as u64)).unwrap();
    file.write_all(b"B").unwrap();
    assert_eq!(
        image.read(&path, &hash, PART, true).unwrap(),
        ("end!".to_owned(), false)
    );
    assert!(image.read(&path, &hash, 0, true).is_err());
}

#[test]
fn image_read_rejects_bad_offsets_and_rechecks_full_previews() -> Result<()> {
    let root = tempfile::tempdir()?;
    let path = root.path().join("session.json");
    let mut image = VerifiedImage::default();
    let id = store(&path, "data:image/png;base64,AA==")?;
    for (offset, original) in [(1, true), (PART, false), (PART, true)] {
        assert!(image.read(&path, &id, offset, original).is_err());
    }
    for data in [
        "data:image/png;base64,",
        "data:image/png;base64,图",
        "data:image/png,AA==",
    ] {
        let invalid = store(&path, data)?;
        assert!(image.read(&path, &invalid, 0, true).is_err());
    }
    assert_eq!(image.read(&path, &id, 0, true)?, ("AA==".into(), false));
    let file = blob_path(&path, &id)?;
    fs::write(&file, "short")?;
    assert!(image.read(&path, &id, 0, true).is_err());
    assert!(image.read(&path, &id, 0, false).is_err());
    fs::write(&file, "data:image/png;base64,AA==")?;
    assert_eq!(image.read(&path, &id, 0, false)?, ("AA==".into(), false));
    Ok(())
}

#[test]
fn blob_collection_skips_unrecognized_and_oversized_files_and_respects_quota() -> Result<()> {
    use super::session_log::{Writer, read};
    use std::time::Duration;
    let root = tempfile::tempdir()?;
    let session = root.path().join("session.json");
    let mut writer = Writer::open(&session, root.path())?;
    writer.commit(&[json!({"role":"user","content":"original"})], &Value::Null)?;
    let before = read(&session)?;
    let scan = || unreferenced(&session, root.path(), Duration::ZERO);
    assert!(scan()?.is_empty());
    let dir = directory(&session)?;
    assert!(!dir.exists());
    let url = "data:image/png;base64,AA==";
    let id = store(&session, url)?;
    let file = blob_path(&session, &id)?;
    let unrelated = dir.join(format!("{}.img", "A".repeat(64)));
    fs::write(&unrelated, b"foreign")?;
    let other = store(&session, "not an image")?;
    let mismatched = dir.join(format!("{}.img", "b".repeat(64)));
    fs::write(&mismatched, url)?;
    let large = dir.join(format!("{}.img", "c".repeat(64)));
    let sparse = fs::File::create(&large)?;
    sparse.set_len(ITEM_MAX as u64 + 1)?;
    assert_eq!(scan()?, vec![(file.clone(), url.len() as u64)]);
    assert_eq!(pool(&session)?.len(), 4);
    sparse.set_len(POOL_MAX)?;
    assert!(scan().is_err());
    let new = "data:image/png;base64,AQ==";
    assert!(store(&session, new).is_err());
    assert!(!blob_path(&session, &i_protocol::image_blob_id(new))?.exists());
    assert_eq!(store(&session, url)?, id);
    assert_eq!(resolve(&session, &other)?, "not an image");
    assert_eq!(fs::read_to_string(unrelated)?, "foreign");
    assert_eq!(fs::read_to_string(mismatched)?, url);
    assert_eq!(fs::read_to_string(&file)?, url);
    assert_eq!(read(&session)?, before);
    Ok(())
}

#[test]
fn a_damaged_orphan_cannot_be_published_as_a_new_message() -> Result<()> {
    use super::session_log::{Writer, read};
    let root = tempfile::tempdir()?;
    let path = root.path().join("session.json");
    let mut writer = Writer::open(&path, root.path())?;
    let mut history = vec![json!({"role":"user","content":"original"})];
    writer.commit(&history, &Value::Null)?;
    let before = read(&path)?;
    let url = "data:image/png;base64,AA==";
    let id = store(&path, url)?;
    let blob = blob_path(&path, &id)?;
    history.push(json!({"role":"user","content":[{"type":"image_url","image_url":{"url":url}}]}));
    for damaged in ["data:image/png;base64,AQ==", "short"] {
        fs::write(&blob, damaged)?;
        let error = writer.commit(&history, &Value::Null).unwrap_err();
        assert!(error.to_string().contains("damaged session image blob"));
        assert_eq!(fs::read_to_string(&blob)?, damaged);
        assert_eq!(read(&path)?, before);
    }
    fs::write(&blob, url)?;
    writer.commit(&history, &Value::Null)?;
    assert_eq!(read(&path)?["messages"], json!(history));
    assert_eq!(pool(&path)?.len(), 1);
    Ok(())
}

#[test]
fn orphan_collection_preserves_references_and_rechecks_after_commit() {
    use std::time::Duration;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("session.json");
    let row =
        |url: &str| json!({"role":"user","content":[{"type":"image_url","image_url":{"url":url}}]});
    let mut writer = super::session_log::Writer::open(&path, dir.path()).unwrap();
    let mut rows = vec![row("data:image/png;base64,referenced")];
    writer.commit(&rows, &Value::Null).unwrap();
    let extra = "data:image/png;base64,unreferenced";
    let hash = store(&path, extra).unwrap();
    let preview = unreferenced(&path, dir.path(), Duration::ZERO).unwrap();
    assert_eq!(
        preview,
        vec![(blob_path(&path, &hash).unwrap(), extra.len() as u64)]
    );
    assert!(
        unreferenced(&path, dir.path(), Duration::from_secs(86400))
            .unwrap()
            .is_empty()
    );
    assert!(unreferenced(&path, &dir.path().join("other"), Duration::ZERO).is_err());
    let original = "data:image/png;base64,referenced";
    let live = blob_path(&path, &digest(original.as_bytes())).unwrap();
    std::fs::write(&live, original.replace("referenced", "XXXXXXXXXX")).unwrap();
    assert!(unreferenced(&path, dir.path(), Duration::ZERO).is_err());
    std::fs::write(&live, original).unwrap();
    rows.push(row(extra));
    writer.commit(&rows, &Value::Null).unwrap();
    assert!(
        unreferenced(&path, dir.path(), Duration::ZERO)
            .unwrap()
            .is_empty()
    );
}
