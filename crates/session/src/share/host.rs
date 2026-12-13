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
pub type ModelCatalog = fn() -> Result<(String, Vec<String>, serde_json::Value)>;
pub struct SessionHost {
    pub(super) catalog: Option<ModelCatalog>,
    history: Mutex<history::History>,
    pub(super) state: Arc<Mutex<Host>>,
    stopping: AtomicBool,
}

impl SessionHost {
    pub fn open(directory: &Path, session: Option<&Path>) -> Result<Self> {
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
        ensure!(!self.is_stopping(), "share host stopped");
        host.last_contact = std::time::Instant::now();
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
                .and_then(|load| load())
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
        let changed = matches!(
            request,
            Request::Submit { .. }
                | Request::Answer { .. }
                | Request::Decide { .. }
                | Request::Interrupt { .. }
                | Request::StopHost
        );
        let response = host.request(access, request);
        if changed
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
        let mut host = self.state()?;
        ensure!(
            !self.is_stopping() && !host.stop_when_idle,
            "share host stopping"
        );
        host.begin_turn(submission, private, text)
            .map(|(_, key)| key)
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
            let Some(turn) = host.active_turn() else {
                return Ok(Vec::new());
            };
            (
                turn,
                host.active_key(),
                host.claim(Intent::Steer { turn }, super::MAX_SUBMISSIONS)?,
            )
        };
        if inputs.is_empty() {
            return Ok(inputs);
        }
        // Do not block guest connections on the runner's inbox lock.
        crate::steering::enqueue_batch(
            inbox,
            inputs
                .iter()
                .map(|i| (super::steering_marker(key, i.id), i.text.as_str())),
        )?;
        let mut host = self.state()?;
        ensure!(host.active_turn() == Some(turn), "stale turn");
        let receipts = host.commit(|journal| {
            inputs
                .iter()
                .map(|i| journal.apply(i.id, turn, key))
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
    fn private_turn_never_publishes_a_finish_without_a_start() {
        let dir = tempfile::tempdir().unwrap();
        let owner = SessionHost::open(dir.path(), None).unwrap();
        let before = owner.state().unwrap().cursor();
        owner.begin("private", true, None).unwrap();
        owner.finish(0, &dir.path().join("inbox.json")).unwrap();
        assert_eq!(before, owner.state().unwrap().cursor());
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
