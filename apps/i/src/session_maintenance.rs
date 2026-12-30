use crate::{Workspace, checked_history, prompt, recovered_session, session_lock::SessionLock};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, DirBuilder, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

const FILE_LIMIT: u64 = i_session::session_log::FULL_MAX as u64;
const MANIFEST_LIMIT: u64 = 1024 * 1024;
const STALE_AGE: Duration = Duration::from_secs(24 * 60 * 60);

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Bundle {
    version: u8,
    snapshot_sha256: String,
    outputs: BTreeMap<String, String>,
}

// Older sessions may have only per-message flags. A journal's assistant can
// join the history during recovery. Validate every flag, even after a true one.
pub(super) fn private_context_used(state: &Value) -> Result<bool> {
    fn marker(flag: Option<&Value>) -> Result<bool> {
        match flag {
            None => Ok(false),
            Some(Value::Bool(value)) => Ok(*value),
            Some(_) => anyhow::bail!("invalid session privacy marker"),
        }
    }

    let mut private = marker(state.get("private_context_used"))?;
    let history = state["messages"].as_array().context("missing history")?;
    for message in history.iter().chain(state["journal"].get("assistant")) {
        private |= marker(message.get("_i_private_context_used"))?;
    }
    Ok(private)
}

pub(super) fn fork(
    source: &Path,
    destination: &Path,
    at: Option<usize>,
    workspace: &Path,
) -> Result<()> {
    ensure!(
        dunce::canonicalize(parent(source))? == dunce::canonicalize(parent(destination))?,
        "fork must stay in the same session directory"
    );
    ensure!(
        source.file_name() != destination.file_name(),
        "fork needs a different session"
    );
    fork_to(
        &SessionLock::acquire(source)?,
        destination,
        at,
        workspace,
        workspace,
    )
}

fn fork_to(
    source: &SessionLock,
    destination: &Path,
    at: Option<usize>,
    workspace: &Path,
    target: &Path,
) -> Result<()> {
    let destination = SessionLock::acquire(destination)?;
    check_new_destination(&destination, "fork")?;
    let state = i_session::session_log::read(source.path())?;
    ensure!(
        i_session::session_log::belongs_to(&state, workspace),
        "session workspace mismatch"
    );
    let private = private_context_used(&state)?;
    let branch = i::agent::session_ops::branch(
        state["messages"].as_array().context("missing history")?,
        state["context_folds"].clone(),
        at,
    )?;
    let result = (|| -> Result<()> {
        i_session::output_archive::copy_referenced(
            source.path(),
            destination.path(),
            branch["outputs"].as_array().unwrap(),
        )?;
        let mut writer = i_session::session_log::Writer::open(destination.path(), target)?;
        let history = branch["history"].as_array().unwrap();
        writer.commit(history, &branch["folds"])?;
        if let Some(parent) = source.path().file_stem().and_then(|name| name.to_str()) {
            let index =
                i_session::session_log::index::Index::shared(source.path(), Some(workspace))?;
            let anchor = history
                .len()
                .checked_sub(1)
                .and_then(|last| index.message_id(last));
            writer.forked(parent.into(), history.len(), anchor)?;
        }
        if !state["task_card"].is_null() {
            writer.set_task_card(Some(state["task_card"].clone()))?;
        }
        if private {
            writer.mark_private_context()?;
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(destination.path());
        let _ = i_session::session_log::remove_log(destination.path());
        let _ = i_session::session_images::remove(destination.path());
        let _ = i_session::output_archive::remove(destination.path());
    }
    result?;
    println!("Session forked; workspace files and source session unchanged.");
    Ok(())
}

pub(super) fn fork_worktree(source: &Path, workspace: &Path, name: &str) -> Result<()> {
    ensure!(
        !name.is_empty()
            && name.len() <= 48
            && name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"-_".contains(&c)),
        "invalid worktree name"
    );
    let empty_hooks = tempfile::tempdir()?;
    let mut hooks_option = std::ffi::OsString::from("core.hooksPath=");
    hooks_option.push(empty_hooks.path());
    let git = |args: &[&std::ffi::OsStr]| -> Result<String> {
        let output = std::process::Command::new("git")
            .current_dir(workspace)
            .env("GIT_TERMINAL_PROMPT", "0")
            .arg("-c")
            .arg(&hooks_option)
            .args(args)
            .stdin(std::process::Stdio::null())
            .output()?;
        ensure!(
            output.status.success(),
            "git failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
        Ok(String::from_utf8(output.stdout)?
            .trim_end_matches(['\r', '\n'])
            .into())
    };
    let root = git(&["rev-parse".as_ref(), "--show-toplevel".as_ref()])?;
    ensure!(
        dunce::canonicalize(root)? == workspace,
        "run from the Git workspace root"
    );
    let commit = git(&[
        "rev-parse".as_ref(),
        "--verify".as_ref(),
        "HEAD^{commit}".as_ref(),
    ])?;
    let source = SessionLock::acquire(source)?;
    {
        let state = i_session::session_log::read(source.path())?;
        ensure!(
            i_session::session_log::belongs_to(&state, workspace),
            "session workspace mismatch"
        );
        ensure!(
            state["journal"].is_null(),
            "resolve the interrupted tool batch first"
        );
        i::agent::session_ops::branch(
            state["messages"].as_array().context("missing history")?,
            state["context_folds"].clone(),
            None,
        )?;
    }
    let root_name = workspace
        .file_name()
        .and_then(|x| x.to_str())
        .context("missing workspace name")?;
    let target = workspace
        .parent()
        .context("missing workspace parent")?
        .join(format!("{root_name}.worktree-{name}"));
    ensure!(absent(&target)?, "worktree destination already exists");
    git(&[
        "worktree".as_ref(),
        "add".as_ref(),
        "--detach".as_ref(),
        "--".as_ref(),
        target.as_os_str(),
        commit.as_ref(),
    ])?;
    println!("Detached worktree: {}", target.display());
    let result = (|| {
        let target = dunce::canonicalize(&target)?;
        let destination = i_services::workspace_session(&target, name)?;
        fork_to(&source, &destination, None, workspace, &target)
    })();
    result.with_context(|| format!("worktree retained at {}", target.display()))?;
    println!(
        "Start i in that directory and run /resume {name}. Uncommitted files were not copied."
    );
    Ok(())
}

pub(super) fn export(
    path: &Path,
    workspace: &Path,
    output: Option<&Path>,
    ids: &[String],
) -> Result<()> {
    let lock = SessionLock::acquire(path)?;
    let state = i_session::session_log::inspect(lock.path())?;
    ensure!(
        i_session::session_log::belongs_to(&state, workspace),
        "session workspace mismatch"
    );
    ensure!(ids.len() <= 4, "select at most four evidence IDs");
    let history = state["messages"].as_array().context("missing history")?;
    let private = private_context_used(&state)?;
    let mut evidence = Vec::new();
    if !private {
        for id in ids {
            let page = i_session::output_archive::page(lock.path(), id, 0, 8192)?
                .context("evidence not found")?;
            let mut text = page["text"].as_str().unwrap_or_default().to_owned();
            if !page["next_offset"].is_null() {
                text.push_str("\n[excerpt: more bytes omitted]");
            }
            evidence.push((id.clone(), text));
        }
    }
    let markdown = i::agent::session_export::render(history, private, &evidence);
    if let Some(output) = output {
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(output)?;
        file.write_all(markdown.as_bytes())?;
        println!("Export saved: {}", output.display());
    } else {
        print!("{markdown}");
    }
    Ok(())
}

pub(super) fn context_view(
    path: &Path,
    action: &str,
    workspace: &Path,
    validate: impl Fn(&[Value], &Value) -> Result<()>,
) -> Result<()> {
    let lock = SessionLock::acquire(path)?;
    let mut state = i_session::session_log::read(lock.path())?;
    ensure!(
        i_session::session_log::belongs_to(&state, workspace),
        "session workspace mismatch"
    );
    if action == "undo" {
        ensure!(
            state["journal"].is_null(),
            "resolve the interrupted tool batch first"
        );
        validate(
            state["messages"].as_array().context("missing history")?,
            state
                .get("context_undo")
                .context("no previous context projection")?,
        )?;
        crate::transcript::Transcript::check_projection_undo(lock.path())?;
        i_session::session_log::Writer::open(lock.path(), workspace)?.undo_context()?;
        state = i_session::session_log::read(lock.path())?;
    }
    let history = state["messages"].as_array().context("missing history")?;
    let versions: Vec<_> = std::iter::once(&state["context_folds"])
        .chain(state.get("context_undo"))
        .chain(
            state["older_projections"]
                .as_array()
                .into_iter()
                .flatten()
                .rev(),
        )
        .collect();
    let index = action
        .strip_prefix("diff")
        .map(|n| if n.is_empty() { Ok(1) } else { n.parse() })
        .transpose()?;
    let mut report = i::agent::session_ops::version_report(history, &versions, index)?;
    if index.is_some() {
        println!("{}", serde_json::to_string_pretty(&report)?);
        return Ok(());
    }
    if let Some(sizes) =
        crate::transcript::Transcript::sealed_sizes(lock.path(), workspace, history)
    {
        report["sealed_working_copy"] = sizes;
    }
    if report["can_undo"] == true {
        report["restore"] = if state["journal"].is_null()
            && crate::transcript::Transcript::check_projection_undo(lock.path()).is_ok()
        {
            json!({"command":"/context undo","requires_budget_check":true})
        } else {
            json!({"blocked":"pending tool batch or independent working copy"})
        };
    }
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(())
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RewindIntent {
    turn: String,
    keys: Vec<String>,
}

pub(super) async fn file_rewind(
    path: &Path,
    action: &str,
    id: Option<&str>,
    workspace: &Path,
    external: bool,
) -> Result<()> {
    let lock = SessionLock::acquire(path)?;
    let state = i_session::session_log::inspect(lock.path())?;
    ensure!(
        i_session::session_log::belongs_to(&state, workspace),
        "session workspace mismatch"
    );
    ensure!(
        state["journal"].is_null(),
        "resolve the interrupted tool batch first"
    );
    let changes = state["file_changes"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    let mut name = lock.path().as_os_str().to_owned();
    name.push(".rewind-pending");
    let journal = PathBuf::from(name);
    let pending = if absent(&journal)? {
        None
    } else {
        let intent: RewindIntent = serde_json::from_slice(&read_file(&journal, 4096)?)?;
        ensure!(
            intent.turn.starts_with("turn-")
                && intent
                    .turn
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-'),
            "invalid rewind journal"
        );
        Some(intent)
    };
    if action == "list" {
        if let Some(intent) = &pending {
            println!(
                "Unfinished rewind: /rewind {} (preview before applying again)",
                intent.turn
            );
        }
        println!("{}", i::workspace::rewind::plan::list(changes));
        return Ok(());
    }
    let id = id.context("rewind requires a file change ID")?;
    let fs = i::platform::native::NativeFs::new(workspace.into())?;
    let fs = if external {
        fs.with_external_writes()
    } else {
        fs
    };
    let matching = pending
        .as_ref()
        .filter(|p| p.turn == id.split('@').next().unwrap());
    if action == "apply"
        && matching.is_none()
        && let Some(p) = &pending
    {
        anyhow::bail!(
            "unfinished rewind {}; inspect /rewind {} first. If resolving manually, archive {} after reviewing the workspace",
            p.turn,
            p.turn,
            journal.display()
        );
    }
    let mut recorded = matching.is_some();
    let result = i::workspace::rewind::plan::review_with_intent(
        &fs,
        changes,
        id,
        action == "apply",
        |name| {
            let target = fs.mutation_target(Path::new(name))?;
            ensure!(
                target.parent().is_some_and(Path::is_dir),
                "rewind parent directory missing"
            );
            Ok(())
        },
        matching.map(|p| p.keys.as_slice()),
        |keys| {
            let intent = RewindIntent {
                turn: id.to_owned(),
                keys: keys.to_vec(),
            };
            write_new(&journal, &serde_json::to_vec(&intent)?)?;
            sync_dir(parent(&journal))?;
            recorded = true;
            Ok(())
        },
    )
    .await?;
    if recorded && action == "apply" {
        fs::remove_file(&journal)?;
        sync_dir(parent(&journal))?;
    }
    println!("{}", result.text);
    if action == "preview" {
        let id = id.split('@').next().unwrap();
        let (page, pages) = (result.page, result.pages);
        if pages > 1 {
            println!("[{page}/{pages}]");
            if page > 1 {
                println!("‹ /rewind {id}@{}", page - 1);
            }
            if page < pages {
                println!("› /rewind {id}@{}", page + 1);
            }
        }
        println!("Apply explicitly with /rewind apply {id}.");
    }
    Ok(())
}

fn parent(path: &Path) -> &Path {
    path.parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

fn archive_dir(session: &Path) -> Result<PathBuf> {
    let mut name = session
        .file_name()
        .context("session filename required")?
        .to_os_string();
    name.push(".outputs");
    Ok(session.with_file_name(name))
}

pub(super) fn absent(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(false),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(true),
        Err(err) => Err(err.into()),
    }
}

pub(super) fn private_dir(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        DirBuilder::new().mode(0o700).create(path)?;
    }
    #[cfg(not(unix))]
    DirBuilder::new().create(path)?;
    Ok(())
}

pub(super) fn sync_dir(path: &Path) -> Result<()> {
    #[cfg(unix)]
    File::open(path)?.sync_all()?;
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

pub(super) fn read_file(path: &Path, max: u64) -> Result<Vec<u8>> {
    let metadata = fs::symlink_metadata(path)?;
    ensure!(
        metadata.is_file() && metadata.len() <= max,
        "not a regular file or over size limit: {}",
        path.display()
    );
    let mut data = Vec::new();
    File::open(path)?.take(max + 1).read_to_end(&mut data)?;
    ensure!(data.len() as u64 <= max, "file exceeds size limit");
    Ok(data)
}

pub(super) fn write_new(path: &Path, data: &[u8]) -> Result<()> {
    let mut temp = tempfile::NamedTempFile::new_in(parent(path))?;
    temp.write_all(data)?;
    temp.as_file().sync_all()?;
    // Do not keep a staged snapshot alive inside a retained PersistError.
    temp.persist_noclobber(path).map_err(|e| e.error)?;
    Ok(())
}

fn hash(data: &[u8]) -> String {
    format!("{:x}", Sha256::digest(data))
}

pub(super) fn backup(session: &Path, destination: &Path, workspace: &Path) -> Result<()> {
    let lock = SessionLock::acquire(session)?;
    let state = i_session::session_log::read(lock.path())?;
    let (history, folds) = recovered_session(&state, workspace)?;
    let card = crate::task_card::TaskCard::parse(&state["task_card"])?;
    let data = serde_json::to_vec(
        &json!({"version":1,"messages":history,"context_folds":folds,"task_card":card,
        "private_context_used":private_context_used(&state)?}),
    )?;
    ensure!(
        data.len() as u64 <= FILE_LIMIT,
        "session is too large to back up"
    );
    let packs = i_session::output_archive::pack_files(lock.path())?;
    private_dir(destination).context("backup directory must not already exist")?;
    let outputs = destination.join("outputs");
    private_dir(&outputs)?;
    let mut manifest = Bundle {
        version: 1,
        snapshot_sha256: hash(&data),
        outputs: BTreeMap::new(),
    };
    write_new(&destination.join("session.json"), &data)?;
    for path in packs {
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .context("invalid output filename")?;
        let bytes = read_file(&path, 64 * 1024 * 1024)?;
        write_new(&outputs.join(name), &bytes)?;
        manifest.outputs.insert(name.to_owned(), hash(&bytes));
    }
    sync_dir(&outputs)?;
    write_new(
        &destination.join("manifest.json"),
        &serde_json::to_vec_pretty(&manifest)?,
    )?;
    sync_dir(destination)?;
    sync_dir(parent(destination))?;
    println!(
        "Session backup: {} ({} output packs)",
        destination.display(),
        manifest.outputs.len()
    );
    Ok(())
}

// A missing checkpoint does not imply that its recovery data is disposable.
// Check before copying anything: fork rollback removes journals and image blobs.
fn check_new_destination(lock: &SessionLock, operation: &str) -> Result<()> {
    let session = lock.path();
    ensure!(
        absent(session)? && absent(&archive_dir(session)?)?,
        "{operation} destination already exists"
    );
    // A missing session log does not mean the user's editable transcript is gone.
    for extension in ["blobs", "segments", "context"] {
        ensure!(
            absent(&session.with_added_extension(extension))?,
            "{operation} destination has existing {extension}; choose a new session name"
        );
    }
    // Unlike the cleanup inventory, callers may use explicit non-*.json names.
    let name = session.file_name().context("session filename required")?;
    let prefix = format!("{}.journal-", name.to_string_lossy());
    for entry in fs::read_dir(parent(session))? {
        let filename = entry?.file_name();
        ensure!(
            !filename
                .to_string_lossy()
                .strip_prefix(&prefix)
                .is_some_and(is_generation),
            "{operation} destination has orphaned journal data; choose a new session name"
        );
    }
    Ok(())
}

pub(super) fn restore(session: &Path, source: &Path, workspace: &Path) -> Result<()> {
    ensure!(absent(session)?, "restore requires a new session name");
    let lock = SessionLock::acquire(session)?;
    check_new_destination(&lock, "restore")?;
    let session = lock.path();
    ensure!(
        fs::symlink_metadata(source)?.is_dir(),
        "expected a regular backup directory"
    );
    let manifest: Bundle =
        serde_json::from_slice(&read_file(&source.join("manifest.json"), MANIFEST_LIMIT)?)?;
    ensure!(
        manifest.version == 1 && manifest.outputs.len() <= i_session::output_archive::MAX_PACKS,
        "unsupported or oversized backup manifest"
    );
    let data = read_file(&source.join("session.json"), FILE_LIMIT)?;
    ensure!(
        hash(&data) == manifest.snapshot_sha256,
        "session backup checksum mismatch"
    );
    let mut state: Value = serde_json::from_slice(&data)?;
    ensure!(
        state["version"] == 1 && state["journal"].is_null(),
        "backup contains an unsupported session state"
    );
    let private = private_context_used(&state)?;
    let history = checked_history(state["messages"].take())?;
    let card = crate::task_card::TaskCard::parse(&state["task_card"])?;
    let mut restored = json!({
        "version":1,"workspace":workspace,"messages":history,"context_folds":state["context_folds"],"task_card":card,
        "private_context_used":private
    });
    drop(data);
    drop(history);
    let outputs = source.join("outputs");
    ensure!(
        fs::symlink_metadata(&outputs)?.is_dir(),
        "expected a regular backup outputs directory"
    );
    let stage = tempfile::tempdir_in(parent(session))?;
    let staged_session = stage.path().join("session.json");
    let staged_archive = archive_dir(&staged_session)?;
    private_dir(&staged_archive)?;
    let mut remaining = i_session::output_archive::SESSION_BYTES;
    for (name, expected) in &manifest.outputs {
        ensure!(
            i_session::output_archive::valid_pack_name(name),
            "invalid output pack name in manifest"
        );
        let data = read_file(&outputs.join(name), remaining)?;
        ensure!(
            hash(&data) == *expected,
            "output pack checksum mismatch: {name}"
        );
        remaining -= data.len() as u64;
        write_new(&staged_archive.join(name), &data)?;
    }
    i_session::output_archive::pack_files(&staged_session)?;
    i_session::session_log::segment_snapshot(&staged_session, &mut restored)?;
    let restored = serde_json::to_vec(&restored)?;
    ensure!(
        restored.len() <= i_session::session_log::SNAPSHOT_MAX,
        "restored session exceeds its size limit"
    );
    publish_restore(session, &staged_session, &manifest, || {
        write_new(session, &restored)
    })?;
    println!("Restored new session: {}", session.display());
    Ok(())
}

// The checkpoint is the commit point. Never roll back by sweeping a whole
// directory: even a valid pack may have been added by a different writer.
struct RestoreDir {
    path: PathBuf,
    identity: same_file::Handle,
    published: Vec<(PathBuf, PathBuf, String)>,
}

impl RestoreDir {
    fn create(path: PathBuf) -> Result<Self> {
        private_dir(&path)?;
        Ok(Self {
            identity: same_file::Handle::from_path(&path)?,
            path,
            published: Vec::new(),
        })
    }

    fn publish(&mut self, staged: PathBuf, digest: String) -> Result<()> {
        let dest = self
            .path
            .join(staged.file_name().context("missing restore filename")?);
        // Staging is on the same filesystem. Link without replacing anything,
        // keeping a witness to the file identity without holding up to 4096 FDs.
        fs::hard_link(&staged, &dest)
            .context("cannot publish restored file without overwriting")?;
        self.published.push((staged, dest, digest));
        Ok(())
    }

    fn rollback(self) {
        // A replaced directory, replaced file (even with identical bytes), or
        // in-place edit is not ours to delete. Leave uncertain files alone.
        if !fs::symlink_metadata(&self.path).is_ok_and(|m| m.is_dir())
            || !same_file::Handle::from_path(&self.path).is_ok_and(|dir| dir == self.identity)
        {
            return;
        }
        for (staged, dest, digest) in self.published {
            if read_file(&staged, FILE_LIMIT).is_ok_and(|data| hash(&data) == digest)
                && fs::symlink_metadata(&dest).is_ok_and(|m| m.is_file())
                && same_file::is_same_file(&staged, &dest).unwrap_or(false)
            {
                let _ = fs::remove_file(dest);
            }
        }
        let _ = fs::remove_dir(self.path);
    }
}

fn publish_restore(
    session: &Path,
    staged_session: &Path,
    manifest: &Bundle,
    checkpoint: impl FnOnce() -> Result<()>,
) -> Result<()> {
    let archive = archive_dir(session)?;
    let staged_archive = archive_dir(staged_session)?;
    let staged_parts = staged_session.with_added_extension("segments");
    let parts = session.with_added_extension("segments");
    ensure!(
        absent(&parts)?,
        "restore segment destination already exists"
    );
    let mut output_dir = None;
    let mut segment_dir = None;
    let result = (|| {
        if !manifest.outputs.is_empty() {
            let dir = output_dir.insert(RestoreDir::create(archive)?);
            for (name, digest) in &manifest.outputs {
                dir.publish(staged_archive.join(name), digest.clone())?;
            }
            sync_dir(&dir.path)?;
        }
        if staged_parts.try_exists()? {
            let dir = segment_dir.insert(RestoreDir::create(parts)?);
            for entry in fs::read_dir(staged_parts)? {
                let path = entry?.path();
                let digest = hash(&read_file(&path, FILE_LIMIT)?);
                dir.publish(path, digest)?;
            }
            sync_dir(&dir.path)?;
        }
        sync_dir(parent(session))?;
        checkpoint()
    })();
    if let Err(error) = result {
        for dir in [segment_dir, output_dir].into_iter().flatten() {
            dir.rollback();
        }
        return Err(error);
    }
    sync_dir(parent(session))
}

fn is_generation(generation: &str) -> bool {
    generation.len() == 32 && generation.bytes().all(|b| b.is_ascii_hexdigit())
}

fn log_name(name: &str) -> Option<(&str, &str)> {
    let (base, generation) = name.rsplit_once(".journal-")?;
    (base.ends_with(".json")
        && base
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        && is_generation(generation))
    .then_some((base, generation))
}

#[derive(Default)]
struct Inventory {
    images: u64,
    outputs: u64,
    kept_bytes: u64,
    candidates: Vec<(PathBuf, u64)>,
}

#[derive(Clone, Copy, Default)]
struct Cleanup {
    min_age: Duration,
    keep_bytes: u64,
}

fn idle_generation(session: &Path, workspace: &Path) -> Option<String> {
    let state = i_session::session_log::inspect(session).ok()?;
    if !i_session::session_log::belongs_to(&state, workspace) || !state["journal"].is_null() {
        return None;
    }
    Some(state["log_generation"].as_str()?.to_owned())
}

fn aged_log(log: &Path, policy: Cleanup) -> Option<u64> {
    let metadata = fs::symlink_metadata(log).ok()?;
    if !metadata.is_file()
        || SystemTime::now()
            .duration_since(metadata.modified().ok()?)
            .ok()?
            < STALE_AGE.max(policy.min_age)
    {
        return None;
    }
    Some(metadata.len())
}

fn inventory(dirs: &BTreeSet<PathBuf>, workspace: &Path, policy: Cleanup) -> Result<Inventory> {
    let mut result = Inventory::default();
    for dir in dirs {
        if absent(dir)? {
            continue;
        }
        ensure!(
            fs::symlink_metadata(dir)?.is_dir(),
            "not a regular sessions directory: {}",
            dir.display()
        );
        // Old generations share one snapshot; do not replay it for every file.
        let mut generations = BTreeMap::new();
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            if entry.file_type()?.is_file() {
                if let Some((base, generation)) = log_name(name)
                    && let Some(bytes) = aged_log(&entry.path(), policy)
                    && let Some(current) =
                        generations
                            .entry(dir.join(base))
                            .or_insert_with_key(|session| {
                                if SessionLock::is_busy(session).ok()? {
                                    return None;
                                }
                                idle_generation(session, workspace)
                            })
                    && !generation.eq_ignore_ascii_case(current)
                {
                    result.candidates.push((entry.path(), bytes));
                } else if name.ends_with(".json") || log_name(name).is_some() {
                    result.kept_bytes += entry.metadata()?.len();
                }
            } else if entry.file_type()?.is_dir()
                && (name.ends_with(".json.outputs") || name.ends_with(".json.blobs"))
            {
                for file in fs::read_dir(entry.path())? {
                    let file = file?;
                    if file.file_type()?.is_file() {
                        let bytes = file.metadata()?.len();
                        result.kept_bytes += bytes;
                        if name.ends_with(".blobs") {
                            result.images += bytes;
                        } else {
                            result.outputs += bytes;
                        }
                    }
                }
            }
        }
    }
    result.candidates.sort_by_cached_key(|(path, _)| {
        (
            fs::symlink_metadata(path).and_then(|m| m.modified()).ok(),
            path.clone(),
        )
    });
    let mut excess = result
        .candidates
        .iter()
        .map(|(_, n)| *n)
        .sum::<u64>()
        .saturating_sub(policy.keep_bytes);
    result.candidates.retain(|(_, n)| {
        if excess == 0 && policy.keep_bytes != 0 {
            result.kept_bytes += n;
            return false;
        }
        excess = excess.saturating_sub(*n);
        true
    });
    Ok(result)
}

fn storage_warning(category: &str, bytes: u64, limit: &str) -> Result<Option<String>> {
    let mib: u32 = limit
        .parse()
        .with_context(|| format!("invalid {category} storage threshold in MiB"))?;
    let excess = bytes.saturating_sub(u64::from(mib) * 1024 * 1024);
    Ok((excess > 0).then(|| format!("{category}: {excess} bytes above {mib} MiB advisory limit; retained for session recovery.")))
}

#[test]
fn storage_limits_only_report_excess() {
    assert!(storage_warning("images", 1048576, "1").unwrap().is_none());
    assert!(
        storage_warning("images", 1048577, "1")
            .unwrap()
            .unwrap()
            .contains("1 bytes above")
    );
    assert!(storage_warning("outputs", 1, "-1").is_err());
}

pub(super) fn clean(
    workspace: &Workspace,
    apply: bool,
    hours: Option<u32>,
    keep_mib: Option<u32>,
    orphan_images: bool,
) -> Result<()> {
    let policy = Cleanup {
        min_age: Duration::from_secs(u64::from(hours.unwrap_or(24)) * 3600),
        keep_bytes: u64::from(keep_mib.unwrap_or(0)) * 1024 * 1024,
    };
    let mut dirs = BTreeSet::from([workspace.path(".i/sessions")?]);
    if let Some(store) = i_services::existing_workspace_store(&workspace.root)? {
        dirs.insert(store.join("sessions"));
    }
    let inventory = inventory(&dirs, &workspace.root, policy)?;
    let mut orphans = BTreeMap::new();
    if orphan_images {
        for dir in &dirs {
            if absent(dir)? {
                continue;
            }
            for entry in fs::read_dir(dir)? {
                let entry = entry?;
                let name = entry.file_name();
                let Some(base) = name
                    .to_str()
                    .and_then(|n| n.strip_suffix(".blobs"))
                    .filter(|n| n.ends_with(".json"))
                else {
                    continue;
                };
                let session = dir.join(base);
                if entry.file_type()?.is_dir()
                    && matches!(SessionLock::is_busy(&session), Ok(false))
                    && let Ok(files) = i_session::session_images::unreferenced(
                        &session,
                        &workspace.root,
                        policy.min_age,
                    )
                    && !files.is_empty()
                {
                    for (path, size) in &files {
                        println!("Orphan image: {size} bytes  {}", path.display());
                    }
                    orphans.insert(session, files);
                }
            }
        }
    }
    let orphan_bytes: u64 = orphans.values().flatten().map(|(_, size)| size).sum();
    for (path, bytes) in &inventory.candidates {
        println!("Candidate: {bytes} bytes  {}", path.display());
    }
    let total: u64 = inventory.candidates.iter().map(|(_, size)| size).sum();
    let total = total + orphan_bytes;
    println!(
        "Reclaimable: {total} bytes. Retained session storage: {} bytes.",
        inventory.kept_bytes.saturating_sub(orphan_bytes)
    );
    println!(
        "Retained: snapshots and journals {} bytes; images {} bytes; tool outputs {} bytes.",
        inventory.kept_bytes - inventory.images - inventory.outputs,
        inventory.images.saturating_sub(orphan_bytes),
        inventory.outputs
    );
    for (category, bytes, key) in [
        ("images", inventory.images, "I_WARN_IMAGES_MIB"),
        ("outputs", inventory.outputs, "I_WARN_OUTPUTS_MIB"),
        (
            "history",
            inventory.kept_bytes - inventory.images - inventory.outputs,
            "I_WARN_HISTORY_MIB",
        ),
    ] {
        if let Ok(limit) = std::env::var(key)
            && let Some(message) = storage_warning(category, bytes, &limit)?
        {
            println!("{message}");
        }
    }
    if inventory.images + inventory.outputs > inventory.kept_bytes / 2 {
        println!(
            "Attachments dominate storage. Review large sessions and verify backups before removing anything; referenced attachments are retained."
        );
    }
    if !apply || (inventory.candidates.is_empty() && orphans.is_empty()) {
        println!("No files removed. Use --apply-cleanup to confirm deletion of listed candidates.");
        return Ok(());
    }
    ensure!(
        prompt("Delete the listed cleanup candidates? [y/N] ")?.eq_ignore_ascii_case("y"),
        "cleanup cancelled"
    );
    for (session, preview) in orphans {
        let Ok(lock) = SessionLock::acquire(&session) else {
            continue;
        };
        if lock.path() != session {
            continue;
        }
        if let Ok(files) =
            i_session::session_images::unreferenced(lock.path(), &workspace.root, policy.min_age)
        {
            for entry in files {
                if preview.contains(&entry) {
                    fs::remove_file(&entry.0)?;
                    println!("Removed unreferenced image: {}", entry.0.display());
                }
            }
        }
    }
    let (removed, skipped) = remove_candidates(inventory.candidates, &workspace.root, policy)?;
    println!(
        "Removed {removed} stale journals; skipped {skipped} candidates that could not be revalidated."
    );
    Ok(())
}

fn remove_candidates(
    candidates: Vec<(PathBuf, u64)>,
    workspace: &Path,
    policy: Cleanup,
) -> Result<(usize, usize)> {
    let mut removed = 0;
    let mut skipped = 0;
    let mut groups = BTreeMap::<_, Vec<_>>::new();
    for (path, expected) in candidates {
        let Some((base, generation)) = path.file_name().and_then(|n| n.to_str()).and_then(log_name)
        else {
            continue;
        };
        groups.entry(path.with_file_name(base)).or_default().push((
            generation.to_owned(),
            path,
            expected,
        ));
    }
    for (session, group) in groups {
        let Ok(lock) = SessionLock::acquire(&session) else {
            skipped += group.len();
            continue;
        };
        let Some(current) =
            idle_generation(lock.path(), workspace).filter(|_| lock.path() == session)
        else {
            skipped += group.len();
            continue;
        };
        for (generation, path, expected) in group {
            if generation.eq_ignore_ascii_case(&current)
                || aged_log(&path, policy) != Some(expected)
            {
                skipped += 1;
                continue;
            }
            fs::remove_file(path)?;
            removed += 1;
        }
    }
    Ok((removed, skipped))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seed(root: &Path, session: &Path) {
        let mut writer = i_session::session_log::Writer::open(session, root).unwrap();
        let history = [
            json!({"role":"system","content":"rules"}),
            json!({"role":"user","content":"preserve me"}),
        ];
        writer.commit(&history[..1], &Value::Null).unwrap();
        writer
            .commit(&history, &json!({"example":"fold metadata"}))
            .unwrap();
        writer
            .begin(
                &json!({"assistant":{"role":"assistant","content":null,"tool_calls":[
            {"id":"pending","type":"function","function":{"name":"write","arguments":"{}"}}
        ]},"calls":[{"id":"pending","status":"waiting_approval"}]}),
            )
            .unwrap();
    }

    #[test]
    fn invalid_worktree_names_are_rejected_before_touching_the_source_or_repository() -> Result<()>
    {
        let dir = tempfile::tempdir()?;
        let root = dunce::canonicalize(dir.path())?;
        let session = root.join("source.json");
        seed(&root, &session);
        let before = i_session::session_log::read(&session)?;
        let names = || {
            fs::read_dir(&root)?
                .map(|e| e.map(|e| e.file_name()))
                .collect::<io::Result<BTreeSet<_>>>()
        };
        let entries = names()?;
        for name in ["", &"x".repeat(49), "with/slash", "trial-_1.."] {
            let error = fork_worktree(&session, &root, name).unwrap_err();
            assert_eq!(error.to_string(), "invalid worktree name");
            assert_eq!(names()?, entries);
        }
        assert_eq!(i_session::session_log::read(&session)?, before);
        Ok(())
    }

    #[test]
    fn fork_omits_future_evidence_and_never_copies_a_pending_tool_batch() {
        let dir = tempfile::tempdir().unwrap();
        let root = dunce::canonicalize(dir.path()).unwrap();
        let source = root.join("source.json");
        let branch_path = root.join("fork.json");
        let mut batch = i_session::output_archive::Batch::new();
        let (included, _) = batch.push("read", "old evidence").unwrap();
        let (omitted, _) = batch.push("read", "future evidence").unwrap();
        batch.commit(&source).unwrap();
        let history = vec![
            json!({"role":"system","content":"rules"}),
            json!({"role":"user","content":"first"}),
            json!({"role":"assistant","tool_calls":[{"id":"t","type":"function","function":{"name":"read","arguments":"{}"}}]}),
            json!({"role":"tool","tool_call_id":"t","content":format!("[Tool output {included}: archived]")}),
            json!({"role":"assistant","content":"finished"}),
            json!({"role":"user","content":"later"}),
        ];
        let mut writer = i_session::session_log::Writer::open(&source, &root).unwrap();
        writer.commit(&history, &Value::Null).unwrap();
        writer
            .set_task_card(Some(json!({"goal":"remember"})))
            .unwrap();
        writer
            .begin(&json!({"calls":[{"id":"pending","status":"waiting_approval"}]}))
            .unwrap();
        let before = i_session::session_log::read(&source).unwrap();
        fork(&source, &branch_path, Some(5), &root).unwrap();
        let branch = i_session::session_log::read(&branch_path).unwrap();
        assert_eq!(branch["messages"], json!(&history[..5]));
        assert_eq!(branch["fork_origin"]["parent"], "source");
        assert_eq!(branch["fork_origin"]["through"], 5);
        assert!(branch["fork_origin"]["anchor"].is_string());
        assert_eq!(
            i_session::session_log::index::Index::shared(&branch_path, Some(&root))
                .unwrap()
                .metadata["fork_origin"],
            branch["fork_origin"]
        );
        assert!(branch["journal"].is_null());
        assert_eq!(branch["task_card"]["goal"], "remember");
        assert_eq!(i_session::session_log::read(&source).unwrap(), before);
        assert!(
            i_session::output_archive::page(&branch_path, &included, 0, 30)
                .unwrap()
                .is_some()
        );
        assert!(
            i_session::output_archive::page(&branch_path, &omitted, 0, 30)
                .unwrap()
                .is_none()
        );
        assert_eq!(
            i_session::output_archive::list(&branch_path, 0).unwrap()["outputs"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert!(fork(&source, &root.join("invalid.json"), Some(3), &root).is_err());
    }

    #[tokio::test]
    async fn rewind_intent_recovers_after_partial_apply_without_clobbering_edits() -> Result<()> {
        use i::workspace::rewind::{FileChange, plan::review_with_intent};
        let dir = tempfile::tempdir()?;
        let root = dunce::canonicalize(dir.path())?;
        let native = i::platform::native::NativeFs::new(root.clone())?;
        let turn = "a".repeat(32);
        let id = format!("turn-{turn}-3");
        let mut rows = Vec::new();
        for (i, path) in ["a", "b", "c"].iter().enumerate() {
            fs::write(root.join(path), "new")?;
            let mut item = json!(FileChange::plan(path, Some("old".into()), "new").unwrap());
            item["turn"] = json!(turn);
            item["position"] = json!(i);
            rows.push(item);
        }
        let journal = root.join("intent");
        let result = review_with_intent(
            &native,
            &rows,
            &id,
            true,
            |_| Ok(()),
            None,
            |keys| {
                write_new(&journal, &serde_json::to_vec(keys)?)?;
                fs::write(root.join("b"), "editor")?;
                Ok(())
            },
        )
        .await;
        assert!(result.is_err());
        assert_eq!(fs::read_to_string(root.join("a"))?, "old");
        assert_eq!(fs::read_to_string(root.join("b"))?, "editor");
        let saved: Vec<String> = serde_json::from_slice(&fs::read(&journal)?)?;
        let resume = |keys| {
            review_with_intent(
                &native,
                &rows,
                &id,
                true,
                |_| Ok(()),
                Some(keys),
                |_| panic!("duplicate intent"),
            )
        };
        assert!(resume(&saved).await.is_err());
        assert_eq!(fs::read_to_string(root.join("c"))?, "new");
        fs::write(root.join("b"), "new")?;
        assert!(resume(&saved[..2]).await.is_err());
        assert!(resume(&saved).await?.text.contains("Already restored: a"));
        assert_eq!(
            resume(&saved)
                .await?
                .text
                .matches("Already restored")
                .count(),
            3
        );
        for path in ["a", "b", "c"] {
            assert_eq!(fs::read_to_string(root.join(path))?, "old");
        }
        Ok(())
    }

    #[tokio::test]
    async fn tracked_text_rewind_is_explicit_and_refuses_changed_content() {
        let dir = tempfile::tempdir().unwrap();
        let root = dunce::canonicalize(dir.path()).unwrap();
        let path = root.join("evidence.txt");
        fs::write(&path, "old\n").unwrap();
        let workspace = i::workspace::Workspace::new(
            i::platform::native::NativeFs::new(root).unwrap(),
            i::workspace::Limits::browser(),
        );
        let recorded = std::cell::RefCell::new(None);
        workspace
            .execute_recorded(
                "edit",
                &json!({"path":"evidence.txt","edits":[{"old":"old","new":"new"}]}),
                Some(|change| {
                    recorded.replace(Some(change));
                    std::future::ready(Ok(()))
                }),
            )
            .await
            .unwrap();
        let change = recorded.into_inner().unwrap();
        let preview = change.apply(&workspace.fs, false).await.unwrap();
        assert!(preview.contains("-new") && preview.contains("+old"));
        assert_eq!(fs::read_to_string(&path).unwrap(), "new\n");
        fs::write(&path, "manual").unwrap();
        assert!(change.apply(&workspace.fs, true).await.is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), "manual");
        fs::write(&path, "new\n").unwrap();
        change.apply(&workspace.fs, true).await.unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "old\n");
    }

    #[test]
    fn segmented_backup_restores_independently() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dunce::canonicalize(dir.path())?;
        let path = root.join("test.json");
        let mut history = vec![json!({"role":"system","content":"original"})];
        for _ in 0..33 {
            history.push(json!({"role":"user","content":"a".repeat(1024*1024)}));
        }
        i_session::session_log::Writer::open(&path, &root)?.commit(&history, &Value::Null)?;
        let bundle = root.join("backup");
        backup(&path, &bundle, &root)?;
        let restored = root.join("restored.json");
        restore(&restored, &bundle, &root)?;
        assert!(root.join("restored.json.segments").is_dir());
        assert_eq!(
            i_session::session_log::read(&restored)?["messages"]
                .as_array()
                .unwrap(),
            &history
        );
        Ok(())
    }

    #[test]
    fn backup_materializes_image_references_into_a_portable_checkpoint() {
        let dir = tempfile::tempdir().unwrap();
        let root = dunce::canonicalize(dir.path()).unwrap();
        let session = root.join("original.json");
        let image = json!({"type":"image_url","image_url":{"url":"data:image/png;base64,fixture"}});
        let history = vec![
            json!({"role":"system","content":"rules"}),
            json!({"role":"user","content":[image]}),
        ];
        i_session::session_log::Writer::open(&session, &root)
            .unwrap()
            .commit(&history, &Value::Null)
            .unwrap();
        let bundle = root.join("backup");
        backup(&session, &bundle, &root).unwrap();
        i_session::session_images::remove(&session).unwrap();
        let restored = root.join("restored.json");
        restore(&restored, &bundle, &root).unwrap();
        assert_eq!(
            i_session::session_log::read(&restored).unwrap()["messages"],
            json!(history)
        );
    }

    #[test]
    fn backup_roundtrip_verifies_packs_and_does_not_restore_pending_approval() {
        let dir = tempfile::tempdir().unwrap();
        let root = dunce::canonicalize(dir.path()).unwrap();
        let session = root.join("original.json");
        seed(&root, &session);
        let mut pack = i_session::output_archive::Batch::new();
        let (id, _) = pack.push("read", "long evidence").unwrap();
        pack.commit(&session).unwrap();
        let bundle = root.join("backup");
        backup(&session, &bundle, &root).unwrap();
        assert!(backup(&session, &bundle, &root).is_err());
        let other_root = root.join("new-workspace");
        fs::create_dir(&other_root).unwrap();
        let restored = other_root.join("restored.json");
        restore(&restored, &bundle, &other_root).unwrap();
        let state = i_session::session_log::read(&restored).unwrap();
        assert_eq!(state["workspace"], json!(other_root));
        assert_eq!(state["messages"][1]["content"], "preserve me");
        assert!(
            state["messages"].as_array().unwrap().last().unwrap()["content"]
                .as_str()
                .unwrap()
                .contains("not executed")
        );
        assert!(state["journal"].is_null());
        assert_eq!(state["context_folds"]["example"], "fold metadata");
        assert_eq!(
            i_session::output_archive::page(&restored, &id, 0, 100)
                .unwrap()
                .unwrap()["text"],
            "long evidence"
        );
        assert!(restore(&restored, &bundle, &other_root).is_err());
        let orphan_target = other_root.join("orphan.json");
        let orphan_log = other_root.join(format!("orphan.json.journal-{}", "c".repeat(32)));
        fs::write(&orphan_log, "retained").unwrap();
        assert!(restore(&orphan_target, &bundle, &other_root).is_err());
        assert!(!orphan_target.exists() && orphan_log.is_file());
        let pack = fs::read_dir(bundle.join("outputs"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        fs::write(pack, "tampered").unwrap();
        let bad = other_root.join("tampered.json");
        assert!(restore(&bad, &bundle, &other_root).is_err());
        assert!(absent(&bad).unwrap() && absent(&archive_dir(&bad).unwrap()).unwrap());
    }

    #[test]
    fn failed_fork_must_not_clean_up_recovery_data_from_an_older_session() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dunce::canonicalize(dir.path())?;
        let source = root.join("source.json");
        seed(&root, &source);
        let before = i_session::session_log::read(&source)?;
        let target = root.join("retry.json");
        let log = root.join(format!("retry.json.journal-{}", "b".repeat(32)));
        let images = root.join("retry.json.blobs");
        fs::create_dir(&images)?;
        let image = images.join(format!("{}.img", hash(b"image")));
        fs::write(&image, b"image")?;
        fs::write(&log, b"old generation")?;
        // Force the copy step to fail if a fork starts without checking the target.
        let broken = archive_dir(&source)?;
        fs::write(&broken, b"not an archive directory")?;
        let err = fork(&source, &target, None, &root).unwrap_err();
        assert!(
            log.is_file() && image.is_file(),
            "rollback lost old data: {err:#}"
        );
        assert_eq!(fs::read(log)?, b"old generation");
        assert_eq!(fs::read(image)?, b"image");
        assert!(absent(&target)? && absent(&archive_dir(&target)?)?);
        // A genuinely new destination reaches the copy failure, releases the
        // lock and can be retried after the source archive has been repaired.
        let fresh = root.join("fresh.json");
        let error = fork(&source, &fresh, None, &root).unwrap_err();
        assert!(error.to_string().contains("not a regular directory"));
        assert!(absent(&fresh)? && absent(&archive_dir(&fresh)?)?);
        assert_eq!(fs::read(&broken)?, b"not an archive directory");
        fs::remove_file(broken)?;
        fork(&source, &fresh, None, &root)?;
        let created = i_session::session_log::read(&fresh)?;
        assert_eq!(created["messages"], before["messages"]);
        assert!(created["journal"].is_null());
        assert_eq!(i_session::session_log::read(&source)?, before);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn backup_does_not_treat_an_invalid_destination_parent_as_absent() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dunce::canonicalize(dir.path())?;
        let source = root.join("source.json");
        let mut writer = i_session::session_log::Writer::open(&source, &root)?;
        writer.commit(
            &[
                json!({"role":"system","content":"rules"}),
                json!({"role":"user","content":"original"}),
            ],
            &Value::Null,
        )?;
        drop(writer);
        let before = i_session::session_log::read(&source)?;
        let file = root.join("not-a-directory");
        fs::write(&file, b"untouched")?;
        let target = file.join("backup");
        assert!(absent(&target).is_err());
        let error = backup(&source, &target, &root).unwrap_err();
        assert!(error.to_string().contains("backup directory"));
        assert_eq!(fs::read(&file)?, b"untouched");
        assert_eq!(i_session::session_log::read(&source)?, before);
        assert!(!SessionLock::is_busy(&source)?);
        backup(&source, &root.join("valid"), &root)?;
        Ok(())
    }

    fn check_orphaned_draft(restoring: bool) -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dunce::canonicalize(dir.path())?;
        let source = root.join("source.json");
        seed(&root, &source);
        let before = i_session::session_log::read(&source)?;
        let bundle = root.join("backup");
        backup(&source, &bundle, &root)?;
        let target = root.join("new session.data");
        let draft_dir = target.with_added_extension("context");
        fs::create_dir(&draft_dir)?;
        let draft = draft_dir.join("transcript.json");
        let edited = r#"[{"role":"user","content":"unpublished draft"}]"#;
        fs::write(&draft, edited)?;
        let create = || {
            if restoring {
                restore(&target, &bundle, &root)
            } else {
                fork(&source, &target, None, &root)
            }
        };
        let error = create().unwrap_err();
        assert!(error.to_string().contains("existing context"), "{error:#}");
        assert_eq!(fs::read_to_string(&draft)?, edited);
        assert!(absent(&target)?);
        assert!(absent(&archive_dir(&target)?)?);
        assert!(!SessionLock::is_busy(&target)?);
        assert_eq!(i_session::session_log::read(&source)?, before);
        let saved = root.join("saved-draft");
        fs::rename(&draft_dir, &saved)?;
        create()?;
        assert_eq!(fs::read_to_string(saved.join("transcript.json"))?, edited);
        assert!(absent(&draft_dir)?);
        let created = i_session::session_log::read(&target)?;
        assert_eq!(created["messages"][1]["content"], "preserve me");
        assert_eq!(i_session::session_log::read(&source)?, before);
        Ok(())
    }

    #[test]
    fn fork_refuses_orphaned_working_draft() -> Result<()> {
        check_orphaned_draft(false)
    }

    #[test]
    fn restore_refuses_orphaned_working_draft() -> Result<()> {
        check_orphaned_draft(true)
    }

    #[cfg(unix)]
    #[test]
    fn missing_draft_link_target_does_not_make_a_session_name_available() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dunce::canonicalize(dir.path())?;
        let source = root.join("source.json");
        seed(&root, &source);
        let before = i_session::session_log::read(&source)?;
        let bundle = root.join("backup");
        backup(&source, &bundle, &root)?;
        let target = root.join("new");
        let context = root.join("new.context");
        let offline = root.join("offline-drafts");
        std::os::unix::fs::symlink(&offline, &context)?;
        for restoring in [false, true] {
            let error = if restoring {
                restore(&target, &bundle, &root)
            } else {
                fork(&source, &target, None, &root)
            }
            .unwrap_err();
            assert!(error.to_string().contains("existing context"));
            assert_eq!(fs::read_link(&context)?, offline);
            assert!(absent(&offline)?);
            assert!(absent(&target)?);
            assert!(absent(&archive_dir(&target)?)?);
            assert!(!SessionLock::is_busy(&target)?);
        }
        assert_eq!(i_session::session_log::read(&source)?, before);
        Ok(())
    }

    #[test]
    fn fork_and_restore_require_an_unused_name_including_sidecars() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dunce::canonicalize(dir.path())?;
        let source = root.join("source.json");
        let mut writer = i_session::session_log::Writer::open(&source, &root)?;
        writer.commit(
            &[
                json!({"role":"system","content":"rules"}),
                json!({"role":"user","content":"saved"}),
            ],
            &Value::Null,
        )?;
        writer.mark_private_context()?;
        let before = i_session::session_log::read(&source)?;
        let bundle = root.join("backup");
        backup(&source, &bundle, &root)?;
        for restoring in [true, false] {
            let create = |path: &Path| {
                if restoring {
                    restore(path, &bundle, &root)
                } else {
                    fork(&source, path, None, &root)
                }
            };
            let name = if restoring {
                "restore.json"
            } else {
                "fork.json"
            };
            let target = root.join(name);
            for ext in ["blobs", "segments", "outputs"] {
                let folder = root.join(format!("{name}.{ext}"));
                fs::create_dir(&folder)?;
                let evidence = folder.join("previous");
                fs::write(&evidence, b"retain")?;
                assert!(create(&target).is_err(), "unexpected reuse: {folder:?}");
                assert!(absent(&target)?);
                assert_eq!(fs::read(&evidence)?, b"retain");
                fs::remove_file(evidence)?;
                fs::remove_dir(folder)?;
            }
            let generation = "C".repeat(32);
            for base in [name, "my session.data"] {
                let log = root.join(format!("{base}.journal-{generation}"));
                fs::write(&log, b"retained")?;
                assert!(
                    create(&root.join(base)).is_err(),
                    "unexpected journal reuse: {base}"
                );
                assert!(absent(&root.join(base))?);
                assert_eq!(fs::read(&log)?, b"retained");
                fs::remove_file(log)?;
            }
            let other = root.join(format!("{name}.other.journal-{generation}"));
            fs::write(&other, b"other session")?;
            create(&target)?;
            let created = i_session::session_log::read(&target)?;
            assert_eq!(created["messages"], before["messages"]);
            assert_eq!(created["private_context_used"], true);
            assert!(create(&target).is_err());
            assert_eq!(i_session::session_log::read(&target)?, created);
            assert_eq!(fs::read(other)?, b"other session");
            assert_eq!(i_session::session_log::read(&source)?, before);
        }
        Ok(())
    }

    #[test]
    fn interrupted_private_reply_is_withheld_and_never_resumes_a_pending_approval() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dunce::canonicalize(dir.path())?;
        let source = root.join("in-flight.json");
        let report = root.join("report.md");
        let bundle = root.join("backup");
        let restored = root.join("restored.json");
        let mut state = json!({
            "version": 1, "workspace": root, "private_context_used": false,
            "messages": [{"role":"system","content":"rules"},
                         {"role":"user","content":"private fixture"}],
            "journal": {
                "assistant": {"role":"assistant", "content":null, "_i_private_context_used":"true",
                    "tool_calls":[{"id":"pending","type":"function",
                        "function":{"name":"write","arguments":"{}"}}]},
                "calls":[{"id":"pending","status":"waiting_approval"}]
            }
        });
        let invalid = serde_json::to_vec(&state)?;
        fs::write(&source, &invalid)?;
        for result in [
            export(&source, &root, Some(&report), &[]),
            backup(&source, &bundle, &root),
        ] {
            assert!(result.unwrap_err().to_string().contains("privacy marker"));
        }
        assert!(absent(&bundle)? && absent(&report)?);
        assert_eq!(fs::read(&source)?, invalid);

        state["journal"]["assistant"]["_i_private_context_used"] = json!(true);
        let before = serde_json::to_vec(&state)?;
        fs::write(&source, &before)?;
        export(&source, &root, Some(&report), &["not-selected".into()])?;
        let text = fs::read_to_string(&report)?;
        assert!(text.contains("withheld") && !text.contains("private fixture"));
        backup(&source, &bundle, &root)?;
        restore(&restored, &bundle, &root)?;
        let after = i_session::session_log::read(&restored)?;
        assert_eq!(after["private_context_used"], true);
        assert!(after["journal"].is_null());
        assert_eq!(after["messages"][3]["tool_call_id"], "pending");
        assert!(
            after["messages"][3]["content"]
                .as_str()
                .unwrap()
                .contains("not executed")
        );
        assert_eq!(fs::read(&source)?, before);
        Ok(())
    }

    #[test]
    fn privacy_flags_survive_legacy_backups_and_cannot_be_silently_downgraded() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dunce::canonicalize(dir.path())?;
        let source = root.join("source.json");
        let bundle = root.join("bundle");
        let target = root.join("new.json");
        let forked = root.join("branch.json");
        let report = root.join("report.md");
        let legacy = json!({"version":1,"workspace":root,"messages":[
            {"role":"system","content":"rules"},
            {"role":"user","content":"fixture dialogue"}
        ]});
        for (in_message, marker) in [
            (false, json!("true")),
            (true, json!(1)),
            (false, Value::Null),
        ] {
            let mut state = legacy.clone();
            if in_message {
                state["messages"][1]["_i_private_context_used"] = marker;
            } else {
                state["private_context_used"] = marker;
            }
            let bytes = serde_json::to_vec(&state)?;
            fs::write(&source, &bytes)?;
            for result in [
                export(&source, &root, Some(&report), &[]),
                backup(&source, &bundle, &root),
                fork(&source, &forked, None, &root),
            ] {
                assert!(result.unwrap_err().to_string().contains("privacy marker"));
            }
            assert_eq!(fs::read(&source)?, bytes);
            for path in [&report, &bundle, &forked] {
                assert!(absent(path)?);
            }
        }
        let mut marked = legacy;
        marked["messages"][1]["_i_private_context_used"] = json!(true);
        fs::write(&source, serde_json::to_vec(&marked)?)?;
        fork(&source, &forked, None, &root)?;
        backup(&source, &bundle, &root)?;
        restore(&target, &bundle, &root)?;
        for session in [forked, target] {
            assert_eq!(
                i_session::session_log::read(&session)?["private_context_used"],
                true
            );
            let output = session.with_extension("md");
            export(&session, &root, Some(&output), &["not-selected".into()])?;
            let text = fs::read_to_string(output)?;
            assert!(text.contains("withheld") && !text.contains("fixture dialogue"));
        }
        Ok(())
    }

    #[test]
    fn restore_rejects_damaged_or_incomplete_bundles_before_publishing() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dunce::canonicalize(dir.path())?;
        let session = root.join("source.json");
        seed(&root, &session);
        let before = i_session::session_log::read(&session)?;
        let bundle = root.join("backup");
        backup(&session, &bundle, &root)?;
        let manifest = bundle.join("manifest.json");
        let snapshot = bundle.join("session.json");
        let original_manifest = fs::read(&manifest)?;
        let original_snapshot = fs::read(&snapshot)?;
        let target = root.join("new.json");
        let rejected = |reason: &str| -> Result<()> {
            let error = restore(&target, &bundle, &root).unwrap_err();
            assert!(error.to_string().contains(reason), "{reason}: {error:#}");
            assert!(absent(&target)? && absent(&archive_dir(&target)?)?);
            assert!(absent(&target.with_added_extension("segments"))?);
            assert!(!SessionLock::is_busy(&target)?);
            assert_eq!(i_session::session_log::read(&session)?, before);
            Ok(())
        };
        for (field, value, reason) in [
            ("version", json!(2), "unsupported or oversized"),
            ("snapshot_sha256", json!("invalid"), "checksum mismatch"),
            (
                "outputs",
                json!({"bad-name":"unused"}),
                "invalid output pack name",
            ),
        ] {
            let mut changed: Value = serde_json::from_slice(&original_manifest)?;
            changed[field] = value;
            fs::write(&manifest, serde_json::to_vec(&changed)?)?;
            rejected(reason)?;
        }
        fs::remove_file(&manifest)?;
        fs::create_dir(&manifest)?;
        fs::write(manifest.join("unrelated"), b"keep")?;
        rejected("not a regular file")?;
        assert_eq!(fs::read(manifest.join("unrelated"))?, b"keep");
        fs::remove_file(manifest.join("unrelated"))?;
        fs::remove_dir(&manifest)?;
        File::create(&manifest)?.set_len(MANIFEST_LIMIT + 1)?;
        rejected("over size limit")?;
        for (key, value) in [("version", json!(0)), ("journal", json!({"calls":[]}))] {
            let mut state: Value = serde_json::from_slice(&original_snapshot)?;
            state[key] = value;
            let data = serde_json::to_vec(&state)?;
            let mut valid: Value = serde_json::from_slice(&original_manifest)?;
            valid["snapshot_sha256"] = json!(hash(&data));
            fs::write(&snapshot, &data)?;
            fs::write(&manifest, serde_json::to_vec(&valid)?)?;
            rejected("unsupported session state")?;
            assert_eq!(fs::read(&snapshot)?, data);
        }
        let mut legacy: Value = serde_json::from_slice(&original_snapshot)?;
        legacy
            .as_object_mut()
            .unwrap()
            .remove("private_context_used");
        for on_row in [false, true] {
            let mut invalid = legacy.clone();
            if on_row {
                invalid["messages"][1]["_i_private_context_used"] = json!("true");
            } else {
                invalid["private_context_used"] = json!(1);
            }
            let bytes = serde_json::to_vec(&invalid)?;
            let mut valid: Value = serde_json::from_slice(&original_manifest)?;
            valid["snapshot_sha256"] = json!(hash(&bytes));
            fs::write(&snapshot, &bytes)?;
            fs::write(&manifest, serde_json::to_vec(&valid)?)?;
            rejected("privacy marker")?;
            assert_eq!(fs::read(&snapshot)?, bytes);
        }
        let bytes = serde_json::to_vec(&legacy)?;
        let mut valid: Value = serde_json::from_slice(&original_manifest)?;
        valid["snapshot_sha256"] = json!(hash(&bytes));
        fs::write(&snapshot, bytes)?;
        fs::write(&manifest, serde_json::to_vec(&valid)?)?;
        let outputs = bundle.join("outputs");
        fs::remove_dir(&outputs)?;
        fs::write(&outputs, "invalid")?;
        rejected("regular backup outputs directory")?;
        fs::remove_file(&outputs)?;
        fs::create_dir(outputs)?;
        restore(&target, &bundle, &root)?;
        let restored = i_session::session_log::read(&target)?;
        assert_eq!(restored["messages"][1], before["messages"][1]);
        assert!(restored["journal"].is_null());
        Ok(())
    }

    #[test]
    fn late_restore_conflict_rolls_back_only_the_published_files() -> Result<()> {
        for (packs, segmented) in [(false, false), (true, false), (false, true), (true, true)] {
            let root = tempfile::tempdir()?;
            let target = root.path().join("new.json");
            let stage = tempfile::tempdir_in(root.path())?;
            let staged = stage.path().join("session.json");
            let mut manifest = Bundle {
                version: 1,
                snapshot_sha256: hash(b"new"),
                outputs: BTreeMap::new(),
            };
            if packs {
                let mut batch = i_session::output_archive::Batch::new();
                batch.push("read", "restored").unwrap();
                batch.commit(&staged)?;
                for file in i_session::output_archive::pack_files(&staged)? {
                    manifest.outputs.insert(
                        file.file_name().unwrap().to_str().unwrap().to_owned(),
                        hash(&fs::read(file)?),
                    );
                }
            }
            let parts = target.with_added_extension("segments");
            if segmented {
                let dir = staged.with_added_extension("segments");
                private_dir(&dir)?;
                write_new(&dir.join("part.zst"), b"fixture")?;
            }
            let mut extra = i_session::output_archive::Batch::new();
            let (id, _) = extra.push("read", "unrelated").unwrap();
            let err = publish_restore(&target, &staged, &manifest, || {
                assert_eq!(
                    i_session::output_archive::pack_files(&target)?.len(),
                    usize::from(packs)
                );
                assert_eq!(parts.join("part.zst").try_exists()?, segmented);
                write_new(&target, b"other session")?;
                extra.commit(&target)?;
                if segmented {
                    write_new(&parts.join("unrelated"), b"other segment")?;
                }
                write_new(&target, b"new")
            })
            .unwrap_err();
            assert_eq!(
                err.downcast_ref::<io::Error>().map(io::Error::kind),
                Some(io::ErrorKind::AlreadyExists)
            );
            drop(stage);
            assert_eq!(fs::read(&target)?, b"other session");
            assert!(!parts.join("part.zst").try_exists()?);
            if segmented {
                assert_eq!(fs::read(parts.join("unrelated"))?, b"other segment");
            }
            assert_eq!(i_session::output_archive::pack_files(&target)?.len(), 1);
            assert_eq!(
                i_session::output_archive::complete(&target, &id, 128)?.as_deref(),
                Some("unrelated")
            );
        }
        Ok(())
    }

    #[test]
    fn restore_keeps_replacements_and_cleans_up_a_partially_published_batch() -> Result<()> {
        let root = tempfile::tempdir()?;
        let target = root.path().join("new.json");
        let stage = tempfile::tempdir_in(root.path())?;
        let staged = stage.path().join("session.json");
        let mut batch = i_session::output_archive::Batch::new();
        batch.push("read", "restored").unwrap();
        batch.commit(&staged)?;
        let pack = i_session::output_archive::pack_files(&staged)?
            .pop()
            .unwrap();
        let name = pack.file_name().unwrap().to_str().unwrap().to_owned();
        let mut manifest = Bundle {
            version: 1,
            snapshot_sha256: hash(b"new"),
            outputs: BTreeMap::from([(name.clone(), hash(&fs::read(&pack)?))]),
        };
        let dest = archive_dir(&target)?;
        let parts = target.with_added_extension("segments");
        let staged_parts = staged.with_added_extension("segments");
        private_dir(&staged_parts)?;
        write_new(&staged_parts.join("part.zst"), b"initial")?;
        let replaced = dest.join(&name);
        let err = publish_restore(&target, &staged, &manifest, || {
            fs::rename(&replaced, root.path().join("moved"))?;
            write_new(&replaced, b"other writer")?;
            fs::write(parts.join("part.zst"), b"changed")?;
            anyhow::bail!("late write failure")
        })
        .unwrap_err();
        assert_eq!(err.to_string(), "late write failure");
        drop(stage);
        assert_eq!(fs::read(&replaced)?, b"other writer");
        assert_eq!(fs::read(parts.join("part.zst"))?, b"changed");
        assert!(absent(&target)?);

        let stage = tempfile::tempdir_in(root.path())?;
        let staged = stage.path().join("second.json");
        let target = root.path().join("second.json");
        let source = archive_dir(&staged)?;
        private_dir(&source)?;
        fs::copy(root.path().join("moved"), source.join(name))?;
        manifest
            .outputs
            .insert("zz-missing.out".to_owned(), String::new());
        let err = publish_restore(&target, &staged, &manifest, || {
            panic!("premature checkpoint")
        })
        .unwrap_err();
        assert_eq!(
            err.downcast_ref::<io::Error>().unwrap().kind(),
            io::ErrorKind::NotFound
        );
        assert!(absent(&archive_dir(&target)?)? && absent(&target)?);
        Ok(())
    }

    #[test]
    fn restore_rollback_requires_both_original_directory_and_file_identity() -> Result<()> {
        let root = tempfile::tempdir()?;
        let payload = b"identical bytes";
        let staged = root.path().join("part");
        write_new(&staged, payload)?;
        for mode in [
            "existing",
            "replaced",
            "missing",
            "new-directory",
            "moved-directory",
        ] {
            let dest = root.path().join(mode);
            let mut dir = RestoreDir::create(dest.clone())?;
            let part = dest.join("part");
            if mode == "existing" {
                write_new(&part, payload)?;
                assert!(dir.publish(staged.clone(), hash(payload)).is_err());
            } else {
                dir.publish(staged.clone(), hash(payload))?;
                assert!(same_file::is_same_file(&staged, &part)?);
                if mode.ends_with("directory") {
                    let moved = root.path().join(format!("{mode}.moved"));
                    fs::rename(&dest, &moved)?;
                    if mode == "new-directory" {
                        private_dir(&dest)?;
                        // Same name, same bytes and even the same file, but the
                        // replacement directory wasn't created by this restore.
                        fs::hard_link(&staged, &part)?;
                    }
                } else {
                    fs::remove_file(&part)?;
                    if mode == "replaced" {
                        write_new(&part, payload)?;
                        assert!(!same_file::is_same_file(&staged, &part)?);
                    }
                }
            }
            dir.rollback();
            assert_eq!(fs::read(&staged)?, payload);
            if mode.ends_with("directory") {
                assert_eq!(
                    fs::read(root.path().join(format!("{mode}.moved/part")))?,
                    payload
                );
            }
            if matches!(mode, "missing" | "moved-directory") {
                assert!(absent(&dest)?);
            } else {
                assert_eq!(fs::read(part)?, payload);
            }
        }
        Ok(())
    }

    #[test]
    fn failed_backup_write_discards_staged_data_while_the_error_is_held() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let file = dir.path().join("session.json");
        write_new(&file, b"first snapshot")?;
        let conflict = write_new(&file, b"second snapshot").unwrap_err();
        assert_eq!(fs::read(&file)?, b"first snapshot");
        assert_eq!(fs::read_dir(dir.path())?.count(), 1, "{conflict:#}");
        assert_eq!(
            conflict.downcast_ref::<io::Error>().map(io::Error::kind),
            Some(io::ErrorKind::AlreadyExists)
        );
        Ok(())
    }

    #[test]
    fn cleanup_counts_attachments_and_revalidates_the_workspace_after_preview() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dunce::canonicalize(dir.path())?;
        let session = root.join("trial-1_a.json");
        let dirs = BTreeSet::from([root.clone(), root.join("missing")]);
        let history = [json!({"role":"user","content":"report"})];
        i_session::session_log::Writer::open(&session, &root)?.commit(&history, &Value::Null)?;
        let state = i_session::session_log::read(&session)?;
        let count = |policy| inventory(&dirs, &root, policy);
        let base = count(Cleanup::default())?.kept_bytes;
        let [first, second] =
            ["a", "b"].map(|id| session.with_added_extension(format!("journal-{}", id.repeat(32))));
        for (path, age) in [(&first, 4), (&second, 2)] {
            fs::write(path, b"log")?;
            File::options()
                .write(true)
                .open(path)?
                .set_modified(SystemTime::now() - STALE_AGE * age)?;
        }
        for (ext, data) in [("outputs", "result"), ("blobs", "image")] {
            let folder = session.with_added_extension(ext);
            fs::create_dir_all(folder.join("nested"))?;
            fs::write(folder.join("sample"), data)?;
            fs::write(folder.join("nested/ignored"), "not an attachment")?;
        }
        for name in ["wrong!.json", "not-json", "trial.json.journal-invalid"] {
            let bad = format!("{name}.journal-{}", "1".repeat(32));
            assert!(log_name(&bad).is_none());
        }
        let policy = Cleanup {
            keep_bytes: 3,
            ..Cleanup::default()
        };
        let report = count(policy)?;
        assert_eq!(
            (report.images, report.outputs, report.kept_bytes),
            (5, 6, base + 14)
        );
        assert_eq!(report.candidates, [(first.clone(), 3)]);
        let all = count(Cleanup {
            keep_bytes: 6,
            ..policy
        })?;
        assert!(all.candidates.is_empty());
        assert_eq!(all.kept_bytes, base + 17);
        let lock = SessionLock::acquire(&session)?;
        assert!(count(policy)?.candidates.is_empty());
        drop(lock);
        assert_eq!(
            remove_candidates(report.candidates, &root.join("other"), policy)?,
            (0, 1)
        );
        assert_eq!(fs::read(&first)?, b"log");
        assert_eq!(
            remove_candidates(count(policy)?.candidates, &root, policy)?,
            (1, 0)
        );
        assert!(absent(&first)?);
        assert_eq!(fs::read(&second)?, b"log");
        assert_eq!(i_session::session_log::read(&session)?, state);
        Ok(())
    }

    #[test]
    fn pending_approval_allows_projection_inspection_but_blocks_undo_before_validation()
    -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dunce::canonicalize(dir.path())?;
        let session = root.join("pending.json");
        let rows = [json!({"role":"user","content":"waiting"})];
        let mut writer = i_session::session_log::Writer::open(&session, &root)?;
        writer.commit(&rows, &json!({"image_folds":{"0:0":"earlier"}}))?;
        writer.commit(&rows, &Value::Null)?;
        writer.begin(
            &json!({"assistant":{"role":"assistant","content":null,"tool_calls":[
            {"id":"pending","type":"function","function":{"name":"write","arguments":"{}"}}
        ]},"calls":[{"id":"pending","status":"waiting_approval"}]}),
        )?;
        drop(writer);
        let before = i_session::session_log::read(&session)?;
        assert!(before.get("context_undo").is_some());
        assert_eq!(before["journal"]["calls"][0]["status"], "waiting_approval");
        let inspect = |action| {
            context_view(&session, action, &root, |_, _| {
                panic!("unexpected validation")
            })
        };
        inspect("list")?;
        inspect("diff")?;
        let err = inspect("undo").unwrap_err();
        assert!(
            err.to_string()
                .contains("resolve the interrupted tool batch")
        );
        assert_eq!(i_session::session_log::read(&session)?, before);
        assert!(!SessionLock::is_busy(&session)?);
        Ok(())
    }

    #[test]
    fn inspecting_sealed_sizes_does_not_authorize_undo_over_local_edits() -> Result<()> {
        use crate::transcript::Transcript;
        let dir = tempfile::tempdir()?;
        let root = dunce::canonicalize(dir.path())?;
        let session = root.join("sealed.json");
        let history = [
            json!({"role":"system","content":"rules"}),
            json!({"role":"user","content":"original"}),
            json!({"role":"assistant","content":"reply"}),
        ];
        let mut writer = i_session::session_log::Writer::open_for_turn(&session, &root)?;
        writer.commit(&history, &json!({"image_folds":{"0:0":"earlier"}}))?;
        writer.commit(&history, &Value::Null)?;
        let mut work = Transcript::open(&session, &history, || history[..2].to_vec())?;
        work.sync(&history)?;
        writer.seal_working_copy(work.accept(&history)?.unwrap());
        writer.record_turn(&json!({"resources":{"requests":1}}), None)?;
        drop((work, writer));
        let before = i_session::session_log::read(&session)?;
        assert_eq!(
            Transcript::sealed_sizes(&session, &root, &history).unwrap()["messages"],
            2
        );
        assert!(Transcript::sealed_sizes(&session, &root, &history[..2]).is_none());
        context_view(&session, "list", &root, |_, _| {
            panic!("unexpected validation")
        })?;
        assert_eq!(i_session::session_log::read(&session)?, before);
        let file = session
            .with_added_extension("context")
            .join("transcript.json");
        let edited = r#"[{"role":"user","content":"local draft"}]"#;
        fs::write(&file, edited)?;
        context_view(&session, "list", &root, |_, _| {
            panic!("unexpected validation")
        })?;
        let err = context_view(&session, "undo", &root, |_, _| Ok(())).unwrap_err();
        assert!(err.to_string().contains("edited transcript.json"));
        assert_eq!(fs::read_to_string(&file)?, edited);
        assert_eq!(i_session::session_log::read(&session)?, before);
        assert!(!SessionLock::is_busy(&session)?);
        Ok(())
    }

    #[test]
    fn context_inspection_is_read_only_and_undo_requires_a_fresh_budget_check() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dunce::canonicalize(dir.path())?;
        let session = root.join("context.json");
        let history = [json!({"role":"user","content":"task"})];
        let prior = json!({"image_folds":{"0:0":"earlier"}});
        let mut writer = i_session::session_log::Writer::open(&session, &root)?;
        writer.commit(&history, &prior)?;
        writer.commit(&history, &Value::Null)?;
        drop(writer);
        let before = i_session::session_log::read(&session)?;
        let inspect =
            |action| context_view(&session, action, &root, |_, _| panic!("unexpected undo"));
        // Both adding the image fold and clearing it created a version.
        for action in ["list", "diff", "diff1", "diff2"] {
            inspect(action)?;
        }
        for invalid in ["diff0", "diff3", "diffinvalid"] {
            assert!(inspect(invalid).is_err(), "{invalid}");
        }
        assert_eq!(i_session::session_log::read(&session)?, before);
        let check = |rows: &[Value], folds: &Value| {
            assert_eq!(rows, &history);
            assert_eq!(folds, &prior);
        };
        let refused = context_view(&session, "undo", &root, |rows, folds| {
            check(rows, folds);
            anyhow::bail!("over budget")
        });
        assert_eq!(refused.unwrap_err().to_string(), "over budget");
        assert_eq!(i_session::session_log::read(&session)?, before);
        context_view(&session, "undo", &root, |rows, folds| {
            check(rows, folds);
            Ok(())
        })?;
        let after = i_session::session_log::read(&session)?;
        assert_eq!(after["context_folds"], prior);
        assert_eq!(after["messages"], before["messages"]);
        context_view(&session, "undo", &root, |rows, folds| {
            assert_eq!(rows, &history);
            assert_eq!(folds, &before["older_projections"][0]);
            Ok(())
        })?;
        let initial = i_session::session_log::read(&session)?;
        assert_eq!(initial["context_folds"], before["older_projections"][0]);
        assert_eq!(initial["messages"], before["messages"]);
        assert!(initial.get("context_undo").is_none());
        assert!(inspect("undo").is_err());
        assert!(inspect("diff").is_err());
        assert_eq!(i_session::session_log::read(&session)?, initial);
        Ok(())
    }

    #[test]
    fn cleanup_rechecks_size_age_and_generation_before_removing_each_previewed_log() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dunce::canonicalize(dir.path())?;
        let session = root.join("original.json");
        seed(&root, &session);
        let pending = i_session::session_log::read(&session)?;
        i_session::session_log::Writer::open(&session, &root)?.commit(
            pending["messages"].as_array().unwrap(),
            &pending["context_folds"],
        )?;
        let state = i_session::session_log::read(&session)?;
        let current = state["log_generation"].as_str().unwrap();
        let journal = |id: &str| root.join(format!("original.json.journal-{id}"));
        let active = journal(current);
        let old = SystemTime::now() - STALE_AGE * 2;
        let age = |path: &Path| File::options().write(true).open(path)?.set_modified(old);
        let [changed, young, removed, stable] =
            [1, 2, 3, 4].map(|id| journal(&format!("{id:032x}")));
        for path in [&changed, &young, &removed, &stable] {
            fs::write(path, "old")?;
            age(path)?;
        }
        let policy = Cleanup::default();
        let mut preview = inventory(&BTreeSet::from([root.clone()]), &root, policy)?.candidates;
        assert_eq!(preview.len(), 4);
        fs::write(&changed, "resized")?;
        age(&changed)?;
        fs::write(&young, "new")?;
        fs::remove_file(&removed)?;
        age(&active)?;
        preview.push((active.clone(), fs::metadata(&active)?.len()));
        let malformed = journal("bad-id");
        fs::write(&malformed, "old")?;
        age(&malformed)?;
        preview.push((malformed.clone(), 3));
        assert_eq!(remove_candidates(preview, &root, policy)?, (1, 4));
        assert!(absent(&stable)? && absent(&removed)?);
        assert_eq!(fs::read(&changed)?, b"resized");
        assert_eq!(fs::read(&young)?, b"new");
        assert_eq!(fs::read(&malformed)?, b"old");
        assert!(active.is_file());
        assert_eq!(i_session::session_log::read(&session)?, state);
        Ok(())
    }

    #[test]
    fn cleanup_rejects_nonfiles_at_apply_and_skips_unrelated_directory_entries() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dunce::canonicalize(dir.path())?;
        let session = root.join("local.json");
        let rows = [json!({"role":"user","content":"task"})];
        i_session::session_log::Writer::open(&session, &root)?.commit(&rows, &Value::Null)?;
        let state = i_session::session_log::read(&session)?;
        let dirs = BTreeSet::from([root.clone()]);
        let policy = Cleanup::default();
        let baseline = inventory(&dirs, &root, policy)?.kept_bytes;
        let path = session.with_added_extension(format!("journal-{}", "a".repeat(32)));
        fs::write(&path, b"")?;
        File::options()
            .write(true)
            .open(&path)?
            .set_modified(SystemTime::now() - STALE_AGE * 2)?;
        fs::write(root.join("unrelated.txt"), b"ignore")?;
        // APFS rejects invalid UTF-8 filenames before the inventory can see them.
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::ffi::OsStrExt;
            fs::write(
                root.join(std::ffi::OsStr::from_bytes(b"nonutf-\xff.json")),
                b"ignore",
            )?;
        }
        #[cfg(unix)]
        std::os::unix::fs::symlink(&path, root.join("alias.json"))?;
        let preview = inventory(&dirs, &root, policy)?;
        assert_eq!(preview.candidates, [(path.clone(), 0)]);
        assert_eq!(preview.kept_bytes, baseline);
        fs::remove_file(&path)?;
        fs::create_dir(&path)?;
        fs::write(path.join("unrelated"), b"keep")?;
        assert_eq!(
            remove_candidates(preview.candidates, &root, policy)?,
            (0, 1)
        );
        assert_eq!(fs::read(path.join("unrelated"))?, b"keep");
        assert!(inventory(&dirs, &root, policy)?.candidates.is_empty());
        assert_eq!(i_session::session_log::read(&session)?, state);
        Ok(())
    }

    #[test]
    fn cleanup_preserves_current_or_young_storage_and_rechecks_session_lock() {
        let dir = tempfile::tempdir().unwrap();
        let root = dunce::canonicalize(dir.path()).unwrap();
        let session = root.join("original.json");
        seed(&root, &session);
        let old = root.join(format!("original.json.journal-{}", "a".repeat(32)));
        let young = root.join(format!("original.json.journal-{}", "b".repeat(32)));
        let orphan = root.join(format!("missing.json.journal-{}", "c".repeat(32)));
        let state = i_session::session_log::read(&session).unwrap();
        let active = root.join(format!(
            "original.json.journal-{}",
            state["log_generation"].as_str().unwrap()
        ));
        for path in [&old, &young, &orphan] {
            fs::write(path, "fixture").unwrap();
        }
        for path in [&old, &orphan, &active] {
            fs::OpenOptions::new()
                .write(true)
                .open(path)
                .unwrap()
                .set_modified(SystemTime::now() - STALE_AGE * 2)
                .unwrap();
        }
        assert!(!state["journal"].is_null());
        assert!(
            inventory(&BTreeSet::from([root.clone()]), &root, Cleanup::default())
                .unwrap()
                .candidates
                .is_empty()
        );
        i_session::session_log::Writer::open(&session, &root)
            .unwrap()
            .commit(
                state["messages"].as_array().unwrap(),
                &state["context_folds"],
            )
            .unwrap();
        let state = i_session::session_log::read(&session).unwrap();
        assert!(state["journal"].is_null());
        File::options()
            .write(true)
            .open(&active)
            .unwrap()
            .set_modified(SystemTime::now() - STALE_AGE * 2)
            .unwrap();
        let alias = root.join(format!(
            "original.json.journal-{}",
            state["log_generation"]
                .as_str()
                .unwrap()
                .to_ascii_uppercase()
        ));
        if !alias.exists() {
            fs::hard_link(&active, &alias).unwrap();
        }
        let preview =
            inventory(&BTreeSet::from([root.clone()]), &root, Cleanup::default()).unwrap();
        assert_eq!(preview.candidates, vec![(old.clone(), 7)]);
        assert_eq!(
            remove_candidates(
                vec![(alias.clone(), alias.metadata().unwrap().len())],
                &root,
                Cleanup::default()
            )
            .unwrap(),
            (0, 1)
        );
        assert!(alias.exists());
        for policy in [
            Cleanup {
                min_age: STALE_AGE * 3,
                keep_bytes: 0,
            },
            Cleanup {
                min_age: STALE_AGE,
                keep_bytes: 7,
            },
        ] {
            assert!(
                inventory(&BTreeSet::from([root.clone()]), &root, policy)
                    .unwrap()
                    .candidates
                    .is_empty()
            );
        }
        let lock = SessionLock::acquire(&session).unwrap();
        assert!(
            inventory(&BTreeSet::from([root.clone()]), &root, Cleanup::default())
                .unwrap()
                .candidates
                .is_empty()
        );
        assert_eq!(
            remove_candidates(preview.candidates.clone(), &root, Cleanup::default()).unwrap(),
            (0, 1)
        );
        assert!(old.exists());
        drop(lock);
        assert_eq!(
            remove_candidates(preview.candidates, &root, Cleanup::default()).unwrap(),
            (1, 0)
        );
        assert!(!old.exists() && young.exists() && orphan.exists() && active.exists());
        assert_eq!(i_session::session_log::read(&session).unwrap(), state);
    }
}
