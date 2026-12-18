//! One-shot macOS login recovery. Only the interactive host owns a ticket.
use super::*;
use i_session::session_log::{self, index::Index};
use sha2::{Digest, Sha256};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};

pub(super) fn enabled(args: &[String]) -> bool {
    i_services::bundled_host()
        && env::var_os("HOME").is_some_and(|home| {
            PathBuf::from(home)
                .join("Library/LaunchAgents/com.lninl.i.resume.plist")
                .is_file()
        })
        && [
            "I_DATA_DIR",
            "I_CONFIG_DIR",
            "I_RUNTIME_DIR",
            "I_CACHE_DIR",
            "I_SHARE_PLUGIN",
        ]
        .iter()
        .all(|key| env::var_os(key).is_none())
        && ["--session-name", "--session", "--dir", "-C"]
            .into_iter()
            .fold(args.to_vec(), |a, k| without(&a, k))
            .iter()
            .all(|arg| {
                matches!(
                    arg.as_str(),
                    "--ask" | "--allow-all" | "--no-logo" | "--no-statusline"
                )
            })
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    workspace: PathBuf,
    session: String,
    before: usize,
    digest: [u8; 32],
    goal: bool,
}

fn directory(paths: &AppPaths) -> Result<PathBuf> {
    let dir = paths.data_dir.join("login-recovery");
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir)?;
    let meta = dir.symlink_metadata()?;
    ensure!(
        meta.is_dir() && meta.mode() & 0o077 == 0 && meta.uid() == paths.data_dir.metadata()?.uid(),
        "unsafe recovery directory"
    );
    Ok(dir)
}

pub(super) fn arm(
    paths: &AppPaths,
    workspace: &Path,
    session: &Path,
    text: &str,
    goal: bool,
) -> Result<tempfile::NamedTempFile> {
    let dir = directory(paths)?;
    let record = Record {
        workspace: workspace.to_owned(),
        session: console_sessions::name(session)
            .context("invalid session")?
            .into(),
        before: Index::shared(session, Some(workspace))?
            .user_positions()
            .len(),
        digest: Sha256::digest(text).into(),
        goal,
    };
    // Normal return, cancellation and explicit exit unlink this file. A hard
    // crash releases the lock but leaves the private checkpoint pointer.
    let mut ticket = tempfile::Builder::new()
        .prefix("turn-")
        .rand_bytes(24)
        .tempfile_in(dir)?;
    ticket.as_file().try_lock()?;
    serde_json::to_writer(&mut ticket, &record)?;
    ticket.as_file().sync_all()?;
    Ok(ticket)
}

fn locked(dir: &Path, id: &str) -> Result<(fs::File, Record)> {
    ensure!(
        id.strip_prefix("turn-")
            .is_some_and(|s| s.len() == 24 && s.bytes().all(|b| b.is_ascii_alphanumeric())),
        "invalid recovery id"
    );
    let path = dir.join(id);
    ensure!(path.symlink_metadata()?.is_file(), "invalid ticket type");
    let mut file = fs::File::open(&path)?;
    file.try_lock()?;
    let meta = path.symlink_metadata()?;
    ensure!(
        meta.is_file()
            && meta.ino() == file.metadata()?.ino()
            && meta.uid() == dir.metadata()?.uid()
            && meta.mode() & 0o077 == 0
            && meta.len() <= 16384,
        "invalid recovery file"
    );
    let record = serde_json::from_reader((&mut file).take(16384))?;
    Ok((file, record))
}

fn launcher(dir: &Path, exe: &Path, id: &str) -> Result<tempfile::NamedTempFile> {
    let mut file = tempfile::Builder::new()
        .prefix("resume-")
        .suffix(".command")
        .tempfile_in(dir)?;
    let binary = exe
        .to_str()
        .context("invalid binary path")?
        .replace('\'', "'\\''");
    writeln!(
        file,
        "#!/bin/sh\n/bin/rm -f \"$0\"\nexec '{binary}' --runtime console --login-ticket={id}"
    )?;
    file.as_file()
        .set_permissions(fs::Permissions::from_mode(0o700))?;
    Ok(file)
}

pub(super) fn open_windows() -> Result<i32> {
    let paths = AppPaths::desktop()?;
    let dir = directory(&paths)?;
    let exe = env::current_exe()?;
    for item in fs::read_dir(&dir)? {
        let item = item?;
        let id = item.file_name();
        let Some(id) = id.to_str() else { continue };
        let Ok((lock, record)) = locked(&dir, id) else {
            continue;
        };
        let Some(store) = paths.existing_workspace(&record.workspace).ok().flatten() else {
            continue;
        };
        let Ok(session) = named_session(&store, &record.session) else {
            continue;
        };
        if session_log::is_busy(&session).unwrap_or(true) {
            continue;
        }
        if !console_sessions::interrupted_at_open(&session, &record.workspace).unwrap_or(true) {
            fs::remove_file(item.path())?;
            continue;
        }
        // Terminal opens a private, self-removing launcher without Apple Events.
        // Never pass project paths, prompts or previous flags to the shell.
        let file = launcher(&dir, &exe, id)?;
        drop(lock);
        let status = Command::new("/usr/bin/open")
            .args(["-g", "-a", "Terminal"])
            .arg(file.path())
            .status()?;
        ensure!(status.success(), "could not open Terminal");
        // The launcher may already have removed itself.
        let _ = file.keep();
    }
    Ok(0)
}

pub(super) struct Recovery {
    record: Record,
    pub args: Vec<String>,
}

pub(super) fn claim(id: &str) -> Result<Recovery> {
    use std::io::IsTerminal;
    ensure!(
        io::stdin().is_terminal() && io::stdout().is_terminal(),
        "expected interactive terminal"
    );
    let paths = AppPaths::desktop()?;
    let dir = directory(&paths)?;
    let (_lock, record) = locked(&dir, id)?;
    let root = &record.workspace;
    ensure!(
        root.is_absolute() && root.is_dir() && dunce::canonicalize(root)? == *root,
        "workspace moved"
    );
    let store = paths
        .existing_workspace(root)?
        .context("unknown workspace")?;
    let session = named_session(&store, &record.session)?;
    ensure!(
        session.symlink_metadata()?.is_file() && !session_log::is_busy(&session)?,
        "session unavailable"
    );
    let args = vec![
        "--ask".into(),
        format!("--dir={}", root.to_str().context("invalid workspace")?),
        format!("--session-name={}", record.session),
    ];
    fs::remove_file(dir.join(id))?;
    Ok(Recovery { record, args })
}

impl Recovery {
    pub fn continuation(
        &self,
        store: &Path,
        session: &Path,
        workspace: &Path,
    ) -> Result<(Task, bool)> {
        let record = &self.record;
        ensure!(
            workspace == record.workspace
                && named_session(store, &record.session)? == session
                && !session_log::is_busy(session)?,
            "session changed"
        );
        let index = Index::shared(session, Some(workspace))?;
        let last = index.len().checked_sub(1).context("no saved task")?;
        let user = *index.user_positions().last().context("no user request")? as usize;
        ensure!(
            index.metadata["journal"].is_null()
                && index.question.is_none()
                && index.user_positions().len().checked_sub(1) == Some(record.before)
                && (last == user || index.is_tool_output(last)),
            "review unfinished or changed checkpoint"
        );
        let input = index.read(user)?;
        let text = input["content"].as_str().context("not a text request")?;
        ensure!(
            <[u8; 32]>::from(Sha256::digest(text)) == record.digest
                && input["_steering_id"].is_null(),
            "request changed"
        );
        if record.goal {
            return Ok((goal::after_login(store, session, text)?, true));
        }
        let instruction = "Continue the interrupted task from its saved state. Check actual progress first. Do not repeat completed actions; ask about uncertain effects.";
        Ok((Task::from(instruction.to_owned()), false))
    }
}
