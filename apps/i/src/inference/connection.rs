//! Managed provider worker lifecycle, request identity and failure classification.
use super::*;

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
            self.plugins.builtins().clone()
        };
        let additional = if compact {
            &[][..]
        } else {
            self.plugins.definitions.as_slice()
        };
        let mut extra_body = json!(self.config.extra_body);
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
                "data":{"version":1,"protocol":self.protocol,"history":provider_history(history),"model":self.model,
                    "tools":builtins,"plugin_tools":additional,"compact":compact,
                    "max_tokens":max_tokens,"extra_body":extra_body,
                    "reuse_input_prefix": reuse.is_some() && !compact && !self.turn.private_turn && self.turn.private_context.is_none(),
                    "request_audit":!bounded_summary || self.turn.meter.audits_requests(),
                    "host_retries_signing_keys":host_retries_signing_keys}});
        if reuse.is_some()
            && !compact
            && !bounded_summary
            && let Some(scope) = &self.turn.cache_scope
        {
            request["data"]["cache_scope"] = json!(scope);
            request["data"]["cache_mode"] =
                json!(std::env::var("I_CHATGPT_CACHE").unwrap_or_else(|_| "both".into()));
        }
        let ticket = self.turn.share_budget.reserve()?;
        let send = async {
            use std::hash::BuildHasher;
            let jitter = std::collections::hash_map::RandomState::new();
            let mut retries = RetryBudget::default();
            loop {
                if managed.is_some() {
                    // Reserve before starting so cancellation also consumes an attempt.
                    self.turn.network.lock().unwrap().begin()?;
                }
                let started = std::time::Instant::now();
                let result = Worker::complete(
                    entry["exec"].clone(),
                    dir.clone(),
                    self.plugins.io_limit,
                    managed.clone(),
                    reuse.clone(),
                    request.clone(),
                )
                .await;
                let safe_failure = result
                    .as_ref()
                    .err()
                    .and_then(|err| err.downcast_ref::<worker::RetryableConnect>());
                if managed.is_some() {
                    self.turn.network.lock().unwrap().finish(
                        started.elapsed(),
                        &result,
                        safe_failure,
                    );
                }
                let eligible = safe_failure
                    .filter(|_| !bounded_summary && managed.as_deref() == Some("chatgpt"));
                let physical_slot = self.turn.network.lock().unwrap().can_start();
                match retries.decide(
                    eligible.map(|f| f.refresh),
                    self.config.network_retries,
                    physical_slot,
                ) {
                    RetryDecision::Stop => break result,
                    RetryDecision::Exhausted(reason) => return result.context(reason),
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
                eprintln!(
                    "[ChatGPT {failure}; retry {attempt} in {}s; Esc cancels]",
                    delay.as_secs()
                );
                console_frame(&format!(
                    ":retry:{}:{}:{attempt}",
                    delay.as_secs(),
                    failure.kind
                ));
                {
                    let _span = self.turn.meter.span("backoff");
                    tokio::time::sleep(delay).await;
                }
                self.turn.network.lock().unwrap().safe_retries += 1;
                console_frame(":retry-done");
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
            .map(|scope| i_services::managed_budget_anchor(&json!(history), &self.model, &scope));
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
                "tools":self.plugins.builtins(), "plugin_tools":self.plugins.definitions,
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
    if managed_chatgpt && error.is::<worker::ContextRejection>() {
        return blockers::Kind::ContextLimit;
    }
    if managed_chatgpt
        && (error.downcast_ref::<worker::RetryableConnect>().is_some()
            || matches!(
                worker::diagnostic_phase(error),
                Some("authorization" | "request_preparation")
            ))
    {
        blockers::Kind::BeforeSubmission
    } else if managed_chatgpt && worker::diagnostic_phase(error) == Some("http_rejection") {
        blockers::Kind::ProviderHttpError
    } else {
        blockers::Kind::SubmissionUnknown
    }
}
