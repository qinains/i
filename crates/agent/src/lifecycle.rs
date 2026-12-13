//! Observation only: no prompt, credentials, command arguments or approval grants.
use serde::Serialize;
use serde_json::{Value, json};

#[derive(Clone, Copy, Serialize)]
pub enum Phase {
    #[serde(rename = "turn.started")]
    TurnStarted,
    #[serde(rename = "turn.completed")]
    TurnCompleted,
    #[serde(rename = "turn.failed")]
    TurnFailed,
    #[serde(rename = "model.requested")]
    ModelRequested,
    #[serde(rename = "model.completed")]
    ModelCompleted,
    #[serde(rename = "tool.started")]
    ToolStarted,
    #[serde(rename = "tool.completed")]
    ToolCompleted,
    #[serde(rename = "question.requested")]
    QuestionRequested,
    #[serde(rename = "approval.requested")]
    ApprovalRequested,
    #[serde(rename = "context.folded")]
    ContextFolded,
}
impl Phase {
    pub fn event(self) -> Value {
        json!({"type":"lifecycle","phase":self})
    }
}
