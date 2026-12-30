use anyhow::{Result, ensure};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
mod delegates;
mod folds;

fn token_total(sum: u128) -> Value {
    match u64::try_from(sum) {
        Ok(sum) => json!(sum),
        Err(_) => json!(sum.to_string()),
    }
}

#[derive(Clone, Debug, Default, serde::Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ResourcePolicy {
    max_requests: Option<u64>,
    max_estimated_usd: Option<f64>,
    rates: BTreeMap<String, Rates>,
}

impl ResourcePolicy {
    /// A routing preference can only tighten the task's existing backstops.
    pub fn constrain_fleet(&mut self, requests: u64, micros: u64) -> Result<()> {
        ensure!(
            (1..=1_000_000).contains(&requests) && (1..=9_000_000_000_000_000).contains(&micros),
            "invalid fleet budget"
        );
        self.max_requests = Some(requests.min(self.max_requests.unwrap_or(requests)));
        let usd = micros as f64 / 1e6;
        self.max_estimated_usd = Some(usd.min(self.max_estimated_usd.unwrap_or(usd)));
        Ok(())
    }

    pub fn fleet_quote(&self, model: &str, input: u64, output: u64) -> Option<u64> {
        TaskUsage::with_policy(self, model).ok()?;
        let rate = self.rates.get(model)?;
        let prompt = rate
            .input
            .max(rate.cached)
            .max(rate.cache_write.unwrap_or(0.));
        let quote = (prompt * input as f64 + rate.output * output as f64).ceil();
        (quote <= 9e15 && self.max_estimated_usd.is_none_or(|cap| quote <= cap * 1e6))
            .then_some(quote as u64)
    }
}

#[derive(Clone, Copy, Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Rates {
    input: f64,
    cached: f64,
    output: f64,
    cache_write: Option<f64>,
}

#[derive(Default)]
struct Tokens {
    sum: u128,
    reported: u64,
}

impl Tokens {
    fn add(&mut self, value: Option<u64>) {
        if let Some(value) = value {
            self.sum += u128::from(value);
            self.reported += 1;
        }
    }

    fn display(&self, responses: u64) -> String {
        match self.reported {
            0 => "not reported".into(),
            n if n == responses => self.sum.to_string(),
            n => format!("{} ({n}/{responses} reported)", self.sum),
        }
    }

    fn snapshot(&self) -> Value {
        let tokens = match self.reported {
            0 => Value::Null,
            _ => token_total(self.sum),
        };
        json!({"tokens":tokens,"reported_responses":self.reported})
    }
}

#[derive(Default)]
enum DelegateOverlap {
    #[default]
    Disabled,
    Ready(u64),
    Used,
}

#[derive(Default)]
pub struct TaskUsage {
    refreshing: bool,
    refresh_lane: Lane,
    responses: u64,
    input: Tokens,
    cached: Tokens,
    output: Tokens,
    image_input: Tokens,
    cache_pairs: Ratio,
    slots: BTreeMap<String, Ratio>,
    requests: u64,
    max_requests: Option<u64>,
    max_estimated_usd: Option<f64>,
    rates: Option<Rates>,
    request_rates: Option<Rates>,
    estimated_usd: f64,
    cost_components: [f64; 4],
    cache_read_discount_usd: f64,
    priced_responses: u64,
    last: Option<[Option<u64>; 3]>,
    summary_request: bool,
    model_lane: Lane,
    summary_lane: Lane,
    delegate_lane: Lane,
    delegate_quotes: Vec<u64>,
    delegate_overlap: DelegateOverlap,
    prefix_stats: PrefixStats,
    folds: folds::Stats,
    prefix: Option<Value>,
    last_model_input: Option<u64>,
    last_model_cached: Option<u64>,
    first_model_input: Option<u64>,
}

// Compare completed model requests within one turn. A stable local prefix
// is not evidence that the remote provider actually reused any tokens.
#[derive(Default)]
struct PrefixStats {
    http_body_samples: u64,
    body_bytes: u64,
    section_json_bytes: std::collections::BTreeMap<&'static str, u64>,
    stable: u64,
    system: u64,
    tools: u64,
    history: u64,
    images: u64,
    unknown: u64,
    reuse: Ratio,
}

impl PrefixStats {
    fn observe(&mut self, prefix: &Value, input: Option<u64>, cached: Option<u64>) {
        if let Some(size) = prefix["body_bytes"].as_u64().filter(|n| *n > 0) {
            self.http_body_samples += 1;
            self.body_bytes = self.body_bytes.saturating_add(size);
            for key in [
                "system",
                "tool_schema",
                "current_input",
                "history",
                "tool_output",
                "image",
            ] {
                if let Some(n) = prefix["section_json_bytes"][key]
                    .as_u64()
                    .filter(|n| *n <= size)
                {
                    let total = self.section_json_bytes.entry(key).or_default();
                    *total = total.saturating_add(n);
                }
            }
        }
        if prefix["compared_prefix_items"].as_u64().is_none() {
            return;
        }
        match prefix["first_change"].as_str() {
            Some("system") => self.system += 1,
            Some("tools") => self.tools += 1,
            Some("history" | "history_shortened") if prefix["image_changed"] == true => {
                self.images += 1
            }
            Some("history" | "history_shortened") => self.history += 1,
            Some("append_only") | None
                if prefix["prefix_scan_capped"] == false
                    && prefix["compared_prefix_items"].as_u64() > Some(0) =>
            {
                self.stable += 1;
                if let (Some(n), Some(hit)) = (input, cached)
                    && n > 0
                    && hit <= n
                {
                    self.reuse.add(hit, n);
                }
            }
            _ => self.unknown += 1,
        }
    }

    fn snapshot(&self) -> Value {
        json!({"http_body_samples":self.http_body_samples,"stable":self.stable,"system":self.system,"tools":self.tools,"history":self.history,
            "body_bytes":self.body_bytes,"section_json_bytes":self.section_json_bytes,
            "images":self.images,"unknown":self.unknown,"paired":self.reuse.paired,
            "basis_points":self.reuse.basis_points()})
    }
}

#[derive(Default)]
struct Lane {
    requests: u64,
    responses: u64,
    input: Tokens,
    cached: Tokens,
    output: Tokens,
    ratio: Ratio,
    zero_reads: u64,
    zero_reads_after_append: u64,
    estimated_usd: f64,
    priced_responses: u64,
}

impl Lane {
    fn snapshot(&self) -> Value {
        json!({"requests":self.requests,"responses":self.responses,
            "input":self.input.snapshot(),"cached_input":self.cached.snapshot(),"output":self.output.snapshot(),
            "cache_zero_reads":self.zero_reads,"cache_zero_after_append":self.zero_reads_after_append,
            "cache_basis_points":self.ratio.basis_points(),"cache_paired_responses":self.ratio.paired,
            "paired_input":u64::try_from(self.ratio.denominators).ok().filter(|_| self.ratio.paired>0),
            "paired_cached":u64::try_from(self.ratio.numerators).ok().filter(|_| self.ratio.paired>0),
            "estimated_usd":(self.priced_responses>0).then_some(self.estimated_usd),
            "priced_responses":self.priced_responses})
    }
}

#[derive(Default)]
struct Ratio {
    label: String,
    numerators: u128,
    denominators: u128,
    paired: u64,
}

impl Ratio {
    fn add(&mut self, numerator: u64, denominator: u64) {
        self.numerators += u128::from(numerator);
        self.denominators += u128::from(denominator);
        self.paired += 1;
    }

    fn basis_points(&self) -> Option<u64> {
        (self.denominators != 0).then(|| {
            ((self.numerators * 10_000 + self.denominators / 2) / self.denominators) as u64
        })
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Pressure {
    context: u8,
    price: u8,
    requests: Option<u64>,
}

impl TaskUsage {
    // Keep the footer independent of summary/refresh calls and of historical
    // averages. A missing provider counter invalidates the previous sample.
    fn last_cache_bps(&self) -> Option<u64> {
        let input = self.last_model_input.filter(|n| *n > 0)?;
        let cached = self.last_model_cached.filter(|n| *n <= input)?;
        let mut ratio = Ratio::default();
        ratio.add(cached, input);
        ratio.basis_points().map(|bps| {
            if cached == 0 || cached == input {
                bps
            } else {
                bps.clamp(1, 9999)
            }
        })
    }

    #[cfg(test)]
    pub(super) fn feedback(
        &self,
        context: &Value,
        seconds: u64,
        previous: &mut Pressure,
    ) -> Option<String> {
        self.batch_feedback(context, seconds, previous, false)
    }

    pub(super) fn batch_feedback(
        &self,
        context: &Value,
        seconds: u64,
        previous: &mut Pressure,
        managed: bool,
    ) -> Option<String> {
        let percent = context["estimated_input_tokens"]
            .as_u64()
            .zip(
                context["capacity"]
                    .as_u64()
                    .or_else(|| context["window"].as_u64()),
            )
            .and_then(|(used, window)| used.saturating_mul(100).checked_div(window));
        let remaining = self.max_requests.map(|n| n.saturating_sub(self.requests));
        let price = self.max_estimated_usd.map_or(0, |max| {
            [0.8, 0.9, 0.95, 1.0]
                .into_iter()
                .filter(|fraction| self.estimated_usd >= max * fraction)
                .count() as u8
        });
        // Only model-managed mode trades a transient tail for regular feedback.
        let thresholds: i_context_budget::PressureThresholds =
            serde_json::from_value(context["pressure_percent"].clone()).unwrap_or_default();
        let current = Pressure {
            context: percent.map_or(0, |p| thresholds.band(p)),
            price,
            // The penultimate note would disappear from the final request's prefix.
            requests: remaining.filter(|n| *n == 1),
        };
        let old = std::mem::replace(previous, current);
        // No known window and no provider usage: a step/time-only message
        // would displace the tool result without supplying any budget signal.
        let managed = managed && (percent.is_some() || self.last_cache_bps().is_some());
        if !managed
            && current.context <= old.context
            && current.price <= old.price
            && (current.requests.is_none() || current.requests == old.requests)
        {
            return None;
        }
        let mut fields = Vec::new();
        if managed {
            fields.push(format!("step {}", self.model_lane.responses));
            if let (Some(used), Some(cap), Some(p)) = (
                context["estimated_input_tokens"].as_u64(),
                context["capacity"]
                    .as_u64()
                    .or_else(|| context["window"].as_u64()),
                percent,
            ) {
                fields.push(format!(
                    "ctx ~{used}/{cap} ({p}%), ~{} left before tool results",
                    cap.saturating_sub(used)
                ));
            }
        } else if let Some(p) = percent {
            fields.push(format!("ctx ~{p}%"));
        }
        if current.context == 1 && old.context == 0 && remaining.is_none_or(|left| left > 2) {
            fields.push("reuse evidence; inspect context_history sizes before large reads".into());
        } else if current.context >= 2 && old.context < 2 {
            fields
                .push("consider folding recoverable old context; keep current constraints, decisions and pending work; preview batch changes first".into());
        }
        if let Some(n) = remaining {
            fields.push(format!("requests left: {n}"));
        }
        if price > 0
            && let Some(max) = self.max_estimated_usd
        {
            fields.push(format!("limit ${max:.4}"));
        }
        if managed {
            if let Some(bps) = self.last_cache_bps() {
                fields.push(format!("last cache {:.2}%", bps as f64 / 100.0));
            }
        } else if let Some(bps) = self.cache_pairs.basis_points() {
            let partial = if self.cache_pairs.paired == self.responses {
                ""
            } else {
                " partial"
            };
            fields.push(format!("cache {:.1}%{partial}", bps as f64 / 100.0));
        }
        if self.priced_responses > 0 && self.priced_responses == self.requests {
            fields.push(format!("est ${:.4}", self.estimated_usd));
        }
        if fields.is_empty() {
            return None;
        }
        fields.push(format!("{seconds}s"));
        Some(format!("\n[meter {}]", fields.join(" | ")))
    }

    pub fn limit_hint(&self, max_steps: usize) -> Option<String> {
        let mut limits = Vec::new();
        if max_steps != usize::MAX {
            limits.push(format!("at most {max_steps} agent steps"));
        }
        if let Some(requests) = self.max_requests {
            limits.push(format!("at most {requests} model requests"));
        }
        if let Some(usd) = self.max_estimated_usd {
            limits.push(format!("the host stops before the next request at a USD ${usd} reference-cost threshold or if pricing is incomplete"));
        }
        (!limits.is_empty()).then(|| {
            format!(
                "Task limits: {}. These are host limits, not targets or a live countdown.",
                limits.join("; ")
            )
        })
    }

    pub fn with_policy(policy: &ResourcePolicy, model: &str) -> Result<Self> {
        ensure!(
            policy
                .max_requests
                .is_none_or(|value| (1..=1_000_000).contains(&value)),
            "invalid resources.max_requests"
        );
        ensure!(
            policy
                .max_estimated_usd
                .is_none_or(|value| value.is_finite() && value > 0.0),
            "invalid resources.max_estimated_usd"
        );
        let rates = policy.rates.get(model).copied();
        if let Some(rate) = rates {
            ensure!(
                [
                    Some(rate.input),
                    Some(rate.cached),
                    Some(rate.output),
                    rate.cache_write
                ]
                .into_iter()
                .flatten()
                .all(|value| value.is_finite() && (0.0..=1e9).contains(&value)),
                "invalid reference token rates"
            );
        }
        ensure!(
            policy.max_estimated_usd.is_none() || rates.is_some(),
            "estimated cost limit requires rates for the selected model"
        );
        Ok(Self {
            max_requests: policy.max_requests,
            max_estimated_usd: policy.max_estimated_usd,
            rates,
            ..Self::default()
        })
    }

    /// Apply a narrower host budget without changing the model's rates.
    pub fn restrict(&mut self, requests: u64, usd: Option<f64>) -> Result<()> {
        ensure!((1..=1_000_000).contains(&requests), "invalid request cap");
        if let Some(cap) = usd {
            ensure!(cap.is_finite() && cap > 0.0, "invalid estimated cost cap");
            ensure!(
                self.rates.is_some(),
                "estimated cost limit requires rates for the selected model"
            );
            self.max_estimated_usd = Some(self.max_estimated_usd.map_or(cap, |n| n.min(cap)));
        }
        self.max_requests = Some(self.max_requests.map_or(requests, |n| n.min(requests)));
        Ok(())
    }

    pub fn begin_request(&mut self) -> Result<()> {
        self.begin_kind(false)
    }

    // At 85% pressure, folding to 75% can save about 12% of the input.
    // Avoid sacrificing a larger observed prefix discount before urgent pressure.
    pub fn valuable_prefix(&self) -> bool {
        let (Some(rate), Some(input), Some(cached)) =
            (self.rates, self.last_model_input, self.last_model_cached)
        else {
            return false;
        };
        input > 0
            && cached <= input
            && cached as f64 * (rate.input - rate.cached) > input as f64 * rate.input * 0.12
    }

    pub fn uncached_input_usd(&self, tokens: u64) -> Option<f64> {
        self.rates.map(|r| tokens as f64 * r.input / 1e6)
    }

    pub fn cached_input_usd(&self, tokens: u64) -> Option<f64> {
        self.rates.map(|r| tokens as f64 * r.cached / 1e6)
    }

    pub fn summary_meter(&self) -> (u64, u64, f64) {
        let lane = &self.summary_lane;
        (lane.requests, lane.priced_responses, lane.estimated_usd)
    }

    pub fn summary_cost_since(&self, start: (u64, u64, f64), local: bool) -> Option<f64> {
        let (requests, priced, cost) = self.summary_meter();
        let n = requests.checked_sub(start.0)?;
        (priced.checked_sub(start.1)? == n && (n > 0 || local) && cost >= start.2)
            .then_some(cost - start.2)
    }

    pub fn begin_refresh(&mut self, cached: u64, uncached: u64) -> Result<()> {
        let rate = self
            .rates
            .ok_or_else(|| anyhow::anyhow!("unknown refresh price"))?;
        let write = rate.cache_write.unwrap_or(0.);
        ensure!(
            self.has_request_slots(2)
                && self.max_estimated_usd.is_none()
                && self.refresh_lane.requests == 0
                && rate.cached > 0.
                && (cached as f64) * rate.cached + (uncached as f64) * rate.input
                    < (cached as f64) * (write - rate.cached),
            "refresh would consume continuation budget or exceed expected savings"
        );
        self.requests += 1;
        self.request_rates = self.rates;
        self.refreshing = true;
        self.summary_request = false;
        self.refresh_lane.requests += 1;
        Ok(())
    }

    pub fn begin_summary(&mut self) -> Result<()> {
        self.begin_kind(true)
    }

    pub fn begin_summary_for(&mut self, policy: &ResourcePolicy, model: &str) -> Result<()> {
        let rates = Self::with_policy(policy, model)?.rates;
        ensure!(
            self.max_estimated_usd.is_none() || rates.is_some(),
            super::blockers::Kind::CostIncomplete
        );
        self.begin_kind(true)?;
        self.request_rates = rates;
        Ok(())
    }

    fn begin_kind(&mut self, summary: bool) -> Result<()> {
        ensure!(
            self.max_requests.is_none_or(|max| self.requests < max),
            super::blockers::Kind::RequestLimit
        );
        if !summary && let DelegateOverlap::Ready(quote) = self.delegate_overlap {
            // A sibling may have settled above its quote since admission.
            self.delegate_capacity(&[], Some(quote))?;
            self.delegate_overlap = DelegateOverlap::Used;
        } else if let Some(limit) = self.max_estimated_usd {
            ensure!(
                self.priced_responses == self.requests,
                super::blockers::Kind::CostIncomplete
            );
            ensure!(self.estimated_usd < limit, super::blockers::Kind::CostLimit);
        }
        self.refreshing = false;
        self.requests = self.requests.saturating_add(1);
        self.summary_request = summary;
        self.request_rates = self.rates;
        if !summary {
            self.prefix = None;
        }
        self.lane().requests += 1;
        Ok(())
    }

    fn lane(&mut self) -> &mut Lane {
        if self.refreshing {
            &mut self.refresh_lane
        } else if self.summary_request {
            &mut self.summary_lane
        } else {
            &mut self.model_lane
        }
    }

    pub fn observe_prefix(&mut self, prefix: Value) {
        if !self.summary_request {
            self.prefix = Some(prefix);
        }
    }

    pub(super) fn observe_fold(&mut self, delta: Option<i64>) {
        self.folds.observe(delta);
    }

    pub fn last_total_tokens(&self) -> Option<u64> {
        let [input, _, output] = self.last?;
        input?.checked_add(output?)
    }

    pub fn last_provider_input(&self) -> Option<u64> {
        self.last_model_input.filter(|input| *input > 0)
    }

    pub fn has_request_slots(&self, count: u64) -> bool {
        self.max_requests
            .is_none_or(|max| count <= max.saturating_sub(self.requests))
    }

    pub fn resources(&self) -> Value {
        let mut delegate = self.delegate_lane.snapshot();
        delegate["pending"] = json!(self.delegate_quotes.len());
        delegate["reserved_micros"] = json!(self.delegate_quotes.iter().sum::<u64>());
        json!({"requests": self.requests,"request_limit":self.max_requests,"cache_refresh":self.refresh_lane.snapshot(),
            "remaining_requests":self.max_requests.map(|max| max.saturating_sub(self.requests)),
            "estimated_usd":(self.priced_responses > 0).then_some(self.estimated_usd),
            "cache_read_discount_usd":(self.priced_responses > 0).then_some(self.cache_read_discount_usd),
            "estimated_usd_breakdown":(self.priced_responses > 0).then(|| json!({
                "uncached_input":self.cost_components[0], "cached_input":self.cost_components[1],
                "output":self.cost_components[2], "cache_write":self.cost_components[3]
            })),
            "price_limit_usd":self.max_estimated_usd,"priced_responses":self.priced_responses,
            "last_usage":self.last.map(|[input,cached,output]| json!({"input":input,"cached":cached,"output":output})),
            "last_main_usage":(self.model_lane.responses > 0).then(||json!({"input":self.last_model_input,"cached":self.last_model_cached})),
            "unpriced_requests":self.requests.saturating_sub(self.priced_responses),
            "model":self.model_lane.snapshot(),"summary":self.summary_lane.snapshot(),"delegate":delegate,
            "model_input_span":{"first":self.first_model_input,"last":self.last_model_input},
            "prefix":self.prefix,"prefix_stats":self.prefix_stats.snapshot(),"fold_stats":self.folds.snapshot(),"reported_image_input":self.image_input.snapshot()})
    }

    pub fn resource_frame(&self) -> String {
        format!(":resources:{}", self.resources())
    }

    pub fn snapshot(&self) -> Value {
        json!({"responses":self.responses,"input":self.input.snapshot(),"cached_input":self.cached.snapshot(),
            "output":self.output.snapshot(),"reported_image_input":self.image_input.snapshot(),
            "cache_hit":{"basis_points":self.cache_pairs.basis_points(),"paired_responses":self.cache_pairs.paired,
                "input_tokens":token_total(self.cache_pairs.denominators),
                "cached_input_tokens":token_total(self.cache_pairs.numerators)},
            "cache_read_discount_usd":(self.priced_responses>0).then_some(self.cache_read_discount_usd),
            "resources":self.resources()})
    }

    pub fn cache_frame(&self) -> Option<String> {
        (self.model_lane.responses > 0)
            .then(|| format!(":slots:{}", json!([self.last_cache_slot()])))
    }

    fn last_cache_slot(&self) -> Value {
        let bps = self.last_cache_bps();
        json!({"label":"Cache","bps":bps,"paired":u64::from(bps.is_some()),"responses":1})
    }

    pub fn reference_cost_summary(&self) -> Option<String> {
        (self.priced_responses > 0).then(|| {
            let [input, cached, output, written] = self.cost_components;
            format!(
                "[reference cost | ${:.6} (priced {}/{}): uncached input ${input:.6}; cached input ${cached:.6}; output ${output:.6}; cache write ${written:.6}]",
                self.estimated_usd, self.priced_responses, self.requests
            )
        })
    }

    pub fn record(&mut self, usage: &Value, protocol: &str) {
        self.record_cost(usage, protocol);
    }

    /// Return only this response's estimate; a missing price is not zero.
    pub fn record_cost(&mut self, usage: &Value, protocol: &str) -> Option<f64> {
        self.record_response(usage, protocol, false, self.request_rates)
            .0
    }

    fn record_response(
        &mut self,
        usage: &Value,
        protocol: &str,
        delegate: bool,
        rates: Option<Rates>,
    ) -> (Option<f64>, Option<u64>) {
        let main = !delegate && !self.summary_request && !self.refreshing;
        let counts = i_context_budget::accounting::cache_usage(usage);
        let cached = counts.map(|c| c.read);
        let creation = counts.map(|c| c.write);
        let chat = usage.get("prompt_tokens").is_some() || usage.get("completion_tokens").is_some();
        let output = usage[if chat {
            "completion_tokens"
        } else {
            "output_tokens"
        }]
        .as_u64();
        let input = counts.map(|c| c.input).or_else(|| {
            if chat {
                return usage["prompt_tokens"].as_u64();
            }
            let raw = usage["input_tokens"].as_u64()?;
            if protocol == "anthropic" || usage.get("cache_read_input_tokens").is_some() {
                // Invalid component totals cannot calibrate a future request.
                if usage.get("cache_read_input_tokens").is_some() {
                    return None;
                }
                return raw.checked_add(
                    usage
                        .get("cache_creation_input_tokens")
                        .map_or(Some(0), Value::as_u64)?,
                );
            }
            Some(raw)
        });
        if main {
            self.folds.response(input, cached, self.prefix.as_ref());
            if self.model_lane.responses == 0 {
                self.first_model_input = input;
            }
            self.last_model_input = input;
            self.last_model_cached = cached;
        }
        self.responses += 1;
        self.input.add(input);
        self.image_input.add(
            usage["input_tokens_details"]["image_tokens"]
                .as_u64()
                .or_else(|| usage["prompt_tokens_details"]["image_tokens"].as_u64())
                .filter(|value| input.is_none_or(|total| *value <= total)),
        );
        if !delegate && !self.refreshing {
            self.last = Some([input, cached, output]);
        }
        self.cached.add(cached);
        self.output.add(output);
        let mut cost = None;
        if let (Some(rate), Some(input), Some(cached), Some(output), Some(written)) =
            (rates, input, cached, output, creation)
            && let Some(normal) = input
                .checked_sub(cached)
                .and_then(|n| n.checked_sub(written))
            && (written == 0 || rate.cache_write.is_some())
        {
            self.cache_read_discount_usd += cached as f64 * (rate.input - rate.cached) / 1e6;
            let mut amount = 0.;
            for (total, component) in self.cost_components.iter_mut().zip([
                normal as f64 * rate.input,
                cached as f64 * rate.cached,
                output as f64 * rate.output,
                written as f64 * rate.cache_write.unwrap_or(0.0),
            ]) {
                let usd = component / 1e6;
                *total += usd;
                amount += usd;
            }
            cost = Some(amount);
            self.estimated_usd += amount;
            self.priced_responses += 1;
        }
        if let (Some(input), Some(cached)) = (input.filter(|value| *value > 0), cached) {
            self.cache_pairs.add(cached, input);
        }
        let appended = main
            && self.prefix.as_ref().is_some_and(|p| {
                p["first_change"] == "append_only"
                    && p["prefix_scan_capped"] == false
                    && p["compared_prefix_items"]
                        .as_u64()
                        .is_some_and(|items| items > 0)
            });
        if main && let Some(prefix) = &self.prefix {
            self.prefix_stats.observe(prefix, input, cached);
        }
        let lane = if delegate {
            &mut self.delegate_lane
        } else {
            self.lane()
        };
        lane.responses += 1;
        lane.input.add(input);
        lane.cached.add(cached);
        lane.output.add(output);
        if let Some(cost) = cost {
            lane.estimated_usd += cost;
            lane.priced_responses += 1;
        }
        if let (Some(input), Some(cached)) = (input.filter(|value| *value > 0), cached) {
            lane.ratio.add(cached, input);
            if cached == 0 {
                lane.zero_reads += 1;
                lane.zero_reads_after_append += u64::from(appended);
            }
        }
        (cost, input.zip(output).and_then(|(i, o)| i.checked_add(o)))
    }

    pub fn slot_frame(&mut self, samples: &Value) -> Option<String> {
        let mut seen = BTreeSet::new();
        for sample in samples.as_array().into_iter().flatten().take(4) {
            let (Some(id), Some(label)) = (sample["id"].as_str(), sample["label"].as_str()) else {
                continue;
            };
            if id.is_empty()
                || id.len() > 24
                || !id
                    .bytes()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_')
                || label.trim().is_empty()
                || label.len() > 20
                || !label.bytes().all(|c| c.is_ascii_graphic() || c == b' ')
                || !seen.insert(id)
                || (self.slots.len() == 4 && !self.slots.contains_key(id))
            {
                continue;
            }
            let ratio = self.slots.entry(id.to_owned()).or_insert_with(|| Ratio {
                label: label.to_owned(),
                ..Ratio::default()
            });
            if let (Some(numerator), Some(denominator)) =
                (sample["numerator"].as_u64(), sample["denominator"].as_u64())
                && numerator <= denominator
                && denominator > 0
            {
                ratio.add(numerator, denominator);
            }
        }
        let reports: Vec<_> = self
            .slots
            .iter()
            .map(|(id, ratio)| {
                if id == "input_cache" {
                    return self.last_cache_slot();
                }
                json!({"label":ratio.label,"bps":ratio.basis_points(),"paired":ratio.paired,"responses":self.responses})
            })
            .collect();
        (!reports.is_empty()).then(|| format!(":slots:{}", json!(reports)))
    }

    pub fn summary(&self) -> Option<String> {
        let n = self.responses;
        (n > 0).then(|| {
            format!(
                "[task tokens | {n} provider responses: input {}; cached input {}; output {}]",
                self.input.display(n),
                self.cached.display(n),
                self.output.display(n)
            )
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routing_can_only_tighten_the_host_limits_and_quotes_include_cache_writes() -> Result<()> {
        let mut policy: ResourcePolicy = serde_json::from_value(json!({
            "max_requests":4,"max_estimated_usd":1.0,
            "rates":{"m":{"input":2,"cached":1,"output":3,"cache_write":4}}
        }))?;
        policy.constrain_fleet(2, 2_000_000)?;
        policy.constrain_fleet(3, 500_000)?;
        for (requests, micros) in [(1, 0), (0, 1), (1_000_001, 1), (1, u64::MAX)] {
            assert!(policy.constrain_fleet(requests, micros).is_err());
        }
        assert_eq!(policy.fleet_quote("m", 125_000, 0), Some(500_000));
        assert_eq!(policy.fleet_quote("m", 125_000, 1), None);
        assert_eq!(policy.fleet_quote("missing", 1, 1), None);

        let mut usage = TaskUsage::with_policy(&policy, "m")?;
        assert_eq!(usage.resources()["request_limit"], 2);
        assert_eq!(usage.resources()["price_limit_usd"], 0.5);
        let initial = usage.snapshot();
        assert!(usage.restrict(1, Some(f64::NAN)).is_err());
        usage.restrict(3, Some(1.0))?;
        assert_eq!(usage.snapshot(), initial);
        usage.restrict(1, Some(0.25))?;
        assert!(usage.limit_hint(5).unwrap().contains("$0.25"));
        assert!(usage.reference_cost_summary().is_none());
        usage.begin_request()?;
        usage.record(
            &json!({"prompt_tokens":125000,"cached_tokens":0,"completion_tokens":0}),
            "chat",
        );
        assert_eq!(usage.last_total_tokens(), Some(125_000));
        let cost = usage.reference_cost_summary().unwrap();
        assert!(cost.contains("$0.250000 (priced 1/1)"));
        let frame = usage.resource_frame();
        let live: Value = serde_json::from_str(frame.strip_prefix(":resources:").unwrap())?;
        assert_eq!(live["remaining_requests"], 0);
        assert_eq!(live["estimated_usd"], 0.25);
        assert!(usage.begin_request().is_err());
        assert_eq!(usage.resources(), live);
        Ok(())
    }

    #[test]
    fn overflow_in_provider_components_blocks_unpriced_continuation() -> Result<()> {
        let policy: ResourcePolicy = serde_json::from_value(json!({
            "max_requests":3,"max_estimated_usd":1.0,
            "rates":{"m":{"input":2,"cached":1,"output":3,"cache_write":4}}
        }))?;
        let mut usage = TaskUsage::with_policy(&policy, "m")?;
        let mut pressure = Pressure::default();
        usage.begin_request()?;
        let first = json!({"prompt_tokens":500000,"cached_tokens":100000,"completion_tokens":0});
        usage.record(&first, "chat");
        let priced = usage.resources();
        let note = usage.feedback(&Value::Null, 1, &mut pressure).unwrap();
        assert!(note.contains("limit $1.0000"));
        assert!(note.contains("est $0.9000"));

        usage.begin_request()?;
        let invalid =
            json!({"input_tokens":u64::MAX,"cache_read_input_tokens":1,"output_tokens":4});
        assert_eq!(usage.record_cost(&invalid, "anthropic"), None);
        assert_eq!(usage.last_provider_input(), None);
        let note = usage.feedback(&Value::Null, 2, &mut pressure).unwrap();
        assert!(note.contains("cache 20.0% partial"));
        assert!(!note.contains("est $"));
        assert!(usage.feedback(&Value::Null, 3, &mut pressure).is_none());
        let before = usage.snapshot();
        let totals = &before["resources"];
        assert_eq!(totals["requests"], 2);
        assert_eq!(totals["unpriced_requests"], 1);
        for key in [
            "estimated_usd",
            "estimated_usd_breakdown",
            "cache_read_discount_usd",
        ] {
            assert_eq!(totals[key], priced[key]);
        }
        assert!(usage.begin_summary().is_err());
        assert!(usage.begin_request().is_err());
        assert_eq!(usage.snapshot(), before);
        Ok(())
    }

    #[test]
    fn oversized_quotes_and_invalid_rates_do_not_create_a_billable_request() -> Result<()> {
        let mut policy: ResourcePolicy = serde_json::from_value(json!({
            "rates":{"m":{"input":2,"cached":0,"output":3,"cache_write":4}}
        }))?;
        assert_eq!(policy.fleet_quote("m", u64::MAX, 1), None);
        let mut usage = TaskUsage::with_policy(&policy, "m")?;
        assert!(usage.begin_refresh(4096, 0).is_err());
        policy.max_estimated_usd = Some(f64::INFINITY);
        assert!(usage.begin_summary_for(&policy, "m").is_err());
        policy.max_estimated_usd = None;
        policy.rates.get_mut("m").unwrap().cache_write = Some(f64::NAN);
        assert!(usage.begin_summary_for(&policy, "m").is_err());
        assert_eq!(usage.resources()["requests"], 0);
        for n in [u64::MAX, 1] {
            usage.begin_request()?;
            let full = json!({"prompt_tokens":n,"cached_tokens":n,"completion_tokens":0});
            assert_eq!(usage.record_cost(&full, "chat"), Some(0.0));
        }
        let report = usage.snapshot();
        assert_eq!(report["input"]["tokens"], "18446744073709551616");
        assert_eq!(report["cache_hit"]["basis_points"], 10000);
        assert_eq!(report["resources"]["priced_responses"], 2);
        Ok(())
    }

    #[test]
    fn hybrid_uses_discount_not_just_hit_rate() {
        let valuable = |price: f64, hits: u64| {
            let policy = json!({"rates":{"m":{"input":3,"output":15,"cached":price}}});
            let mut usage =
                TaskUsage::with_policy(&serde_json::from_value(policy).unwrap(), "m").unwrap();
            usage.begin_request().unwrap();
            usage.record(&json!({"input_tokens":100,"input_tokens_details":{"cached_tokens":hits},"output_tokens":4}),"responses");
            usage.valuable_prefix()
        };
        assert!(valuable(0.3, 90));
        assert!(!valuable(2.9, 90));
        assert!(!valuable(0.3, 10));
    }

    #[test]
    fn refresh_is_priced_separately_and_reserves_continuation() {
        let make = |n| {
            TaskUsage::with_policy(&serde_json::from_value(json!({"max_requests":n,"rates":{"m":{"input":3,"output":15,"cached":0.3,"cache_write":3.75}}})).unwrap(),"m").unwrap()
        };
        assert!(make(1).begin_refresh(4096, 0).is_err());
        let mut usage = make(3);
        assert!(usage.begin_refresh(4096, 9000).is_err());
        usage.begin_request().unwrap();
        usage.record(&json!({"input_tokens":8000,"output_tokens":5}), "anthropic");
        usage.begin_refresh(4096, 0).unwrap();
        assert!(usage.record_cost(&json!({"cache_read_input_tokens":4096,"input_tokens":0,"cache_creation_input_tokens":0,"output_tokens":0}),"anthropic").is_some());
        assert_eq!(usage.last_provider_input(), Some(8000));
        assert_eq!(usage.resources()["cache_refresh"]["requests"], 1);
        assert_eq!(usage.resources()["model"]["requests"], 1);
        assert!(usage.begin_refresh(4096, 0).is_err());
        usage.begin_request().unwrap();
    }

    #[test]
    fn pressure_is_edge_triggered_and_rearms_after_recovery() {
        let mut usage = TaskUsage::default();
        let mut previous = Pressure::default();
        for (used, show) in [
            (59, false),
            (60, true),
            (70, false),
            (71, false),
            (74, false),
            (75, true),
            (80, false),
            (85, true),
            (90, false),
            (95, true),
            (99, false),
            (60, false),
            (75, true),
        ] {
            assert_eq!(
                usage
                    .feedback(
                        &json!({"estimated_input_tokens":used,"capacity":100}),
                        used,
                        &mut previous
                    )
                    .is_some(),
                show
            );
        }
        usage.max_requests = Some(2);
        for left in [2, 1, 0] {
            usage.requests = 2 - left;
            let note = usage.feedback(&Value::Null, 3, &mut previous);
            assert_eq!(note.is_some(), left == 1);
        }
    }

    #[test]
    fn host_caps_only_tighten_and_count_summaries() {
        let policy = serde_json::from_value(json!({
            "max_requests": 3, "max_estimated_usd": 1.0,
            "rates": {"model":{"input":1,"cached":0,"output":2}}
        }))
        .unwrap();
        let mut usage = TaskUsage::with_policy(&policy, "model").unwrap();
        usage.restrict(48, Some(2.0)).unwrap();
        assert_eq!(usage.max_requests, Some(3));
        assert_eq!(usage.max_estimated_usd, Some(1.0));
        usage.restrict(1, Some(0.5)).unwrap();
        assert_eq!(usage.max_estimated_usd, Some(0.5));
        usage.begin_summary().unwrap();
        assert!(
            usage
                .begin_request()
                .unwrap_err()
                .to_string()
                .contains("request")
        );
        assert!(TaskUsage::default().restrict(1, Some(1.0)).is_err());
        assert!(usage.restrict(0, None).is_err());
        assert!(usage.restrict(2, Some(f64::NAN)).is_err());
    }

    #[test]
    fn early_pressure_uses_usable_capacity_and_remaining_requests() {
        let mut usage = TaskUsage::default();
        assert!(
            usage
                .feedback(
                    &json!({"estimated_input_tokens":59,"window":100}),
                    1,
                    &mut Pressure::default()
                )
                .is_none()
        );
        assert!(
            usage
                .feedback(
                    &json!({"estimated_input_tokens":60,"window":100,"capacity":75}),
                    1,
                    &mut Pressure::default()
                )
                .unwrap()
                .contains("80%")
        );
        usage.responses = 10;
        assert!(
            usage
                .feedback(
                    &json!({"estimated_input_tokens":10,"window":100}),
                    10,
                    &mut Pressure::default()
                )
                .is_none()
        );
        usage.max_requests = Some(2);
        usage.begin_request().unwrap();
        assert!(
            usage
                .feedback(&json!({}), 1, &mut Pressure::default())
                .unwrap()
                .contains("requests left: 1")
        );
    }

    #[test]
    fn fold_measurement_separates_local_estimates_and_reported_reads() {
        let mut run = crate::harness::Run::new();
        let mut usage = TaskUsage::default();
        let history = [
            json!({"role":"system","content":"rules"}),
            json!({"role":"user","content":"keep"}),
            json!({"role":"assistant","content":"visible".repeat(300)}),
            json!({"role":"user","content":[{"type":"image_url","image_url":{"url":"unpriced"}}]}),
        ];
        let fold = json!({"action":"fold_reply","index":2});
        let undo = json!({"action":"unfold_reply","index":2});
        let backup = run.projection_checkpoint();
        run.context_history(&history, &fold).unwrap();
        run.rollback(backup);
        run.measure_folds(&history, &mut usage);
        assert!(usage.resources()["fold_stats"].is_null());
        let report = |n| json!({"input_tokens":120,"input_tokens_details":{"cached_tokens":n},"output_tokens":4});
        usage.begin_request().unwrap();
        usage.record(&report(80), "responses");
        run.context_history(&history, &fold).unwrap();
        usage.begin_summary().unwrap();
        usage.record(&report(0), "responses");
        run.measure_folds(&history, &mut usage);
        usage.begin_request().unwrap();
        usage.observe_prefix(
            json!({"first_change":"history","prefix_scan_capped":false,"compared_prefix_items":2}),
        );
        usage.record(&report(20), "responses");
        run.context_history(&history, &undo).unwrap();
        run.measure_folds(&history, &mut usage);
        usage.begin_request().unwrap();
        usage.record(&json!({"input_tokens":120}), "responses");
        let stats = &usage.resources()["fold_stats"];
        assert_eq!(stats["changes"], 2);
        assert!(stats["estimated_reduced"].as_u64().unwrap() > 0);
        assert_eq!(stats["provider_input_pair"], json!([120, 120]));
        assert_eq!(stats["estimated_reduced"], stats["estimated_restored"]);
        assert_eq!(stats["paired_cache_reads"], 1);
        assert_eq!(stats["observed_read_decrease"], 60);
        assert_eq!(stats["changed_prefixes"], 1);
    }

    #[test]
    fn separates_summary_usage_and_provider_reported_images_from_wire_prefix() {
        let mut usage = TaskUsage::default();
        usage.begin_request().unwrap();
        usage.observe_prefix(json!({"compared_prefix_items":4,"input_items":6}));
        usage.record(&json!({"input_tokens":120,"input_tokens_details":{"cached_tokens":80,"image_tokens":20},"output_tokens":4}),"responses");
        usage.begin_summary().unwrap();
        usage.observe_prefix(json!({"compared_prefix_items":0,"input_items":2}));
        usage.record(&json!({"input_tokens":200,"input_tokens_details":{"cached_tokens":0},"output_tokens":30}),"responses");
        let report = usage.resources();
        assert_eq!(usage.last_provider_input(), Some(120));
        assert_eq!(report["model"]["cache_basis_points"], 6667);
        assert_eq!(report["summary"]["cache_basis_points"], 0);
        assert_eq!(report["summary"]["output"]["tokens"], 30);
        assert_eq!(report["prefix"]["compared_prefix_items"], 4);
        assert_eq!(report["reported_image_input"]["tokens"], 20);
        assert_eq!(report["reported_image_input"]["reported_responses"], 1);
    }
    use serde_json::json;

    #[test]
    fn limit_hint_announces_only_configured_backstops_without_remaining_values() {
        assert!(TaskUsage::default().limit_hint(usize::MAX).is_none());
        let policy = serde_json::from_value(json!({"max_requests":3})).unwrap();
        let mut usage = TaskUsage::with_policy(&policy, "test").unwrap();
        let hint = usage.limit_hint(8).unwrap();
        assert!(hint.contains("at most 8 agent steps"));
        assert!(hint.contains("at most 3 model requests"));
        usage.begin_request().unwrap();
        assert_eq!(usage.limit_hint(8), Some(hint));
    }

    #[test]
    fn task_usage_distinguishes_zero_missing_and_partial_counts() {
        let mut usage = TaskUsage::default();
        assert_eq!(usage.summary(), None);
        usage.record(
            &json!({"input_tokens":16,"input_tokens_details":{"cached_tokens":0},"output_tokens":4}),
            "responses",
        );
        usage.record(&json!({"input_tokens":18,"output_tokens":3}), "responses");
        usage.record(&Value::Null, "responses");
        assert_eq!(usage.resources()["model"]["paired_input"], 16);
        assert_eq!(usage.resources()["model"]["paired_cached"], 0);
        assert!(usage.resources()["cache_read_discount_usd"].is_null());
        assert_eq!(
            usage.summary().unwrap(),
            "[task tokens | 3 provider responses: input 34 (2/3 reported); cached input 0 (1/3 reported); output 7 (2/3 reported)]"
        );
        assert_eq!(
            usage.snapshot()["cache_hit"],
            json!({"basis_points":0,"paired_responses":1,"input_tokens":16,"cached_input_tokens":0})
        );
        let mut unknown = TaskUsage::default();
        unknown.record(&Value::Null, "responses");
        assert!(
            unknown
                .summary()
                .unwrap()
                .contains("cached input not reported")
        );
    }

    #[test]
    fn task_usage_normalizes_chat_completions_and_anthropic() {
        let mut usage = TaskUsage::default();
        usage.record(
            &json!({"prompt_tokens":50,"prompt_cache_hit_tokens":15,"completion_tokens":4}),
            "deepseek",
        );
        usage.record(
            &json!({"input_tokens":1,"cache_read_input_tokens":9,"cache_creation_input_tokens":2,"output_tokens":3}),
            "anthropic",
        );
        assert!(
            usage
                .summary()
                .unwrap()
                .ends_with("input 62; cached input 24; output 7]")
        );
        assert_eq!(
            usage.snapshot()["cache_hit"],
            json!({"basis_points":3871,"paired_responses":2,"input_tokens":62,"cached_input_tokens":24})
        );
    }

    #[test]
    fn prefix_totals_only_count_measured_sections() {
        let mut stats = PrefixStats::default();
        for sample in [
            json!({"section_json_bytes":{"system":100}}),
            json!({"body_bytes":100,"section_json_bytes":{"system":30,"private":50,"image":101}}),
            json!({"body_bytes":110,"section_json_bytes":{"system":30,"history":60}}),
        ] {
            stats.observe(&sample, None, None);
        }
        let report = stats.snapshot();
        assert_eq!(report["http_body_samples"], 2);
        assert_eq!(report["body_bytes"], 210);
        assert_eq!(
            report["section_json_bytes"],
            json!({"system":60,"history":60})
        );
        assert_eq!(stats.snapshot(), report);
        for (items, input, hit) in [(0, 100, 100), (1, 0, 0), (1, 100, 101)] {
            stats.observe(
                &json!({"compared_prefix_items":items,"prefix_scan_capped":false}),
                Some(input),
                Some(hit),
            );
        }
        assert_eq!(stats.snapshot()["paired"], 0);
        assert_eq!(stats.snapshot()["body_bytes"], 210);
    }

    #[test]
    fn prefix_stats_track_tool_and_image_changes_across_a_turn() {
        use i_context_budget::request_audit::Shape;
        let mut stats = PrefixStats::default();
        let mut previous = None;
        let mut record = |body: &Value| {
            let shape = Shape::from_body(body);
            stats.observe(&shape.compare(previous.as_ref()), Some(100), Some(80));
            previous = Some(shape);
        };
        let mut body = json!({"instructions":"initial","tools":[{"name":"read"}],
            "messages":[{"role":"user","content":"inspect"}]});
        record(&body);
        body["messages"].as_array_mut().unwrap().extend([
            json!({"role":"assistant","tool_calls":[{"id":"a","function":{"name":"read","arguments":"{}"}}]}),
            json!({"role":"tool","tool_call_id":"a","content":"result"}),
        ]);
        record(&body);
        body["messages"].as_array_mut().unwrap().push(
            json!({"role":"user","content":[{"type":"image_url","image_url":{"url":"first"}}]}),
        );
        record(&body);
        body["messages"][3]["content"][0]["image_url"]["url"] = json!("replacement");
        record(&body);
        body["messages"][2]["content"] = json!("folded");
        record(&body);
        body["tools"] = json!([{"name":"read"},{"name":"search"}]);
        record(&body);
        body["instructions"] = json!("changed");
        record(&body);
        assert_eq!(
            stats.snapshot(),
            json!({"http_body_samples":7,"stable":2,"paired":2,"basis_points":8000,
            "body_bytes":2022,"section_json_bytes":{"current_input":210,"history":715,
            "image":264,"system":63,"tool_output":318,"tool_schema":155},
            "history":1,"tools":1,"images":1,"system":1,"unknown":0})
        );
    }

    #[test]
    fn body_audit_coverage_counts_completed_primary_responses_only() {
        let mut usage = TaskUsage::default();
        usage.begin_request().unwrap();
        usage.observe_prefix(json!({"body_bytes":123,"compared_prefix_items":null}));
        usage.record(&Value::Null, "responses");
        usage.begin_request().unwrap();
        usage.record(&Value::Null, "responses");
        usage.begin_summary().unwrap();
        usage.record(&Value::Null, "responses");
        let resources = usage.resources();
        assert_eq!(resources["prefix_stats"]["http_body_samples"], 1);
        assert_eq!(resources["prefix_stats"]["body_bytes"], 123);
        assert_eq!(resources["model"]["responses"], 2);
        assert_eq!(resources["prefix_stats"]["stable"], 0);
        assert!(resources["prefix_stats"]["basis_points"].is_null());
        assert!(resources["prefix"].is_null());
    }

    #[test]
    fn cache_diagnostics_require_matched_response_and_uncapped_comparison() {
        let mut usage = TaskUsage::default();
        for (capped, cached) in [
            (false, Some(0)),
            (true, Some(0)),
            (false, None),
            (false, Some(5)),
        ] {
            usage.begin_request().unwrap();
            usage.observe_prefix(json!({"compared_prefix_items":1,"first_change":"append_only","prefix_scan_capped":capped}));
            usage.record(
                &json!({"input_tokens":10,"input_tokens_details":{"cached_tokens":cached}}),
                "responses",
            );
        }
        usage.begin_summary().unwrap();
        usage.record(
            &json!({"input_tokens":10,"input_tokens_details":{"cached_tokens":0}}),
            "responses",
        );
        let report = usage.resources();
        assert_eq!(report["model"]["cache_paired_responses"], 3);
        assert_eq!(report["model_input_span"], json!({"first":10,"last":10}));
        assert_eq!(report["model"]["cache_zero_reads"], 2);
        assert_eq!(report["model"]["cache_zero_after_append"], 1);
        assert_eq!(report["prefix_stats"]["stable"], 3);
        assert_eq!(report["prefix_stats"]["unknown"], 1);
        assert_eq!(report["prefix_stats"]["paired"], 2);
        assert_eq!(report["prefix_stats"]["basis_points"], 2500);
        assert_eq!(report["summary"]["cache_zero_after_append"], 0);
        usage.begin_request().unwrap();
        assert!(usage.resources()["prefix"].is_null());
    }

    #[test]
    fn summary_pricing_uses_its_own_model_without_changing_main_rates() {
        let policy = serde_json::from_value(json!({"rates":{
            "main":{"input":10,"cached":1,"output":20},
            "summary":{"input":1,"cached":0.1,"output":2}
        }}))
        .unwrap();
        let mut usage = TaskUsage::with_policy(&policy, "main").unwrap();
        let counts = json!({"input_tokens":100000,"input_tokens_details":{"cached_tokens":0},"output_tokens":0});
        usage.begin_summary_for(&policy, "summary").unwrap();
        assert_eq!(usage.record_cost(&counts, "responses"), Some(0.1));
        assert!(!usage.valuable_prefix());
        usage.begin_request().unwrap();
        assert_eq!(usage.record_cost(&counts, "responses"), Some(1.0));
        usage.restrict(4, Some(3.0)).unwrap();
        assert!(usage.begin_summary_for(&policy, "missing").is_err());
        assert_eq!(usage.requests, 2);
    }

    #[test]
    fn contradictory_or_unpriced_write_usage_never_invents_cost() {
        let policy = serde_json::from_value(
            json!({"rates":{"test":{"input":2.0,"cached":0.1,"output":10.0}}}),
        )
        .unwrap();
        let mut usage = TaskUsage::with_policy(&policy, "test").unwrap();
        usage.begin_request().unwrap();
        usage.record(&json!({"prompt_tokens":100,"completion_tokens":1,"prompt_cache_hit_tokens":50,"prompt_cache_miss_tokens":51}),"deepseek");
        assert!(usage.snapshot()["cache_hit"]["basis_points"].is_null());
        usage.begin_request().unwrap();
        usage.record(&json!({"input_tokens":100,"input_tokens_details":{"cached_tokens":30,"cache_write_tokens":20},"output_tokens":1}),"responses");
        assert_eq!(usage.resources()["unpriced_requests"], 2);
        assert_eq!(usage.resources()["model"]["cache_basis_points"], 3000);
    }

    #[test]
    fn last_main_cache_is_not_the_turn_average_or_summary() {
        let mut usage = TaskUsage::default();
        let report = |u: &mut TaskUsage| {
            let frame = u
                .slot_frame(
                    &json!([{"id":"input_cache","label":"Cache","numerator":1,"denominator":1}]),
                )
                .unwrap();
            assert_eq!(frame, u.cache_frame().unwrap());
            serde_json::from_str::<Value>(frame.strip_prefix(":slots:").unwrap()).unwrap()[0]["bps"]
                .clone()
        };
        usage.record(
            &json!({"prompt_tokens":9900,"prompt_tokens_details":{"cached_tokens":9900}}),
            "chat",
        );
        assert_eq!(report(&mut usage), 10000);
        usage.record(
            &json!({"prompt_tokens":100,"prompt_tokens_details":{"cached_tokens":0}}),
            "chat",
        );
        assert_eq!(usage.snapshot()["cache_hit"]["basis_points"], 9900);
        assert_eq!(report(&mut usage), 0);
        usage.summary_request = true;
        usage.record(
            &json!({"prompt_tokens":100,"prompt_tokens_details":{"cached_tokens":84}}),
            "chat",
        );
        assert_eq!(report(&mut usage), 0);
        usage.summary_request = false;
        usage.record(&json!({"prompt_tokens":100}), "chat");
        assert!(report(&mut usage).is_null());
        usage.record(&json!({"input_tokens":10,"cache_read_input_tokens":80,"cache_creation_input_tokens":10}), "anthropic");
        assert_eq!(report(&mut usage), 8000);
    }

    #[test]
    fn invalid_or_duplicate_metric_samples_cannot_replace_slots_or_affect_billing() {
        let mut usage = TaskUsage::default();
        let before = usage.snapshot();
        let sample =
            |id: &str, label: &str| json!({"id":id,"label":label,"numerator":1,"denominator":2});
        for invalid in [
            Value::Null,
            sample("", "Empty"),
            sample(&"a".repeat(25), "Long"),
            sample("A", "Case"),
            sample("ok", " "),
            sample("ok", &"x".repeat(21)),
            sample("ok", "embedded\nnewline"),
        ] {
            assert!(usage.slot_frame(&json!([invalid])).is_none());
        }
        let samples = ["a", "a", "b1", "c_d"].map(|id| sample(id, id));
        usage.slot_frame(&json!(samples)).unwrap();
        assert_eq!(usage.slots["a"].paired, 1);
        let last = usage.slot_frame(&json!([sample("d", "D")])).unwrap();
        assert_eq!(usage.slots.len(), 4);
        let ignored = json!([sample("fifth","Extra"),{"id":"a","label":"Other","numerator":0,"denominator":0}]);
        assert_eq!(usage.slot_frame(&ignored).unwrap(), last);
        assert_eq!(usage.snapshot(), before);
    }

    #[test]
    fn metric_slots_use_weighted_rates_and_distinguish_missing_from_zero() {
        let mut usage = TaskUsage::default();
        assert!(usage.slot_frame(&Value::Null).is_none());
        for (n, d, bps, paired, responses) in [
            (None, 10, None, 0, 1),
            (Some(0), 100, Some(0), 1, 2),
            (Some(200), 300, Some(5000), 2, 3),
            (Some(22), 20, Some(5000), 2, 4),
        ] {
            usage.record(&Value::Null, "responses");
            let frame = usage
                .slot_frame(
                    &json!([{"id":"sample_metric","label":"Metric","numerator":n,"denominator":d}]),
                )
                .unwrap();
            let report: Value =
                serde_json::from_str(frame.strip_prefix(":slots:").unwrap()).unwrap();
            assert_eq!(
                report,
                json!([{"label":"Metric","bps":bps,"paired":paired,"responses":responses}])
            );
        }
    }
    #[test]
    fn partial_section_prices_are_not_a_free_summary() {
        let mut usage = TaskUsage::default();
        let start = usage.summary_meter();
        assert_eq!(usage.summary_cost_since(start, true), Some(0.));
        assert_eq!(usage.summary_cost_since(start, false), None);
        usage.summary_lane.requests = 2;
        usage.summary_lane.priced_responses = 1;
        usage.summary_lane.estimated_usd = 0.25;
        assert_eq!(usage.summary_cost_since(start, true), None);
        let next = usage.summary_meter();
        usage.summary_lane.requests += 1;
        usage.summary_lane.priced_responses += 1;
        usage.summary_lane.estimated_usd += 0.125;
        assert_eq!(usage.summary_cost_since(next, false), Some(0.125));
        assert_eq!(usage.summary_cost_since(start, false), None);
    }

    #[test]
    fn limits_stop_new_requests_and_reference_cost_is_cache_weighted() {
        let policy: ResourcePolicy = serde_json::from_value(json!({"max_requests":1,"rates":{
            "fixture":{"input":2.0,"cached":0.1,"output":10.0}
        }}))
        .unwrap();
        let mut usage = TaskUsage::with_policy(&policy, "fixture").unwrap();
        assert_eq!(usage.uncached_input_usd(1000), Some(0.002));
        assert_eq!(usage.cached_input_usd(1000), Some(0.0001));
        assert_eq!(
            TaskUsage::with_policy(&policy, "unknown")
                .unwrap()
                .cached_input_usd(1000),
            None
        );
        usage.begin_request().unwrap();
        usage.record(
            &json!({"input_tokens":1000,"input_tokens_details":{"cached_tokens":400},"output_tokens":25}),
            "responses",
        );
        let meter = usage.resources();
        assert_eq!(meter["remaining_requests"], 0);
        assert_eq!(
            meter["cache_read_discount_usd"],
            usage.snapshot()["cache_read_discount_usd"]
        );
        assert_eq!(meter["unpriced_requests"], 0);
        assert!((meter["estimated_usd"].as_f64().unwrap() - 0.00149).abs() < 1e-12);
        assert!(
            (usage.snapshot()["cache_read_discount_usd"]
                .as_f64()
                .unwrap()
                - 0.00076)
                .abs()
                < 1e-12
        );
        let costs = &meter["estimated_usd_breakdown"];
        for (key, expected) in [
            ("uncached_input", 0.0012),
            ("cached_input", 0.00004),
            ("output", 0.00025),
            ("cache_write", 0.),
        ] {
            assert!((costs[key].as_f64().unwrap() - expected).abs() < 1e-12);
        }
        assert!(usage.begin_request().is_err());
        let policy: ResourcePolicy = serde_json::from_value(json!({"max_estimated_usd":1.0,
            "rates":{"fixture":{"input":2.0,"cached":0.1,"output":10.0}}}))
        .unwrap();
        let mut usage = TaskUsage::with_policy(&policy, "fixture").unwrap();
        usage.begin_request().unwrap();
        usage.record(
            &json!({"input_tokens":1000,"output_tokens":10}),
            "responses",
        );
        assert!(usage.resources()["estimated_usd"].is_null());
        assert!(usage.resources()["estimated_usd_breakdown"].is_null());
        assert_eq!(usage.resources()["unpriced_requests"], 1);
        assert!(
            usage
                .begin_request()
                .unwrap_err()
                .to_string()
                .contains("incomplete")
        );
        assert!(TaskUsage::with_policy(&policy, "different-model").is_err());
    }
}
