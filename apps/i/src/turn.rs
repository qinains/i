use super::*;

pub(super) struct TurnState {
    pub(super) cache_scope: Option<String>,
    pub(super) share_budget: share_budget::Budget,
    pub(super) task_usage: Mutex<task_usage::TaskUsage>,
    pub(super) last_request_shape: Mutex<Option<i_context_budget::request_audit::Shape>>,
    pub(super) network: Mutex<NetworkMetrics>,
    pub(super) lean_run: Mutex<lean::Run>,
    pub(super) private_context: Option<String>,
    pub(super) private_turn: bool,
    pub(super) meter: task_meter::Meter,
    pub(super) cancel_file: Option<PathBuf>,
}

impl TurnState {
    pub(super) fn new(
        config: &ApiConfig,
        model: &str,
        session: Option<&Path>,
        private_context: Option<String>,
        private_turn: bool,
        meter: task_meter::Meter,
        cancel_file: Option<PathBuf>,
    ) -> Result<Self> {
        let mut usage = task_usage::TaskUsage::with_policy(&config.resources, model)?;
        let mut share_budget = share_budget::Budget::default();
        if env::var_os("I_CONSOLE_SHARED_TASK").is_some() {
            ensure!(
                env::var_os(i_services::goal_budget::ENV).is_none(),
                "cannot combine a local goal and shared task"
            );
            let limits = &config.share_limits;
            share_budget = share_budget::Budget::new(session, limits)?;
            if let Some(cap) = limits.session_max_estimated_usd {
                usage.restrict(limits.max_requests, Some(cap))?;
            }
            usage.restrict(
                config.share_limits.max_requests,
                config.share_limits.max_estimated_usd,
            )?;
        } else if let Some(id) = env::var_os(i_services::goal_budget::ENV) {
            share_budget = share_budget::Budget::goal(
                session,
                id.to_str().context("missing goal budget ID")?,
                &mut usage,
            )?;
        }
        Ok(Self {
            cache_scope: session
                .filter(|_| !private_turn && private_context.is_none())
                .map(|path| {
                    use sha2::{Digest, Sha256};
                    let mut hash = Sha256::new();
                    hash.update(b"i/chatgpt/cache/v1\0");
                    hash.update(path.as_os_str().as_encoded_bytes());
                    format!("{:x}", hash.finalize())
                }),
            share_budget,
            lean_run: Mutex::new(lean::Run::new()),
            private_context,
            private_turn,
            meter,
            task_usage: Mutex::new(usage),
            last_request_shape: Mutex::new(None),
            network: Mutex::new(NetworkMetrics::new(config.managed_attempt_limit)),
            cancel_file,
        })
    }
}

impl Api {
    pub(super) fn finish_turn(
        &self,
        mut result: Result<()>,
        report: i::kernel::ShutdownReport,
        session_path: Option<&Path>,
        completion_key: Option<&str>,
        task_report: Option<&Path>,
        timing: Option<Value>,
    ) -> Result<()> {
        let interrupted_request = self.turn.network.lock().unwrap().mark_interrupted();
        if let Some(path) = session_path {
            let usage = self.turn.task_usage.lock().unwrap().snapshot();
            let completed = completion_key.filter(|_| {
                result.is_ok()
                    && report.closed
                    && report.errors.is_empty()
                    && !interrupted_request
                    && task_report.is_none()
            });
            if let Err(error) =
                self.with_session_writer(Some(path), |w| w.record_turn(&usage, completed))
            {
                eprintln!("[session meter unavailable: {error}]");
            }
        }
        if !console_tools_enabled() {
            let usage = self.turn.task_usage.lock().unwrap();
            if let Some(summary) = usage.summary() {
                eprintln!("{summary}");
            }
            if let Some(summary) = usage.reference_cost_summary() {
                eprintln!("{summary}");
            }
            let resources = usage.resources();
            if resources["requests"].as_u64().unwrap_or(0) > 0 {
                let mut resources = resources;
                if let Some(error) = result
                    .as_ref()
                    .err()
                    .and_then(|error| error.downcast_ref::<worker::RetryableConnect>())
                {
                    resources["failure_stage"] = json!("before_model_submission");
                    resources["failure_kind"] = json!(error.kind);
                }
                if let Some(phase) = result.as_ref().err().and_then(worker::diagnostic_phase) {
                    resources["diagnostic_phase"] = json!(phase);
                }
                if let Some(exit) = result.as_ref().err().and_then(worker::exit_details) {
                    resources["worker_exit"] = exit;
                }
                if let Some(kind) = result.as_ref().err().and_then(worker::io_failure_kind) {
                    resources["worker_io_kind"] = json!(kind);
                }
                resources["network"] = self.turn.network.lock().unwrap().snapshot();
                eprintln!("[task resources: {resources}]");
            }
        }
        if !report.closed || !report.errors.is_empty() {
            self.turn
                .lean_run
                .lock()
                .unwrap()
                .blockers
                .host(blockers::Kind::ShutdownIncomplete);
            if result.is_ok() {
                result = Err(
                    anyhow::Error::new(blockers::Kind::ShutdownIncomplete).context(format!(
                        "application shutdown incomplete: {:?}; retained: {:?}",
                        report.errors, report.retained
                    )),
                );
            } else {
                eprintln!("[application shutdown incomplete]");
            }
        }
        if let (Some(path), Some(timing)) = (task_report, timing) {
            let (active_attempt_folds, task_blockers, context_estimate) = {
                let mut run = self.turn.lean_run.lock().unwrap();
                if interrupted_request {
                    run.blockers.host(blockers::Kind::SubmissionUnknown);
                }
                let terminal = result.as_ref().err().map(blockers::terminal);
                if let Some(terminal) = terminal
                    && !matches!(
                        terminal,
                        blockers::Kind::VerificationFailed | blockers::Kind::ShutdownIncomplete
                    )
                {
                    run.blockers.host(terminal);
                }
                (
                    run.fold_snapshot()["attempt_folds"]
                        .as_object()
                        .map_or(0, serde_json::Map::len),
                    run.blockers.snapshot(terminal),
                    run.context.clone(),
                )
            };
            let data = json!({"version":1,"model":self.model,"status":if result.is_ok() {"completed"}else{"failed"},
            "network":self.turn.network.lock().unwrap().snapshot(),
            "usage":self.turn.task_usage.lock().unwrap().snapshot(),"timing":timing,
            "active_attempt_folds":active_attempt_folds,"blockers":task_blockers,"context_estimate":context_estimate});
            let write = session_maintenance::write_new(path, &serde_json::to_vec_pretty(&data)?);
            if let Err(error) = write {
                if result.is_ok() {
                    return Err(error.context("save task report"));
                }
                eprintln!("[could not save task report: {error:#}]");
            } else {
                eprintln!("[task report: {}]", path.display());
            }
        }
        if console_tools_enabled()
            && result.as_ref().err().and_then(worker::diagnostic_phase)
                == Some("response_stream_error")
        {
            return Err(anyhow::anyhow!(
                "ChatGPT ended the response with a stream error. The request may count toward usage; this response's tool calls did not run. To continue, send a new instruction in this session. The failed request was not replayed."
            ));
        }
        result
    }
}
