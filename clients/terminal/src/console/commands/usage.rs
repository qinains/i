use super::super::{
    AppPaths, Context, Path, PickerKind, RefCell, Result, Ui, codex_usage, ensure, thread,
};
fn usage_details(session: &Path, detail: &str) -> String {
    crate::session_meter::Totals::read(session)
        .map(|totals| format!("{}\n{detail}", totals.detail()))
        .unwrap_or_else(|| detail.to_owned())
}

struct QuotaJob {
    handle: thread::JoinHandle<Result<Vec<codex_usage::Window>>>,
    manual: bool,
    stale: bool,
}
fn start_quota(paths: &AppPaths, args: &[String], manual: bool) -> std::io::Result<QuotaJob> {
    let paths = paths.clone();
    let args = args.to_owned();
    let handle = thread::Builder::new().spawn(move || {
        use crate::connections::active_chatgpt_email;
        let email = active_chatgpt_email(&paths, &args)
            .context("a managed i ChatGPT login with a matching email is required")?;
        let windows = codex_usage::read(&email)?;
        ensure!(
            active_chatgpt_email(&paths, &args)
                .is_ok_and(|current| current.eq_ignore_ascii_case(&email)),
            "the i ChatGPT account changed while loading usage"
        );
        Ok(windows)
    })?;
    Ok(QuotaJob {
        handle,
        manual,
        stale: false,
    })
}
type Windows = RefCell<Vec<codex_usage::Window>>;
#[test]
fn quota_coalesces_tool_bursts_without_losing_pending_refresh() {
    let mut usage = Usage::default();
    usage.tools(9);
    assert!(!usage.due);
    usage.tools(1);
    assert!(usage.due);
    usage.due = false;
    usage.last_lookup = Some(std::time::Instant::now());
    usage.tools(100);
    assert!(!usage.due);
    usage.last_lookup = Some(std::time::Instant::now() - std::time::Duration::from_secs(61));
    usage.tools(0);
    assert!(usage.due);
}
#[derive(Default)]
pub(in crate::console) struct Usage {
    job: Option<QuotaJob>,
    due: bool,
    completed: usize,
    last_lookup: Option<std::time::Instant>,
}
impl Usage {
    pub fn tools(&mut self, count: usize) {
        self.completed = self.completed.saturating_add(count);
        if self.completed >= 10
            && self.job.is_none()
            && self
                .last_lookup
                .is_none_or(|t| t.elapsed() >= std::time::Duration::from_secs(60))
        {
            self.due = true;
        }
    }
    pub fn turn_finished(&mut self) {
        self.completed = 0;
        self.due = true;
    }
    pub fn working(&self) -> bool {
        self.job.is_some()
    }
    pub fn reset(&mut self, quota: &Windows) {
        self.completed = 0;
        self.last_lookup = None;
        quota.borrow_mut().clear();
        self.due = false;
        if let Some(job) = &mut self.job {
            job.stale = true;
        }
    }
    pub fn poll(&mut self, ui: &mut Ui, session: &Path, quota: &Windows) -> Result<bool> {
        if self
            .job
            .as_ref()
            .is_some_and(|job| job.handle.is_finished())
        {
            let QuotaJob {
                handle,
                manual,
                stale,
            } = self.job.take().expect("finished quota job");
            let result = handle
                .join()
                .unwrap_or_else(|_| Err(anyhow::anyhow!("usage lookup stopped")));
            if !stale {
                match result {
                    Ok(windows) => {
                        if manual
                            && (!ui.is_interactive() || ui.picker_kind() == Some(PickerKind::Usage))
                        {
                            ui.inspect_usage(&usage_details(
                                session,
                                &codex_usage::details(&windows),
                            ))?;
                        }
                        quota.replace(windows);
                    }
                    Err(error) => {
                        quota.borrow_mut().clear();
                        if manual
                            && (!ui.is_interactive() || ui.picker_kind() == Some(PickerKind::Usage))
                        {
                            ui.inspect_usage(&usage_details(
                                session,
                                &format!(
                                    "Codex usage unavailable: {error}. ChatGPT usage: {}",
                                    codex_usage::SETTINGS
                                ),
                            ))?;
                        }
                    }
                }
                return Ok(true);
            }
        }

        Ok(false)
    }
    pub fn schedule(&mut self, paths: &AppPaths, backend: &[String], busy: bool, enabled: bool) {
        if self.due && self.job.is_none() && !busy {
            self.completed = 0;
            self.due = false;
            if enabled {
                self.last_lookup = Some(std::time::Instant::now());
                self.job = start_quota(paths, backend, false).ok();
            }
        }
    }
    pub fn show(
        &mut self,
        ui: &mut Ui,
        session: &Path,
        quota: &Windows,
        paths: &AppPaths,
        backend: &[String],
        busy: bool,
    ) -> Result<()> {
        if let Some(job) = &mut self.job {
            job.manual = true;
            ui.inspect_usage(&usage_details(
                session,
                "Codex usage lookup already running; no model request.",
            ))?;
        } else if busy {
            ui.inspect_usage(&usage_details(
                session,
                "Finish the connection selection before checking usage.",
            ))?;
        } else {
            quota.borrow_mut().clear();

            self.job = Some(start_quota(paths, backend, true)?);
            self.last_lookup = Some(std::time::Instant::now());
            self.completed = 0;
            self.due = false;
            ui.inspect_usage(&usage_details(
                session,
                "Reading Codex allowance; no model request.",
            ))?;
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn windows() -> Vec<codex_usage::Window> {
        serde_json::from_value(json!([{"usedPercent":25,"windowDurationMins":60}])).unwrap()
    }

    fn finish(usage: &mut Usage, ui: &mut Ui, session: &Path, quota: &Windows) -> Result<bool> {
        let start = std::time::Instant::now();
        let job = usage.job.as_ref().expect("expected a scheduled lookup");
        while !job.handle.is_finished() {
            assert!(start.elapsed().as_secs() < 5, "quota lookup timed out");
            thread::sleep(std::time::Duration::from_millis(1));
        }
        let changed = usage.poll(ui, session, quota)?;
        assert!(!usage.working());
        Ok(changed)
    }

    #[test]
    fn finishing_a_turn_during_refresh_keeps_one_pending_lookup() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let paths = crate::console::storage::fixture_paths(dir.path());
        let session = dir.path().join("session.json");
        let mut ui = crate::console_ui::tests::decoder();
        let quota = Windows::default();
        let (send, receive) = std::sync::mpsc::channel();
        let mut usage = Usage {
            job: Some(QuotaJob {
                handle: thread::spawn(move || Ok(receive.recv()?)),
                manual: false,
                stale: false,
            }),
            ..Usage::default()
        };
        usage.tools(10);
        assert!(!usage.due);
        usage.turn_finished();
        usage.schedule(&paths, &[], false, true);
        assert!(usage.due);
        assert!(!usage.poll(&mut ui, &session, &quota)?);
        assert!(quota.borrow().is_empty());
        send.send(windows()).unwrap();
        assert!(finish(&mut usage, &mut ui, &session, &quota)?);
        assert_eq!(quota.borrow().len(), 1);
        assert!(usage.due);
        usage.schedule(&paths, &[], false, true);
        assert!(!usage.due);
        assert!(finish(&mut usage, &mut ui, &session, &quota)?);
        assert!(quota.borrow().is_empty());
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn manual_results_refresh_the_usage_view_but_never_replace_a_question() -> Result<()> {
        crate::console::flow_tests::isolated(
            None,
            || {
                let mut ui = Ui::new(crate::statusline::ScreenMode::Fullscreen)?;
                let quota = Windows::default();
                let session = Path::new("fixture.json");
                let id = uuid::Uuid::new_v4();
                for question in [false, true] {
                    ui.inspect_usage("pending allowance")?;
                    let expected = if question {
                        ui.close_picker()?;
                        ui.open_async_question(id, "Choose a route\nA\nB", "Skip".into())?;
                        PickerKind::AsyncQuestion(id)
                    } else {
                        PickerKind::Usage
                    };
                    for success in [true, false] {
                        let mut usage = Usage {
                            job: Some(QuotaJob {
                                handle: thread::spawn(move || {
                                    ensure!(success, "fixture offline");
                                    Ok(windows())
                                }),
                                manual: true,
                                stale: false,
                            }),
                            ..Usage::default()
                        };
                        assert!(finish(&mut usage, &mut ui, session, &quota)?);
                        assert_eq!(quota.borrow().len(), usize::from(success));
                        assert!(ui.picker_kind() == Some(expected));
                    }
                    ui.close_picker()?;
                }
                Ok(())
            },
            |output| assert!(output.contains("fixture offline"), "{output}"),
        )
    }

    #[test]
    fn manual_lookup_joins_refresh_but_reset_discards_late_results() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let paths = crate::console::storage::fixture_paths(dir.path());
        let session = dir.path().join("session.json");
        let mut ui = crate::console_ui::tests::decoder();
        let quota = Windows::default();
        let mut usage = Usage::default();
        for reset in [false, true] {
            usage.job = Some(QuotaJob {
                handle: thread::spawn(|| Ok(windows())),
                manual: false,
                stale: false,
            });
            usage.show(&mut ui, &session, &quota, &paths, &[], false)?;
            assert!(usage.job.as_ref().unwrap().manual);
            if reset {
                usage.reset(&quota);
                assert!(quota.borrow().is_empty());
            }
            assert_eq!(finish(&mut usage, &mut ui, &session, &quota)?, !reset);
            assert_eq!(quota.borrow().is_empty(), reset);
            assert!(!usage.poll(&mut ui, &session, &quota)?);
        }
        Ok(())
    }

    #[test]
    fn unavailable_allowance_does_not_hide_recorded_session_usage() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let paths = crate::console::storage::fixture_paths(dir.path());
        let session = dir.path().join("session.json");
        assert_eq!(usage_details(&session, "offline"), "offline");
        i_session::session_log::Writer::open(&session, dir.path())?
            .record_usage(&json!({"resources":{"requests":2}}))?;
        let mut ui = crate::console_ui::tests::decoder();
        let quota = Windows::new(windows());
        let mut usage = Usage::default();
        usage.turn_finished();
        usage.schedule(&paths, &[], true, true);
        usage.show(&mut ui, &session, &quota, &paths, &[], true)?;
        assert!(usage.due);
        assert!(!usage.working());
        assert!(!quota.borrow().is_empty());
        usage.schedule(&paths, &[], false, false);
        assert!(!usage.due);
        assert!(!usage.working());

        // The isolated config directory is absent, so no account helper can run.
        usage.turn_finished();
        usage.schedule(&paths, &[], false, true);
        assert!(usage.working());
        assert!(!usage.due);
        assert!(finish(&mut usage, &mut ui, &session, &quota)?);
        assert!(quota.borrow().is_empty());
        quota.replace(windows());
        usage.show(&mut ui, &session, &quota, &paths, &[], false)?;
        assert!(usage.working());
        assert!(quota.borrow().is_empty());
        assert!(finish(&mut usage, &mut ui, &session, &quota)?);
        let detail = usage_details(&session, "offline");
        assert!(detail.contains("2 requests"));
        assert!(detail.ends_with("\noffline"));
        Ok(())
    }
}
