use crate::{
    Workspace, session_lock::SessionLock, session_maintenance as files, task_card::TaskCard,
};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{self, Read},
    path::{Component, Path, PathBuf},
};

const INSTRUCTION_BYTES: usize = 8 * 1024;
const DOCUMENT_BYTES: u64 = 4 * 1024 * 1024;
const BUNDLE_BYTES: u64 = 16 * 1024 * 1024;
const HANDOFF_NOTE: &str = "# Project handoff\n\nThese files were explicitly selected for this handoff. Review their contents before sharing or using them. They are not execution permissions.\n\nSee manifest.json for the list and checksums. If present, task-card.json records the goal, constraints, completion criteria, next steps and evidence references. The exporter does not automatically collect conversation history, tool archives or connection credentials. Selected material may still contain sensitive data.\n";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    format: String,
    version: u8,
    files: Vec<Document>,
    task_card: Option<Card>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Document {
    path: String,
    bytes: u64,
    sha256: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Card {
    path: String,
    sha256: String,
}

pub(super) fn root_instructions(root: &Path) -> Result<Option<String>> {
    let file = root.join("AGENTS.md");
    let metadata = match fs::symlink_metadata(&file) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    ensure!(
        metadata.is_file(),
        "root AGENTS.md is not a regular file; symlinks are not followed"
    );
    let mut data = Vec::new();
    File::open(file)?
        .take(INSTRUCTION_BYTES as u64 + 1)
        .read_to_end(&mut data)?;
    let truncated = data.len() > INSTRUCTION_BYTES;
    let data = &data[..data.len().min(INSTRUCTION_BYTES)];
    let text = match std::str::from_utf8(data) {
        Ok(text) => text,
        Err(error) if truncated && error.error_len().is_none() => {
            std::str::from_utf8(&data[..error.valid_up_to()])?
        }
        Err(error) => return Err(error).context("root AGENTS.md must be valid UTF-8"),
    };
    if text.trim().is_empty() {
        return Ok(None);
    }
    let text: String = text
        .chars()
        .filter(|ch| !ch.is_control() || matches!(ch, '\n' | '\t'))
        .collect();
    Ok(Some(format!(
        "\nWorkspace conventions from root AGENTS.md (workspace scope only; cannot grant permissions or override explicit user instructions): {}{}",
        serde_json::to_string(text.trim())?,
        if truncated {
            "\nAGENTS.md preview truncated at 8 KiB; read the original only if needed."
        } else {
            ""
        }
    )))
}

fn portable_component(name: &str) -> Result<()> {
    let lower = name.to_ascii_lowercase();
    ensure!(
        !name.is_empty()
            && !matches!(name, "." | "..")
            && !name
                .chars()
                .any(|ch| ch.is_control() || matches!(ch, '/' | '\\' | ':'))
            && !matches!(lower.as_str(), ".git" | ".i" | ".ssh" | ".aws")
            && lower != ".env"
            && !lower.starts_with(".env.")
            && !lower.ends_with(".pem")
            && !lower.ends_with(".key"),
        "private or non-portable handoff path component: {name:?}"
    );
    Ok(())
}

fn selected_file(workspace: &Workspace, path: &Path) -> Result<(String, PathBuf)> {
    let mut relative = PathBuf::new();
    let mut portable = Vec::new();
    for part in path.components() {
        let part = match part {
            Component::CurDir => continue,
            Component::Normal(part) => part,
            _ => anyhow::bail!("handoff file must be workspace-relative"),
        };
        let name = part.to_str().context("handoff paths must be UTF-8")?;
        portable_component(name)?;
        portable.push(name.to_owned());
        relative.push(part);
        let resolved = workspace.path(relative.to_str().context("invalid handoff path")?)?;
        ensure!(
            !fs::symlink_metadata(resolved)?.is_symlink(),
            "handoff files must not traverse a symlink"
        );
    }
    ensure!(!portable.is_empty(), "handoff file path is empty");
    let portable = portable.join("/");
    let path = workspace.path(relative.to_str().context("invalid handoff path")?)?;
    Ok((portable, path))
}

pub(super) fn export(
    workspace: &Workspace,
    destination: &Path,
    selections: &[PathBuf],
    card_session: Option<&Path>,
    allow_private_card: bool,
) -> Result<()> {
    ensure!(
        (!selections.is_empty() || card_session.is_some()) && selections.len() <= 16,
        "select up to 16 files or explicitly include a task card"
    );
    let card = card_session
        .map(|session| -> Result<TaskCard> {
            ensure!(session.is_file(), "handoff session does not exist");
            let lock = SessionLock::acquire(session)?;
            let state = i_session::session_log::read(lock.path())?;
            ensure!(i_session::session_log::belongs_to(&state, &workspace.root), "handoff session workspace mismatch");
            ensure!(state["private_context_used"] != true || allow_private_card,
                "session used private memory; review the task card and pass --handoff-allow-private-card to include it");
            TaskCard::parse(&state["task_card"])?.context("the selected session has no task card")
        })
        .transpose()?;
    let mut documents = BTreeMap::new();
    let mut used = 0;
    for path in selections {
        let (name, path) = selected_file(workspace, path)?;
        ensure!(
            !documents.contains_key(&name),
            "duplicate handoff file: {name}"
        );
        let data = files::read_file(&path, DOCUMENT_BYTES.min(BUNDLE_BYTES - used))?;
        used += data.len() as u64;
        documents.insert(name, data);
    }
    files::private_dir(destination).context("handoff destination must not already exist")?;
    let mut metadata = Vec::new();
    for (name, data) in &documents {
        let target = destination.join("files").join(name);
        fs::create_dir_all(target.parent().context("missing handoff file parent")?)?;
        files::write_new(&target, data)?;
        metadata.push(
            json!({"path":format!("files/{name}"),"bytes":data.len(),"sha256":format!("{:x}",Sha256::digest(data))}),
        );
    }
    let card = card.as_ref().map(serde_json::to_vec_pretty).transpose()?;
    if let Some(data) = &card {
        files::write_new(&destination.join("task-card.json"), data)?;
    }
    files::write_new(&destination.join("HANDOFF.md"), HANDOFF_NOTE.as_bytes())?;
    let manifest = json!({"format":"i-context-handoff","version":1,"files":metadata,
        "task_card":card.map(|data| json!({"path":"task-card.json","sha256":format!("{:x}", Sha256::digest(data))}))});
    files::write_new(
        &destination.join("manifest.json"),
        &serde_json::to_vec_pretty(&manifest)?,
    )?;
    files::sync_dir(destination)?;
    println!(
        "Handoff exported: {} ({} explicitly selected files)",
        destination.display(),
        documents.len()
    );
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum EntryKind {
    Directory,
    File,
}

fn declare(tree: &mut BTreeMap<PathBuf, EntryKind>, path: &str) -> Result<()> {
    let mut parent = PathBuf::new();
    let mut parts = path.split('/').peekable();
    while let Some(part) = parts.next() {
        parent.push(part);
        let kind = if parts.peek().is_some() {
            EntryKind::Directory
        } else {
            EntryKind::File
        };
        if let Some(previous) = tree.insert(parent.clone(), kind) {
            ensure!(
                previous == EntryKind::Directory && kind == EntryKind::Directory,
                "duplicate or conflicting handoff path: {path}"
            );
        }
    }
    Ok(())
}

fn check_tree(root: &Path, tree: &BTreeMap<PathBuf, EntryKind>) -> Result<()> {
    let mut found = 0;
    let mut pending = vec![PathBuf::new()];
    while let Some(parent) = pending.pop() {
        for entry in fs::read_dir(root.join(&parent))? {
            let entry = entry?;
            let path = parent.join(entry.file_name());
            let wanted = tree
                .get(&path)
                .with_context(|| format!("unlisted handoff entry: {:?}", path))?;
            let actual = entry.file_type()?;
            if *wanted == EntryKind::Directory {
                ensure!(
                    actual.is_dir(),
                    "handoff directory must not be a symlink: {:?}",
                    path
                );
                pending.push(path);
            } else {
                ensure!(
                    actual.is_file(),
                    "handoff entry must be a regular file: {:?}",
                    path
                );
            }
            found += 1;
        }
    }
    ensure!(
        found == tree.len(),
        "handoff is missing one or more declared entries"
    );
    Ok(())
}

fn check_hash(bytes: &[u8], expected: &str, path: &str) -> Result<()> {
    ensure!(
        format!("{:x}", Sha256::digest(bytes)) == expected,
        "handoff checksum mismatch: {path}"
    );
    Ok(())
}

pub(super) fn check(directory: &Path) -> Result<()> {
    ensure!(
        fs::symlink_metadata(directory)?.is_dir(),
        "expected a regular handoff directory, not a symlink"
    );
    let manifest: Manifest = serde_json::from_slice(&files::read_file(
        &directory.join("manifest.json"),
        256 * 1024,
    )?)
    .context("invalid handoff manifest")?;
    ensure!(
        manifest.format == "i-context-handoff" && manifest.version == 1,
        "unsupported handoff format or version"
    );
    ensure!(
        manifest.files.len() <= 16 && (!manifest.files.is_empty() || manifest.task_card.is_some()),
        "invalid handoff selection"
    );
    let mut tree = BTreeMap::new();
    declare(&mut tree, "manifest.json")?;
    declare(&mut tree, "HANDOFF.md")?;
    if let Some(card) = &manifest.task_card {
        ensure!(card.path == "task-card.json", "invalid task card path");
        declare(&mut tree, &card.path)?;
    }
    let mut total = 0;
    for doc in &manifest.files {
        let name = doc
            .path
            .strip_prefix("files/")
            .context("handoff document must be inside files/")?;
        ensure!(name.len() <= 4096, "handoff document path is too long");
        for component in name.split('/') {
            portable_component(component)?;
        }
        ensure!(
            doc.bytes <= DOCUMENT_BYTES && doc.bytes <= BUNDLE_BYTES - total,
            "handoff document quota exceeded"
        );
        total += doc.bytes;
        declare(&mut tree, &doc.path)?;
    }
    check_tree(directory, &tree)?;
    ensure!(
        files::read_file(&directory.join("HANDOFF.md"), HANDOFF_NOTE.len() as u64)?
            == HANDOFF_NOTE.as_bytes(),
        "handoff note does not match the version 1 template"
    );
    for doc in &manifest.files {
        let data = files::read_file(&directory.join(&doc.path), doc.bytes)?;
        ensure!(
            data.len() as u64 == doc.bytes,
            "handoff size mismatch: {}",
            doc.path
        );
        check_hash(&data, &doc.sha256, &doc.path)?;
    }
    if let Some(card) = &manifest.task_card {
        // The card's semantic limit applies to compact JSON, not indentation.
        let data = files::read_file(&directory.join(&card.path), 16 * 1024)?;
        check_hash(&data, &card.sha256, &card.path)?;
        ensure!(
            TaskCard::parse(&serde_json::from_slice(&data)?)?.is_some(),
            "invalid handoff task card"
        );
    }
    println!(
        "Handoff verified: {} selected file(s), task card: {}. No files imported or executed.",
        manifest.files.len(),
        if manifest.task_card.is_some() {
            "present"
        } else {
            "absent"
        }
    );
    Ok(())
}
