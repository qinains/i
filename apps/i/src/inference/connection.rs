//! Managed provider worker lifecycle, request identity and failure classification.
use super::*;

#[test]
fn safe_retries_follow_the_request_budget_beyond_five_attempts() {
    for (n, secs) in [1, 2, 4, 8, 16, 32, 64, 128, 256, 300, 300]
        .into_iter()
        .enumerate()
    {
        let budget = RetryBudget {
            retries: n as u32,
            ..Default::default()
        };
        assert_eq!(budget.decide(Some(false), None, true), RetryDecision::Retry);
        assert_eq!(reconnect_delay(budget.retries), Duration::from_secs(secs));
        assert_eq!(
            budget.decide(Some(false), Some(5), true) == RetryDecision::Retry,
            n < 5
        );
        assert_ne!(
            budget.decide(Some(false), None, false),
            RetryDecision::Retry
        );
    }
}

impl Plugins {
    pub(crate) fn managed_context(&self) -> bool {
        self.provider["completion"] == "plugin" && self.provider["managed_connection"] == "chatgpt"
    }
}

impl Api {
    pub(crate) async fn complete_with_connection(
        &self,
        history: &[Value],
        compact: bool,
        bounded_summary: bool,
    ) -> Result<Value> {
        self.connection_request(history, compact, bounded_summary, None)
            .await
    }

    pub(crate) async fn connection_request(
        &self,
        history: &[Value],
        compact: bool,
        bounded_summary: bool,
        child: Option<(
            &fleet::route::Selection,
            Option<&i_services::fleet::ledger::Ticket>,
        )>,
    ) -> Result<Value> {
        let entry = &self.plugins.provider;
        let dir = dunce::canonicalize(self.plugins.dir.join(entry["cwd"].as_str().unwrap_or("")))?;
        let (builtins, additional) = self
            .plugins
            .request_tools(compact, &self.plugins.definitions);
        let mut extra_body = json!(self.config.extra_body);
        if entry["managed_connection"] == "claude" {
            self.set_cache_ttl(&mut extra_body)?;
        }
        if compact {
            i::analysis::disable_tools(&mut extra_body)?;
        }
        let delegate = child.map(|(selection, _)| selection);
        let max_tokens = if delegate.is_some() {
            self.delegate_output_limit()
        } else if bounded_summary {
            self.max_tokens.min(compression::OUTPUT_TOKENS)
        } else {
            self.max_tokens
        };
        if bounded_summary || delegate.is_some() {
            for key in ["max_tokens", "max_completion_tokens", "max_output_tokens"] {
                if extra_body.get(key).is_some() {
                    extra_body[key] = json!(max_tokens);
                }
            }
        }
        let managed = entry["managed_connection"].as_str().map(str::to_owned);
        let reuse = (managed.as_deref() == Some("chatgpt") && delegate.is_none())
            .then(|| self.connection_worker.clone());
        let host_retries_signing_keys = reuse.is_some()
            && self.turn.cancel_file.is_some()
            && self.config.network_retries != Some(0);
        let scope = if !compact && self.managed_budget_epoch.is_some() {
            self.budget_scope(false)
        } else {
            None
        };
        let model =
            delegate.map_or_else(|| self.request_model(bounded_summary), |s| s.model.as_str());
        let mut request = json!({"event":"provider_complete","workspace":self.plugins.root,
                "data":{"version":1,"protocol":self.protocol,"history":self.request_history(history,model)?,"model":model,
                    "tools":builtins,"plugin_tools":additional,"compact":compact,
                    "max_tokens":max_tokens,"extra_body":extra_body,
                    "reuse_input_prefix": reuse.is_some() && !compact && !self.turn.private_turn && self.turn.private_context.is_none(),
                    "request_audit":!bounded_summary || self.turn.meter.audits_requests(),
                    "host_retries_signing_keys":host_retries_signing_keys}});
        if matches!(managed.as_deref(), Some("chatgpt" | "claude"))
            && !self.turn.private_turn
            && self.turn.private_context.is_none()
            && crate::debug_enabled()
        {
            request["debug_body"] = json!(true);
            request["debug_response"] = json!(true);
        }
        if request["data"]["reuse_input_prefix"] == true
            && !bounded_summary
            && console_tools_enabled()
        {
            request["stream_progress"] = json!(true);
        }
        if reuse.is_some()
            && !compact
            && !bounded_summary
            && let Some(scope) = &self.turn.cache_scope
        {
            request["data"]["cache_scope"] = json!(scope);
            request["data"]["cache_mode"] =
                json!(std::env::var("I_CHATGPT_CACHE").unwrap_or_else(|_| "both".into()));
        }
        let mut ticket = match delegate {
            Some(selection) => self.reserve_delegate(selection)?,
            None => self.turn.share_budget.reserve()?,
        };
        let mut retries = RetryBudget::default();
        let send = async {
            use std::hash::BuildHasher;
            let jitter = std::collections::hash_map::RandomState::new();
            loop {
                if managed.is_some() {
                    // Reserve before starting so cancellation also consumes an attempt.
                    self.turn.network.lock().unwrap().begin()?;
                }
                let started = std::time::Instant::now();
                net_sample(
                    if bounded_summary {
                        "host.summary.before_plugin"
                    } else {
                        "host.model.before_plugin"
                    },
                    &request["data"],
                );
                let result = Worker::complete(
                    entry["exec"].clone(),
                    dir.clone(),
                    self.plugins.io_limit,
                    managed.clone(),
                    reuse.clone(),
                    request.clone(),
                )
                .await;
                let retryable_failure = result
                    .as_ref()
                    .err()
                    .and_then(|err| err.downcast_ref::<worker::RetryableConnect>());
                if result.is_ok() || retryable_failure.is_some_and(|f| f.provider_refusal()) {
                    self.observe_connection(compact, true);
                } else if retryable_failure
                    .is_some_and(|f| f.uncertain || net::connection_stage(f.kind))
                {
                    self.observe_connection(compact, false);
                }
                if let Err(error) = &result {
                    let phase = worker::diagnostic_phase(error);
                    let submission = submission_stage(completion_failure_kind(
                        error,
                        managed.as_deref() == Some("chatgpt"),
                    ));
                    net_sample(
                        "host.plugin.failure",
                        &json!({"failed":true,"phase":phase,"submission":submission,"elapsed_ms":started.elapsed().as_millis()}),
                    );
                }
                if managed.is_some() {
                    self.turn.network.lock().unwrap().finish(
                        started.elapsed(),
                        &result,
                        retryable_failure,
                        managed.as_deref() == Some("chatgpt"),
                    );
                }
                let eligible = retryable_failure.filter(|_| {
                    delegate.is_none() && !bounded_summary && managed.as_deref() == Some("chatgpt")
                });
                let tool_stream =
                    eligible.is_some_and(|f| f.kind == "function_arguments_interrupted");
                let (physical_slot, can_replay) = {
                    let net = self.turn.network.lock().unwrap();
                    // A tool-stream replay uses the existing billable budget, never an extra slot.
                    (
                        net.can_start(),
                        (!tool_stream || self.config.retry_interrupted_tools)
                            && self.config.uncertain_retries.allows(net.uncertain_retries),
                    )
                };
                // A transport retry limit is not consent to pay for a second POST.
                // The separate opt-in is shared by all logical requests in this task.
                if eligible.is_some_and(|f| f.uncertain)
                    && (compact
                        || self.turn.private_turn
                        || self.turn.private_context.is_some()
                        || !can_replay
                        || !self.turn.task_usage.lock().unwrap().has_request_slots(1)
                        || !interactive_question()
                        || !storage_wait::local()
                        || env::var("I_CONSOLE_LIVE_RETRY").as_deref() != Ok("1"))
                {
                    return result.context("request may have been submitted; stopped to avoid duplicate charges. Check provider usage and /recover before resuming. No tools were replayed");
                }
                // Refusals count against the shared physical retry budget. Never
                // label a received HTTP response as a pre-submission failure.
                if eligible.is_some_and(|f| f.provider_refusal())
                    && (!physical_slot
                        || self
                            .config
                            .network_retries
                            .is_some_and(|max| retries.retries >= u32::from(max)))
                {
                    return result.context(
                        "provider rejected request; retry disabled or attempt limit reached",
                    );
                }
                match retries.decide(
                    eligible.map(|f| f.refresh),
                    self.config.network_retries,
                    physical_slot,
                ) {
                    RetryDecision::Stop => {
                        break result;
                    }
                    RetryDecision::Exhausted(reason) => {
                        let reason = if retries.transport_replayed
                            || eligible.is_some_and(|f| f.uncertain)
                        {
                            "retry or attempt limit reached; request may have been submitted"
                        } else {
                            reason
                        };
                        return result.context(reason);
                    }
                    RetryDecision::Retry => {}
                }
                let Some(failure) = eligible else {
                    break result;
                };
                let delay = if tool_stream {
                    reconnect_delay(retries.retries.saturating_add(1)).min(Duration::from_secs(60))
                } else if failure.uncertain {
                    reconnect_delay(retries.retries)
                } else {
                    reconnect_with_jitter(retries.retries, jitter.hash_one(retries.retries))
                }
                .max(failure.retry_after);
                retries.retries = retries.retries.saturating_add(1);
                retries.refreshes += u8::from(failure.refresh);
                let attempt = retries.retries;
                let stage = if failure.uncertain || retries.transport_replayed {
                    blockers::Kind::SubmissionUnknown
                } else if failure.provider_refusal() {
                    blockers::Kind::ProviderHttpError
                } else {
                    blockers::Kind::BeforeSubmission
                };
                if net::backoff(
                    &self.turn.meter,
                    delay,
                    if tool_stream {
                        "response_transport_uncertain"
                    } else {
                        failure.kind
                    },
                    attempt,
                    format!("ChatGPT {failure}; retry {attempt}"),
                    || self.retry_input_pending(compact),
                )
                .await
                .context(stage)?
                .is_none()
                {
                    if stage == blockers::Kind::SubmissionUnknown {
                        return result.context("new input during reconnect; check provider usage and /recover before resuming. No further request sent");
                    }
                    return Err(anyhow::Error::new(i::agent::RefreshInput).context(stage));
                }
                if failure.uncertain {
                    retries.transport_replayed = true;
                    let mut usage = self.turn.task_usage.lock().unwrap();
                    if bounded_summary {
                        usage
                            .begin_summary_for(&self.config.resources, self.request_model(true))?;
                    } else {
                        usage.begin_request()?;
                    }
                    console_frame(&usage.resource_frame());
                    drop(usage);
                    ticket = self.turn.share_budget.reserve()?;
                    let mut net = self.turn.network.lock().unwrap();
                    net.uncertain_retries += 1;
                    net.tool_stream_retries += u64::from(tool_stream);
                } else {
                    self.turn.network.lock().unwrap().safe_retries += 1;
                }
            }
        };
        let outcome = tokio::select! {
            biased;
            _ = wait_for_console_cancel(self.turn.cancel_file.as_deref()) => bail!(blockers::Kind::Cancelled),
            result = send => result,
        };
        let mut reply = retries
            .logical_result(outcome)
            .map_err(|error| {
                // A replay can already carry the logical submission status.
                if error.is::<blockers::Kind>() {
                    return error;
                }
                let kind = completion_failure_kind(&error, managed.as_deref() == Some("chatgpt"));
                error.context(kind)
            })
            .context("connection provider completion failed")?;
        ensure!(reply["version"] == 1, "unsupported provider contract");
        if let Some((selection, charge)) = child {
            self.settle_delegate(&reply["response"]["usage"], ticket, selection, charge)?;
            return Ok(reply["response"].take());
        }
        net_sample("host.plugin.normalized_response", &reply["response"]);
        if let Some(shape) = i_context_budget::request_audit::Shape::from_worker(
            reply
                .get_mut("request_audit")
                .map(Value::take)
                .unwrap_or_default(),
        ) {
            self.observe_request_shape("chatgpt_worker_http_body", shape, bounded_summary);
        } else {
            if !bounded_summary {
                self.turn.last_request_shape.lock().unwrap().take();
            }
            if self.turn.meter.audits_requests() {
                // Older plugins may not return a wire audit. Never label the host view as HTTP.
                let data = &request["data"];
                let body = json!({"messages":data["history"],"tools":[data["tools"],data["plugin_tools"]]});
                self.turn.meter.wire_request(
                    "host_before_plugin",
                    i_context_budget::request_audit::Shape::from_body(&body),
                    bounded_summary,
                );
            }
        }
        let allowed = |name: &Value| {
            builtins
                .as_array()
                .unwrap()
                .iter()
                .any(|tool| &tool["function"]["name"] == name)
                || additional.iter().any(|tool| &tool["name"] == name)
        };
        let mut result = reply["response"].clone();
        let choice = &result["choices"][0];
        let calls = tool_calls(&choice["message"])?;
        ensure!(
            choice["message"]["role"] == "assistant"
                && choice["message"]["content"].is_string()
                && choice["finish_reason"]
                    == if calls.is_empty() {
                        "stop"
                    } else {
                        "tool_calls"
                    }
                && calls.iter().all(|call| allowed(&call["function"]["name"])),
            "connection plugin returned an incomplete or unsupported response; pending tool calls were not executed"
        );
        let usage = result["usage"].clone();
        self.observe_usage(&usage, &reply["status_slots"], ticket)?;
        let anchor = scope
            .filter(|scope| Some(scope) == self.budget_scope(false).as_ref())
            .map(|scope| {
                i_services::managed_budget_anchor(&request["data"]["history"], &self.model, &scope)
            });
        result["choices"][0]["message"]["_i_replay_scope"] =
            self.replay_scope(self.request_model(bounded_summary));
        result["choices"][0]["message"]["_usage"] = json!({"tokens":usage,"anchor":anchor});
        Ok(result)
    }
    pub(super) fn budget_scope(&self, compact: bool) -> Option<Value> {
        let mut scope = self.scope();
        if let Some(epoch) = &self.managed_budget_epoch {
            let mut routing = Command::new("unused");
            i_services::apply_connection_proxy(&mut routing, "chatgpt").ok()?;
            let mut proxy: Vec<_> = routing
                .get_envs()
                .map(|(key, value)| {
                    (
                        key.to_string_lossy(),
                        value.map(|item| item.to_string_lossy()),
                    )
                })
                .collect();
            proxy.sort_unstable();
            scope.as_array_mut()?.push(json!({
                "identity":i_services::managed_budget_identity(&self.plugins.provider).unwrap_or_else(|| epoch.clone()),
                "proxy":proxy, "compact":compact, "max_tokens":self.max_tokens,
                "tools":self.plugins.presented(), "plugin_tools":self.plugins.disclosed(&self.plugins.definitions),
            }));
        }
        Some(scope)
    }
}
pub(crate) fn completion_failure_kind(
    error: &anyhow::Error,
    managed_chatgpt: bool,
) -> blockers::Kind {
    if let Some(kind) = error.downcast_ref::<blockers::Kind>() {
        return *kind;
    }
    if matches!(
        worker::diagnostic_phase(error),
        Some("worker_start" | "worker_preflight")
    ) {
        return blockers::Kind::BeforeSubmission;
    }
    if !managed_chatgpt {
        return blockers::Kind::SubmissionUnknown;
    }
    if error.is::<worker::ContextRejection>() {
        return blockers::Kind::ContextLimit;
    }
    if let Some(failure) = error.downcast_ref::<worker::RetryableConnect>() {
        return if failure.provider_refusal() {
            blockers::Kind::ProviderHttpError
        } else if failure.uncertain {
            blockers::Kind::SubmissionUnknown
        } else {
            blockers::Kind::BeforeSubmission
        };
    }
    match worker::diagnostic_phase(error) {
        Some("authorization" | "request_preparation") => blockers::Kind::BeforeSubmission,
        Some("http_rejection") => blockers::Kind::ProviderHttpError,
        Some("response_body" | "response_decode" | "response_stream_error") => {
            blockers::Kind::ProviderInvalidResponse
        }
        _ => blockers::Kind::SubmissionUnknown,
    }
}
