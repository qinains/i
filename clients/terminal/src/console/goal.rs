use super::*;

#[derive(serde::Serialize, serde::Deserialize)]
struct Goal {
    objective: String,
    done: bool,
}

fn read(path: &Path) -> Result<Option<Goal>> {
    if !path.try_exists()? {
        return Ok(None);
    }
    Ok(serde_json::from_slice(&state::read_bounded(path, 65536)?)?)
}

pub(super) fn is_open(store: &Path, session: &Path) -> bool {
    console_sessions::metadata_path(store, session, "goals")
        .and_then(|path| read(&path))
        .is_ok_and(|goal| goal.is_some_and(|g| !g.done))
}

pub(super) fn command(
    store: &Path,
    session: &Path,
    workspace: &Path,
    arg: &str,
    busy: bool,
) -> Result<(String, Option<Task>)> {
    let path = console_sessions::metadata_path(store, session, "goals")?;
    fs::create_dir_all(path.parent().unwrap())?;
    let _guard = state::Lock::acquire(&path.with_extension("lock"))?;
    let saved = read(&path)?;
    if matches!(arg, "" | "status") {
        let label = saved.map_or_else(
            || "No goal. /goal TEXT to start".to_string(),
            |goal| {
                let state = if goal.done { "done" } else { "open" };
                format!("Goal ({state}): {}", goal.objective)
            },
        );
        return Ok((label, None));
    }
    ensure!(!busy, "finish or interrupt the current task first");
    if arg == "clear" {
        state::atomic(&path, &Value::Null)?;
        return Ok(("Goal cleared".into(), None));
    }
    let goal = match arg {
        "done" => {
            let mut goal = saved.context("no saved goal")?;
            goal.done = true;
            state::atomic(&path, &json!(goal))?;
            return Ok(("Goal marked done".into(), None));
        }
        "resume" => saved.filter(|g| !g.done).context("no open goal")?,
        "pause" => return Ok(("No goal running".into(), None)),
        text => {
            ensure!(
                !saved.is_some_and(|g| !g.done),
                "open goal exists; use /goal resume, done or clear"
            );
            ensure!(text.len() <= 8192, "goal exceeds 8192 bytes");
            let goal = Goal {
                objective: text.into(),
                done: false,
            };
            // /resume indexes checkpoints, not sidecars. Publish a new session
            // before dispatch, even if the worker never gets to its first save.
            let mut created = false;
            if !session.try_exists()? {
                let lock = i_session::session_lock::SessionLock::acquire(session)?;
                if !lock.path().try_exists()? {
                    i_session::session_log::Writer::open(lock.path(), workspace)?
                        .commit(&[], &Value::Null)?;
                    created = true;
                }
            }
            state::atomic(&path, &json!(goal))?;
            if created {
                let _ = console_sessions::remember_goal_title(store, session, text);
            }
            goal
        }
    };
    let prompt = format!(
        "Session goal: {}\nCheck progress first. Continue until verified or blocked. Report evidence and any remaining work.",
        goal.objective
    );
    Ok((
        "Goal running; Esc pauses, /goal done marks completion".into(),
        Some(prompt.into()),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use i_session::{session_lock::SessionLock, session_log};

    #[test]
    fn new_goal_respects_session_lock_and_preserves_existing_history() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dunce::canonicalize(dir.path())?;
        let session = new_session(&root)?;
        let run = |arg| command(&root, &session, &root, arg, false);
        let lock = SessionLock::acquire(&session)?;
        assert!(run("busy").is_err());
        assert!(!session.exists() && !is_open(&root, &session));
        drop(lock);

        assert!(run("first")?.1.is_some());
        assert_eq!(session_log::read(&session)?["messages"], json!([]));
        assert_eq!(console_sessions::title(&root, &session), "first");
        let messages = [json!({"role":"user","content":"keep this"})];
        {
            let lock = SessionLock::acquire(&session)?;
            session_log::Writer::open(lock.path(), &root)?.commit(&messages, &Value::Null)?;
        }
        console_sessions::rename(&root, &session, "custom")?;
        run("done")?;
        assert!(!is_open(&root, &session));
        run("second")?;
        assert_eq!(console_sessions::title(&root, &session), "custom");
        assert_eq!(session_log::read(&session)?["messages"], json!(messages));
        Ok(())
    }
}
