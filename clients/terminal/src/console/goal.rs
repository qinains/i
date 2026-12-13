use super::*;

use i_services::goal::{Goal, Plan, Work};
use sha2::{Digest, Sha256};

fn plan_snapshot(workspace: &Path, file: &str) -> Result<(tempfile::NamedTempFile, String)> {
    let path = state::inside(workspace, Path::new(file))?;
    ensure!(
        fs::symlink_metadata(&path)?.is_file(),
        "expected a regular verification plan"
    );
    let bytes = state::read_bounded(&path, 16384)?;
    let plan: Value = serde_json::from_slice(&bytes)?;
    ensure!(
        plan["checks"]
            .as_array()
            .is_some_and(|c| (1..=8).contains(&c.len())),
        "expected 1..8 checks"
    );
    let mut snapshot = tempfile::NamedTempFile::new()?;
    snapshot.write_all(&bytes)?;
    Ok((snapshot, format!("{:x}", Sha256::digest(bytes))))
}

fn passed(goal: &Goal, session: &Path, workspace: &Path) -> Result<bool> {
    let index = i_session::session_log::index::Index::shared(session, Some(workspace))?;
    let Some(last) = index.len().checked_sub(1) else {
        return Ok(false);
    };
    let answer = index.read(last)?;
    if answer["role"] != "assistant" || answer["_i_verification_status"] != "passed" {
        return Ok(false);
    }
    for pos in (0..last).rev() {
        let row = index.read(pos)?;
        if row["role"] == "user" && row["_i_verification"] != true && row["_i_tool_images"] != true
        {
            return Ok(row["content"] == goal.prompt());
        }
    }
    Ok(false)
}

pub(super) fn next(store: &Path, session: &Path, workspace: &Path) -> Result<Option<Task>> {
    let path = console_sessions::metadata_path(store, session, "goals")?;
    let _guard = state::Lock::acquire(&path.with_extension("lock"))?;
    let Some(mut goal) = read(&path)?.filter(|g| !g.done && g.turns > 0) else {
        return Ok(None);
    };
    let index = i_session::session_log::index::Index::shared(session, Some(workspace))?;
    let last = index.len().checked_sub(1).context("no checkpoint")?;
    let answer = index.read(last)?;
    ensure!(answer["role"] == "assistant", "no final response");
    let mut worked = Work::default();
    for pos in (0..last).rev().take(512) {
        let message = index.read(pos)?;
        if message["role"] == "user"
            && message["_i_tool_images"] != true
            && message["_i_verification"] != true
        {
            ensure!(
                message["content"] == goal.prompt(),
                "goal changed or interrupted"
            );
            let task = goal.advance(answer["content"].as_str().unwrap_or_default(), worked)?;
            if task.is_some() {
                if let Some(limits) = &goal.budget {
                    limits.check()?;
                }
                state::atomic(&path, &json!(goal))?;
            }
            return Ok(task.map(|text| {
                let mut task = Task::from(text);
                task.goal_budget = goal.budget.as_ref().map(|b| b.id);
                task
            }));
        }
        worked.observe(&message)?;
    }
    anyhow::bail!("goal checkpoint unavailable")
}

fn read(path: &Path) -> Result<Option<Goal>> {
    if !path.try_exists()? {
        return Ok(None);
    }
    Ok(serde_json::from_slice(&state::read_bounded(path, 65536)?)?)
}

#[cfg(unix)]
pub(crate) fn shared_status(
    store: &Path,
    session: &Path,
) -> Result<Option<i_session::share::GoalStatus>> {
    let path = console_sessions::metadata_path(store, session, "goals")?;
    Ok(read(&path)?.map(|goal| i_session::share::GoalStatus {
        done: goal.done,
        checked: goal.verification.is_some(),
        turn: goal.evidence.len() + 1,
        max_turns: goal.turns,
        budget: goal.budget.map(|limits| limits.summary()),
    }))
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
                let mut label = if goal.turns > 0 && !goal.done {
                    format!(
                        "Goal ({state}, auto {}/{}): {}",
                        goal.evidence.len() + 1,
                        goal.turns,
                        goal.objective
                    )
                } else {
                    format!("Goal ({state}): {}", goal.objective)
                };
                if let Some(limits) = goal.budget {
                    label.push_str(&format!("\nBudget: {}", limits.summary()));
                }
                label
            },
        );
        return Ok((label, None));
    }
    ensure!(!busy, "finish or interrupt the current task first");
    let mut snapshot = None;
    if arg == "clear" {
        state::atomic(&path, &Value::Null)?;
        return Ok(("Goal cleared".into(), None));
    }
    let goal = match arg {
        "done" => {
            let mut goal = saved.context("no saved goal")?;
            if goal.verification.is_some() && !goal.done {
                ensure!(
                    passed(&goal, session, workspace)?,
                    "goal checks not passed for the latest attempt; inspect /outputs before /goal resume"
                );
            }
            goal.done = true;
            state::atomic(&path, &json!(goal))?;
            return Ok(("Goal marked done".into(), None));
        }
        "resume" => {
            let mut goal = saved.filter(|g| !g.done).context("no open goal")?;
            if let Some(limits) = &goal.budget {
                limits.check()?;
            }
            if let Some(plan) = &mut goal.verification {
                let (file, digest) = plan_snapshot(workspace, &plan.file)?;
                ensure!(
                    digest == plan.digest,
                    "verification plan changed; review it before creating another goal"
                );
                snapshot = Some(file);
                plan.attempt = uuid::Uuid::new_v4().to_string();
                state::atomic(&path, &json!(goal))?;
            }
            if goal.turns > 0 {
                goal.evidence.clear();
                goal.observations.clear();
                state::atomic(&path, &json!(goal))?;
            }
            goal
        }
        "pause" => return Ok(("No goal running".into(), None)),
        text => {
            ensure!(
                !saved.is_some_and(|g| !g.done),
                "open goal exists; use /goal resume, done or clear"
            );
            let (budget, text) = i_services::goal_budget::Limits::parse(text)?;
            let mut verification = None;
            let (turns, text) = if let Some(args) = text.strip_prefix("verify ") {
                let (file, objective) = args
                    .split_once(' ')
                    .context("usage: /goal verify PLAN TEXT")?;
                ensure!(!objective.trim().is_empty(), "missing goal objective");
                let (copy, digest) = plan_snapshot(workspace, file)?;
                snapshot = Some(copy);
                verification = Some(Plan {
                    file: file.into(),
                    digest,
                    attempt: uuid::Uuid::new_v4().to_string(),
                });
                (0, objective.trim())
            } else if let Some(args) = text.strip_prefix("auto ") {
                let (n, objective) = args.split_once(' ').context("usage: /goal auto N TEXT")?;
                let n = n.parse::<u8>()?;
                ensure!(
                    (1..=12).contains(&n) && !objective.trim().is_empty(),
                    "usage: /goal auto 1..12 TEXT"
                );
                (n, objective.trim())
            } else {
                ensure!(text != "verify", "usage: /goal verify PLAN TEXT");
                ensure!(text != "auto", "usage: /goal auto N TEXT");
                (0, text)
            };
            ensure!(text.len() <= 8192, "goal exceeds 8192 bytes");
            let goal = Goal {
                budget,
                verification,
                objective: text.into(),
                done: false,
                turns,
                evidence: Vec::new(),
                observations: Default::default(),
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
    let prompt = goal.prompt();
    let label = if goal.turns > 0 {
        format!(
            "Goal running; up to {} turns; Esc pauses, /goal done marks completion",
            goal.turns
        )
    } else {
        "Goal running; Esc pauses, /goal done marks completion".into()
    };
    let mut task = Task::from(prompt);
    task.goal_budget = goal.budget.as_ref().map(|b| b.id);
    task.verification = snapshot;
    Ok((label, Some(task)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use i_session::{session_lock::SessionLock, session_log};

    #[test]
    fn bounded_goal_only_advances_once_per_matching_checkpoint() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dunce::canonicalize(dir.path())?;
        let session = new_session(&root)?;
        let run = |arg| command(&root, &session, &root, arg, false);
        for invalid in ["auto", "auto 0 task", "auto 13 task", "auto 3"] {
            assert!(run(invalid).is_err());
        }
        let first = run("auto 2 check")?.1.unwrap();
        let checkpoint = |prompt: &str, answer: &str| -> Result<()> {
            let lock = SessionLock::acquire(&session)?;
            session_log::Writer::open(lock.path(), &root)?.commit(
                &[
                    json!({"role":"user","content":prompt}),
                    json!({"role":"assistant","tool_calls":[{"id":"a","function":{"name":"read","arguments":"{}"}}]}),
                    json!({"role":"tool","tool_call_id":"a","content":"ok"}),
                    json!({"role":"assistant","content":answer}),
                ],
                &Value::Null,
            )?;
            Ok(())
        };
        let advance = || next(&root, &session, &root);
        checkpoint(&first.text, "GOAL_PROGRESS: compiled")?;
        let second = advance()?.unwrap();
        assert!(second.text.contains("2/2"));
        assert!(advance().is_err());
        checkpoint(&second.text, "GOAL_PROGRESS: compiled")?;
        assert!(advance().err().unwrap().to_string().contains("repeated"));
        checkpoint(&second.text, "GOAL_PROGRESS: tested")?;
        assert!(advance().err().unwrap().to_string().contains("limit"));
        checkpoint(&second.text, "GOAL_VERIFIED: tests passed")?;
        assert!(advance()?.is_none());
        assert!(is_open(&root, &session));
        Ok(())
    }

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
