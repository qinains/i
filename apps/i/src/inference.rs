use super::*;
mod connection;
#[cfg(test)]
pub(super) use connection::completion_failure_kind;

#[derive(Debug)]
pub(super) struct RejectedPayloadBytes(pub(super) usize);
impl std::fmt::Display for RejectedPayloadBytes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "rejected request body: {} bytes", self.0)
    }
}
#[derive(Default)]
pub(super) struct NetworkMetrics {
    worker_attempts: u64,
    safe_retries: u64,
    worker_elapsed: Duration,
    last_safe_failure: Option<&'static str>,
    attempt_limit: Option<u8>,
    in_flight: bool,
    attempts: Vec<Value>,
}

#[derive(Debug, PartialEq, Eq)]
enum RetryDecision {
    Stop,
    Exhausted(&'static str),
    Retry,
}

#[derive(Default)]
struct RetryBudget {
    retries: u32,
    refreshes: u8,
}

impl RetryBudget {
    fn decide(
        &self,
        refresh: Option<bool>,
        configured: Option<u8>,
        physical_slot: bool,
    ) -> RetryDecision {
        let Some(refresh) = refresh else {
            return RetryDecision::Stop;
        };
        if configured == Some(0) {
            return RetryDecision::Stop;
        }
        if !physical_slot {
            return RetryDecision::Exhausted(
                "managed worker attempt limit reached; inference was not submitted",
            );
        }
        if configured.is_some_and(|max| self.retries >= u32::from(max))
            || (refresh && self.refreshes >= configured.unwrap_or(3))
        {
            return RetryDecision::Exhausted(if refresh {
                "session refresh retry limit reached; inference was not submitted"
            } else {
                "configured connection retry limit reached; inference was not submitted"
            });
        }
        RetryDecision::Retry
    }
}

#[test]
fn retry_limits_are_independent_and_unknown_submission_stops() {
    use RetryDecision::*;
    let budget = RetryBudget {
        retries: 4,
        refreshes: 3,
    };
    assert_eq!(budget.decide(None, None, true), Stop);
    assert_eq!(budget.decide(Some(false), Some(0), true), Stop);
    assert_eq!(budget.decide(Some(false), None, true), Retry);
    assert!(matches!(
        budget.decide(Some(true), None, true),
        Exhausted(_)
    ));
    assert!(matches!(
        budget.decide(Some(false), Some(4), true),
        Exhausted(_)
    ));
    assert!(matches!(
        budget.decide(Some(false), None, false),
        Exhausted(_)
    ));
}

impl NetworkMetrics {
    pub(super) fn new(attempt_limit: Option<u8>) -> Self {
        Self {
            attempt_limit,
            ..Self::default()
        }
    }

    pub(super) fn can_start(&self) -> bool {
        self.attempt_limit
            .is_none_or(|limit| self.worker_attempts < u64::from(limit))
    }

    fn begin(&mut self) -> Result<()> {
        ensure!(self.can_start(), blockers::Kind::WorkerAttemptLimit);
        self.worker_attempts += 1;
        self.in_flight = true;
        if self.attempt_limit.is_some() {
            self.attempts.push(json!({"attempt":self.worker_attempts,"stage":"submission_unknown","status":"in_progress"}));
        }
        Ok(())
    }

    fn finish(
        &mut self,
        elapsed: Duration,
        result: &Result<Value>,
        safe_failure: Option<&worker::RetryableConnect>,
    ) {
        self.worker_elapsed += elapsed;
        self.in_flight = false;
        if let Some(failure) = safe_failure {
            self.last_safe_failure = Some(failure.kind);
        }
        if let Some(record) = self.attempts.last_mut() {
            record["elapsed_ms"] = json!(elapsed.as_millis());
            record["status"] = json!(if result.is_ok() {
                "worker_replied"
            } else {
                "failed"
            });
            if let Some(failure) = safe_failure {
                record["stage"] = json!("before_model_submission");
                record["failure_kind"] = json!(failure.kind);
            } else if result.is_ok() {
                record["stage"] = json!("worker_reply_received");
            }
            if let Some(phase) = result.as_ref().err().and_then(worker::diagnostic_phase) {
                record["diagnostic_phase"] = json!(phase);
            }
            if let Some(exit) = result.as_ref().err().and_then(worker::exit_details) {
                record["worker_exit"] = exit;
            }
            if let Some(kind) = result.as_ref().err().and_then(worker::io_failure_kind) {
                record["worker_io_kind"] = json!(kind);
            }
        }
    }

    pub(super) fn mark_interrupted(&mut self) -> bool {
        if let Some(record) = self.attempts.last_mut()
            && record["status"] == "in_progress"
        {
            record["status"] = json!("interrupted");
        }
        std::mem::take(&mut self.in_flight)
    }

    pub(super) fn snapshot(&self) -> Value {
        json!({"managed_worker_attempts":self.worker_attempts,"safe_retries":self.safe_retries,
            "managed_worker_elapsed_ms":self.worker_elapsed.as_millis(),"last_safe_failure_kind":self.last_safe_failure,
            "managed_attempt_limit":self.attempt_limit,
            "attempts":self.attempt_limit.map(|_| &self.attempts)})
    }
}
pub(super) fn reconnect_delay(attempt: u32) -> Duration {
    Duration::from_secs((1u64 << attempt.min(9)).min(300))
}
pub(super) fn reconnect_with_jitter(attempt: u32, entropy: u64) -> Duration {
    let cap = reconnect_delay(attempt).as_secs();
    let spread = cap / 5;
    Duration::from_secs(cap - (entropy % (spread + 1)))
}
pub(super) async fn wait_for_console_cancel(path: Option<&Path>) {
    if let Some(path) = path {
        while !path.exists() {
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    } else {
        std::future::pending::<()>().await;
    }
}
impl Api {
    pub(super) async fn complete(&self, history: &[Value], compact: bool) -> Result<Value> {
        if self.budget(history, 0, compact)?["fits"] == false {
            return Err(anyhow::Error::new(blockers::Kind::ContextLimit)
                .context("context budget exhausted; no request sent. Use a larger window or start a new session with a focused handoff."));
        }
        self.complete_fitted(history, compact, None, false).await
    }

    pub(super) async fn complete_fitted(
        &self,
        history: &[Value],
        compact: bool,
        rejected_bytes: Option<usize>,
        bounded_summary: bool,
    ) -> Result<Value> {
        if self.model_facts["supports_vision"] == false {
            i_services::model_caps::check(
                &self.model_facts,
                None,
                lean::Run::has_images(history),
                false,
            )?;
        }
        {
            let mut usage = self.turn.task_usage.lock().unwrap();
            if bounded_summary {
                usage.begin_summary()?;
            } else {
                usage.begin_request()?;
            }
            console_frame(&usage.resource_frame());
        }
        let _span = self.turn.meter.span("model");
        self.turn.meter.model_input(history);
        if self.plugins.provider["completion"] == "plugin" {
            return self
                .complete_with_connection(history, compact, bounded_summary)
                .await;
        }
        let max_tokens = if bounded_summary {
            self.max_tokens.min(compression::OUTPUT_TOKENS)
        } else {
            self.max_tokens
        };
        let prepared = self.prepare(history, compact, None, max_tokens).await?;
        ensure!(
            prepared["body"].is_object(),
            "provider body must be an object"
        );
        let data = self.plugins.emit(
            "before_request",
            json!({"url":prepared["url"],"provider_scope":self.scope(),
            "body":prepared["body"],"history":provider_history(history),"compact":compact}),
        )?;
        let anchor = data["budget_anchor"].clone();
        let mut plan = prepared.clone();
        plan["url"] = data["url"].clone();
        let mut body = data["body"].clone();
        if bounded_summary {
            i::analysis::disable_tools(&mut body)?;
            for key in ["max_tokens", "max_completion_tokens", "max_output_tokens"] {
                if body.get(key).is_some() {
                    body[key] = json!(max_tokens);
                }
            }
        }
        let payload = serde_json::to_vec(&body)?;
        if let Some(previous) = rejected_bytes {
            if payload.len() >= previous {
                return Err(anyhow::Error::new(blockers::Kind::ContextLimit)
                    .context("provider request did not shrink after folding; not resent"));
            }
            eprintln!("[context: provider rejected the request; retrying once with less history]");
        }
        self.observe_request_shape(
            "native_http_body",
            i_context_budget::request_audit::Shape::from_encoded_body(&body, payload.len()),
            bounded_summary,
        );
        let ticket = self.turn.share_budget.reserve()?;
        let response = self
            .send(
                &plan,
                &payload,
                (!bounded_summary).then_some(&data["request_meta"]),
                Duration::from_secs(180),
            )
            .await
            .map_err(|error| {
                if error.is::<worker::ContextRejection>() {
                    error.context(RejectedPayloadBytes(payload.len()))
                } else {
                    error
                }
            })?;
        self.observe_usage(&response["usage"], &Value::Null, ticket)?;
        let data = self.plugins.emit(
            "after_response",
            json!({"response":response,"compact":compact,"request_meta":data["request_meta"]}),
        )?;
        let mut result = self.provider(
            "provider_parse",
            json!({"response":data["response"],"adapter_metadata":data["adapter_metadata"]}),
        )?["response"]
            .take();
        ensure!(
            result["choices"][0]["message"].is_object(),
            "provider returned no assistant message"
        );
        result["choices"][0]["message"]["_usage"] =
            json!({"tokens":data["response"]["usage"],"anchor":anchor});
        Ok(result)
    }
    pub(super) async fn prepare(
        &self,
        history: &[Value],
        compact: bool,
        management: Option<(&Value, &Workspace)>,
        max_tokens: usize,
    ) -> Result<Value> {
        let mut input = json!({"base_url":self.url,"model":self.model,"history":provider_history(history),
            "max_tokens":max_tokens,"tools":self.plugins.builtins(),"compact":compact,
            "plugin_tools":self.plugins.definitions,
            "use_max_tokens":self.config.use_max_tokens,"extra_body":self.config.extra_body,
            "allow_operations":self.config.provider_operations,"allow_cleanup":self.config.provider_cleanup,"action":management.map(|(action, _)| action)});
        if self.config.provider_operations {
            input["credential_scope"] = self.credential_scope();
        }
        let deadline = Instant::now() + Duration::from_secs(180);
        for step in 0..=8 {
            input["operations_remaining"] = json!(8 - step);
            let plan = self.provider(
                if management.is_some() {
                    "provider_manage"
                } else {
                    "provider_prepare"
                },
                input.clone(),
            )?;
            ensure!(
                Instant::now() < deadline,
                "provider preparation deadline exceeded"
            );
            if plan.get("operation").is_none() {
                return Ok(plan);
            }
            ensure!(
                self.config.provider_operations && step < 8,
                "provider operations disabled or limit exceeded"
            );
            if plan["operation"]["method"] == "DELETE"
                && !(self.config.provider_cleanup && plan["operation"]["cleanup"] == true)
            {
                management
                    .context("DELETE requires explicit provider management")?
                    .1
                    .approve(
                        &format!("REMOTE DELETE (not retried): {}", plan["operation"]["url"]),
                        true,
                    )?;
            } else if plan["operation"]["method"] == "DELETE" {
                eprintln!("provider cleanup: DELETE authorized; NOT retried");
            }
            let payload = STANDARD.decode(field(&plan["operation"], "body_base64")?)?;
            ensure!(
                payload.len() <= 16 * 1024 * 1024,
                "provider operation exceeds 16 MiB"
            );
            let remaining = deadline
                .checked_duration_since(Instant::now())
                .context("provider operation deadline exceeded")?;
            input["operation_result"] = self
                .send(&plan["operation"], &payload, None, remaining)
                .await
                .context("provider operation failed; outcome may be unknown; NOT retried")?;
            input["operation_state"] = plan["state"].clone();
        }
        bail!("provider operation limit exceeded")
    }
    pub(super) async fn send(
        &self,
        prepared: &Value,
        payload: &[u8],
        retry: Option<&Value>,
        timeout: Duration,
    ) -> Result<Value> {
        let url = url::Url::parse(field(prepared, "url")?)?;
        ensure!(
            url.origin() == url::Url::parse(&self.url)?.origin(),
            "plugin cannot change API origin"
        );
        ensure!(payload.len() <= 48 * 1024 * 1024, "request exceeds 48 MiB");
        let content_type = match prepared.get("content_type") {
            Some(value) => value.as_str().context("invalid provider content_type")?,
            None => "application/json",
        };
        let method = prepared
            .get("method")
            .map(|v| v.as_str().context("invalid provider method"))
            .transpose()?
            .unwrap_or("POST");
        ensure!(
            matches!(method, "POST" | "GET" | "DELETE") && (retry.is_none() || method == "POST"),
            "unsupported provider method"
        );
        ensure!(
            method == "POST" || payload.is_empty(),
            "GET/DELETE body must be empty"
        );
        let mut request = http::Request::builder()
            .method(method)
            .uri(url.as_str())
            .header("content-type", content_type);
        for (name, value) in prepared["headers"]
            .as_object()
            .context("provider headers must be an object")?
        {
            request = request.header(
                provider_header(name)?,
                value.as_str().context("invalid provider header")?,
            );
        }
        if !prepared["auth"].is_null() {
            let name = provider_header(field(&prepared["auth"], "header")?)?;
            let prefix = field(&prepared["auth"], "prefix")?;
            let _: http::HeaderValue = prefix.parse().context("invalid auth prefix")?;
            ensure!(
                !prepared["headers"]
                    .as_object()
                    .unwrap()
                    .keys()
                    .any(|key| key.eq_ignore_ascii_case(name.as_str())),
                "provider auth header collision"
            );
            if !self.key.is_empty() {
                let mut value: http::HeaderValue = format!("{prefix}{}", self.key).parse()?;
                value.set_sensitive(true);
                request = request.header(name, value);
            }
        }
        let request = request.body(payload.to_vec())?;
        let send = async {
            match retry {
                Some(meta) => {
                    net::send(
                        &self.client,
                        request,
                        self.config.network_retries.unwrap_or(5),
                        &self.turn.meter,
                        || {
                            self.plugins
                                .emit("request_retry", json!({"request_meta":meta}))
                                .map(|_| ())
                        },
                    )
                    .await
                }
                None => net::exchange(&self.client, request, timeout).await,
            }
        };
        let response = tokio::select! {
            biased;
            _ = wait_for_console_cancel(self.turn.cancel_file.as_deref()) => bail!(blockers::Kind::Cancelled),
            response = send => response.context(blockers::Kind::SubmissionUnknown)?,
        };
        if !response.status_obj().is_success() {
            if retry.is_some()
                && response.body.len() <= 16_384
                && matches!(response.status, 400 | 422)
                && serde_json::from_slice::<Value>(&response.body).is_ok_and(|body| {
                    body.pointer("/error/code").and_then(Value::as_str)
                        == Some("context_length_exceeded")
                })
            {
                return Err(anyhow::Error::new(worker::ContextRejection)
                    .context(blockers::Kind::ContextLimit));
            }
            return Err(
                anyhow::Error::new(blockers::Kind::ProviderHttpError).context(format!(
                    "API {}: {}",
                    response.status,
                    clip(
                        &String::from_utf8_lossy(&response.body),
                        self.plugins.io_limit
                    )
                )),
            );
        }
        serde_json::from_slice(&response.body).context(blockers::Kind::ProviderInvalidResponse)
    }
    fn credential_scope(&self) -> Value {
        if self.config.provider_operations {
            json!(format!("{:x}", sha2::Sha256::digest(self.key.as_bytes())))
        } else {
            Value::Null
        }
    }
    pub(super) fn scope(&self) -> Value {
        let mut scope = json!([
            self.url,
            self.protocol,
            self.plugins.provider,
            self.config.extra_body,
            self.config.use_max_tokens
        ]);
        if self.config.provider_operations {
            scope.as_array_mut().unwrap().push(self.credential_scope());
        }
        scope
    }
    pub(super) fn provider(&self, event: &str, mut data: Value) -> Result<Value> {
        data["version"] = json!(1);
        data["protocol"] = json!(self.protocol);
        let result = self
            .plugins
            .call(&self.plugins.provider, event, data)
            .with_context(|| format!("provider {event} failed; check provider binding/runtime"))?;
        ensure!(result["version"] == 1, "unsupported provider contract");
        Ok(result)
    }
    pub(super) fn budget(
        &self,
        messages: &[Value],
        pending: usize,
        compact: bool,
    ) -> Result<Value> {
        if self.config.budget.is_null() {
            return Ok(json!({}));
        }
        let data = self.plugins.emit(
            "context_budget",
            json!({"history":provider_history(messages),"model":self.model,"provider_scope":self.budget_scope(compact),"budget_connection":self.budget_connection,
            "reuse_budget_prefix":!self.turn.private_turn && self.turn.private_context.is_none(),
            "max_tokens":self.max_tokens,"tools":self.plugins.builtins(),
            "plugin_tools":self.plugins.budget_tools,
            "summary_policy":self.plugins.handles("compact_plan"),
            "policy":self.config.budget,"pending_tools":pending,"compact":compact}),
        )?;
        let reported = data["estimated_input_tokens"].is_u64() && data["fits"].is_boolean();
        ensure!(reported, "budget requires valid context_budget output");
        Ok(data)
    }
}
pub(super) fn provider_history(history: &[Value]) -> Value {
    let mut history = json!(history);
    i_session::image_markers::strip(&mut history);
    if let Some(rows) = history.as_array_mut() {
        i_context_budget::request_audit::InputOrigin::strip_projection(rows);
    }
    for message in history.as_array_mut().into_iter().flatten() {
        if let Some(record) = message.as_object_mut() {
            record.remove(i_session::session_log::SAVED_TOOL_DIFF);
            record.remove("_i_local_input");
            record.remove("_i_shared_input");
            record.remove("_i_private_context_used");
        }
    }
    history
}
