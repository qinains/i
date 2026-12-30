//! Transport-independent session owner. Connections authenticate before dispatch.
use super::{Access, Host, HostEvent, Input, Intent, Request, Response};
use anyhow::{Context, Result, ensure};
use std::{
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

mod history;
pub type ModelCatalog = fn(Option<&Path>) -> Result<(String, Vec<String>, serde_json::Value)>;
pub struct SessionHost {
    pub(super) catalog: Option<ModelCatalog>,
    session_id: Option<String>,
    history: Mutex<history::History>,
    pub(super) state: Arc<Mutex<Host>>,
    stopping: AtomicBool,
}

/// Opaque linkage only. Neither Share credentials nor the guest's text belong
/// in the harness timeline. A nil submission is never a valid guest ticket.
pub struct HarnessTurn {
    pub(crate) session_id: Option<String>,
    pub(crate) marker: uuid::Uuid,
    pub(crate) ticket: Option<uuid::Uuid>,
}

fn turn_marker(key: uuid::Uuid) -> uuid::Uuid {
    super::steering_marker(Some(key), uuid::Uuid::nil())
}

impl SessionHost {
    pub fn open(directory: &Path, session: Option<&Path>) -> Result<Self> {
        let session_id = session.map(crate::steering::session_id).transpose()?;
        let mut host = Host::open_session(directory.join("submissions.json"), session)?;
        // A console restart may change approval settings. Never auto-run
        // queued submissions accepted by a previous instance.
        if host
            .journal
            .entries
            .iter()
            .any(|entry| entry.receipt.delivery == super::Delivery::Queued)
        {
            host.commit(|journal| {
                for entry in &mut journal.entries {
                    if entry.receipt.delivery == super::Delivery::Queued {
                        entry.receipt.delivery = super::Delivery::Interrupted;
                    }
                }
                Ok(())
            })?;
        }

        Ok(Self {
            catalog: None,
            session_id,
            state: Arc::new(Mutex::new(host)),
            history: Mutex::default(),
            stopping: AtomicBool::new(false),
        })
    }

    pub fn state(&self) -> Result<std::sync::MutexGuard<'_, Host>> {
        self.state
            .lock()
            .map_err(|_| anyhow::anyhow!("share host stopped"))
    }

    pub fn is_stopping(&self) -> bool {
        self.stopping.load(Ordering::Acquire)
    }

    // Close admission under the dispatch lock, after checking for late follow-ups.
    pub fn stop_for_upgrade(&self) -> Result<bool> {
        let mut state = self.state()?;
        if self.is_stopping() || state.active_turn().is_some() || state.has_queued(Intent::FollowUp)
        {
            return Ok(false);
        }
        self.stopping.store(true, Ordering::Release);
        state.stop_when_idle = true;
        state.wake.notify_all();
        Ok(true)
    }

    pub fn shutdown(&self) {
        self.stopping.store(true, Ordering::Release);
        if let Ok(mut state) = self.state.lock() {
            state.stop_when_idle = true;
            state.wake.notify_all();
        }
    }

    /// Access is assigned by the trusted transport, never by the request body.
    pub fn dispatch(&self, access: Access, request: Request) -> Result<Response> {
        // Reuse the bridge's long-poll cycle; no separate cache timer or owner lock.
        if matches!(request, Request::Wait { .. })
            && let Ok(mut pages) = self.history.try_lock()
        {
            pages.expire_idle(std::time::Instant::now());
        }
        let mut host = self.state()?;
        let owner_wait = access == Access::Owner && matches!(request, Request::Wait { .. });
        ensure!(!self.is_stopping() || owner_wait, "share host stopped");
        host.last_contact = std::time::Instant::now();
        if matches!(
            request,
            Request::GoalStatus | Request::GoalAction { .. } | Request::ContextStatus
        ) {
            let allowed = |host: &Host| {
                access.operator()
                    && !host.private_turn()
                    && !host.stop_when_idle
                    && (access == Access::Owner
                        || host.background
                        || host.foreground == Some(Access::Control))
            };
            let rejected = Response::Rejected {
                reason: "session status unavailable".into(),
            };
            if !allowed(&host) {
                return Ok(rejected);
            }
            if matches!(request, Request::ContextStatus) {
                let Some((session, workspace)) = host.history_source.clone() else {
                    return Ok(rejected);
                };
                drop(host);
                let result = crate::session_log::index::Index::shared(&session, Some(&workspace))
                    .and_then(|index| index.projection_stats());
                let host = self.state()?;
                if allowed(&host)
                    && host.history_source.as_ref() == Some(&(session, workspace))
                    && let Ok(stats) = result
                {
                    return Ok(Response::ContextStatus { stats });
                }
                return Ok(rejected);
            }
            let Some(read) = host.goal_reader.clone() else {
                return Ok(rejected);
            };
            let epoch = host.goals.epoch;
            drop(host);
            let result = read();
            let mut host = self.state()?;
            if allowed(&host)
                && host.goals.epoch == epoch
                && host
                    .goal_reader
                    .as_ref()
                    .is_some_and(|r| Arc::ptr_eq(r, &read))
                && let Ok(goal) = result
            {
                return Ok(host.goal_control(access, request, goal));
            }
            return Ok(rejected);
        }
        if matches!(
            request,
            Request::History { .. } | Request::Image { .. } | Request::Models
        ) && !host.allows_remote_data(access, &request)
        {
            return Ok(Response::Rejected {
                reason: "host data unavailable".into(),
            });
        }
        if matches!(request, Request::Models) {
            let source = host.history_source.clone();
            drop(host);
            let response = match self
                .catalog
                .context("no model catalog")
                .and_then(|load| load(source.as_ref().map(|(path, _)| path.as_path())))
            {
                Ok((current, models, mut caps)) => {
                    if let Some(input) = source
                        .and_then(|(path, _)| crate::session_meter::Totals::read(&path))
                        .and_then(|t| t.last_input)
                        && let Some(map) = caps.as_object_mut()
                    {
                        for info in map.values_mut() {
                            if let Some(pct) = info["context_window"]
                                .as_u64()
                                .and_then(|window| crate::session_meter::preview(input, window))
                            {
                                info["prior_input_percent"] = serde_json::json!(pct);
                            }
                        }
                    }
                    let mut host = self.state()?;
                    ensure!(
                        host.allows_remote_data(access, &request),
                        "models unavailable"
                    );
                    host.models = models.clone();
                    Response::Models {
                        current,
                        models,
                        caps,
                    }
                }
                Err(_) => Response::Rejected {
                    reason: "catalog unavailable".into(),
                },
            };
            return Ok(response);
        }
        if matches!(request, Request::History { .. } | Request::Image { .. }) {
            let (session, workspace) = host.history_source.clone().context("missing session")?;
            drop(host);
            let mut history = self
                .history
                .lock()
                .map_err(|_| anyhow::anyhow!("history unavailable"))?;
            let response = match &request {
                Request::History { before } => {
                    let page = history.page(&session, &workspace, *before)?;
                    drop(history);
                    page
                }
                Request::Image {
                    hash,
                    original,
                    offset,
                } => {
                    let handle = history.image_handle(&session, &workspace, hash);
                    drop(history);
                    history::History::image(handle, &session, hash, *original, *offset)?
                }
                _ => unreachable!(),
            };
            let host = self.state()?;
            ensure!(
                host.allows_remote_data(access, &request)
                    && host.history_source.as_ref() == Some(&(session, workspace)),
                "history unavailable"
            );
            return Ok(response);
        }
        if matches!(request, Request::Wait { .. } | Request::WaitTurn { .. }) {
            let wake = host.wake.clone();
            host = wake
                .wait_timeout_while(host, Duration::from_secs(15), |h| {
                    !self.is_stopping()
                        && match &request {
                            Request::Wait { cursor } => h.cursor() == *cursor,
                            Request::WaitTurn { turn } => {
                                access == Access::Owner
                                    && !h.private_turn()
                                    && h.active_turn() == Some(*turn)
                            }
                            _ => false,
                        }
                })
                .map_err(|_| anyhow::anyhow!("share host stopped"))?
                .0;
        }
        // Don't replace unread events with a shutdown acknowledgement.
        if owner_wait
            && self.is_stopping()
            && matches!(&request, Request::Wait { cursor } if *cursor == host.cursor())
        {
            return Ok(Response::HostInfo {
                background: host.background,
                stopping: true,
            });
        }
        let sequence = host.journal.last_sequence;
        let notify = matches!(
            request,
            Request::Answer { .. }
                | Request::Decide { .. }
                | Request::Interrupt { .. }
                | Request::StopHost
        );
        let response = host.request(access, request);
        // Exact retries return the original receipt without scheduling work.
        if (notify || sequence != host.journal.last_sequence)
            && !matches!(response, Response::Rejected { .. })
            && let Some(wake) = &host.console_wake
        {
            wake();
        }
        Ok(response)
    }
}

impl SessionHost {
    pub fn begin(
        &self,
        text: &str,
        private: bool,
        submission: Option<uuid::Uuid>,
    ) -> Result<Option<uuid::Uuid>> {
        Ok(self
            .begin_linked(text, private, submission)?
            .map(|(key, _)| key))
    }

    pub fn begin_linked(
        &self,
        text: &str,
        private: bool,
        submission: Option<uuid::Uuid>,
    ) -> Result<Option<(uuid::Uuid, HarnessTurn)>> {
        let mut host = self.state()?;
        ensure!(
            !self.is_stopping() && !host.stop_when_idle,
            "share host stopping"
        );
        let (_, key) = host.begin_turn(submission, private, text)?;
        Ok(key.map(|key| {
            (
                key,
                HarnessTurn {
                    session_id: self.session_id.clone(),
                    marker: turn_marker(key),
                    ticket: submission.map(|id| super::steering_marker(Some(key), id)),
                },
            )
        }))
    }

    pub fn finish(&self, status: i32, inbox: &Path) -> Result<()> {
        let pending = crate::steering::pending(inbox)?;
        let mut host = self.state()?;
        if let Some(turn) = host.active_turn() {
            host.finish_turn(turn, status, &pending)?;
        }
        Ok(())
    }

    pub fn claim_followup(&self) -> Result<Option<Input>> {
        Ok(self.state()?.claim(Intent::FollowUp, 1)?.pop())
    }

    pub fn deliver_steering(&self, inbox: &Path) -> Result<Vec<Input>> {
        let (turn, key, inputs) = {
            let mut host = self.state()?;
            let (Some(turn), Some(key)) = (host.active_turn(), host.active_key()) else {
                return Ok(Vec::new());
            };
            ensure!(
                self.session_id
                    .as_deref()
                    .is_none_or(|id| inbox.file_stem() == Some(id.as_ref())),
                "Share inbox belongs to another session"
            );
            (
                turn,
                key,
                host.claim(Intent::Steer { turn }, super::MAX_SUBMISSIONS)?,
            )
        };
        if inputs.is_empty() {
            return Ok(inputs);
        }
        // Do not block guest connections on the runner's inbox lock.
        crate::steering::enqueue_shared_batch(
            inbox,
            Some(turn_marker(key)),
            inputs
                .iter()
                .map(|i| (super::steering_marker(Some(key), i.id), i.text.as_str())),
        )?;
        let mut host = self.state()?;
        ensure!(host.active_turn() == Some(turn), "stale turn");
        let receipts = host.commit(|journal| {
            inputs
                .iter()
                .map(|i| journal.apply(i.id, turn, Some(key)))
                .collect::<Result<Vec<_>>>()
        })?;
        for (input, receipt) in inputs.iter().zip(receipts) {
            host.emit(HostEvent::Receipt { receipt })?;
            host.emit(HostEvent::User {
                user: input.text.clone(),
            })?;
        }
        Ok(inputs)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn goal_inspection_does_not_claim_approval_or_survive_revocation() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let owner = SessionHost::open(dir.path(), None)?;
        let query = |role| owner.dispatch(role, Request::GoalStatus);
        owner.state()?.foreground_share(Some(Access::Control));
        owner.state()?.goal_reader(|| {
            Ok(Some(crate::share::GoalStatus {
                done: false,
                checked: true,
                turn: 1,
                max_turns: 0,
                budget: Some("requests 2/6".into()),
                progress: 0,
                blocked: false,
                running: false,
                ticket: None,
                revision: "never return this digest".into(),
            }))
        });
        for role in [Access::Owner, Access::Control] {
            let Response::GoalStatus { goal: Some(goal) } = query(role)? else {
                panic!("missing goal")
            };
            assert!(goal.checked);
            assert_eq!(goal.budget.as_deref(), Some("requests 2/6"));
        }
        assert!(owner.state()?.controller.is_none());
        for role in [Access::Submit, Access::View] {
            assert!(matches!(query(role)?, Response::Rejected { .. }));
            assert!(matches!(
                owner.dispatch(role, Request::ContextStatus)?,
                Response::Rejected { .. }
            ));
        }
        let weak = Arc::downgrade(&owner.state);
        owner.state()?.goal_reader(move || {
            weak.upgrade()
                .unwrap()
                .lock()
                .unwrap()
                .foreground_share(None);
            Ok(None)
        });
        assert!(matches!(query(Access::Control)?, Response::Rejected { .. }));
        owner.begin("private", true, None)?;
        owner
            .state()?
            .goal_reader(|| panic!("private goal queried"));
        assert!(matches!(query(Access::Owner)?, Response::Rejected { .. }));
        assert!(matches!(
            owner.dispatch(Access::Owner, Request::ContextStatus)?,
            Response::Rejected { .. }
        ));
        Ok(())
    }

    #[test]
    fn private_turn_never_publishes_a_finish_without_a_start() {
        let dir = tempfile::tempdir().unwrap();
        let owner = SessionHost::open(dir.path(), None).unwrap();
        let before = owner.state().unwrap().cursor();
        owner.begin("private", true, None).unwrap();
        owner.finish(0, &dir.path().join("inbox.json")).unwrap();
        assert_eq!(before, owner.state().unwrap().cursor());
    }

    #[test]
    fn stopping_owner_acknowledges_only_caught_up_local_waiters() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let owner = SessionHost::open(dir.path(), None)?;
        let start = owner.state()?.cursor();
        owner.state()?.emit(HostEvent::OutputEnd)?;
        let cursor = owner.state()?.cursor();
        owner.shutdown();
        assert!(matches!(
            owner.dispatch(Access::Owner, Request::Wait { cursor: start })?,
            Response::Events { page: super::super::Events::Page { events, .. } } if events.len() == 1
        ));
        assert!(matches!(
            owner.dispatch(Access::Owner, Request::Wait { cursor })?,
            Response::HostInfo { stopping: true, .. }
        ));
        assert!(
            owner
                .dispatch(Access::Control, Request::Wait { cursor })
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn one_owner_checks_access_even_without_a_socket() {
        let dir = tempfile::tempdir().unwrap();
        let owner = SessionHost::open(dir.path(), None).unwrap();
        assert!(SessionHost::open(dir.path(), None).is_err());
        owner.state().unwrap().background = true;
        {
            let access = Access::View;
            for request in [
                Request::History { before: None },
                Request::Control,
                Request::StopHost,
            ] {
                assert!(matches!(
                    owner.dispatch(access, request).unwrap(),
                    Response::Rejected { .. }
                ));
            }
        }
        assert!(matches!(
            owner.dispatch(Access::View, Request::Models).unwrap(),
            Response::Rejected { .. }
        ));
        assert!(matches!(
            owner.dispatch(Access::Control, Request::StopHost).unwrap(),
            Response::Rejected { .. }
        ));
        assert!(matches!(
            owner.dispatch(Access::Control, Request::Control).unwrap(),
            Response::Control { .. }
        ));
        assert!(matches!(
            owner.dispatch(Access::View, Request::Status).unwrap(),
            Response::Status { .. }
        ));
        owner.shutdown();
        assert!(owner.dispatch(Access::Owner, Request::Status).is_err());
    }
}
