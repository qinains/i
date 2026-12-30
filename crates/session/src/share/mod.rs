//! Transport-neutral single-host share state.

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::VecDeque,
    fs::{File, OpenOptions},
    path::{Path, PathBuf},
};

mod queue;
#[cfg(test)]
mod tests;
mod turn;

mod dispatch;
mod goals;
mod host;
mod protocol;
pub use protocol::{
    Access, GoalAction, GoalStatus, Phase, Request, Response, read_frame, write_frame,
};
#[cfg(unix)]
pub mod local;
mod store;
pub use host::{HarnessTurn, SessionHost};

const MAX_INPUT_BYTES: usize = 32 * 1024;
const MAX_SUBMISSIONS: usize = 128;
const MAX_JOURNAL_BYTES: usize = 8 * 1024 * 1024;
mod events;
pub use events::{Cursor, Event, Events, HostEvent};

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Intent {
    Steer { turn: u64 },
    FollowUp,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Input {
    pub id: uuid::Uuid,
    pub text: String,
    pub intent: Intent,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub png: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Delivery {
    Queued,
    Claimed,
    Applied { turn: u64 },
    Completed { turn: u64, status: i32 },
    Interrupted,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Receipt {
    pub sequence: u64,
    pub delivery: Delivery,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct Entry {
    // Staging a receipt update must not copy every queued attachment.
    input: std::sync::Arc<Input>,
    receipt: Receipt,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    completion_key: Option<uuid::Uuid>,
    // Permission belongs to this live bridge, never to the durable receipt.
    #[serde(skip)]
    control: bool,
    background: bool,
}

#[derive(Clone, Default, Deserialize, Serialize)]
struct Journal {
    last_sequence: u64,
    last_turn: u64,
    entries: Vec<Entry>,
    recent: VecDeque<(uuid::Uuid, String, Receipt)>,
}

// Bind the inbox marker to this turn even if a guest later reuses an expired ID.
fn steering_marker(key: Option<uuid::Uuid>, id: uuid::Uuid) -> uuid::Uuid {
    use sha2::{Digest, Sha256};
    let Some(key) = key else { return id };
    let hash = Sha256::new()
        .chain_update(key.as_bytes())
        .chain_update(id.as_bytes())
        .finalize();
    uuid::Uuid::from_bytes(hash[..16].try_into().unwrap())
}

fn input_digest(input: &Input) -> Result<String> {
    use sha2::{Digest, Sha256};
    Ok(format!("{:x}", Sha256::digest(serde_json::to_vec(input)?)))
}

struct ActiveTurn {
    id: u64,
    // Private turns have no externally addressable key.
    key: Option<uuid::Uuid>,
}

impl Host {
    pub fn goal_reader(
        &mut self,
        read: impl Fn() -> Result<Option<GoalStatus>> + Send + Sync + 'static,
    ) {
        self.goals.reset();
        self.goal_reader = Some(std::sync::Arc::new(read));
    }

    pub fn attach_history(&mut self, session: PathBuf, workspace: PathBuf) {
        self.history_source = Some((session, workspace));
    }
    pub fn stopping(&self) -> bool {
        self.stop_when_idle
    }

    pub fn idle_expired(&mut self, running: bool, queued: bool) -> bool {
        if running
            || (!self.stop_when_idle && self.jobs.as_mut().is_some_and(|jobs| jobs.running()))
        {
            self.last_contact = std::time::Instant::now();
            return false;
        }
        !queued
            && (self.stop_when_idle
                || self.last_contact.elapsed() >= std::time::Duration::from_secs(300))
    }

    pub fn on_wake(&mut self, background: bool, wake: impl Fn() + Send + 'static) {
        self.background = background;
        self.console_wake = Some(Box::new(wake));
    }

    pub fn install_jobs(&mut self, jobs: Box<dyn DetachedJobs>) {
        self.jobs = Some(jobs);
    }

    pub fn can_retry_begin(&self) -> bool {
        self.active_turn().is_none() && !self.store.uncertain
    }
    fn active_turn(&self) -> Option<u64> {
        self.active.as_ref().map(|turn| turn.id)
    }

    fn active_key(&self) -> Option<uuid::Uuid> {
        self.active.as_ref().and_then(|turn| turn.key)
    }

    fn private_turn(&self) -> bool {
        self.active.as_ref().is_some_and(|turn| turn.key.is_none())
    }
}

struct HostLease(File);

#[derive(Debug)]
pub struct HostBusy;

impl std::fmt::Display for HostBusy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("session already has a share host")
    }
}

impl Drop for HostLease {
    fn drop(&mut self) {
        // A concurrent fork can retain a duplicate until exec, delaying close-based unlock.
        let _ = fs2::FileExt::unlock(&self.0);
    }
}

pub type TerminalInput = Box<dyn Fn(&str) -> bool + Send>;

/// Local owner extension. Never expose the command channel to network roles.
pub trait DetachedJobs: Send {
    fn running(&mut self) -> bool;
    fn command(&mut self, host: &mut Host, command: &str) -> Result<String>;
}
struct TerminalGrant {
    job: u64,
    tail: Box<dyn Fn() -> Option<String> + Send>,
    input: Option<TerminalInput>,
    ticket: uuid::Uuid,
}

/// One owner serializes changes. Durable state and the live event buffer are separate.
pub struct Host {
    goals: goals::Controls,
    goal_reader: Option<std::sync::Arc<dyn Fn() -> Result<Option<GoalStatus>> + Send + Sync>>,
    jobs: Option<Box<dyn DetachedJobs>>,
    terminal: Option<TerminalGrant>,
    models: Vec<String>,
    history_source: Option<(PathBuf, PathBuf)>,
    controller: Option<std::time::Instant>,
    gate: Option<(uuid::Uuid, String, std::time::Instant)>,
    decision: Option<bool>,
    interrupt: bool,
    question: Option<Value>,
    reply: Option<Value>,
    console_wake: Option<Box<dyn Fn() + Send>>,
    wake: std::sync::Arc<std::sync::Condvar>,
    background: bool,
    foreground: Option<Access>,
    stop_when_idle: bool,
    last_contact: std::time::Instant,
    store: store::Store,
    journal: Journal,
    active: Option<ActiveTurn>,
    finished_turns: VecDeque<(u64, i32)>,
    events: events::EventLog,
    _lease: HostLease,
}

impl Host {
    pub fn cursor(&self) -> Cursor {
        self.events.cursor()
    }

    pub fn emit(&mut self, event: HostEvent) -> Result<Cursor> {
        if self.private_turn() {
            return Ok(self.cursor());
        }
        let cursor = self.events.push(event)?;
        self.wake.notify_all();
        Ok(cursor)
    }

    pub fn open(path: PathBuf) -> Result<Self> {
        Self::open_session(path, None)
    }

    fn open_session(path: PathBuf, session: Option<&Path>) -> Result<Self> {
        let lock_path = path.with_extension("share-lock");
        ensure!(
            !lock_path.is_symlink() && !path.is_symlink(),
            "invalid share journal path"
        );
        let mut options = OpenOptions::new();
        options.create(true).truncate(false).read(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let lease = options.open(lock_path)?;
        if let Err(error) = fs2::FileExt::try_lock_exclusive(&lease) {
            if error.kind() == std::io::ErrorKind::WouldBlock {
                return Err(anyhow::Error::new(error).context(HostBusy));
            }
            return Err(error).context("lock share session");
        }
        let lease = HostLease(lease);
        let (store, journal) = store::Store::load(path)?;
        let mut host = Self {
            models: vec![],
            history_source: None,
            goals: Default::default(),
            goal_reader: None,
            controller: None,
            gate: None,
            decision: None,
            interrupt: false,
            question: None,
            reply: None,
            console_wake: None,
            terminal: None,
            jobs: None,
            wake: Default::default(),
            background: false,
            foreground: None,
            stop_when_idle: false,
            last_contact: std::time::Instant::now(),
            _lease: lease,
            store,
            journal,
            active: None,
            finished_turns: VecDeque::new(),
            events: events::EventLog::new(),
        };
        // A crash cannot tell us whether the runner consumed a claim. Never
        // redispatch it, or carry old steering into a different turn.
        // Never inherit a detached host's queue in a console with different permissions.
        let interrupted = |entry: &Entry| {
            matches!(
                entry.receipt.delivery,
                Delivery::Claimed | Delivery::Applied { .. }
            ) || (entry.receipt.delivery == Delivery::Queued
                && (entry.background || matches!(entry.input.intent, Intent::Steer { .. })))
        };
        if host.journal.entries.iter().any(interrupted) {
            // Only a matching host-issued key proves the runner committed this
            // follow-up. Neither a client submission ID nor text is sufficient.
            let saved = session
                .filter(|_| {
                    host.journal
                        .entries
                        .iter()
                        .any(|e| interrupted(e) && e.completion_key.is_some())
                })
                .and_then(|path| crate::session_log::inspect(path).ok());
            let completed = saved
                .as_ref()
                .and_then(|s| s["completed_turn_key"].as_str()?.parse::<uuid::Uuid>().ok());
            let delivered: std::collections::HashSet<_> = saved
                .as_ref()
                .and_then(|s| s["messages"].as_array())
                .into_iter()
                .flatten()
                .filter(|m| m["role"] == "user")
                .filter_map(|m| m["_steering_id"].as_str()?.parse::<uuid::Uuid>().ok())
                .collect();
            host.commit(|journal| {
                for entry in &mut journal.entries {
                    if interrupted(entry) {
                        entry.receipt.delivery = match (entry.input.intent, entry.receipt.delivery)
                        {
                            (Intent::FollowUp, Delivery::Applied { turn })
                                if completed.is_some() && completed == entry.completion_key =>
                            {
                                Delivery::Completed { turn, status: 0 }
                            }
                            (
                                Intent::Steer { turn },
                                Delivery::Claimed | Delivery::Applied { .. },
                            ) if completed.is_some()
                                && completed == entry.completion_key
                                && delivered
                                    .contains(&steering_marker(completed, entry.input.id)) =>
                            {
                                Delivery::Completed { turn, status: 0 }
                            }
                            _ => Delivery::Interrupted,
                        };
                    }
                }
                Ok(())
            })?;
        }
        Ok(host)
    }

    fn commit<T>(&mut self, update: impl FnOnce(&mut Journal) -> Result<T>) -> Result<T> {
        let mut journal = self.journal.clone();
        let response = update(&mut journal)?;
        self.store.persist(&self.journal, &journal)?;
        self.journal = journal;
        Ok(response)
    }
}

impl Journal {
    fn apply(&mut self, id: uuid::Uuid, turn: u64, key: Option<uuid::Uuid>) -> Result<Receipt> {
        let entry = self
            .entries
            .iter_mut()
            .find(|entry| entry.input.id == id)
            .context("unknown submission")?;
        ensure!(
            matches!(entry.input.intent, Intent::FollowUp)
                || entry.input.intent == (Intent::Steer { turn }),
            "submission belongs to another turn"
        );
        if entry.receipt.delivery == (Delivery::Applied { turn }) {
            return Ok(entry.receipt);
        }
        ensure!(
            entry.receipt.delivery == Delivery::Claimed,
            "submission not claimed"
        );
        entry.receipt.delivery = Delivery::Applied { turn };
        entry.completion_key = key;
        Ok(entry.receipt)
    }
}
