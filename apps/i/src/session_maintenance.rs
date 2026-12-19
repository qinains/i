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

const FILE_LIMIT: u64 = 64 * 1024 * 1024;
const MANIFEST_LIMIT: u64 = 1024 * 1024;
const STALE_AGE: Duration = Duration::from_secs(24 * 60 * 60);

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Bundle {
    version: u8,
    snapshot_sha256: String,
    outputs: BTreeMap<String, String>,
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
    ensure!(
        absent(destination.path())? && absent(&archive_dir(destination.path())?)?,
        "fork destination exists"
    );
    let state = i_session::session_log::read(source.path())?;
    ensure!(
        i_session::session_log::belongs_to(&state, workspace),
        "session workspace mismatch"
    );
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
        writer.commit(branch["history"].as_array().unwrap(), &branch["folds"])?;
        if !state["task_card"].is_null() {
            writer.set_task_card(Some(state["task_card"].clone()))?;
        }
        if state["private_context_used"] == true {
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
    let private = state["private_context_used"] == true
        || history.iter().any(|m| m["_i_private_context_used"] == true);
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
    temp.persist_noclobber(path)?;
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
        "private_context_used":state["private_context_used"] == true}),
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
        let bytes = read_file(&path, FILE_LIMIT)?;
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

pub(super) fn restore(session: &Path, source: &Path, workspace: &Path) -> Result<()> {
    ensure!(absent(session)?, "restore requires a new session name");
    let lock = SessionLock::acquire(session)?;
    let session = lock.path();
    let archive = archive_dir(session)?;
    ensure!(
        absent(session)? && absent(&archive)?,
        "restore destination already exists"
    );
    let name = session.file_name().context("session filename required")?;
    for entry in fs::read_dir(parent(session))? {
        let entry = entry?;
        let filename = entry.file_name();
        ensure!(
            !filename
                .to_str()
                .and_then(log_name)
                .is_some_and(|(base, _)| name == base),
            "restore destination has orphaned journal data; choose a new session name"
        );
    }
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
    let history = checked_history(state["messages"].take())?;
    let card = crate::task_card::TaskCard::parse(&state["task_card"])?;
    let restored = serde_json::to_vec(&json!({
        "version":1,"workspace":workspace,"messages":history,"context_folds":state["context_folds"],"task_card":card,
        "private_context_used":state["private_context_used"] == true
    }))?;
    ensure!(
        restored.len() as u64 <= FILE_LIMIT,
        "restored session exceeds its size limit"
    );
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
    if !manifest.outputs.is_empty() {
        private_dir(&archive)?;
    }
    let result = (|| {
        for name in manifest.outputs.keys() {
            fs::rename(staged_archive.join(name), archive.join(name))?;
        }
        if !manifest.outputs.is_empty() {
            sync_dir(&archive)?;
        }
        sync_dir(parent(session))?;
        write_new(session, &restored)
    })();
    if result.is_err() && !manifest.outputs.is_empty() {
        let _ = i_session::output_archive::remove(session);
    }
    result?;
    sync_dir(parent(session))?;
    println!("Restored new session: {}", session.display());
    Ok(())
}

fn log_name(name: &str) -> Option<(&str, &str)> {
    let (base, generation) = name.rsplit_once(".journal-")?;
    (base.ends_with(".json")
        && base
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        && generation.len() == 32
        && generation.bytes().all(|b| b.is_ascii_hexdigit()))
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
