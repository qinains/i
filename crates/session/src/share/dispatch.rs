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
        self.shared_input() && !self.private_turn() && self.active_turn().is_some()
    }

    pub fn local_reply(&mut self, response: Value) -> Value {
        if self.question.take().is_some() {
            let _ = self.emit(HostEvent::Question { question: None });
        }
        self.reply.take().unwrap_or(response)
    }

    pub fn local_approval(&mut self, allow: bool) -> bool {
        if self.gate.take().is_some() {
            let _ = self.emit(HostEvent::ApprovalChanged);
        }
        self.decision.take().unwrap_or(allow)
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
            self.question.is_none()
                && self.reply.is_none()
                && self.gate.is_none()
                && !self.interrupt,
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
        self.background
            || (self.foreground == Some(Access::Control)
                && self.controller.is_some_and(|t| t.elapsed().as_secs() < 8))
    }

    #[cfg(unix)]
    pub fn approval(&mut self, description: Option<String>) -> Option<bool> {
        let ready = self.active_turn().is_some()
            && self.question.is_none()
            && self.reply.is_none()
            && (self.background || self.foreground == Some(Access::Control))
            && !self.private_turn()
            && !self.stop_when_idle
            && !self.interrupt
            && self.controller.is_some_and(|t| t.elapsed().as_secs() < 8);
        if self.gate.is_none() {
            if !ready {
                return self.background.then_some(false);
            }
            let Some(description) = description else {
                return self.background.then_some(false);
            };
            self.gate = Some((uuid::Uuid::new_v4(), description, std::time::Instant::now()));
            let _ = self.emit(HostEvent::ApprovalChanged);
        }
        let expired = self.gate.as_ref()?.2.elapsed().as_secs() >= 120;
        let allow = if ready && !expired {
            self.decision.take()?
        } else {
            false
        };
        self.gate = None;
        self.decision = None;
        let _ = self.emit(HostEvent::ApprovalChanged);
        (self.background || (ready && !expired)).then_some(allow)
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
                    self.controller = Some(std::time::Instant::now());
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
                Response::Accepted
            }
            Request::Decide { id, allow }
                if owner
                    && !self.interrupt
                    && self.decision.is_none()
                    && self
                        .gate
                        .as_ref()
                        .is_some_and(|g| g.0 == id && g.2.elapsed().as_secs() < 120) =>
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
