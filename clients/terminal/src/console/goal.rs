use super::*;
use crate::labels::GOAL;
use i_services::goal::documents;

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
            .is_some_and(|c| (1..=8).contains(&c.len())
                && c.iter().all(|check| matches!(
                    check["kind"].as_str(),
                    Some("file_exists" | "file_contains" | "command")
                ))),
        "expected 1..8 checks of known kinds"
    );
    if let Some(files) = plan.get("pinned_files") {
        let pins: i_session::verification::PinnedFiles = serde_json::from_value(files.clone())?;
        pins.validate(workspace, &plan)?;
    }
    let mut snapshot = tempfile::NamedTempFile::new()?;
    snapshot.write_all(&bytes)?;
    Ok((snapshot, format!("{:x}", Sha256::digest(bytes))))
}

fn checked_plan(workspace: &Path, plan: &Plan) -> Result<tempfile::NamedTempFile> {
    let (file, digest) = plan_snapshot(workspace, &plan.file)?;
    ensure!(
        digest == plan.digest,
        "verification plan changed; review it before creating another goal"
    );
    Ok(file)
}

fn passed(goal: &Goal, session: &Path, workspace: &Path) -> Result<bool> {
    let index = i_session::session_log::Checkpoint::open(session, workspace)?;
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
            return Ok(row["content"] == goal.prompt()
                && goal
                    .verification
                    .as_ref()
                    .is_some_and(|plan| checked_plan(workspace, plan).is_ok()));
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
            && goal.verification.is_none()
            && goal.latest.as_ref().is_some_and(|o| o.status == "progress"),
        "no pending goal continuation"
    );
    if let Some(limits) = &goal.budget {
        limits.check()?;
    }
    let index = i_session::session_log::Checkpoint::open(session, workspace)?;
    let last = index.len().checked_sub(1).context("missing checkpoint")?;
    let row = index.read(last)?;
    ensure!(!index.interrupted && final_answer(&row), "unfinished turn");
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
    task.goal_tools = true;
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
    task.goal_tools = true;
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

fn localized((zh, en): (&'static str, &'static str)) -> &'static str {
    if crate::labels::UI.timing.goal.starts_with('目') {
        zh
    } else {
        en
    }
}

pub(super) fn running_label() -> &'static str {
    localized(("进行中", "running"))
}

pub(super) fn live_label(phase: super::process::Phase) -> &'static str {
    use super::process::Phase::*;
    localized(match phase {
        Approval => ("等待授权", "approval"),
        Waiting => ("等待回答", "awaiting answer"),
        Verifying => ("验收中", "verifying"),
        Retrying => ("等待重试", "retrying"),
        Reconnecting => ("重连中", "reconnecting"),
        RateLimited => ("限流等待", "rate limited"),
        _ => return running_label(),
    })
}

// Only recognize known stop reasons. Never echo arbitrary evidence in the timer.
fn saved_label(outcome: Option<&Outcome>) -> &'static str {
    let (state, reason) =
        outcome.map_or(("paused", ""), |o| (o.status.as_str(), o.detail.as_str()));
    localized(match (state, reason) {
        ("limited", _) => ("预算耗尽", "limited"),
        ("blocked", "host checks not passed") => ("验收失败", "checks failed"),
        ("blocked", "unverified goal amendments; inspect /goal review") => {
            ("需求待验收", "review needed")
        }
        ("blocked", "verification plan unavailable or changed; review before resuming") => {
            ("验收计划异常", "check plan")
        }
        (
            "blocked",
            "user decision; explicitly resume to continue"
            | "shared input; review before continuing",
        ) => ("待确认", "review needed"),
        (
            "blocked",
            "failed test command still unresolved; check history and verify after repair",
        ) => ("测试未通过", "tests failed"),
        (
            "blocked",
            "repeated failed command or too many batch failures; inspect before resuming"
            | "same shell failure in three consecutive turns; review before retrying",
        ) => ("连续失败", "repeated failures"),
        ("blocked", "last shell batch failed; verify before completing") => {
            ("命令失败", "command failed")
        }
        ("blocked", "repeated edit cycle after replanning; review changes before resuming")
        | ("stopped", "repeated progress" | "repeated tool work") => ("进展停滞", "stalled"),
        ("blocked", _) => ("执行受阻", "blocked"),
        _ => ("已暂停", "paused"),
    })
}

pub(super) fn timer(store: &Path, session: &Path) -> Option<timing::GoalTimer> {
    let path = console_sessions::metadata_path(store, session, "goals").ok()?;
    read(&path)
        .ok()
        .flatten()
        .filter(|g| !g.done)
        .map(|g| timing::GoalTimer {
            elapsed: Duration::from_millis(g.elapsed_ms),
            counts: g.checklist.counts(),
            status: Some(saved_label(g.latest.as_ref())),
        })
}

fn record_time(goal: &mut Goal, elapsed: Duration) {
    goal.elapsed_ms = goal
        .elapsed_ms
        .saturating_add(elapsed.as_millis().try_into().unwrap_or(u64::MAX));
}

pub(super) fn saved(store: &Path, session: &Path) -> Result<Option<Goal>> {
    read(&console_sessions::metadata_path(store, session, "goals")?)
}

fn menu_option(action: &str, zh: bool) -> (String, String) {
    use crate::command_catalog::{goal_hint, goal_row};
    let (cn, en) = match action {
        "append-draft" => (
            "编辑追加草案（发送后生效）",
            "Edit amendment draft (submit to apply)",
        ),
        "discard-draft" => ("丢弃草案", "Discard draft"),
        "start-draft" => ("启动草案", "Start draft"),
        "edit-draft" => ("修改草案", "Edit draft"),
        "new" => ("创建目标", "New goal"),
        _ => {
            let command = if action == "confirm-clear" {
                "/goal clear"
            } else {
                action
            };
            let hint = goal_hint(command.trim_start_matches("/goal "), zh);
            return (goal_row(command, hint), action.to_owned());
        }
    };
    ((if zh { cn } else { en }).to_owned(), action.to_owned())
}

#[test]
fn menu_labels_preserve_actions_and_clear_confirmation() {
    for zh in [true, false] {
        for action in [
            "append-draft",
            "discard-draft",
            "start-draft",
            "edit-draft",
            "new",
        ] {
            let (label, value) = menu_option(action, zh);
            assert_eq!(action, value);
            assert!(!label.starts_with('/'));
        }
        let (label, value) = menu_option("confirm-clear", zh);
        assert!(label.starts_with("/goal clear  "));
        assert_eq!(value, "confirm-clear");
        for action in [
            "resume",
            "status",
            "requirements",
            "pause",
            "review",
            "edit",
            "history",
            "append",
        ] {
            let command = format!("/goal {action}");
            let (label, value) = menu_option(&command, zh);
            assert_eq!(value, command);
            assert!(label.starts_with(&command));
            assert!(!label[command.len()..].trim().is_empty());
        }
    }
}

pub(super) fn menu(
    ui: &mut Ui,
    current: Option<&Goal>,
    running: bool,
    busy: bool,
    draft: Option<&str>,
) -> Result<()> {
    let zh = crate::labels::UI.timing.goal.starts_with('目');
    let mut options = Vec::new();
    let mut add = |command: &str| {
        options.push(menu_option(command, zh));
    };
    if let Some(g) = current {
        let title: String = g
            .objective
            .chars()
            .filter(|c| !c.is_control())
            .take(90)
            .collect();
        let state = if g.done {
            localized(("已完成", "complete"))
        } else if running {
            running_label()
        } else {
            saved_label(g.latest.as_ref())
        };
        let mut summary = format!(
            "{} · {state} · {}",
            title,
            elapsed_label(g.elapsed_ms / 1000)
        );
        if let Some(counts) = g.checklist.summary() {
            summary.push_str(&format!(" · {counts}"));
        }
        if !g.done
            && let Some((id, task, started)) = g.checklist.focus()
        {
            let label = match (zh, started) {
                (true, true) => "进行中",
                (true, false) => "可执行",
                (false, true) => "In progress",
                (false, false) => "Ready",
            };
            let title: String = task.chars().filter(|c| !c.is_control()).take(72).collect();
            summary.push_str(&format!("\n{label} · #{id} {title}"));
        }
        if let Some(text) = g.continuous.usage.summary(zh) {
            summary.push_str(&format!("\n{text}"));
        }
        if let Some(b) = &g.budget {
            summary.push_str(&format!(" · {}", b.summary()));
        }
        ui.note(&summary)?;
        add("/goal status");
        add("/goal requirements");
        if running {
            add("/goal pause");
        } else if !busy {
            if !g.done {
                add("/goal resume");
                if g.verification.is_none() {
                    add("/goal append");
                    if let Some(text) = draft {
                        ui.note(text)?;
                        add("append-draft");
                        add("discard-draft");
                    }
                    add("/goal review");
                    add("/goal history");
                    add("/goal edit");
                }
            }
            add("confirm-clear");
        }
    }
    if !busy && current.is_none_or(|g| g.done) {
        if let Some(text) = draft {
            ui.note(text)?;
            add("start-draft");
            add("edit-draft");
            add("discard-draft");
        } else {
            add("new");
        }
    }
    if options.is_empty() {
        ui.note("[finish the active task first]")?;
    } else {
        ui.open_picker(PickerKind::Goal, options, 0)?;
    }
    Ok(())
}

pub(super) const UNKNOWN_SUBMISSION: &str =
    "model_submission_unknown; check provider usage and /recover before resuming";

pub(super) const INVALID_RESPONSE: &str =
    "provider_invalid_response; check provider usage and /recover before resuming";

pub(super) fn response_notice() -> &'static str {
    if crate::labels::UI.timing.goal.starts_with('目') {
        "厂商响应不完整或无效，未自动重发任务。重发可能重复计费。\n请先核对厂商用量和已有修改，再用 /recover 检查未完成的工具调用。"
    } else {
        "Response incomplete or invalid. No automatic task replay. Resending may incur duplicate charges.\nCheck provider usage and existing changes, then inspect unfinished tools with /recover."
    }
}

pub(super) fn submission_notice() -> &'static str {
    if crate::labels::UI.timing.goal.starts_with('目') {
        "请求提交和计费状态未知，重发可能重复计费。\n先核对厂商用量和已有修改。用 /events network 查看请求记录，/history 查看历史，/recover 检查未完成的工具调用。"
    } else {
        "Submission and billing unknown. Resending may incur duplicate charges.\nCheck provider usage and existing changes. Review /events network and /history, then inspect unfinished tools with /recover."
    }
}

pub(super) fn stop_notice(goal: &Goal) -> String {
    if goal.done {
        let label = &GOAL.complete;
        let counts = goal
            .checklist
            .counts()
            .map_or_else(String::new, |(done, total)| format!(" ({done}/{total})"));
        let zh = crate::labels::UI.timing.goal.starts_with('目');
        let mut report = format!(
            "✓ {label}{counts} · {}",
            elapsed_label(goal.elapsed_ms / 1000)
        );
        if let Some(usage) = goal.continuous.usage.summary(zh) {
            report.push_str(&format!("\n{usage}"));
        }
        let checks = if goal.verification.is_some() {
            &GOAL.passed
        } else {
            &GOAL.unchecked
        };
        report.push_str(&format!("\n{checks} · /goal status"));
        if let Some(review) = goal.continuous.review.first() {
            let label = &GOAL.review;
            let mut chars = review.chars().filter(|c| {
                !c.is_control() && !matches!(c,'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}')
            });
            let summary: String = chars.by_ref().take(120).collect();
            report.push_str(&format!("\n{label}: {summary}"));
            if chars.next().is_some() {
                report.push('…');
            }
        }
        report
    } else {
        let reason = goal.latest.as_ref().map_or("paused", |o| o.detail.as_str());
        let reason: &str = match reason {
            UNKNOWN_SUBMISSION | INVALID_RESPONSE => return GOAL.review_pause.clone(),
            "paused" => &GOAL.paused_reason,
            "task failed; review /recover before resuming" => &GOAL.failed,
            "unanswered user question; review before resuming" => &GOAL.unanswered,
            "queued work or exit" => &GOAL.queued,
            "missing committed update_goal; inspect the last turn" => &GOAL.missing_update,
            other => other,
        };
        GOAL.stopped.replace("{reason}", reason)
    }
}

pub(super) fn pause(
    store: &Path,
    session: &Path,
    workspace: &Path,
    reason: &str,
    elapsed: Duration,
    resources: Option<statusline::Resources>,
) -> Result<()> {
    finish(
        store,
        session,
        workspace,
        End::Paused(reason),
        elapsed,
        resources,
        None,
    )?;
    Ok(())
}

fn add_constraints(constraints: &mut Vec<String>, directives: Vec<String>) -> Result<()> {
    let mut next = constraints.clone();
    for text in directives.into_iter().rev() {
        if next.last() != Some(&text) {
            next.push(text);
        }
    }
    ensure!(
        next.len() <= i_services::goal::MAX_NATIVE_CONSTRAINTS
            && next.iter().map(String::len).sum::<usize>() <= 16384,
        "local instructions exceed {} entries or 16384 bytes; checkpoint unchanged, preserve this goal and transcript",
        i_services::goal::MAX_NATIVE_CONSTRAINTS
    );
    *constraints = next;
    Ok(())
}

// Only checkpoint-producing paths may enqueue an overflow document. A plan
// preview, edit or proposal must never commit a side effect while recovering.
fn accept_steering(goal: &mut Goal, updates: Vec<String>, checkpoint: Option<&Path>) -> Result<()> {
    if updates.is_empty() {
        return Ok(());
    }
    let mut batch = Vec::new();
    add_constraints(&mut batch, updates)?;
    if !goal.continuous.document_instructions {
        if goal.constraints.last() == batch.first() {
            batch.remove(0);
        }
        if goal.constraints.len() + batch.len() <= i_services::goal::MAX_NATIVE_CONSTRAINTS
            && goal
                .constraints
                .iter()
                .chain(&batch)
                .map(String::len)
                .sum::<usize>()
                <= 16384
        {
            goal.constraints.extend(batch);
            return Ok(());
        }
    }
    let path = checkpoint
        .context("pending local instructions; use /goal resume before editing or planning")?;
    // Same active version + same ordered batch yields exactly the same body
    // on retry, even if the document committed before the checkpoint did.
    let fingerprint = format!("{:x}", Sha256::digest(serde_json::to_vec(&batch)?));
    let text = batch
        .iter()
        .enumerate()
        .map(|(i, item)| {
            format!(
                "[Local instruction v{}+{} {fingerprint}] {item}",
                goal.document_version,
                i + 1
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    documents::append_instructions(path, goal, &text)
}

#[derive(Default)]
struct Attempt {
    work: Work,
    update: Option<i_services::goal::Update>,
    updates: Vec<String>,
    committed: std::collections::HashSet<String>,
    blocker: Option<String>,
}

impl Attempt {
    // The runner has exited. Preserve the FIFO boundary between its committed
    // instructions and local messages that arrived after its last poll.
    fn late_input(&mut self, inbox: &Path) -> Result<std::collections::HashSet<String>> {
        let mut ids = std::collections::HashSet::new();
        let mut late = Vec::new();
        for item in steering::pending(inbox)? {
            if item["local"] != true {
                self.blocker = Some("shared input; review before continuing".into());
                continue;
            }
            let id = i_protocol::field(&item, "id")?;
            if ids.insert(id.to_owned()) && !self.committed.contains(id) {
                late.push(i_protocol::field(&item, "text")?.to_owned());
            }
        }
        self.updates.splice(..0, late.into_iter().rev());
        Ok(ids)
    }
}

// Only bind committed instructions and tool evidence to the exact attempt that
// saw them. An interrupt may leave a tool result instead of a final answer.
fn attempt(
    index: &i_session::session_log::Checkpoint<'_>,
    matches_prompt: impl FnOnce(&Value) -> bool,
    end: usize,
    collect_work: bool,
) -> Result<Option<Attempt>> {
    let mut found = Attempt::default();
    let mut after_failure = false;
    let mut staged = std::collections::HashSet::<String>::new();
    let mut updated = false;
    for pos in (0..end).rev().take(512) {
        let row = index.read(pos)?;
        if user_boundary(&row) {
            let unrestricted = goal_input::unrestricted_source(&row);
            let Some(id) = row["_steering_id"].as_str() else {
                return Ok((unrestricted && matches_prompt(&row["content"])).then_some(found));
            };
            if unrestricted && row["_i_local_input"] == true {
                staged.clear();
                updated = false;
                found.committed.insert(id.to_owned());
                found.updates.push(
                    row["content"]
                        .as_str()
                        .context("missing local instruction")?
                        .to_owned(),
                );
            } else {
                found.blocker = Some("shared input; review before continuing".into());
            }
        } else if collect_work {
            // A failed host proposal is superseded by a fresh repair, not another vote to finish.
            if matches!(
                row["_i_verification_status"].as_str(),
                Some("failed" | "superseded")
            ) {
                after_failure = true;
                staged.clear();
            }
            if after_failure {
                continue;
            }
            if let Err(error) = found.work.observe(&row) {
                found.blocker = Some(error.to_string());
            }
            if row["role"] == "tool"
                && i_protocol::goal_progress::ToolReceipt::read(&row)?
                    == i_protocol::goal_progress::ToolReceipt::Staged
            {
                staged.insert(
                    row["tool_call_id"]
                        .as_str()
                        .context("missing goal call id")?
                        .to_owned(),
                );
            } else if row["role"] == "assistant" {
                for call in row["tool_calls"].as_array().into_iter().flatten() {
                    if call["function"]["name"] == "update_goal"
                        && call["id"].as_str().is_some_and(|id| staged.remove(id))
                    {
                        // Scan newest first: only a local input can separate
                        // two proposals. Never merge an older acceptance vote.
                        ensure!(!updated, "multiple goal updates in one checkpoint");
                        updated = true;
                        if found.update.is_some() {
                            continue;
                        }
                        found.update = Some(serde_json::from_str(
                            call["function"]["arguments"]
                                .as_str()
                                .context("missing goal arguments")?,
                        )?);
                    }
                }
                staged.clear();
            }
        }
    }
    ensure!(
        found.updates.is_empty(),
        "could not verify goal constraints; review the transcript"
    );
    Ok(None)
}

fn recover_constraints(
    checkpoint: Option<&Path>,
    goal: &mut Goal,
    index: &i_session::session_log::Checkpoint<'_>,
) -> Result<()> {
    let found = attempt(
        index,
        |text| *text == goal.prompt() || *text == goal.pre_compact_prompt(),
        index.len(),
        false,
    )?;
    if let Some(found) = found {
        accept_steering(goal, found.updates, checkpoint)?;
    }
    Ok(())
}

fn sync_constraints(goal: &mut Goal, session: &Path, workspace: &Path) -> Result<()> {
    let index = i_session::session_log::Checkpoint::open(session, workspace)?;
    recover_constraints(None, goal, &index)
}

// Non-command marker keeps even older readers fail-closed. Only a goal save
// publishes the new head. The existing per-turn history window remains bounded.
fn pending_count(goal: &Goal) -> usize {
    let keys = &goal.continuous.pending_tests;
    keys.first()
        .and_then(|k| k.strip_prefix("checks:"))
        .and_then(|s| s.split_once(':'))
        .and_then(|(n, _)| n.parse().ok())
        .unwrap_or(keys.len())
}

fn check_file(path: &Path, hash: &str) -> Result<PathBuf> {
    ensure!(
        hash.len() == 64 && hash.bytes().all(|c| c.is_ascii_hexdigit()),
        "invalid test page digest"
    );
    let file = path.with_extension(format!("checks-{hash}.page"));
    ensure!(!file.is_symlink(), "unsafe test page");
    Ok(file)
}

fn check_bytes(path: &Path, hash: &str) -> Result<Vec<u8>> {
    let bytes = state::read_bounded(&check_file(path, hash)?, 16384)?;
    ensure!(
        format!("{:x}", Sha256::digest(&bytes)) == hash,
        "test page digest mismatch"
    );
    Ok(bytes)
}

fn read_checks(path: &Path, hash: &str) -> Result<(Vec<String>, Option<String>)> {
    Ok(serde_json::from_slice(&check_bytes(path, hash)?)?)
}

fn mirror_goal(path: &Path, goal: &Goal, restore: bool) -> Result<Value> {
    let backup = path.with_extension("archive-copy.json");
    let (src, dst) = if restore {
        (backup.as_path(), path)
    } else {
        (path, backup.as_path())
    };
    let pending = &goal.continuous.pending_tests;
    let walk = |publish: bool| -> Result<usize> {
        let Some(marker) = pending.first().and_then(|k| k.strip_prefix("checks:")) else {
            return Ok(0);
        };
        let mut remaining = pending_count(goal);
        ensure!(
            pending.len() == 1 && remaining > 16,
            "invalid pending test index"
        );
        let mut cursor = Some(
            marker
                .split_once(':')
                .context("invalid test head")?
                .1
                .to_owned(),
        );
        let mut copied = 0;
        while let Some(hash) = cursor {
            let bytes = check_bytes(src, &hash)?;
            let (keys, previous): (Vec<String>, Option<String>) = serde_json::from_slice(&bytes)?;
            ensure!(
                !keys.is_empty() && keys.len() <= 128 && keys.len() <= remaining,
                "invalid test page size"
            );
            remaining -= keys.len();
            let target = check_file(dst, &hash)?;
            if target.try_exists()? {
                check_bytes(dst, &hash)?;
            } else if publish {
                let mut tmp = tempfile::NamedTempFile::new_in(
                    target.parent().context("missing test page parent")?,
                )?;
                std::io::Write::write_all(&mut tmp, &bytes)?;
                tmp.as_file().sync_all()?;
                tmp.persist_noclobber(&target).map_err(|e| e.error)?;
                check_bytes(dst, &hash)?;
                copied += 1;
            }
            cursor = previous;
        }
        ensure!(remaining == 0, "incomplete test index");
        Ok(copied)
    };
    walk(false)?;
    let mut result = i_services::goal::archive::mirror(path, &goal.checklist, restore)?;
    result["copied_check_pages"] = json!(walk(true)?);
    Ok(result)
}

fn visit_checks(
    path: &Path,
    head: &str,
    mut remaining: usize,
    tail: Option<&str>,
    mut visit: impl FnMut(Vec<String>, Option<&str>, usize) -> Result<()>,
) -> Result<()> {
    let mut cursor = Some(head.to_owned());
    while cursor.as_deref() != tail {
        let hash = cursor.context("incomplete test index")?;
        let (page, previous) = read_checks(path, &hash)?;
        ensure!(
            !page.is_empty() && page.len() <= 128 && page.len() <= remaining,
            "invalid test page size"
        );
        remaining -= page.len();
        visit(page, previous.as_deref(), remaining)?;
        cursor = previous;
    }
    ensure!(remaining == 0, "incomplete test index");
    Ok(())
}

fn reconcile_checks(path: &Path, goal: &mut Goal, work: &Work) -> Result<()> {
    let observed = work.observed_tests();
    if observed.is_empty() {
        return Ok(());
    }
    let count = pending_count(goal);
    let pending = &mut goal.continuous.pending_tests;
    let mut added = std::collections::BTreeSet::new();
    work.reconcile_tests(&mut added);
    let mut head = None;
    let mut total = 0usize;
    let mut rebuild = None;
    if let Some(marker) = pending.first().and_then(|k| k.strip_prefix("checks:")) {
        ensure!(
            pending.len() == 1 && count > 16,
            "invalid pending test index"
        );
        let old = marker.split_once(':').context("invalid test head")?.1;
        let mut repaired = 0;
        // Preflight every page. The link after the oldest affected page
        // identifies an immutable suffix that needs no new files.
        visit_checks(path, old, count, None, |keys, previous, remaining| {
            let before = repaired;
            for key in keys {
                added.remove(&key);
                repaired += usize::from(observed.get(&key) == Some(&true));
            }
            if repaired != before {
                head = previous.map(str::to_owned);
                total = remaining;
            }
            Ok(())
        })?;
        if repaired > 0 {
            // Small results must still collapse to the inline representation.
            if count - repaired + added.len() <= 16 {
                head = None;
                total = 0;
            }
            rebuild = Some((old, count - total, head.clone()));
        } else if added.is_empty() {
            return Ok(());
        } else {
            head = Some(old.to_owned());
            total = count;
        }
    }
    let mut remaining_inline = head.is_none();
    let mut stage = |keys: Vec<String>| -> Result<()> {
        total += keys.len();
        let page = json!([keys, head]);
        let hash = format!("{:x}", Sha256::digest(serde_json::to_vec_pretty(&page)?));
        let file = check_file(path, &hash)?;
        if !file.try_exists()? {
            state::atomic(&file, &page)?;
        }
        read_checks(path, &hash)?;
        head = Some(hash);
        Ok(())
    };
    let mut buffer = Vec::new();
    if let Some((old, prefix, tail)) = rebuild {
        visit_checks(path, old, prefix, tail.as_deref(), |keys, _, _| {
            buffer.extend(
                keys.into_iter()
                    .filter(|key| observed.get(key) != Some(&true)),
            );
            if buffer.len() >= 128 {
                remaining_inline = false;
                stage(buffer.drain(..128).collect())?;
            }
            Ok(())
        })?;
    } else if remaining_inline {
        for key in pending.iter() {
            added.remove(key);
            if observed.get(key) != Some(&true) {
                buffer.push(key.clone());
            }
        }
    }
    buffer.extend(added);
    if remaining_inline && buffer.len() <= 16 {
        *pending = buffer.into_iter().collect();
    } else {
        for chunk in buffer.chunks(128) {
            stage(chunk.to_vec())?;
        }
        *pending = [format!("checks:{total}:{}", head.unwrap())].into();
    }
    Ok(())
}

pub(super) enum End<'a> {
    Completed { can_continue: bool },
    Revised { can_continue: bool },
    Paused(&'a str),
}

pub(super) fn finish(
    store: &Path,
    session: &Path,
    workspace: &Path,
    end: End<'_>,
    elapsed: Duration,
    resources: Option<statusline::Resources>,
    inbox: Option<&Path>,
) -> Result<Option<Task>> {
    let path = console_sessions::metadata_path(store, session, "goals")?;
    let _guard = state::Lock::acquire(&path.with_extension("lock"))?;
    let Some(mut goal) = read(&path)?.filter(|g| !g.done) else {
        return Ok(None);
    };
    documents::pin(&path, &mut goal)?;
    record_time(&mut goal, elapsed);
    goal.continuous.usage.add(&json!(resources));
    let index = i_session::session_log::Checkpoint::open(session, workspace)?;
    let (last, answer) = match end {
        End::Completed { .. } => {
            let last = index.len().checked_sub(1).context("no checkpoint")?;
            let answer = index.read(last)?;
            ensure!(final_answer(&answer), "no final response");
            (last, answer)
        }
        End::Paused(_) | End::Revised { .. } => (index.len(), Value::Null),
    };
    let submitted_prompt = goal.prompt();
    let revised = matches!(end, End::Revised { .. });
    let paused = matches!(end, End::Paused(_));
    let mut adopted = false;
    let matches = |text: &Value| {
        if *text == submitted_prompt || (paused && *text == goal.pre_compact_prompt()) {
            return true;
        }
        adopted = *text == adoption_notice(&goal);
        adopted
    };
    let Some(mut found) = attempt(&index, matches, last, !paused)? else {
        let reason = match end {
            End::Paused(reason) => reason,
            End::Completed { .. } | End::Revised { .. } => {
                "no matching goal request; review before resuming"
            }
        };
        goal.latest = Some(Outcome::new("paused", reason));
        save(&path, &goal)?;
        if let Some(inbox) = inbox {
            steering::publish(inbox, i_protocol::harness::HarnessEvent::GoalPaused)?;
        }
        return Ok(None);
    };
    if revised {
        // The worker signal is advisory. Check the durable document head before
        // local steering can itself spill into a new document.
        let boundary = index.read(last.checked_sub(1).context("missing goal checkpoint")?)?;
        if index.interrupted || !matches!(boundary["role"].as_str(), Some("user" | "tool")) {
            found.blocker = Some("unfinished tool batch; inspect /recover before resuming".into());
        } else if goal.verification.is_some()
            || !inbox
                .map(steering::revision_pending)
                .transpose()?
                .unwrap_or(false)
            || documents::current(&path, &goal)?
                .is_none_or(|(_, version)| version <= goal.document_version)
        {
            found.blocker = Some("no matching goal revision; review before resuming".into());
        }
    }
    let ids = inbox
        .map(|path| found.late_input(path))
        .transpose()?
        .unwrap_or_default();
    let late = ids.iter().any(|id| !found.committed.contains(id));
    let save = |path: &Path, goal: &Goal| -> Result<()> {
        if let Some(inbox) = inbox
            && goal.done
        {
            steering::commit_goal(inbox, goal.event_binding(), || save(path, goal))?;
        } else {
            save(path, goal)?;
            if let Some(inbox) = inbox
                && goal.latest.as_ref().is_some_and(|o| o.status != "progress")
            {
                steering::publish(inbox, i_protocol::harness::HarnessEvent::GoalPaused)?;
            }
        }
        if let Some(inbox) = inbox
            && !ids.is_empty()
        {
            steering::acknowledge(inbox, &ids)?;
        }
        Ok(())
    };
    let steering = !found.updates.is_empty();
    let prior = goal.constraints.len();
    if steering {
        accept_steering(&mut goal, found.updates, Some(&path))?;
    }
    let can_continue = match end {
        End::Completed { can_continue } | End::Revised { can_continue } => can_continue,
        End::Paused(reason) => {
            goal.continuous.log(goal.elapsed_ms, "paused", reason);
            goal.latest = Some(Outcome::new("paused", reason));
            save(&path, &goal)?;
            return Ok(None);
        }
    };
    // Keep failed checks even on a missed update or an interrupted proposal.
    reconcile_checks(&path, &mut goal, &found.work)?;
    let amended = documents::activate(&path, &mut goal)?;
    let changed = amended || prior != goal.constraints.len();
    if steering || amended {
        goal.continuous.review.clear();
        goal.continuous.test_checkpoint = None;
    }
    let replan = changed
        && !index.interrupted
        && found.work.failed_check().is_none()
        && goal.continuous.pending_tests.is_empty()
        && match &found.update {
            Some(update) => update.completing() || update.active(),
            None => revised || late || found.work.superseded(),
        };
    if let Some(reason) = found.blocker {
        goal.latest = Some(Outcome::new("blocked", &reason));
    } else if adopted {
        // Keep the checks and steering, but never commit progress from a non-goal worker.
        goal.latest = Some(Outcome::new("paused", "saved during an ordinary task"));
    } else if !replan
        && (revised
            || ((steering || amended)
                && !found.update.as_ref().is_some_and(|update| update.active())))
    {
        goal.latest = Some(Outcome::new(
            "paused",
            "new user constraints; review before continuing",
        ));
    } else {
        let task = if replan && (found.update.is_none() || found.work.observations().is_empty()) {
            Ok(Some(goal.replan_after_input()))
        } else if let Some(mut update) = found.update {
            if replan && update.completing() {
                // Retain validated milestones, never accept the older scope's review.
                update.status = i_protocol::goal_tools::Status::Active;
                update.review.clear();
            }
            if update.completing() && !documents::reviewed(&path, &goal)? {
                goal.latest = Some(Outcome::new(
                    "blocked",
                    "unverified goal amendments; inspect /goal review",
                ));
                save(&path, &goal)?;
                return Ok(None);
            }
            let stamp = if !amended
                && !steering
                && goal.document_version > 0
                && !index.interrupted
                && !found.work.observed_tests().is_empty()
            {
                test_stamp(
                    &index,
                    last,
                    &submitted_prompt,
                    goal.turn(),
                    goal.document_version,
                    &found.work,
                )?
            } else {
                None
            };
            let task = goal.apply_checkpoint(&path, update, found.work);
            goal.continuous.test_checkpoint = if matches!(task, Ok(Some(_))) {
                stamp
            } else {
                None
            };
            task
        } else {
            goal.latest = Some(Outcome::new(
                "paused",
                "missing committed update_goal; inspect the last turn",
            ));
            save(&path, &goal)?;
            return Ok(None);
        };
        if let Some(plan) = &goal.verification
            && goal.latest.as_ref().is_some_and(|o| o.status == "checking")
        {
            if answer["_i_verification_status"] == "passed" && checked_plan(workspace, plan).is_ok()
            {
                goal.done = true;
                goal.latest = Some(Outcome::new("complete", "host checks passed"));
            } else {
                goal.latest = Some(Outcome::new("blocked", "host checks not passed"));
            }
        }
        if let Some(latest) = &goal.latest {
            goal.continuous
                .log(goal.elapsed_ms, &latest.status, &latest.detail);
        }
        if let Ok(Some(text)) = task {
            if !can_continue {
                goal.latest = Some(Outcome::new("paused", "queued work or exit"));
            } else if let Some(limits) = &goal.budget
                && let Err(error) = limits.check()
            {
                goal.latest = Some(Outcome::new("limited", &error.to_string()));
                save(&path, &goal)?;
                return Err(error);
            } else {
                let mut task = Task::from(text);
                if let Some(plan) = &mut goal.verification {
                    // Snapshot failure prevents dispatch, not publication of the finished turn.
                    let file = match checked_plan(workspace, plan) {
                        Ok(file) => file,
                        Err(error) => {
                            let reason =
                                "verification plan unavailable or changed; review before resuming";
                            goal.latest = Some(Outcome::new("blocked", reason));
                            goal.continuous.log(goal.elapsed_ms, "blocked", reason);
                            save(&path, &goal)?;
                            return Err(error.context(reason));
                        }
                    };
                    plan.attempt = uuid::Uuid::new_v4().to_string();
                    task = Task::from(goal.prompt());
                    task.verification = Some(file);
                }
                save(&path, &goal)?;
                task.goal_tools = true;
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
        max_turns: 0,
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
    Promote(&'a str),
    Adopt(&'a Task, &'a Path),
    #[cfg(unix)]
    Confirmed(&'a str, &'a str),
}

fn final_answer(row: &Value) -> bool {
    row["role"] == "assistant"
        && row["function_call"].is_null()
        && (row["tool_calls"].is_null() || row["tool_calls"].as_array().is_some_and(Vec::is_empty))
}

fn recent_task(
    session: &Path,
    workspace: &Path,
    constraints: &mut Vec<String>,
) -> Result<(String, bool)> {
    const MISSING: &str = "no eligible recent task; use /goal TEXT to specify the objective";
    ensure!(
        session.try_exists()?,
        "this session has no saved conversation yet; use /goal TEXT to specify the objective"
    );
    let lock = i_session::session_lock::SessionLock::acquire(session)?;
    let index = i_session::session_log::Checkpoint::open(lock.path(), workspace)?;
    ensure!(
        !index.interrupted,
        "review interrupted work with /recover first"
    );
    let mut reply = None;
    let mut updates = Vec::new();
    for pos in (0..index.len()).rev().take(512) {
        let mut row = index.read(pos)?;
        if reply.is_none() && final_answer(&row) {
            reply = Some(row);
        } else if user_boundary(&row) {
            // Unmarked legacy turns may originate from Share or private memory.
            ensure!(
                row["_i_local_input"] == true && goal_input::unrestricted_source(&row),
                "the latest task could not be verified as local input; use /goal TEXT to specify the objective"
            );
            if row["_steering_id"].is_string() {
                updates.push(row["content"].as_str().context(MISSING)?.to_owned());
                continue;
            }
            row["_i_goal_message_id"] = json!(index.message_id(pos));
            add_constraints(constraints, updates)?;
            let original = goal_input::from_message(&row).context(MISSING)?;
            let objective = goal_input::from_discussion(&row, reply.as_ref()).context(
                "the latest discussion has no recognizable actionable proposal; use /goal TEXT to specify the objective",
            )?;
            // A generated discussion reference is a single guarded instruction,
            // even if the quoted question contains line breaks.
            let literal = objective == original;
            return Ok((objective, literal));
        }
    }
    anyhow::bail!(MISSING)
}

fn adoption_notice(goal: &Goal) -> String {
    let objective = if goal.document_version > 0 {
        format!(
            "Original requirements saved through v{}.",
            goal.document_version
        )
    } else {
        goal.objective.clone()
    };
    format!(
        "Session goal: {objective}\nThe user saved this ordinary task as a goal. Finish only the current task under its existing limits. Report evidence and remaining work. Goal tools are not available until the user resumes the goal."
    )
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

fn test_stamp(
    index: &i_session::session_log::Checkpoint<'_>,
    last: usize,
    prompt: &str,
    turn: usize,
    version: i64,
    work: &Work,
) -> Result<Option<String>> {
    let Some(id) = index.message_id(last) else {
        return Ok(None);
    };
    let bytes = serde_json::to_vec(&(id, last, prompt, turn, version, work.observed_tests()))?;
    Ok(Some(format!("{:x}", Sha256::digest(bytes))))
}
fn observed(
    path: &Path,
    session: &Path,
    workspace: &Path,
    goal: &Goal,
    query: &str,
) -> Result<String> {
    let stamp = goal
        .continuous
        .test_checkpoint
        .as_deref()
        .context("no published test checkpoint")?;
    let index = i_session::session_log::Checkpoint::open(session, workspace)?;
    let last = index.len().checked_sub(1).context("empty session")?;
    ensure!(
        !index.interrupted && final_answer(&index.read(last)?),
        "unfinished turn"
    );
    for pos in (0..last).rev().take(512) {
        let row = index.read(pos)?;
        if !user_boundary(&row) || row["_steering_id"].is_string() {
            continue;
        }
        let prompt = row["content"].as_str().context("missing prompt")?;
        let found =
            attempt(&index, |text| *text == prompt, last, true)?.context("missing test turn")?;
        ensure!(
            found.update.is_some()
                && found.blocker.is_none()
                && test_stamp(
                    &index,
                    last,
                    prompt,
                    goal.turn() - 1,
                    goal.document_version,
                    &found.work
                )?
                .as_deref()
                    == Some(stamp),
            "test checkpoint mismatch"
        );
        let tests = found.work.observed_tests();
        if query.is_empty() {
            return Ok(serde_json::to_string_pretty(
                &json!({"checkpoint":stamp,"turn":goal.turn()-1,"tests":tests}),
            )?);
        }
        let (entry, key) = query
            .split_once(' ')
            .context("usage: /goal evidence host ID HASH")?;
        let passed = *tests.get(key).context("test not in checkpoint")?;
        return documents::record_observed(path, goal, entry.parse()?, key, passed, stamp);
    }
    anyhow::bail!("missing test checkpoint")
}

// Keep the inline prefix to one page; all further additions use the document store.
const INLINE_PAGE: usize = 8;

fn inline_appends(goal: &Goal) -> Result<Vec<&str>> {
    let state = &goal.continuous;
    ensure!(
        state.prior_inline_starts.is_empty() || state.last_inline_start.is_some(),
        "missing inline head"
    );
    ensure!(
        state.prior_inline_starts.len() < INLINE_PAGE,
        "invalid inline count"
    );
    let mut end = goal.objective.len();
    let mut items = Vec::new();
    for &start in state
        .prior_inline_starts
        .iter()
        .chain(&state.last_inline_start)
        .rev()
    {
        let text = goal
            .objective
            .get(start..end)
            .and_then(|part| part.strip_prefix("\n\n+ "))
            .filter(|text| start > 0 && !text.is_empty() && !text.contains('\n'))
            .context("invalid inline append boundary")?;
        items.push(text);
        end = start;
    }
    items.reverse();
    Ok(items)
}

pub(super) struct DocumentPage {
    pub body: String,
    pub buttons: Vec<(String, String)>,
    pub index: usize,
    pub pages: u64,
}

pub(super) fn document_view(
    store: &Path,
    session: &Path,
    history: bool,
    cursor: i64,
) -> Result<DocumentPage> {
    let path = console_sessions::metadata_path(store, session, "goals")?;
    let _guard = state::Lock::acquire(&path.with_extension("lock"))?;
    let goal = read(&path)?.context("missing goal")?;
    let items = inline_appends(&goal)?;
    let offset = items.len() as u64;
    let limit = if cursor == 0 { 10 - items.len() } else { 10 };
    let (mut page, total) = documents::page_with_total(&path, &goal, cursor, history, limit)?;
    let cursor = cursor as u64;
    let mut buttons = Vec::new();
    let op = if history { "history" } else { "requirements" };
    if cursor > 0 {
        buttons.push((
            "<".into(),
            format!("/goal {op} {}", cursor.saturating_sub(10)),
        ));
    } else if !items.is_empty() {
        page["inline_appends"] = json!(items);
    }
    if let Some(next) = page["next"].take().as_u64() {
        buttons.push((">".into(), format!("/goal {op} {next}")));
    }
    let body = if history {
        let mut lines = vec![localized(("目标历史", "Goal history")).to_owned()];
        if cursor == 0 {
            lines.extend(items.iter().map(|text| format!("• {text}")));
        }
        for row in page["entries"].as_array().context("invalid history")? {
            lines.push(format!(
                "v{} · {} · {}",
                row[0],
                row[1],
                row[2].as_str().context("invalid digest")?
            ));
        }
        console_tools::safe(&lines.join("\n"))
    } else {
        requirement_list(&page)?
    };
    let pages = (total + offset).div_ceil(10).max(1);
    let index = ((cursor + offset) / 10).min(pages - 1) as usize;
    Ok(DocumentPage {
        body,
        buttons,
        index,
        pages,
    })
}

fn requirement_list(page: &Value) -> Result<String> {
    let mut lines = vec![localized(("目标需求", "Goal requirements")).to_owned()];
    if let Some(items) = page["inline_appends"].as_array() {
        lines.push(localized(("短追加", "Short additions")).into());
        for item in items {
            lines.push(format!("• {}", item.as_str().context("invalid addition")?));
        }
    }
    let mut previous = None;
    for row in page["entries"].as_array().context("invalid requirements")? {
        let version = row[1].as_u64().context("invalid version")?;
        if previous != Some(version) {
            let state = if version > page["active_version"].as_u64().unwrap_or_default() {
                localized(("待生效", "pending"))
            } else {
                localized(("已生效", "active"))
            };
            lines.push(format!(
                "\nv{version} · {state} · {}",
                localized(("# 为需求编号", "# = requirement ID"))
            ));
            previous = Some(version);
        }
        let body = row[2]
            .as_str()
            .context("invalid requirement")?
            .trim_matches(['\n', '\r']);
        lines.push(format!("#{}  {}", row[0], body.replace('\n', "\n    ")));
    }
    if lines.len() == 1 {
        lines.push(localized(("当前页没有需求记录。", "No requirements on this page.")).into());
    }
    if let Some(next) = page["next"].as_u64() {
        lines.push(format!(
            "\n{} /goal requirements {next}",
            localized(("下一页：", "Next:"))
        ));
    }
    Ok(console_tools::safe(&lines.join("\n")))
}

// A note draft creates dependencies, never evidence, execution rights or completed tasks.
fn notes_checklist(text: &str) -> Result<i_protocol::goal_tools::Checklist> {
    use i_protocol::goal_tools::Update;
    let (plan, data) = text
        .rsplit_once('\n')
        .context("expected notes JSON on last line")?;
    ensure!(
        !plan.trim().is_empty() && text.len() <= 8192,
        "invalid notes plan"
    );
    let notes: Vec<String> = serde_json::from_str(data)?;
    ensure!(
        (1..=48).contains(&notes.len()) && notes.iter().all(|n| !n.trim().is_empty()),
        "expected 1–48 non-empty notes"
    );
    let tasks: Vec<_> = (0..notes.len())
        .map(|i| {
            let title = localized(("笔记", "Note"));
            let deps = if i == 0 { vec![] } else { vec![i] };
            json!({"task":format!("{title} #{}",i+1),"status":"todo","depends_on":deps})
        })
        .collect();
    let update: Update = serde_json::from_value(
        json!({"status":"active","evidence":"notes selected","tasks":tasks}),
    )?;
    update.merge(&Default::default(), 0)
}

#[test]
fn notes_chain_holds_until_predecessor_finishes() -> Result<()> {
    use i_protocol::goal_tools::Update;
    let initial = notes_checklist("plan\n[\"a\",\"b\"]")?;
    assert_eq!(initial.ready_ids(), [1]);
    let change = |id: usize, status: &str| -> Result<_> {
        let update: Update = serde_json::from_value(
            json!({"status":"active","evidence":"mock","tasks":[{"id":id,"task":"refined","status":status,"note":"mock"}]}),
        )?;
        update.merge(&initial, 0)
    };
    assert!(change(2, "done").is_err());
    assert!(change(1, "blocked")?.ready_ids().is_empty());
    assert_eq!(change(1, "done")?.ready_ids(), [2]);
    for invalid in ["plan", "p\n[]", "p\n[123]", "p\n[\" \"]"] {
        assert!(notes_checklist(invalid).is_err());
    }
    Ok(())
}

pub(super) fn command(
    store: &Path,
    session: &Path,
    workspace: &Path,
    request: Request<'_>,
    busy: bool,
) -> Result<(String, Option<Task>)> {
    command_with_inbox(store, session, workspace, request, busy, None)
}

pub(super) fn command_with_inbox(
    store: &Path,
    session: &Path,
    workspace: &Path,
    request: Request<'_>,
    busy: bool,
    active_inbox: Option<&Path>,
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
    if let Request::Command(arg) = &request {
        let (op, rest) = arg.split_once(' ').unwrap_or((arg, ""));
        if op == "archive" {
            let goal = saved.as_ref().context("missing goal")?;
            if matches!(rest, "backup" | "restore") {
                ensure!(
                    !busy,
                    "finish the current turn before copying archive pages"
                );
                let result = mirror_goal(&path, goal, rest == "restore")?;
                return Ok((result.to_string(), None));
            }
            return Ok((
                serde_json::to_string_pretty(&i_services::goal::archive::page(
                    &path,
                    &goal.checklist,
                    rest,
                )?)?,
                None,
            ));
        }
        if op == "evidence"
            && let Some(query) = rest.strip_prefix("list ")
        {
            let (entry, after) = query.split_once(' ').unwrap_or((query, "0"));
            let page = documents::evidence_page(
                &path,
                saved.as_ref().context("missing goal")?,
                entry.parse()?,
                after.parse()?,
            )?;
            return Ok((serde_json::to_string_pretty(&page)?, None));
        }
        if op == "plan" && (rest == "split" || rest.starts_with("split ")) {
            ensure!(
                !busy,
                "finish the current turn before splitting requirements"
            );
            let mut goal = saved.context("missing goal")?;
            let mut fields = rest.split_whitespace().skip(1).peekable();
            if fields.next_if_eq(&"next").is_some() {
                let (rank, cursor) = if fields.peek().is_none() {
                    (0, 0)
                } else {
                    let (priority, after) = plan_cursor(&mut fields)?;
                    (priority.context("expected p0 through p3")?, after)
                };
                ensure!(
                    rank <= 3 && cursor >= 0 && fields.next().is_none(),
                    "preview only: /goal plan split next [p0|p1|p2|p3 AFTER]"
                );
                sync_constraints(&mut goal, session, workspace)?;
                let page = next_split(&path, &mut goal, rank, cursor)?;
                return Ok((serde_json::to_string(&page)?, None));
            }
            let seek = fields.next_if_eq(&"seek").is_some();
            let (priority, after) = plan_cursor(&mut fields)?;
            let confirmation = fields.next();
            ensure!(
                fields.next().is_none(),
                "usage: /goal plan split [p0|p1|p2|p3] AFTER [CONFIRM] or /goal plan split seek [PRIORITY] [AFTER]"
            );
            sync_constraints(&mut goal, session, workspace)?;
            if seek {
                ensure!(
                    confirmation.is_none(),
                    "seek is preview only; confirm with /goal plan split at split_after"
                );
                let page = documents::seek_plan(&path, &mut goal, after, priority)?;
                return Ok((serde_json::to_string(&page)?, None));
            }
            let result = documents::split_plan(&path, &mut goal, after, priority, confirmation)?;
            if confirmation.is_some() {
                save(&path, &goal)?;
            }
            return Ok((serde_json::to_string(&result)?, None));
        }
        if matches!(op, "evidence" | "plan") {
            ensure!(
                !busy,
                "finish the current turn before recording review evidence"
            );
            let goal = saved.as_ref().context("missing goal")?;
            if op == "evidence" && (rest == "host" || rest.starts_with("host ")) {
                return Ok((
                    observed(&path, session, workspace, goal, rest[4..].trim())?,
                    None,
                ));
            }
            if op == "plan" {
                return Ok((documents::plan(&path, goal, rest)?, None));
            }
            return Ok((documents::record(&path, goal, rest)?, None));
        }
        if op == "review" && rest.split_whitespace().next() == Some("instructions") {
            let goal = saved.as_ref().context("missing goal")?;
            let mut fields = rest.split_whitespace().skip(1);
            let after = fields.next().unwrap_or("0").parse()?;
            ensure!(
                fields.next().is_none(),
                "usage: /goal review instructions [AFTER]"
            );
            return Ok((
                serde_json::to_string_pretty(&goal.instruction_page(after, usize::MAX)?)?,
                None,
            ));
        }
        if matches!(op, "review" | "tasks" | "progress")
            && let Some(goal) = saved.as_ref()
            && documents::current(&path, goal)?.is_some()
        {
            let mut fields = rest.split_whitespace();
            let (priority, after) = plan_cursor(&mut fields)?;
            ensure!(
                fields.next().is_none(),
                "usage: /goal {op} [p0|p1|p2|p3] [AFTER]"
            );
            let mut page = documents::review_page(&path, goal, after, priority)?;
            // Requirement IDs are independent of execution IDs. Never infer links
            // or acceptance from matching numbers or a completed milestone.
            if op != "review" {
                let mut execution = json!({
                    "ready_task_ids": documents::ready_tasks(&path,goal,&goal.checklist)?,
                    "archived": goal.checklist.archived(),
                    "elapsed_ms": goal.elapsed_ms,
                    "unresolved_tests": pending_count(goal),
                    "observed_usage":goal.continuous.usage.observed(),
                    "budget": goal.budget.as_ref().map(|b| b.summary()),
                });
                let (done, total) = goal.checklist.counts().unwrap_or_default();
                execution["done"] = json!(done);
                execution["total"] = json!(total);
                if op == "tasks" {
                    execution["active"] = goal.checklist.active();
                }
                page["execution"] = execution;
            }
            return Ok((serde_json::to_string_pretty(&page)?, None));
        }
        if matches!(op, "requirements" | "history" | "append-doc") || (busy && op == "append") {
            let goal = saved.as_ref().context("missing goal")?;
            if matches!(op, "append-doc" | "append") {
                let result = documents::append(&path, goal, rest)?;
                if let Some(inbox) = active_inbox
                    && let Some((_, version)) = documents::current(&path, goal)?
                    && version > goal.document_version
                {
                    // A marker may wake an offline runner. Publish only after
                    // the requirement ledger has committed a newer version.
                    return Ok((
                        match steering::mark_goal_revision(inbox, goal.event_binding().0, version) {
                            Ok(()) => format!("{result} · replan at the next safe boundary"),
                            Err(error) => format!(
                                "{result} · saved but could not notify worker: {error:#}; interrupt and review /goal"
                            ),
                        },
                        None,
                    ));
                }
                return Ok((format!("{result} · queued for checkpoint or resume"), None));
            }
            let (flag, tail) = rest.trim().split_once(' ').unwrap_or((rest.trim(), ""));
            let readable = op == "requirements" && flag != "--json";
            let rest = if flag == "--json" { tail } else { rest };
            let cursor = if rest.is_empty() {
                0
            } else {
                rest.trim().parse()?
            };
            // Keep document IDs as cursors even when inline additions share page one.
            let items = if cursor == 0 {
                inline_appends(goal)?
            } else {
                Vec::new()
            };
            let mut page =
                documents::page_with_limit(&path, goal, cursor, op == "history", 10 - items.len())?;
            if !items.is_empty() {
                page["inline_appends"] = json!(items);
            }
            if readable {
                return Ok((requirement_list(&page)?, None));
            }
            return Ok((serde_json::to_string_pretty(&page)?, None));
        }
    }
    if matches!(
        request,
        Request::Command("" | "status" | "tasks" | "progress" | "review")
    ) {
        let label = saved.map_or_else(
            || GOAL.empty.clone(),
            |goal| {
                let state = if goal.done { "done" } else { "open" };
                let mut label = format!("Goal ({state}): {}", goal.objective);
                label.push_str(&format!(
                    "\nCheckpoint · turn {} · active v{} · {} inline constraints",
                    goal.turn(),
                    goal.document_version,
                    goal.constraints.len()
                ));
                if let Some(latest) = &goal.latest {
                    label.push_str(&format!("\n{}: {}", latest.status, latest.detail));
                }
                match documents::current(&path, &goal) {
                    Ok(Some((_, v))) => {
                        if v > goal.document_version {
                            label.push_str(&format!("\nv{v} awaiting replan"));
                        }
                        label.push_str(&format!(
                            "\n/goal requirements · v{v} (active v{}) · /goal plan chain|parallel|join FIRST LAST PRIORITY EARLIER_IDS_CSV_OR_0 · /goal plan graph FIRST LAST PRIORITY · /goal plan auto 0 1 · /goal plan require ID EARLIER_IDS_CSV · /goal plan upstream ID 0 · /goal plan downstream ID 0 · /goal plan dependencies 0 · /goal plan priority ID OLD NEW · /goal plan changes 0 · /goal plan split 0 · /goal plan split next",
                            goal.document_version
                        ));
                    }
                    Err(_) => label.push_str("\nGoal documents unreadable; inspect before resume"),
                    _ => {}
                }
                if goal.verification.is_some() {
                    let checked =
                        goal.done || (!busy && passed(&goal, session, workspace).unwrap_or(false));
                    label.push_str(if checked {
                        "\nHost verification: passed"
                    } else {
                        "\nHost verification: not yet passed"
                    });
                }
                label.push_str(&format!(
                    "\n{} {}",
                    crate::labels::UI.timing.goal,
                    elapsed_label(goal.elapsed_ms / 1000)
                ));
                if let Some(text) = goal
                    .continuous
                    .usage
                    .summary(crate::labels::UI.timing.goal.starts_with('目'))
                {
                    label.push_str(&format!("\n{text}"));
                }
                if !goal.continuous.pending_tests.is_empty() {
                    label.push_str(&format!(
                        "\nUnresolved test commands: {}",
                        pending_count(&goal)
                    ));
                }
                label.push_str(&goal.checklist.display());
                for (id, command) in &goal.continuous.task_tests {
                    label.push_str(&format!("\nTest #{id}: {command}"));
                }
                if goal.checklist.archived() > 0 {
                    label.push_str(&format!(
                        "\n{} archived · /goal archive [backup|restore]",
                        goal.checklist.archived()
                    ));
                }
                if goal.done {
                    for note in &goal.continuous.review {
                        label.push_str(&format!("\nReview: {note}"));
                    }
                }
                if !goal.constraints.is_empty() {
                    label.push_str(&format!("\n/goal review instructions 0 · {}",goal.constraints.len()));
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
                for entry in &goal.continuous.events {
                    label.push_str(&format!("\n{entry}"));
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
    if let Request::Command(arg) = &request
        && arg.split_whitespace().next() == Some("test-for")
    {
        let mut goal = saved.filter(|g| !g.done).context("no open goal")?;
        let (id, command) = arg["test-for".len()..]
            .trim()
            .split_once(' ')
            .context("usage: /goal test-for ID TEST_COMMAND")?;
        let id = id.parse::<usize>()?;
        let command = command.trim();
        ensure!(
            Work::test_binding(command).is_some(),
            "expected a single recognized test command (max 256 bytes)"
        );
        ensure!(
            goal.checklist
                .active()
                .as_array()
                .unwrap()
                .iter()
                .any(|row| row["id"] == id && row["status"] != "done"),
            "expected unfinished active task"
        );
        ensure!(
            !goal.continuous.task_tests.contains_key(&id) && goal.continuous.task_tests.len() < 48,
            "test already pinned or binding limit reached"
        );
        goal.continuous.task_tests.insert(id, command.into());
        save(&path, &goal)?;
        return Ok((
            format!("Test pinned for #{id}; not executed or authorized"),
            None,
        ));
    }
    let mut snapshot = None;
    if matches!(request, Request::Command("clear")) {
        state::atomic(&path, &Value::Null)?;
        return Ok((GOAL.cleared.clone(), None));
    }
    let resuming = matches!(request, Request::Command("resume"));
    let goal = match request {
        Request::Command(arg)
            if matches!(arg.split_whitespace().next(), Some("accept" | "reject")) =>
        {
            anyhow::bail!("no matching Share goal proposal");
        }
        Request::Command(arg) if arg == "append" || arg.starts_with("append ") => {
            let mut goal = saved.filter(|g| !g.done).context("no open goal")?;
            ensure!(goal.verification.is_none(), "cannot extend a checked goal");
            let text = arg[6..].trim();
            ensure!(!text.is_empty(), "usage: /goal append TEXT");
            let items = inline_appends(&goal)?;
            let local = documents::current(&path, &goal)?.is_none();
            if local && items.last() == Some(&text) {
                return Ok(("Already appended; no changes".into(), None));
            }
            if !local
                || items.len() >= INLINE_PAGE
                || goal.objective.len() + 4 + text.len() > 8192
                || documents::is_requirement_list(text)
            {
                let message = documents::append(&path, &goal, text)?;
                return Ok((format!("{message} · queued for resume"), None));
            };
            sync_constraints(&mut goal, session, workspace)?;
            if let Some(previous) = goal
                .continuous
                .last_inline_start
                .replace(goal.objective.len())
            {
                goal.continuous.prior_inline_starts.push(previous);
            }
            goal.objective.push_str("\n\n+ ");
            goal.objective.push_str(text);
            goal.continuous.review.clear();
            goal.continuous
                .log(goal.elapsed_ms, "append", "user extended objective");
            goal.latest = Some(Outcome::new(
                "paused",
                "objective extended; review new scope before resuming",
            ));
            save(&path, &goal)?;
            return Ok((GOAL.extended.clone(), None));
        }
        Request::Command(arg) if arg == "edit" || arg.starts_with("edit ") => {
            let mut goal = saved.filter(|g| !g.done).context("no open goal")?;
            ensure!(
                goal.verification.is_none() && goal.continuous.task_tests.is_empty(),
                "checked goal; review and clear before replacing its plan"
            );
            let text = arg["edit".len()..].trim();
            ensure!(
                !text.is_empty() && text.len() <= 8192,
                "usage: /goal edit TEXT (1..8192 bytes)"
            );
            sync_constraints(&mut goal, session, workspace)?;
            ensure!(
                documents::current(&path, &goal)?.is_none(),
                "document-backed goal; use /goal append"
            );
            goal.continuous.prior_inline_starts.clear();
            goal.continuous.last_inline_start = None;
            goal.objective = text.into();
            goal.continuous.review.clear();
            goal.checklist = Default::default();
            goal.progress = Progress::default();
            goal.latest = Some(Outcome::new(
                "paused",
                "objective edited; review before resuming",
            ));
            save(&path, &goal)?;
            return Ok((GOAL.updated.clone(), None));
        }
        Request::Command("resume") => {
            let mut goal = saved.filter(|g| !g.done).context("no open goal")?;
            let index = i_session::session_log::Checkpoint::open(session, workspace)?;
            ensure!(
                !index.interrupted,
                "review interrupted work with /recover first"
            );
            recover_constraints(Some(&path), &mut goal, &index)?;
            i_services::goal::archive::verify(&path, &goal.checklist, false)?;
            documents::activate(&path, &mut goal)?;
            if let Some(limits) = &goal.budget {
                limits.check()?;
            }
            if let Some(plan) = &mut goal.verification {
                snapshot = Some(checked_plan(workspace, plan)?);
                plan.attempt = uuid::Uuid::new_v4().to_string();
            }
            // A manual resume is not a new objective: retain committed work fingerprints.
            goal.latest = None;
            goal.continuous
                .log(goal.elapsed_ms, "resume", "user resumed");
            save(&path, &goal)?;
            goal
        }
        Request::Command("pause") => return Ok((GOAL.inactive.clone(), None)),
        create => {
            ensure!(
                !saved.is_some_and(|g| !g.done),
                "open goal exists; use /goal resume or clear"
            );
            let paused = matches!(create, Request::Command(arg) if arg == "--paused" || arg.starts_with("--paused "));
            let recent;
            let mut literal = true;
            let mut constraints = Vec::new();
            let (budget, text) = match create {
                Request::Command(text) => {
                    let text = if paused {
                        text["--paused".len()..].trim()
                    } else {
                        text
                    };
                    ensure!(!text.is_empty(), "usage: /goal --paused TEXT");
                    let (budget, text) = i_services::goal_budget::Limits::parse(text)?;
                    (budget, text)
                }
                Request::Promote("") => {
                    (recent, literal) = recent_task(session, workspace, &mut constraints)?;
                    (None, recent.as_str())
                }
                Request::Promote(text) => (None, text),
                Request::Adopt(task, _) => (None, active_task(task)?),
                #[cfg(unix)]
                Request::Confirmed(..) => anyhow::bail!("unresolved goal proposal"),
            };
            let mut verification = None;
            let text = if !matches!(create, Request::Command(_)) {
                text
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
                objective.trim()
            } else {
                ensure!(text != "verify", "usage: /goal verify PLAN TEXT");
                ensure!(
                    !matches!(
                        text.split_whitespace().next(),
                        Some("auto" | "done" | "resume" | "draft")
                    ),
                    "use /goal to manage the current goal"
                );
                text
            };
            let (text, checklist) = match text.strip_prefix("--notes ") {
                Some(body) if paused => (body, notes_checklist(body)?),
                _ => (text, Default::default()),
            };
            let use_document = text.len() > 8192
                || (literal
                    && checklist.high() == 0
                    && documents::is_requirement_list(text.trim()));
            if use_document {
                documents::check(text)?;
            }
            let mut goal = Goal {
                instance_id: Some(uuid::Uuid::new_v4()),
                budget,
                verification,
                objective: if use_document {
                    "The complete original objective is in goal document v1. Read all pages with get_goal review_after=0 and follow next before acting.".into()
                } else {
                    text.into()
                },
                documents: None,
                document_version: 0,
                done: false,
                continuous: Default::default(),
                elapsed_ms: 0,
                checklist,
                progress: Progress::default(),
                latest: paused.then(|| {
                    Outcome::new("paused", "saved without starting; /goal resume to start")
                }),
                constraints,
            };
            // /resume indexes checkpoints, not sidecars. Publish a new session
            // before dispatch, even if the worker never gets to its first save.
            let created = !adopting && ensure_checkpoint(session, workspace)?;
            ensure!(
                session.try_exists()?,
                "waiting for initial checkpoint; retry after startup"
            );
            if use_document {
                documents::initialize(&path, &mut goal, text)?;
            }
            save(&path, &goal)?;
            if let Request::Adopt(_, cancel) = create {
                if let Err(e) = state::atomic(
                    &cancel.with_extension("goal"),
                    &json!(adoption_notice(&goal)),
                ) {
                    return Ok((GOAL.adopt_failed.replace("{error}", &e.to_string()), None));
                }
                return Ok((GOAL.adopted.clone(), None));
            }
            if created {
                let _ = console_sessions::remember_goal_title(store, session, text);
            }
            if paused {
                return Ok((GOAL.saved.clone(), None));
            }
            goal
        }
    };
    let prompt = goal.prompt();
    let label = if resuming {
        GOAL.resumed.clone()
    } else {
        GOAL.running.clone()
    };
    let mut task = Task::from(prompt);
    task.goal_tools = true;
    task.goal_budget = goal.budget.as_ref().map(|b| b.id);
    task.verification = snapshot;
    Ok((label, Some(task)))
}

// One shared scan budget across priority levels. Keep split_after bound
// to the actual preview; continue_with is only for an exhausted scan.
fn next_split(path: &Path, goal: &mut Goal, mut rank: u8, mut cursor: i64) -> Result<Value> {
    let mut scanned = 0;
    loop {
        let mut page = documents::split_plan(path, goal, cursor, Some(rank), None)?;
        scanned += 1;
        page["scanned_pages"] = json!(scanned);
        page["split_after"] = json!(cursor);
        if page.get("confirm").is_some() || page.get("deferred").is_some() {
            return Ok(page);
        }
        if let Some(next) = page["next"].as_i64() {
            cursor = next;
        } else if rank < 3 {
            rank += 1;
            cursor = 0;
        } else {
            return Ok(page);
        }
        if scanned == 8 {
            page["continue_with"] = json!(format!("/goal plan split next p{rank} {cursor}"));
            return Ok(page);
        }
    }
}

fn plan_cursor<'a>(fields: &mut impl Iterator<Item = &'a str>) -> Result<(Option<u8>, i64)> {
    let first = fields.next().unwrap_or("0");
    if let Some(value) = first.strip_prefix('p') {
        Ok((Some(value.parse()?), fields.next().unwrap_or("0").parse()?))
    } else {
        Ok((None, first.parse()?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use i_session::{session_lock::SessionLock, session_log};

    fn next(
        store: &Path,
        session: &Path,
        workspace: &Path,
        can_continue: bool,
        elapsed: Duration,
        resources: Option<statusline::Resources>,
    ) -> Result<Option<Task>> {
        finish(
            store,
            session,
            workspace,
            End::Completed { can_continue },
            elapsed,
            resources,
            None,
        )
    }

    fn write_turn(session: &Path, root: &Path, rows: &[Value]) -> Result<()> {
        let lock = SessionLock::acquire(session)?;
        session_log::Writer::open(lock.path(), root)?.commit(rows, &Value::Null)?;
        Ok(())
    }

    #[test]
    fn goal_localized_actions_keep_checkpoint_reasons_and_budget() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dunce::canonicalize(dir.path())?;
        let session = new_session(&root)?;
        let run = |arg| command(&root, &session, &root, Request::Command(arg), false);
        assert_eq!(run("status")?.0, GOAL.empty);
        assert_eq!(run("pause")?.0, GOAL.inactive);
        let (message, task) = run("--paused budget 2 - - inspect")?;
        assert_eq!(message, GOAL.saved);
        assert!(task.is_none());
        let goal = saved(&root, &session)?.unwrap();
        assert_eq!(
            goal.latest.unwrap().detail,
            "saved without starting; /goal resume to start"
        );
        assert_eq!(run("edit inspect docs")?.0, GOAL.updated);
        assert_eq!(run("append check links")?.0, GOAL.extended);
        let (message, task) = run("resume")?;
        assert_eq!(message, GOAL.resumed);
        let task = task.unwrap();
        assert_eq!(task.goal_budget, Some(goal.budget.unwrap().id));
        assert!(task.text.contains("inspect docs\n\n+ check links"));
        assert!(saved(&root, &session)?.unwrap().latest.is_none());
        assert_eq!(run("clear")?.0, GOAL.cleared);
        assert!(saved(&root, &session)?.is_none());
        Ok(())
    }

    fn stale_completion(prompt: &str) -> Vec<Value> {
        let update = json!({"status":"complete","evidence":"inspected","review":["checked"],
            "tasks":[{"task":"read","status":"done","note":"ok"}]});
        vec![
            json!({"role":"user","content":prompt}),
            json!({"role":"assistant","tool_calls":[{"id":"a","function":{"name":"read","arguments":"{}"}}]}),
            json!({"role":"tool","tool_call_id":"a","content":"read ok"}),
            json!({"role":"assistant","tool_calls":[{"id":"u","function":{"name":"update_goal","arguments":update.to_string()}}]}),
            json!({"role":"tool","tool_call_id":"u","content":i_services::goal::STAGED}),
            json!({"role":"assistant","content":"done"}),
        ]
    }

    #[cfg(unix)]
    #[test]
    fn goal_handoff_rechecks_history_and_budget_without_advancing_the_turn() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dunce::canonicalize(dir.path())?;
        for objective in ["inspect", "budget 2 1000 - inspect"] {
            let session = new_session(&root)?;
            let hand_over = || handoff(&root, &session, &root);
            assert!(shared_status(&root, &session)?.is_none());
            let first = command(&root, &session, &root, Request::Command(objective), false)?
                .1
                .unwrap();
            assert!(hand_over().is_err());
            let mut rows = stale_completion(&first.text);
            let progress = json!({
                "status":"active","evidence":"inspected",
                "tasks":[{"task":"read","status":"done","note":"ok"},{"task":"test","status":"todo"}]
            });
            rows[3]["tool_calls"][0]["function"]["arguments"] = json!(progress.to_string());
            write_turn(&session, &root, &rows)?;
            let next = next(&root, &session, &root, true, Duration::ZERO, None)?.unwrap();
            let path = console_sessions::metadata_path(&root, &session, "goals")?;
            let original = fs::read(&path)?;
            let (token, task) = hand_over()?;
            assert_eq!(token, hand_over()?.0);
            assert_eq!(task.text, next.text);
            assert!(task.goal_tools);
            assert_eq!(task.goal_budget, first.goal_budget);
            #[cfg(target_os = "macos")]
            {
                assert!(after_login(&root, &session, &first.text).is_err());
                assert_eq!(
                    after_login(&root, &session, &next.text)?.goal_budget,
                    first.goal_budget
                );
            }
            write_turn(&session, &root, &rows[..5])?;
            assert!(hand_over().is_err());
            rows[5]["content"] = json!("A different result");
            write_turn(&session, &root, &rows)?;
            assert_ne!(token, hand_over()?.0);
            assert_eq!(fs::read(&path)?, original);
            if let Some(id) = first.goal_budget {
                i_services::goal_budget::Meter::open(&session, &id.to_string())?.reserve()?;
                let reserved = fs::read(&path)?;
                assert!(
                    hand_over()
                        .err()
                        .unwrap()
                        .to_string()
                        .contains("usage uncertain")
                );
                #[cfg(target_os = "macos")]
                assert!(after_login(&root, &session, &next.text).is_err());
                assert!(
                    command(&root, &session, &root, Request::Command("resume"), false).is_err()
                );
                assert_eq!(fs::read(&path)?, reserved);
            } else {
                let lock = SessionLock::acquire(&session)?;
                session_log::Writer::open(lock.path(), &root)?
                    .begin(&json!({"calls":[{"id":"a","status":"pending"}]}))?;
                assert!(hand_over().is_err());
                assert_eq!(fs::read(&path)?, original);
            }
        }
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn goal_confirmation_rejects_unproposed_actions_and_reused_revisions() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dunce::canonicalize(dir.path())?;
        let session = new_session(&root)?;
        let run = |arg| command(&root, &session, &root, arg, false);
        run(Request::Command("--paused budget 2 - - inspect"))?;
        let before = shared_status(&root, &session)?.unwrap();
        for action in ["clear", "append x", "accept", "reject", "edit"] {
            assert!(run(Request::Confirmed(action, &before.revision)).is_err());
        }
        assert!(run(Request::Command("accept")).is_err());
        assert_eq!(
            shared_status(&root, &session)?.unwrap().revision,
            before.revision
        );
        assert!(
            run(Request::Confirmed("edit check locally", &before.revision))?
                .1
                .is_none()
        );
        let changed = shared_status(&root, &session)?.unwrap();
        assert_ne!(changed.revision, before.revision);
        assert_eq!(changed.budget, before.budget);
        assert!(run(Request::Confirmed("resume", &before.revision)).is_err());
        let task = run(Request::Confirmed("resume", &changed.revision))?
            .1
            .unwrap();
        assert!(task.text.starts_with("Session goal: check locally\n"));
        assert!(run(Request::Confirmed("resume", &changed.revision)).is_err());
        assert_eq!(
            shared_status(&root, &session)?.unwrap().budget,
            before.budget
        );
        Ok(())
    }

    #[test]
    fn goal_host_status_binds_the_last_real_prompt_and_current_plan() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dunce::canonicalize(dir.path())?;
        let session = new_session(&root)?;
        let path = root.join("check.json");
        let run = |arg, busy| command(&root, &session, &root, Request::Command(arg), busy);
        let start = "verify check.json inspect";
        for invalid in [json!([]), json!([{"kind":"unknown"}])] {
            fs::write(&path, json!({"checks":invalid}).to_string())?;
            assert!(run(start, false).is_err());
            assert!(saved(&root, &session)?.is_none());
        }
        let plan = br#"{"checks":[{"kind":"file_exists","path":"out"}]}"#;
        fs::write(&path, plan)?;
        let task = run(start, false)?.1.unwrap();
        let checked = |busy| -> Result<bool> {
            Ok(run("status", busy)?.0.contains("Host verification: passed"))
        };
        assert!(!checked(false)?);
        let mut rows = [
            json!({"role":"user","content":task.text}),
            json!({"role":"assistant","content":"proposal"}),
            json!({"role":"user","content":"host","_i_verification":true}),
            json!({"role":"user","content":"picture","_i_tool_images":true}),
            json!({"role":"assistant","content":"checked","_i_verification_status":"passed"}),
        ];
        for (range, expected) in [(0..1, false), (0..2, false), (1..5, false), (0..5, true)] {
            write_turn(&session, &root, &rows[range])?;
            assert_eq!(checked(false)?, expected);
        }
        assert!(!checked(true)?);
        fs::write(&path, [plan.as_slice(), b"\n"].concat())?;
        assert!(!checked(false)?);
        fs::write(&path, plan)?;
        rows[0]["content"] = json!("different request");
        write_turn(&session, &root, &rows)?;
        assert!(!checked(false)?);
        assert!(is_open(&root, &session));
        let mut rows = stale_completion(&task.text);
        rows[5]["_i_verification_status"] = json!("passed");
        write_turn(&session, &root, &rows)?;
        assert!(next(&root, &session, &root, true, Duration::ZERO, None)?.is_none());
        let goal = saved(&root, &session)?.unwrap();
        assert!(goal.done);
        assert!(checked(true)?);
        assert!(run("status", false)?.0.contains("Review: checked"));
        let notice = stop_notice(&goal);
        assert!(notice.contains("(1/1)"));
        assert!(notice.contains(&GOAL.passed));
        #[cfg(unix)]
        assert!(handoff(&root, &session, &root).is_err());
        assert!(run("resume", false).is_err());
        Ok(())
    }

    #[test]
    fn goal_adoption_records_local_steering_but_rejects_an_ordinary_workers_vote() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dunce::canonicalize(dir.path())?;
        for blocked in [false, true] {
            let session = new_session(&root)?;
            let task = Task::from("inspect project".to_owned());
            let cancel = session.with_extension("cancel");
            let notice = cancel.with_extension("goal");
            ensure_checkpoint(&session, &root)?;
            if blocked {
                fs::create_dir(&notice)?;
            }
            let (message, dispatch) =
                command(&root, &session, &root, Request::Adopt(&task, &cancel), true)?;
            assert!(dispatch.is_none());
            let goal = saved(&root, &session)?.unwrap();
            assert_eq!(goal.objective, task.text);
            assert!(!goal.done);
            if blocked {
                assert!(message.contains("/goal resume"));
                assert!(!message.contains("{error}"));
                assert!(notice.is_dir());
                assert_eq!(goal.turn(), 1);
                continue;
            }
            assert_eq!(message, GOAL.adopted);
            let text: String = serde_json::from_slice(&fs::read(notice)?)?;
            assert_eq!(text, adoption_notice(&goal));
            let mut rows = stale_completion(&text);
            rows.insert(1, json!({"role":"user","content":"read only","_i_local_input":true,"_steering_id":"local"}));
            write_turn(&session, &root, &rows)?;
            assert!(next(&root, &session, &root, true, Duration::ZERO, None)?.is_none());
            let saved = saved(&root, &session)?.unwrap();
            assert!(!saved.done);
            assert_eq!(saved.constraints, ["read only"]);
            assert_eq!(saved.turn(), 1);
            assert!(saved.progress.evidence.is_empty());
            assert_eq!(
                saved.latest.unwrap().detail,
                "saved during an ordinary task"
            );
        }
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn goal_menu_exposes_only_actions_allowed_by_the_current_state() -> Result<()> {
        crate::console::flow_tests::isolated(
            None,
            || {
                let mut ui = Ui::new(statusline::ScreenMode::Fullscreen)?;
                let root = env::current_dir()?;
                let session = new_session(&root)?;
                let run = |arg| command(&root, &session, &root, Request::Command(arg), false);
                run("--paused budget 3 - - --notes review\n[\"a\",\"b\"]")?;
                let mut goal = saved(&root, &session)?.unwrap();
                goal.continuous.usage.add(&json!({"requests":1}));
                ui.apply_draft("unsent text")?;
                let mut show = |current, running, busy, draft| -> Result<()> {
                    eprintln!("BEGIN_MENU");
                    menu(&mut ui, current, running, busy, draft)?;
                    eprintln!("END_MENU");
                    assert!(
                        ui.picker_kind()
                            == (!busy || current.is_some()).then_some(PickerKind::Goal)
                    );
                    ui.close_picker()?;
                    assert_eq!(ui.draft_text(), "unsent text");
                    Ok(())
                };
                show(None, false, true, None)?;
                show(None, false, false, None)?;
                show(Some(&goal), true, true, None)?;
                show(Some(&goal), false, true, None)?;
                show(Some(&goal), false, false, Some("amendment"))?;
                let mut checked = saved(&root, &session)?.unwrap();
                checked.verification = Some(Plan {
                    file: "plan".into(),
                    digest: "digest".into(),
                    attempt: "attempt".into(),
                });
                show(Some(&checked), false, false, Some("not eligible"))?;
                let mut completed = saved(&root, &session)?.unwrap();
                completed.done = true;
                show(Some(&completed), false, false, Some("next objective"))?;
                assert!(!saved(&root, &session)?.unwrap().done);
                Ok(())
            },
            |output| {
                let frames: Vec<_> = output
                    .split("BEGIN_MENU")
                    .skip(1)
                    .map(|s| s.split_once("END_MENU").unwrap().0)
                    .collect();
                assert_eq!(frames.len(), 7);
                assert!(frames[0].contains("finish the active task first"));
                assert!(frames[1].contains("New goal"));
                assert!(frames[2].contains("/goal pause"));
                assert!(frames[2].contains("requests 0/3"));
                assert!(frames[3].contains("/goal requirements"));
                for frame in &frames[2..4] {
                    assert!(!frame.contains("/goal clear"));
                    assert!(!frame.contains("/goal resume"));
                }
                assert!(frames[4].contains("Edit amendment draft"));
                assert!(frames[5].contains("/goal resume"));
                assert!(!frames[5].contains("/goal append"));
                assert!(!frames[5].contains("not eligible"));
                assert!(frames[6].contains("Start draft"));
                assert!(!frames[6].contains("/goal resume"));
            },
        )
    }

    #[test]
    fn goal_stop_notice_distinguishes_incomplete_billing_from_a_safe_review() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dunce::canonicalize(dir.path())?;
        let session = new_session(&root)?;
        let (message, _) = command(&root, &session, &root, Request::Command("inspect"), false)?;
        assert_eq!(message, GOAL.running);
        for reason in [INVALID_RESPONSE, UNKNOWN_SUBMISSION] {
            pause(&root, &session, &root, reason, Duration::ZERO, None)?;
            let goal = saved(&root, &session)?.unwrap();
            let notice = stop_notice(&goal);
            assert_eq!(notice, GOAL.review_pause);
            assert!(notice.contains("/goal resume"));
            assert!(!notice.contains(reason));
            assert_eq!(goal.latest.unwrap().detail, reason);
        }
        let mut goal = saved(&root, &session)?.unwrap();
        for (detail, label) in [
            ("paused", GOAL.paused_reason.as_str()),
            ("task failed; review /recover before resuming", &GOAL.failed),
            (
                "unanswered user question; review before resuming",
                &GOAL.unanswered,
            ),
            ("queued work or exit", &GOAL.queued),
            (
                "missing committed update_goal; inspect the last turn",
                &GOAL.missing_update,
            ),
            ("custom detail", "custom detail"),
        ] {
            goal.latest = Some(Outcome::new("paused", detail));
            assert_eq!(stop_notice(&goal), GOAL.stopped.replace("{reason}", label));
        }
        goal.done = true;
        goal.continuous.review = vec![format!("read\n\u{202e}only{}hidden", "x".repeat(120))];
        let notice = stop_notice(&goal);
        assert!(notice.contains(&GOAL.complete));
        assert!(notice.contains(&GOAL.unchecked));
        assert!(notice.contains(&GOAL.review));
        assert!(notice.contains("/goal status"));
        assert!(notice.contains("readonly"));
        assert!(!notice.contains("hidden"));
        assert!(notice.ends_with('…'));
        Ok(())
    }

    #[test]
    fn goal_revision_notice_only_follows_an_unapplied_durable_append() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dunce::canonicalize(dir.path())?;
        let session = new_session(&root)?;
        let inbox = session.with_extension("inbox");
        command(&root, &session, &root, Request::Command("inspect"), false)?;
        let live = |arg| {
            command_with_inbox(
                &root,
                &session,
                &root,
                Request::Command(arg),
                true,
                Some(&inbox),
            )
        };
        assert!(live("append-doc").is_err());
        assert!(!steering::revision_pending(&inbox)?);
        assert!(
            live("append-doc more")?
                .0
                .contains("saved but could not notify")
        );
        let task = command(&root, &session, &root, Request::Command("resume"), false)?
            .1
            .unwrap();
        assert!(task.text.contains("through v1"));
        steering::start_turn(&inbox, false)?;
        assert!(live("append-doc more")?.0.contains("Already appended"));
        assert!(!steering::revision_pending(&inbox)?);
        live("append new")?;
        assert!(steering::revision_pending(&inbox)?);
        let report = live("status")?.0;
        assert!(
            report.contains("Checkpoint · turn 1 · active v1"),
            "{report}"
        );
        assert!(report.contains("v2 awaiting replan"), "{report}");
        assert!(steering::pending(&inbox)?.is_empty());
        assert_eq!(saved(&root, &session)?.unwrap().prompt(), task.text);
        Ok(())
    }

    #[test]
    fn goal_revision_handoff_needs_a_new_document_and_safe_boundary() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dunce::canonicalize(dir.path())?;
        for case in [
            "offline",
            "staged",
            "skipped",
            "queued",
            "denied",
            "failed_test",
            "shared",
            "stale",
            "missing",
            "limit",
            "unmarked",
            "interrupted",
        ] {
            let session = new_session(&root)?;
            let inbox = session.with_extension("inbox");
            let run = |arg, busy| command(&root, &session, &root, Request::Command(arg), busy);
            let first = run("budget 1 - - inspect", false)?.1.unwrap();
            steering::start_turn(&inbox, false)?;
            let mut rows = stale_completion(if case == "stale" {
                "another task"
            } else {
                &first.text
            });
            rows.truncate(match case {
                "offline" => 1,
                "staged" => 5,
                _ => 3,
            });
            if case == "denied" {
                rows[2]["content"] = json!("ERROR: denied");
            } else if case == "skipped" {
                rows[2]["content"] = json!("SKIPPED: new direction");
                rows[2]["_i_tool_outcome"] = json!("superseded_by_user");
            } else if case == "failed_test" {
                rows[1]["tool_calls"][0]["function"] =
                    json!({"name":"shell","arguments":{"command":"cargo test"}});
                rows[2]["content"] =
                    json!("status: exit status: 1; timed_out: false; cancelled: false;\nerror");
            } else if case == "shared" {
                steering::enqueue(&inbox, "shared")?;
            } else if case == "limit" {
                i_services::goal_budget::Meter::open(
                    &session,
                    &first.goal_budget.unwrap().to_string(),
                )?
                .reserve()?;
            }
            write_turn(&session, &root, &rows)?;
            if case == "interrupted" {
                let lock = SessionLock::acquire(&session)?;
                session_log::Writer::open(lock.path(), &root)?
                    .begin(&json!({"calls":[{"id":"a","status":"pending"}]}))?;
            }
            if case == "missing" {
                steering::mark_revision(&inbox)?;
            } else if case == "unmarked" {
                run("append inspect only", true)?;
                run("append-doc second requirement", true)?;
            } else {
                for arg in ["append inspect only", "append-doc second requirement"] {
                    let (_, task) = command_with_inbox(
                        &root,
                        &session,
                        &root,
                        Request::Command(arg),
                        true,
                        Some(&inbox),
                    )?;
                    assert!(task.is_none());
                    assert!(steering::revision_pending(&inbox)?);
                }
            }
            if case != "skipped" {
                steering::enqueue_local(&inbox, "late input")?;
            }
            let end = End::Revised {
                can_continue: case != "queued",
            };
            let result = finish(
                &root,
                &session,
                &root,
                end,
                Duration::ZERO,
                None,
                Some(&inbox),
            );
            let g = saved(&root, &session)?.unwrap();
            assert!(!g.done && g.continuous.review.is_empty());
            assert_eq!(g.budget.as_ref().map(|b| b.id), first.goal_budget);
            let log = session_log::Checkpoint::open(&session, &root)?;
            assert_eq!(log.len(), rows.len());
            if case == "stale" {
                assert!(result?.is_none() && steering::has_pending(&inbox)?);
                assert_eq!(g.document_version, 0);
                continue;
            }
            if case == "skipped" {
                assert!(g.constraints.is_empty() && g.progress.evidence.is_empty());
            } else {
                assert_eq!(g.constraints, ["late input"]);
            }
            assert_eq!(g.document_version, if case == "missing" { 0 } else { 2 });
            if case == "limit" {
                assert!(result.is_err());
                assert_eq!(g.latest.unwrap().status, "limited");
                continue;
            }
            let task = result?;
            if matches!(case, "offline" | "staged" | "skipped") {
                let task = task.unwrap();
                assert!(task.goal_tools && task.text.contains("through v2"));
                assert_eq!(task.text, g.prompt());
                assert_eq!(task.goal_budget, first.goal_budget);
                if case == "staged" {
                    assert_eq!(g.checklist.counts(), Some((1, 1)));
                    assert_eq!(g.progress.evidence, ["inspected"]);
                }
            } else {
                assert!(task.is_none(), "continued after {case}");
                assert_eq!(
                    g.continuous.pending_tests.len(),
                    usize::from(case == "failed_test")
                );
            }
        }
        Ok(())
    }

    #[test]
    fn goal_async_answer_supersedes_only_the_previous_versions_update() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dunce::canonicalize(dir.path())?;
        for answer in [false, true] {
            let session = new_session(&root)?;
            let task = command(&root, &session, &root, Request::Command("inspect"), false)?
                .1
                .unwrap();
            let mut rows = stale_completion(&task.text);
            rows.pop();
            if answer {
                let inbox = session.with_extension("inbox");
                let key = uuid::Uuid::new_v4();
                let event = json!({"question_id":key.simple().to_string(),"type":"question_answered","text":"read only"});
                steering::answer(&inbox, key, &event, true)?;
                let staged = steering::handle("before_turn", json!({"messages":rows}), &inbox)?;
                steering::handle("after_save", staged.clone(), &inbox)?;
                rows = staged["messages"].as_array().unwrap().clone();
            }
            let update = json!({"status":"active","evidence":"inspected after reply","tasks":[{"task":"check","status":"todo"}]});
            rows.extend([
                json!({"role":"assistant","tool_calls":[{"id":"u2","function":{"name":"update_goal","arguments":update.to_string()}}]}),
                json!({"role":"tool","tool_call_id":"u2","content":i_services::goal::STAGED}),
                json!({"role":"assistant","content":"new plan"}),
            ]);
            write_turn(&session, &root, &rows)?;
            let result = next(&root, &session, &root, true, Duration::ZERO, None);
            let g = saved(&root, &session)?.unwrap();
            assert!(!g.done && g.continuous.review.is_empty());
            if answer {
                assert!(result?.unwrap().text.contains("read only"));
                assert_eq!(g.progress.evidence, ["inspected after reply"]);
            } else {
                assert!(result.is_err() && g.progress.evidence.is_empty());
            }
        }
        Ok(())
    }

    #[test]
    fn late_steering_stays_with_its_goal_until_durable_and_safe_to_resume() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dunce::canonicalize(dir.path())?;
        for case in [
            "success",
            "queued",
            "offline",
            "shared",
            "stale",
            "oversize",
            "without_update",
        ] {
            let session = new_session(&root)?;
            let inbox = session.with_extension("inbox");
            let run = |arg| command(&root, &session, &root, Request::Command(arg), false);
            let task = run("budget 3 12000 - inspect")?.1.unwrap();
            let (id, _) = steering::enqueue_local(&inbox, "committed")?;
            let mut rows = stale_completion(if case == "stale" { "other" } else { &task.text });
            rows.insert(3, json!({"role":"user","content":"committed","_steering_id":id,"_i_local_input":true}));
            if case == "without_update" {
                rows.drain(4..6);
            }
            write_turn(&session, &root, &rows)?;
            if case == "shared" {
                steering::enqueue(&inbox, "guest text")?;
            }
            steering::enqueue_local(&inbox, "late one")?;
            steering::enqueue_local(&inbox, "late two")?;
            if case == "oversize" {
                steering::enqueue_local(&inbox, &"x".repeat(16384))?;
            }
            let before = steering::pending(&inbox)?;
            let end = if case == "offline" {
                End::Paused(UNKNOWN_SUBMISSION)
            } else {
                End::Completed {
                    can_continue: case != "queued",
                }
            };
            let task = finish(
                &root,
                &session,
                &root,
                end,
                Duration::ZERO,
                None,
                Some(&inbox),
            );
            let g = saved(&root, &session)?.unwrap();
            assert!(!g.done);
            if matches!(case, "stale" | "oversize") {
                assert!(g.constraints.is_empty());
                assert_eq!(before, steering::pending(&inbox)?);
                assert_eq!(task.is_err(), case == "oversize");
                continue;
            }
            assert_eq!(g.constraints, ["committed", "late one", "late two"]);
            let task = task?;
            if case == "shared" {
                assert!(task.is_none());
                assert_eq!(steering::pending(&inbox)?, [before[1].clone()]);
                assert_eq!(g.latest.unwrap().status, "blocked");
                continue;
            }
            assert!(!steering::has_pending(&inbox)?);
            if matches!(case, "success" | "without_update") {
                assert_eq!(task.unwrap().text, g.prompt());
            } else {
                assert!(task.is_none());
                assert_eq!(g.latest.as_ref().unwrap().status, "paused");
                assert_eq!(run("resume")?.1.unwrap().text, g.prompt());
            }
        }
        Ok(())
    }

    #[test]
    fn changed_scope_keeps_work_without_accepting_stale_completion() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dunce::canonicalize(dir.path())?;
        for document in [false, true] {
            let session = new_session(&root)?;
            let command = |arg, busy| command(&root, &session, &root, Request::Command(arg), busy);
            let first = command("budget 3 12000 - inspect", false)?.1.unwrap();
            let mut rows = stale_completion(&first.text);
            if document {
                command("append extra check", true)?;
            } else {
                rows.insert(5, json!({"role":"user","content":"check locally","_steering_id":"a","_i_local_input":true}));
            }
            write_turn(&session, &root, &rows)?;
            let task = next(&root, &session, &root, true, Duration::ZERO, None)?.unwrap();
            let g = saved(&root, &session)?.unwrap();
            assert!(!g.done && g.continuous.review.is_empty());
            assert_eq!(g.checklist.counts(), Some((1, 1)));
            assert_eq!(g.progress.evidence, ["inspected"]);
            assert_eq!(task.goal_budget, first.goal_budget);
            assert_eq!(task.text, g.prompt());
            assert!(task.text.contains(if document {
                "through v1"
            } else {
                "check locally"
            }));
            assert_eq!(g.turn(), 2);
            // A second round without new input or an update must not spin.
            rows.extend([
                json!({"role":"user","content":task.text}),
                json!({"role":"assistant","content":"done"}),
            ]);
            write_turn(&session, &root, &rows)?;
            assert!(next(&root, &session, &root, true, Duration::ZERO, None)?.is_none());
            assert!(!saved(&root, &session)?.unwrap().done);
        }
        Ok(())
    }

    #[test]
    fn only_a_new_direction_can_replace_an_unstarted_goal_batch() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dunce::canonicalize(dir.path())?;
        for (marker, local, should_run) in [
            (true, true, true),
            (true, false, false),
            (false, true, false),
        ] {
            let session = new_session(&root)?;
            let task = command(&root, &session, &root, Request::Command("inspect"), false)?
                .1
                .unwrap();
            let mut rows = vec![
                json!({"role":"user","content":task.text}),
                json!({"role":"assistant","tool_calls":[{"id":"a","function":{"name":"write","arguments":"{}"}}]}),
                json!({"role":"tool","tool_call_id":"a","content":"SKIPPED: new direction"}),
                json!({"role":"user","content":"read only","_steering_id":"s","_i_local_input":local}),
                json!({"role":"assistant","content":"replan"}),
            ];
            if marker {
                rows[2]["_i_tool_outcome"] = json!("superseded_by_user");
            }
            write_turn(&session, &root, &rows)?;
            let next_task = next(&root, &session, &root, true, Duration::ZERO, None)?;
            assert_eq!(next_task.is_some(), should_run);
            let g = saved(&root, &session)?.unwrap();
            assert!(!g.done && g.progress.evidence.is_empty() && g.checklist.counts().is_none());
            assert_eq!(!g.constraints.is_empty(), local);
            if let Some(task) = next_task {
                assert!(task.goal_tools && task.text.contains("read only"));
                assert_eq!(task.text, g.prompt());
            }
        }
        Ok(())
    }

    #[test]
    fn long_local_promotion_reuses_documents_without_dispatching_twice() -> Result<()> {
        check_promotion(
            format!("verify missing.json {}尾部条件", "坚持验证".repeat(800)),
            None,
        )
    }

    #[test]
    fn short_local_lists_promote_without_reinterpreting_commands() -> Result<()> {
        check_promotion(
            "verify missing.json 注册\nbudget 1 - - 尾部条件".into(),
            Some(2),
        )?;
        check_promotion("阶段：①注册；②评估；③尾部条件".into(), Some(3))
    }

    fn check_promotion(text: String, entries: Option<usize>) -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dunce::canonicalize(dir.path())?;
        let session = new_session(&root)?;
        let run = |arg| command(&root, &session, &root, arg, false);
        let cancel = root.join("cancel");
        let task = Task::from(text.clone());
        let adopt = || command(&root, &session, &root, Request::Adopt(&task, &cancel), true);
        assert!(adopt().is_err());
        assert!(!session.exists() && !cancel.with_extension("goal").exists());
        let save = |private| -> Result<()> {
            let lock = SessionLock::acquire(&session)?;
            session_log::Writer::open(lock.path(),&root)?.commit(&[
                json!({"role":"user","content":text,"_i_local_input":true,"_i_private_context_used":private}),
                json!({"role":"assistant","content":"answer"})],&Value::Null)?;
            Ok(())
        };
        save(true)?;
        assert!(run(Request::Promote("")).is_err());
        assert!(!is_open(&root, &session));
        save(false)?;
        for mode in 0..3 {
            let prompt = match mode {
                0 => run(Request::Promote(""))?.1.unwrap().text,
                1 => run(Request::Promote(&text))?.1.unwrap().text,
                _ => {
                    assert!(adopt()?.1.is_none());
                    assert!(!cancel.exists());
                    serde_json::from_slice::<String>(&fs::read(cancel.with_extension("goal"))?)?
                }
            };
            assert!(prompt.contains("through v1") && !prompt.contains("尾部条件"));
            let goal = saved(&root, &session)?.unwrap();
            if mode == 2 {
                assert_eq!(prompt, adoption_notice(&goal));
                assert_ne!(prompt, goal.prompt());
                assert!(!prompt.contains("get_goal"));
            }
            assert!(goal.verification.is_none() && goal.budget.is_none());
            assert!(adopt().is_err());
            let get =
                i_services::goal::tool_call(&session, "get_goal", &json!({"review_after":0}))?;
            let page: Value = serde_json::from_str(get["output"].as_str().unwrap())?;
            if let Some(n) = entries {
                assert_eq!(page["entries"].as_array().unwrap().len(), n);
            }
            let restored: String = page["entries"]
                .as_array()
                .unwrap()
                .iter()
                .map(|r| r["requirement"].as_str().unwrap())
                .collect();
            assert_eq!(restored, text);
            run(Request::Command("clear"))?;
        }
        Ok(())
    }

    #[test]
    fn ambiguous_steering_cannot_supply_goal_constraints() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dunce::canonicalize(dir.path())?;
        for key in ["_i_private_context_used", "_i_shared_input"] {
            let session = new_session(&root)?;
            let mut steering = json!({"role":"user","content":"do not promote this",
                "_i_local_input":true,"_steering_id":"s"});
            steering[key] = Value::Null;
            write_turn(
                &session,
                &root,
                &[
                    json!({"role":"user","content":"inspect","_i_local_input":true}),
                    steering,
                    json!({"role":"assistant","content":"answer"}),
                ],
            )?;
            let index = session_log::Checkpoint::open(&session, &root)?;
            let found = attempt(&index, |text| text == "inspect", index.len(), true)?.unwrap();
            assert!(
                found.blocker.is_some() && found.updates.is_empty() && found.committed.is_empty()
            );
            assert!(command(&root, &session, &root, Request::Promote(""), false).is_err());
            assert!(!is_open(&root, &session));
        }
        Ok(())
    }

    #[test]
    fn saved_goal_attempt_requires_unambiguous_input_flags() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dunce::canonicalize(dir.path())?;
        let session = new_session(&root)?;
        let lock = SessionLock::acquire(&session)?;
        let mut writer = session_log::Writer::open(lock.path(), &root)?;
        for key in ["_i_shared_input", "_i_private_context_used"] {
            for flag in [
                json!(false),
                json!(true),
                Value::Null,
                json!(0),
                json!("false"),
            ] {
                let mut row = json!({"role":"user","content":"verify","_i_local_input":true});
                row[key] = flag.clone();
                writer.commit(&[row], &Value::Null)?;
                let index = session_log::Checkpoint::open(&session, &root)?;
                let found = attempt(&index, |text| text == "verify", index.len(), true)?;
                assert_eq!(found.is_some(), flag == false, "{key}={flag}");
            }
        }
        Ok(())
    }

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
            let task = run(Request::Promote(text))?.1.unwrap();
            assert!(task.text.starts_with(&format!("Session goal: {text}\n")));
            assert!(task.goal_budget.is_none() && task.verification.is_none());
            assert!(task.text.contains("Continuous goal turn 1"));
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
            json!({"role":"user","content":"还有哪些需要优化？\n请列出建议","_i_local_input":true}),
            json!({"role":"user","content":"private","_i_private_context_used":true}),
            json!({"role":"user","content":"shared","_i_shared_input":true}),
            json!({"role":"user","content":[]}),
            json!({"role":"user","content":"a".repeat(8193)}),
        ] {
            save(row)?;
            assert!(run(Request::Promote("")).is_err());
            assert!(!is_open(&root, &session));
        }
        save(json!({"role":"user","content":"latest","_i_local_input":true}))?;
        assert!(
            run(Request::Promote(""))?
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
                json!({"role":"user","content":"还有哪些需要优化？\n请列出建议","_i_local_input":true}),
                json!({"role":"assistant","content":"建议：修复登录超时，运行 proposal-command。","tool_calls":[]}),
            ], &Value::Null)?;
        }
        let promote = |line: &str| {
            let scope = goal_input::promotion(line).expect("direct task promotion");
            command(&root, &session, &root, Request::Promote(scope), false)
        };
        let task = promote("好，继续帮我转成/goal处理")?.1.unwrap();
        assert!(task.text.contains("还有哪些需要优化？"));
        assert!(task.text.contains("消息 ") && task.text.contains("落实并验证"));
        assert!(task.text.contains("Continuous goal turn 1"));
        assert!(!task.text.contains("proposal-command"));
        let path = console_sessions::metadata_path(&root, &session, "goals")?;
        let before = fs::read(&path)?;
        assert!(promote("好，将P0-P3转成 /goal 并完成").is_err());
        assert_eq!(fs::read(&path)?, before);
        command(&root, &session, &root, Request::Command("clear"), false)?;
        let scoped = promote("好，将P0-P3转成 /goal 并完成")?.1.unwrap();
        assert!(scoped.text.starts_with("Session goal: P0-P3\n"));
        assert_eq!(read(&path)?.unwrap().objective, "P0-P3");
        Ok(())
    }

    #[test]
    fn goal_constraint_review_pages_preserve_order_and_whole_rows() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dunce::canonicalize(dir.path())?;
        let session = new_session(&root)?;
        let run = |arg: &str| command(&root, &session, &root, Request::Command(arg), false);
        run("--paused original")?;
        let page = |arg: &str| -> Result<Value> { Ok(serde_json::from_str(&run(arg)?.0)?) };
        assert_eq!(page("review instructions")?["entries"], json!([]));
        let path = console_sessions::metadata_path(&root, &session, "goals")?;
        let mut goal = read(&path)?.unwrap();
        let texts: Vec<_> = (0..21)
            .map(|id| format!("{id}\n\"{}\"", "禁止发布".repeat(10)))
            .collect();
        goal.constraints = texts.clone();
        save(&path, &goal)?;
        let before = fs::read(&path)?;
        let get = |args: Value, limit| -> Result<Value> {
            let reply = i_services::goal::tool_call_bounded(&session, "get_goal", &args, limit)?;
            Ok(serde_json::from_str(reply["output"].as_str().unwrap())?)
        };
        assert!(run("status")?.0.contains("/goal review instructions"));
        let first = page("review instructions")?;
        assert_eq!(first["next"], 10);
        assert_eq!(first["total"], 21);
        assert_eq!(first, get(json!({"instruction_after":0}), 8192)?);
        assert_eq!(page("review instructions 10")?["next"], 20);
        assert!(page("review instructions 20")?["next"].is_null());
        let mut after = 0;
        let mut seen = Vec::new();
        loop {
            let part = get(json!({"instruction_after":after}), 400)?;
            assert!(part.to_string().len() <= 400);
            seen.extend(part["entries"].as_array().unwrap().iter().cloned());
            let Some(next) = part["next"].as_u64() else {
                break;
            };
            assert!(next > after);
            after = next;
        }
        assert_eq!(json!(seen), json!(texts));
        assert_eq!(
            get(json!({"instruction_after":0}), 1)?["entries"],
            json!([texts[0]])
        );
        assert_eq!(get(json!({}), 8192)?["constraints"], json!(texts));
        for arg in [
            "review instructions -1",
            "review instructions 22",
            "review instructions 2 3",
        ] {
            assert!(run(arg).is_err());
        }
        for bad in [
            json!({"instruction_after":-1}),
            json!({"instruction_after":22}),
            json!({"instruction_after":0,"compact":true}),
        ] {
            assert!(get(bad, 8192).is_err());
        }
        assert_eq!(fs::read(path)?, before);
        Ok(())
    }

    #[test]
    fn goal_steering_resume_rejects_stale_and_forked_documents() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dunce::canonicalize(dir.path())?;
        let session = new_session(&root)?;
        let run = |arg: &str| command(&root, &session, &root, Request::Command(arg), false);
        run("--paused original")?;
        run("append-doc baseline")?;
        run("resume")?;
        let path = console_sessions::metadata_path(&root, &session, "goals")?;
        let mut goal = read(&path)?.unwrap();
        goal.constraints = vec!["a".repeat(16380)];
        save(&path, &goal)?;
        let db = path.with_extension(format!(
            "requirements-{}.sqlite",
            goal.documents.as_ref().unwrap()
        ));
        let baseline = root.join("baseline");
        fs::copy(&db, &baseline)?;
        let text = format!("{}{}末尾禁止外发", "限制\n".repeat(21), "边界".repeat(2500));
        let rows = [
            json!({"role":"user","content":goal.prompt()}),
            json!({"role":"user","content":text,"_steering_id":"new","_i_local_input":true}),
        ];
        {
            let lock = SessionLock::acquire(&session)?;
            session_log::Writer::open(lock.path(), &root)?.commit(&rows, &Value::Null)?;
        }
        pause(&root, &session, &root, "esc", Duration::ZERO, None)?;
        let checkpoint = fs::read(&path)?;
        let latest = root.join("latest");
        fs::copy(&db, &latest)?;
        fs::copy(&baseline, &db)?;
        assert!(run("resume").is_err(), "rolled back database accepted");
        assert_eq!(fs::read(&path)?, checkpoint);
        documents::append(&path, &goal, "different branch")?;
        assert!(run("resume").is_err(), "different content accepted");
        assert_eq!(fs::read(&path)?, checkpoint);
        fs::copy(&latest, &db)?;
        assert!(run("resume")?.1.unwrap().text.contains("through v2"));
        let mut rebuilt = String::new();
        let mut after = 0;
        let mut pages = 0;
        loop {
            let get = i_services::goal::tool_call_bounded(
                &session,
                "get_goal",
                &json!({"compact":true,"review_after":after}),
                2500,
            )?;
            let page: Value = serde_json::from_str(get["output"].as_str().unwrap())?;
            pages += 1;
            for row in page["entries"].as_array().unwrap() {
                rebuilt.push_str(row["requirement"].as_str().unwrap());
            }
            let Some(cursor) = page["next"].as_i64() else {
                break;
            };
            assert!(cursor > after);
            after = cursor;
        }
        assert!(pages >= 8);
        assert!(rebuilt.ends_with(&text));
        assert!(!documents::reviewed(&path, &read(&path)?.unwrap())?);
        Ok(())
    }

    #[test]
    fn goal_steering_overflow_keeps_order_across_checkpoints() -> Result<()> {
        for by_bytes in [false, true] {
            let dir = tempfile::tempdir()?;
            let root = dunce::canonicalize(dir.path())?;
            let session = new_session(&root)?;
            let run = |arg: &str| command(&root, &session, &root, Request::Command(arg), false);
            run("--paused budget 3 12000 - original")?;
            let path = console_sessions::metadata_path(&root, &session, "goals")?;
            let mut goal = read(&path)?.unwrap();
            let initial = if by_bytes {
                vec!["a".repeat(16380)]
            } else {
                (0..128).map(|id| format!("item{id}")).collect()
            };
            goal.constraints = initial.clone();
            accept_steering(&mut goal, Vec::new(), None)?;
            accept_steering(&mut goal, vec![initial.last().unwrap().clone()], None)?;
            assert_eq!(goal.constraints, initial);
            save(&path, &goal)?;
            let budget = goal.budget.unwrap().id;
            let mut prompt = run("resume")?.1.unwrap().text;
            for version in 1..=2 {
                let rows = [
                    json!({"role":"user","content":prompt}),
                    json!({"role":"user","content":"禁止发布","_steering_id":version.to_string(),"_i_local_input":true}),
                    json!({"role":"assistant","content":"paused"}),
                ];
                {
                    let lock = SessionLock::acquire(&session)?;
                    session_log::Writer::open(lock.path(), &root)?.commit(&rows, &Value::Null)?;
                }
                let before = fs::read(&path)?;
                assert!(run("plan split seek 0").is_err());
                assert_eq!(fs::read(&path)?, before);
                assert_eq!(
                    documents::current(&path, &read(&path)?.unwrap())?.map_or(0, |x| x.1),
                    version - 1
                );
                if by_bytes {
                    if version == 1 {
                        pause(&root, &session, &root, "esc", Duration::ZERO, None)?;
                    } else {
                        assert!(
                            next(&root, &session, &root, true, Duration::ZERO, None)?.is_none()
                        );
                    }
                }
                let task = run("resume")?.1.unwrap();
                assert_eq!(task.goal_budget, Some(budget));
                prompt = task.text;
                assert!(prompt.contains(&format!("through v{version}")));
                assert!(prompt.contains("Local instructions"));
                if !by_bytes {
                    // Simulate interruption after SQLite commit but before checkpoint replacement.
                    fs::write(&path, &before)?;
                }
                run("resume")?;
                let saved = read(&path)?.unwrap();
                assert_eq!(saved.constraints, initial);
                assert_eq!(saved.document_version, version);
                assert_eq!(
                    saved.instruction_page(0, 8192)?["also_review_documents"],
                    true
                );
                let page = documents::page(&path, &saved, 0, false)?;
                assert_eq!(page["entries"].as_array().unwrap().len(), version as usize);
                assert!(
                    page["entries"][version as usize - 1][2]
                        .as_str()
                        .unwrap()
                        .ends_with("禁止发布")
                );
                assert!(!documents::reviewed(&path, &saved)?);
                run(&format!("evidence {version} done verified"))?;
                assert!(documents::reviewed(&path, &saved)?);
            }
        }
        Ok(())
    }

    #[test]
    fn resume_many_local_constraints_without_reset() -> Result<()> {
        for (count, legacy) in [(17, false), (128, true), (129, false), (1, false)] {
            let dir = tempfile::tempdir()?;
            let root = dunce::canonicalize(dir.path())?;
            let session = new_session(&root)?;
            let run = |arg: &str| command(&root, &session, &root, Request::Command(arg), false);
            run("--paused original")?;
            run("append-doc preserve evidence")?;
            let mut prompt = run("resume")?.1.unwrap().text;
            if legacy {
                prompt=prompt.replace("with compact=true for saved milestones; use {} only if full snapshot or recent evidence needed","directly for saved milestones").replace("with compact=true and review_after=0; apply defaults and follow next cursors with compact=true","with review_after=0 and follow next cursors");
            }
            let path = console_sessions::metadata_path(&root, &session, "goals")?;
            let before = fs::read(&path)?;
            let mut rows = vec![json!({"role":"user","content":prompt})];
            let texts: Vec<_> = (0..count)
                .map(|id| {
                    format!(
                        "{id} {}",
                        "禁止发布".repeat(if count == 1 { 1400 } else { 7 })
                    )
                })
                .collect();
            for (id, text) in texts.iter().enumerate() {
                rows.push(json!({"role":"user","content":text,"_steering_id":id.to_string(),"_i_local_input":true}));
            }
            {
                let lock = SessionLock::acquire(&session)?;
                session_log::Writer::open(lock.path(), &root)?.commit(&rows, &Value::Null)?;
            }
            if count == 129 || count == 1 {
                assert!(run("resume").is_err());
                assert_eq!(fs::read(&path)?, before);
                continue;
            }
            for _ in 0..2 {
                let task = run("resume")?.1.unwrap();
                assert!(task.text.contains(&texts.join("\n")));
                assert_eq!(read(&path)?.unwrap().constraints, texts);
            }
            let audit = |n| -> Result<()> {
                let update: i_services::goal::Update = serde_json::from_value(
                    json!({"status":"complete","tasks":[{"id":0,"task":"check","status":"done","depends_on":[],"note":"ok"}],"evidence":"checked","review":vec!["verified";n]}),
                )?;
                update.merge_native(&Default::default(), count)?;
                Ok(())
            };
            assert!(audit(count).is_err());
            audit(count + 1)?;
            assert_eq!(
                i_services::goal::tool_schemas()[1]["function"]["parameters"]["properties"]["review"]
                    ["maxItems"],
                129
            );
        }
        Ok(())
    }

    #[test]
    fn committed_local_constraints_survive_esc_or_crash_and_edit() -> Result<()> {
        for interrupted in [true, false] {
            let dir = tempfile::tempdir()?;
            let root = dunce::canonicalize(dir.path())?;
            let session = new_session(&root)?;
            let run = |arg| command(&root, &session, &root, Request::Command(arg), false);
            let prompt = run("publish")?.1.unwrap().text;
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
                pause(
                    &root,
                    &session,
                    &root,
                    "interrupted",
                    Duration::from_secs(31),
                    None,
                )?;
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
            assert!(resumed.contains("Continuous goal turn"));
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
    fn goal_resume_refuses_unresolved_journal() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dunce::canonicalize(dir.path())?;
        let session = new_session(&root)?;
        let run = |arg| command(&root, &session, &root, Request::Command(arg), false);
        run("inspect project")?;
        {
            let lock = SessionLock::acquire(&session)?;
            session_log::Writer::open(lock.path(), &root)?
                .begin(&json!({"calls":[{"id":"a","status":"pending"}]}))?;
        }
        assert!(
            run("resume")
                .err()
                .unwrap()
                .to_string()
                .contains("/recover")
        );
        Ok(())
    }

    #[test]
    fn milestone_window_survives_interrupted_publication_and_reopen() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dunce::canonicalize(dir.path())?;
        let session = new_session(&root)?;
        let run = |arg: &str| command(&root, &session, &root, Request::Command(arg), false);
        run("--paused original")?;
        let path = console_sessions::metadata_path(&root, &session, "goals")?;
        let mut goal = read(&path)?.unwrap();
        let mut items = vec![
            json!({"task":"offline","status":"blocked","note":"network"}),
            json!({"task":"waiting","status":"todo","depends_on":[1]}),
        ];
        for id in 3..=48 {
            items.push(json!({"task":format!("step{id}"),"status":"done","note":"checked"}));
        }
        goal.checklist = serde_json::from_value(json!(items))?;
        save(&path, &goal)?;
        let delta = |n: usize| json!({"status":"active","evidence":format!("checked {n}"),"tasks":[{"task":format!("step{n}"),"status":"done","note":"tested","depends_on":[n-1]}]});
        for n in 49..=103 {
            let args = delta(n);
            let mut work = Work::default();
            work.observe(
                &json!({"role":"tool","tool_call_id":"a","content":format!("result {n}")}),
            )?;
            work.observe(&json!({"role":"assistant","tool_calls":[{"id":"a","function":{"name":"read","arguments":"{}"}}]}))?;
            i_services::goal::tool_call(&session, "update_goal", &args)?;
            goal.apply_checkpoint(&path, serde_json::from_value(args)?, work)?;
            if n == 49 {
                // Simulate process loss after staging the immutable page, before JSON rename.
                let mut old = read(&path)?.unwrap();
                assert_eq!(old.checklist.high(), 48);
                assert_eq!(old.checklist.archived(), 0);
                assert_eq!(
                    serde_json::from_str::<Value>(&run("archive")?.0)?["items"],
                    json!([])
                );
                old.apply_checkpoint(&path, serde_json::from_value(delta(n))?, Work::default())?;
                assert_eq!(old.checklist.head(), goal.checklist.head());
            }
            save(&path, &goal)?;
            goal = read(&path)?.unwrap();
            assert_eq!(goal.checklist.counts(), Some((n - 2, n)));
            assert!(goal.checklist.ready_ids().is_empty());
        }
        assert_eq!(goal.checklist.archived(), 94);
        let latest: Value = serde_json::from_str(&run("archive")?.0)?;
        assert_eq!(latest["items"][0]["id"], 50);
        let older = i_services::goal::tool_call(
            &session,
            "get_goal",
            &json!({"archive_cursor":latest["next"]}),
        )?;
        let older: Value = serde_json::from_str(older["output"].as_str().unwrap())?;
        assert_eq!(older["items"][0]["id"], 3);
        assert!(older["next"].is_null());
        assert!(run("archive ../unsafe").is_err());
        for id in [2, 3, 200] {
            let mut args = delta(104);
            args["tasks"][0]["id"] = json!(id);
            assert!(i_services::goal::tool_call(&session, "update_goal", &args).is_err());
        }
        let mut args = delta(104);
        args["tasks"][0]["id"] = json!(103);
        assert!(i_services::goal::tool_call(&session, "update_goal", &args).is_err());
        args["tasks"][0]["depends_on"] = json!([102]);
        i_services::goal::tool_call(&session, "update_goal", &args)?;
        let mut premature = delta(104);
        premature["tasks"][0]["depends_on"] = json!([1]);
        assert!(i_services::goal::tool_call(&session, "update_goal", &premature).is_err());
        let page = path.with_extension(format!(
            "milestones-{}.page",
            goal.checklist.head().unwrap()
        ));
        let before = fs::read(&path)?;
        let copied = |op: &str| -> Result<u64> {
            Ok(serde_json::from_str::<Value>(&run(op)?.0)?["copied_pages"]
                .as_u64()
                .unwrap())
        };
        assert!(
            command(
                &root,
                &session,
                &root,
                Request::Command("archive backup"),
                true
            )
            .is_err()
        );
        assert_eq!(copied("archive backup")?, 2);
        assert_eq!(copied("archive backup")?, 0);
        let old_hash = latest["next"].as_str().unwrap();
        let backup = path.with_extension(format!("archive-copy.milestones-{old_hash}.page"));
        let original = fs::read(&backup)?;
        fs::remove_file(&page)?;
        fs::write(&backup, "{}")?;
        assert!(run("archive restore").is_err());
        assert!(!page.exists());
        fs::write(&backup, original)?;
        assert_eq!(copied("archive restore")?, 1);
        let old = path.with_extension(format!("milestones-{old_hash}.page"));
        fs::remove_file(&old)?;
        assert_eq!(copied("archive restore")?, 1);
        assert_eq!(copied("archive restore")?, 0);
        assert_eq!(fs::read(&path)?, before);
        assert_eq!(
            serde_json::from_str::<Value>(&run(&format!("archive {old_hash}"))?.0)?,
            older
        );
        fs::write(&page, "{}")?;
        assert!(run("archive restore").is_err());
        assert_eq!(fs::read(&page)?, b"{}");
        assert!(run("resume").is_err());
        assert!(i_services::goal::tool_call(&session, "get_goal", &json!({})).is_err());
        Ok(())
    }

    #[test]
    fn initial_short_lists_bind_budget_and_independent_acceptance() -> Result<()> {
        for (prefix, text, first, last) in [
            ("--paused ", "阶段：①注册；②评估", "阶段：①注册；", "②评估"),
            ("", "注册\n评估", "注册\n", "评估"),
        ] {
            let dir = tempfile::tempdir()?;
            let root = dunce::canonicalize(dir.path())?;
            let session = new_session(&root)?;
            let run = |arg: &str| command(&root, &session, &root, Request::Command(arg), false);
            let path = console_sessions::metadata_path(&root, &session, "goals")?;
            let (_, task) = run(&format!("{prefix}budget 3 12000 - {text}"))?;
            assert_eq!(task.is_none(), !prefix.is_empty());
            let goal = saved(&root, &session)?.unwrap();
            assert_eq!(goal.document_version, 1);
            let budget = goal.budget.as_ref().unwrap();
            let old = fs::read(&path)?;
            assert!(run("edit erase").is_err());
            let page: Value = serde_json::from_str(&run("requirements --json")?.0)?;
            assert_eq!(page["entries"], json!([[1, 1, first], [2, 1, last]]));
            assert_eq!(fs::read(&path)?, old);
            let task = match task {
                Some(t) => t,
                None => run("resume")?.1.unwrap(),
            };
            assert_eq!(task.goal_budget, Some(budget.id));
            assert!(task.goal_tools && task.text.contains("through v1"));
            run("plan 2 0 1 evaluate")?;
            assert!(run("evidence 2 done premature").is_err());
            run("evidence 1 done registered")?;
            assert!(!documents::reviewed(&path, &goal)?);
            run("evidence 2 done evaluated")?;
            assert!(documents::reviewed(&path, &goal)?);
        }
        Ok(())
    }

    #[test]
    fn initial_document_is_bound_before_dispatch_and_never_reused() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dunce::canonicalize(dir.path())?;
        let session = new_session(&root)?;
        let run = |arg: &str| command(&root, &session, &root, Request::Command(arg), false);
        let path = console_sessions::metadata_path(&root, &session, "goals")?;
        let text = format!("{}\n{}尾部条件", "甲".repeat(3100), "检查\n".repeat(30));
        let arg = format!("--paused budget 3 12000 - {text}");
        assert!(run(&"x".repeat(1024 * 1024 + 1)).is_err());
        assert!(run(&format!("{text}\0")).is_err());
        fs::write(root.join("checks.json"), br#"{"checks":[{}]}"#)?;
        assert!(run(&format!("verify checks.json {text}")).is_err());
        assert!(!session.exists() && !path.exists());
        let lock = SessionLock::acquire(&session)?;
        assert!(run(&arg).is_err());
        drop(lock);
        assert!(run(&arg)?.1.is_none());
        let goal = read(&path)?.unwrap();
        let old = fs::read(&path)?;
        assert!(old.len() < 8192);
        assert_eq!(goal.document_version, 1);
        assert!(!documents::reviewed(&path, &goal)?);
        assert!(run(&arg).is_err());
        assert!(run("edit erase").is_err());
        assert_eq!(fs::read(&path)?, old);
        let budget = goal.budget.as_ref().unwrap();
        assert_eq!((budget.requests, budget.tokens), (3, Some(12000)));
        let task = run("resume")?.1.unwrap();
        assert_eq!(task.goal_budget, Some(budget.id));
        assert!(task.goal_tools && task.text.contains("through v1"));
        assert!(!task.text.contains("尾部条件"));
        let mut after = 0;
        let mut rebuilt = String::new();
        loop {
            let get =
                i_services::goal::tool_call(&session, "get_goal", &json!({"review_after":after}))?;
            let page: Value = serde_json::from_str(get["output"].as_str().unwrap())?;
            for row in page["entries"].as_array().unwrap() {
                rebuilt.push_str(row["requirement"].as_str().unwrap());
            }
            let Some(cursor) = page["next"].as_i64() else {
                break;
            };
            after = cursor;
        }
        assert_eq!(rebuilt, text);
        assert!(run("append more")?.0.contains("Appended v2"));
        assert!(run("resume")?.1.unwrap().text.contains("through v2"));
        run("clear")?;
        let immediate = run(&text)?.1.unwrap();
        assert!(immediate.goal_tools && immediate.text.contains("through v1"));
        let fresh = read(&path)?.unwrap();
        assert_ne!(fresh.documents, goal.documents);
        assert!(fresh.budget.is_none());
        assert_eq!(documents::current(&path, &goal)?.unwrap().1, 2);
        let db = path.with_extension(format!("requirements-{}.sqlite", fresh.documents.unwrap()));
        fs::rename(&db, root.join("offline"))?;
        let snapshot = fs::read(&path)?;
        assert!(run("resume").is_err());
        assert_eq!(fs::read(&path)?, snapshot);
        Ok(())
    }

    #[test]
    fn readable_requirements_preserve_ids_and_offer_next_command() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dunce::canonicalize(dir.path())?;
        let session = new_session(&root)?;
        let run = |arg: &str| command(&root, &session, &root, Request::Command(arg), false);
        run("--paused original")?;
        assert!(!run("requirements")?.0.contains("entries"));
        run("append 短追加")?;
        let inline = run("requirements")?.0;
        assert!(inline.contains("• 短追加"), "{inline}");
        run("append-doc 【一、长期目标】\n1. 保留进度\n2. 不重发\n三\n四\n五\n六\n七\n八\n九\n十")?;
        let path = console_sessions::metadata_path(&root, &session, "goals")?;
        let old = fs::read(&path)?;
        let (first, task) = run("requirements")?;
        assert!(task.is_none());
        assert!(
            first.contains("#1  【一、长期目标】\n#2  1. 保留进度"),
            "{first}"
        );
        assert!(first.contains("/goal requirements 9"));
        let view = |n| document_view(&root, &session, false, n);
        assert_eq!(view(0)?.buttons[0].1, "/goal requirements 9");
        assert_eq!(view(9)?.buttons[0].1, "/goal requirements 0");
        assert_eq!((view(9)?.index, view(9)?.pages), (1, 2));
        assert!(view(0)?.body.contains("短追加") && !view(0)?.body.contains("/goal requirements"));
        assert!(!first.contains("active_version"));
        assert!(run("requirements 8")?.0.contains("#9  八"));
        let tail = run("requirements 9")?.0;
        assert!(tail.contains("#10  九"));
        assert!(!tail.contains("短追加") && !tail.contains("/goal requirements"));
        assert!(run("requirements -1").is_err());
        let unsafe_page = json!({"active_version":1,"entries":[[1,1,"标题\n\x1b[2J"]]});
        let safe = requirement_list(&unsafe_page)?;
        assert!(!safe.contains('\x1b') && safe.contains("标题\n    "));

        for n in 2..=21 {
            run(&format!("append-doc entry-{n}"))?;
        }
        for history in [true, false] {
            let mid = document_view(&root, &session, history, 9)?;
            assert_eq!(mid.buttons.len(), 2);
            let op = if history { "history" } else { "requirements" };
            assert_eq!(mid.buttons[1].1, format!("/goal {op} 19"));
            let last = document_view(&root, &session, history, 19)?;
            assert_eq!(last.buttons[0].1, format!("/goal {op} 9"));
            assert_eq!((last.index, last.pages), (2, if history { 3 } else { 4 }));
        }
        assert!(
            document_view(&root, &session, true, 0)?
                .body
                .contains("• 短追加")
        );
        assert!(
            document_view(&root, &session, true, 19)?
                .body
                .contains("v21 ·")
        );
        assert_eq!(fs::read(path)?, old);
        Ok(())
    }

    #[test]
    fn inline_history_respects_saved_boundaries_and_document_cursors() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dunce::canonicalize(dir.path())?;
        let session = new_session(&root)?;
        let path = console_sessions::metadata_path(&root, &session, "goals")?;
        let run = |arg: &str| command(&root, &session, &root, Request::Command(arg), false);
        let page = |arg: &str| -> Result<Value> {
            let arg = arg.replacen("requirements", "requirements --json", 1);
            let arg = arg.as_str();
            let (body, task) = command(&root, &session, &root, Request::Command(arg), true)?;
            assert!(task.is_none());
            Ok(serde_json::from_str(&body)?)
        };
        run("--paused 原始🎯")?;
        run("edit 原始🎯\n\n+ literal")?;
        assert!(page("history")?.get("inline_appends").is_none());
        run("append 甲")?;
        assert_eq!(page("requirements")?["inline_appends"], json!(["甲"]));
        run("append 乙🎯")?;
        let snapshot = fs::read(&path)?;
        for op in ["history", "requirements"] {
            let data = page(op)?;
            assert_eq!(data["inline_appends"], json!(["甲", "乙🎯"]));
            assert_eq!(data["entries"], json!([]));
        }
        assert_eq!(fs::read(&path)?, snapshot);
        let mut corrupt: Value = serde_json::from_slice(&snapshot)?;
        for offsets in [json!([1]), json!([99999]), json!([0]), json!([19, 19])] {
            corrupt["continuous"]["prior_inline_starts"] = offsets;
            state::atomic(&path, &corrupt)?;
            let old = fs::read(&path)?;
            assert!(page("history").is_err());
            assert!(run("append 不应写入").is_err());
            assert_eq!(fs::read(&path)?, old);
        }
        fs::write(&path, snapshot)?;
        run("edit fresh")?;
        assert!(page("history")?.get("inline_appends").is_none());
        for n in 1..=8 {
            run(&format!("append short-{n}"))?;
        }
        let before = fs::read(&path)?;
        for n in 1..=13 {
            run(&format!("append doc-{n}"))?;
        }
        for op in ["requirements", "history"] {
            let first = page(op)?;
            assert_eq!(first["inline_appends"].as_array().unwrap().len(), 8);
            assert_eq!(first["entries"][0][0], 1);
            assert_eq!(first["next"], 2);
            let second = page(&format!("{op} 2"))?;
            assert_eq!(second["entries"].as_array().unwrap().len(), 10);
            assert_eq!(second["next"], 12);
            assert_eq!(page(&format!("{op} 8"))?["entries"][0][0], 9);
            let tail = page(&format!("{op} 12"))?;
            assert!(tail.get("inline_appends").is_none());
            assert_eq!(tail["entries"][0][0], 13);
            assert!(tail["next"].is_null());
        }
        assert_eq!(page("requirements")?["entries"][0][2], "doc-1");
        assert_eq!(fs::read(&path)?, before);
        Ok(())
    }

    #[test]
    fn inline_append_deduplicates_only_a_saved_boundary() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dunce::canonicalize(dir.path())?;
        let session = new_session(&root)?;
        let run = |arg: &str| command(&root, &session, &root, Request::Command(arg), false);
        let path = console_sessions::metadata_path(&root, &session, "goals")?;
        run("--paused 原始🎯")?;
        run("append literal")?;
        let original = fs::read(&path)?;
        assert!(run("append literal")?.0.contains("Already appended"));
        assert_eq!(fs::read(&path)?, original);
        {
            run("edit 原始🎯\n\n+ literal")?;
            assert!(run("append literal")?.1.is_none());
            let checkpoint = fs::read(&path)?;
            assert_eq!(
                saved(&root, &session)?.unwrap().objective,
                "原始🎯\n\n+ literal\n\n+ literal"
            );
            assert!(run("append literal")?.0.contains("Already appended"));
            assert_eq!(fs::read(&path)?, checkpoint);
        }
        assert!(
            run("append literal\n\n+ literal")?
                .0
                .contains("queued for resume")
        );
        assert_eq!(
            serde_json::from_str::<Value>(&run("requirements --json")?.0)?["version"],
            1
        );
        Ok(())
    }

    #[test]
    fn short_appends_spill_to_versioned_documents_without_rewriting_checkpoint() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dunce::canonicalize(dir.path())?;
        let session = new_session(&root)?;
        let run = |arg: &str| command(&root, &session, &root, Request::Command(arg), false);
        run(&format!("--paused {}", "a".repeat(8185)))?;
        run("append 甲")?;
        let path = console_sessions::metadata_path(&root, &session, "goals")?;
        let old = fs::read(&path)?;
        assert_eq!(saved(&root, &session)?.unwrap().objective.len(), 8192);
        assert!(run("append 甲")?.0.contains("Already"));
        assert!(run("append 乙")?.0.contains("Appended v1"));
        assert!(run("append 乙")?.0.contains("Already appended v1"));
        assert!(
            run(&format!("append {}", "x".repeat(8192)))?
                .0
                .contains("Appended v2")
        );
        assert_eq!(fs::read(&path)?, old);
        let prompt = run("resume")?.1.unwrap().text;
        assert!(prompt.contains("+ 甲") && prompt.contains("through v2"));
        assert!(run("requirements")?.0.contains('乙'));
        Ok(())
    }

    #[test]
    fn short_lists_get_requirement_ids_before_resume() -> Result<()> {
        for (text, first, last) in [
            ("阶段：①注册；②评估", "阶段：①注册；", "②评估"),
            ("注册\r\n评估", "注册\r\n", "评估"),
        ] {
            let dir = tempfile::tempdir()?;
            let root = dunce::canonicalize(dir.path())?;
            let session = new_session(&root)?;
            let run = |arg: &str| command(&root, &session, &root, Request::Command(arg), false);
            run("--paused original")?;
            run("append ①跳号；③保留")?;
            let path = console_sessions::metadata_path(&root, &session, "goals")?;
            let old = fs::read(&path)?;
            let arg = format!("append {text}");
            let (msg, task) = run(&arg)?;
            assert!(task.is_none() && msg.contains("2 entries"), "{msg}");
            assert!(
                run(&format!("append-doc {text}"))?
                    .0
                    .contains("Already appended v1")
            );
            let page: Value = serde_json::from_str(&run("requirements --json")?.0)?;
            assert_eq!(page["entries"], json!([[1, 1, first], [2, 1, last]]));
            assert_eq!(fs::read(&path)?, old);
            let prompt = run("resume")?.1.unwrap().text;
            assert!(prompt.contains("+ ①跳号；③保留") && prompt.contains("through v1"));
        }
        Ok(())
    }

    #[test]
    fn inline_requirements_keep_bytes_ids_and_independent_acceptance() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dunce::canonicalize(dir.path())?;
        let session = new_session(&root)?;
        let run = |arg: &str| command(&root, &session, &root, Request::Command(arg), false);
        run("--paused original")?;
        let path = console_sessions::metadata_path(&root, &session, "goals")?;
        let old = fs::read(&path)?;
        let parts = [
            "①注册；",
            " ②评估。",
            "③路由\r\n",
            "\n1、记录;",
            "2、检查\n",
            "（1）方案；",
            "（2）验收\n",
            "①未连续；③保留\n",
            "普通说明；②保留\n",
            "①版本 2.0；②\n",
            "共用，不依赖开启目标模式。按以下阶段建立清单并逐项实施、测试、安装：①审计；",
            "②配置；",
            "③评估。",
        ];
        let text = parts.concat();
        let arg = format!("append-doc {text}");
        assert!(run(&arg)?.0.contains("13 entries"));
        assert!(run(&arg)?.0.contains("Already appended v1"));
        assert_eq!(fs::read(&path)?, old);
        let first: Value = serde_json::from_str(&run("requirements --json")?.0)?;
        assert_eq!(first["next"], 10);
        let second: Value = serde_json::from_str(&run("requirements --json 10")?.0)?;
        let mut rows = first["entries"].as_array().unwrap().clone();
        rows.extend(second["entries"].as_array().unwrap().iter().cloned());
        assert_eq!(rows.len(), parts.len());
        for (i, part) in parts.iter().enumerate() {
            assert_eq!(rows[i], json!([i + 1, 1, part]));
        }
        run("plan 1 1 0 register")?;
        run("plan 2 0 1 evaluate")?;
        let preview = || -> Result<Value> { Ok(serde_json::from_str(&run("plan split")?.0)?) };
        assert_eq!(preview()?["requirements"], json!([1]));
        run("evidence 1 done checked")?;
        assert_eq!(preview()?["requirements"], json!([2]));
        assert!(run("resume")?.1.unwrap().text.contains("through v1"));
        assert!(run(&arg)?.0.contains("Already appended v1"));
        assert_eq!(
            serde_json::from_str::<Value>(&run("requirements --json")?.0)?["entries"],
            first["entries"]
        );
        Ok(())
    }

    #[test]
    fn compact_goal_protects_pending_notes_under_pressure() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dunce::canonicalize(dir.path())?;
        let session = new_session(&root)?;
        command(
            &root,
            &session,
            &root,
            Request::Command("--paused original"),
            false,
        )?;
        let path = console_sessions::metadata_path(&root, &session, "goals")?;
        let mut goal = read(&path)?.unwrap();
        let rows:Vec<_>=["done","blocked","done","in_progress","todo"].iter().enumerate().map(|(i,status)|json!({"id":i+1,"task":format!("step {i}"),"status":status,"note":"保留".repeat(55)})).collect();
        goal.checklist = serde_json::from_value(json!(rows))?;
        save(&path, &goal)?;
        let before = fs::read(&path)?;
        let get = |args: Value, limit| -> Result<Value> {
            let reply = i_services::goal::tool_call_bounded(&session, "get_goal", &args, limit)?;
            Ok(serde_json::from_str(reply["output"].as_str().unwrap())?)
        };
        let full = get(json!({}), 1)?;
        let normal = get(json!({"compact":true}), 8192)?;
        assert_eq!(normal["tasks"], full["tasks"]);
        let limit = normal.to_string().len() - 450;
        let small = get(json!({"compact":true}), limit)?;
        assert!(small.to_string().len() <= limit);
        assert_eq!(small["omitted_done_notes"], json!([1, 3]));
        assert_eq!(small["ready_ids"], normal["ready_ids"]);
        for (i, row) in rows.iter().enumerate() {
            let mut expected = row.clone();
            if row["status"] == "done" {
                expected.as_object_mut().unwrap().remove("note");
            }
            assert_eq!(small["tasks"][i], expected);
        }
        assert_eq!(get(json!({"compact":true}), 1)?, small);
        assert_eq!(get(json!({}), 8192)?, full);
        assert_eq!(fs::read(&path)?, before);
        // A marker can cost more than a short note. Do not expand the reply.
        for status in ["done", "blocked"] {
            goal.checklist = serde_json::from_value(
                json!([{"id":1,"task":"check","status":status,"note":"x"}]),
            )?;
            save(&path, &goal)?;
            assert_eq!(
                get(json!({"compact":true}), 1)?,
                get(json!({"compact":true}), 8192)?
            );
        }
        Ok(())
    }

    #[test]
    fn goal_change_feed_tracks_commits_not_failed_writes() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dunce::canonicalize(dir.path())?;
        let session = new_session(&root)?;
        let run = |arg: &str| command(&root, &session, &root, Request::Command(arg), false);
        let get = |args: Value| -> Result<Value> {
            let reply = i_services::goal::tool_call(&session, "get_goal", &args)?;
            Ok(serde_json::from_str(reply["output"].as_str().unwrap())?)
        };
        run("--paused original")?;
        run("append-doc first\nsecond\nthird\nmerge\nsolo")?;
        run("plan 5 1 0 solo")?;
        run("plan priority 5 1 0")?;
        run("plan require 5 1,3")?;
        assert!(run("plan require 5 2,3").is_err());
        run("evidence 1 done private-note")?;
        run("plan 4 3 2 merge")?;
        for n in 0..4 {
            run(&format!("plan priority 5 {} {}", n % 2, 1 - n % 2))?;
        }
        run("resume")?;
        let path = console_sessions::metadata_path(&root, &session, "goals")?;
        let before = fs::read(&path)?;
        let page = get(json!({"change_after":0}))?;
        assert_eq!(page["next"], 8);
        assert_eq!(page["version"], 1);
        let events = page["events"].as_array().unwrap();
        assert_eq!(events.len(), 8);
        assert_eq!(events[0]["kind"], "plan");
        assert_eq!(events[1]["kind"], "priority");
        assert_eq!(events[2]["dependency"], 1);
        assert_eq!(events[3]["dependency"], 3);
        assert_eq!(events[4]["status"], "done");
        assert_eq!(events[4]["evidence_seq"], 1);
        assert_eq!(events[5]["entry"], 4);
        assert!(!page.to_string().contains("private-note"));
        let end = get(json!({"change_after":8}))?;
        assert_eq!(end["events"][0]["seq"], 9);
        assert_eq!(end["cursor"], 10);
        assert!(end["next"].is_null());
        assert_eq!(get(json!({"change_after":10}))?["events"], json!([]));
        for bad in [
            json!({"change_after":-1}),
            json!({"change_after":11}),
            json!({"change_after":0,"review_after":0}),
        ] {
            assert!(get(bad).is_err());
        }
        assert_eq!(fs::read(path)?, before);
        Ok(())
    }

    #[test]
    fn compact_goal_append_delta_is_not_a_full_review() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dunce::canonicalize(dir.path())?;
        let session = new_session(&root)?;
        let run = |arg: &str| command(&root, &session, &root, Request::Command(arg), false);
        run("--paused original")?;
        run(&format!("append-doc {}", "old\n".repeat(88)))?;
        run("append-doc new\nsecond")?;
        run("append-doc last")?;
        run("plan 89 0 1 wait")?;
        run("evidence 2 done checked")?;
        run("resume")?;
        let path = console_sessions::metadata_path(&root, &session, "goals")?;
        let before = fs::read(&path)?;
        let delta = |v: Value, after, limit| -> Result<Value> {
            let args = json!({"compact":true,"review_after":after,"appended_since":v});
            let reply = i_services::goal::tool_call_bounded(&session, "get_goal", &args, limit)?;
            Ok(serde_json::from_str(reply["output"].as_str().unwrap())?)
        };
        let page = delta(json!(1), 0, 320)?;
        assert_eq!(page["next"], 89);
        assert_eq!(page["entries"][0]["version"], 2);
        assert_eq!(page["entries"][0]["waiting_on_requirements"], json!([1]));
        assert_eq!(page["page_ready_ids"], json!([]));
        let tail = delta(json!(1), 89, 8192)?;
        assert_eq!(tail["page_ready_ids"], json!([90, 91]));
        assert_eq!(tail["entries"][1]["requirement"], "last");
        assert_eq!(delta(json!(2), 0, 8192)?["page_ready_ids"], json!([91]));
        assert_eq!(delta(json!(3), 0, 8192)?["entries"], json!([]));
        for v in [json!(4), json!(0), json!(-1), json!("1")] {
            assert!(delta(v, 0, 8192).is_err());
        }
        assert!(delta(json!(1), -1, 8192).is_err());
        assert_eq!(fs::read(path)?, before);
        Ok(())
    }

    #[test]
    fn compact_goal_review_preserves_all_rows_and_limits_calls() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dunce::canonicalize(dir.path())?;
        let session = new_session(&root)?;
        let run = |arg: &str| command(&root, &session, &root, Request::Command(arg), false);
        run("--paused original")?;
        let text = (1..=88)
            .map(|id| format!("第{id}项：验证目标管理与恢复，保留约束和权限。"))
            .collect::<Vec<_>>()
            .join("\n");
        run(&format!("append-doc {text}"))?;
        run("plan 10 0 0 first")?;
        run("plan 11 1 1 wait")?;
        run("evidence 2 done checked")?;
        let prompt = run("resume")?.1.unwrap().text;
        let path = console_sessions::metadata_path(&root, &session, "goals")?;
        let before = fs::read(&path)?;
        let get = |args: Value| -> Result<Value> {
            let reply = i_services::goal::tool_call(&session, "get_goal", &args)?;
            let raw = reply["output"].as_str().unwrap();
            assert!(raw.len() <= if args["compact"] == true { 8192 } else { 4096 });
            Ok(serde_json::from_str(raw)?)
        };
        for budget in [5400, 2048, 320] {
            let mut cursor = 0;
            loop {
                let args = json!({"review_after":cursor,"compact":true});
                let result =
                    i_services::goal::tool_call_bounded(&session, "get_goal", &args, budget)?;
                let raw = result["output"].as_str().unwrap();
                let page: Value = serde_json::from_str(raw)?;
                let rows = page["entries"].as_array().unwrap();
                assert!(
                    raw.len() <= budget || rows.len() == 1,
                    "{} > {budget}",
                    raw.len()
                );
                for row in rows {
                    cursor += 1;
                    assert_eq!(row["id"], cursor);
                    if cursor == 2 {
                        assert_eq!(row["evidence"], "checked");
                    }
                    if cursor == 11 {
                        assert_eq!(row["ready"], false);
                    }
                }
                if page["next"].is_null() {
                    break;
                }
                assert_eq!(page["next"], cursor);
            }
            assert_eq!(cursor, 88);
        }
        let mut after = 0;
        let mut calls = 0;
        let mut rebuilt = String::new();
        loop {
            let page = get(json!({"review_after":after,"compact":true}))?;
            calls += 1;
            if after == 0 {
                assert_eq!(page["page_ready_ids"][0], 10);
                assert_eq!(page["entries"][1]["evidence"], "checked");
                assert_eq!(page["entries"][10]["waiting_on_requirements"], json!([1]));
                assert_eq!(page["entries"][10]["ready"], false);
            }
            for row in page["entries"].as_array().unwrap() {
                after += 1;
                assert_eq!(row["id"], after);
                rebuilt.push_str(row["requirement"].as_str().unwrap());
            }
            if page["next"].is_null() {
                break;
            }
            assert_eq!(page["next"], after);
        }
        assert_eq!(rebuilt, text);
        assert_eq!(after, 88);
        assert_eq!(calls, 2, "{calls}");
        assert_eq!(
            get(json!({"compact":false,"review_after":0}))?,
            get(json!({"review_after":0}))?
        );
        let brief = get(json!({"compact":true}))?;
        let full = get(json!({}))?;
        for field in [
            "tasks",
            "ready_ids",
            "last_task_id",
            "budget",
            "turn",
            "document_version",
        ] {
            assert_eq!(brief[field], full[field]);
        }
        assert!(brief.get("objective").is_none() && full["objective"] == "original");
        assert!(prompt.contains("compact=true"));
        assert_eq!(get(json!({"review_after":0}))?["next"], 8);
        for args in [
            json!({"compact":"yes"}),
            json!({"compact":true,"review_after":-1}),
            json!({"compact":true,"review_after":0,"review_priority":0}),
        ] {
            assert!(get(args).is_err());
        }
        let empty = get(json!({"compact":true,"review_after":88}))?;
        assert_eq!(empty["entries"], json!([]));
        assert!(empty["next"].is_null());
        let first = get(json!({"compact":true,"review_after":0}))?;
        assert_eq!(first["defaults"]["status"], "todo");
        assert_eq!(first["defaults"]["ready"], true);
        assert!(first["entries"][0].get("ready").is_none());
        assert_eq!(first["entries"][1]["ready"], false);
        assert_eq!(first["defaults"]["version"], 1);
        let legacy = get(json!({"review_after":0}))?;
        for (index, row) in legacy["entries"].as_array().unwrap().iter().enumerate() {
            let mut expanded = first["defaults"].clone();
            expanded
                .as_object_mut()
                .unwrap()
                .extend(first["entries"][index].as_object().unwrap().clone());
            assert_eq!(row, &expanded);
        }
        assert_eq!(fs::read(path)?, before);
        Ok(())
    }

    #[test]
    fn long_amendment_keeps_checkpoint_and_pages_on_resume() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dunce::canonicalize(dir.path())?;
        let session = new_session(&root)?;
        let run = |arg: &str| command(&root, &session, &root, Request::Command(arg), false);
        run("--paused original")?;
        let path = console_sessions::metadata_path(&root, &session, "goals")?;
        let old = fs::read(&path)?;
        let text = "追加验收条件\n".repeat(1300).trim().to_owned();
        let source = root.join("input");
        fs::write(&source, &text)?;
        let hash = format!("{:x}", Sha256::digest(&text));
        let expected = format!("{:x}", Sha256::digest(&old));
        assert!(documents::enqueue(&path, "stale", &source, &hash).is_err());
        assert!(documents::enqueue(&path, &expected, &source, "changed").is_err());
        documents::enqueue(&path, &expected, &source, &hash)?;
        let command_text = format!("append {text}");
        assert!(run(&command_text)?.0.contains("Already"));
        assert_eq!(fs::read(&path)?, old);
        assert!(run("status")?.0.contains("active v0"));
        assert!(run("resume")?.1.unwrap().text.contains("through v1"));
        assert!(run("edit erase").is_err());
        let mut after = 0;
        let mut rebuilt = String::new();
        loop {
            let value = i_services::goal::tool_call(
                &session,
                "get_goal",
                &json!({"requirement_after":after}),
            )?;
            let page: Value = serde_json::from_str(value["output"].as_str().unwrap())?;
            for row in page["entries"].as_array().unwrap() {
                rebuilt.push_str(row[2].as_str().unwrap());
            }
            let Some(cursor) = page["next"].as_i64() else {
                break;
            };
            assert!(cursor > after);
            after = cursor;
        }
        assert_eq!(rebuilt, text);
        command(
            &root,
            &session,
            &root,
            Request::Command("append-doc another"),
            true,
        )?;
        assert!(run("history")?.0.contains(&hash));
        assert!(run("review")?.0.contains("todo"));
        assert!(run("evidence 99999 done invalid").is_err());
        assert!(
            run("evidence 1 done source:1 test:ok")?
                .0
                .contains("recorded")
        );
        assert!(run("plan 3 0 4 loop").is_err());
        run("plan 3 0 2 verify-outputs")?;
        assert!(run("tasks")?.0.contains("verify-outputs"));
        assert!(run("evidence 3 done premature").is_err());
        let blocked: Value = serde_json::from_str(&run("tasks")?.0)?;
        assert_eq!(blocked["entries"][2]["ready"], false);
        assert_eq!(blocked["entries"][3]["ready"], true);
        run("plan 6 0 0 independent")?;
        run("evidence 2 done checked")?;
        run("evidence 3 done verified")?;
        assert!(run("evidence 2 todo invalidate").is_err());
        assert!(run("tasks")?.0.contains("source:1"));
        assert!(!documents::reviewed(
            &path,
            &saved(&root, &session)?.unwrap()
        )?);
        assert!(
            i_services::goal::tool_call(&session, "get_goal", &json!({"requirement_after":0}))
                .is_err()
        );
        assert!(run("resume")?.1.unwrap().text.contains("through v2"));
        let read = |after: i64| -> Result<Value> {
            let reply =
                i_services::goal::tool_call(&session, "get_goal", &json!({"review_after":after}))?;
            Ok(serde_json::from_str(reply["output"].as_str().unwrap())?)
        };
        let page = read(0)?;
        assert_eq!(page, serde_json::from_str::<Value>(&run("review")?.0)?);
        assert_eq!(page["entries"][2]["plan"]["after"], 2);
        assert_eq!(page["entries"][2]["evidence"], "verified");
        assert_eq!(page["page_ready_ids"], json!([6, 4, 5, 7, 8]));
        assert_eq!(read(page["next"].as_i64().unwrap())?["entries"][0]["id"], 9);
        assert!(read(-1).is_err());
        for bad in ["1,1", "1,0", "0,2", "1,9", "1,10"] {
            assert!(run(&format!("plan 9 0 {bad} invalid")).is_err());
        }
        run("plan 9 0 1,4,5 merge")?;
        run("evidence 4 done first")?;
        let child = read(8)?;
        assert_eq!(child["entries"][0]["waiting_on_requirements"], json!([5]));
        assert_eq!(child["entries"][0]["plan"]["depends_on"], json!([1, 4, 5]));
        assert_eq!(child["entries"][0]["ready"], false);
        assert!(run("evidence 9 in_progress early").is_err());
        run("evidence 5 done second")?;
        assert!(
            read(8)?["entries"][0]
                .get("waiting_on_requirements")
                .is_none()
        );
        assert_eq!(read(8)?["entries"][0]["ready"], true);
        run("evidence 9 done merged")?;
        assert!(run("evidence 5 todo invalidation").is_err());
        for n in 0..8 {
            run(&format!("evidence 9 todo reopen-{n}"))?;
        }
        run("evidence 5 todo reopened")?;
        assert_eq!(
            read(8)?["entries"][0]["waiting_on_requirements"],
            json!([5])
        );
        let log: Value = serde_json::from_str(&run("evidence list 9")?.0)?;
        assert_eq!(log["events"][0]["note"], "merged");
        assert_eq!(log["events"].as_array().unwrap().len(), 8);
        let tail: Value =
            serde_json::from_str(&run(&format!("evidence list 9 {}", log["next"]))?.0)?;
        assert_eq!(tail["events"][0]["note"], "reopen-7");
        assert!(tail["next"].is_null());
        assert!(run("evidence list 9 -1").is_err());
        let report = |status: &str, test: &str, result: &str| {
            run(&format!(
                "evidence report 10 {status} {}",
                json!({"test":test,"location":"src/main.rs:7","result":result,"note":"observed"})
            ))
        };
        report("in_progress", "smoke", "fail")?;
        report("in_progress", "restart", "fail")?;
        assert!(run("evidence 10 done skip").is_err());
        assert!(report("done", "other", "pass").is_err());
        assert!(report("done", "smoke", "pass").is_err());
        assert!(report("done", "restart", "unknown").is_err());
        report("in_progress", "smoke", "pass")?;
        assert_eq!(read(9)?["entries"][0]["unresolved_test"], "restart");
        let pending = &read(9)?["entries"][0];
        assert_eq!(pending["report"]["result"], "pass");
        assert_eq!(pending["failure_report"]["source"], "manual");
        assert_eq!(pending["failure_report"]["test"], "restart");
        assert_eq!(pending["failure_report"]["location"], "src/main.rs:7");
        report("done", "restart", "pass")?;
        let result = read(9)?;
        assert_eq!(result["entries"][0]["report"]["location"], "src/main.rs:7");
        assert!(result["entries"][0]["unresolved_test"].is_null());
        assert!(result["entries"][0].get("failure_report").is_none());
        let events: Value = serde_json::from_str(&run("evidence list 10")?.0)?;
        assert_eq!(events["events"].as_array().unwrap().len(), 4);
        assert_eq!(events["events"][0]["report"]["result"], "fail");
        let response = i_services::goal::tool_call(
            &session,
            "get_goal",
            &json!({"evidence_entry":10,"evidence_after":0}),
        )?;
        assert_eq!(
            events,
            serde_json::from_str::<Value>(response["output"].as_str().unwrap())?
        );
        assert!(
            i_services::goal::tool_call(
                &session,
                "get_goal",
                &json!({"evidence_entry":10,"evidence_after":0,"review_after":0})
            )
            .is_err()
        );
        assert_eq!(saved(&root, &session)?.unwrap().objective, "original");
        Ok(())
    }

    #[test]
    fn failed_tests_survive_many_turns_and_matching_repairs() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dunce::canonicalize(dir.path())?;
        let session = new_session(&root)?;
        let run = |arg: &str| command(&root, &session, &root, Request::Command(arg), false);
        run("--paused original")?;
        run("append-doc test")?;
        run("resume")?;
        let path = console_sessions::metadata_path(&root, &session, "goals")?;
        let mut rows = Vec::new();
        let mut turn = |ids: std::ops::Range<usize>, exit: i32| -> Result<()> {
            let text = read(&path)?.unwrap().prompt();
            rows.push(json!({"role":"user","content":text}));
            for id in ids {
                rows.push(json!({"role":"assistant","tool_calls":[{"id":id.to_string(),"function":{"name":"shell","arguments":{"command":format!("cargo test private_case_{id}")}}}]}));
                rows.push(json!({"role":"tool","tool_call_id":id.to_string(),"content":format!("status: exit status: {exit}; timed_out: false; cancelled: false;\nprivate")}));
            }
            rows.push(json!({"role":"assistant","tool_calls":[],"content":"done"}));
            let lock = SessionLock::acquire(&session)?;
            session_log::Writer::open(lock.path(), &root)?.commit(&rows, &Value::Null)?;
            drop(lock);
            next(&root, &session, &root, false, Duration::ZERO, None)?;
            Ok(())
        };
        let count = || -> Result<Value> {
            let page: Value = serde_json::from_str(&run("progress")?.0)?;
            Ok(page["execution"]["unresolved_tests"].clone())
        };
        turn(0..16, 1)?;
        assert_eq!(count()?, 16);
        turn(16..156, 1)?;
        assert_eq!(count()?, 156);
        let page_count = || -> Result<usize> {
            Ok(fs::read_dir(path.parent().unwrap())?
                .collect::<std::io::Result<Vec<_>>>()?
                .iter()
                .filter(|f| f.file_name().to_string_lossy().contains(".checks-"))
                .count())
        };
        let original_pages = page_count()?;
        turn(100..156, 1)?;
        turn(160..161, 0)?;
        assert_eq!(page_count()?, original_pages);
        turn(100..160, 1)?;
        assert_eq!(page_count()?, original_pages + 1);
        turn(160..161, 0)?;
        assert_eq!(page_count()?, original_pages + 1);
        assert_eq!(count()?, 160);
        assert!(run("status")?.0.contains("Unresolved test commands: 160"));
        let before = fs::read(&path)?;
        let mut pages = Vec::new();
        for file in fs::read_dir(path.parent().unwrap())? {
            let file = file?.path();
            if file.to_string_lossy().contains(".checks-") {
                let data = fs::read_to_string(&file)?;
                assert!(!data.contains("private"));
                pages.push((file, data));
            }
        }
        assert!(pages.len() >= 2);
        let saved = read(&path)?.unwrap();
        let hash = saved
            .continuous
            .pending_tests
            .first()
            .unwrap()
            .rsplit(':')
            .next()
            .unwrap();
        let head = check_file(&path, hash)?;
        let (new_keys, previous) = read_checks(&path, hash)?;
        assert_eq!(new_keys.len(), 4);
        let middle = previous.unwrap();
        let older = check_file(&path, &read_checks(&path, &middle)?.1.unwrap())?;
        let original = fs::read(&older)?;
        fs::remove_file(&older)?;
        let incomplete = page_count()?;
        assert!(turn(160..161, 1).is_err());
        assert_eq!(page_count()?, incomplete);
        assert!(turn(159..160, 0).is_err());
        assert_eq!(fs::read(&path)?, before);
        assert!(head.is_file());
        assert!(run("archive backup").is_err());
        fs::write(&older, &original)?;
        let copy = |op: &str| -> Result<Value> {
            Ok(serde_json::from_str::<Value>(&run(op)?.0)?["copied_check_pages"].clone())
        };
        assert_eq!(copy("archive backup")?, 3);
        assert_eq!(copy("archive backup")?, 0);
        let backup = path.with_extension("archive-copy.json");
        let tail = check_file(&backup, &read_checks(&path, &middle)?.1.unwrap())?;
        let first = fs::read(&head)?;
        fs::remove_file(&head)?;
        fs::write(&tail, "{}")?;
        assert!(run("archive restore").is_err());
        assert!(!head.exists());
        fs::write(&tail, &original)?;
        fs::write(&older, "bad")?;
        assert!(run("archive restore").is_err());
        assert!(!head.exists());
        assert_eq!(fs::read(&older)?, b"bad");
        fs::remove_file(&older)?;
        assert_eq!(copy("archive restore")?, 2);
        assert_eq!(copy("archive restore")?, 0);
        assert_eq!(fs::read(&older)?, original);
        assert_eq!(fs::read(&head)?, first);
        assert_eq!(fs::read(&path)?, before);
        assert!(check_file(&path, "../invalid").is_err());
        #[cfg(unix)]
        {
            let link = path.with_extension(format!("checks-{}.page", "0".repeat(64)));
            std::os::unix::fs::symlink(&older, &link)?;
            assert!(check_file(&path, &"0".repeat(64)).is_err());
        }
        for (file, _) in &pages {
            fs::write(file, "{}")?;
        }
        assert!(turn(0..159, 0).is_err());
        assert_eq!(fs::read(&path)?, before);
        for (file, data) in pages {
            fs::write(file, data)?;
        }
        let files = page_count()?;
        turn(159..160, 0)?;
        assert_eq!(count()?, 159);
        assert_eq!(page_count()?, files + 1);
        let current = read(&path)?.unwrap();
        let updated = current
            .continuous
            .pending_tests
            .first()
            .unwrap()
            .rsplit(':')
            .next()
            .unwrap();
        let (keys, link) = read_checks(&path, updated)?;
        assert_eq!(keys.len(), 3);
        assert_eq!(link.as_deref(), Some(middle.as_str()));
        assert_eq!(copy("archive backup")?, 1);
        turn(156..159, 0)?;
        assert_eq!(count()?, 156);
        let current = read(&path)?.unwrap();
        assert_eq!(
            current.continuous.pending_tests.first().unwrap(),
            &format!("checks:156:{middle}")
        );
        assert_eq!(copy("archive backup")?, 0);
        turn(156..160, 1)?;
        assert_eq!(count()?, 160);
        turn(0..32, 0)?;
        assert_eq!(count()?, 128);
        assert_eq!(copy("archive backup")?, 1);
        turn(160..164, 1)?;
        turn(0..159, 0)?;
        assert_eq!(count()?, 5);
        assert_eq!(read(&path)?.unwrap().continuous.pending_tests.len(), 5);
        turn(160..164, 0)?;
        assert_eq!(count()?, 1);
        assert!(
            read(&path)?
                .unwrap()
                .prompt()
                .contains("previous test command failed")
        );
        turn(159..160, 0)?;
        assert_eq!(count()?, 0);
        assert!(read(&path)?.unwrap().continuous.pending_tests.is_empty());
        // A small untouched tail cannot remain behind a checks:16 marker.
        turn(200..217, 1)?;
        turn(200..201, 0)?;
        assert_eq!(count()?, 16);
        turn(217..218, 1)?;
        turn(218..219, 1)?;
        turn(217..219, 0)?;
        assert_eq!(read(&path)?.unwrap().continuous.pending_tests.len(), 16);
        turn(201..217, 0)?;
        assert_eq!(count()?, 0);
        Ok(())
    }

    #[test]
    fn note_test_is_pinned_before_dispatch_and_checked_on_commit() -> Result<()> {
        let d = tempfile::tempdir()?;
        let root = dunce::canonicalize(d.path())?;
        let session = new_session(&root)?;
        let run = |s: &str| command(&root, &session, &root, Request::Command(s), false);
        run("--paused --notes plan\n[\"a\",\"b\"]")?;
        let cmd = "python3 -m unittest probe";
        for arg in [
            "test-for",
            "test-for 3 cargo test",
            "test-for 1 echo hi",
            "test-for 1 pytest || true",
            "test-for 1 cargo test; echo",
        ] {
            assert!(run(arg).is_err());
        }
        run(&format!("test-for 1 {cmd}"))?;
        assert!(run("test-for 1 pytest").is_err());
        assert!(run("edit changed").is_err());
        run("test-for 2 pytest")?;
        assert!(run("tasks")?.0.contains(cmd));
        let prompt = run("resume")?.1.unwrap().text;
        assert!(prompt.contains(cmd) && !prompt.contains("pytest"));
        let path = console_sessions::metadata_path(&root, &session, "goals")?;
        let propose = |id: usize, status: &str| -> Result<_> {
            Ok(serde_json::from_value(
                json!({"status":"active","evidence":"tests passed","tasks":[{"id":id,"task":"checked","status":status,"note":"passed"}]}),
            )?)
        };
        let work = |line: &str, ok: bool, changed: bool| -> Result<Work> {
            let mut work = Work::default();
            if changed {
                work.observe(&json!({"role":"assistant","tool_calls":[{"id":"w","function":{"name":"edit"}}]}))?;
            }
            work.observe(&json!({"role":"tool","tool_call_id":"s","content":format!("status: exit status: {}; timed_out: false; cancelled: false;\noutput",if ok{0}else{1})}))?;
            work.observe(&json!({"role":"assistant","tool_calls":[{"id":"s","function":{"name":"shell","arguments":{"command":line}}}]}))?;
            Ok(work)
        };
        for w in [
            Work::default(),
            work(cmd, false, false)?,
            work("pytest", true, false)?,
            work(cmd, true, true)?,
        ] {
            let mut goal = read(&path)?.unwrap();
            assert!(
                goal.apply_checkpoint(&path, propose(1, "done")?, w)?
                    .is_none()
            );
            assert_eq!(goal.latest.unwrap().status, "blocked");
            assert_eq!(goal.checklist.ready_ids(), [1]);
        }
        let mut goal = read(&path)?.unwrap();
        let both = serde_json::from_value(
            json!({"status":"active","evidence":"both","tasks":[{"id":1,"task":"a","status":"done","note":"passed"},{"id":2,"task":"b","status":"done","note":"passed"}]}),
        )?;
        assert!(
            goal.apply_checkpoint(&path, both, work(cmd, true, false)?)?
                .is_none()
        );
        assert_eq!(goal.checklist.ready_ids(), [1]);
        let mut goal = read(&path)?.unwrap();
        goal.continuous.pending_tests.insert("other".into());
        assert!(
            goal.apply_checkpoint(&path, propose(1, "done")?, work(cmd, true, false)?)?
                .is_none()
        );
        assert_eq!(goal.checklist.ready_ids(), [1]);
        let mut goal = read(&path)?.unwrap();
        let next = goal
            .apply_checkpoint(&path, propose(1, "done")?, work(cmd, true, false)?)?
            .unwrap();
        assert!(next.contains("pytest") && !next.contains(cmd));
        save(&path, &goal)?;
        assert_eq!(read(&path)?.unwrap().checklist.ready_ids(), [2]);
        assert!(run("test-for 1 cargo test").is_err());
        Ok(())
    }
    #[test]
    fn note_test_consumes_real_committed_exit_status() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dunce::canonicalize(dir.path())?;
        let session = new_session(&root)?;
        let run = |arg: &str| command(&root, &session, &root, Request::Command(arg), false);
        run("--paused --notes plan\n[\"a\",\"b\"]")?;
        run("test-for 1 python3 -m unittest probe")?;
        let path = console_sessions::metadata_path(&root, &session, "goals")?;

        let prompt = run("resume")?.1.unwrap().text;
        let command = "python3 -m unittest probe";
        fs::write(
            root.join("probe.py"),
            "import unittest, pathlib\nclass Smoke(unittest.TestCase):\n    def test_ready(self): self.assertTrue(pathlib.Path('ready').exists(), 'private output')\n",
        )?;

        let mut rows = Vec::new();
        for exit in [1, 0] {
            if exit == 0 {
                fs::write(root.join("ready"), "")?;
            }
            let result = std::process::Command::new("python3")
                .args(["-m", "unittest", "probe"])
                .current_dir(&root)
                .env_clear()
                .env("PATH", "/usr/bin:/bin")
                .env("HOME", &root)
                .env("PYTHONNOUSERSITE", "1")
                .output()?;
            assert_eq!(result.status.code(), Some(exit));
            let text = if exit == 1 {
                prompt.clone()
            } else {
                run("resume")?.1.unwrap().text
            };
            rows.extend([
                json!({"role":"user","content":text}),
                json!({"role":"assistant","tool_calls":[{"id":"a","function":{"name":"shell","arguments":json!({"command":command}).to_string()}}]}),
                json!({"role":"tool","tool_call_id":"a","content":format!("status: {}; timed_out: false; cancelled: false;\n{}",result.status,String::from_utf8_lossy(&result.stderr))}),
                json!({"role":"assistant","tool_calls":[{"id":"b","function":{"name":"read","arguments":"{}"}}]}),
                json!({"role":"tool","tool_call_id":"b","content":format!("read {exit}")}),
                json!({"role":"assistant","tool_calls":[{"id":"u","function":{"name":"update_goal","arguments":json!({"status":"active","evidence":format!("checked {exit}"),"tasks":[{"id":1,"task":"test","status":"done","note":format!("exit {exit}"),"depends_on":[]}]}).to_string()}}]}),
                json!({"role":"tool","tool_call_id":"u","content":i_services::goal::STAGED}),
                json!({"role":"assistant","tool_calls":[],"content":"done"}),
            ]);
            {
                let lock = SessionLock::acquire(&session)?;
                session_log::Writer::open(lock.path(), &root)?.commit(&rows, &Value::Null)?;
            }
            let dispatch = next(&root, &session, &root, true, Duration::ZERO, None)?;
            let saved = read(&path)?.unwrap();
            if exit == 1 {
                assert!(dispatch.is_none());
                assert_eq!(saved.checklist.ready_ids(), [1]);
                assert_eq!(saved.latest.unwrap().status, "blocked");
            } else {
                assert!(dispatch.is_some());
                assert_eq!(saved.checklist.ready_ids(), [2]);
                assert!(saved.continuous.pending_tests.is_empty());
            }
        }
        Ok(())
    }
    #[test]
    fn published_test_evidence_is_bound_and_not_manual() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dunce::canonicalize(dir.path())?;
        let session = new_session(&root)?;
        let run = |arg: &str| command(&root, &session, &root, Request::Command(arg), false);
        run("--paused original")?;
        let path = console_sessions::metadata_path(&root, &session, "goals")?;
        documents::append(&path, &read(&path)?.unwrap(), "test the app")?;
        let prompt = run("resume")?.1.unwrap().text;
        let command = "python3 -m unittest probe";
        fs::write(
            root.join("probe.py"),
            "import unittest, pathlib\nclass Smoke(unittest.TestCase):\n    def test_ready(self): self.assertTrue(pathlib.Path('ready').exists(), 'private output')\n",
        )?;
        let key = format!("{:x}", Sha256::digest(command));
        let attach = format!("evidence host 1 {key}");
        let mut rows = Vec::new();
        for exit in [1, 0] {
            if exit == 0 {
                fs::write(root.join("ready"), "")?;
            }
            let result = std::process::Command::new("python3")
                .args(["-m", "unittest", "probe"])
                .current_dir(&root)
                .env_clear()
                .env("PATH", "/usr/bin:/bin")
                .env("HOME", &root)
                .env("PYTHONNOUSERSITE", "1")
                .output()?;
            assert_eq!(result.status.code(), Some(exit));
            let text = if exit == 1 {
                prompt.clone()
            } else {
                saved(&root, &session)?.unwrap().prompt()
            };
            rows.extend([
                json!({"role":"user","content":text}),
                json!({"role":"assistant","tool_calls":[{"id":"a","function":{"name":"shell","arguments":json!({"command":command}).to_string()}}]}),
                json!({"role":"tool","tool_call_id":"a","content":format!("status: {}; timed_out: false; cancelled: false;\n{}",result.status,String::from_utf8_lossy(&result.stderr))}),
                json!({"role":"assistant","tool_calls":[{"id":"b","function":{"name":"read","arguments":"{}"}}]}),
                json!({"role":"tool","tool_call_id":"b","content":format!("read {exit}")}),
                json!({"role":"assistant","tool_calls":[{"id":"u","function":{"name":"update_goal","arguments":json!({"status":"active","evidence":format!("checked {exit}"),"tasks":[{"id":if exit==1{0}else{1},"task":"test","status":"in_progress","note":format!("exit {exit}"),"depends_on":[]}]}).to_string()}}]}),
                json!({"role":"tool","tool_call_id":"u","content":i_services::goal::STAGED}),
                json!({"role":"assistant","tool_calls":[],"content":"done"}),
            ]);
            {
                let lock = SessionLock::acquire(&session)?;
                session_log::Writer::open(lock.path(), &root)?.commit(&rows, &Value::Null)?;
            }
            assert!(run(&attach).is_err());
            next(&root, &session, &root, false, Duration::ZERO, None)?;
            let info = run("evidence host")
                .with_context(|| run("status").unwrap().0)?
                .0;
            assert!(!info.contains("private") && !info.contains("python3"));
            assert_eq!(
                serde_json::from_str::<Value>(&info)?["tests"][&key],
                exit == 0
            );
            assert!(run("evidence host 1 wrong").is_err());
            run(&attach)?;
            assert!(run(&attach).is_err());
            if exit == 1 {
                run(&format!(
                    "evidence report 1 in_progress {}",
                    json!({"location":"fake","test":key,"result":"pass","note":"manual"})
                ))?;
                assert!(run("evidence 1 done bypass").is_err());
                let page: Value = serde_json::from_str(&run("review")?.0)?;
                let row = &page["entries"][0];
                assert_eq!(row["report"]["source"], "manual");
                assert_eq!(row["failure_report"]["source"], "host_shell");
                assert_eq!(row["failure_report"]["result"], "fail");
                assert_eq!(row["failure_report"]["test"], key);
                assert!(!page.to_string().contains("private"));
            }
        }
        run("evidence 1 done reviewed")?;
        let log: Value = serde_json::from_str(&run("evidence list 1")?.0)?;
        assert_eq!(log["events"].as_array().unwrap().len(), 4);
        assert_eq!(log["events"][0]["report"]["source"], "host_shell");
        assert_eq!(log["events"][1]["report"]["source"], "manual");
        assert_eq!(log["events"][2]["report"]["completed_turns"], 2);
        Ok(())
    }

    #[test]
    fn split_replans_once_per_failed_report_even_after_archive() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dunce::canonicalize(dir.path())?;
        let session = new_session(&root)?;
        let run = |arg: &str| command(&root, &session, &root, Request::Command(arg), false);
        run("--paused original")?;
        run("append-doc alpha\nbeta")?;
        run("plan 1 0 0 offline")?;
        let path = console_sessions::metadata_path(&root, &session, "goals")?;
        let preview = || -> Result<Value> { Ok(serde_json::from_str(&run("plan split")?.0)?) };
        let apply = |v: &Value| format!("plan split 0 {}", v["confirm"].as_str().unwrap());
        run(&apply(&preview()?))?;
        let failure = r#"evidence report 1 in_progress {"test":"untrusted test","result":"fail","location":"local","note":"failed"}"#;
        run(failure)?;
        assert_eq!(preview()?["requirements"], json!([]));
        let mut goal = read(&path)?.unwrap();
        let mut rows = goal.checklist.active();
        for task in rows.as_array_mut().unwrap() {
            task["status"] = json!("done");
            task["note"] = json!("implemented");
        }
        goal.checklist = serde_json::from_value(rows)?;
        save(&path, &goal)?;
        let old = fs::read(&path)?;
        let page = preview()?;
        assert_eq!(page["requirements"], json!([1]));
        assert_eq!(page["tasks"][0]["failure_seq"], 1);
        assert_eq!(page["tasks"][1]["depends_on"], json!([3]));
        assert!(!page.to_string().contains("untrusted test"));
        run("evidence 1 blocked unavailable")?;
        assert!(run(&apply(&page)).is_err());
        assert_eq!(preview()?["requirements"], json!([]));
        run("evidence 1 todo available")?;
        assert!(run(&apply(&page)).is_err());
        assert_eq!(fs::read(&path)?, old);
        let next = preview()?;
        assert_eq!(next["tasks"][0]["failure_seq"], 1);
        assert!(run(&apply(&next))?.1.is_none());
        assert!(run("evidence 1 done premature").is_err());
        let mut goal = read(&path)?.unwrap();
        let forged: i_protocol::goal_tools::Update = serde_json::from_value(
            json!({"status":"active","evidence":"forged","tasks":[{"task":"fake","status":"todo","requirement_id":1,"failure_seq":99}]}),
        )?;
        assert!(forged.merge_native(&goal.checklist, 0).is_err());
        let edit: i_protocol::goal_tools::Update = serde_json::from_value(
            json!({"status":"active","evidence":"review","tasks":[{"id":3,"task":"renamed","status":"done","note":"fixed"},{"id":4,"task":"tested","status":"done","note":"checked"}]}),
        )?;
        goal.checklist = edit.merge_native(&goal.checklist, 0)?.0;
        assert_eq!(goal.checklist.active()[2]["failure_seq"], 1);
        let mut rows = goal.checklist.active();
        for id in 4..48 {
            rows.as_array_mut()
                .unwrap()
                .push(json!({"task":format!("step{id}"),"status":"done","note":"pass"}));
        }
        goal.checklist = serde_json::from_value(rows)?;
        save(&path, &goal)?;
        assert_eq!(preview()?["requirements"], json!([]));
        run("plan 2 2 0 offline")?;
        run(&apply(&preview()?))?;
        assert_eq!(read(&path)?.unwrap().checklist.archived(), 48);
        assert_eq!(preview()?["requirements"], json!([]));
        run(failure)?;
        let again = preview()?;
        assert_eq!(again["tasks"][0]["failure_seq"], 4);
        run(&failure.replace("fail", "pass"))?;
        assert!(run(&apply(&again)).is_err());
        assert_eq!(preview()?["requirements"], json!([]));
        run("evidence 1 done accepted")?;
        Ok(())
    }

    #[test]
    fn split_fits_whole_pairs_and_retains_deferred_priority() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dunce::canonicalize(dir.path())?;
        let session = new_session(&root)?;
        let run = |arg: &str| command(&root, &session, &root, Request::Command(arg), false);
        run("--paused original")?;
        run("append-doc normal\nurgent\nother")?;
        run("plan 1 2 0 normal")?;
        run("plan 2 0 0 urgent")?;
        run("plan 3 3 0 other")?;
        let path = console_sessions::metadata_path(&root, &session, "goals")?;
        let mut goal = read(&path)?.unwrap();
        documents::activate(&path, &mut goal)?;
        let rows: Vec<_> = (0..46)
            .map(|id| json!({"task":format!("step{id}"),"status":"todo"}))
            .collect();
        goal.checklist = serde_json::from_value(json!(rows))?;
        save(&path, &goal)?;
        let preview = || -> Result<Value> { Ok(serde_json::from_str(&run("plan split 0")?.0)?) };
        let old = fs::read(&path)?;
        let page = preview()?;
        assert_eq!(page["requirements"], json!([2]));
        assert_eq!(page["deferred"], json!([1, 3]));
        assert!(page.get("skipped").is_none());
        assert_eq!(page["retry_after"], 0);
        assert_eq!(fs::read(&path)?, old);
        let confirm = format!("plan split 0 {}", page["confirm"].as_str().unwrap());
        assert!(run(&confirm)?.1.is_none());
        let full = preview()?;
        assert_eq!(full["deferred"], json!([1, 3]));
        let seek: Value = serde_json::from_str(&run("plan split seek")?.0)?;
        assert_eq!(seek["deferred"], full["deferred"]);
        let queue: Value = serde_json::from_str(&run("plan split next")?.0)?;
        assert_eq!(queue["deferred"], json!([1]));
        assert_eq!(queue["priority"], 2);
        assert!(queue["continue_with"].is_null());
        let response = i_services::goal::tool_call(&session, "get_goal", &json!({"plan_after":0}))?;
        let candidates: Value = serde_json::from_str(response["output"].as_str().unwrap())?;
        assert_eq!(candidates["requirements"], json!([]));
        assert_eq!(candidates["deferred"], json!([1, 3]));
        assert_eq!(candidates["retry_after"], 0);
        assert_eq!(seek["split_after"], 0);
        assert_eq!(full["skipped"], json!({"2":"linked"}));
        assert_eq!(full["tasks"], json!([]));
        assert!(full.get("confirm").is_none());
        let old = fs::read(&path)?;
        assert!(run(&confirm).is_err());
        assert_eq!(fs::read(&path)?, old);
        let mut goal = read(&path)?.unwrap();
        let mut active = goal.checklist.active();
        assert_eq!(active[47]["depends_on"], json!([47]));
        for i in 0..2 {
            active[i]["status"] = json!("done");
            active[i]["note"] = json!("pass");
        }
        goal.checklist = serde_json::from_value(active)?;
        save(&path, &goal)?;
        let next = preview()?;
        assert_eq!(next["requirements"], json!([1]));
        assert_eq!(next["deferred"], json!([3]));
        run(&format!(
            "plan split 0 {}",
            next["confirm"].as_str().unwrap()
        ))?;
        let saved = read(&path)?.unwrap();
        assert_eq!(saved.checklist.archived(), 2);
        assert_eq!(saved.checklist.high(), 50);
        let mut bad = read(&path)?.unwrap();
        bad.checklist =
            serde_json::from_value(json!([{"task":"Implement requirement #3","status":"todo"}]))?;
        save(&path, &bad)?;
        assert!(preview().is_err());
        Ok(())
    }

    #[test]
    fn batch_multiple_gates_bind_confirmation_and_release_only_after_all_pass() -> Result<()> {
        for mode in ["parallel", "chain"] {
            let dir = tempfile::tempdir()?;
            let root = dunce::canonicalize(dir.path())?;
            let session = new_session(&root)?;
            let run = |arg: &str| command(&root, &session, &root, Request::Command(arg), false);
            let page = |arg: &str| -> Result<Value> { Ok(serde_json::from_str(&run(arg)?.0)?) };
            run("--paused original")?;
            run("append-doc ①授权；②预算；③主模型；④子模型")?;
            let cmd = format!("plan {mode} 3 4 1");
            let preview = page(&format!("{cmd} 1,2"))?;
            let token = preview["confirm"].as_str().unwrap();
            assert_eq!(preview["plans"][0]["extra_dependencies"], json!([2]));
            for bad in ["1,1", "1,0", "1,3", "1,", "0,2"] {
                assert!(run(&format!("{cmd} {bad}")).is_err());
            }
            assert!(run(&format!("{cmd} 1 {token}")).is_err());
            run(&format!("{cmd} 1,2 {token}"))?;
            run("evidence 1 done approved")?;
            run("evidence 2 blocked funds")?;
            assert_eq!(page("plan split 0")?["requirements"], json!([]));
            assert!(run("evidence 3 done premature").is_err());
            run("evidence 2 done funded")?;
            let expected = if mode == "parallel" {
                json!([3, 4])
            } else {
                json!([3])
            };
            assert_eq!(page("plan split 0")?["requirements"], expected);
            run("evidence 3 done checked")?;
            assert!(run("evidence 2 blocked revoked").is_err());
            assert_eq!(page("plan split 0")?["requirements"], json!([4]));
        }
        Ok(())
    }

    #[test]
    fn upstream_includes_unplanned_and_completed_prerequisites_in_id_order() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dunce::canonicalize(dir.path())?;
        let session = new_session(&root)?;
        let run = |arg: &str| command(&root, &session, &root, Request::Command(arg), false);
        let page = |arg: &str| -> Result<Value> { Ok(serde_json::from_str(&run(arg)?.0)?) };
        run("--paused original")?;
        run("append-doc first\nsecond\n3\n4\n5\n6\n7\n8\n9\n10\n11\n12")?;
        run("plan 12 1 11,2,3,4,5,6,7,8 pass")?;
        run("plan require 12 9,10")?;
        run("plan 2 0 1 indirect")?;
        run("plan 4 1 0 urgent")?;
        run("evidence 3 done accepted")?;
        let first = page("plan upstream 12 0")?;
        assert_eq!(first["upstream_of"], 12);
        assert_eq!(first["next"], 9);
        assert_eq!(first["entries"][0]["waiting_on_requirements"], json!([1]));
        assert_eq!(first["entries"][1]["evidence"], "accepted");
        assert_eq!(first["page_ready_ids"], json!([4, 5, 6, 7, 8, 9]));
        let last = page("plan upstream 12 9")?;
        assert_eq!(last["next"], Value::Null);
        assert_eq!(last["page_ready_ids"], json!([10, 11]));
        assert_eq!(page("plan upstream 4 0")?["entries"], json!([]));
        assert_eq!(page("plan upstream 1 0")?["entries"], json!([]));
        for bad in ["0 0", "13 0", "2 -1", "2 0 extra", "2"] {
            assert!(run(&format!("plan upstream {bad}")).is_err());
        }
        Ok(())
    }

    #[test]
    fn downstream_pages_merge_first_and_extra_edges_without_indirect_matches() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dunce::canonicalize(dir.path())?;
        let session = new_session(&root)?;
        let run = |arg: &str| command(&root, &session, &root, Request::Command(arg), false);
        let page = |arg: &str| -> Result<Value> { Ok(serde_json::from_str(&run(arg)?.0)?) };
        run("--paused original")?;
        run("append-doc first\nsecond\n3\n4\n5\n6\n7\n8\n9\n10\n11\n12\n13")?;
        for n in 3..=12 {
            let deps = if n % 2 == 0 { "1,2" } else { "2" };
            run(&format!("plan {n} 1 {deps} pass"))?;
        }
        run("plan 13 1 3 indirect")?;
        let first = page("plan downstream 2 0")?;
        assert_eq!(first["downstream_of"], 2);
        assert_eq!(first["next"], 10);
        assert_eq!(
            first["entries"][1]["waiting_on_requirements"],
            json!([1, 2])
        );
        assert_eq!(first["page_ready_ids"], json!([]));
        run("evidence 2 done ok")?;
        let last = page("plan downstream 2 10")?;
        assert_eq!(last["next"], Value::Null);
        assert_eq!(last["entries"].as_array().unwrap().len(), 2);
        assert_eq!(last["entries"][1]["waiting_on_requirements"], json!([1]));
        assert_eq!(last["page_ready_ids"], json!([11]));
        assert_eq!(page("plan downstream 13 0")?["entries"], json!([]));
        for bad in ["0 0", "14 0", "2 -1", "2 0 extra", "2"] {
            assert!(run(&format!("plan downstream {bad}")).is_err());
        }
        Ok(())
    }

    #[test]
    fn adding_edges_only_tightens_unstarted_plans() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dunce::canonicalize(dir.path())?;
        let session = new_session(&root)?;
        let run = |arg: &str| command(&root, &session, &root, Request::Command(arg), false);
        let page = |arg: &str| -> Result<Value> { Ok(serde_json::from_str(&run(arg)?.0)?) };
        run("--paused original")?;
        run("append-doc first\nsecond\nthird\nmerge\nsolo")?;
        run("plan 4 0 1 merge")?;
        run("plan 5 1 0 solo")?;
        run("evidence 1 done ok")?;
        let old = page("plan split 0")?;
        assert_eq!(old["requirements"], json!([4, 5]));
        run("plan require 4 2")?;
        for bad in ["4 0", "4 4", "4 3,1", "4 3,2", "4 3,3", "4", "3 2"] {
            assert!(run(&format!("plan require {bad}")).is_err());
        }
        assert_eq!(
            page("review 3")?["entries"][0]["plan"]["depends_on"],
            json!([1, 2])
        );
        run("plan require 4 3")?;
        run("plan require 5 2,3")?;
        let changes = page("plan dependencies 0")?;
        assert_eq!(changes["changes"].as_array().unwrap().len(), 3);
        assert_eq!(changes["changes"][2]["added"], json!([2, 3]));
        assert_eq!(page("plan changes 0")?["changes"], json!([]));
        assert!(
            run(&format!(
                "plan split 0 {}",
                old["confirm"].as_str().unwrap()
            ))
            .is_err()
        );
        assert_eq!(page("plan split 0")?["requirements"], json!([]));
        run("evidence 2 done ok")?;
        assert!(run("evidence 4 done early").is_err());
        assert_eq!(
            page("review 3")?["entries"][1]["waiting_on_requirements"],
            json!([3])
        );
        run("evidence 3 done ok")?;
        run("evidence 4 done ok")?;
        assert!(run("plan require 4 1").is_err());
        let preview = page("plan split 0")?;
        assert_eq!(preview["requirements"], json!([5]));
        run(&format!(
            "plan split 0 {}",
            preview["confirm"].as_str().unwrap()
        ))?;
        assert!(run("plan require 5 1").is_err());
        Ok(())
    }

    #[test]
    fn priority_changes_are_atomic_and_never_clear_prerequisites() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dunce::canonicalize(dir.path())?;
        let session = new_session(&root)?;
        let run = |arg: &str| command(&root, &session, &root, Request::Command(arg), false);
        let page = |arg: &str| -> Result<Value> { Ok(serde_json::from_str(&run(arg)?.0)?) };
        run("--paused original")?;
        run("append-doc first\nsecond\nmerge")?;
        run("plan 1 1 0 first")?;
        run("plan 2 3 0 second")?;
        run("plan 3 3 1,2 merge")?;
        let path = console_sessions::metadata_path(&root, &session, "goals")?;
        let old = fs::read(&path)?;
        assert_eq!(page("plan changes 0")?["changes"], json!([]));
        assert!(run("plan changes -1").is_err());
        let before = page("plan split 0")?;
        assert_eq!(before["requirements"], json!([1, 2]));
        run("plan priority 2 3 0")?;
        run("plan priority 3 3 0")?;
        for bad in ["2 3 1", "2 0 0", "2 0 4", "4 0 1", "2 0 1 extra", "2 0"] {
            assert!(run(&format!("plan priority {bad}")).is_err());
        }
        assert!(
            run(&format!(
                "plan split 0 {}",
                before["confirm"].as_str().unwrap()
            ))
            .is_err()
        );
        assert_eq!(page("plan split 0")?["requirements"], json!([2, 1]));
        assert!(run("evidence 3 done early").is_err());
        run("evidence 2 done checked")?;
        assert!(run("plan priority 2 0 1").is_err());
        assert!(run("evidence 3 done early").is_err());
        for n in 0..9 {
            run(&format!("plan priority 3 {} {}", n % 2, 1 - n % 2))?;
        }
        let history = page("plan changes 0")?;
        assert_eq!(history["changes"].as_array().unwrap().len(), 8);
        assert_eq!(history["changes"][0]["entry"], 2);
        assert_eq!(history["changes"][0]["from"], 3);
        assert_eq!(history["changes"][0]["to"], 0);
        let last = page(&format!("plan changes {}", history["next"]))?;
        assert_eq!(last["changes"].as_array().unwrap().len(), 3);
        assert!(last["next"].is_null());
        assert_eq!(fs::read(path)?, old);
        Ok(())
    }

    #[test]
    fn numbered_graph_preserves_absolute_edges_and_requires_confirmation() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dunce::canonicalize(dir.path())?;
        let session = new_session(&root)?;
        let run = |arg: &str| command(&root, &session, &root, Request::Command(arg), false);
        let page = |arg: &str| -> Result<Value> { Ok(serde_json::from_str(&run(arg)?.0)?) };
        run("--paused ①无前置：注册；②依赖 1：评估；③After 1,2: route")?;
        let cmd = "plan graph 1 3 0";
        let preview = page(cmd)?;
        assert_eq!(preview["plans"][2]["extra_dependencies"], json!([2]));
        assert_eq!(preview["plans"][2]["acceptance"], "route");
        assert_eq!(page("plan split 0")?["requirements"], json!([]));
        run(&format!("{cmd} {}", preview["confirm"].as_str().unwrap()))?;
        run("evidence 1 done registered")?;
        assert!(run("evidence 3 done early").is_err());
        run("append-doc （1）依赖 2：新增；（2）无前置：检查")?;
        assert_eq!(page("plan graph 4 5 1")?["plans"][0]["after"], 2);
        run("append-doc 1、No dependencies: independent\n2、After 7: self\n③④无前置：重复")?;
        assert_eq!(page("plan graph 6 6 1")?["plans"][0]["after"], 0);
        for id in 7..=8 {
            assert!(run(&format!("plan graph {id} {id} 1")).is_err());
        }
        Ok(())
    }

    #[test]
    fn goal_auto_recognizes_only_unambiguous_requirement_sentences() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dunce::canonicalize(dir.path())?;
        let session = new_session(&root)?;
        let run = |arg: &str| command(&root, &session, &root, Request::Command(arg), false);
        let page = |arg: &str| -> Result<Value> { Ok(serde_json::from_str(&run(arg)?.0)?) };
        run("--paused original")?;
        run(
            "append-doc 无前置：注册\nNo dependencies: catalog\n①需求 1 和 2 验收通过后，再验证：路由\nAfter requirements 1 and 2 pass, test: routing\n需求3、4完成后，汇总\nAfter requirement 4 passes, report\n需求 2 验收通过后，再验证\n需求 1 或 2 完成后，危险",
        )?;
        let preview = page("plan auto 0 2")?;
        assert_eq!(preview["plans"].as_array().unwrap().len(), 7);
        assert_eq!(preview["plans"][2]["acceptance"], "再验证：路由");
        assert_eq!(preview["plans"][3]["acceptance"], "test: routing");
        assert_eq!(preview["plans"][4]["extra_dependencies"], json!([4]));
        assert_eq!(preview["plans"][5]["after"], 4);
        assert_eq!(preview["plans"][6]["after"], 2);
        assert_eq!(preview["skipped"]["8"], "needs_explicit_dependencies");
        assert!(run("plan graph 3 4 2").is_err());
        assert!(
            page("plan split 0")?["requirements"]
                .as_array()
                .unwrap()
                .is_empty()
        );
        run(&format!(
            "plan auto 0 2 {}",
            preview["confirm"].as_str().unwrap()
        ))?;
        run("evidence 1 done approved")?;
        assert!(run("evidence 3 done premature").is_err());
        run("evidence 2 done reviewed")?;
        assert_eq!(page("plan split 0")?["requirements"], json!([3, 4, 7]));
        run(
            "append-doc 需求 0 完成后，错误\n需求 1和1 完成后，重复\n需求 20 完成后，未来\n任务 1 完成后，编号不明\n需求 1 完成后，\nAfter requirements 1 or 2 pass, no\nAfter requirement 1 fails, no\n需求 -1 完成后，错误",
        )?;
        let invalid = page("plan auto 8 2")?;
        assert_eq!(invalid["plans"], json!([]));
        assert!(invalid["confirm"].is_null());
        assert_eq!(invalid["skipped"].as_object().unwrap().len(), 8);
        Ok(())
    }

    #[test]
    fn goal_auto_plans_only_explicit_unstarted_rows() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dunce::canonicalize(dir.path())?;
        let session = new_session(&root)?;
        let run = |arg: &str| command(&root, &session, &root, Request::Command(arg), false);
        let page = |arg: &str| -> Result<Value> { Ok(serde_json::from_str(&run(arg)?.0)?) };
        run("--paused original")?;
        run(
            "append-doc heading\n无前置：注册\nNo dependencies: catalog\nAfter 2,3: merge\nAfter 8: future\nAfter 2: started\nAfter 3: planned\nAfter 4: final\nnotes",
        )?;
        run("plan 7 0 3 fixed")?;
        run("evidence 6 blocked waiting")?;
        let path = console_sessions::metadata_path(&root, &session, "goals")?;
        let goal = read(&path)?.unwrap();
        let db = path.with_extension(format!(
            "requirements-{}.sqlite",
            documents::binding(&path, &goal)?
        ));
        let before = (fs::read(&path)?, fs::read(&db)?);
        let preview = page("plan auto 0 1")?;
        assert_eq!(preview["next"], 8);
        assert_eq!(
            preview["skipped"],
            json!({"1":"needs_explicit_dependencies","5":"needs_explicit_dependencies","6":"started","7":"planned"})
        );
        assert_eq!(preview["plans"].as_array().unwrap().len(), 4);
        assert_eq!(preview["plans"][2]["extra_dependencies"], json!([3]));
        assert_eq!(preview["plans"][2]["acceptance"], "merge");
        let token = preview["confirm"].as_str().unwrap();
        assert!(page("plan auto 8 1")?["confirm"].is_null());
        assert_eq!((fs::read(&path)?, fs::read(&db)?), before);
        for bad in [
            "auto -1 1",
            "auto 0 4",
            "auto 0",
            "auto 0 1 x y",
            "auto 8 1 bogus",
        ] {
            assert!(run(&format!("plan {bad}")).is_err());
        }
        assert!(run(&format!("plan auto 0 2 {token}")).is_err());
        run("append-doc 无前置：独立")?;
        assert!(run(&format!("plan auto 0 1 {token}")).is_err());
        assert!(
            page("plan split 0")?["requirements"]
                .as_array()
                .unwrap()
                .is_empty()
        );
        let fresh = page("plan auto 0 1")?;
        let confirm = format!("plan auto 0 1 {}", fresh["confirm"].as_str().unwrap());
        assert!(run(&confirm)?.1.is_none());
        assert!(run(&confirm).is_err());
        assert_eq!(page("plan split 0")?["requirements"], json!([2, 3]));
        run("evidence 2 done registered")?;
        assert!(run("evidence 4 done premature").is_err());
        run("evidence 3 done catalogued")?;
        assert_eq!(page("plan split 0")?["requirements"], json!([7, 4]));
        let tail = page("plan auto 8 2")?;
        assert!(tail["next"].is_null());
        assert_eq!(tail["plans"][0]["id"], 10);
        assert_eq!(fs::read(path)?, before.0);
        Ok(())
    }

    #[test]
    fn explicit_edges_preview_a_mixed_graph_without_guessing() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dunce::canonicalize(dir.path())?;
        let session = new_session(&root)?;
        let run = |arg: &str| command(&root, &session, &root, Request::Command(arg), false);
        let page = |arg: &str| -> Result<Value> { Ok(serde_json::from_str(&run(arg)?.0)?) };
        run("--paused original")?;
        run(
            "append-doc 无前置：注册\nNo dependencies: catalog\n依赖 1：授权\nAfter 3,2: route\n依赖 2：测速",
        )?;
        let cmd = "plan graph 1 5 1";
        let preview = page(cmd)?;
        let token = preview["confirm"].as_str().unwrap();
        assert_eq!(preview["plans"][3]["after"], 3);
        assert_eq!(preview["plans"][3]["extra_dependencies"], json!([2]));
        assert_eq!(preview["plans"][3]["acceptance"], "route");
        assert_eq!(preview["plans"][4]["acceptance"], "测速");
        assert_eq!(page("plan split 0")?["requirements"], json!([]));
        assert!(run(&format!("plan graph 1 5 2 {token}")).is_err());
        run(&format!("{cmd} {token}"))?;
        assert!(run(&format!("{cmd} {token}")).is_err());
        assert_eq!(page("plan split 0")?["requirements"], json!([1, 2]));
        run("evidence 1 blocked unavailable")?;
        run("evidence 2 done catalogued")?;
        assert_eq!(page("plan split 0")?["requirements"], json!([5]));
        assert!(run("evidence 4 done premature").is_err());
        run("evidence 1 done registered")?;
        run("evidence 3 done approved")?;
        assert_eq!(page("plan split 0")?["requirements"], json!([4, 5]));
        run(
            "append-doc After 1: valid\nunknown: ambiguous\n依赖 8：自己\nAfter 0: implicit\n依赖 1,1：重复\nAfter 1:",
        )?;
        assert!(run("plan graph 6 7 0").is_err());
        for id in 7..=11 {
            assert!(run(&format!("plan graph {id} {id} 0")).is_err());
        }
        assert_eq!(page("plan graph 6 6 0")?["plans"][0]["after"], 1);
        Ok(())
    }

    #[test]
    fn join_plan_requires_every_branch_before_merge() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dunce::canonicalize(dir.path())?;
        let session = new_session(&root)?;
        let run = |arg: &str| command(&root, &session, &root, Request::Command(arg), false);
        let page = |arg: &str| -> Result<Value> { Ok(serde_json::from_str(&run(arg)?.0)?) };
        run("--paused original")?;
        run("append-doc ①授权；②预算；③主模型；④子模型；⑤监控；⑥汇总")?;
        let cmd = "plan join 3 6 1 1,2";
        let preview = page(cmd)?;
        let token = preview["confirm"].as_str().unwrap();
        for branch in &preview["plans"].as_array().unwrap()[..3] {
            assert_eq!(branch["after"], 1);
            assert_eq!(branch["extra_dependencies"], json!([2]));
        }
        assert_eq!(preview["plans"][3]["after"], 3);
        assert_eq!(preview["plans"][3]["extra_dependencies"], json!([4, 5]));
        assert!(run("plan join 3 4 1 0").is_err());
        assert!(run(&format!("plan parallel 3 6 1 1,2 {token}")).is_err());
        assert!(run(&format!("plan join 3 6 1 1 {token}")).is_err());
        run(&format!("{cmd} {token}"))?;
        assert!(run(&format!("{cmd} {token}")).is_err());
        run("evidence 1 done approved")?;
        assert_eq!(page("plan split 0")?["requirements"], json!([]));
        run("evidence 2 done funded")?;
        assert_eq!(page("plan split 0")?["requirements"], json!([3, 4, 5]));
        run("evidence 4 blocked offline")?;
        run("evidence 3 done checked")?;
        run("evidence 5 done checked")?;
        assert!(run("evidence 6 done premature").is_err());
        assert_eq!(page("plan split 0")?["skipped"]["6"], json!([4]));
        run("evidence 4 done recovered")?;
        assert_eq!(page("plan split 0")?["requirements"], json!([6]));
        Ok(())
    }

    #[test]
    fn parallel_plan_shares_one_gate_and_isolates_blocked_siblings() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dunce::canonicalize(dir.path())?;
        let session = new_session(&root)?;
        let run = |arg: &str| command(&root, &session, &root, Request::Command(arg), false);
        let page = |arg: &str| -> Result<Value> { Ok(serde_json::from_str(&run(arg)?.0)?) };
        run("--paused original")?;
        run("append-doc ①准备；②注册；③计价；④用量；⑤汇总")?;
        let cmd = "plan parallel 2 4 1 1";
        let preview = page(cmd)?;
        let token = preview["confirm"].as_str().unwrap();
        assert_eq!(preview["plans"][2]["after"], 1);
        assert!(run(&format!("plan chain 2 4 1 1 {token}")).is_err());
        assert!(run(&format!("plan parallel 2 4 1 0 {token}")).is_err());
        assert!(run("plan parallel 2 4 1 2").is_err());
        let single = page("plan parallel 2 2 1 1")?;
        assert_ne!(single["confirm"], page("plan chain 2 2 1 1")?["confirm"]);
        run(&format!("{cmd} {token}"))?;
        run("plan 5 0 2,3,4 aggregate")?;
        let ready = || -> Result<Value> { Ok(page("plan split 0")?["requirements"].clone()) };
        assert_eq!(ready()?, json!([]));
        assert!(run("evidence 4 done premature").is_err());
        run("evidence 1 done prepared")?;
        assert_eq!(ready()?, json!([2, 3, 4]));
        run("evidence 2 blocked unavailable")?;
        assert_eq!(
            page("review")?["entries"][4]["waiting_on_requirements"],
            json!([2, 3, 4])
        );
        assert_eq!(ready()?, json!([3, 4]));
        run("evidence 4 done checked")?;
        run("evidence 3 done checked")?;
        assert_eq!(
            page("review")?["entries"][4]["waiting_on_requirements"],
            json!([2])
        );
        assert!(run("evidence 5 done premature").is_err());
        run("evidence 2 done restored")?;
        assert_eq!(ready()?, json!([5]));
        Ok(())
    }

    #[test]
    fn chain_preview_requires_fresh_confirmation_and_atomic_dependencies() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dunce::canonicalize(dir.path())?;
        let session = new_session(&root)?;
        let run = |arg: &str| command(&root, &session, &root, Request::Command(arg), false);
        let page = |arg: &str| -> Result<Value> { Ok(serde_json::from_str(&run(arg)?.0)?) };
        run("--paused original")?;
        run("append-doc ①注册；②评估；③路由")?;
        let path = console_sessions::metadata_path(&root, &session, "goals")?;
        let old = fs::read(&path)?;
        let cmd = "plan chain 1 3 2 0";
        let draft = page(cmd)?;
        assert_eq!(draft["plans"][1]["acceptance"], "②评估；");
        assert_eq!(draft["plans"][2]["after"], 2);
        assert!(page("review")?["entries"][0]["plan"].is_null());
        let apply = format!("{cmd} {}", draft["confirm"].as_str().unwrap());
        assert!(command(&root, &session, &root, Request::Command(&apply), true).is_err());
        assert!(run(&apply.replace("3 2 0", "3 1 0")).is_err());
        run("append-doc delta\nepsilon")?;
        assert!(run(&apply).is_err());
        for bad in [
            "1 4 2 0",
            "1 9 2 0",
            "1 3 4 0",
            "1 3 0 1",
            "1 3 0 -1",
            "3 1 1 0",
            "1 3 0",
            "4 6 1 0",
            "1 3 1 0 x y",
        ] {
            assert!(run(&format!("plan chain {bad}")).is_err(), "{bad}");
        }
        let accept = |arg: &str| -> Result<String> {
            Ok(format!("{arg} {}", page(arg)?["confirm"].as_str().unwrap()))
        };
        let fresh = accept(cmd)?;
        run(&fresh)?;
        assert!(run(&fresh).is_err());
        let next = accept("plan chain 4 5 1 3")?;
        run("plan 5 0 0 independent")?;
        assert!(run(&next).is_err());
        let rows = page("review")?;
        assert_eq!(rows["entries"][1]["plan"]["depends_on"], json!([1]));
        assert_eq!(rows["entries"][2]["plan"]["priority"], 2);
        assert!(rows["entries"][3]["plan"].is_null());
        assert_eq!(rows["entries"][4]["plan"]["acceptance"], "independent");
        assert_eq!(page("plan split 0")?["requirements"], json!([5, 1]));
        run(&format!("append-doc {}", "x".repeat(2049)))?;
        assert!(run("plan chain 6 6 0 0").is_err());
        assert!(run("plan chain 7 7 0 0").is_err());
        assert_eq!(fs::read(path)?, old);
        Ok(())
    }

    #[test]
    fn planned_split_is_reviewed_stable_and_never_resumes() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dunce::canonicalize(dir.path())?;
        let session = new_session(&root)?;
        let run = |arg: &str| command(&root, &session, &root, Request::Command(arg), false);
        run("--paused original")?;
        run("append-doc alpha\nbeta\ngamma\njust a heading")?;
        run("plan 1 2 0 alpha-test")?;
        run("plan 2 0 1 beta-test")?;
        run("plan 3 1 0 gamma-test")?;
        let path = console_sessions::metadata_path(&root, &session, "goals")?;
        let old = fs::read(&path)?;
        let preview = || -> Result<Value> { Ok(serde_json::from_str(&run("plan split 0")?.0)?) };
        let first = preview()?;
        assert_eq!(first["requirements"], json!([3, 1]));
        assert_eq!(first["skipped"], json!({"2":[1],"4":"unplanned"}));
        assert_eq!(fs::read(&path)?, old);
        let apply = |v: &Value| format!("plan split 0 {}", v["confirm"].as_str().unwrap());
        assert!(
            command(
                &root,
                &session,
                &root,
                Request::Command(&apply(&first)),
                true
            )
            .is_err()
        );
        run("evidence 3 blocked offline")?;
        assert!(run(&apply(&first)).is_err());
        assert_eq!(fs::read(&path)?, old);
        let second = preview()?;
        assert_eq!(second["requirements"], json!([1]));
        assert!(run(&apply(&second))?.1.is_none());
        let saved = fs::read(&path)?;
        assert!(run(&apply(&second)).is_err());
        assert_eq!(fs::read(&path)?, saved);
        let goal = read(&path)?.unwrap();
        assert_eq!(goal.checklist.ready_ids(), [1]);
        assert_eq!(goal.checklist.active()[1]["depends_on"], json!([1]));
        assert_eq!(goal.checklist.active()[1]["requirement_id"], 1);
        assert_eq!(goal.turn(), 1);
        assert!(goal.progress.evidence.is_empty());
        assert_eq!(preview()?["requirements"], json!([]));
        run("evidence 1 done accepted")?;
        let next = preview()?;
        assert_eq!(next["skipped"]["1"], "done");
        assert_eq!(next["requirements"], json!([2]));
        run(&apply(&next))?;
        assert_eq!(
            read(&path)?.unwrap().checklist.active()[3]["depends_on"],
            json!([3])
        );
        run("evidence 3 in_progress manually-started")?;
        assert_eq!(preview()?["skipped"]["3"], "in_progress");
        Ok(())
    }

    #[test]
    fn split_skips_frozen_requirements_and_rejects_damaged_history() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dunce::canonicalize(dir.path())?;
        let session = new_session(&root)?;
        let run = |arg: &str| command(&root, &session, &root, Request::Command(arg), false);
        run("--paused original")?;
        assert!(run("plan split 0").is_err());
        run("append-doc alpha\nbeta\ngamma")?;
        run("plan 1 1 0 first")?;
        run("plan 2 1 0 second")?;
        let path = console_sessions::metadata_path(&root, &session, "goals")?;
        let mut goal = read(&path)?.unwrap();
        documents::activate(&path, &mut goal)?;
        let mut rows: Vec<_> = (0..48)
            .map(|id| json!({"task":format!("step{id}"),"status":"done","note":"pass"}))
            .collect();
        rows[0]["requirement_id"] = json!(1);
        goal.checklist = serde_json::from_value(json!(rows))?;
        save(&path, &goal)?;
        let preview = || -> Result<Value> { Ok(serde_json::from_str(&run("plan split")?.0)?) };
        let page = preview()?;
        assert_eq!(page["requirements"], json!([2]));
        run(&format!(
            "plan split 0 {}",
            page["confirm"].as_str().unwrap()
        ))?;
        let goal = read(&path)?.unwrap();
        assert_eq!(goal.checklist.archived(), 48);
        assert_eq!(goal.checklist.ready_ids(), [49]);
        assert_eq!(
            preview()?["skipped"],
            json!({"1":"archived","2":"linked","3":"unplanned"})
        );
        assert_eq!(preview()?["requirements"], json!([]));
        let old = fs::read(&path)?;
        fs::write(
            path.with_extension(format!(
                "milestones-{}.page",
                goal.checklist.head().unwrap()
            )),
            b"{}",
        )?;
        assert!(preview().is_err());
        assert_eq!(old, fs::read(&path)?);
        Ok(())
    }

    #[test]
    fn goal_next_split_respects_priority_across_empty_windows() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dunce::canonicalize(dir.path())?;
        let session = new_session(&root)?;
        let run = |arg: &str| command(&root, &session, &root, Request::Command(arg), false);
        let page = |arg: &str| -> Result<Value> { Ok(serde_json::from_str(&run(arg)?.0)?) };
        run("--paused original")?;
        run(&format!("append-doc {}", "row\n".repeat(68)))?;
        for id in 2..=65 {
            run(&format!("plan {id} 0 1 wait"))?;
        }
        run("plan 1 2 0 base")?;
        run("plan 66 0 0 urgent")?;
        let path = console_sessions::metadata_path(&root, &session, "goals")?;
        let before = fs::read(&path)?;
        let first = page("plan split next")?;
        assert_eq!(first["scanned_pages"], 8);
        assert_eq!(first["continue_with"], "/goal plan split next p0 65");
        assert!(first["confirm"].is_null());
        let urgent = page("plan split next p0 65")?;
        assert_eq!(urgent["requirements"], json!([66]));
        assert!(urgent["continue_with"].is_null());
        let token = urgent["confirm"].as_str().unwrap();
        for bad in ["p4 0", "p0 -1", "p0 65 confirm", "9"] {
            assert!(run(&format!("plan split next {bad}")).is_err());
        }
        assert_eq!(fs::read(&path)?, before);
        assert!(run(&format!("plan split p0 65 {token}"))?.1.is_none());
        let lower = page("plan split next p0 65")?;
        assert_eq!(lower["requirements"], json!([1]));
        assert_eq!(lower["priority"], 2);
        assert_eq!(lower["split_after"], 0);
        assert_eq!(lower["scanned_pages"], 3);
        assert!(page("plan split next p3 0")?["continue_with"].is_null());
        run("plan 67 0 1 wait")?;
        run("plan 68 0 1 wait")?;
        assert_eq!(
            page("plan split next p0 4")?["continue_with"],
            "/goal plan split next p1 0"
        );
        Ok(())
    }

    #[test]
    fn native_plan_cursor_skips_stalled_windows_without_granting_a_split() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dunce::canonicalize(dir.path())?;
        let session = new_session(&root)?;
        let run = |arg: &str| command(&root, &session, &root, Request::Command(arg), false);
        let query = |args: Value| -> Result<Value> {
            let response = i_services::goal::tool_call(&session, "get_goal", &args)?;
            Ok(serde_json::from_str(response["output"].as_str().unwrap())?)
        };
        run("--paused original")?;
        assert!(query(json!({"plan_after":0})).is_err());
        run(&format!("append-doc {}", "private_body\n".repeat(102)))?;
        for id in 2..=65 {
            run(&format!("plan {id} 0 1 wait"))?;
        }
        run("plan 100 2 0 private_acceptance")?;
        run("plan 101 0 0 urgent")?;
        run("plan 102 0 1,100 gated")?;
        run("resume")?;
        let path = console_sessions::metadata_path(&root, &session, "goals")?;
        let before = fs::read(&path)?;
        let first = query(json!({"plan_after":0}))?;
        assert_eq!(
            first,
            json!({"version":1,"requirements":[],"next":65,"scanned_pages":8,"deferred":[]})
        );
        let next = query(json!({"plan_after":first["next"]}))?;
        assert_eq!(
            next,
            json!({"version":1,"requirements":[101,100],"next":null,"scanned_pages":1,"deferred":[]})
        );
        assert!(read(&path)?.unwrap().prompt().contains("plan_after"));
        let urgent = query(json!({"plan_after":0,"plan_priority":0}))?;
        assert_eq!(
            urgent,
            json!({"version":1,"requirements":[],"next":65,"scanned_pages":8,"deferred":[],"priority":0})
        );
        let later = query(json!({"plan_after":urgent["next"],"plan_priority":0}))?;
        assert_eq!(
            later,
            json!({"version":1,"requirements":[101],"next":null,"scanned_pages":1,"deferred":[],"priority":0})
        );
        let lower = query(json!({"plan_after":0,"plan_priority":2}))?;
        assert_eq!(
            lower,
            json!({"version":1,"requirements":[100],"next":null,"scanned_pages":1,"deferred":[],"priority":2})
        );
        assert_eq!(
            query(json!({"plan_after":0,"plan_priority":3}))?["requirements"],
            json!([])
        );
        assert_eq!(
            i_services::goal::tool_schemas()[0]["function"]["parameters"]["properties"]["plan_priority"]
                ["maximum"],
            3
        );
        assert!(read(&path)?.unwrap().prompt().contains("plan_priority"));
        assert_eq!(
            i_services::goal::tool_schemas()[0]["function"]["parameters"]["properties"]["plan_after"]
                ["minimum"],
            0
        );
        for args in [
            json!({"plan_after":-1}),
            json!({"plan_after":0,"plan_priority":4}),
            json!({"plan_after":0,"plan_priority":null}),
            json!({"plan_after":0,"plan_priority":0,"review_priority":0}),
            json!({"plan_priority":0}),
            json!({"plan_after":null}),
            json!({"plan_after":0,"review_after":0}),
            json!({"plan_after":0,"confirm":"x"}),
        ] {
            assert!(query(args).is_err());
        }
        run("evidence 101 blocked wait")?;
        assert_eq!(
            query(json!({"plan_after":65,"plan_priority":0}))?["requirements"],
            json!([])
        );
        assert_eq!(
            query(json!({"plan_after":65}))?["requirements"],
            json!([100])
        );
        run("append-doc unpublished")?;
        assert!(query(json!({"plan_after":65})).is_err());
        assert_eq!(fs::read(&path)?, before);
        Ok(())
    }

    #[test]
    fn goal_deferred_pair_uses_completed_slots_before_and_after_archiving() -> Result<()> {
        for archive_now in [true, false] {
            let dir = tempfile::tempdir()?;
            let root = dunce::canonicalize(dir.path())?;
            let session = new_session(&root)?;
            let run = |arg: &str| command(&root, &session, &root, Request::Command(arg), false);
            run("--paused original")?;
            run("append-doc independent")?;
            run("plan 1 0 0 local")?;
            run("resume")?;
            let path = console_sessions::metadata_path(&root, &session, "goals")?;
            let mut goal = read(&path)?.unwrap();
            let apply = |goal: &mut Goal, tasks: Vec<Value>, evidence: &str| -> Result<_> {
                let mut work = Work::default();
                work.observe(&json!({"role":"tool","tool_call_id":"a","content":evidence}))?;
                work.observe(&json!({"role":"assistant","tool_calls":[{"id":"a","function":{"name":"read","arguments":"{}"}}]}))?;
                let update = serde_json::from_value(
                    json!({"status":"active","evidence":evidence,"tasks":tasks}),
                )?;
                goal.apply_checkpoint(&path, update, work)
            };
            let waiting =
                |id| json!({"task":format!("check{id}"),"status":"blocked","note":"wait"});
            let done = |id| json!({"id":id,"task":format!("check{id}"),"status":"done","note":"offline check passed with evidence"});
            assert!(apply(&mut goal, (1..=48).map(waiting).collect(), "waiting")?.is_none());
            assert!(apply(&mut goal, vec![done(1)], "first verified")?.is_none());
            save(&path, &goal)?;
            let mut goal = read(&path)?.unwrap();
            let mut changes = vec![done(2)];
            if archive_now {
                let mut extra = waiting(49);
                extra["note"] = json!("waiting".repeat(32));
                changes.extend([done(3), extra]);
            }
            let old_size = serde_json::to_vec(&goal.checklist)?.len();
            let prompt = apply(&mut goal, changes, "verified remainder")?;
            assert!(serde_json::to_vec(&goal.checklist)?.len() >= old_size);
            assert_eq!(goal.checklist.archived(), if archive_now { 3 } else { 0 });
            assert!(prompt.is_some(), "archive_now={archive_now}");
            assert_eq!(goal.turn(), 2);
            assert!(goal.checklist.ready_ids().is_empty());
            save(&path, &goal)?;
            let before = fs::read(&path)?;
            let page: Value = serde_json::from_str(&run("plan split next")?.0)?;
            assert_eq!(page["requirements"], json!([1]));
            assert_eq!(before, fs::read(&path)?);
            let confirm = format!("plan split p0 0 {}", page["confirm"].as_str().unwrap());
            assert!(run(&confirm)?.1.is_none());
            assert!(run(&confirm).is_err());
            let committed = read(&path)?.unwrap();
            assert_eq!(
                committed.checklist.archived(),
                if archive_now { 3 } else { 2 }
            );
            assert_eq!(
                committed.checklist.ready_ids(),
                vec![goal.checklist.high() + 1]
            );
            i_services::goal::archive::verify(&path, &committed.checklist, true)?;
            assert!(!documents::reviewed(&path, &committed)?);
        }
        Ok(())
    }

    #[test]
    fn goal_rechecks_deferred_deep_work_once_after_capacity_returns() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dunce::canonicalize(dir.path())?;
        let session = new_session(&root)?;
        let run = |arg: &str| command(&root, &session, &root, Request::Command(arg), false);
        run("--paused original")?;
        run(&format!("append-doc {}", "row\n".repeat(80)))?;
        for id in 2..80 {
            run(&format!("plan {id} 0 1 wait"))?;
        }
        run("plan 80 0 0 independent")?;
        run("resume")?;
        let path = console_sessions::metadata_path(&root, &session, "goals")?;
        let mut goal = read(&path)?.unwrap();
        let before = fs::read(&path)?;
        let apply = |goal: &mut Goal, id: usize, n: usize, status: &str| -> Result<_> {
            let mut work = Work::default();
            work.observe(
                &json!({"role":"tool","tool_call_id":"a","content":format!("offline {n}")}),
            )?;
            work.observe(&json!({"role":"assistant","tool_calls":[{"id":"a","function":{"name":"read","arguments":"{}"}}]}))?;
            goal.apply_checkpoint(&path,serde_json::from_value(json!({"status":status,"evidence":format!("verified {n}"),"tasks":[{"id":id,"task":"wait","status":"blocked","note":"x".repeat(n)}]}))?,work)
        };
        assert!(apply(&mut goal, 0, 8000, "active")?.is_none());
        let saved = serde_json::to_vec(&goal)?;
        let mut restarted: Goal = serde_json::from_slice(&saved)?;
        assert!(apply(&mut restarted, 1, 8000, "active")?.is_none());
        assert!(apply(&mut restarted, 1, 7999, "active")?.is_none());
        assert!(apply(&mut restarted, 1, 50, "active")?.is_some());
        assert_eq!(restarted.turn(), 2);
        assert_eq!(restarted.checklist.high(), 1);
        assert!(apply(&mut restarted, 1, 20, "active")?.is_none());
        let mut stopped: Goal = serde_json::from_slice(&saved)?;
        assert!(apply(&mut stopped, 1, 40, "blocked")?.is_none());
        run("evidence 80 blocked offline")?;
        let mut changed: Goal = serde_json::from_slice(&saved)?;
        assert!(apply(&mut changed, 1, 30, "active")?.is_none());
        assert_eq!(changed.turn(), 1);
        assert_eq!(fs::read(&path)?, before);
        Ok(())
    }

    #[test]
    fn stalled_checklist_replans_independent_published_work_only() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dunce::canonicalize(dir.path())?;
        let session = new_session(&root)?;
        let run = |arg: &str| command(&root, &session, &root, Request::Command(arg), false);
        run("--paused original")?;
        run(&format!(
            "append-doc offline\nwaiting\na\nb\nc\nd\ne\nf\nlocal\n{}deep",
            "unplanned\n".repeat(90)
        ))?;
        run("plan 1 0 0 network")?;
        run("plan 2 0 1 remote")?;
        run("plan 9 2 0 local")?;
        run("resume")?;
        let path = console_sessions::metadata_path(&root, &session, "goals")?;
        let before = fs::read(&path)?;
        let attempt = |status: &str, observed: bool, full: bool| -> Result<_> {
            let mut goal = read(&path)?.unwrap();
            if full {
                let mut rows = vec![json!({"task":"connect","requirement_id":1,"status":"todo"})];
                rows.extend((2..=48).map(
                    |id| json!({"task":format!("wait{id}"),"status":"todo","depends_on":[1]}),
                ));
                goal.checklist = serde_json::from_value(json!(rows))?;
            }
            let mut work = Work::default();
            if observed {
                work.observe(&json!({"role":"tool","tool_call_id":"a","content":"offline"}))?;
                work.observe(&json!({"role":"assistant","tool_calls":[{"id":"a","function":{"name":"read","arguments":"{}"}}]}))?;
            }
            let update = serde_json::from_value(
                json!({"status":status,"evidence":"offline confirmed",
                "tasks":[{"id":usize::from(full),"task":"connect","requirement_id":1,"status":"blocked","note":"offline"}]}),
            )?;
            let result = goal.apply_checkpoint(&path, update, work)?;
            Ok((goal, result))
        };
        let checkpoint = |status: &str, observed: bool| attempt(status, observed, false);
        assert!(attempt("active", true, true)?.1.is_none());
        let (goal, result) = checkpoint("active", true)?;
        assert_eq!(result.as_deref(), Some(goal.prompt().as_str()));
        assert_eq!(goal.turn(), 2);
        assert_eq!(goal.checklist.high(), 1);
        assert!(goal.checklist.ready_ids().is_empty());
        assert!(!goal.done);
        let mut restarted: Goal = serde_json::from_slice(&serde_json::to_vec(&goal)?)?;
        let mut fresh = Work::default();
        fresh.observe(&json!({"role":"tool","tool_call_id":"b","content":"another result"}))?;
        fresh.observe(&json!({"role":"assistant","tool_calls":[{"id":"b","function":{"name":"read","arguments":"{}"}}]}))?;
        let unchanged = serde_json::from_value(
            json!({"status":"active","evidence":"new observation","tasks":[]}),
        )?;
        assert!(
            restarted
                .apply_checkpoint(&path, unchanged, fresh)?
                .is_none()
        );
        assert_eq!(restarted.turn(), 2);
        assert_eq!(restarted.latest.unwrap().status, "blocked");
        assert!(checkpoint("blocked", true)?.1.is_none());
        assert!(checkpoint("active", false)?.1.is_none());
        run("evidence 9 blocked waiting")?;
        assert!(checkpoint("active", true)?.1.is_none());
        for id in (10..90).step_by(10) {
            run(&format!("plan {id} 0 1 wait"))?;
        }
        run("plan 100 3 0 deep")?;
        let (deep, result) = checkpoint("active", true)?;
        assert_eq!(result.as_deref(), Some(deep.prompt().as_str()));
        assert_eq!(deep.checklist.high(), 1);
        assert_eq!(deep.turn(), 2);
        // A long queue of blocked plans must not hide another priority.
        run("plan 89 0 3,4 deep-dependent")?;
        for id in 11..89 {
            if id % 10 != 0 {
                run(&format!("plan {id} 0 1 wait"))?;
            }
        }
        assert!(checkpoint("active", true)?.1.is_some());
        run("evidence 100 blocked waiting")?;
        assert!(checkpoint("active", true)?.1.is_none());
        run("plan 99 1 0 independent")?;
        assert!(checkpoint("active", true)?.1.is_some());
        run("evidence 99 blocked waiting")?;
        assert!(checkpoint("active", true)?.1.is_none());
        // A newly planned root can sit beyond the ordinary p0 scan budget.
        run("plan 98 0 0 same-priority-independent")?;
        assert!(checkpoint("active", true)?.1.is_some());
        assert!(checkpoint("blocked", true)?.1.is_none());
        assert!(attempt("active", true, true)?.1.is_none());
        assert!(checkpoint("active", false)?.1.is_none());
        run("evidence 98 blocked unavailable")?;
        for id in 91..98 {
            run(&format!("plan {id} 0 0 offline"))?;
            run(&format!("evidence {id} blocked unavailable"))?;
        }
        run("plan 90 0 0 still-independent")?;
        assert!(checkpoint("active", true)?.1.is_some());
        run("evidence 90 blocked waiting")?;
        assert!(checkpoint("active", true)?.1.is_none());
        run("evidence 90 todo available")?;
        assert!(checkpoint("active", true)?.1.is_some());
        run("evidence 90 blocked unavailable")?;
        assert!(checkpoint("active", true)?.1.is_none());
        run("evidence 3 done passed")?;
        assert!(checkpoint("active", true)?.1.is_none());
        run("evidence 4 done passed")?;
        assert!(checkpoint("active", true)?.1.is_some());
        assert!(checkpoint("blocked", true)?.1.is_none());
        assert!(attempt("active", true, true)?.1.is_none());
        run("evidence 3 todo reopened")?;
        assert!(checkpoint("active", true)?.1.is_none());
        run("evidence 3 done rechecked")?;
        assert!(checkpoint("active", true)?.1.is_some());
        run("evidence 89 blocked unavailable")?;
        assert!(checkpoint("active", true)?.1.is_none());
        run("append-doc pending")?;
        run("plan 101 0 0 unpublished")?;
        assert!(checkpoint("active", true)?.1.is_none());
        assert_eq!(fs::read(&path)?, before);
        Ok(())
    }

    #[test]
    fn seek_skips_empty_windows_without_mutation_or_unbounded_scans() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dunce::canonicalize(dir.path())?;
        let session = new_session(&root)?;
        let run = |arg: &str| command(&root, &session, &root, Request::Command(arg), false);
        let page = |arg: &str| -> Result<Value> { Ok(serde_json::from_str(&run(arg)?.0)?) };
        run("--paused original")?;
        run(&format!("append-doc {}", "row\n".repeat(74)))?;
        for id in 2..=9 {
            run(&format!("plan {id} 0 1 wait"))?;
        }
        run("plan 74 0 0 independent")?;
        let path = console_sessions::metadata_path(&root, &session, "goals")?;
        let old = fs::read(&path)?;
        let empty = page("plan split seek")?;
        assert_eq!(empty["scanned_pages"], 8);
        assert_eq!(empty["next"], 64);
        assert!(empty.get("confirm").is_none());
        let next = page("plan split seek 64")?;
        assert_eq!(next["split_after"], 72);
        assert_eq!(next["requirements"], json!([74]));
        let urgent = page("plan split seek p0 0")?;
        assert_eq!(urgent["split_after"], 9);
        assert_eq!(urgent["scanned_pages"], 2);
        let token = urgent["confirm"].as_str().unwrap();
        for cmd in ["seek p0 9", "p0 0", "9"] {
            assert!(run(&format!("plan split {cmd} {token}")).is_err());
        }
        assert_eq!(fs::read(&path)?, old);
        assert_eq!(page(&format!("plan split p0 9 {token}"))?["added"], 2);
        let end = page("plan split seek p0")?;
        assert!(end["next"].is_null() && end.get("confirm").is_none());
        assert_eq!(end["skipped"]["74"], "linked");
        Ok(())
    }

    #[test]
    fn priority_split_seeks_past_ordinary_pages_and_binds_cursor() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dunce::canonicalize(dir.path())?;
        let session = new_session(&root)?;
        let run = |arg: &str| command(&root, &session, &root, Request::Command(arg), false);
        run("--paused original")?;
        run(&format!(
            "append-doc {}",
            (1..=24)
                .map(|id| format!("row {id}"))
                .collect::<Vec<_>>()
                .join("\n")
        ))?;
        run("plan 1 1 0 normal")?;
        run("plan 12 0 2,3 urgent")?;
        for id in 13..=21 {
            run(&format!("plan {id} 0 0 urgent"))?;
        }
        run("evidence 13 blocked wait")?;
        let path = console_sessions::metadata_path(&root, &session, "goals")?;
        let old = fs::read(&path)?;
        let page = |args: &str| -> Result<Value> {
            Ok(serde_json::from_str(
                &run(&format!("plan split {args}"))?.0,
            )?)
        };
        assert_eq!(page("0")?["requirements"], json!([1]));
        let first = page("p0 0")?;
        assert_eq!(first["requirements"], json!([14, 15, 16, 17, 18, 19]));
        assert_eq!(first["skipped"], json!({"12":[2,3],"13":"blocked"}));
        let review = |args: &str| -> Result<Value> { Ok(serde_json::from_str(&run(args)?.0)?) };
        let schema = i_services::goal::tool_schemas();
        let filter = &schema[0]["function"]["parameters"]["properties"]["review_priority"];
        assert_eq!(filter["minimum"], 0);
        assert_eq!(filter["maximum"], 3);
        let pending = json!({"review_after":0,"review_priority":0});
        let native = |args: Value| -> Result<Value> {
            let response = i_services::goal::tool_call(&session, "get_goal", &args)?;
            Ok(serde_json::from_str(response["output"].as_str().unwrap())?)
        };
        assert!(
            native(pending.clone())
                .unwrap_err()
                .to_string()
                .contains("requirements changed")
        );
        let urgent = review("review p0")?;
        assert_eq!(urgent["priority"], 0);
        assert_eq!(urgent["next"], 19);
        assert_eq!(
            urgent["entries"][0]["waiting_on_requirements"],
            json!([2, 3])
        );
        assert_eq!(urgent["entries"][1]["status"], "blocked");
        assert_eq!(urgent["page_ready_ids"], first["requirements"]);
        assert_eq!(review("progress p0 19")?["page_ready_ids"], json!([20, 21]));
        assert_eq!(review("tasks p1")?["page_ready_ids"], json!([1]));
        assert_eq!(review("review p3")?["entries"], json!([]));
        for bad in [
            "review p4",
            "progress p1 -1",
            "review p0 0 extra",
            "tasks 1 2",
        ] {
            assert!(run(bad).is_err());
        }
        assert_eq!(fs::read(&path)?, old);
        assert_eq!(first["next"], 19);
        assert_eq!(first["priority"], 0);
        let token = first["confirm"].as_str().unwrap();
        for arg in ["p4 0", "p0 -1", "p0 0 extra extra", "p0 invalid"] {
            assert!(page(arg).is_err());
        }
        for arg in ["p0 1", "p1 0", "0"] {
            assert!(page(&format!("{arg} {token}")).is_err());
        }
        run("evidence 2 done ok")?;
        assert_eq!(page("p0 0")?["requirements"], first["requirements"]);
        run("evidence 3 done ok")?;
        assert!(page(&format!("p0 0 {token}")).is_err());
        assert_eq!(fs::read(&path)?, old);
        let last = page("p0 19")?;
        assert_eq!(last["requirements"], json!([20, 21]));
        assert!(last["next"].is_null());
        assert_eq!(
            page(&format!("p0 19 {}", last["confirm"].as_str().unwrap()))?["added"],
            4
        );
        assert_eq!(page("p0 19")?["requirements"], json!([]));
        assert_eq!(page("p1")?["requirements"], json!([1]));
        assert_eq!(page("p0 0")?["requirements"][0], 12);
        run("resume")?;
        let before = fs::read(&path)?;
        assert_eq!(native(pending)?, review("review p0 0")?);
        assert_eq!(
            native(json!({"review_after":19,"review_priority":0}))?,
            review("review p0 19")?
        );
        for bad in [
            json!({"review_priority":0}),
            json!({"review_after":0,"review_priority":4}),
            json!({"review_after":0,"review_priority":null}),
            json!({"review_after":0,"review_priority":0,"extra":1}),
            json!({"requirement_after":0,"review_priority":0}),
        ] {
            assert!(native(bad).is_err());
        }
        assert_eq!(fs::read(&path)?, before);
        Ok(())
    }

    #[test]
    fn review_skips_only_fully_stalled_task_groups() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dunce::canonicalize(dir.path())?;
        let session = new_session(&root)?;
        let run = |arg: &str| command(&root, &session, &root, Request::Command(arg), false);
        run("--paused original")?;
        run("append-doc offline\nwaiting\nmixed\naccept\nindependent\ndependent")?;
        run("plan 6 0 4 later")?;
        run("resume")?;
        let path = console_sessions::metadata_path(&root, &session, "goals")?;
        let mut goal = saved(&root, &session)?.unwrap();
        let mut tasks = json!([
            {"task":"offline","status":"blocked","note":"network","requirement_id":1},
            {"task":"needs network","status":"todo","depends_on":[1],"requirement_id":2},
            {"task":"waiting","status":"todo","depends_on":[1],"requirement_id":3},
            {"task":"local","status":"todo","requirement_id":3},
            {"task":"tested","status":"done","note":"pass","requirement_id":4},
            {"task":"later","status":"todo","requirement_id":6}
        ]);
        goal.checklist = serde_json::from_value(tasks.clone())?;
        save(&path, &goal)?;
        let before = fs::read(&path)?;
        let get = || -> Result<Value> {
            let response =
                i_services::goal::tool_call(&session, "get_goal", &json!({"review_after":0}))?;
            Ok(serde_json::from_str(response["output"].as_str().unwrap())?)
        };
        for page in [
            get()?,
            serde_json::from_str(&run("review")?.0)?,
            serde_json::from_str(&run("progress")?.0)?,
        ] {
            assert_eq!(page["page_ready_ids"], json!([3, 4, 5]));
            for i in [0, 1] {
                assert_eq!(page["entries"][i]["waiting_on_tasks"], true);
                assert_eq!(page["entries"][i]["ready"], false);
                assert_eq!(page["entries"][i]["status"], "todo");
            }
            assert!(page["entries"][5]["waiting_on_tasks"].is_null());
        }
        assert_eq!(fs::read(&path)?, before);
        let split: Value = serde_json::from_str(&run("plan split 0")?.0)?;
        assert_eq!(split["skipped"]["1"], "waiting_on_tasks");
        assert_eq!(split["skipped"]["3"], "linked");
        assert_eq!(fs::read(&path)?, before);
        tasks[0]["status"] = json!("done");
        goal.checklist = serde_json::from_value(tasks)?;
        save(&path, &goal)?;
        assert_eq!(get()?["page_ready_ids"], json!([1, 2, 3, 4, 5]));
        run("evidence 4 done accepted")?;
        assert_eq!(get()?["page_ready_ids"], json!([6, 1, 2, 3, 5]));
        Ok(())
    }

    #[test]
    fn ready_queue_replans_from_current_evidence_across_pages() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dunce::canonicalize(dir.path())?;
        let session = new_session(&root)?;
        let run = |arg: &str| command(&root, &session, &root, Request::Command(arg), false);
        run("--paused original")?;
        run("append-doc first\nsecond\nthird\n4\n5\n6\n7\n8\nurgent")?;
        run("plan 1 2 0 normal")?;
        run("plan 2 2 0 normal")?;
        run("plan 9 0 3 urgent")?;
        run("resume")?;
        let path = console_sessions::metadata_path(&root, &session, "goals")?;
        let mut goal = saved(&root, &session)?.unwrap();
        goal.checklist = serde_json::from_value(json!([
            {"task":"legacy","status":"todo"},
            {"task":"first","status":"todo","requirement_id":1},
            {"task":"second","status":"todo","requirement_id":2},
            {"task":"urgent","status":"todo","requirement_id":9},
            {"task":"verify","status":"todo","requirement_id":9,"depends_on":[4]},
            {"task":"followup","status":"todo","requirement_id":3}
        ]))?;
        save(&path, &goal)?;
        let before = fs::read(&path)?;
        let check = |ids: Value| -> Result<()> {
            let get = i_services::goal::tool_call(&session, "get_goal", &json!({}))?;
            let snapshot: Value = serde_json::from_str(get["output"].as_str().unwrap())?;
            assert_eq!(snapshot["ready_ids"], ids);
            let page: Value = serde_json::from_str(&run("progress")?.0)?;
            assert_eq!(page["execution"]["ready_task_ids"], ids);
            assert_eq!(before, fs::read(&path)?);
            Ok(())
        };
        check(json!([2, 3, 1, 6]))?;
        run("evidence 2 in_progress started")?;
        check(json!([3, 2, 1, 6]))?;
        run("evidence 3 done accepted")?;
        check(json!([4, 3, 2, 1, 6]))?;
        run("evidence 9 blocked offline")?;
        check(json!([3, 2, 1, 6]))?;
        run("evidence 9 todo restored")?;
        check(json!([4, 3, 2, 1, 6]))?;
        run("evidence 3 todo revoked")?;
        check(json!([3, 2, 1, 6]))?;
        Ok(())
    }

    #[test]
    fn linked_requirements_gate_staging_and_commit_without_granting_acceptance() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dunce::canonicalize(dir.path())?;
        let session = new_session(&root)?;
        let run = |arg| command(&root, &session, &root, Request::Command(arg), false);
        run("--paused original")?;
        run("append-doc first\nsecond\nthird")?;
        run("plan 3 0 1,2 verify")?;
        run("resume")?;
        let path = console_sessions::metadata_path(&root, &session, "goals")?;
        let call = |name, args: Value| i_services::goal::tool_call(&session, name, &args);
        let get = || -> Result<Value> {
            Ok(serde_json::from_str(
                call("get_goal", json!({}))?["output"].as_str().unwrap(),
            )?)
        };
        let add = json!({"status":"active","evidence":"planned","tasks":[{"task":"build","status":"todo","requirement_id":3},{"task":"independent","status":"todo"}]});
        call("update_goal", add.clone())?;
        let mut goal = saved(&root, &session)?.unwrap();
        goal.checklist = serde_json::from_value(add["tasks"].clone())?;
        save(&path, &goal)?;
        assert_eq!(get()?["ready_ids"], json!([2]));
        let done = json!({"status":"active","evidence":"verified","tasks":[{"id":1,"task":"build","status":"done","note":"pass"}]});
        assert!(call("update_goal", done.clone()).is_err());
        run("evidence 1 done first")?;
        assert!(call("update_goal", done.clone()).is_err());
        run("evidence 2 done second")?;
        assert_eq!(get()?["ready_ids"], json!([1, 2]));
        call("update_goal", done.clone())?;
        run("evidence 2 todo invalidate")?;
        let before = fs::read(&path)?;
        assert!(
            goal.apply_checkpoint(
                &path,
                serde_json::from_value(done.clone())?,
                Default::default()
            )
            .is_err()
        );
        assert_eq!(before, fs::read(&path)?);
        run("evidence 2 done retested")?;
        run("evidence 3 blocked offline")?;
        assert!(call("update_goal", done.clone()).is_err());
        run("evidence 3 todo cleared")?;
        let proposed: i_services::goal::Update = serde_json::from_value(done)?;
        goal.checklist = proposed.merge_native(&goal.checklist, 0)?.0;
        save(&path, &goal)?;
        let page: Value = serde_json::from_str(&run("tasks")?.0)?;
        assert_eq!(page["entries"][2]["active_task_ids"], json!([1]));
        assert_eq!(page["entries"][2]["status"], "todo");
        assert!(!documents::reviewed(&path, &goal)?);
        let mut invalid = add;
        invalid["tasks"][0]["task"] = json!("other");
        invalid["tasks"].as_array_mut().unwrap().pop();
        invalid["tasks"][0]["requirement_id"] = json!(99);
        assert!(call("update_goal", invalid).is_err());
        Ok(())
    }

    #[test]
    fn changed_plan_stops_dispatch_without_losing_checkpoint() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dunce::canonicalize(dir.path())?;
        let plan = root.join("checks.json");
        let bytes = br#"{"checks":[{"kind":"file_exists","path":"out"}]}"#;
        for mode in ["changed", "missing", "invalid", "same"] {
            fs::write(&plan, bytes)?;
            let session = new_session(&root)?;
            let run = |arg| command(&root, &session, &root, Request::Command(arg), false);
            let first = run("budget 3 12000 - verify checks.json inspect")?
                .1
                .unwrap();
            {
                let lock = SessionLock::acquire(&session)?;
                session_log::Writer::open(lock.path(), &root)?.commit(&[
                json!({"role":"user","content":first.text}),
                json!({"role":"assistant","tool_calls":[{"id":"a","function":{"name":"read","arguments":"{}"}}]}),
                json!({"role":"tool","tool_call_id":"a","content":"read ok"}),
                json!({"role":"assistant","tool_calls":[{"id":"u","function":{"name":"update_goal","arguments":json!({"status":"active","evidence":"inspected","tasks":[{"task":"read","status":"done","note":"ok"},{"task":"test","status":"todo"}]}).to_string()}}]}),
                json!({"role":"tool","tool_call_id":"u","content":i_services::goal::STAGED}),
                json!({"role":"assistant","tool_calls":[],"content":"Read files."}),
            ], &Value::Null)?;
            }
            match mode {
                "changed" => fs::write(
                    &plan,
                    br#"{"checks":[{"kind":"file_exists","path":"other"}]}"#,
                )?,
                "missing" => fs::remove_file(&plan)?,
                "invalid" => fs::write(&plan, b"{")?,
                _ => (),
            }
            let dispatch = next(&root, &session, &root, true, Duration::from_secs(17), None);
            let goal = saved(&root, &session)?.unwrap();
            assert_eq!(goal.checklist.counts(), Some((1, 2)));
            assert_eq!(goal.elapsed_ms, 17000);
            let second = if mode == "same" {
                dispatch?.unwrap()
            } else {
                assert!(dispatch.is_err());
                assert_eq!(goal.latest.unwrap().status, "blocked");
                assert!(run("resume").is_err());
                fs::write(&plan, bytes)?;
                run("resume")?.1.unwrap()
            };
            assert_eq!(second.goal_budget, first.goal_budget);
            assert!(second.text.contains("Continuous goal turn 2"));
            assert_eq!(fs::read(second.verification.unwrap().path())?, bytes);
            assert_eq!(timer(&root, &session).unwrap().counts, Some((1, 2)));
        }
        Ok(())
    }

    #[test]
    fn goal_time_and_tasks_survive_continuation_pause_and_resume() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dunce::canonicalize(dir.path())?;
        let session = new_session(&root)?;
        let run = |arg| command(&root, &session, &root, Request::Command(arg), false);
        assert_eq!(timer(&root, &session).map(|t| t.elapsed), None);
        let first = run("inspect project")?.1.unwrap();
        assert!(first.text.contains("Continuous goal turn 1"));
        assert_eq!(
            timer(&root, &session).map(|t| t.elapsed),
            Some(Duration::ZERO)
        );
        {
            let lock = SessionLock::acquire(&session)?;
            session_log::Writer::open(lock.path(), &root)?.commit(&[
                json!({"role":"user","content":first.text}),
                json!({"role":"assistant","tool_calls":[{"id":"a","function":{"name":"read","arguments":"{}"}}]}),
                json!({"role":"tool","tool_call_id":"a","content":"read ok"}),
                json!({"role":"assistant","tool_calls":[{"id":"u","function":{"name":"update_goal","arguments":json!({"status":"active","evidence":"inspected","tasks":[{"task":"read","status":"done","note":"ok"},{"task":"test","status":"todo"}]}).to_string()}}]}),
                json!({"role":"tool","tool_call_id":"u","content":i_services::goal::STAGED}),
                json!({"role":"assistant","tool_calls":[],"content":"Read files."}),
            ], &Value::Null)?;
        }
        let frame = |lane: &str, price: f64| -> Result<statusline::Resources> {
            Ok(serde_json::from_value(
                json!({"requests":1,"priced_responses":1,"estimated_usd":price,
                    (lane):{"requests":1,"responses":1,"cache_paired_responses":0,"priced_responses":1,"estimated_usd":price}
                }),
            )?)
        };
        let second = next(
            &root,
            &session,
            &root,
            true,
            Duration::from_millis(61500),
            Some(frame("model", 0.25)?),
        )?
        .unwrap();
        assert!(second.text.contains("Saved milestones:"));
        assert!(run("status")?.0.contains("1/2 (50%)"));
        assert_eq!(timer(&root, &session).unwrap().counts, Some((1, 2)));
        pause(
            &root,
            &session,
            &root,
            "paused",
            Duration::from_millis(1500),
            Some(frame("summary", 0.125)?),
        )?;
        assert_eq!(
            timer(&root, &session).map(|t| t.elapsed),
            Some(Duration::from_secs(63))
        );
        assert!(run("append").is_err());
        assert!(run("append test history")?.1.is_none());
        assert!(run("append test history")?.0.contains("Already appended"));
        let oversized = format!("append {}", "x".repeat(1024 * 1024 + 1));
        assert!(run(&oversized).is_err());
        assert_eq!(timer(&root, &session).unwrap().counts, Some((1, 2)));
        let resume = run("resume")?.1.unwrap();
        assert!(resume.text.contains("Saved milestones:"));
        assert!(resume.text.contains("inspect project\n\n+ test history"));
        assert_eq!(
            saved(&root, &session)?.unwrap().progress.evidence,
            ["inspected"]
        );
        assert!(run("status")?.0.contains("inspected"));
        let status = run("status")?.0;
        assert!(status.contains("01:03") && status.contains("[ ] #2 test"));
        assert!(resume.goal_tools);
        let get = || -> Result<Value> {
            let response = i_services::goal::tool_call(&session, "get_goal", &json!({}))?;
            Ok(serde_json::from_str(response["output"].as_str().unwrap())?)
        };
        let before = get()?;
        let delta = json!({"status":"active","evidence":"checked test file","review":[],"tasks":[{"id":2,"task":"test","status":"in_progress","note":"checked test file","depends_on":[]}]});
        let staged = i_services::goal::tool_call(&session, "update_goal", &delta)?;
        assert_eq!(staged["output"], i_services::goal::STAGED);
        assert_eq!(get()?, before, "staging must not write progress");
        {
            let lock = SessionLock::acquire(&session)?;
            session_log::Writer::open(lock.path(), &root)?.commit(&[
                json!({"role":"user","content":resume.text}),
                json!({"role":"assistant","tool_calls":[{"id":"b","function":{"name":"read","arguments":"{}"}}]}),
                json!({"role":"tool","tool_call_id":"b","content":"test file checked"}),
                json!({"role":"assistant","tool_calls":[{"id":"v","function":{"name":"update_goal","arguments":delta.to_string()}}]}),
                json!({"role":"tool","tool_call_id":"v","content":staged["output"]}),
                json!({"role":"assistant","tool_calls":[],"content":"Checked test file."}),
            ], &Value::Null)?;
        }
        let _ = next(
            &root,
            &session,
            &root,
            true,
            Duration::from_secs(1),
            Some(frame("cache_refresh", 0.0625)?),
        )?;
        let after = get()?;
        assert_eq!(after["tasks"][0], before["tasks"][0]);
        assert_eq!(after["tasks"][1]["status"], "in_progress", "{after}");
        run("append-doc independent requirement")?;
        let read = |cmd| -> Result<Value> { Ok(serde_json::from_str(&run(cmd)?.0)?) };
        let tasks = read("tasks")?;
        let progress = read("progress")?;
        let review = read("review")?;
        assert_eq!(review["page_ready_ids"], json!([1]));
        assert!(review.get("execution").is_none());
        assert_eq!(tasks["entries"], review["entries"]);
        assert_eq!(tasks["execution"]["active"], after["tasks"]);
        assert_eq!(progress["execution"]["ready_task_ids"], json!([2]));
        let usage = &progress["execution"]["observed_usage"];
        assert_eq!(usage["turns"], 3);
        assert_eq!(usage["known_usd"], 0.4375);
        assert_eq!(usage["pricing_complete"], true);
        assert_eq!(usage["lanes"]["model"]["known_usd"], 0.25);
        assert_eq!(usage["lanes"]["summary"]["known_usd"], 0.125);
        assert_eq!(usage["lanes"]["cache_refresh"]["known_usd"], 0.0625);
        assert_eq!(usage, &tasks["execution"]["observed_usage"]);
        assert_eq!(progress["execution"]["done"], 1);
        assert_eq!(progress["execution"]["total"], 2);
        assert!(progress["execution"].get("active").is_none());
        run("clear")?;
        assert!(timer(&root, &session).is_none());
        Ok(())
    }

    #[test]
    fn plain_text_never_authorizes_continuation_or_completion() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dunce::canonicalize(dir.path())?;
        let session = new_session(&root)?;
        let first = command(&root, &session, &root, Request::Command("inspect"), false)?
            .1
            .unwrap();
        {
            let lock = SessionLock::acquire(&session)?;
            session_log::Writer::open(lock.path(), &root)?.commit(
                &[
                    json!({"role":"user","content":first.text}),
                    json!({"role":"assistant","content":"GOAL_VERIFIED: trust me"}),
                ],
                &Value::Null,
            )?;
        }
        assert!(next(&root, &session, &root, true, Duration::ZERO, None)?.is_none());
        assert!(is_open(&root, &session));
        Ok(())
    }

    #[test]
    fn checked_document_requires_both_reviews_and_current_host_pass() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dunce::canonicalize(dir.path())?;
        let plan = root.join("checks.json");
        let bytes = br#"{"checks":[{"kind":"file_exists","path":"out.txt"}]}"#;
        let text = format!("{}\n尾部验收", "核对文件".repeat(800));
        for (reviewed, host) in [(false, "passed"), (true, "failed"), (true, "passed")] {
            let session = new_session(&root)?;
            let run = |arg: &str| command(&root, &session, &root, Request::Command(arg), false);
            let path = console_sessions::metadata_path(&root, &session, "goals")?;
            fs::write(&plan, bytes)?;
            let first = run(&format!("budget 3 12000 - verify checks.json {text}"))?
                .1
                .unwrap();
            assert_eq!(
                fs::read(first.verification.as_ref().unwrap().path())?,
                bytes
            );
            assert!(first.text.contains("through v1") && !first.text.contains("尾部验收"));
            let original = fs::read(&path)?;
            for cmd in ["append x", "append-doc x", "edit x", "done"] {
                assert!(run(cmd).is_err());
            }
            fs::write(
                &plan,
                br#"{"checks":[{"kind":"file_exists","path":"other"}]}"#,
            )?;
            assert!(run("resume").is_err());
            assert_eq!(fs::read(&path)?, original);
            fs::write(&plan, bytes)?;
            let task = run("resume")?.1.unwrap();
            assert_ne!(first.text, task.text);
            assert_eq!(task.goal_budget, first.goal_budget);
            assert_eq!(fs::read(task.verification.unwrap().path())?, bytes);
            run("plan 1 1 0 inspect")?;
            run("plan 2 0 1 verify")?;
            assert!(run("plan split")?.0.contains("confirm"));
            assert!(run("evidence 2 done premature").is_err());
            run("evidence 1 done checked")?;
            if reviewed {
                run("evidence 2 done accepted")?;
                for id in 3..=6 {
                    run(&format!("evidence {id} done checked"))?;
                }
            }
            let args = json!({"status":"complete","evidence":"inspected file","review":["verified file"],"tasks":[{"task":"inspect","status":"done","note":"pass"}]});
            let staged = i_services::goal::tool_call(&session, "update_goal", &args);
            if reviewed {
                staged?;
            } else {
                assert!(staged.is_err());
            }
            // Even a staged receipt cannot bypass the second check at commit.
            {
                let lock = SessionLock::acquire(&session)?;
                session_log::Writer::open(lock.path(),&root)?.commit(&[
                    json!({"role":"user","content":task.text}),
                    json!({"role":"assistant","tool_calls":[{"id":"a","function":{"name":"read","arguments":"{}"}}]}),
                    json!({"role":"tool","tool_call_id":"a","content":"read ok"}),
                    json!({"role":"assistant","tool_calls":[{"id":"u","function":{"name":"update_goal","arguments":args.to_string()}}]}),
                    json!({"role":"tool","tool_call_id":"u","content":i_services::goal::STAGED}),
                    json!({"role":"assistant","content":"checked","_i_verification_status":host}),
                ],&Value::Null)?;
            }
            assert!(next(&root, &session, &root, true, Duration::ZERO, None)?.is_none());
            let goal = read(&path)?.unwrap();
            assert_eq!(
                goal.done,
                reviewed && host == "passed",
                "{:?}",
                goal.latest.map(|o| o.detail)
            );
            assert!(goal.done || goal.latest.unwrap().status == "blocked");
        }
        Ok(())
    }

    #[test]
    fn checked_goal_pins_verifier_files_on_creation_resume_and_commit() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dunce::canonicalize(dir.path())?;
        let session = new_session(&root)?;
        let run = |arg| command(&root, &session, &root, Request::Command(arg), false);
        let script = root.join("check.js");
        let original = "process.exit(1)";
        let plan = json!({
            "pinned_files":{"check.js":format!("{:x}", Sha256::digest(original))},
            "checks":[{"kind":"command","argv":["node","check.js"]}]
        });
        fs::write(root.join("checks.json"), plan.to_string())?;
        fs::write(&script, original)?;
        run("--paused verify checks.json inspect")?;
        let path = console_sessions::metadata_path(&root, &session, "goals")?;
        let snapshot = fs::read(&path)?;
        fs::write(&script, "process.exit(0)")?;
        assert!(run("resume").is_err(), "changed verifier was accepted");
        assert_eq!(fs::read(&path)?, snapshot);
        fs::write(&script, original)?;
        fs::write(root.join("source"), "edits allowed")?;
        let task = run("resume")?.1.unwrap();
        let args = json!({"status":"complete","evidence":"inspected file","review":["verified file"],"tasks":[{"task":"inspect","status":"done","note":"pass"}]});
        {
            let lock = SessionLock::acquire(&session)?;
            session_log::Writer::open(lock.path(),&root)?.commit(&[
                json!({"role":"user","content":task.text}),
                json!({"role":"assistant","tool_calls":[{"id":"a","function":{"name":"read","arguments":"{}"}}]}),
                json!({"role":"tool","tool_call_id":"a","content":"read ok"}),
                json!({"role":"assistant","tool_calls":[{"id":"u","function":{"name":"update_goal","arguments":args.to_string()}}]}),
                json!({"role":"tool","tool_call_id":"u","content":i_services::goal::STAGED}),
                json!({"role":"assistant","content":"checked","_i_verification_status":"passed"}),
            ],&Value::Null)?;
        }
        let pending = read(&path)?.unwrap();
        assert!(passed(&pending, &session, &root)?);
        fs::remove_file(&script)?;
        assert!(!passed(&pending, &session, &root)?);
        assert!(next(&root, &session, &root, true, Duration::ZERO, None)?.is_none());
        let goal = read(&path)?.unwrap();
        assert!(!goal.done);
        assert_eq!(goal.latest.unwrap().status, "blocked");
        run("clear")?;
        assert!(run("verify checks.json inspect").is_err());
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
        let first = run("budget 2 - - inspect")?.1.unwrap();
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
        run("clear")?;
        assert!(!is_open(&root, &session));
        run("second")?;
        assert_eq!(console_sessions::title(&root, &session), "custom");
        assert_eq!(session_log::read(&session)?["messages"], json!(messages));
        Ok(())
    }
}

#[test]
fn goal_state_labels_distinguish_live_waits_from_saved_stops() {
    use super::process::Phase::*;
    for (phase, cn, en) in [
        (Thinking, "进行中", "running"),
        (Approval, "等待授权", "approval"),
        (Waiting, "等待回答", "awaiting answer"),
        (Verifying, "验收中", "verifying"),
        (Retrying, "等待重试", "retrying"),
        (Reconnecting, "重连中", "reconnecting"),
        (RateLimited, "限流等待", "rate limited"),
    ] {
        assert_eq!(live_label(phase), localized((cn, en)));
    }
    for (state, detail, cn, en) in [
        ("paused", "host checks not passed", "已暂停", "paused"),
        ("limited", "", "预算耗尽", "limited"),
        (
            "blocked",
            "host checks not passed",
            "验收失败",
            "checks failed",
        ),
        ("blocked", "private-data", "执行受阻", "blocked"),
        (
            "blocked",
            "unverified goal amendments; inspect /goal review",
            "需求待验收",
            "review needed",
        ),
        (
            "blocked",
            "verification plan unavailable or changed; review before resuming",
            "验收计划异常",
            "check plan",
        ),
        (
            "blocked",
            "user decision; explicitly resume to continue",
            "待确认",
            "review needed",
        ),
        (
            "blocked",
            "shared input; review before continuing",
            "待确认",
            "review needed",
        ),
        (
            "blocked",
            "failed test command still unresolved; check history and verify after repair",
            "测试未通过",
            "tests failed",
        ),
        (
            "blocked",
            "repeated failed command or too many batch failures; inspect before resuming",
            "连续失败",
            "repeated failures",
        ),
        (
            "blocked",
            "same shell failure in three consecutive turns; review before retrying",
            "连续失败",
            "repeated failures",
        ),
        (
            "blocked",
            "last shell batch failed; verify before completing",
            "命令失败",
            "command failed",
        ),
        (
            "blocked",
            "repeated edit cycle after replanning; review changes before resuming",
            "进展停滞",
            "stalled",
        ),
        ("stopped", "repeated tool work", "进展停滞", "stalled"),
        ("stopped", "repeated progress", "进展停滞", "stalled"),
    ] {
        assert_eq!(
            saved_label(Some(&Outcome::new(state, detail))),
            localized((cn, en))
        );
    }
}
