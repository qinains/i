//! One optional, non-generating cache touch. Never replay a completion or its tools.
use super::*;
use std::time::Instant;

pub(super) struct Refresh {
    plan: Value,
    bytes: Vec<u8>,
    sent: Instant,
    cached: u64,
    uncached: u64,
}

fn official(plan: &Value) -> bool {
    plan["url"] == "https://api.anthropic.com/v1/messages" && plan["auth"]["header"] == "x-api-key"
}

impl Refresh {
    pub(super) fn prepare(
        mut plan: Value,
        mut body: Value,
        usage: &Value,
        sent: Instant,
    ) -> Option<Self> {
        let cache = &body["cache_control"];
        if !official(&plan)
            || cache["type"] != "ephemeral"
            || cache.get("ttl").is_some_and(|v| v != "5m")
            || body.get("thinking").is_some()
            || body.get("mcp_servers").is_some()
            || body["tools"].as_array().is_some_and(|tools| {
                tools
                    .iter()
                    .any(|t| t.get("type").is_some_and(|v| v != "custom"))
            })
        {
            return None;
        }
        let cached = usage["cache_read_input_tokens"]
            .as_u64()
            .unwrap_or(0)
            .checked_add(usage["cache_creation_input_tokens"].as_u64().unwrap_or(0))?;
        if cached == 0 {
            return None;
        }
        let uncached = usage["input_tokens"].as_u64()?;
        plan.as_object_mut()?.remove("body");
        body["max_tokens"] = json!(0);
        body["stream"] = json!(false);
        Some(Self {
            plan,
            bytes: serde_json::to_vec(&body).ok()?,
            sent,
            cached,
            uncached,
        })
    }
}

impl Api {
    pub(super) fn set_cache_ttl(&self, body: &mut Value) -> Result<()> {
        if let Some(ttl) = &self.config.anthropic_cache_ttl {
            ensure!(
                matches!(ttl.as_str(), "5m" | "1h"),
                "invalid Anthropic cache lifetime"
            );
            body.as_object_mut()
                .context("expected request object")?
                .entry("cache_control")
                .or_insert_with(|| json!({"type":"ephemeral","ttl":ttl}));
        }
        Ok(())
    }

    pub(super) fn cache_refresh_enabled(&self, plan: &Value) -> bool {
        self.config.anthropic_cache_refresh
            && self.protocol == "anthropic"
            && official(plan)
            && !self.turn.private_turn
            && self.turn.private_context.is_none()
            && !share_sandbox::shared()
            && env::var_os("I_CONSOLE_SHARED_TASK").is_none()
            && env::var_os(i_services::goal_budget::ENV).is_none()
    }

    pub(super) fn during_command<T>(&self, run: impl FnOnce() -> T) -> T {
        let Some(refresh) = self.turn.refresh.lock().unwrap().take() else {
            return run();
        };
        let (stop, rx) = tokio::sync::oneshot::channel::<()>();
        let (value, unused) = std::thread::scope(|scope| {
            let refresh = &refresh;
            let worker = std::thread::Builder::new().spawn_scoped(scope, move || {
                let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                else {
                    return false;
                };
                rt.block_on(self.touch_cache(refresh, rx))
            });
            let value = run();
            drop(stop);
            (value, worker.is_ok_and(|w| w.join().unwrap_or(false)))
        });
        if unused {
            *self.turn.refresh.lock().unwrap() = Some(refresh);
        }
        value
    }

    // Only a command that finished before the deadline can reuse the timer.
    async fn touch_cache(
        &self,
        refresh: &Refresh,
        mut stop: tokio::sync::oneshot::Receiver<()>,
    ) -> bool {
        let delay = Duration::from_secs(240).saturating_sub(refresh.sent.elapsed());
        tokio::select! {
            biased;
            _ = &mut stop => return true,
            _ = tokio::time::sleep(delay) => {}
        }
        if refresh.sent.elapsed() >= Duration::from_secs(285) {
            return false;
        }
        {
            let mut totals = self.turn.task_usage.lock().unwrap();
            if totals
                .begin_refresh(refresh.cached, refresh.uncached)
                .is_err()
            {
                return false;
            }
        }
        let reply = tokio::select! {
            biased;
            _ = &mut stop => None,
            reply = self.send(&refresh.plan, &refresh.bytes, None, Duration::from_secs(5)) => reply.ok()
        };
        if let Some(response) = reply {
            let usage = &response["usage"];
            let (cost, frame) = {
                let mut totals = self.turn.task_usage.lock().unwrap();
                (
                    totals.record_cost(usage, "anthropic"),
                    totals.resource_frame(),
                )
            };
            console_frame(&frame);
            let tokens = i_context_budget::accounting::cache_usage(usage).map(|v| v.input);
            net_sample(
                "metrics.usage",
                &json!({"purpose":"cache_refresh","tokens":tokens,"usage":usage,"reference_usd":cost}),
            );
        } else {
            net_sample("metrics.cache_refresh", &json!({"failed":true}));
        }
        false
    }
}

#[test]
fn refresh_only_touches_official_short_cache_without_generation() {
    let plan = json!({"url":"https://api.anthropic.com/v1/messages","auth":{"header":"x-api-key"}});
    let mut body = json!({"max_tokens":5000,"cache_control":{"type":"ephemeral"},"stream":true});
    let usage = json!({"cache_creation_input_tokens":4096,"input_tokens":2});
    let prepare = |p, b| Refresh::prepare(p, b, &usage, Instant::now());
    let r = prepare(plan.clone(), body.clone()).unwrap();
    let wire: Value = serde_json::from_slice(&r.bytes).unwrap();
    assert_eq!(wire["max_tokens"], 0);
    assert_eq!(wire["stream"], false);
    assert!(
        prepare(
            json!({"url":"https://example.org/v1/messages"}),
            body.clone()
        )
        .is_none()
    );
    body["cache_control"]["ttl"] = json!("1h");
    assert!(prepare(plan, body).is_none());
}
