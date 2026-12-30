use i_context_budget::request_audit::Shape;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashSet, hash_map::DefaultHasher},
    hash::{Hash, Hasher},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

#[derive(Clone, Default)]
pub struct Meter(Option<Arc<Mutex<State>>>);

struct State {
    started: Instant,
    last: Instant,
    stack: Vec<(u64, &'static str)>,
    next: u64,
    elapsed: BTreeMap<&'static str, Duration>,
    signatures: HashSet<u64>,
    repeat_reads: u64,
    tool_calls: u64,
    skipped_signatures: u64,
    captured: usize,
    rendered: usize,
    largest: Option<(String, usize)>,
    folded_batches: usize,
    folded_replies: usize,
    folded_inputs: usize,
    request_count: usize,
    request_bytes: BTreeMap<&'static str, usize>,
    request_samples: Vec<BTreeMap<&'static str, usize>>,
    wire_samples: Vec<Value>,
    last_shape: Option<(&'static str, Shape)>,
}

pub struct Span {
    meter: Meter,
    id: u64,
}

impl State {
    fn tick(&mut self) -> Instant {
        let now = Instant::now();
        let section = self.stack.last().map_or("other", |(_, kind)| *kind);
        *self.elapsed.entry(section).or_default() += now.duration_since(self.last);
        self.last = now;
        now
    }
}

impl Meter {
    pub fn enabled() -> Self {
        let now = Instant::now();
        Self(Some(Arc::new(Mutex::new(State {
            started: now,
            last: now,
            stack: Vec::new(),
            next: 0,
            elapsed: BTreeMap::new(),
            signatures: HashSet::new(),
            repeat_reads: 0,
            tool_calls: 0,
            skipped_signatures: 0,
            captured: 0,
            rendered: 0,
            largest: None,
            folded_batches: 0,
            folded_replies: 0,
            folded_inputs: 0,
            request_count: 0,
            request_bytes: BTreeMap::new(),
            request_samples: Vec::new(),
            wire_samples: Vec::new(),
            last_shape: None,
        }))))
    }

    pub fn reset_clock(&self) {
        if let Some(state) = &self.0 {
            let mut state = state.lock().unwrap();
            let now = Instant::now();
            state.started = now;
            state.last = now;
            state.elapsed.clear();
        }
    }

    pub fn span(&self, section: &'static str) -> Span {
        let id = if let Some(state) = &self.0 {
            let mut state = state.lock().unwrap();
            state.tick();
            state.next += 1;
            let id = state.next;
            state.stack.push((id, section));
            id
        } else {
            0
        };
        Span {
            meter: self.clone(),
            id,
        }
    }

    pub fn tool_input(&self, name: &str, args: &Value) {
        let Some(state) = &self.0 else { return };
        let mut state = state.lock().unwrap();
        state.tool_calls += 1;
        if !matches!(
            name,
            "read" | "search" | "list" | "glob" | "read_tool_output" | "context_history"
        ) {
            return;
        }
        let mut hasher = DefaultHasher::new();
        name.hash(&mut hasher);
        args.to_string().hash(&mut hasher);
        let signature = hasher.finish();
        if state.signatures.contains(&signature) {
            state.repeat_reads += 1;
        } else if state.signatures.len() < 512 {
            state.signatures.insert(signature);
        } else {
            state.skipped_signatures += 1;
        }
    }

    pub fn tool_output(&self, name: &str, captured: usize, rendered: usize) {
        let Some(state) = &self.0 else { return };
        let mut state = state.lock().unwrap();
        state.captured = state.captured.saturating_add(captured);
        state.rendered = state.rendered.saturating_add(rendered);
        if state
            .largest
            .as_ref()
            .is_none_or(|(_, size)| captured > *size)
        {
            state.largest = Some((
                name.chars().filter(|c| !c.is_control()).take(64).collect(),
                captured,
            ));
        }
    }

    pub fn snapshot(&self) -> Value {
        let Some(state) = &self.0 else {
            return Value::Null;
        };
        let mut state = state.lock().unwrap();
        let now = state.tick();
        let exclusive: BTreeMap<_, _> = state
            .elapsed
            .iter()
            .map(|(k, v)| (*k, v.as_secs_f64() * 1000.0))
            .collect();
        let estimated: BTreeMap<_, _> = state
            .request_bytes
            .iter()
            .map(|(kind, bytes)| (*kind, bytes.div_ceil(4)))
            .collect();
        json!({"elapsed_ms":now.duration_since(state.started).as_secs_f64()*1000.0,"exclusive_ms":exclusive,
            "folding":{"tool_batches":state.folded_batches,"older_replies":state.folded_replies},
            "older_inputs_folded":state.folded_inputs,
            "request_composition":{"requests":state.request_count,"basis":"projected messages before provider transformation; UTF-8 bytes / 4; excludes tools schemas, protocol framing and image tokens",
                "text_bytes":state.request_bytes,"estimated_text_tokens":estimated,"first_32_requests_text_bytes":state.request_samples,
                "http_body_samples":state.wire_samples.iter().filter(|row|row["stage"]!="host_before_plugin").collect::<Vec<_>>(),
                "host_projection_samples":state.wire_samples.iter().filter(|row|row["stage"]=="host_before_plugin").collect::<Vec<_>>()},
            "tool":{"calls":state.tool_calls,"captured_text_bytes":state.captured,"rendered_text_bytes":state.rendered,
            "largest_captured":state.largest.as_ref().map(|(name,bytes)| json!({"name":name,"bytes":bytes})),
            "repeated_read_patterns":state.repeat_reads,"untracked_read_patterns":state.skipped_signatures}})
    }

    pub fn audits_requests(&self) -> bool {
        self.0.is_some()
    }

    pub fn wire_request(&self, stage: &'static str, shape: Shape, summary: bool) {
        let Some(state) = &self.0 else { return };
        let mut state = state.lock().unwrap();
        if state.wire_samples.len() >= 32 {
            return;
        }
        let data = shape.compare(
            state
                .last_shape
                .as_ref()
                .filter(|(source, _)| !summary && *source == stage)
                .map(|(_, previous)| previous),
        );
        let number = state.request_count;
        state
            .wire_samples
            .push(json!({"request":number,"stage":stage,"kind":if summary{"summary"}else{"model"},"data":data}));
        if !summary {
            state.last_shape = Some((stage, shape));
        }
    }

    pub fn folded(&self, batches: usize, replies: usize) {
        if let Some(state) = &self.0 {
            let mut state = state.lock().unwrap();
            state.folded_batches = state.folded_batches.saturating_add(batches);
            state.folded_replies = state.folded_replies.saturating_add(replies);
        }
    }

    pub fn folded_inputs(&self, count: usize) {
        if let Some(state) = &self.0 {
            let mut state = state.lock().unwrap();
            state.folded_inputs = state.folded_inputs.saturating_add(count);
        }
    }

    pub fn model_input(&self, history: &[Value]) {
        let Some(state) = &self.0 else { return };
        let mut state = state.lock().unwrap();
        state.request_count += 1;
        let latest = history
            .iter()
            .rposition(i_context_budget::request_audit::is_current_input);
        let mut breakdown = BTreeMap::<_, usize>::new();
        for kind in ["system", "current_input", "history", "tool_output"] {
            breakdown.insert(kind, 0);
        }
        for (index, message) in history.iter().enumerate() {
            let kind = match message["role"].as_str() {
                Some("system" | "developer") => "system",
                Some("tool") => "tool_output",
                Some("user") if Some(index) == latest => "current_input",
                _ => "history",
            };
            let text = &message["content"];
            let bytes = text.as_str().map(str::len).unwrap_or_else(|| {
                text.as_array()
                    .into_iter()
                    .flatten()
                    .filter(|part| {
                        matches!(
                            part["type"].as_str(),
                            Some("text" | "input_text" | "output_text")
                        )
                    })
                    .filter_map(|part| part["text"].as_str())
                    .map(str::len)
                    .sum()
            });
            let calls: usize = message["tool_calls"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|call| call["function"]["arguments"].as_str())
                .map(str::len)
                .sum();
            let total = breakdown.entry(kind).or_default();
            *total = total.saturating_add(bytes).saturating_add(calls);
        }
        for (&kind, &bytes) in &breakdown {
            let total = state.request_bytes.entry(kind).or_default();
            *total = total.saturating_add(bytes);
        }
        if state.request_samples.len() < 32 {
            state.request_samples.push(breakdown);
        }
    }
}

impl Drop for Span {
    fn drop(&mut self) {
        if let Some(state) = &self.meter.0 {
            let mut state = state.lock().unwrap();
            state.tick();
            if let Some(index) = state.stack.iter().rposition(|(id, _)| *id == self.id) {
                state.stack.remove(index);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn samples_are_bounded_but_totals_include_unsampled_work() {
        let meter = Meter::enabled();
        let history = [
            json!({"role":"developer","content":"a"}),
            json!({"role":"user","content":"old"}),
            json!({"role":"assistant","tool_calls":[{"function":{"arguments":"{}"}}]}),
            json!({"role":"tool","content":"done"}),
            json!({"role":"user","content":[{"type":"input_text","text":"go"},
                {"type":"image_url","image_url":{"url":"PRIVATE_IMAGE"}}]}),
        ];
        let body = json!({"messages": history});
        for i in 0..33 {
            meter.model_input(&history);
            meter.wire_request("http", Shape::from_body(&body), i == 1);
        }
        let report = meter.snapshot();
        let samples = &report["request_composition"];
        assert_eq!(samples["requests"], 33);
        assert_eq!(
            samples["first_32_requests_text_bytes"]
                .as_array()
                .unwrap()
                .len(),
            32
        );
        assert_eq!(
            samples["text_bytes"],
            json!({"system":33,"history":165,"tool_output":132,"current_input":66})
        );
        let wire = samples["http_body_samples"].as_array().unwrap();
        assert_eq!(wire.len(), 32);
        assert_eq!(wire[1]["kind"], "summary");
        assert!(wire[1]["data"]["compared_prefix_items"].is_null());
        assert_eq!(wire[2]["data"]["compared_prefix_items"], history.len());
        assert!(!report.to_string().contains("PRIVATE_IMAGE"));
    }

    #[test]
    fn disabled_meter_stays_inert_and_reset_only_clears_timing() {
        let off = Meter::default();
        assert!(!off.audits_requests());
        drop(off.span("disabled"));
        off.tool_input("read", &json!({}));
        off.tool_output("read", 1, 1);
        off.model_input(&[]);
        off.wire_request("http", Shape::from_body(&json!({})), false);
        assert_eq!(off.snapshot(), Value::Null);

        let meter = Meter::enabled();
        assert!(meter.audits_requests());
        drop(meter.span("setup"));
        meter.folded(2, 3);
        meter.folded_inputs(4);
        for id in 0..513 {
            meter.tool_input("read", &json!({"id":id}));
        }
        meter.tool_input("read", &json!({"id":0}));
        meter.tool_input("edit", &json!({"id":0}));
        meter.tool_output("read", 5, 2);
        meter.tool_output("edit", 4, 3);
        meter.reset_clock();
        let report = meter.snapshot();
        assert!(report["exclusive_ms"].get("setup").is_none());
        assert_eq!(
            report["folding"],
            json!({"tool_batches":2,"older_replies":3})
        );
        assert_eq!(report["older_inputs_folded"], 4);
        assert_eq!(
            report["tool"],
            json!({"calls":515,"captured_text_bytes":9,
            "rendered_text_bytes":5,"largest_captured":{"name":"read","bytes":5},
            "repeated_read_patterns":1,"untracked_read_patterns":1})
        );
    }

    #[test]
    fn host_diagnostics_are_not_wire_evidence() {
        let meter = Meter::enabled();
        let body = json!({"messages":[{"role":"user","content":"PRIVATE_TEXT"}]});
        for _ in 0..2 {
            meter.wire_request("host_before_plugin", Shape::from_body(&body), false);
        }
        let report = meter.snapshot();
        let samples = &report["request_composition"];
        assert_eq!(samples["http_body_samples"], json!([]));
        assert_eq!(
            samples["host_projection_samples"][1]["data"]["compared_prefix_items"],
            1
        );
        assert!(!report.to_string().contains("PRIVATE_TEXT"));
    }

    #[test]
    fn timings_are_exclusive_and_arguments_are_not_exported() {
        let meter = Meter::enabled();
        let tool = meter.span("tool");
        let approval = meter.span("approval_wait");
        meter.tool_input("read", &json!({"path":"PRIVATE_PATH","start_line":1}));
        meter.tool_input("read", &json!({"start_line":1,"path":"PRIVATE_PATH"}));
        meter.tool_output("read", 4200, 900);
        drop(approval);
        drop(tool);
        let report = meter.snapshot();
        assert_eq!(report["tool"]["repeated_read_patterns"], 1);
        assert_eq!(report["tool"]["largest_captured"]["bytes"], 4200);
        assert!(!report.to_string().contains("PRIVATE_PATH"));
        let total: f64 = report["exclusive_ms"]
            .as_object()
            .unwrap()
            .values()
            .map(|v| v.as_f64().unwrap())
            .sum();
        assert!((total - report["elapsed_ms"].as_f64().unwrap()).abs() < 0.001);
    }
}
