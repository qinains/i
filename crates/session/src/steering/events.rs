use super::{INBOX_ENV, Inbox, change, live};
use anyhow::{Context, Result, ensure};
use i_protocol::harness::{Action, Boundary, Event, HarnessEvent as E, Scheduler};
use i_protocol::question::Kind;
use std::{collections::HashSet, env, path::Path};
use uuid::Uuid;

pub const TURN_ENV: &str = "I_HARNESS_TURN_ID";
const EVENT_TAIL: u64 = 192;

/// This projection and the input payloads are committed by the same file replace.
/// Keep all undelivered events and only a bounded tail of processed metadata.
#[derive(Default, serde::Serialize, serde::Deserialize)]
pub(super) struct Timeline {
    session_id: String,
    pub(super) sequence: u64,
    pub(super) goal: Option<(String, i64)>,
    pub(super) rows: Vec<Event>,
}

fn id() -> String {
    Uuid::new_v4().simple().to_string()
}

pub fn saved_tool_event(result: &serde_json::Value) -> E {
    match result["_i_harness_outcome"].as_str() {
        Some("tool_failed") => E::ToolFailed,
        Some("tool_cancelled") => E::ToolCancelled,
        Some("tool_finished") => E::ToolFinished,
        _ => E::ToolUnknown,
    }
}

impl Inbox {
    /// Only reconcile starts left open by an interrupted worker. Never dispatch here.
    pub(super) fn reconcile_tools(&mut self, session: &Path) -> Result<()> {
        let open: Vec<_> = self
            .events
            .rows
            .iter()
            .filter(|e| e.kind == E::ToolStarted && !e.consumed)
            .filter_map(|e| e.call_id.clone())
            .collect();
        if open.is_empty() {
            return Ok(());
        }
        let index = session
            .try_exists()?
            .then(|| crate::session_log::index::Index::shared(session, None))
            .transpose()?;
        for id in open {
            let kind = index
                .as_ref()
                .and_then(|i| i.tool_receipts.get(&id))
                .copied()
                .unwrap_or(E::ToolUnknown);
            self.publish(kind, None, Some(&id), None)?;
        }
        Ok(())
    }

    pub(super) fn check_worker(&self, turn: Uuid, epoch: Option<u64>) -> Result<()> {
        ensure!(self.turn == Some(turn), "worker turn is no longer active");
        ensure!(
            self.worker_epoch == epoch,
            "worker epoch is no longer active"
        );
        Ok(())
    }

    pub(super) fn worker_active(&self, expected: Option<(Uuid, Option<u64>)>) -> Result<bool> {
        let Some((turn, epoch)) = expected else {
            return Ok(true);
        };
        self.check_worker(turn, epoch)?;
        Ok(!project(self).cancelled)
    }

    pub(super) fn accepted(&self, id: &str, text: &str, local: bool) -> Result<bool> {
        if let Some(item) = self
            .items
            .iter()
            .chain(&self.held)
            .find(|row| row["id"] == id)
        {
            ensure!(
                (item["local"] == true) == local && item["text"] == text,
                "conflicting event id"
            );
            return Ok(true);
        }
        Ok(self.events.rows.iter().any(|e| e.event_id == id))
    }

    pub(super) fn bind_events(&mut self, path: &Path) -> Result<()> {
        let session = path
            .file_stem()
            .and_then(|s| s.to_str())
            .context("invalid inbox name")?;
        if self.events.session_id.is_empty() {
            self.events.session_id = session.into();
        }
        ensure!(
            self.events.session_id == session,
            "event inbox belongs to another session"
        );
        let mut last = 0;
        let mut ids = HashSet::with_capacity(self.events.rows.len());
        for event in &self.events.rows {
            ensure!(
                event.session_id == session
                    && event.sequence > last
                    && event.sequence <= self.events.sequence
                    && ids.insert(&event.event_id),
                "invalid harness event stream"
            );
            last = event.sequence;
        }
        Ok(())
    }

    pub(super) fn publish(
        &mut self,
        kind: E,
        event_id: Option<&str>,
        call_id: Option<&str>,
        question_id: Option<&str>,
    ) -> Result<()> {
        let event_id = event_id.map_or_else(id, str::to_owned);
        ensure!(
            !event_id.is_empty() && event_id.len() <= 256,
            "invalid event id"
        );
        if let Some(old) = self.events.rows.iter().find(|row| row.event_id == event_id) {
            ensure!(
                old.kind == kind && !old.consumed,
                "event already applied or conflicting"
            );
            return Ok(());
        }
        let sequence = self
            .events
            .sequence
            .checked_add(1)
            .context("event sequence exhausted")?;
        self.events.sequence = sequence;
        let turn_id = self
            .turn
            .map_or_else(|| format!("idle-{sequence}"), |t| t.to_string());
        let (goal_id, goal_revision) = self.events.goal.clone().unzip();
        if matches!(kind, E::QuestionAnswered | E::QuestionSkipped) {
            for entry in &mut self.events.rows {
                if entry.turn_id == turn_id
                    && entry.kind == E::QuestionCreated
                    && entry.question_id.as_deref() == question_id
                {
                    entry.consumed = true;
                }
            }
        }
        let mut tool_name = None;
        if matches!(
            kind,
            E::ToolFinished | E::ToolFailed | E::ToolSkipped | E::ToolCancelled | E::ToolUnknown
        ) && let Some(start) = self.events.rows.iter_mut().rev().find(|entry| {
            entry.kind == E::ToolStarted
                && !entry.consumed
                && entry.turn_id == turn_id
                && entry.call_id.as_deref() == call_id
        }) {
            start.consumed = true;
            tool_name = start.tool_name.clone();
        }
        self.events.rows.push(Event {
            session_id: self.events.session_id.clone(),
            turn_id,
            event_id,
            sequence,
            goal_id,
            goal_revision,
            question_id: question_id.map(str::to_owned),
            question_kind: None,
            call_id: call_id.map(str::to_owned),
            tool_name,
            fleet_id: None,
            kind,
            interrupts: kind == E::UserSteering,
            consumed: !matches!(
                kind,
                E::UserSteering
                    | E::UserSupplement
                    | E::UserFollowUp
                    | E::QuestionCreated
                    | E::QuestionAnswered
                    | E::QuestionSkipped
                    | E::ToolStarted
                    | E::GoalAmended
                    | E::CancellationRequested
            ),
        });
        Ok(())
    }

    pub(super) fn consume(&mut self, event_id: &str) {
        if let Some(event) = self.events.rows.iter_mut().find(|e| e.event_id == event_id) {
            event.consumed = true;
        }
    }

    pub(super) fn amend_goal(&mut self, revision: Option<i64>) -> Result<()> {
        if let Some((_, prior)) = &mut self.events.goal {
            *prior = revision.unwrap_or_else(|| prior.saturating_add(1));
        }
        self.publish(E::GoalAmended, None, None, None)
    }

    pub(super) fn sync_events(&mut self) -> Result<()> {
        let turn = self.turn.map(|t| t.to_string());
        let inputs = self
            .items
            .iter()
            .map(|row| i_protocol::field(row, "id"))
            .collect::<Result<HashSet<_>>>()?;
        ensure!(inputs.len() == self.items.len(), "duplicate input event");
        for row in &mut self.events.rows {
            if row.consumed {
                continue;
            }
            let current = Some(&row.turn_id) == turn.as_ref();
            row.consumed = match row.kind {
                E::UserSteering | E::UserSupplement | E::QuestionAnswered | E::QuestionSkipped => {
                    !inputs.contains(row.event_id.as_str())
                }
                E::GoalAmended => !current || self.revision.is_none(),
                E::CancellationRequested | E::QuestionCreated => !current,
                _ => false,
            };
        }
        let floor = self.events.sequence.saturating_sub(EVENT_TAIL);
        self.events.rows.retain(|e| {
            !e.consumed
                || e.sequence > floor
                || (Some(&e.turn_id) == turn.as_ref()
                    && matches!(
                        e.kind,
                        E::UserSteering
                            | E::UserSupplement
                            | E::QuestionAnswered
                            | E::QuestionSkipped
                    ))
        });
        if self.turn.is_none() {
            self.events.goal = None;
        }
        Ok(())
    }
}

pub fn begin_turn(path: &Path, continuation: bool, goal: Option<(String, i64)>) -> Result<String> {
    begin_task(path, continuation, goal, None)
}

pub fn begin_task(
    path: &Path,
    continuation: bool,
    goal: Option<(String, i64)>,
    draft: Option<(&Path, &str)>,
) -> Result<String> {
    begin_shared_task(path, continuation, goal, draft, None)
}

pub fn begin_shared_task(
    path: &Path,
    continuation: bool,
    goal: Option<(String, i64)>,
    draft: Option<(&Path, &str)>,
    share: Option<&crate::share::HarnessTurn>,
) -> Result<String> {
    Ok(begin_console_task(path, continuation, goal, draft, share, &[])?.0)
}

pub fn begin_console_task(
    path: &Path,
    continuation: bool,
    goal: Option<(String, i64)>,
    draft: Option<(&Path, &str)>,
    share: Option<&crate::share::HarnessTurn>,
    sources: &[String],
) -> Result<(String, Option<String>)> {
    let (turn, admission, _) = begin(path, continuation, goal, draft, share, sources, false)?;
    Ok((turn, admission))
}

pub fn begin_worker(
    path: &Path,
    continuation: bool,
    goal: Option<(String, i64)>,
    draft: Option<(&Path, &str)>,
    share: Option<&crate::share::HarnessTurn>,
    sources: &[String],
) -> Result<(String, Option<String>, u64)> {
    begin(path, continuation, goal, draft, share, sources, true)
}

fn begin(
    path: &Path,
    continuation: bool,
    goal: Option<(String, i64)>,
    draft: Option<(&Path, &str)>,
    share: Option<&crate::share::HarnessTurn>,
    sources: &[String],
    worker: bool,
) -> Result<(String, Option<String>, u64)> {
    ensure!(
        draft.is_some() || sources.is_empty(),
        "review requires a local draft"
    );
    let start = if let Some((session, _)) = draft
        && session.try_exists()?
    {
        crate::session_log::index::Index::shared(session, None)?.len()
    } else {
        0
    };
    change(path, |inbox| {
        inbox.check_turn()?;
        ensure!(
            inbox.admission.is_none()
                && inbox.revision.is_none()
                && (continuation || inbox.items.is_empty()),
            "previous turn still has pending input"
        );
        if !continuation || inbox.turn.is_none() {
            inbox.turn = Some(Uuid::new_v4());
            inbox.sealed = false;
        }
        inbox.events.goal = goal;
        inbox.share_turn = share.map(|s| s.marker);
        // Even a local console has a Share marker. Only a submitted ticket is guest input.
        inbox.host.guest = share.is_some_and(|s| s.ticket.is_some());
        if let Some(share) = share {
            ensure!(
                share
                    .session_id
                    .as_ref()
                    .is_none_or(|id| *id == inbox.events.session_id),
                "Share inbox belongs to another session"
            );
            if let Some(ticket) = share.ticket {
                ensure!(draft.is_none(), "shared input cannot become a local draft");
                let id = ticket.simple().to_string();
                inbox.publish(E::UserFollowUp, Some(&id), None, None)?;
                // Receipt state and recovery remain exclusively in the Share journal.
                inbox.consume(&id);
            }
        }
        inbox.publish(E::UserMessage, None, None, None)?;
        // A continuation keeps its logical turn and pending inputs, not its worker.
        let epoch = inbox.events.sequence;
        inbox.worker_epoch = worker.then_some(epoch);
        if let Some((_, text)) = draft {
            super::transfer_held(inbox, sources)?;
            let event = inbox.events.rows.last_mut().unwrap();
            event.consumed = false;
            let mut row =
                serde_json::json!({"id":event.event_id,"local":true,"text":text,"start":start});
            if !sources.is_empty() {
                row["sources"] = serde_json::json!(sources);
            }
            inbox.admission = Some(row);
        }
        if inbox.events.goal.is_some() {
            inbox.publish(E::GoalResumed, None, None, None)?;
        }
        let admission = inbox
            .admission
            .as_ref()
            .map(|row| row["id"].as_str().unwrap().to_owned());
        Ok(((inbox.turn.unwrap().to_string(), admission, epoch), true))
    })
}

/// These fields are session-local and must not be forwarded to the provider.
pub fn stamp_current(message: &mut serde_json::Value) -> Result<()> {
    let (Some(path), Ok(turn)) = (env::var_os(INBOX_ENV), env::var(TURN_ENV)) else {
        return Ok(());
    };
    let inbox = live(Path::new(&path))?;
    ensure!(
        inbox.turn.is_some_and(|id| id.to_string() == turn),
        "worker turn is no longer active"
    );
    if let Some(row) = inbox.admission {
        message["_i_admission_id"] = row["id"].clone();
        if let Some(ids) = row.get("sources") {
            message["_i_reviewed_inputs"] = ids.clone();
        }
    }
    Ok(())
}

/// A durable session checkpoint, not process startup, acknowledges a new message.
pub fn confirm_current(saved: &[serde_json::Value]) -> Result<()> {
    let (Some(path), Ok(turn)) = (env::var_os(INBOX_ENV), env::var(TURN_ENV)) else {
        return Ok(());
    };
    confirm(Path::new(&path), &turn, saved)
}

fn confirm(path: &Path, turn: &str, saved: &[serde_json::Value]) -> Result<()> {
    change_for_turn(path, turn, |inbox| {
        let Some(row) = inbox.admission.take() else {
            return Ok(((), false));
        };
        let id = i_protocol::field(&row, "id")?;
        ensure!(
            saved
                .iter()
                .rev()
                .any(|user| super::matches_admission(user, id)),
            "missing admission in checkpoint"
        );
        inbox.consume(id);
        Ok(((), true))
    })
}

pub fn timeline(path: &Path) -> Result<Vec<Event>> {
    Ok(live(path)?.events.rows)
}

pub(super) fn project(inbox: &Inbox) -> Scheduler {
    let mut state = Scheduler::default();
    let turn = inbox.turn.map(|id| id.to_string());
    for event in &inbox.events.rows {
        if turn.as_ref().is_none_or(|id| id == &event.turn_id) {
            state.pending(event);
        }
    }
    state
}

pub fn scheduler(path: &Path) -> Result<Scheduler> {
    let inbox = live(path)?;
    if let Ok(expected) = env::var(TURN_ENV) {
        ensure!(
            inbox.turn.is_some_and(|id| id.to_string() == expected),
            "worker turn is no longer active"
        );
    }
    Ok(project(&inbox))
}

pub fn current_scheduler() -> Result<Scheduler> {
    match env::var_os(INBOX_ENV) {
        Some(path) => scheduler(Path::new(&path)),
        None => Ok(Scheduler::default()),
    }
}

fn change_for_turn<T>(
    path: &Path,
    turn: &str,
    edit: impl FnOnce(&mut Inbox) -> Result<(T, bool)>,
) -> Result<T> {
    change(path, |inbox| {
        inbox.check_turn()?;
        ensure!(
            inbox.turn.is_some_and(|id| id.to_string() == turn),
            "worker turn is no longer active"
        );
        edit(inbox)
    })
}

/// Serialize final reply admission against live input, not follow-ups or Goal revisions.
pub fn seal_current_reply() -> Result<bool> {
    let (Some(path), Ok(turn)) = (env::var_os(INBOX_ENV), env::var(TURN_ENV)) else {
        return Ok(true);
    };
    seal(Path::new(&path), &turn)
}

fn seal(path: &Path, turn: &str) -> Result<bool> {
    change_for_turn(path, turn, |inbox| {
        if project(inbox).decide(Boundary::BeforeFinish) != Action::Continue {
            return Ok((false, false));
        }
        let changed = !inbox.sealed;
        inbox.sealed = true;
        Ok((true, changed))
    })
}

/// Snapshot before approval. Never keep a lock across the prompt.
pub struct ToolAdmission {
    scope: Option<ToolScope>,
}

struct ToolScope {
    path: std::path::PathBuf,
    turn: String,
    session: String,
    goal: Option<(String, i64)>,
    sequence: u64,
}

impl ToolAdmission {
    pub fn capture() -> Result<Self> {
        let (Some(path), Ok(turn)) = (env::var_os(INBOX_ENV), env::var(TURN_ENV)) else {
            return Ok(Self { scope: None });
        };
        Self::bound(Path::new(&path), turn)
    }

    fn bound(path: &Path, turn: String) -> Result<Self> {
        let inbox = live(path)?;
        ensure!(
            inbox.turn.is_some_and(|id| id.to_string() == turn),
            "worker turn is no longer active"
        );
        inbox.admit_input()?;
        Ok(Self {
            scope: Some(ToolScope {
                path: path.into(),
                turn,
                session: inbox.events.session_id,
                goal: inbox.events.goal,
                sequence: inbox.events.sequence,
            }),
        })
    }

    /// Consume the admission, including on failure. Revalidate under the
    /// inbox write lock, even if a concurrent reader acknowledged the input.
    pub fn start(self, id: &str, name: &str, at: Boundary) -> Result<Action> {
        self.admit(Some((id, name)), at)
    }

    /// Host verification has no model call ID or tool result in the transcript.
    pub fn verify_command(self) -> Result<()> {
        ensure!(
            self.admit(None, Boundary::BeforeEffect)? == Action::Continue,
            "verification superseded before execution"
        );
        Ok(())
    }

    fn admit(self, tool: Option<(&str, &str)>, at: Boundary) -> Result<Action> {
        let Some(scope) = self.scope else {
            return Ok(current_scheduler()?.decide(at));
        };
        change_for_turn(&scope.path, &scope.turn, |inbox| {
            inbox.admit_input()?;
            ensure!(
                inbox.events.session_id == scope.session && inbox.events.sequence >= scope.sequence,
                "tool session changed"
            );
            let action = project(inbox).decide(at);
            if action != Action::Continue {
                return Ok((action, false));
            }
            if inbox.events.goal != scope.goal {
                return Ok((Action::Revise, false));
            }
            // If an intervening start could have aged out, require a fresh
            // proposal rather than infer that this admission is still live.
            if inbox.events.sequence - scope.sequence > EVENT_TAIL {
                return Ok((Action::Refresh, false));
            }
            for row in inbox
                .events
                .rows
                .iter()
                .rev()
                .filter(|row| row.turn_id == scope.turn)
            {
                let newer = row.sequence > scope.sequence;
                if newer && (row.interrupts || row.kind == E::UserMessage) {
                    return Ok((Action::Refresh, false));
                }
                ensure!(
                    row.kind != E::ToolStarted
                        || (row.consumed && !newer)
                        || tool.is_none_or(|(id, _)| row.call_id.as_deref() != Some(id)),
                    "tool call already admitted"
                );
            }
            let Some((id, name)) = tool else {
                return Ok((action, false));
            };
            inbox.publish(E::ToolStarted, None, Some(id), None)?;
            inbox.events.rows.last_mut().unwrap().tool_name = Some(name.chars().take(64).collect());
            Ok((action, true))
        })
    }
}

pub fn publish(path: &Path, kind: E) -> Result<()> {
    change(path, |inbox| {
        inbox.check_turn()?;
        inbox.publish(kind, None, None, None)?;
        Ok(((), true))
    })
}

/// Fence the final check and Goal write against concurrent terminal/Share input.
/// The Goal file is authoritative if the process exits before the receipt.
pub fn commit_goal(
    path: &Path,
    binding: (String, i64),
    save: impl FnOnce() -> Result<()>,
) -> Result<()> {
    change(path, |inbox| {
        inbox.check_turn()?;
        ensure!(
            project(inbox).decide(Boundary::BeforeGoalCommit) == Action::Continue
                && inbox
                    .events
                    .goal
                    .as_ref()
                    .is_none_or(|active| *active == binding),
            "goal inputs changed before commit; inspect /goal and /recover"
        );
        save()?;
        inbox.events.goal = Some(binding);
        inbox.publish(E::GoalCompleted, None, None, None)?;
        Ok(((), true))
    })
}

fn record(
    kind: E,
    call_id: Option<&str>,
    question_id: Option<&str>,
    level: Option<Kind>,
) -> Result<()> {
    let (Some(path), Ok(turn)) = (env::var_os(INBOX_ENV), env::var(TURN_ENV)) else {
        return Ok(());
    };
    record_for_turn(Path::new(&path), &turn, kind, call_id, question_id, level)
}

fn record_for_turn(
    path: &Path,
    turn: &str,
    kind: E,
    call_id: Option<&str>,
    question_id: Option<&str>,
    level: Option<Kind>,
) -> Result<()> {
    change_for_turn(path, turn, |inbox| {
        inbox.publish(kind, None, call_id, question_id)?;
        inbox.events.rows.last_mut().unwrap().question_kind = level;
        Ok(((), true))
    })
}

pub fn record_current(kind: E, call_id: Option<&str>, question_id: Option<&str>) -> Result<()> {
    record(kind, call_id, question_id, None)
}

/// A bounded, non-authoritative projection. Per-attempt receipts stay in the graph.
pub fn record_fleet(kind: E, name: &str) -> Result<()> {
    let (Some(path), Ok(turn)) = (env::var_os(INBOX_ENV), env::var(TURN_ENV)) else {
        return Ok(());
    };
    fleet_for_turn(Path::new(&path), &turn, kind, name)
}

fn fleet_for_turn(path: &Path, turn: &str, kind: E, name: &str) -> Result<()> {
    ensure!(
        kind.is_fleet() && i_protocol::harness::valid_fleet_id(name),
        "invalid fleet notification"
    );
    change_for_turn(path, turn, |inbox| {
        let id = format!("fleet:{name}:{kind:?}");
        let mut prior = inbox
            .events
            .rows
            .iter()
            .rev()
            .filter(|e| e.fleet_id.as_deref() == Some(name));
        if let Some(last) = prior.next() {
            ensure!(
                last.turn_id == turn
                    && inbox.events.goal == last.goal_id.clone().zip(last.goal_revision),
                "fleet belongs to another goal"
            );
            if last.event_id == id || prior.any(|e| e.event_id == id) {
                return Ok(((), false));
            }
            ensure!(
                matches!(
                    (last.kind, kind),
                    (
                        E::FleetStarted,
                        E::FleetReady | E::FleetFailed | E::FleetDelivered
                    ) | (E::FleetReady, E::FleetDelivered)
                ),
                "obsolete fleet notification"
            );
        }
        inbox.publish(kind, Some(&id), None, None)?;
        inbox.events.rows.last_mut().unwrap().fleet_id = Some(name.to_owned());
        Ok(((), true))
    })
}

pub fn record_question(call_id: &str, question_id: &str, level: Kind) -> Result<()> {
    record(
        E::QuestionCreated,
        Some(call_id),
        Some(question_id),
        Some(level),
    )
}

pub fn record_async_question(
    call_id: &str,
    question_id: &str,
    spec: &serde_json::Value,
) -> Result<()> {
    let (Some(path), Ok(turn)) = (env::var_os(INBOX_ENV), env::var(TURN_ENV)) else {
        return Ok(());
    };
    async_question(Path::new(&path), &turn, call_id, question_id, spec)
}

pub(super) fn async_question(
    path: &Path,
    turn: &str,
    call_id: &str,
    question_id: &str,
    spec: &serde_json::Value,
) -> Result<()> {
    change_for_turn(path, turn, |inbox| {
        inbox.publish(E::QuestionCreated, None, Some(call_id), Some(question_id))?;
        inbox.events.rows.last_mut().unwrap().question_kind =
            Some(i_protocol::question::kind(spec));
        if let Some(options) = spec["options"].as_array().filter(|o| !o.is_empty()) {
            inbox.host.choices.insert(question_id.into(), options.len());
        }
        Ok(((), true))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::steering::*;
    use serde_json::json;

    #[test]
    fn damaged_event_stream_never_accepts_a_new_input_or_rewrites_the_inbox() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("guard.json");
        begin_turn(&path, false, None)?;
        let key = Uuid::new_v4();
        supplement_with_id(&path, "keep", key)?;
        supplement(&path, "later")?;
        let good = std::fs::read(&path)?;
        for fault in 0..7 {
            let mut inbox: Inbox = serde_json::from_slice(&good)?;
            let events = &mut inbox.events;
            match fault {
                0 => events.session_id = "other".into(),
                1 => events.rows[1].session_id = "other".into(),
                2 => events.rows[1].sequence = events.rows[0].sequence,
                3 => events.rows[1].sequence = events.sequence + 1,
                4 => events.rows[1].event_id = events.rows[0].event_id.clone(),
                5 => events.sequence = u64::MAX,
                _ => inbox.items.push(inbox.items[0].clone()),
            }
            let damaged = serde_json::to_vec(&inbox)?;
            std::fs::write(&path, &damaged)?;
            assert!(
                enqueue_local(&path, "never accepted").is_err(),
                "fault {fault}"
            );
            assert_eq!(std::fs::read(&path)?, damaged);
        }
        std::fs::write(&path, &good)?;
        supplement_with_id(&path, "keep", key)?;
        assert!(supplement_with_id(&path, "conflict", key).is_err());
        assert!(enqueue_batch(&path, [(key, "keep")]).is_err());
        assert_eq!(std::fs::read(&path)?, good);
        assert_eq!(load(&path)?.items.len(), 2);
        Ok(())
    }

    #[test]
    fn event_ids_are_idempotent_only_until_consumed_and_cannot_change_kind() -> Result<()> {
        let mut inbox = Inbox::default();
        inbox.bind_events(Path::new("session.json"))?;
        for bad in ["", &"x".repeat(257)] {
            assert!(
                inbox
                    .publish(E::UserSteering, Some(bad), None, None)
                    .is_err()
            );
        }
        let key = "x".repeat(256);
        inbox.publish(E::UserSteering, Some(&key), None, None)?;
        inbox.publish(E::UserSteering, Some(&key), None, None)?;
        assert!(
            inbox
                .publish(E::UserSupplement, Some(&key), None, None)
                .is_err()
        );
        inbox.consume("unmatched");
        assert!(!inbox.events.rows[0].consumed);
        inbox.consume(&key);
        assert!(
            inbox
                .publish(E::UserSteering, Some(&key), None, None)
                .is_err()
        );
        assert_eq!(inbox.events.sequence, 1);
        assert_eq!(inbox.events.rows.len(), 1);
        assert!(inbox.events.rows[0].consumed);
        Ok(())
    }

    #[test]
    fn receipt_pruning_preserves_open_questions_and_prevents_redelivery_in_the_same_turn()
    -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("tail.json");
        let turn = begin_turn(&path, false, None)?;
        let key = Uuid::new_v4();
        let id = key.simple().to_string();
        supplement_with_id(&path, "once", key)?;
        acknowledge(&path, &HashSet::from([id.clone()]))?;
        async_question(&path, &turn, "q", "open", &json!({"options":[]}))?;
        change(&path, |inbox| {
            for _ in 0..=EVENT_TAIL {
                inbox.publish(E::ToolFinished, None, Some("read"), None)?;
            }
            Ok(((), true))
        })?;
        let before = timeline(&path)?;
        assert!(before.iter().any(|e| e.event_id == id && e.consumed));
        assert!(
            before
                .iter()
                .any(|e| e.question_id.as_deref() == Some("open") && !e.consumed)
        );
        assert_eq!(
            before.iter().filter(|e| e.kind == E::ToolFinished).count(),
            EVENT_TAIL as usize
        );
        supplement_with_id(&path, "once", key)?;
        assert!(load(&path)?.items.is_empty());
        assert_eq!(timeline(&path)?.len(), before.len());
        assert_ne!(begin_turn(&path, false, None)?, turn);
        let next = timeline(&path)?;
        assert!(
            !next
                .iter()
                .any(|e| e.event_id == id || e.question_id.is_some())
        );
        Ok(())
    }

    #[test]
    fn fleet_receipts_are_scoped_deduplicated_and_never_steer() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("session.json");
        let turn = begin_turn(&path, false, Some(("g".into(), 1)))?;
        let name = format!("auto-{}", "a".repeat(32));
        let send = |kind, id: &str| fleet_for_turn(&path, &turn, kind, id);
        for bad in ["missing", "auto-1", &format!("auto-{}", ".".repeat(32))] {
            assert!(send(E::FleetStarted, bad).is_err());
        }
        assert!(send(E::UserSteering, &name).is_err());
        for kind in [E::FleetStarted, E::FleetReady, E::FleetDelivered] {
            send(kind, &name)?;
            send(kind, &name)?;
        }
        send(E::FleetReady, &name)?;
        assert!(send(E::FleetFailed, &name).is_err());
        let other = format!("auto-{}", "b".repeat(32));
        send(E::FleetStarted, &other)?;
        send(E::FleetFailed, &other)?;
        let rows: Vec<_> = timeline(&path)?
            .into_iter()
            .filter(|e| e.kind.is_fleet())
            .collect();
        assert_eq!(rows.len(), 5);
        assert!(
            rows.iter()
                .all(|row| row.consumed && !row.interrupts && row.goal_revision == Some(1))
        );
        assert_eq!(rows[2].fleet_id.as_deref(), Some(name.as_str()));
        assert_eq!(
            scheduler(&path)?.decide(Boundary::BeforeEffect),
            Action::Continue
        );
        assert_eq!(begin_turn(&path, true, Some(("g".into(), 2)))?, turn);
        assert!(send(E::FleetDelivered, &name).is_err());
        let next = begin_turn(&path, false, None)?;
        assert!(send(E::FleetStarted, &other).is_err());
        assert!(fleet_for_turn(&path, &next, E::FleetReady, &name).is_err());
        Ok(())
    }

    #[test]
    fn long_tool_ids_remain_distinct_at_completion_and_recovery() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path().canonicalize()?;
        let session = root.join("session.json");
        let path = root.join("inbox.json");
        let turn = begin_turn(&path, false, None)?;
        let prefix = "x".repeat(256);
        let ids = [prefix.clone(), format!("{prefix}A"), format!("{prefix}B")];
        let mut writer = crate::session_log::Writer::open(&session, &root)?;
        writer.commit(
            &[json!({"role":"user","content":"task"})],
            &serde_json::Value::Null,
        )?;
        writer
            .begin(&json!({"calls":ids.each_ref().map(|id|json!({"id":id,"status":"pending"}))}))?;
        let outcomes = [E::ToolFailed, E::ToolFinished, E::ToolFinished];
        for (i, id) in ids.iter().enumerate() {
            writer.tool(id, "executing", None)?;
            record_for_turn(&path, &turn, E::ToolStarted, Some(id), None, None)?;
            writer.tool(
                id,
                "finished",
                Some(&json!({"output":"evidence","_i_harness_outcome":outcomes[i]})),
            )?;
            if i == 1 {
                record_for_turn(&path, &turn, outcomes[i], Some(id), None, None)?;
            }
        }
        drop(writer);
        let before = timeline(&path)?;
        assert!(before[2].consumed, "257-character call was not closed");
        assert!(!before[1].consumed && !before[4].consumed);
        settle(&path, &session, false)?;
        let rows = timeline(&path)?;
        assert!(rows.iter().all(|e| e.consumed));
        assert_eq!(rows.len(), 7);
        for (id, kind) in ids.iter().zip(outcomes) {
            assert_eq!(
                rows.iter()
                    .filter(|e| e.call_id.as_ref() == Some(id))
                    .map(|e| e.kind)
                    .collect::<Vec<_>>(),
                [E::ToolStarted, kind]
            );
        }
        Ok(())
    }

    #[test]
    fn interrupted_tool_events_are_closed_from_the_journal_without_replay() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path().canonicalize()?;
        let session = root.join("session.json");
        let path = root.join("inbox.json");
        let turn = begin_turn(&path, false, None)?;
        let mut writer = crate::session_log::Writer::open(&session, &root)?;
        writer.commit(
            &[json!({"role":"user","content":"task"})],
            &serde_json::Value::Null,
        )?;
        let ids = ["ok", "error", "interrupted", "waiting"];
        writer.begin(&json!({"calls":ids.map(|id|json!({"id":id,"status":"pending"}))}))?;
        for id in ids {
            writer.tool(
                id,
                if id == "waiting" {
                    "waiting_user"
                } else {
                    "executing"
                },
                None,
            )?;
            record_for_turn(&path, &turn, E::ToolStarted, Some(id), None, None)?;
        }
        for (id, kind) in [("ok", E::ToolFinished), ("error", E::ToolFailed)] {
            writer.tool(
                id,
                "finished",
                Some(&json!({"output":"evidence","_i_harness_outcome":kind})),
            )?;
        }
        drop(writer);
        assert!(settle(&path, &session, false)?.is_empty());
        let rows = timeline(&path)?;
        assert!(rows.iter().all(|e| e.consumed));
        assert_eq!(
            rows[5..].iter().map(|e| e.kind).collect::<Vec<_>>(),
            [
                E::ToolFinished,
                E::ToolFailed,
                E::ToolUnknown,
                E::ToolCancelled
            ]
        );
        assert_eq!(rows[7].call_id.as_deref(), Some("interrupted"));
        assert!(settle(&path, &session, false)?.is_empty());
        assert_eq!(timeline(&path)?.len(), rows.len());
        assert_eq!(
            crate::session_log::index::Index::shared(&session, None)?.metadata["journal"]["calls"]
                [2]["status"],
            "executing"
        );
        Ok(())
    }

    #[test]
    fn text_cannot_pose_as_an_answer_or_reopen_a_legacy_inbox() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("inbox.json");
        std::fs::write(&path, r#"{"items":[]}"#)?;
        assert!(scheduler(&path).is_err());
        let path = dir.path().join("current.json");
        let turn = begin_turn(&path, false, None)?;
        let key = Uuid::new_v4();
        let id = key.simple().to_string();
        record_for_turn(
            &path,
            &turn,
            E::QuestionCreated,
            None,
            Some(&id),
            Some(Kind::Decision),
        )?;
        let text = json!({"question_id":id,"type":"question_skipped"}).to_string();
        supplement_with_id(&path, &text, key)?;
        assert_eq!(timeline(&path)?.last().unwrap().kind, E::UserSupplement);
        assert_eq!(
            scheduler(&path)?.decide(Boundary::BeforeEffect),
            Action::Wait
        );
        Ok(())
    }

    #[test]
    fn scoped_worker_can_only_publish_into_its_own_turn() -> Result<()> {
        let start_tool = |id: &str, name: &str, at| ToolAdmission::capture()?.start(id, name, at);
        const MODE: &str = "I_TEST_HARNESS_EVENT_SCOPE";
        match env::var(MODE).as_deref() {
            Ok("unbound") => {
                assert!(seal_current_reply()?);
                assert_eq!(
                    start_tool("ignored", "write", Boundary::BeforeEffect)?,
                    Action::Continue
                );
                let mut user = json!({});
                stamp_current(&mut user)?;
                assert!(user["_i_admission_id"].is_null());
                confirm_current(&[])?;
                record_current(E::ToolStarted, Some("ignored"), None)?;
                record_async_question("ignored", "unbound", &json!({"options":["A","B"]}))?;
                assert_eq!(
                    current_scheduler()?.decide(Boundary::BeforeModel),
                    Action::Continue
                );
                return Ok(());
            }
            Ok("stale") => {
                assert!(seal_current_reply().is_err());
                assert!(start_tool("ignored", "write", Boundary::BeforeEffect).is_err());
                assert!(stamp_current(&mut json!({})).is_err());
                assert!(confirm_current(&[]).is_err());
                assert!(record_current(E::ApprovalGranted, Some("ignored"), None).is_err());
                assert!(
                    record_async_question("ignored", "stale", &json!({"options":["A","B"]}))
                        .is_err()
                );
                assert!(current_scheduler().is_err());
                return Ok(());
            }
            Ok("live") => {
                let mut user = json!({"role":"user","_i_local_input":true});
                stamp_current(&mut user)?;
                assert!(user["_i_admission_id"].is_string());
                assert!(user["_i_reviewed_inputs"].is_null());
                confirm_current(&[user])?;
                record_question("ask", "decision", Kind::Blocking)?;
                assert!(!seal_current_reply()?);
                assert_eq!(
                    start_tool("stale", "write", Boundary::BeforeEffect)?,
                    Action::Wait
                );
                assert_eq!(
                    current_scheduler()?.decide(Boundary::BeforeModel),
                    Action::Wait
                );
                record_current(E::QuestionAnswered, Some("ask"), Some("decision"))?;
                assert_eq!(
                    start_tool("new", "write", Boundary::BeforeEffect)?,
                    Action::Continue
                );
                assert!(start_tool("new", "write", Boundary::BeforeEffect).is_err());
                record_current(E::ToolFinished, Some("new"), None)?;
                assert_eq!(
                    current_scheduler()?.decide(Boundary::BeforeModel),
                    Action::Continue
                );
                return Ok(());
            }
            _ => {}
        }
        let tmp = tempfile::tempdir()?;
        let path = tmp.path().join("a.json");
        let session = tmp.path().join("history.json");
        std::fs::write(
            &session,
            json!({"workspace":tmp.path(),"messages":[],"version":1}).to_string(),
        )?;
        let turn = begin_task(&path, false, None, Some((&session, "first")))?;
        for mode in ["unbound", "stale", "live"] {
            let mut worker = std::process::Command::new(env::current_exe()?);
            worker
                .args([
                    "--exact",
                    "steering::events::tests::scoped_worker_can_only_publish_into_its_own_turn",
                ])
                .env(MODE, mode)
                .env_remove(INBOX_ENV)
                .env_remove(TURN_ENV);
            if mode != "unbound" {
                worker
                    .env(INBOX_ENV, &path)
                    .env(TURN_ENV, if mode == "live" { &turn } else { "wrong" });
            }
            assert!(worker.status()?.success());
        }
        let rows = timeline(&path)?;
        assert_eq!(rows.len(), 5);
        assert!(rows.iter().all(|e| e.call_id.as_deref() != Some("stale")));
        assert_eq!(rows[4].tool_name.as_deref(), Some("write"));
        assert!(rows.iter().all(|e| e.consumed));
        let key = Uuid::new_v4();
        let skip = json!({"type":"question_skipped", "question_id":key.simple().to_string()});
        answer(&path, key, &skip, false)?;
        change(&path, |inbox| {
            for _ in 0..200 {
                inbox.publish(E::ToolFinished, None, Some("read"), None)?;
            }
            Ok(((), true))
        })?;
        let tail = timeline(&path)?;
        assert_eq!(tail.len(), 194);
        assert_eq!(tail[0].kind, E::QuestionAnswered);
        assert!(tail[0].consumed);
        assert_eq!(tail[1].kind, E::QuestionSkipped);
        assert!(!tail[1].consumed);
        assert!(scheduler(&path)?.steering);
        Ok(())
    }

    #[test]
    fn concurrent_approvals_do_not_outlive_a_receipt_or_history_window() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("inbox.json");
        let turn = begin_turn(&path, false, None)?;
        let capture = || ToolAdmission::bound(&path, turn.clone());
        let start = |a: ToolAdmission| a.start("same", "write", Boundary::BeforeEffect);
        let other = capture()?;
        assert_eq!(start(capture()?)?, Action::Continue);
        record_for_turn(&path, &turn, E::ToolFinished, Some("same"), None, None)?;
        assert!(start(other).is_err());
        // A later assistant message may reuse an ID with a fresh approval.
        let stale = capture()?;
        assert_eq!(start(capture()?)?, Action::Continue);
        record_for_turn(&path, &turn, E::ToolFinished, Some("same"), None, None)?;
        change(&path, |inbox| {
            for _ in 0..EVENT_TAIL {
                inbox.publish(E::ToolFinished, None, Some("unrelated"), None)?;
            }
            Ok(((), true))
        })?;
        assert_eq!(start(stale)?, Action::Refresh);
        let prior = capture()?;
        assert_eq!(begin_turn(&path, true, None)?, turn);
        assert_eq!(start(prior)?, Action::Refresh);
        assert!(
            timeline(&path)?
                .iter()
                .all(|row| row.kind != E::ToolStarted)
        );
        Ok(())
    }

    #[test]
    fn admission_rejects_replaced_turn_revision_acknowledged_steering_and_seal() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("inbox.json");
        let turn = begin_turn(&path, false, Some(("g".into(), 1)))?;
        let capture = || ToolAdmission::bound(&path, turn.clone());
        let start = |a: ToolAdmission| a.start("effect", "write", Boundary::BeforeEffect);
        let old = capture()?;
        let verifier = capture()?;
        assert_eq!(begin_turn(&path, true, Some(("g".into(), 2)))?, turn);
        assert_eq!(start(old)?, Action::Revise);
        assert!(verifier.verify_command().is_err());
        capture()?.verify_command()?;
        let interrupted = capture()?;
        let (input, _) = enqueue(&path, "use the other file")?;
        acknowledge(&path, &HashSet::from([input]))?;
        assert_eq!(start(interrupted)?, Action::Refresh);
        let late = capture()?;
        assert!(seal(&path, &turn)?);
        assert!(start(late).is_err());
        assert!(capture().is_err());
        let new = begin_turn(&path, false, None)?;
        let stale = ToolAdmission::bound(&path, new.clone())?;
        let current = begin_turn(&path, false, None)?;
        assert!(start(stale).is_err());
        let cancelled = ToolAdmission::bound(&path, current)?;
        publish(&path, E::CancellationRequested)?;
        assert_eq!(start(cancelled)?, Action::Cancel);
        assert!(
            timeline(&path)?
                .iter()
                .all(|row| row.kind != E::ToolStarted)
        );
        Ok(())
    }

    #[test]
    fn sealing_fences_late_input_without_blocking_followups_or_the_next_turn() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("inbox.json");
        let turn = begin_turn(&path, false, Some(("goal".into(), 5)))?;
        let key = Uuid::new_v4();
        let text = "received during verification";
        supplement_with_id(&path, text, key)?;
        assert!(!seal(&path, &turn)?);
        assert_eq!(take_pending(&path)?, [text]);
        assert!(seal(&path, &turn)?);
        assert!(seal(&path, &turn)?);
        supplement_with_id(&path, text, key)?;
        let before = std::fs::read(&path)?;
        let id = Uuid::new_v4();
        let answer_event =
            json!({"question_id": id.simple().to_string(), "type":"question_answered"});
        for err in [
            enqueue_local(&path, "late").unwrap_err(),
            supplement(&path, "late").unwrap_err(),
            answer(&path, id, &answer_event, true).unwrap_err(),
            enqueue_batch(&path, [(id, "share")]).unwrap_err(),
        ] {
            assert!(err.is::<TurnFinishing>() && err.to_string().contains("/queue"));
        }
        assert_eq!(std::fs::read(&path)?, before);
        assert!(pending(&path)?.is_empty());
        let id = followups::enqueue(&path, "explicit follow-up")?;
        commit_goal(&path, ("goal".into(), 5), || Ok(()))?;
        followups::edit(&path, &id, followups::Edit::Drop)?;
        mark_goal_revision(&path, "goal".into(), 6)?;
        assert!(!seal(&path, &turn)?);
        assert!(commit_goal(&path, ("goal".into(), 5), || panic!("stale goal")).is_err());
        settle(&path, &dir.path().join("session.json"), false)?;
        let next = begin_turn(&path, false, None)?;
        assert!(seal(&path, &turn).is_err());
        std::thread::scope(|s| -> Result<()> {
            let reply = s.spawn(|| seal(&path, &next));
            let input = enqueue_local(&path, "next turn");
            let sealed = reply.join().unwrap()?;
            if sealed {
                assert!(input.unwrap_err().is::<TurnFinishing>());
                assert!(pending(&path)?.is_empty());
            } else {
                assert_eq!(pending(&path)?[0]["id"], input?.0);
            }
            Ok(())
        })?;
        Ok(())
    }

    #[test]
    fn admission_needs_a_commit_and_never_automatically_replays() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let path = tmp.path().join("one.json");
        let session = tmp.path().join("session.json");
        let start = || begin_task(&path, false, None, Some((&session, "pending")));
        let turn = start()?;
        assert!(start().is_err());
        assert!(!timeline(&path)?[0].consumed);
        assert!(!serde_json::to_string(&timeline(&path)?)?.contains("pending"));
        assert_eq!(settle(&path, &session, false)?[0]["text"], "pending");
        assert!(pending(&path)?.is_empty());
        let current = start()?;
        assert!(confirm(&path, &turn, &[]).is_err());
        assert!(confirm(&path, &current, &[]).is_err());
        let id = timeline(&path)?.last().unwrap().event_id.clone();
        confirm(
            &path,
            &current,
            &[json!({"role":"user","_i_local_input":true,"_i_admission_id":id})],
        )?;
        confirm(&path, &current, &[])?;
        assert!(timeline(&path)?.iter().all(|e| e.consumed));
        settle(&path, &session, false)?;
        let other = tmp.path().join("other.json");
        std::fs::copy(&path, &other)?;
        assert!(scheduler(&other).is_err());
        Ok(())
    }

    #[test]
    fn persisted_inputs_at_every_scheduler_boundary() -> Result<()> {
        use Action::*;
        use Boundary::*;
        let dir = tempfile::tempdir()?;
        let read = BeforeTool { independent: true };
        let write = BeforeTool { independent: false };
        for at in [
            BeforeModel,
            BeforeRetry,
            AfterModel,
            read,
            write,
            BeforeEffect,
            AfterTool,
            BeforeGoalCommit,
            BeforeFinish,
        ] {
            for kind in [
                E::UserFollowUp,
                E::UserSupplement,
                E::UserSteering,
                E::QuestionAnswered,
                E::GoalAmended,
                E::CancellationRequested,
            ] {
                let path = dir.path().join(format!("{}.json", Uuid::new_v4()));
                let (turn, _, _) =
                    begin_worker(&path, false, Some(("goal".into(), 1)), None, None, &[])?;
                let proposal = ToolAdmission::bound(&path, turn.clone())?;
                let expected = match kind {
                    E::UserFollowUp => {
                        followups::enqueue(&path, "next")?;
                        Continue
                    }
                    E::UserSupplement => {
                        supplement(&path, "extra")?;
                        if matches!(
                            at,
                            BeforeModel | BeforeRetry | BeforeGoalCommit | BeforeFinish
                        ) {
                            Refresh
                        } else {
                            Continue
                        }
                    }
                    E::UserSteering => {
                        enqueue_local(&path, "change")?;
                        Refresh
                    }
                    E::QuestionAnswered => {
                        let q = Uuid::new_v4();
                        let key = q.simple().to_string();
                        async_question(&path, &turn, "q", &key, &json!({"options":["A","B"]}))?;
                        assert_eq!(scheduler(&path)?.decide(read), Continue);
                        assert_eq!(scheduler(&path)?.decide(write), Wait);
                        let choice =
                            json!({"question_id":key,"type":"question_answered","choice":1});
                        answer(&path, q, &choice, false)?;
                        answer(&path, q, &choice, false)?;
                        assert_eq!(pending(&path)?.len(), 1);
                        Refresh
                    }
                    E::GoalAmended => {
                        mark_goal_revision(&path, "goal".into(), 2)?;
                        Revise
                    }
                    _ => {
                        publish(&path, kind)?;
                        Cancel
                    }
                };
                assert_eq!(scheduler(&path)?.decide(at), expected, "{kind:?} at {at:?}");
                if at == BeforeEffect {
                    let marker = path.with_extension("effect");
                    if proposal.start("write", "write", at)? == Continue {
                        std::fs::write(&marker, "effect")?;
                    }
                    assert_eq!(marker.exists(), expected == Continue);
                    assert_eq!(
                        timeline(&path)?
                            .iter()
                            .filter(|e| e.kind == E::ToolStarted)
                            .count(),
                        usize::from(expected == Continue)
                    );
                }
                if at == BeforeGoalCommit {
                    let mut writes = 0;
                    let result = commit_goal(&path, ("goal".into(), 1), || {
                        writes += 1;
                        Ok(())
                    });
                    assert_eq!(result.is_ok(), expected == Continue);
                    assert_eq!(writes, usize::from(expected == Continue));
                }
            }
        }
        Ok(())
    }

    #[test]
    fn ordered_delivery_fences_stale_workers_and_goal_commits() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let path = tmp.path().join("session-key.json");
        let session = tmp.path().join("history.json");
        let turn = begin_turn(&path, false, Some(("goal".into(), 5)))?;
        let key = Uuid::new_v4();
        let id = key.simple().to_string();
        let event =
            |kind, level| record_for_turn(&path, &turn, kind, Some("tool"), Some(&id), level);
        event(E::QuestionCreated, Some(Kind::Decision))?;
        assert_eq!(
            scheduler(&path)?.decide(Boundary::BeforeEffect),
            Action::Wait
        );
        let binding = || ("goal".into(), 5);
        assert!(commit_goal(&path, binding(), || panic!("unresolved question")).is_err());
        let response = json!({"question_id":id,"type":"question_answered","choice":1});
        answer(&path, key, &response, false)?;
        answer(&path, key, &response, false)?;
        let conflict = json!({"question_id":id,"type":"question_skipped"});
        assert!(answer(&path, key, &conflict, false).is_err());
        assert_eq!(
            scheduler(&path)?.decide(Boundary::AfterTool),
            Action::Refresh
        );
        let remote = Uuid::new_v4();
        assert_eq!(
            enqueue_batch(&path, [(remote, "remote"), (remote, "remote")])?,
            2
        );
        let view = handle("before_turn", json!({"messages":[]}), &path)?;
        assert_eq!(view["messages"][0]["content"], response.to_string());
        assert_eq!(view["messages"][1]["content"], "remote");
        handle("after_save", view, &path)?;
        assert_eq!(enqueue_batch(&path, [(remote, "remote")])?, 0);
        assert_eq!(
            scheduler(&path)?.decide(Boundary::BeforeModel),
            Action::Continue
        );
        assert!(commit_goal(&path, ("goal".into(), 4), || panic!("stale revision")).is_err());
        assert!(commit_goal(&path, ("other".into(), 5), || panic!("wrong goal")).is_err());
        let fail = commit_goal(&path, binding(), || anyhow::bail!("disk failure"));
        assert!(fail.is_err() && !timeline(&path)?.iter().any(|e| e.kind == E::GoalCompleted));
        commit_goal(&path, binding(), || Ok(()))?;
        let history = timeline(&path)?;
        assert!(
            history
                .windows(2)
                .all(|pair| pair[0].sequence + 1 == pair[1].sequence)
        );
        assert!(
            history
                .iter()
                .all(|e| e.turn_id == turn && e.goal_revision == Some(5) && e.consumed)
        );
        let answer = history
            .iter()
            .find(|e| e.kind == E::QuestionAnswered)
            .unwrap();
        assert_eq!(answer.question_id.as_ref(), Some(&id));
        assert_eq!(history.last().unwrap().kind, E::GoalCompleted);
        settle(&path, &session, false)?;
        let next = begin_turn(&path, false, Some(("new".into(), 0)))?;
        assert_ne!(next, turn);
        assert!(event(E::ToolFinished, None).is_err());
        assert!(mark_goal_revision(&path, "old".into(), 1).is_err());
        mark_goal_revision(&path, "new".into(), 1)?;
        mark_goal_revision(&path, "new".into(), 1)?;
        mark_goal_revision(&path, "new".into(), 2)?;
        assert!(mark_goal_revision(&path, "new".into(), 1).is_err());
        assert_eq!(
            scheduler(&path)?.decide(Boundary::BeforeRetry),
            Action::Revise
        );
        publish(&path, E::CancellationRequested)?;
        assert_eq!(
            scheduler(&path)?.decide(Boundary::AfterTool),
            Action::Cancel
        );
        settle(&path, &session, false)?;
        assert_eq!(
            scheduler(&path)?.decide(Boundary::BeforeModel),
            Action::Continue
        );
        Ok(())
    }
}
