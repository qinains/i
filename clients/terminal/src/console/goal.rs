use super::*;

use i_protocol::goal_input;
use i_services::goal::{Goal, Outcome, Plan, Progress, Work, user_boundary};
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

pub(super) fn ensure_checkpoint(session: &Path, workspace: &Path) -> Result<bool> {
    if session.try_exists()? {
        return Ok(false);
    }
    let lock = i_session::session_lock::SessionLock::acquire(session)?;
    if lock.path().try_exists()? {
        return Ok(false);
    }
    i_session::session_log::Writer::open(lock.path(), workspace)?.commit(&[], &Value::Null)?;
    Ok(true)
}

#[cfg(unix)]
fn revision(goal: &Goal) -> Result<String> {
    Ok(format!("{:x}", Sha256::digest(serde_json::to_vec(goal)?)))
}

// Only an already-approved next turn can cross exec. Never put the prompt
// in argv or advance the goal a second time in the replacement process.
#[cfg(unix)]
pub(super) fn handoff(store: &Path, session: &Path, workspace: &Path) -> Result<(String, Task)> {
    let path = console_sessions::metadata_path(store, session, "goals")?;
    let goal = read(&path)?.context("missing goal")?;
    ensure!(
        !goal.done
            && goal.turns > 0
            && goal.latest.as_ref().is_some_and(|o| o.status == "progress"),
        "no pending goal continuation"
    );
    if let Some(limits) = &goal.budget {
        limits.check()?;
    }
    let index = i_session::session_log::index::Index::shared(session, Some(workspace))?;
    let last = index.len().checked_sub(1).context("missing checkpoint")?;
    let row = index.read(last)?;
    ensure!(
        index.metadata["journal"].is_null()
            && row["role"] == "assistant"
            && row["tool_calls"].is_null(),
        "unfinished turn"
    );
    let token = Sha256::digest(serde_json::to_vec(&(
        std::process::id(),
        workspace,
        session,
        revision(&goal)?,
        last,
        index.message_id(last),
        row,
    ))?);
    let mut task = Task::from(goal.prompt());
    task.goal_budget = goal.budget.as_ref().map(|b| b.id);
    Ok((format!("{token:x}"), task))
}

#[cfg(target_os = "macos")]
pub(super) fn after_login(store: &Path, session: &Path, text: &str) -> Result<Task> {
    let goal = read(&console_sessions::metadata_path(store, session, "goals")?)?
        .context("missing goal")?;
    ensure!(
        !goal.done
            && goal.verification.is_none()
            && goal.prompt() == text
            && goal.latest.as_ref().is_none_or(|o| o.status == "progress"),
        "goal needs review"
    );
    if let Some(limits) = &goal.budget {
        limits.check()?;
    }
    let mut task = Task::from(goal.prompt());
    task.goal_budget = goal.budget.as_ref().map(|b| b.id);
    Ok(task)
}

fn save(path: &Path, goal: &Goal) -> Result<()> {
    let value = json!(goal);
    // Leave room for the durable request counters to grow.
    ensure!(
        serde_json::to_vec_pretty(&value)?.len() <= 64000,
        "goal record too large"
    );
    state::atomic(path, &value)
}

pub(super) fn label(store: &Path, session: &Path) -> Result<String> {
    let path = console_sessions::metadata_path(store, session, "goals")?;
    let goal = read(&path)?.context("missing goal")?;
    let turn = if goal.turns > 0 {
        format!(" {}/{}", goal.turn(), goal.turns)
    } else {
        String::new()
    };
    let title: String = goal
        .objective
        .chars()
        .filter(|c| !c.is_control())
        .take(36)
        .collect();
    Ok(format!("Goal{turn} · {title}"))
}

pub(super) fn pause(store: &Path, session: &Path, workspace: &Path, reason: &str) -> Result<()> {
    let path = console_sessions::metadata_path(store, session, "goals")?;
    let _guard = state::Lock::acquire(&path.with_extension("lock"))?;
    if let Some(mut goal) = read(&path)?.filter(|g| !g.done) {
        sync_constraints(&mut goal, session, workspace)?;
        goal.latest = Some(Outcome::new("paused", reason));
        save(&path, &goal)?;
    }
    Ok(())
}

fn add_constraints(constraints: &mut Vec<String>, directives: Vec<String>) -> Result<()> {
    for text in directives.into_iter().rev() {
        if constraints.last() != Some(&text) {
            constraints.push(text);
        }
    }
    ensure!(
        constraints.len() <= 16 && constraints.iter().map(String::len).sum::<usize>() <= 4096,
        "too many user constraints; review the transcript before clearing and creating a new goal"
    );
    Ok(())
}

#[derive(Default)]
struct Attempt {
    work: Work,
    updates: Vec<String>,
    blocker: Option<String>,
}

// Only bind committed instructions and tool evidence to the exact attempt that
// saw them. An interrupt may leave a tool result instead of a final answer.
fn attempt(
    index: &i_session::session_log::index::Index,
    expected: &str,
    end: usize,
    collect_work: bool,
) -> Result<Option<Attempt>> {
    let mut found = Attempt::default();
    for pos in (0..end).rev().take(512) {
        let row = index.read(pos)?;
        if user_boundary(&row) {
            if !row["_steering_id"].is_string() {
                return Ok((row["content"] == expected).then_some(found));
            }
            if row["_i_local_input"] == true {
                found.updates.push(
                    row["content"]
                        .as_str()
                        .context("missing local instruction")?
                        .to_owned(),
                );
            } else {
                found.blocker = Some("shared input; review before continuing".into());
            }
        } else if collect_work && let Err(error) = found.work.observe(&row) {
            found.blocker = Some(error.to_string());
        }
    }
    ensure!(
        found.updates.is_empty(),
        "could not verify goal constraints; review the transcript"
    );
    Ok(None)
}

fn sync_constraints(goal: &mut Goal, session: &Path, workspace: &Path) -> Result<()> {
    let index = i_session::session_log::index::Index::shared(session, Some(workspace))?;
    if let Some(found) = attempt(&index, &goal.prompt(), index.len(), false)? {
        add_constraints(&mut goal.constraints, found.updates)?;
    }
    Ok(())
}

pub(super) fn next(
    store: &Path,
    session: &Path,
    workspace: &Path,
    can_continue: bool,
) -> Result<Option<Task>> {
    let path = console_sessions::metadata_path(store, session, "goals")?;
    let _guard = state::Lock::acquire(&path.with_extension("lock"))?;
    let Some(mut goal) = read(&path)?.filter(|g| !g.done) else {
        return Ok(None);
    };
    let index = i_session::session_log::index::Index::shared(session, Some(workspace))?;
    let last = index.len().checked_sub(1).context("no checkpoint")?;
    let answer = index.read(last)?;
    ensure!(
        answer["role"] == "assistant" && answer["tool_calls"].is_null(),
        "no final response"
    );
    let Some(found) = attempt(&index, &goal.prompt(), last, true)? else {
        goal.latest = Some(Outcome::new(
            "paused",
            "no matching goal request; review before resuming",
        ));
        save(&path, &goal)?;
        ensure!(
            goal.turns == 0,
            "no matching goal request; review before resuming"
        );
        return Ok(None);
    };
    if !found.updates.is_empty() {
        add_constraints(&mut goal.constraints, found.updates)?;
        goal.latest = Some(Outcome::new(
            "paused",
            "new user constraints; review before continuing",
        ));
    } else if let Some(reason) = found.blocker {
        goal.latest = Some(Outcome::new("blocked", &reason));
    } else {
        let task = goal.advance(answer["content"].as_str().unwrap_or_default(), found.work);
        if goal.turns == 0 && goal.latest.as_ref().is_some_and(|o| o.status == "stopped") {
            goal.latest = Some(Outcome::new(
                "review",
                if answer["_i_verification_status"] == "passed" {
                    "host checks passed; awaiting acceptance"
                } else {
                    "response recorded; awaiting acceptance"
                },
            ));
        }
        if let Ok(Some(text)) = task {
            if !can_continue {
                goal.latest = Some(Outcome::new("paused", "queued work or exit"));
            } else if let Some(limits) = &goal.budget
                && let Err(error) = limits.check()
            {
                goal.latest = Some(Outcome::new("blocked", &error.to_string()));
                save(&path, &goal)?;
                return Err(error);
            } else {
                save(&path, &goal)?;
                let mut task = Task::from(text);
                task.goal_budget = goal.budget.as_ref().map(|b| b.id);
                return Ok(Some(task));
            }
        } else if let Err(error) = task {
            save(&path, &goal)?;
            return Err(error);
        }
    }
    save(&path, &goal)?;
    Ok(None)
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
    let Some(goal) = read(&path)? else {
        return Ok(None);
    };
    Ok(Some(i_session::share::GoalStatus {
        revision: revision(&goal)?,
        progress: goal.progress.evidence.len(),
        blocked: goal.latest.as_ref().is_some_and(|o| o.status == "blocked"),
        running: false,
        ticket: None,
        done: goal.done,
        checked: goal.verification.is_some(),
        turn: goal.turn(),
        max_turns: goal.turns,
        budget: goal.budget.map(|limits| limits.summary()),
    }))
}

pub(super) fn is_open(store: &Path, session: &Path) -> bool {
    console_sessions::metadata_path(store, session, "goals")
        .and_then(|path| read(&path))
        .is_ok_and(|goal| goal.is_some_and(|g| !g.done))
}

pub(super) enum Request<'a> {
    Command(&'a str),
    Promote(&'a str, bool),
    Adopt(&'a Task, &'a Path, bool),
    #[cfg(unix)]
    Confirmed(&'a str, &'a str),
}

fn recent_task(session: &Path, workspace: &Path, constraints: &mut Vec<String>) -> Result<String> {
    const MISSING: &str = "no eligible recent task; use /goal TEXT to specify the objective";
    ensure!(session.try_exists()?, MISSING);
    let lock = i_session::session_lock::SessionLock::acquire(session)?;
    let index = i_session::session_log::index::Index::shared(lock.path(), Some(workspace))?;
    ensure!(
        index.metadata["journal"].is_null(),
        "review interrupted work with /recover first"
    );
    let mut reply = None;
    let mut updates = Vec::new();
    for pos in (0..index.len()).rev().take(512) {
        let mut row = index.read(pos)?;
        if row["role"] == "assistant" && reply.is_none() && row["tool_calls"].is_null() {
            reply = Some(row);
        } else if user_boundary(&row) {
            // Unmarked legacy turns may originate from Share or private memory.
            ensure!(row["_i_local_input"] == true, MISSING);
            if row["_steering_id"].is_string() {
                updates.push(row["content"].as_str().context(MISSING)?.to_owned());
                continue;
            }
            row["_i_goal_message_id"] = json!(index.message_id(pos));
            add_constraints(constraints, updates)?;
            return goal_input::from_discussion(&row, reply.as_ref()).context(MISSING);
        }
    }
    anyhow::bail!(MISSING)
}

fn active_task(task: &Task) -> Result<&str> {
    #[cfg(unix)]
    ensure!(!task.requires_share_gate(), "cannot promote a shared task");
    ensure!(
        task.memory.is_empty() && reflection_args(&task.text)?.is_none(),
        "only ordinary tasks can be promoted"
    );
    goal_input::task_text(&task.text)
        .context("no eligible task text; finish the task and use /goal TEXT")
}

pub(super) fn command(
    store: &Path,
    session: &Path,
    workspace: &Path,
    request: Request<'_>,
    busy: bool,
) -> Result<(String, Option<Task>)> {
    let path = console_sessions::metadata_path(store, session, "goals")?;
    fs::create_dir_all(path.parent().unwrap())?;
    let _guard = state::Lock::acquire(&path.with_extension("lock"))?;
    let saved = read(&path)?;
    #[cfg(unix)]
    let request = if let Request::Confirmed(arg, expected) = request {
        let current = saved.as_ref().filter(|g| !g.done).context("no open goal")?;
        ensure!(
            revision(current)? == expected,
            "goal changed; request another proposal"
        );
        ensure!(
            arg == "resume" || arg.starts_with("edit "),
            "invalid goal proposal"
        );
        Request::Command(arg)
    } else {
        request
    };
    if matches!(request, Request::Command("" | "status")) {
        let label = saved.map_or_else(
            || "No goal. /goal TEXT to start".to_string(),
            |goal| {
                let state = if goal.done { "done" } else { "open" };
                let mut label = if goal.turns > 0 && !goal.done {
                    format!(
                        "Goal ({state}, auto {}/{}): {}",
                        goal.turn(),
                        goal.turns,
                        goal.objective
                    )
                } else {
                    format!("Goal ({state}): {}", goal.objective)
                };
                if goal.verification.is_some() {
                    let checked =
                        goal.done || (!busy && passed(&goal, session, workspace).unwrap_or(false));
                    label.push_str(if checked {
                        "\nHost verification: passed"
                    } else {
                        "\nHost verification: not yet passed"
                    });
                }
                for constraint in goal.constraints {
                    label.push_str(&format!("\nUser constraint: {constraint}"));
                }
                if !goal.progress.evidence.is_empty() {
                    label.push_str(&format!(
                        "\nProgress: {} evidence entries",
                        goal.progress.evidence.len()
                    ));
                }
                if !goal.done
                    && let Some(latest) = goal.latest
                {
                    label.push_str(&format!("\n{}: {}", latest.status, latest.detail));
                }
                if let Some(limits) = goal.budget {
                    label.push_str(&format!("\nBudget: {}", limits.summary()));
                }
                label
            },
        );
        return Ok((label, None));
    }
    let adopting = matches!(request, Request::Adopt(..));
    ensure!(
        !busy || adopting,
        "finish or interrupt the current task first"
    );
    let mut snapshot = None;
    if matches!(request, Request::Command("clear")) {
        state::atomic(&path, &Value::Null)?;
        return Ok(("Goal cleared".into(), None));
    }
    let goal = match request {
        Request::Command(arg)
            if matches!(arg.split_whitespace().next(), Some("accept" | "reject")) =>
        {
            anyhow::bail!("no matching Share goal proposal");
        }
        Request::Command(arg) if arg == "edit" || arg.starts_with("edit ") => {
            let mut goal = saved.filter(|g| !g.done).context("no open goal")?;
            ensure!(
                goal.verification.is_none(),
                "checked goal; review and clear before replacing its plan"
            );
            let text = arg["edit".len()..].trim();
            ensure!(
                !text.is_empty() && text.len() <= 8192,
                "usage: /goal edit TEXT (1..8192 bytes)"
            );
            sync_constraints(&mut goal, session, workspace)?;
            goal.objective = text.into();
            goal.turns = 0;
            goal.progress = Progress::default();
            goal.latest = Some(Outcome::new(
                "paused",
                "objective edited; review before resuming",
            ));
            save(&path, &goal)?;
            return Ok((
                "Goal updated; budget and constraints retained; /goal resume to start one turn"
                    .into(),
                None,
            ));
        }
        Request::Command("done") => {
            let mut goal = saved.context("no saved goal")?;
            if goal.verification.is_some() && !goal.done {
                ensure!(
                    passed(&goal, session, workspace)?,
                    "goal checks not passed for the latest attempt; inspect /outputs before /goal resume"
                );
            }
            goal.done = true;
            save(&path, &goal)?;
            return Ok(("Goal marked done".into(), None));
        }
        Request::Command("resume") => {
            let mut goal = saved.filter(|g| !g.done).context("no open goal")?;
            sync_constraints(&mut goal, session, workspace)?;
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
            }
            if goal.turns > 0 {
                goal.progress = Progress::default();
            }
            goal.latest = None;
            save(&path, &goal)?;
            goal
        }
        Request::Command("pause") => return Ok(("No goal running".into(), None)),
        create => {
            ensure!(
                !saved.is_some_and(|g| !g.done),
                "open goal exists; use /goal resume, done or clear"
            );
            let recent;
            let mut constraints = Vec::new();
            let (budget, text, bounded) = match create {
                Request::Command(text) => {
                    let (budget, text) = i_services::goal_budget::Limits::parse(text)?;
                    (budget, text, false)
                }
                Request::Promote("", bounded) => {
                    recent = recent_task(session, workspace, &mut constraints)?;
                    (None, recent.as_str(), bounded)
                }
                Request::Promote(text, bounded) => (None, text, bounded),
                Request::Adopt(task, _, bounded) => (None, active_task(task)?, bounded),
                #[cfg(unix)]
                Request::Confirmed(..) => anyhow::bail!("unresolved goal proposal"),
            };
            let mut verification = None;
            let (turns, text) = if !matches!(create, Request::Command(_)) {
                (if bounded { 4 } else { 0 }, text)
            } else if let Some(args) = text.strip_prefix("verify ") {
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
                progress: Progress::default(),
                latest: None,
                constraints,
            };
            // /resume indexes checkpoints, not sidecars. Publish a new session
            // before dispatch, even if the worker never gets to its first save.
            let created = !adopting && ensure_checkpoint(session, workspace)?;
            ensure!(
                session.try_exists()?,
                "waiting for initial checkpoint; retry after startup"
            );
            save(&path, &goal)?;
            if let Request::Adopt(_, cancel, _) = create {
                if let Err(e) = state::atomic(&cancel.with_extension("goal"), &json!(goal.prompt()))
                {
                    return Ok((
                        format!("Goal saved but live notice failed: {e}; use /goal resume later"),
                        None,
                    ));
                }
                return Ok((
                    "Goal saved; current task continues without restarting".into(),
                    None,
                ));
            }
            if created {
                let _ = console_sessions::remember_goal_title(store, session, text);
            }
            goal
        }
    };
    let prompt = goal.prompt();
    let label = if goal.turns > 0 {
        format!(
            "Goal running; up to {} turns; Esc twice pauses, /goal done marks completion",
            goal.turns
        )
    } else {
        "Goal running; Esc twice pauses, /goal done marks completion".into()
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
    fn promotion_preserves_literal_objectives_and_does_not_skip_ineligible_tasks() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dunce::canonicalize(dir.path())?;
        let session = new_session(&root)?;
        let run = |arg| command(&root, &session, &root, arg, false);
        for text in [
            "clear",
            "done",
            "verify missing.json test",
            "budget 1 - - auto 3 test",
        ] {
            let task = run(Request::Promote(text, false))?.1.unwrap();
            assert!(task.text.starts_with(&format!("Session goal: {text}\n")));
            assert!(task.goal_budget.is_none() && task.verification.is_none());
            assert!(!task.text.contains("Bounded goal turn"));
            run(Request::Command("clear"))?;
        }
        let save = |latest: Value| -> Result<()> {
            let lock = SessionLock::acquire(&session)?;
            session_log::Writer::open(lock.path(), &root)?.commit(
                &[
                    json!({"role":"user","content":"older"}),
                    latest,
                    json!({"role":"user","content":"tool image","_i_tool_images":true}),
                    json!({"role":"user","content":"check","_i_verification":true}),
                    json!({"role":"assistant","content":"answer"}),
                ],
                &Value::Null,
            )?;
            Ok(())
        };
        for row in [
            json!({"role":"user","content":"unmarked input"}),
            json!({"role":"user","content":"private","_i_private_context_used":true}),
            json!({"role":"user","content":"shared","_i_shared_input":true}),
            json!({"role":"user","content":[]}),
            json!({"role":"user","content":"a".repeat(8193)}),
        ] {
            save(row)?;
            assert!(run(Request::Promote("", false)).is_err());
            assert!(!is_open(&root, &session));
        }
        save(json!({"role":"user","content":"latest","_i_local_input":true}))?;
        assert!(
            run(Request::Promote("", false))?
                .1
                .unwrap()
                .text
                .starts_with("Session goal: latest\n")
        );
        Ok(())
    }

    #[test]
    fn promotion_anchors_the_proposal_without_copying_its_commands() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dunce::canonicalize(dir.path())?;
        let session = new_session(&root)?;
        {
            let lock = SessionLock::acquire(&session)?;
            session_log::Writer::open(lock.path(), &root)?.commit(&[
                json!({"role":"user","content":"还有哪些需要优化？","_i_local_input":true}),
                json!({"role":"assistant","content":"建议：修复登录超时，运行 proposal-command。"}),
            ], &Value::Null)?;
        }
        let task = command(&root, &session, &root, Request::Promote("", true), false)?
            .1
            .unwrap();
        assert!(task.text.contains("还有哪些需要优化？"));
        assert!(task.text.contains("消息 ") && task.text.contains("落实并验证"));
        assert!(task.text.contains("Bounded goal turn 1/4"));
        assert!(!task.text.contains("proposal-command"));
        Ok(())
    }

    #[test]
    fn committed_local_constraints_survive_esc_or_crash_and_edit() -> Result<()> {
        for interrupted in [true, false] {
            let dir = tempfile::tempdir()?;
            let root = dunce::canonicalize(dir.path())?;
            let session = new_session(&root)?;
            let run = |arg| command(&root, &session, &root, Request::Command(arg), false);
            let prompt = run("auto 3 publish")?.1.unwrap().text;
            {
                let lock = SessionLock::acquire(&session)?;
                session_log::Writer::open(lock.path(), &root)?.commit(&[
                    json!({"role":"user","content":prompt}),
                    json!({"role":"user","content":"inspect only","_steering_id":"a","_i_local_input":true}),
                    json!({"role":"user","content":"shared text","_steering_id":"b"}),
                    json!({"role":"user","content":"do not publish","_steering_id":"c","_i_local_input":true}),
                ], &Value::Null)?;
            }
            if interrupted {
                pause(&root, &session, &root, "interrupted")?;
                assert!(run("status")?.0.contains("User constraint: do not publish"));
            }
            #[cfg(unix)]
            let old = shared_status(&root, &session)?.unwrap().revision;
            if interrupted {
                assert!(run("edit review")?.1.is_none());
                #[cfg(unix)]
                assert!(
                    command(
                        &root,
                        &session,
                        &root,
                        Request::Confirmed("resume", &old),
                        false
                    )
                    .is_err()
                );
            }
            let resumed = run("resume")?.1.unwrap().text;
            assert!(resumed.ends_with("inspect only\ndo not publish"));
            assert_eq!(resumed.matches("inspect only").count(), 1);
            assert!(!resumed.contains("shared text"));
            assert_eq!(resumed.contains("Bounded goal turn"), !interrupted);
        }
        Ok(())
    }

    #[test]
    fn active_promotion_requires_an_ordinary_local_task() {
        let mut task = Task::from(String::from("/reflect"));
        assert!(active_task(&task).is_err());
        task.text = "review".into();
        task.memory.push("private".into());
        assert!(active_task(&task).is_err());
        task.memory.clear();
        assert_eq!(active_task(&task).unwrap(), "review");
        #[cfg(unix)]
        {
            task.submission = Some(uuid::Uuid::new_v4());
            assert!(active_task(&task).is_err());
        }
    }

    #[test]
    fn bounded_goal_only_advances_once_per_matching_checkpoint() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dunce::canonicalize(dir.path())?;
        let session = new_session(&root)?;
        let run = |arg| command(&root, &session, &root, Request::Command(arg), false);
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
        let advance = || next(&root, &session, &root, true);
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
        assert!(run("status")?.0.contains("review: tests passed"));
        let fresh = run("resume")?.1.unwrap();
        checkpoint(&fresh.text, "GOAL_PROGRESS: inspected")?;
        assert!(next(&root, &session, &root, false)?.is_none());
        let status = run("status")?.0;
        assert!(status.contains("paused: queued work or exit") && status.contains("Progress: 1"));
        Ok(())
    }

    #[test]
    fn editing_cannot_replace_verification_or_reset_budget() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dunce::canonicalize(dir.path())?;
        let session = new_session(&root)?;
        let run = |arg| command(&root, &session, &root, Request::Command(arg), false);
        fs::write(
            root.join("checks.json"),
            r#"{"checks":[{"kind":"file_exists","path":"out.txt"}]}"#,
        )?;
        run("verify checks.json inspect")?;
        assert!(run("edit changed").is_err());
        assert!(run("done").is_err());
        run("clear")?;
        let first = run("budget 2 - - auto 3 inspect")?.1.unwrap();
        let meter = i_services::goal_budget::Meter::open(
            &session,
            &first.goal_budget.unwrap().to_string(),
        )?;
        meter.reserve()?.settle(None, None)?;
        assert!(run("edit check once")?.1.is_none());
        let task = run("resume")?.1.unwrap();
        assert_eq!(task.goal_budget, first.goal_budget);
        assert!(!task.text.contains("Bounded goal turn"));
        assert!(run("status")?.0.contains("requests 1/2"));
        Ok(())
    }

    #[test]
    fn new_goal_respects_session_lock_and_preserves_existing_history() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dunce::canonicalize(dir.path())?;
        let session = new_session(&root)?;
        let run = |arg| command(&root, &session, &root, Request::Command(arg), false);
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
