//! Transport-independent contracts and the bounded local IPC codec.
use super::{Cursor, Events, Input, Receipt};
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io;

#[derive(Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Access {
    Owner,
    Control,
    View,
    #[serde(rename = "write")]
    Submit,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    Idle,
    Running,
    Approval,
    Question,
}
impl Phase {
    pub fn of(turn: Option<u64>, question: bool, approval: bool) -> Self {
        match (turn, question, approval) {
            (None, _, _) => Self::Idle,
            (_, true, _) => Self::Question,
            (_, _, true) => Self::Approval,
            _ => Self::Running,
        }
    }
}

/// Public projection only. Never expose the objective, command, file paths or receipts.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct GoalStatus {
    pub done: bool,
    pub checked: bool,
    pub turn: usize,
    pub max_turns: u8,
    pub budget: Option<String>,
    pub progress: usize,
    pub blocked: bool,
    pub running: bool,
    pub ticket: Option<uuid::Uuid>,
    // A digest of the private goal must never become a public fingerprint.
    #[serde(skip)]
    pub revision: String,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum GoalAction {
    Pause,
    Resume,
    Edit(String),
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "method", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    GoalStatus,
    GoalAction {
        ticket: uuid::Uuid,
        action: GoalAction,
    },
    ContextStatus,
    OwnerTerminal {
        command: String,
    },
    TerminalTail,
    TerminalInput {
        ticket: uuid::Uuid,
        line: String,
    },
    Models,
    Image {
        hash: String,
        original: bool,
        offset: usize,
    },
    History {
        before: Option<uuid::Uuid>,
    },
    Control,
    Decide {
        id: uuid::Uuid,
        allow: bool,
    },
    Interrupt {
        turn: u64,
    },
    Answer {
        id: uuid::Uuid,
        text: String,
    },
    StopHost,
    HostInfo,
    Status,
    Events {
        cursor: Cursor,
    },
    Wait {
        cursor: Cursor,
    },
    WaitTurn {
        turn: u64,
    },
    Lookup {
        id: uuid::Uuid,
    },
    Submit {
        input: Input,
    },
}

#[derive(Debug, Deserialize, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Response {
    ContextStatus {
        stats: i_context_budget::ProjectionStats,
    },
    GoalStatus {
        goal: Option<GoalStatus>,
    },
    OwnerTerminal {
        text: String,
    },
    Terminal {
        job: u64,
        text: String,
        ticket: Option<uuid::Uuid>,
    },
    Models {
        caps: Value,
        current: String,
        models: Vec<String>,
    },
    History {
        items: Vec<Value>,
        next: Option<uuid::Uuid>,
    },
    Image {
        data: String,
        more: bool,
    },
    HistoryExpired,
    Control {
        phase: Phase,
        queued: usize,
        turn: Option<u64>,
        gate: Option<Value>,
    },
    Accepted,
    AnswerAccepted,
    HostInfo {
        background: bool,
        stopping: bool,
    },
    Status {
        cursor: Cursor,
        active_turn: Option<u64>,
        question: Option<Value>,
    },
    Turn {
        status: Option<i32>,
    },
    Events {
        page: Events,
    },
    Receipt {
        receipt: Receipt,
    },
    Rejected {
        reason: String,
    },
}

const MAX_FRAME: usize = 1024 * 1024;

pub fn write_frame(mut output: impl io::Write, value: &impl Serialize) -> Result<()> {
    let bytes = serde_json::to_vec(value)?;
    ensure!(bytes.len() <= MAX_FRAME, "share frame too large");
    output.write_all(&u32::try_from(bytes.len())?.to_be_bytes())?;
    output.write_all(&bytes)?;
    output.flush()?;
    Ok(())
}

pub fn read_frame<T: serde::de::DeserializeOwned>(mut input: impl io::Read) -> Result<T> {
    let mut length = [0; 4];
    input.read_exact(&mut length)?;
    let length = usize::try_from(u32::from_be_bytes(length))?;
    ensure!(
        (1..=MAX_FRAME).contains(&length),
        "invalid share frame length"
    );
    let mut bytes = vec![0; length];
    input.read_exact(&mut bytes)?;
    Ok(serde_json::from_slice(&bytes)?)
}
