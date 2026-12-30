use super::*;

pub(super) struct TurnState {
    pub(super) context_changes: std::sync::atomic::AtomicUsize,
    pub(super) refresh: Mutex<Option<cache_refresh::Refresh>>,
    pub(super) display_anchor: Mutex<Option<(u64, u64, u64)>>,
    pub(super) context_strategy: Option<i_context_budget::compaction::Strategy>,
    pub(super) repairs: Mutex<i_context_budget::rejection::Repairs>,
    pub(super) disk_failure: std::sync::atomic::AtomicBool,
    pub(super) cache_scope: Option<String>,
    pub(super) share_budget: share_budget::Budget,
    pub(super) task_usage: Mutex<task_usage::TaskUsage>,
    pub(super) last_request_shape: Mutex<Option<i_context_budget::request_audit::Shape>>,
    pub(super) network: Mutex<NetworkMetrics>,
    pub(super) verification: Mutex<Option<bool>>,
    pub(super) archive_folds: std::sync::OnceLock<Value>,
    pub(super) working_instruction: Mutex<Option<String>>,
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
            refresh: Default::default(),
            context_changes: Default::default(),
            display_anchor: Default::default(),
            context_strategy: match (config_dir(), session) {
                (Some(dir), Some(path)) if !private_turn => {
                    i_services::model_settings::session_strategy(&dir, path)?
                }
                _ => None,
            },
            disk_failure: Default::default(),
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
            archive_folds: Default::default(),
            repairs: Default::default(),
            working_instruction: Default::default(),
            lean_run: Mutex::new(lean::Run::new()),
            private_context,
            private_turn,
            meter,
            task_usage: Mutex::new(usage),
            last_request_shape: Mutex::new(None),
            network: Mutex::new(NetworkMetrics::new(config.managed_attempt_limit)),
            verification: Mutex::new(None),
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
            let mut usage = self.turn.task_usage.lock().unwrap().snapshot();
            if !self.turn.private_turn {
                let terminal = result.as_ref().err().map(blockers::terminal);
                let blockers = self
                    .turn
                    .lean_run
                    .lock()
                    .unwrap()
                    .blockers
                    .snapshot(terminal);
                usage["delivery"] = delivery_card(
                    result.is_ok() && report.closed && report.errors.is_empty(),
                    interrupted_request,
                    *self.turn.verification.lock().unwrap(),
                    &blockers,
                    &usage["resources"],
                );
                usage["delivery"]["model"] = json!(self.model);
            }
            if let Some(scope) = self.catalog_scope.as_deref()
                && self.plugins.provider["managed_connection"].is_string()
                && !interrupted_request
                && i_services::model_caps::scope(
                    &self.plugins.provider,
                    &self.protocol,
                    &self.url,
                    &self.key,
                )
                .as_deref()
                    == Some(scope)
            {
                usage["meter_key"] = json!(i_services::model_caps::meter_key(scope, &self.model));
            }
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
        if console_tools_enabled() {
            let summary = self.turn.network.lock().unwrap().summary();
            if summary.attempts > 0 {
                console_frame(&format!(":network:{}", json!(summary)));
            }
        } else {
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
                if let Err(error) = &result {
                    worker::record_failure(
                        &mut resources,
                        "failure_stage",
                        error,
                        self.plugins.managed_context(),
                    );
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
            let (active_attempt_folds, task_blockers, context_estimate, progress) = {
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
                    run.progress(),
                )
            };
            let usage = self.turn.task_usage.lock().unwrap().snapshot();
            let delivery = delivery_card(
                result.is_ok(),
                interrupted_request,
                *self.turn.verification.lock().unwrap(),
                &task_blockers,
                &usage["resources"],
            );
            let data = json!({"version":1,"attempt_id":i_session::session_meter::attempt_id(),
            "model":self.model,"status":if result.is_ok() {"completed"}else{"failed"},
            "delivery":delivery,
            "agent":self.plugins.execution.lock().unwrap().report(),
            "network":self.turn.network.lock().unwrap().snapshot(),
            "progress":progress,
            "usage":usage,"timing":timing,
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
        if env::var_os("I_CONSOLE_NET").is_some() && !self.turn.private_turn {
            let usage = self.turn.task_usage.lock().unwrap().snapshot();
            let resources = &usage["resources"];
            let timing = self.turn.meter.snapshot();
            net_sample(
                "metrics.turn",
                &json!({
                    "model":self.model,
                    "failed":result.is_err() || interrupted_request,
                    "verified":*self.turn.verification.lock().unwrap(),
                    "responses":usage["responses"],
                    "cache_read_discount_usd":resources["cache_read_discount_usd"],
                    "requests":resources["requests"],
                    "reference_usd":resources["estimated_usd"],
                    "reference_usd_breakdown":resources["estimated_usd_breakdown"],
                    "unpriced":resources["unpriced_requests"],
                    "folds":resources["fold_stats"],
                    "summary":resources["summary"],
                    "delegate":resources["delegate"],
                    "model_input_span":resources["model_input_span"],
                    "prefix_stats":resources["prefix_stats"],
                    "zero_reads":resources["model"]["cache_zero_reads"],
                    "zero_after_append":resources["model"]["cache_zero_after_append"],
                    "elapsed_ms":timing["elapsed_ms"],
                    "exclusive_ms":timing["exclusive_ms"],
                    "estimated_text_tokens":timing["request_composition"]["estimated_text_tokens"],
                    "repeated_reads":timing["tool"]["repeated_read_patterns"],
                    "cache":usage["cache_hit"]
                }),
            );
        }
        if console_tools_enabled()
            && let Err(error) = &result
            && worker::diagnostic_phase(error) == Some("response_stream_error")
        {
            return Err(stream_failure(error));
        }
        result
    }
}

// A completed model turn is not proof of a delivered change. Keep host facts
// separate from model assertions and do not export workspace paths or commands.
fn delivery_card(
    ok: bool,
    interrupted: bool,
    verified: Option<bool>,
    blockers: &Value,
    resources: &Value,
) -> Value {
    let observed = |kind: &str| {
        blockers["terminal"] == kind || blockers["host"][kind].as_u64().unwrap_or_default() > 0
    };
    let unknown = interrupted || observed("model_submission_unknown");
    let status = if unknown {
        "unknown"
    } else if observed("approval_denied") || observed("policy_denied") {
        "blocked"
    } else if !ok || verified == Some(false) {
        "failed"
    } else if verified == Some(true) {
        "verified"
    } else {
        "unverified"
    };
    let priced =
        resources["estimated_usd"].is_number() && resources["unpriced_requests"] == 0 && !unknown;
    json!({"status":status,
        "verification":match verified {Some(true)=>"passed",Some(false)=>"failed",None=>"not_run"},
        "cost_source":if priced {"local_estimate"} else {"unknown"},
        "estimated_usd":priced.then_some(&resources["estimated_usd"])})
}

#[test]
fn delivery_is_a_host_projection_not_a_model_verdict() {
    let priced = json!({"estimated_usd":0.25,"unpriced_requests":0});
    let clean = Value::Null;
    let card = delivery_card(true, false, Some(true), &clean, &priced);
    assert_eq!(card["status"], "verified");
    assert_eq!(card["cost_source"], "local_estimate");
    assert_eq!(card["estimated_usd"], 0.25);
    for (ok, unknown, check, host, status) in [
        (true, false, None, json!({}), "unverified"),
        (false, false, Some(true), json!({}), "failed"),
        (true, false, Some(false), json!({}), "failed"),
        (true, true, Some(true), json!({}), "unknown"),
        (
            true,
            false,
            Some(true),
            json!({"model_submission_unknown":1}),
            "unknown",
        ),
        (true, false, None, json!({"approval_denied":1}), "blocked"),
        (
            true,
            false,
            Some(true),
            json!({"policy_denied":1}),
            "blocked",
        ),
    ] {
        let report = delivery_card(
            ok,
            unknown,
            check,
            &json!({"host":host}),
            &json!({"estimated_usd":0,"unpriced_requests":1}),
        );
        assert_eq!(report["status"], status);
        assert!(report["estimated_usd"].is_null());
        assert_eq!(report["cost_source"], "unknown");
    }
}

fn stream_failure(error: &anyhow::Error) -> anyhow::Error {
    // The worker error is a JSON string, not trusted terminal output.
    let detail = error
        .root_cause()
        .to_string()
        .strip_prefix("worker: ")
        .and_then(|raw| serde_json::from_str::<String>(raw).ok())
        .and_then(|text| i_context_budget::stream_diagnostic::display_detail(&text))
        .map(|text| format!(" ({text})"))
        .unwrap_or_default();
    anyhow::anyhow!(
        "ChatGPT ended the response with a stream error{detail}. The request may count toward usage; this response's tool calls did not run. To continue, send a new instruction in this session. The failed request was not replayed."
    )
}

#[test]
fn stream_failure_redacts_worker_data() {
    let show = |msg: &str| {
        stream_failure(&anyhow::anyhow!("worker: {}", serde_json::json!(msg)).context("PRIVATE"))
            .to_string()
    };
    let text = i_context_budget::stream_diagnostic::diagnostic(
        "response.failed",
        Some("overloaded_error"),
    );
    let result = show(&text);
    assert!(result.contains("response.failed: overloaded_error"));
    assert!(result.contains("not replayed") && !result.contains("PRIVATE"));
    assert!(!show(&text.replace("overloaded_error", "PRIVATE")).contains("PRIVATE"));
    assert!(show("PRIVATE").contains("stream error. The request may count"));
}
