//! Short-lived controls for one checkpoint. A proposal is not a task, a
//! durable submission, or permission to write a goal from the transport.
use super::{Access, Delivery, GoalAction, GoalStatus, Host, Request, Response};
use anyhow::{Context, Result, ensure};
use std::{collections::VecDeque, time::Instant};
use uuid::Uuid;

const EXPIRY_SECS: u64 = 120;
const MAX_PROPOSALS: usize = 8;

struct Ticket {
    id: Uuid,
    issued: Instant,
    access: Access,
}

struct Proposal {
    id: Uuid,
    received: Instant,
    arg: String,
    announced: bool,
}

#[derive(Default)]
pub(super) struct Controls {
    pub(super) epoch: u64,
    running: bool,
    revision: String,
    tickets: VecDeque<Ticket>,
    proposals: VecDeque<Proposal>,
}

impl Controls {
    pub(super) fn reset(&mut self) {
        *self = Self {
            epoch: self.epoch.wrapping_add(1),
            ..Self::default()
        };
    }

    fn expire(&mut self) {
        self.tickets
            .retain(|t| t.issued.elapsed().as_secs() < EXPIRY_SECS);
        self.proposals
            .retain(|p| p.received.elapsed().as_secs() < EXPIRY_SECS);
    }
}

impl Host {
    pub fn set_goal_running(&mut self, running: bool) {
        let running = running && self.active_turn().is_some() && !self.private_turn();
        if self.goals.running != running {
            self.goals.reset();
            self.goals.running = running;
        }
    }

    fn can_propose(&self) -> bool {
        !self.background
            && !self.stop_when_idle
            && self.active_turn().is_none()
            && !self
                .journal
                .entries
                .iter()
                .any(|e| matches!(e.receipt.delivery, Delivery::Queued | Delivery::Claimed))
    }

    pub(super) fn goal_control(
        &mut self,
        access: Access,
        request: Request,
        mut goal: Option<GoalStatus>,
    ) -> Response {
        let rejected = Response::Rejected {
            reason: "goal action unavailable; refresh /goal".into(),
        };
        let can_propose = self.can_propose();
        let controls = &mut self.goals;
        controls.expire();
        let revision = goal
            .as_mut()
            .map(|g| std::mem::take(&mut g.revision))
            .unwrap_or_default();
        if revision != controls.revision {
            controls.tickets.clear();
            controls.proposals.clear();
            controls.revision = revision;
        }
        let actionable = goal.as_ref().is_some_and(|g| !g.done)
            && !controls.revision.is_empty()
            && !self.interrupt
            && (controls.running || can_propose);
        if matches!(request, Request::GoalStatus) {
            if let Some(g) = goal.as_mut() {
                g.running = controls.running;
                g.ticket = actionable.then(|| {
                    if controls.tickets.len() >= 32 {
                        controls.tickets.pop_front();
                    }
                    let id = Uuid::new_v4();
                    controls.tickets.push_back(Ticket {
                        id,
                        issued: Instant::now(),
                        access,
                    });
                    id
                });
            }
            return Response::GoalStatus { goal };
        }
        let Request::GoalAction { ticket, action } = request else {
            return rejected;
        };
        let Some(pos) = controls
            .tickets
            .iter()
            .position(|t| t.id == ticket && t.access == access)
        else {
            return rejected;
        };
        controls.tickets.remove(pos);
        if !actionable {
            return rejected;
        }
        if controls.running {
            if !matches!(action, GoalAction::Pause) {
                return rejected;
            }
            self.interrupt = true;
            controls.tickets.clear();
        } else {
            if controls.proposals.len() >= MAX_PROPOSALS {
                return rejected;
            }
            let arg = match action {
                GoalAction::Resume => "resume".to_owned(),
                GoalAction::Edit(text)
                    if !text.trim().is_empty()
                        && text.len() <= 1024
                        && !text.chars().any(char::is_control) =>
                {
                    format!("edit {}", text.trim())
                }
                _ => return rejected,
            };
            controls.proposals.push_back(Proposal {
                id: Uuid::new_v4(),
                received: Instant::now(),
                arg,
                announced: false,
            });
        }
        if let Some(wake) = &self.console_wake {
            wake();
        }
        Response::Accepted
    }

    /// Only the foreground owner is shown the confirmation ID and exact argument.
    pub fn goal_notice(&mut self) -> Option<String> {
        if self.goals.proposals.is_empty() || !self.can_propose() {
            return None;
        }
        self.goals.expire();
        let p = self.goals.proposals.front_mut()?;
        if std::mem::replace(&mut p.announced, true) {
            return None;
        }
        Some(format!(
            "[Share goal request: {:?}. Accept as a LOCAL goal action: /goal accept {} or /goal reject {}]",
            p.arg, p.id, p.id
        ))
    }

    /// The caller checks the returned revision under the actual goal lock.
    pub fn resolve_goal_proposal(
        &mut self,
        id: Uuid,
        accept: bool,
    ) -> Result<Option<(String, String)>> {
        ensure!(self.can_propose(), "finish current work first");
        self.goals.expire();
        let p = self
            .goals
            .proposals
            .front()
            .filter(|p| p.id == id && p.announced)
            .context("unknown or expired goal request")?;
        if !accept {
            self.goals.proposals.pop_front();
            return Ok(None);
        }
        let action = (p.arg.clone(), self.goals.revision.clone());
        self.goals.reset();
        Ok(Some(action))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::share::SessionHost;

    fn status(revision: &str) -> GoalStatus {
        GoalStatus {
            done: false,
            checked: false,
            turn: 1,
            max_turns: 3,
            budget: None,
            progress: 1,
            blocked: false,
            running: false,
            ticket: None,
            revision: revision.to_owned(),
        }
    }

    fn inspect(host: &SessionHost) -> Result<GoalStatus> {
        let Response::GoalStatus { goal: Some(info) } =
            host.dispatch(Access::Control, Request::GoalStatus)?
        else {
            anyhow::bail!("no goal")
        };
        assert!(info.revision.is_empty());
        assert!(serde_json::to_value(&info)?.get("revision").is_none());
        Ok(info)
    }

    #[test]
    fn controls_are_scoped_to_one_live_goal_turn_and_role() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let owner = SessionHost::open(dir.path(), None)?;
        owner.state()?.foreground_share(Some(Access::Control));
        owner.state()?.goal_reader(|| Ok(Some(status("private"))));
        let pause = |access, ticket| {
            owner.dispatch(
                access,
                Request::GoalAction {
                    ticket,
                    action: GoalAction::Pause,
                },
            )
        };
        let stale = inspect(&owner)?.ticket.unwrap();
        owner.begin("current", false, None)?;
        assert!(inspect(&owner)?.ticket.is_none());
        owner.state()?.set_goal_running(true);
        assert!(matches!(
            pause(Access::Control, stale)?,
            Response::Rejected { .. }
        ));
        let info = inspect(&owner)?;
        assert!(info.running);
        let ticket = info.ticket.unwrap();
        for role in [Access::Owner, Access::Submit, Access::View] {
            assert!(matches!(pause(role, ticket)?, Response::Rejected { .. }));
        }
        assert!(!owner.state()?.interrupt);
        assert_eq!(pause(Access::Control, ticket)?, Response::Accepted);
        assert!(owner.state()?.interrupt);
        owner.finish(130, &dir.path().join("inbox"))?;
        owner.begin("new", false, None)?;
        owner.state()?.set_goal_running(true);
        assert!(matches!(
            pause(Access::Control, ticket)?,
            Response::Rejected { .. }
        ));
        let ticket = inspect(&owner)?.ticket.unwrap();
        owner.state()?.foreground_share(None);
        assert!(matches!(
            pause(Access::Control, ticket)?,
            Response::Rejected { .. }
        ));
        assert!(!owner.state()?.interrupt);
        Ok(())
    }

    #[test]
    fn goal_actions_expire_and_cannot_follow_a_changed_checkpoint() -> Result<()> {
        use std::{
            sync::{
                Arc,
                atomic::{AtomicBool, Ordering},
            },
            time::Duration,
        };
        let dir = tempfile::tempdir()?;
        let owner = SessionHost::open(dir.path(), None)?;
        owner.state()?.foreground_share(Some(Access::Control));
        let updated = Arc::new(AtomicBool::new(false));
        let flag = updated.clone();
        owner.state()?.goal_reader(move || {
            Ok(Some(status(if flag.load(Ordering::Relaxed) {
                "new"
            } else {
                "old"
            })))
        });
        let resume = |ticket| {
            owner.dispatch(
                Access::Control,
                Request::GoalAction {
                    ticket,
                    action: GoalAction::Resume,
                },
            )
        };
        let expiry = Duration::from_secs(EXPIRY_SECS);
        let ticket = inspect(&owner)?.ticket.unwrap();
        owner.state()?.goals.tickets.front_mut().unwrap().issued -= expiry;
        assert!(matches!(resume(ticket)?, Response::Rejected { .. }));
        assert_eq!(
            resume(inspect(&owner)?.ticket.unwrap())?,
            Response::Accepted
        );
        {
            let mut state = owner.state()?;
            assert!(state.goal_notice().is_some());
            let p = state.goals.proposals.front_mut().unwrap();
            p.received -= expiry;
            let id = p.id;
            assert!(state.resolve_goal_proposal(id, true).is_err());
        }
        assert_eq!(
            resume(inspect(&owner)?.ticket.unwrap())?,
            Response::Accepted
        );
        let ticket = inspect(&owner)?.ticket.unwrap();
        updated.store(true, Ordering::Relaxed);
        assert!(matches!(resume(ticket)?, Response::Rejected { .. }));
        assert!(owner.state()?.goal_notice().is_none());
        Ok(())
    }

    #[test]
    fn proposals_are_fifo_one_shot_revocable_and_never_queued_as_tasks() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let owner = SessionHost::open(dir.path(), None)?;
        owner.state()?.foreground_share(Some(Access::Control));
        owner
            .state()?
            .goal_reader(|| Ok(Some(status("revision-1"))));
        let edit = |ticket, text: &str| {
            owner.dispatch(
                Access::Control,
                Request::GoalAction {
                    ticket,
                    action: GoalAction::Edit(text.to_owned()),
                },
            )
        };
        for invalid in [" ", "bad\n/goal resume", "\u{1b}[1A", &"x".repeat(1025)] {
            assert!(matches!(
                edit(inspect(&owner)?.ticket.unwrap(), invalid)?,
                Response::Rejected { .. }
            ));
        }
        let ticket = inspect(&owner)?.ticket.unwrap();
        assert_eq!(edit(ticket, "FIRST")?, Response::Accepted);
        assert!(matches!(edit(ticket, "REPLAY")?, Response::Rejected { .. }));
        assert_eq!(
            edit(inspect(&owner)?.ticket.unwrap(), "SECOND")?,
            Response::Accepted
        );
        let ticket = inspect(&owner)?.ticket.unwrap();
        assert_eq!(
            owner.dispatch(
                Access::Control,
                Request::GoalAction {
                    ticket,
                    action: GoalAction::Resume
                }
            )?,
            Response::Accepted
        );
        {
            let mut state = owner.state()?;
            assert!(state.journal.entries.is_empty());
            assert!(state.goal_notice().unwrap().contains("FIRST"));
            assert!(state.goal_notice().is_none());
            let ids = state
                .goals
                .proposals
                .iter()
                .map(|p| p.id)
                .collect::<Vec<_>>();
            assert!(state.resolve_goal_proposal(ids[1], true).is_err());
            assert!(state.resolve_goal_proposal(ids[0], false)?.is_none());
            assert!(state.goal_notice().unwrap().contains("SECOND"));
            assert_eq!(
                state.resolve_goal_proposal(ids[1], true)?,
                Some(("edit SECOND".into(), "revision-1".into()))
            );
            assert!(state.resolve_goal_proposal(ids[1], true).is_err());
            assert!(state.resolve_goal_proposal(ids[2], true).is_err());
            assert!(state.journal.entries.is_empty());
        }
        assert_eq!(
            edit(inspect(&owner)?.ticket.unwrap(), "NEW")?,
            Response::Accepted
        );
        owner.state()?.foreground_share(None);
        assert!(owner.state()?.goal_notice().is_none());
        owner.state()?.background = true;
        assert!(inspect(&owner)?.ticket.is_none());
        Ok(())
    }
}
