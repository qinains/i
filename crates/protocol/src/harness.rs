//! Shared scheduling policy. Events describe work, never grant permission to execute it.
use crate::question::Kind;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HarnessEvent {
    UserMessage,
    UserSteering,
    UserSupplement,
    UserFollowUp,
    UserFollowUpEdited,
    UserFollowUpDropped,
    QuestionCreated,
    QuestionAnswered,
    QuestionSkipped,
    ApprovalRequested,
    ApprovalGranted,
    ApprovalDenied,
    ApprovalSuperseded,
    NetworkLost,
    NetworkRestored,
    ToolStarted,
    ToolFinished,
    ToolFailed,
    ToolSkipped,
    ToolCancelled,
    ToolUnknown,
    FleetStarted,
    FleetReady,
    FleetFailed,
    FleetDelivered,
    GoalAmended,
    GoalPaused,
    GoalResumed,
    GoalCompleted,
    ReplyPublished,
    CancellationRequested,
}

impl HarnessEvent {
    pub fn is_fleet(self) -> bool {
        matches!(
            self,
            Self::FleetStarted | Self::FleetReady | Self::FleetFailed | Self::FleetDelivered
        )
    }
}

pub fn valid_fleet_id(name: &str) -> bool {
    name.strip_prefix("auto-")
        .is_some_and(|id| id.len() == 32 && id.bytes().all(|c| c.is_ascii_hexdigit()))
}

/// Payloads stay in the local inbox or checkpoint. Never copy approval tokens,
/// command arguments, provider responses or private prompts into this envelope.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Event {
    pub session_id: String,
    pub turn_id: String,
    pub event_id: String,
    pub sequence: u64,
    pub goal_id: Option<String>,
    pub goal_revision: Option<i64>,
    pub question_id: Option<String>,
    pub question_kind: Option<Kind>,
    pub call_id: Option<String>,
    pub tool_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fleet_id: Option<String>,
    pub kind: HarnessEvent,
    pub interrupts: bool,
    pub consumed: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Boundary {
    BeforeModel,
    BeforeRetry,
    AfterModel,
    BeforeTool { independent: bool },
    BeforeEffect,
    AfterTool,
    BeforeGoalCommit,
    BeforeFinish,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Action {
    Continue,
    Refresh,
    Wait,
    Revise,
    Cancel,
}

#[derive(Default, Debug, Clone, Copy)]
pub struct Scheduler {
    pub cancelled: bool,
    pub goal_changed: bool,
    pub pending_input: bool,
    pub steering: bool,
    pub blocking: bool,
    pub decision: bool,
}

impl Scheduler {
    /// Only a live, uncollected result is input. Historical ready events are
    /// observations and must not keep refreshing the same request after restart.
    pub fn with_result(mut self, ready: bool) -> Self {
        self.pending_input |= ready;
        self
    }

    pub fn pending(&mut self, event: &Event) {
        use HarnessEvent::*;
        if event.consumed {
            return;
        }
        match event.kind {
            CancellationRequested => self.cancelled = true,
            GoalAmended => self.goal_changed = true,
            QuestionCreated => match event.question_kind {
                Some(Kind::Optional) => {}
                Some(Kind::Blocking) => self.blocking = true,
                _ => self.decision = true,
            },
            UserSteering | UserSupplement | QuestionAnswered | QuestionSkipped => {
                self.pending_input = true;
                self.steering |= event.interrupts;
            }
            _ => {}
        }
    }

    pub fn decide(self, boundary: Boundary) -> Action {
        use Boundary::*;
        if self.cancelled {
            return Action::Cancel;
        }
        if self.goal_changed {
            return Action::Revise;
        }
        let settle = matches!(boundary, BeforeGoalCommit | BeforeFinish);
        if self.steering
            || (self.pending_input && (settle || matches!(boundary, BeforeModel | BeforeRetry)))
        {
            return Action::Refresh;
        }
        let gated = match boundary {
            BeforeModel | BeforeRetry => self.blocking,
            BeforeTool { independent } => self.blocking || (!independent && self.decision),
            BeforeEffect | BeforeGoalCommit | BeforeFinish => self.blocking || self.decision,
            AfterModel | AfterTool => false,
        };
        if gated {
            Action::Wait
        } else {
            Action::Continue
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Action::*;
    use Boundary::*;
    #[test]
    fn pending_events_are_reduced_by_kind_not_by_their_text() {
        let mut event = Event {
            session_id: "s".into(),
            turn_id: "t".into(),
            event_id: "e".into(),
            sequence: 10,
            goal_id: None,
            goal_revision: None,
            question_id: Some("q".into()),
            question_kind: None,
            call_id: None,
            tool_name: None,
            fleet_id: None,
            kind: HarnessEvent::QuestionCreated,
            interrupts: false,
            consumed: false,
        };
        let mut s = Scheduler::default();
        assert_eq!(s.with_result(true).decide(BeforeRetry), Refresh);
        assert_eq!(s.with_result(true).decide(BeforeEffect), Continue);
        event.question_kind = Some(Kind::Optional);
        s.pending(&event);
        assert_eq!(s.decide(BeforeFinish), Continue);
        event.question_kind = Some(Kind::Decision);
        s.pending(&event);
        assert_eq!(s.decide(BeforeEffect), Wait);
        event.question_kind = Some(Kind::Blocking);
        s.pending(&event);
        assert_eq!(s.decide(BeforeModel), Wait);
        event.kind = HarnessEvent::UserFollowUp;
        s.pending(&event);
        assert!(!s.pending_input);
        event.kind = HarnessEvent::QuestionAnswered;
        event.interrupts = true;
        s.pending(&event);
        assert_eq!(s.decide(AfterModel), Refresh);
        event.kind = HarnessEvent::GoalAmended;
        s.pending(&event);
        assert_eq!(s.with_result(true).decide(BeforeRetry), Revise);
        assert_eq!(s.decide(BeforeRetry), Revise);
        event.kind = HarnessEvent::CancellationRequested;
        event.consumed = true;
        s.pending(&event);
        assert_eq!(s.decide(BeforeRetry), Revise);
        event.consumed = false;
        s.pending(&event);
        assert_eq!(s.decide(BeforeRetry), Cancel);
        assert_eq!(s.with_result(true).decide(BeforeRetry), Cancel);
        assert!(
            serde_json::to_string(&event)
                .unwrap()
                .contains("cancellation_requested")
        );
    }
    #[test]
    fn precedence_at_every_boundary() {
        let read = BeforeTool { independent: true };
        let write = BeforeTool { independent: false };
        for b in [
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
            let mut s = Scheduler::default();
            assert_eq!(s.decide(b), Continue);
            s.decision = true;
            let effect = b == write || matches!(b, BeforeEffect | BeforeGoalCommit | BeforeFinish);
            assert_eq!(s.decide(b), if effect { Wait } else { Continue });
            s.blocking = true;
            assert_eq!(
                s.decide(b),
                if matches!(b, AfterModel | AfterTool) {
                    Continue
                } else {
                    Wait
                }
            );
            s.steering = true;
            assert_eq!(s.decide(b), Refresh);
            s.goal_changed = true;
            assert_eq!(s.decide(b), Revise);
            s.cancelled = true;
            assert_eq!(s.decide(b), Cancel);
        }
        let extra = Scheduler {
            pending_input: true,
            ..Default::default()
        };
        assert_eq!(extra.decide(write), Continue);
        assert_eq!(extra.decide(BeforeRetry), Refresh);
        assert_eq!(extra.decide(BeforeFinish), Refresh);
    }
}
