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
