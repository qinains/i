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
        let recovery = console_sessions::interrupted_questions(&index)?;
        ensure!(
            !recovery.partial
                && recovery.questions.iter().all(|q| {
                    i_protocol::question::kind(q) == i_protocol::question::Kind::Optional
                }),
            "review questions before continuing"
        );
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

#[test]
fn login_recovery_is_one_shot_and_only_continues_the_saved_request() -> Result<()> {
    super::flow_tests::isolated(
        None,
        || {
            let paths = AppPaths::desktop()?;
            let workspace = env::current_dir()?;
            let (_, store) = paths.workspace(&workspace, None)?;
            fs::create_dir_all(store.join("sessions"))?;
            let session = named_session(&store, "interrupted")?;
            let mut writer = session_log::Writer::open(&session, &workspace)?;
            writer.commit(&[], &Value::Null)?;
            let text = "inspect fixture progress";
            let ticket = arm(&paths, &workspace, &session, text, false)?;
            let id = ticket
                .path()
                .file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .to_owned();
            assert!(!fs::read_to_string(ticket.path())?.contains(text));
            assert!(claim(&id).is_err());
            assert!(ticket.path().exists());
            // A crashed host leaves the file but releases its lock.
            let (handle, file) = ticket.keep()?;
            drop(handle);
            let lock = i_session::session_lock::SessionLock::acquire(&session)?;
            assert!(claim(&id).is_err());
            assert!(file.exists());
            drop(lock);
            let recovery = claim(&id)?;
            assert_eq!(
                recovery.args,
                [
                    "--ask",
                    &format!("--dir={}", workspace.display()),
                    "--session-name=interrupted"
                ]
            );
            assert!(!file.exists() && claim(&id).is_err());
            let resume = || recovery.continuation(&store, &session, &workspace);
            assert!(resume().is_err());
            let user = json!({"role":"user","content":text});
            writer.commit(std::slice::from_ref(&user), &Value::Null)?;
            let (task, goal) = resume()?;
            assert!(!goal && !task.goal_tools && task.goal_budget.is_none());
            assert!(task.text.contains("Check actual progress first") && !task.text.contains(text));
            for changed in [
                vec![json!({"role":"user","content":"different request"})],
                vec![json!({"role":"user","content":text,"_steering_id":"held"})],
                vec![user.clone(), user.clone()],
                vec![user, json!({"role":"assistant","content":"done"})],
            ] {
                writer.commit(&changed, &Value::Null)?;
                let before = session_log::inspect(&session)?;
                assert!(resume().is_err());
                assert_eq!(session_log::inspect(&session)?, before);
            }
            Ok(())
        },
        |_| {},
    )
}

#[test]
fn login_goal_recovery_preserves_the_budget_and_rejects_a_revised_goal() -> Result<()> {
    super::flow_tests::isolated(
        None,
        || {
            let paths = AppPaths::desktop()?;
            let workspace = env::current_dir()?;
            let (_, store) = paths.workspace(&workspace, None)?;
            fs::create_dir_all(store.join("sessions"))?;
            let session = named_session(&store, "planned")?;
            let mut writer = session_log::Writer::open(&session, &workspace)?;
            writer.commit(&[], &Value::Null)?;
            let command = |arg| {
                goal::command(
                    &store,
                    &session,
                    &workspace,
                    goal::Request::Command(arg),
                    false,
                )
            };
            let task = command("budget 2 - - inspect fixtures")?.1.unwrap();
            let ticket = arm(&paths, &workspace, &session, &task.text, true)?;
            let (handle, file) = ticket.keep()?;
            drop(handle);
            writer.commit(&[json!({"role":"user","content":task.text})], &Value::Null)?;
            let recovery = claim(file.file_name().unwrap().to_str().unwrap())?;
            let resume = || recovery.continuation(&store, &session, &workspace);
            let (next, goal) = resume()?;
            assert!(goal && next.goal_tools && next.goal_budget.is_some());
            assert_eq!(next.goal_budget, task.goal_budget);
            assert_eq!(next.text, task.text);
            command("append validate locally")?;
            assert!(resume().is_err());
            let saved = goal::saved(&store, &session)?.unwrap();
            assert!(!saved.done && saved.objective.contains("validate locally"));
            assert_eq!(saved.budget.unwrap().summary(), "requests 0/2");
            Ok(())
        },
        |_| {},
    )
}

#[test]
fn claimed_login_rechecks_ownership_questions_and_pending_effects() -> Result<()> {
    super::flow_tests::isolated(
        None,
        || {
            let paths = AppPaths::desktop()?;
            let workspace = env::current_dir()?;
            let (_, store) = paths.workspace(&workspace, None)?;
            fs::create_dir_all(store.join("sessions"))?;
            let session = named_session(&store, "review")?;
            let mut writer = session_log::Writer::open(&session, &workspace)?;
            writer.commit(&[], &Value::Null)?;
            let text = "check fixture";
            let (handle, ticket) = arm(&paths, &workspace, &session, text, false)?.keep()?;
            drop(handle);
            let recovery = claim(ticket.file_name().unwrap().to_str().unwrap())?;
            let resume = || recovery.continuation(&store, &session, &workspace);
            let rejected = |reason: &str| -> Result<()> {
                let before = session_log::inspect(&session)?;
                assert_eq!(resume().err().unwrap().to_string(), reason);
                assert_eq!(session_log::inspect(&session)?, before);
                assert!(!ticket.exists());
                Ok(())
            };
            let user = json!({"role":"user","content":text});
            writer.commit(std::slice::from_ref(&user), &Value::Null)?;
            let lock = i_session::session_lock::SessionLock::acquire(&session)?;
            rejected("session changed")?;
            drop(lock);
            assert!(recovery.continuation(&store, &session, &store).is_err());
            assert!(recovery.continuation(&store, &store, &workspace).is_err());

            let review = "review questions before continuing";
            for kind in ["decision", "blocking", "optional"] {
                let spec = json!({"question":"Proceed?","kind":kind});
                let ack = json!({"accepted":true,"status":"pending",
                    "question_id":i_session::dialogue::question_id()});
                writer.commit(
                    &[
                        user.clone(),
                        json!({"role":"assistant","tool_calls":[{"id":"q","type":"function",
                        "function":{"name":"ask_user_async","arguments":spec.to_string()}}]}),
                        json!({"role":"tool","tool_call_id":"q","content":ack.to_string()}),
                    ],
                    &Value::Null,
                )?;
                if kind == "optional" {
                    let before = session_log::inspect(&session)?;
                    assert!(!resume()?.1);
                    assert_eq!(session_log::inspect(&session)?, before);
                } else {
                    rejected(review)?;
                }
            }
            let oversized = "x".repeat(Index::DIALOGUE_PAGE_BYTES);
            let parts = json!([{"type":"text","text":text}]);
            for (row, reason) in [
                (json!({"role":"user","content":oversized}), review),
                (
                    json!({"role":"assistant","content":"orphan"}),
                    "no user request",
                ),
                (json!({"role":"user","content":parts}), "not a text request"),
            ] {
                writer.commit(&[row], &Value::Null)?;
                rejected(reason)?;
            }
            writer.commit(&[user], &Value::Null)?;
            writer.begin(&json!({"calls":[{"id":"read","status":"pending"}]}))?;
            writer.tool("read", "executing", None)?;
            rejected("review unfinished or changed checkpoint")
        },
        |_| {},
    )
}

#[test]
fn login_launcher_contains_only_the_quoted_binary_and_ticket_reference() -> Result<()> {
    super::flow_tests::isolated(
        None,
        || {
            let paths = AppPaths::desktop()?;
            let dir = directory(&paths)?;
            let id = "turn-0123456789abcdefghijklmn";
            let ticket = dir.join(id);
            fs::write(&ticket, b"fixture")?;
            fs::set_permissions(&ticket, fs::Permissions::from_mode(0o640))?;
            assert_eq!(
                locked(&dir, id).err().unwrap().to_string(),
                "invalid recovery file"
            );
            let invalid = locked(&dir, "../ticket").err().unwrap();
            assert_eq!(invalid.to_string(), "invalid recovery id");
            let file = launcher(&dir, Path::new("fixture's bin/i"), id)?;
            let path = file.path().to_owned();
            assert_eq!(path.metadata()?.mode() & 0o777, 0o700);
            assert_eq!(
                fs::read_to_string(&path)?,
                format!(
                    "#!/bin/sh\n/bin/rm -f \"$0\"\nexec 'fixture'\\''s bin/i' --runtime console --login-ticket={id}\n"
                )
            );
            drop(file);
            assert!(!path.exists());
            assert_eq!(fs::read(&ticket)?, b"fixture");
            Ok(())
        },
        |_| {},
    )
}
