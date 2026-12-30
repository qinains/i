//! A turn's admission fence, not authority to delegate. Keep one bounded record
//! per session outside the workspace; no prompt, credentials, or task text.
use anyhow::{Context, Result, ensure};
use i_protocol::harness::{Action, Boundary};
use i_session::{state, steering};
use serde::{Deserialize, Serialize};
use std::{
    env,
    path::{Path, PathBuf},
};

#[derive(Clone, Copy, Default, Deserialize, Serialize, PartialEq)]
enum Control {
    #[default]
    Inherit,
    Paused,
    Resumed,
}

#[derive(Clone, Copy, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Usage {
    batches: usize,
    control: Control,
    exhausted: bool,
    takeover: bool,
}

enum Update {
    Pause(bool),
    TakeOver,
    Claim { single: bool },
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Record {
    session_id: String,
    turn_id: String,
    usage: Usage,
}

#[derive(Clone)]
struct Binding {
    inbox: PathBuf,
    session_id: String,
    turn_id: String,
}

impl Binding {
    fn validate(&self) -> Result<()> {
        ensure!(
            !self.inbox.is_symlink()
                && !self.inbox.parent().is_some_and(Path::is_symlink)
                && !self.inbox.with_extension("dispatch").is_symlink(),
            "invalid dispatch path"
        );
        Ok(())
    }

    fn read(&self) -> Result<Usage> {
        self.validate()?;
        let path = self.inbox.with_extension("dispatch");
        if !path.try_exists()? {
            return Ok(Usage::default());
        }
        let saved: Record = serde_json::from_slice(&state::read_bounded(&path, 512)?)?;
        ensure!(
            saved.session_id == self.session_id
                && saved.turn_id.len() == 36
                && (!saved.usage.exhausted || saved.usage.batches == 1),
            "invalid dispatch record"
        );
        if saved.turn_id == self.turn_id {
            Ok(saved.usage)
        } else {
            Ok(Usage::default())
        }
    }
}

#[derive(Default)]
pub(crate) struct DispatchState {
    binding: Option<Binding>,
    usage: Usage,
}

impl DispatchState {
    pub(crate) fn load(root: &Path, session: Option<&Path>) -> Result<Self> {
        let (Some(session), Some(turn)) = (session, env::var_os(steering::TURN_ENV)) else {
            return Ok(Self::default());
        };
        let Some(inbox) = env::var_os(steering::INBOX_ENV) else {
            // A purported continuation without a verifiable active turn can
            // still answer locally, but cannot spend a fresh delegation slot.
            let mut closed = Self::default();
            closed.usage.exhausted = true;
            return Ok(closed);
        };
        let session_id = steering::session_id(session)?;
        let (_, store) = i_services::paths::AppPaths::desktop()?.workspace(root, None)?;
        let path = state::workspace_state(&store, &format!("steering/{session_id}.json"))?;
        ensure!(
            !Path::new(&inbox).is_symlink()
                && dunce::canonicalize(inbox)? == dunce::canonicalize(&path)?,
            "fleet inbox belongs to another session"
        );
        Self::open(Binding {
            inbox: path,
            session_id,
            turn_id: turn.into_string().ok().context("invalid dispatch turn")?,
        })
    }

    fn open(binding: Binding) -> Result<Self> {
        Ok(Self {
            usage: binding.read()?,
            binding: Some(binding),
        })
    }

    pub(crate) fn batches(&self) -> usize {
        self.usage.batches
    }

    pub(crate) fn paused(&self) -> bool {
        self.usage.control == Control::Paused
    }

    pub(crate) fn controlled(&self) -> bool {
        self.usage.control != Control::Inherit
    }

    pub(crate) fn exhausted(&self) -> bool {
        self.usage.exhausted
    }

    pub(crate) fn set_paused(&mut self, paused: bool) -> Result<()> {
        self.update(Update::Pause(paused))
    }

    pub(crate) fn takeover(&self) -> bool {
        self.usage.takeover
    }

    pub(crate) fn take_over(&mut self) -> Result<()> {
        self.update(Update::TakeOver)
    }

    /// Reserve before creating the graph. Failure or process death after this
    /// point does not refund a slot whose dispatch outcome could be uncertain.
    pub(crate) fn claim(&mut self, single: bool) -> Result<()> {
        self.update(Update::Claim { single })
    }

    fn update(&mut self, update: Update) -> Result<()> {
        // Share the inbox writer lock with begin_turn. A retired worker cannot
        // replace the new turn's record even when it loaded an older snapshot.
        let _guard = if let Some(binding) = &self.binding {
            binding.validate()?;
            let guard = state::Lock::acquire(&binding.inbox.with_extension("lock"))?;
            let scheduler = steering::scheduler(&binding.inbox)?;
            ensure!(
                !scheduler.cancelled || matches!(update, Update::TakeOver),
                crate::blockers::Kind::Cancelled
            );
            if matches!(update, Update::Claim { .. }) {
                ensure!(
                    scheduler.decide(Boundary::BeforeEffect) == Action::Continue,
                    i::agent::RefreshInput
                );
            }
            self.usage = binding.read()?;
            Some(guard)
        } else {
            None
        };
        let mut next = self.usage;
        match update {
            Update::TakeOver => next.takeover = true,
            Update::Claim { single } => {
                ensure!(
                    !self.paused()
                        && !next.exhausted
                        && !next.takeover
                        && (!single || next.batches == 0),
                    crate::blockers::Kind::PolicyDenied
                );
                next.batches = next
                    .batches
                    .checked_add(1)
                    .context("dispatch count exhausted")?;
                next.exhausted = single;
            }
            Update::Pause(paused) => {
                next.control = if paused {
                    Control::Paused
                } else {
                    Control::Resumed
                }
            }
        }
        if let Some(binding) = &self.binding {
            let record = Record {
                session_id: binding.session_id.clone(),
                turn_id: binding.turn_id.clone(),
                usage: next,
            };
            state::atomic(
                &binding.inbox.with_extension("dispatch"),
                &serde_json::to_value(record)?,
            )?;
        }
        self.usage = next;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use i_protocol::harness::HarnessEvent;
    use std::{fs, process::Command, sync::Barrier, thread};

    fn fixture(store: &Path) -> Result<Binding> {
        let session = store.join("session.json");
        let inbox = steering::session_path(store, &session)?;
        Ok(Binding {
            session_id: steering::session_id(&session)?,
            turn_id: steering::begin_turn(&inbox, false, None)?,
            inbox,
        })
    }

    #[test]
    fn ephemeral_claims_do_not_write_or_create_a_store() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut state = DispatchState::load(dir.path(), None)?;
        state.claim(false)?;
        state.claim(false)?;
        assert_eq!(state.batches(), 2);
        assert!(state.claim(true).is_err());
        state.set_paused(true)?;
        assert!(state.claim(false).is_err());
        assert_eq!(state.batches(), 2);
        assert!(dir.path().read_dir()?.next().is_none());
        Ok(())
    }

    #[test]
    fn concurrent_claims_spend_one_slot_and_a_new_turn_can_replace_it() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut binding = fixture(dir.path())?;
        let path = binding.inbox.with_extension("dispatch");
        let states = [
            DispatchState::open(binding.clone())?,
            DispatchState::open(binding.clone())?,
        ];
        assert!(!path.exists());
        let gate = Barrier::new(2);
        let accepted = thread::scope(|scope| {
            let workers = states.map(|mut state| {
                let ready = &gate;
                scope.spawn(move || {
                    ready.wait();
                    state.claim(true).is_ok()
                })
            });
            workers.map(|worker| worker.join().unwrap())
        });
        assert_ne!(accepted[0], accepted[1]);
        let mut restarted = DispatchState::open(binding.clone())?;
        assert_eq!(restarted.batches(), 1);
        assert!(restarted.exhausted());
        assert!(restarted.claim(false).is_err());
        let first = fs::read(&path)?;
        binding.turn_id = steering::begin_turn(&binding.inbox, false, None)?;
        let mut new_turn = DispatchState::open(binding.clone())?;
        assert_eq!(new_turn.batches(), 0);
        assert_eq!(fs::read(&path)?, first);
        new_turn.claim(false)?;
        assert_ne!(fs::read(&path)?, first);
        restarted = DispatchState::open(binding)?;
        assert_eq!(restarted.batches(), 1);
        assert!(!restarted.exhausted());
        Ok(())
    }

    #[test]
    fn takeover_is_terminal_for_new_batches_but_retains_existing_admissions() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut binding = fixture(dir.path())?;
        let mut stale = DispatchState::open(binding.clone())?;
        stale.claim(false)?;
        stale.claim(false)?;
        DispatchState::open(binding.clone())?.take_over()?;
        assert!(stale.claim(false).is_err());
        stale.set_paused(false)?;
        let mut resumed = DispatchState::open(binding.clone())?;
        assert!(resumed.takeover());
        assert_eq!(resumed.batches(), 2);
        assert!(resumed.claim(false).is_err());
        binding.turn_id = steering::begin_turn(&binding.inbox, false, None)?;
        let mut next = DispatchState::open(binding)?;
        assert!(!next.takeover());
        next.claim(true)?;
        Ok(())
    }

    #[test]
    fn stale_snapshot_cannot_undo_a_pause_or_ignore_new_input() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let binding = fixture(dir.path())?;
        let open = || DispatchState::open(binding.clone());
        let mut stale = open()?;
        assert!(!stale.controlled());
        open()?.set_paused(true)?;
        assert!(stale.claim(false).is_err());
        assert!(stale.paused());
        open()?.set_paused(false)?;
        let mut resumed = open()?;
        assert!(resumed.controlled());
        assert!(!resumed.paused());
        steering::enqueue_local(&binding.inbox, "stop")?;
        let error = resumed.claim(false).unwrap_err();
        assert!(error.is::<i::agent::RefreshInput>());
        steering::publish(&binding.inbox, HarnessEvent::CancellationRequested)?;
        assert!(resumed.set_paused(true).is_err());
        assert!(!open()?.paused());
        resumed.take_over()?;
        assert!(open()?.takeover());
        assert_eq!(open()?.batches(), 0);
        Ok(())
    }

    #[test]
    fn inactive_and_unbound_workers_cannot_fund_new_batches() -> Result<()> {
        // Use a subprocess to exercise the real turn check without mutating
        // the environment of concurrently running tests.
        const CHILD: &str = "I_TEST_RETIRED_DISPATCH_WORKER";
        if env::var_os(CHILD).is_none() {
            let status = Command::new(env::current_exe()?)
                .arg("inactive_and_unbound_workers_cannot_fund_new_batches")
                .env(CHILD, "1")
                .env(steering::TURN_ENV, "expired")
                .env_remove(steering::INBOX_ENV)
                .status()?;
            assert!(status.success());
            return Ok(());
        }
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let mut closed = DispatchState::load(root, Some(&root.join("session.json")))?;
        assert!(closed.exhausted());
        assert!(closed.claim(true).is_err());
        let binding = fixture(root)?;
        let mut stale = DispatchState::open(binding.clone())?;
        assert!(stale.set_paused(false).is_err());
        assert!(stale.claim(false).is_err());
        assert!(!binding.inbox.with_extension("dispatch").exists());
        Ok(())
    }

    #[test]
    fn invalid_or_mismatched_state_is_not_a_free_slot() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let binding = fixture(dir.path())?;
        let path = binding.inbox.with_extension("dispatch");
        let mut state = DispatchState::open(binding.clone())?;
        state.claim(true)?;
        let mut invalid: Record = serde_json::from_slice(&fs::read(&path)?)?;
        invalid.usage.batches = 0;
        let inconsistent = serde_json::to_vec(&invalid)?;
        invalid.usage.batches = 1;
        invalid.turn_id.clear();
        let missing_turn = serde_json::to_vec(&invalid)?;
        invalid.turn_id.clone_from(&binding.turn_id);
        invalid.session_id = "other".into();
        for bytes in [
            vec![0; 513],
            b"{}".to_vec(),
            inconsistent,
            missing_turn,
            serde_json::to_vec(&invalid)?,
        ] {
            fs::write(&path, &bytes)?;
            assert!(DispatchState::open(binding.clone()).is_err());
            assert!(state.set_paused(false).is_err());
            assert!(state.take_over().is_err());
            assert_eq!(fs::read(&path)?, bytes);
        }
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn reject_state_lock_and_inbox_links_even_after_loading() -> Result<()> {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir()?;
        let binding = fixture(dir.path())?;
        let mut state = DispatchState::open(binding.clone())?;
        let alias = dir.path().join("alias");
        symlink(binding.inbox.parent().unwrap(), &alias)?;
        let mut indirect = binding.clone();
        indirect.inbox = alias.join(binding.inbox.file_name().unwrap());
        assert!(DispatchState::open(indirect).is_err());
        let target = dir.path().join("unrelated");
        fs::write(&target, b"preserve")?;
        for extension in ["dispatch", "lock", "json"] {
            let path = binding.inbox.with_extension(extension);
            if path.exists() {
                fs::remove_file(&path)?;
            }
            symlink(&target, &path)?;
            assert!(state.claim(false).is_err());
            assert!(path.is_symlink());
            assert_eq!(fs::read(&target)?, b"preserve");
            fs::remove_file(path)?;
        }
        Ok(())
    }
}
