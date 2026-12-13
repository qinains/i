//! User-managed workspace notes; separate from automatic and plugin memory.
use crate::{paths::AppPaths, state};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    fs, io,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;

pub const NOTE_BYTES: usize = 4096;
const STORE_BYTES: usize = 512 * 1024;
const MAX_NOTES: usize = 128;

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Note {
    pub id: String,
    pub title: String,
    pub text: String,
    pub saved_at_unix: u64,
}

#[derive(Serialize)]
pub struct Summary {
    pub id: String,
    pub title: String,
    bytes: usize,
    saved_at_unix: u64,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Store {
    version: u8,
    notes: Vec<Note>,
}

pub fn validate(title: &str, text: &str) -> Result<()> {
    let directional = |c| matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}');
    ensure!(
        !title.trim().is_empty()
            && title.len() <= 256
            && !title.chars().any(|c| c.is_control() || directional(c)),
        "memory title must be a single nonempty line of at most 256 bytes"
    );
    ensure!(
        !text.trim().is_empty()
            && text.len() <= NOTE_BYTES
            && !text
                .chars()
                .any(|c| directional(c) || c.is_control() && !matches!(c, '\n' | '\r' | '\t')),
        "memory text must be nonempty UTF-8, at most 4 KiB, without terminal control characters"
    );
    Ok(())
}

fn valid_id(id: &str) -> Result<()> {
    ensure!(
        Uuid::parse_str(id).is_ok_and(|uuid| uuid.to_string() == id),
        "invalid memory ID"
    );
    Ok(())
}

fn file(root: &Path, create: bool) -> Result<Option<PathBuf>> {
    let paths = AppPaths::desktop()?;
    let base = if create {
        Some(paths.workspace(root, None)?.1)
    } else {
        paths.existing_workspace(root)?
    };
    let Some(base) = base else {
        return Ok(None);
    };
    if !base.try_exists()? {
        return Ok(None);
    }
    Ok(Some(state::inside(
        &base,
        Path::new("personal-memory.json"),
    )?))
}

fn read(path: Option<&Path>) -> Result<Store> {
    let empty = || Store {
        version: 1,
        notes: Vec::new(),
    };
    let Some(path) = path else {
        return Ok(empty());
    };
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(empty()),
        Err(error) => return Err(error.into()),
        Ok(meta) => ensure!(meta.is_file(), "personal memory must be a regular file"),
    }
    let store: Store = serde_json::from_slice(&state::read_bounded(path, STORE_BYTES)?)
        .context("invalid personal memory store")?;
    ensure!(
        store.version == 1 && store.notes.len() <= MAX_NOTES,
        "unsupported or oversized personal memory store"
    );
    let mut ids = BTreeSet::new();
    for note in &store.notes {
        valid_id(&note.id)?;
        validate(&note.title, &note.text)?;
        ensure!(ids.insert(&note.id), "duplicate memory ID");
    }
    Ok(store)
}

fn save(path: &Path, store: Store) -> Result<()> {
    let value = serde_json::to_value(store)?;
    ensure!(
        serde_json::to_vec_pretty(&value)?.len() <= STORE_BYTES,
        "personal memory storage is full"
    );
    state::atomic(path, &value)?;
    #[cfg(unix)]
    fs::File::open(
        path.parent()
            .context("memory storage needs a parent directory")?,
    )?
    .sync_all()?;
    Ok(())
}

pub fn list(root: &Path) -> Result<Vec<Summary>> {
    let file = file(root, false)?;
    Ok(read(file.as_deref())?
        .notes
        .into_iter()
        .rev()
        .map(|note| Summary {
            id: note.id,
            title: note.title,
            bytes: note.text.len(),
            saved_at_unix: note.saved_at_unix,
        })
        .collect())
}

pub fn select(root: &Path, ids: &[String]) -> Result<Vec<Note>> {
    ensure!(
        ids.len() <= 4,
        "select at most four private memories per request"
    );
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let file = file(root, false)?;
    let store = read(file.as_deref())?;
    let mut seen = BTreeSet::new();
    ids.iter()
        .map(|id| -> Result<Note> {
            valid_id(id)?;
            ensure!(seen.insert(id), "duplicate selected memory ID");
            store
                .notes
                .iter()
                .find(|note| note.id == *id)
                .cloned()
                .context("memory ID not found in this workspace")
        })
        .collect()
}

pub fn remember(root: &Path, title: String, text: String) -> Result<Note> {
    validate(&title, &text)?;
    let file = file(root, true)?.context("missing workspace memory directory")?;
    let _lock = state::Lock::acquire(&file.with_extension("lock"))?;
    let mut store = read(Some(&file))?;
    ensure!(
        store.notes.len() < MAX_NOTES,
        "personal memory has reached its item limit"
    );
    let note = Note {
        id: Uuid::new_v4().to_string(),
        title,
        text,
        saved_at_unix: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs(),
    };
    store.notes.push(note.clone());
    save(&file, store)?;
    Ok(note)
}

pub fn forget(root: &Path, id: &str) -> Result<()> {
    valid_id(id)?;
    let file = file(root, false)?.context("memory ID not found in this workspace")?;
    let _lock = state::Lock::acquire(&file.with_extension("lock"))?;
    let mut store = read(Some(&file))?;
    let index = store
        .notes
        .iter()
        .position(|note| note.id == id)
        .context("memory ID not found in this workspace")?;
    store.notes.remove(index);
    save(&file, store)
}
