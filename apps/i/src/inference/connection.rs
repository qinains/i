//! Managed provider worker lifecycle, request identity and failure classification.
use super::*;

fn retry_confirmed(line: &str) -> bool {
    serde_json::from_str::<Value>(line).is_ok_and(|v| v == json!({"choice":1}))
}

fn confirm_transport_retry() -> bool {
    if !interactive_question()
        || !storage_wait::local()
        || env::var_os("I_CONSOLE_LIVE_RETRY").is_none()
    {
        return false;
    }
    let lang = i_services::paths::preferred_language().unwrap_or_else(i18n::detect_system_language);
    let (question, options) = if lang.starts_with("zh") {
        (
            "连接中断，无法确认请求是否已提交。重发可能重复计费。只重试当前模型请求？",
            ["停止，不再发送", "再试一次，不重跑工具"],
        )
    } else {
        (
            "Connection interrupted. The request may already have been billed. Retry only this model request?",
            [
                "Stop without sending again",
                "Retry once without rerunning tools",
            ],
        )
    };
    let spec = json!({"question":question,"options":options,"local_retry":true});
    console_frame(&format!(":question:{spec}"));
    let reply = prompt("");
    console_frame(":question-done");
    reply.is_ok_and(|line| retry_confirmed(&line))
}

#[test]
fn retry_requires_the_explicit_second_option() {
    assert!(retry_confirmed(r#"{"choice":1}"#));
    for line in [
        "",
        "yes",
        r#"{"choice":0}"#,
        r#"{"text":"continue"}"#,
        r#"{"choice":1,"text":"no"}"#,
    ] {
        assert!(!retry_confirmed(line));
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
        let entry = &self.plugins.provider;
        let dir = dunce::canonicalize(self.plugins.dir.join(entry["cwd"].as_str().unwrap_or("")))?;
        let builtins = if compact {
            json!([])
        } else {
            self.plugins.presented()
        };
        let additional = if compact {
            &[][..]
        } else {
            self.plugins.disclosed(&self.plugins.definitions)
        };
        let mut extra_body = json!(self.config.extra_body);
        if entry["managed_connection"] == "claude" {
            self.set_cache_ttl(&mut extra_body)?;
        }
        if compact {
            i::analysis::disable_tools(&mut extra_body)?;
        }
        let max_tokens = if bounded_summary {
            self.max_tokens.min(compression::OUTPUT_TOKENS)
        } else {
            self.max_tokens
        };
        if bounded_summary {
            for key in ["max_tokens", "max_completion_tokens", "max_output_tokens"] {
                if extra_body.get(key).is_some() {
                    extra_body[key] = json!(max_tokens);
                }
            }
        }
        let managed = entry["managed_connection"].as_str().map(str::to_owned);
        let reuse = (managed.as_deref() == Some("chatgpt")).then(|| self.connection_worker.clone());
        let host_retries_signing_keys = reuse.is_some()
            && self.turn.cancel_file.is_some()
            && self.config.network_retries != Some(0);
        let scope = if !compact && self.managed_budget_epoch.is_some() {
            self.budget_scope(false)
        } else {
            None
        };
        let mut request = json!({"event":"provider_complete","workspace":self.plugins.root,
                "data":{"version":1,"protocol":self.protocol,"history":self.wire_history(history,self.request_model(bounded_summary)),"model":self.request_model(bounded_summary),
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
        let mut ticket = self.turn.share_budget.reserve()?;
        let send = async {
            use std::hash::BuildHasher;
            let jitter = std::collections::hash_map::RandomState::new();
            let mut retries = RetryBudget::default();
            let mut manual_retry = false;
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
                let eligible = retryable_failure
                    .filter(|_| !bounded_summary && managed.as_deref() == Some("chatgpt"));
                let physical_slot = self.turn.network.lock().unwrap().can_start();
                if eligible.is_some_and(|f| {
                    !retries.allow_transport(f.uncertain, self.config.network_retries)
                }) {
                    if manual_retry
                        || !physical_slot
                        || compact
                        || self.turn.private_turn
                        || !self.turn.task_usage.lock().unwrap().has_request_slots(1)
                        || !confirm_transport_retry()
                    {
                        return result.context("response interrupted; stopped to avoid further duplicate charges. Check your connection, then continue from the last saved step");
                    }
                    manual_retry = true;
                }
                match retries.decide(
                    eligible.map(|f| f.refresh),
                    self.config.network_retries,
                    physical_slot,
                ) {
                    RetryDecision::Stop => {
                        break retries.logical_result(result);
                    }
                    RetryDecision::Exhausted(reason) => {
                        let reason = if retries.transport_replayed
                            || eligible.is_some_and(|f| f.uncertain)
                        {
                            "retry or attempt limit reached; request may have been submitted"
                        } else {
                            reason
                        };
                        return retries.logical_result(result).context(reason);
                    }
                    RetryDecision::Retry => {}
                }
                let Some(failure) = eligible else {
                    break result;
                };
                let delay =
                    reconnect_with_jitter(retries.retries, jitter.hash_one(retries.retries))
                        .max(failure.retry_after);
                retries.retries = retries.retries.saturating_add(1);
                retries.refreshes += u8::from(failure.refresh);
                let attempt = retries.retries;
                net::backoff(
                    &self.turn.meter,
                    delay,
                    failure.kind,
                    attempt,
                    format!("ChatGPT {failure}; retry {attempt}"),
                )
                .await;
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
                    self.turn.network.lock().unwrap().uncertain_retries += 1;
                } else {
                    self.turn.network.lock().unwrap().safe_retries += 1;
                }
            }
        };
        let mut reply = tokio::select! {
            biased;
            _ = wait_for_console_cancel(self.turn.cancel_file.as_deref()) => bail!(blockers::Kind::Cancelled),
            result = send => result.map_err(|error| {
                let kind = completion_failure_kind(&error, managed.as_deref() == Some("chatgpt"));
                error.context(kind).context("connection provider completion failed")
            })?,
        };
        ensure!(reply["version"] == 1, "unsupported provider contract");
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
        return if failure.uncertain {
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
