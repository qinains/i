use serde::Serialize;
use serde_json::Value;
use std::collections::{BTreeMap, VecDeque};
use std::{
    fs::File,
    io::{self, Write},
    path::{Path, PathBuf},
};

struct Recorder {
    file: File,
    path: PathBuf,
    remaining: usize,
}

impl Recorder {
    fn append(&mut self, row: &Value) -> io::Result<()> {
        let mut line = serde_json::to_vec(row)?;
        line.push(b'\n');
        self.remaining = self
            .remaining
            .checked_sub(line.len())
            .ok_or_else(|| io::Error::other("512 MiB recording limit reached"))?;
        self.file.write_all(&line)
    }
}

#[derive(Default, Serialize)]
struct Model {
    runs: u64,
    ok: u64,
    checked: u64,
    passed: u64,
    requests: u64,
    missing_requests: bool,
    cost: f64,
    unknown: u64,
    input: u64,
    cached: u64,
    paired: u64,
    responses: u64,
    coverage_runs: u64,
    ms: f64,
    timed: u64,
}

#[derive(Default, Serialize)]
pub(crate) struct Totals {
    models: BTreeMap<String, Model>,
    errors: BTreeMap<String, u64>,
}

// Bound key cardinality independently of the raw sample ring.
fn bucket<'a, T: Default>(map: &'a mut BTreeMap<String, T>, name: &str) -> &'a mut T {
    let key = if name.len() > 128 || (map.len() >= 32 && !map.contains_key(name)) {
        "(other)"
    } else {
        name
    };
    map.entry(key.to_owned()).or_default()
}

#[derive(Default)]
pub(crate) struct Capture {
    recorder: Option<Recorder>,
    pub(super) recording_error: Option<String>,
    pub(crate) debug: bool,
    pub(super) bodies: BTreeMap<u64, String>,
    // Process-wide sequence of the first sample, even after ring eviction.
    pub(crate) origin: Option<u64>,
    pub(crate) rows: VecDeque<Value>,
    // A busy tool loop can evict 48 ordinary samples between two edits.
    pub(super) folds: VecDeque<Value>,
    pub(crate) totals: Totals,
}

impl Capture {
    pub(crate) fn record(&mut self, directory: &Path) -> io::Result<PathBuf> {
        if let Some(active) = &self.recorder {
            return Ok(active.path.clone());
        }
        std::fs::create_dir_all(directory)?;
        let (file, path) = tempfile::Builder::new()
            .prefix("trace-")
            .suffix(".jsonl")
            .tempfile_in(directory)?
            .keep()?;
        self.recording_error = None;
        self.recorder = Some(Recorder {
            file,
            path: path.clone(),
            remaining: 512 * 1024 * 1024,
        });
        Ok(path)
    }

    pub(super) fn recording(&self) -> bool {
        self.recorder.is_some()
    }

    pub(crate) fn push(&mut self, mut row: Value) {
        if self.debug
            && let Some(recorder) = &mut self.recorder
            && let Err(error) = recorder.append(&row)
        {
            self.recording_error = Some(error.to_string());
            self.recorder = None;
        }
        if let Some(Value::String(raw)) = row.as_object_mut().and_then(|o| o.remove("raw_body"))
            && self.debug
            && let Some(sequence) = row["sequence"].as_u64()
        {
            row["raw_bytes"] = Value::from(raw.len());
            self.bodies.insert(sequence, raw);
            while self.bodies.values().map(String::len).sum::<usize>() > 64 * 1024 * 1024 {
                self.bodies.pop_first();
            }
        }
        if self.origin.is_none() {
            self.origin = row["sequence"].as_u64();
        }
        if self.debug && row["stage"] == "debug.fold" && row["body"].is_object() {
            // Keep the full comparison in one place. The normal timeline and
            // filters only need a compact summary; recording above stays intact.
            let trace = row["body"].take();
            row["body"] = serde_json::json!({
                "event": trace["event"], "retained": trace["retained"], "tail": trace["tail"],
                "before": trace["before"]["total"], "after": trace["after"]["total"]
            });
            if self.folds.len() == 12 {
                self.folds.pop_front();
            }
            let mut item = trace;
            item["sequence"] = row["sequence"].clone();
            self.folds.push_back(item);
        }
        let body = &row["body"];
        match row["stage"].as_str() {
            Some("metrics.turn") => {
                let m = bucket(
                    &mut self.totals.models,
                    body["model"].as_str().unwrap_or("?"),
                );
                m.runs += 1;
                m.ok += u64::from(body["failed"] == false);
                if let Some(passed) = body["verified"].as_bool() {
                    m.checked += 1;
                    m.passed += u64::from(passed);
                }
                let requests = body["requests"].as_u64();
                m.missing_requests |= requests.is_none();
                let requests = requests.unwrap_or_default();
                m.requests = m.requests.saturating_add(requests);
                let cost = body["reference_usd"].as_f64().filter(|v| *v >= 0.0);
                m.cost += cost.unwrap_or_default();
                let unpriced = if cost.is_none() {
                    requests
                } else {
                    body["unpriced"].as_u64().unwrap_or_default().min(requests)
                };
                m.unknown = m.unknown.saturating_add(unpriced);
                if let Some(ms) = body["elapsed_ms"].as_f64().filter(|v| *v >= 0.0) {
                    m.ms += ms;
                    m.timed += 1;
                }
                let cache = &body["cache"];
                if let (Some(input), Some(cached)) = (
                    cache["input_tokens"].as_u64(),
                    cache["cached_input_tokens"].as_u64(),
                ) && cached <= input
                {
                    let coverage = body["responses"]
                        .as_u64()
                        .zip(cache["paired_responses"].as_u64())
                        .filter(|&(responses, paired)| {
                            paired <= responses && (paired > 0) == (input > 0)
                        });
                    if let Some((responses, paired)) = coverage {
                        m.coverage_runs += 1;
                        m.responses = m.responses.saturating_add(responses);
                        m.paired = m.paired.saturating_add(paired);
                    }
                    // Older captures have token pairs but no response counts.
                    if coverage.is_some() || cache.get("paired_responses").is_none() {
                        m.input = m.input.saturating_add(input);
                        m.cached = m.cached.saturating_add(cached);
                    }
                }
            }
            Some(stage) if stage.starts_with("tool.") && body["invalid_arguments"] == true => {
                *bucket(
                    &mut self.totals.errors,
                    body["name"].as_str().unwrap_or("?"),
                ) += 1;
            }
            _ => {}
        }
        if self.rows.len() >= 48
            && let Some(old) = self.rows.pop_front()
            && let Some(seq) = old["sequence"].as_u64()
        {
            self.bodies.remove(&seq);
        }
        self.rows.push_back(row);
    }
}

#[test]
fn recording_appends_raw_events_beyond_the_live_window() {
    let dir = tempfile::tempdir().unwrap();
    let mut capture = Capture {
        debug: true,
        ..Default::default()
    };
    let path = capture.record(dir.path()).unwrap();
    for sequence in 1..=55 {
        capture.push(serde_json::json!({"sequence":sequence,"raw_body":"data: test\n\n"}));
    }
    let data = std::fs::read_to_string(path).unwrap();
    assert_eq!(data.lines().count(), 55);
    assert_eq!(
        serde_json::from_str::<Value>(data.lines().next().unwrap()).unwrap()["raw_body"],
        "data: test\n\n"
    );
    assert_eq!(capture.rows.len(), 48);
    assert!(capture.rows[0].get("raw_body").is_none());
    capture.recorder.as_mut().unwrap().remaining = 0;
    capture.push(serde_json::json!({"sequence":56}));
    assert!(capture.recording_error.is_some() && !capture.recording());
    assert_eq!(capture.rows.back().unwrap()["sequence"], 56);
}

#[test]
fn partial_samples_do_not_invent_success_cost_or_cache_hits() {
    use serde_json::json;
    let mut capture = Capture::default();
    for body in [
        json!({"requests":1,"cache":{"input_tokens":100}}),
        json!({"requests":1,"reference_usd":null,"cache":{"input_tokens":10,"cached_input_tokens":11}}),
        json!({"requests":1,"reference_usd":-1,"elapsed_ms":-1,"cache":{"cached_input_tokens":9}}),
        json!({"requests":1,"responses":1,"cache":{"paired_responses":0,"input_tokens":10,"cached_input_tokens":10}}),
        json!({"requests":1,"responses":1,"cache":{"paired_responses":2,"input_tokens":10,"cached_input_tokens":10}}),
    ] {
        capture.push(json!({"stage":"metrics.turn","body":body}));
    }
    let totals = json!(capture.totals);
    let m = &totals["models"]["?"];
    assert_eq!(m["runs"], 5);
    assert_eq!(m["unknown"], 5);
    assert_eq!(m["coverage_runs"], 0);
    assert_eq!(m["missing_requests"], false);
    capture.push(json!({"stage":"metrics.turn","body":{"reference_usd":0.0}}));
    assert!(capture.totals.models["?"].missing_requests);
    for field in ["ok", "input", "cached", "timed"] {
        assert_eq!(m[field], 0);
    }
}

#[test]
fn counters_survive_eviction_without_retaining_bodies() {
    use serde_json::json;
    let mut capture = Capture::default();
    for i in 0..100 {
        capture.push(
            json!({"stage":"metrics.turn","body":{"model":"demo","requests":2,
            "failed":i%2==0,"reference_usd":0.25,"elapsed_ms":50,"private":"not retained",
            "verified":if i%2==0 {None} else {Some(i%4==1)},
            "responses":2,"cache":{"paired_responses":1,"input_tokens":10,"cached_input_tokens":3}}}),
        );
        capture.push(json!({"stage":"tool.result","body":{"invalid_arguments":true,"name":format!("tool-{i}")}}));
    }
    assert_eq!(capture.rows.len(), 48);
    let totals = json!(capture.totals);
    let m = &totals["models"]["demo"];
    assert_eq!(m["requests"], 200);
    assert_eq!(m["ok"], 50);
    assert_eq!(m["checked"], 50);
    assert_eq!(m["passed"], 25);
    assert_eq!(m["paired"], 100);
    assert_eq!(m["responses"], 200);
    assert_eq!(m["coverage_runs"], 100);
    assert_eq!(m["cost"], 25.0);
    assert_eq!(m["cached"], 300);
    assert_eq!(totals["errors"].as_object().unwrap().len(), 33);
    assert!(!totals.to_string().contains("not retained"));
}
