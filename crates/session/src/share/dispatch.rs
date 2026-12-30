//! Host capability checks and live requests. No transport I/O.
use super::{Access, Host, HostEvent, Request, Response};
#[cfg(any(unix, test))]
use anyhow::{Result, ensure};
use serde_json::Value;

impl Access {
    pub(super) fn operator(self) -> bool {
        matches!(self, Self::Control | Self::Owner)
    }
    fn writable(self) -> bool {
        self != Self::View
    }
}

impl Host {
    pub fn grant_terminal(
        &mut self,
        job: u64,
        tail: impl Fn() -> Option<String> + Send + 'static,
        input: Option<super::TerminalInput>,
    ) -> anyhow::Result<()> {
        anyhow::ensure!(
            (self.background || self.foreground == Some(Access::Control))
                && !self.private_turn()
                && !self.stop_when_idle,
            "start a background host or foreground control share first"
        );
        self.terminal = Some(super::TerminalGrant {
            job,
            tail: Box::new(tail),
            input,
            ticket: uuid::Uuid::new_v4(),
        });
        Ok(())
    }

    pub fn revoke_terminal(&mut self) {
        self.terminal = None;
    }

    pub fn foreground_share(&mut self, access: Option<Access>) {
        self.goals.reset();
        self.revoke_control_tasks();
        self.revoke_terminal();
        self.foreground = access.filter(|a| matches!(a, Access::Submit | Access::Control));
        self.controller = None;
        self.gate = None;
        self.decision = None;
        self.interrupt = false;
        self.models.clear();
        if self.question.take().is_some() {
            let _ = self.emit(HostEvent::Question { question: None });
        }
    }

    pub fn revoke_control_tasks(&mut self) {
        for entry in &mut self.journal.entries {
            entry.control = false;
        }
    }

    pub fn take_control_task(&mut self, id: uuid::Uuid) -> bool {
        self.foreground == Some(Access::Control)
            && !self.background
            && self
                .journal
                .entries
                .iter_mut()
                .find(|e| e.input.id == id)
                .is_some_and(|e| std::mem::take(&mut e.control))
    }

    pub fn shared_input(&self) -> bool {
        self.background || self.foreground.is_some()
    }

    pub fn remote_questions(&self) -> bool {
        self.shared_input()
            && !self.private_turn()
            && self.active_turn().is_some()
            && !self.interrupt
            && !self.stop_when_idle
    }

    pub fn local_reply(&mut self, response: Value) -> Value {
        if self.question.take().is_some() {
            let _ = self.emit(HostEvent::Question { question: None });
        }
        self.reply.take().unwrap_or(response)
    }

    fn controller_live(&self) -> bool {
        self.controller.is_some_and(|t| t.elapsed().as_secs() < 8)
    }

    fn approval_ready(&self) -> bool {
        self.active_turn().is_some()
            && self.question.is_none()
            && self.reply.is_none()
            && (self.background || self.foreground == Some(Access::Control))
            && !self.private_turn()
            && !self.stop_when_idle
            && !self.interrupt
            && self.controller_live()
            && self
                .gate
                .as_ref()
                .is_none_or(|g| g.2.elapsed().as_secs() < 120)
    }

    fn close_approval(&mut self) {
        self.decision = None;
        if self.gate.take().is_some() {
            let _ = self.emit(HostEvent::ApprovalChanged);
        }
    }

    pub fn local_approval(&mut self, allow: bool) -> bool {
        let remote = self
            .decision
            .filter(|_| self.gate.is_some() && self.approval_ready());
        self.close_approval();
        remote.unwrap_or(allow)
    }

    pub(super) fn allows_remote_data(&self, access: Access, request: &Request) -> bool {
        (self.background || self.foreground == Some(access))
            && !self.private_turn()
            && !self.stop_when_idle
            && match request {
                Request::Models => access.writable(),
                Request::History { .. }
                | Request::Image { .. }
                | Request::Control
                | Request::Interrupt { .. } => access.writable(),
                Request::Decide { .. } => access.operator(),
                Request::TerminalTail | Request::TerminalInput { .. } => access == Access::Control,
                _ => false,
            }
    }
}

impl Host {
    #[cfg(any(unix, test))]
    pub fn ask(&mut self, spec: &Value) -> Result<()> {
        ensure!(self.remote_questions(), "question unavailable");
        ensure!(
            self.question.is_none() && self.reply.is_none() && self.gate.is_none(),
            "already waiting"
        );
        let question = serde_json::json!({"id":uuid::Uuid::new_v4(),"spec":spec});
        self.emit(HostEvent::Question {
            question: Some(question.clone()),
        })?;
        self.question = Some(question);
        Ok(())
    }

    #[cfg(any(unix, test))]
    pub fn take_reply(&mut self) -> Option<Value> {
        self.reply.take()
    }

    #[cfg(unix)]
    pub fn take_interrupt(&mut self) -> bool {
        std::mem::take(&mut self.interrupt)
    }

    #[cfg(unix)]
    pub fn can_offer_approval(&self) -> bool {
        self.background || (self.foreground == Some(Access::Control) && self.controller_live())
    }

    #[cfg(unix)]
    pub fn approval(&mut self, description: Option<String>) -> Option<bool> {
        if !self.approval_ready() {
            self.close_approval();
            return self.background.then_some(false);
        }
        if self.gate.is_none() {
            let Some(description) = description else {
                return self.background.then_some(false);
            };
            self.gate = Some((uuid::Uuid::new_v4(), description, std::time::Instant::now()));
            let _ = self.emit(HostEvent::ApprovalChanged);
        }
        let allow = self.decision?;
        self.close_approval();
        Some(allow)
    }

    pub(super) fn request(&mut self, access: Access, request: Request) -> Response {
        self.last_contact = std::time::Instant::now();
        let owner = self.allows_remote_data(access, &request);
        match request {
            Request::OwnerTerminal { command } => {
                if access == Access::Owner
                    && self.background
                    && !self.stop_when_idle
                    && command.len() <= 8192
                    && !command.chars().any(char::is_control)
                    && let Some(mut jobs) = self.jobs.take()
                {
                    let result = jobs.command(self, &command);
                    self.jobs = Some(jobs);
                    return match result {
                        Ok(text) => Response::OwnerTerminal { text },
                        Err(error) => Response::Rejected {
                            reason: error.to_string(),
                        },
                    };
                }
                Response::Rejected {
                    reason: "requires a local detached host".into(),
                }
            }
            Request::TerminalTail if owner => {
                if let Some(grant) = &self.terminal
                    && let Some(text) = (grant.tail)()
                {
                    return Response::Terminal {
                        job: grant.job,
                        text,
                        ticket: grant.input.as_ref().map(|_| grant.ticket),
                    };
                }
                Response::Rejected {
                    reason: "terminal unavailable".into(),
                }
            }
            Request::TerminalInput { ticket, line } if owner => {
                if let Some(grant) = &mut self.terminal
                    && ticket == grant.ticket
                    && line.len() <= 4096
                    && !line.chars().any(char::is_control)
                    && let Some(input) = &grant.input
                {
                    // Spend before queuing: an uncertain acknowledgement cannot replay input.
                    grant.ticket = uuid::Uuid::new_v4();
                    if input(&line) {
                        return Response::Accepted;
                    }
                }
                Response::Rejected {
                    reason: "terminal input unavailable".into(),
                }
            }
            Request::Control if owner => {
                if access.operator() {
                    // A late heartbeat may start a new lease, never revive the previous prompt.
                    let now = std::time::Instant::now();
                    if self.gate.is_some() && !self.approval_ready() {
                        self.close_approval();
                    }
                    self.controller = Some(now);
                }
                Response::Control {
                    phase: super::Phase::of(self.active_turn(),self.question.is_some(),self.gate.is_some()),
                    queued: self.journal.entries.iter().filter(|e|e.receipt.delivery==super::Delivery::Queued).count(),
                    turn:self.active_turn(),
                    gate:self.gate.as_ref().filter(|_| access.operator()).map(|(id,description,_)|serde_json::json!({"id":id,"description":description}))
                }
            }
            Request::Interrupt { turn }
                if owner && self.active_turn() == Some(turn) && !self.interrupt =>
            {
                self.interrupt = true;
                self.close_approval();
                Response::Accepted
            }
            Request::Decide { id, allow }
                if owner
                    && self.decision.is_none()
                    && self.gate.as_ref().is_some_and(|g| g.0 == id)
                    && self.approval_ready() =>
            {
                self.decision = Some(allow);
                Response::Accepted
            }
            Request::Models
            | Request::GoalStatus
            | Request::GoalAction { .. }
            | Request::ContextStatus
            | Request::TerminalTail
            | Request::TerminalInput { .. }
            | Request::History { .. }
            | Request::Image { .. }
            | Request::Control
            | Request::Interrupt { .. }
            | Request::Decide { .. } => Response::Rejected {
                reason: "inactive or unauthorized control".into(),
            },
            Request::Answer { id, text } => {
                if access.writable()
                    && !self.interrupt
                    && !self.stop_when_idle
                    && let Some(question) = &self.question
                    && question["id"] == id.to_string()
                    && let Some(reply) =
                        crate::dialogue::question_response(&question["spec"], &text)
                {
                    self.reply = Some(reply);
                    self.question = None;
                    let _ = self.emit(HostEvent::Question { question: None });
                    Response::AnswerAccepted
                } else {
                    Response::Rejected {
                        reason: "invalid answer or question no longer pending".into(),
                    }
                }
            }
            Request::StopHost if access == Access::Owner && self.background => {
                self.stop_when_idle = true;
                Response::HostInfo {
                    background: true,
                    stopping: true,
                }
            }
            Request::HostInfo => Response::HostInfo {
                background: self.background,
                stopping: self.stop_when_idle,
            },
            Request::StopHost => Response::Rejected {
                reason: "not a background host".into(),
            },
            Request::Status => Response::Status {
                cursor: self.cursor(),
                active_turn: self.active_turn().filter(|_| !self.private_turn()),
                question: self.question.clone(),
            },
            Request::WaitTurn { turn } => {
                if access == Access::Owner {
                    if self.active_turn() == Some(turn) && !self.private_turn() {
                        return Response::Turn { status: None };
                    }
                    if let Some((_, status)) =
                        self.finished_turns.iter().find(|(id, _)| *id == turn)
                    {
                        return Response::Turn {
                            status: Some(*status),
                        };
                    }
                }
                Response::Rejected {
                    reason: "turn unavailable".into(),
                }
            }
            Request::Events { cursor } | Request::Wait { cursor } => Response::Events {
                page: self.events.page(cursor, access),
            },
            Request::Lookup { id } => {
                let receipt = self
                    .journal
                    .entries
                    .iter()
                    .find(|e| e.input.id == id)
                    .map(|e| e.receipt)
                    .or_else(|| self.journal.recent.iter().find(|r| r.0 == id).map(|r| r.2));
                match receipt {
                    Some(receipt) if access.writable() && !self.private_turn() => {
                        Response::Receipt { receipt }
                    }
                    _ => Response::Rejected {
                        reason: "receipt unavailable".into(),
                    },
                }
            }
            Request::Submit { input }
                if access.writable()
                    && !self.stop_when_idle
                    && (access == Access::Owner
                        || ((self.background || self.foreground == Some(access))
                            && input.intent == super::Intent::FollowUp)) =>
            {
                self.submit_from(input, access == Access::Control && !self.background)
                    .map_or_else(
                        |error| Response::Rejected {
                            reason: error.to_string(),
                        },
                        |receipt| Response::Receipt { receipt },
                    )
            }
            Request::Submit { .. } => Response::Rejected {
                reason: "read-only attachment".into(),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn rejected(response: Response) {
        assert!(
            matches!(response, Response::Rejected { .. }),
            "{response:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn live_approval_expires_on_disconnect_timeout_or_interruption() -> Result<()> {
        use std::time::Duration;
        let dir = tempfile::tempdir()?;
        let mut host = Host::open(dir.path().join("journal"))?;
        host.foreground_share(Some(Access::Control));
        let turn = host.start_turn()?;
        let send = |host: &mut Host, request| host.request(Access::Control, request);
        send(&mut host, Request::Control);
        assert_eq!(host.approval(None), None);
        assert!(host.gate.is_none());
        for reason in ["disconnect", "timeout", "interrupt"] {
            send(&mut host, Request::Control);
            assert_eq!(host.approval(Some("save".into())), None);
            let id = host.gate.as_ref().unwrap().0;
            let approve = || Request::Decide { id, allow: true };
            assert_eq!(send(&mut host, approve()), Response::Accepted);
            match reason {
                "disconnect" => *host.controller.as_mut().unwrap() -= Duration::from_secs(9),
                "timeout" => host.gate.as_mut().unwrap().2 -= Duration::from_secs(121),
                _ => {
                    assert_eq!(
                        send(&mut host, Request::Interrupt { turn }),
                        Response::Accepted
                    );
                    rejected(send(&mut host, Request::Interrupt { turn }));
                    rejected(send(&mut host, approve()));
                }
            }
            assert_eq!(host.approval(None), None);
            assert!(host.gate.is_none());
            assert!(!host.local_approval(false));
            rejected(send(&mut host, approve()));
        }
        assert!(host.take_interrupt());
        assert!(!host.take_interrupt());
        send(&mut host, Request::Control);
        host.approval(Some("new prompt".into()));
        let id = host.gate.as_ref().unwrap().0;
        assert_eq!(
            send(&mut host, Request::Decide { id, allow: false }),
            Response::Accepted
        );
        assert_eq!(host.approval(None), Some(false));
        assert!(host.local_approval(true));
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn expired_approval_cannot_be_renewed_by_a_late_heartbeat() -> Result<()> {
        use std::time::Duration;
        let dir = tempfile::tempdir()?;
        for background in [false, true] {
            let mut host = Host::open(dir.path().join(format!("journal-{background}")))?;
            if background {
                host.on_wake(true, || {});
            } else {
                host.foreground_share(Some(Access::Control));
            }
            let turn = host.start_turn()?;
            let send = |host: &mut Host, request| host.request(Access::Control, request);
            for missed_heartbeat in [true, false] {
                for pending in [false, true] {
                    send(&mut host, Request::Control);
                    assert_eq!(host.approval(Some("first".into())), None);
                    let id = host.gate.as_ref().unwrap().0;
                    let allow = || Request::Decide { id, allow: true };
                    if pending {
                        assert_eq!(send(&mut host, allow()), Response::Accepted);
                    }
                    if missed_heartbeat {
                        *host.controller.as_mut().unwrap() -= Duration::from_secs(8);
                    } else {
                        host.gate.as_mut().unwrap().2 -= Duration::from_secs(120);
                    }
                    assert!(matches!(
                        send(&mut host, Request::Control),
                        Response::Control { gate: None, .. }
                    ));
                    rejected(send(&mut host, allow()));
                    assert_eq!(host.approval(None), background.then_some(false));
                    assert!(host.gate.is_none() && host.decision.is_none());
                    assert_eq!(host.approval(Some("next".into())), None);
                    let fresh = host.gate.as_ref().unwrap().0;
                    assert_ne!(fresh, id);
                    rejected(send(&mut host, allow()));
                    assert!(
                        matches!(send(&mut host, Request::Control), Response::Control {
                        gate: Some(gate), ..
                    } if gate["id"] == fresh.to_string())
                    );
                    assert_eq!(
                        send(
                            &mut host,
                            Request::Decide {
                                id: fresh,
                                allow: true
                            }
                        ),
                        Response::Accepted
                    );
                    assert_eq!(host.approval(None), Some(true));
                }
            }
            host.end_turn(turn)?;
        }
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn stale_remote_decisions_never_override_a_local_denial() -> Result<()> {
        use std::time::Duration;
        let dir = tempfile::tempdir()?;
        let mut host = Host::open(dir.path().join("journal"))?;
        host.foreground_share(Some(Access::Control));
        let turn = host.start_turn()?;
        let send = |host: &mut Host, request| host.request(Access::Control, request);
        for reason in ["disconnect", "timeout", "interrupt", "current"] {
            send(&mut host, Request::Control);
            host.approval(Some("save".into()));
            let id = host.gate.as_ref().unwrap().0;
            let allow = || Request::Decide { id, allow: true };
            assert_eq!(send(&mut host, allow()), Response::Accepted);
            match reason {
                "disconnect" => *host.controller.as_mut().unwrap() -= Duration::from_secs(8),
                "timeout" => host.gate.as_mut().unwrap().2 -= Duration::from_secs(120),
                "interrupt" => {
                    assert_eq!(
                        send(&mut host, Request::Interrupt { turn }),
                        Response::Accepted
                    );
                    assert!(host.take_interrupt());
                }
                _ => {}
            }
            assert_eq!(host.local_approval(false), reason == "current", "{reason}");
            assert!(host.gate.is_none() && host.decision.is_none());
            rejected(send(&mut host, allow()));
        }
        send(&mut host, Request::Control);
        host.approval(Some("expired".into()));
        let id = host.gate.as_ref().unwrap().0;
        *host.controller.as_mut().unwrap() -= Duration::from_secs(8);
        rejected(send(&mut host, Request::Decide { id, allow: true }));
        assert!(host.decision.is_none());
        assert!(host.local_approval(true));
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn interruption_disables_remote_questions_before_the_console_consumes_it() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut host = Host::open(dir.path().join("journal"))?;
        host.foreground_share(Some(Access::Control));
        let turn = host.start_turn()?;
        let question = json!({"question":"Keep going?","options":["yes","no"]});
        assert!(host.remote_questions());
        assert_eq!(
            host.request(Access::Control, Request::Interrupt { turn }),
            Response::Accepted
        );
        let cursor = host.cursor();
        assert!(!host.remote_questions());
        assert!(host.ask(&question).is_err());
        assert_eq!(host.cursor(), cursor);
        assert!(host.question.is_none());
        assert!(host.take_interrupt());
        assert!(!host.take_interrupt());
        host.end_turn(turn)?;

        let next = host.start_turn()?;
        rejected(host.request(Access::Control, Request::Interrupt { turn }));
        assert!(host.remote_questions());
        host.ask(&question)?;
        let id = serde_json::from_value(host.question.as_ref().unwrap()["id"].clone())?;
        assert_eq!(
            host.request(Access::Control, Request::Interrupt { turn: next }),
            Response::Accepted
        );
        rejected(host.request(
            Access::Control,
            Request::Answer {
                id,
                text: "A".into(),
            },
        ));
        assert!(host.take_reply().is_none());
        host.end_turn(next)?;
        assert!(host.question.is_none());
        assert!(!host.take_interrupt());
        Ok(())
    }

    #[test]
    fn stopping_host_never_broadcasts_a_new_unanswerable_question() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut host = Host::open(dir.path().join("journal"))?;
        host.on_wake(true, || {});
        let turn = host.start_turn()?;
        assert!(host.remote_questions());
        rejected(host.request(Access::Control, Request::StopHost));
        assert!(!host.stopping());
        assert_eq!(
            host.request(Access::Owner, Request::StopHost),
            Response::HostInfo {
                background: true,
                stopping: true
            }
        );
        let cursor = host.cursor();
        assert!(host.ask(&json!({"question":"Unanswerable"})).is_err());
        assert_eq!(host.cursor(), cursor);
        assert!(!host.remote_questions());
        assert!(host.question.is_none());
        assert!(host.take_reply().is_none());
        host.end_turn(turn)?;
        assert!(host.stopping());
        Ok(())
    }

    #[test]
    fn shared_questions_and_approvals_are_mutually_exclusive_across_shutdown() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut host = Host::open(dir.path().join("journal"))?;
        host.on_wake(true, || {});
        let ask = json!({"question":"Proceed?","options":["yes","no"]});
        assert!(host.ask(&ask).is_err());
        let turn = host.start_turn()?;
        host.request(Access::Owner, Request::Control);
        host.ask(&ask)?;
        let id = serde_json::from_value(host.question.as_ref().unwrap()["id"].clone())?;
        let answer = |text: &str| Request::Answer {
            id,
            text: text.into(),
        };
        rejected(host.request(Access::Submit, answer("/approve")));
        #[cfg(unix)]
        assert_eq!(host.approval(Some("write".into())), Some(false));
        assert_eq!(
            host.request(Access::Submit, answer("B")),
            Response::AnswerAccepted
        );
        assert!(host.ask(&ask).is_err());
        #[cfg(unix)]
        assert_eq!(host.approval(Some("write".into())), Some(false));
        assert_eq!(host.local_reply(json!({"choice":0})), json!({"choice":1}));
        assert!(host.take_reply().is_none());
        host.ask(&ask)?;
        host.foreground_share(None);
        assert!(host.question.is_none());
        host.ask(&ask)?;
        let next = serde_json::from_value(host.question.as_ref().unwrap()["id"].clone())?;
        host.request(Access::Owner, Request::StopHost);
        rejected(host.request(
            Access::Submit,
            Request::Answer {
                id: next,
                text: "yes".into(),
            },
        ));
        assert!(host.take_reply().is_none());
        assert!(host.grant_terminal(1, || None, None).is_err());
        host.end_turn(turn)?;
        assert!(host.question.is_none());
        Ok(())
    }

    #[test]
    fn owner_commands_respect_job_and_shutdown_boundaries() -> Result<()> {
        use crate::share::{DetachedJobs, Input, Intent};
        use std::{sync::mpsc, time::Duration};
        struct Jobs(mpsc::Sender<String>);
        impl DetachedJobs for Jobs {
            fn running(&mut self) -> bool {
                true
            }
            fn command(&mut self, _: &mut Host, command: &str) -> Result<String> {
                self.0.send(command.into())?;
                ensure!(command != "missing", "no such job");
                Ok("ready".into())
            }
        }
        let dir = tempfile::tempdir()?;
        let mut host = Host::open(dir.path().join("journal"))?;
        let request = |command: &str| Request::OwnerTerminal {
            command: command.into(),
        };
        rejected(host.request(Access::Owner, Request::StopHost));
        rejected(host.request(Access::Owner, request("list")));
        host.on_wake(true, || {});
        rejected(host.request(Access::Owner, request("list")));
        let (tx, rx) = mpsc::channel();
        host.install_jobs(Box::new(Jobs(tx)));
        host.last_contact = std::time::Instant::now() - Duration::from_secs(301);
        assert!(!host.idle_expired(false, false));
        assert!(host.last_contact.elapsed() < Duration::from_secs(300));
        for command in ["x".repeat(8193), "two\nlines".into(), "a\u{7f}".into()] {
            rejected(host.request(Access::Owner, request(&command)));
        }
        rejected(host.request(Access::Control, request("list")));
        assert_eq!(
            host.request(Access::Owner, request("missing")),
            Response::Rejected {
                reason: "no such job".into()
            }
        );
        // A failed command must return the detached jobs to the host.
        let limit = "é".repeat(4096);
        assert_eq!(
            host.request(Access::Owner, request(&limit)),
            Response::OwnerTerminal {
                text: "ready".into()
            }
        );
        assert_eq!(
            host.request(Access::Owner, Request::StopHost),
            Response::HostInfo {
                background: true,
                stopping: true
            }
        );
        rejected(host.request(Access::Owner, request("after")));
        let cursor = host.cursor();
        let input = Input {
            id: uuid::Uuid::new_v4(),
            text: "after".into(),
            intent: Intent::FollowUp,
            png: None,
            model: None,
        };
        rejected(host.request(Access::Owner, Request::Submit { input }));
        assert_eq!(host.cursor(), cursor);
        assert!(host.journal.entries.is_empty());
        assert_eq!(rx.try_iter().collect::<Vec<_>>(), ["missing", &limit]);
        assert!(!host.idle_expired(true, false));
        assert!(!host.idle_expired(false, true));
        assert!(host.idle_expired(false, false));
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn approval_requires_a_public_turn_and_live_control_even_on_shutdown() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut host = Host::open(dir.path().join("journal"))?;
        let turn = host.start_turn()?;
        assert!(!host.remote_questions());
        host.foreground_share(Some(Access::Submit));
        host.request(Access::Submit, Request::Control);
        assert_eq!(host.approval(Some("edit".into())), None);
        assert!(host.gate.is_none());
        host.end_turn(turn)?;
        host.foreground_share(None);
        host.on_wake(true, || {});
        host.request(Access::Control, Request::Control);
        assert_eq!(host.approval(Some("idle".into())), Some(false));
        let (private, _) = host.begin_turn(None, true, "")?;
        let cursor = host.cursor();
        assert_eq!(host.approval(Some("private".into())), Some(false));
        assert_eq!(host.cursor(), cursor);
        host.end_turn(private)?;
        let turn = host.start_turn()?;
        host.request(Access::Control, Request::Control);
        assert_eq!(host.approval(Some("write".into())), None);
        let id = host.gate.as_ref().unwrap().0;
        assert_eq!(
            host.request(Access::Control, Request::Decide { id, allow: true }),
            Response::Accepted
        );
        host.request(Access::Owner, Request::StopHost);
        assert!(!host.local_approval(false));
        assert!(host.gate.is_none());
        assert!(host.decision.is_none());
        rejected(host.request(Access::Control, Request::Decide { id, allow: true }));
        host.end_turn(turn)?;
        Ok(())
    }

    #[test]
    fn read_only_terminal_tail_never_grants_input() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut host = Host::open(dir.path().join("journal"))?;
        host.foreground_share(Some(Access::Control));
        host.grant_terminal(7, || Some("output".into()), None)?;
        let ticket = host.terminal.as_ref().unwrap().ticket;
        let tail = Response::Terminal {
            job: 7,
            text: "output".into(),
            ticket: None,
        };
        assert_eq!(host.request(Access::Control, Request::TerminalTail), tail);
        rejected(host.request(
            Access::Control,
            Request::TerminalInput {
                ticket,
                line: "ignored".into(),
            },
        ));
        assert_eq!(host.terminal.as_ref().unwrap().ticket, ticket);
        assert_eq!(host.request(Access::Control, Request::TerminalTail), tail);
        host.foreground_share(Some(Access::Submit));
        rejected(host.request(Access::Control, Request::TerminalTail));
        assert!(host.terminal.is_none());
        Ok(())
    }

    #[test]
    fn failed_terminal_delivery_spends_one_ticket_and_private_turn_hides_receipts() -> Result<()> {
        use crate::share::{Input, Intent};
        let dir = tempfile::tempdir()?;
        let mut host = Host::open(dir.path().join("journal"))?;
        host.on_wake(true, || {});
        let (tx, rx) = std::sync::mpsc::channel();
        host.grant_terminal(
            1,
            || None,
            Some(Box::new(move |line| {
                tx.send(line.to_owned()).unwrap();
                false
            })),
        )?;
        rejected(host.request(Access::Control, Request::TerminalTail));
        let ticket = host.terminal.as_ref().unwrap().ticket;
        for line in ["x".repeat(4097), "once".into(), "again".into()] {
            rejected(host.request(Access::Control, Request::TerminalInput { ticket, line }));
        }
        assert_eq!(rx.try_iter().collect::<Vec<_>>(), ["once"]);
        assert_ne!(host.terminal.as_ref().unwrap().ticket, ticket);
        host.revoke_terminal();
        rejected(host.request(
            Access::Control,
            Request::TerminalInput {
                ticket,
                line: "late".into(),
            },
        ));
        let id = uuid::Uuid::new_v4();
        let input = Input {
            id,
            text: "later".into(),
            intent: Intent::FollowUp,
            png: None,
            model: None,
        };
        let receipt = host.request(Access::Control, Request::Submit { input });
        assert!(matches!(receipt, Response::Receipt { .. }));
        assert!(!host.take_control_task(id));
        let (turn, _) = host.begin_turn(None, true, "")?;
        assert!(host.grant_terminal(2, || None, None).is_err());
        rejected(host.request(Access::Owner, Request::Lookup { id }));
        host.end_turn(turn)?;
        assert_eq!(host.request(Access::Owner, Request::Lookup { id }), receipt);
        Ok(())
    }
}
