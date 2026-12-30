use anyhow::{Context, Result, ensure};
use i_context_budget::{Limits, PressureThresholds, SAFETY_RATIO, TOOL_RATIO};
use serde::{
    Serialize, Serializer,
    ser::{SerializeMap, SerializeSeq},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

// Hash inline images as their journal references. This keeps resumed and
// outgoing prefixes identical without loading blobs or copying base64 data.
struct Content<'a>(&'a [Value]);
impl Serialize for Content<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut seq = serializer.serialize_seq(Some(self.0.len()))?;
        for part in self.0 {
            if part["type"] == "image_url"
                && let Some(url) = part["image_url"]["url"].as_str()
                && url.starts_with("data:image/")
            {
                let mut canonical = json!({});
                for (key, value) in part.as_object().unwrap() {
                    if key == "image_url" {
                        for (field, option) in value.as_object().unwrap() {
                            canonical[key][field] = if field == "url" {
                                json!({"_i_image_blob":i_protocol::image_blob_id(url)})
                            } else {
                                option.clone()
                            };
                        }
                    } else {
                        canonical[key] = value.clone();
                    }
                }
                seq.serialize_element(&canonical)?;
            } else {
                seq.serialize_element(part)?;
            }
        }
        seq.end()
    }
}

struct Message<'a>(&'a Value);
impl Serialize for Message<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        let Some(fields) = self.0.as_object() else {
            return self.0.serialize(serializer);
        };
        let mut out = serializer.serialize_map(None)?;
        // Preserve provider replay state; other message metadata never reaches the wire.
        for (key, value) in fields {
            if key == "content"
                && let Some(parts) = value.as_array()
            {
                out.serialize_entry(key, &Content(parts))?;
            } else if !key.starts_with('_')
                || matches!(key.as_str(), "_responses_output" | "_anthropic_content")
            {
                out.serialize_entry(key, value)?;
            }
        }
        out.end()
    }
}
#[derive(Clone)]
struct HashWriter(Sha256);

// Bound the lifetime to the worker thread and never retain private requests.
thread_local! {
    static PREFIX: std::cell::RefCell<Vec<CachedRow>> = const { std::cell::RefCell::new(Vec::new()) };
}

struct CachedRow {
    row: Value,
    digest: HashWriter,
    weight: usize,
    tokens: u64,
    images: u64,
    image_policy: Option<u64>,
}

use i_context_budget::prefix::{cache_weight, same_json};
impl std::io::Write for HashWriter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.update(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl HashWriter {
    fn append(&mut self, index: usize, message: &Value) {
        if index != 0 {
            self.0.update(b",");
        }
        serde_json::to_writer(self, &Message(message)).expect("JSON value serializes");
    }

    fn prefix(&self) -> String {
        format!("{:x}", self.0.clone().chain_update(b"]").finalize())
    }
}

pub(crate) fn fingerprint(history: &Value) -> String {
    let Some(messages) = history.as_array() else {
        let mut digest = HashWriter(Sha256::new());
        serde_json::to_writer(&mut digest, history).expect("JSON value serializes");
        return format!("{:x}", digest.0.finalize());
    };
    let mut digest = HashWriter(Sha256::new().chain_update(b"["));
    for (index, message) in messages.iter().enumerate() {
        digest.append(index, message);
    }
    digest.prefix()
}

#[test]
fn incremental_prefix_matches_original_json_encoding() {
    let image = json!({"type":"input_image","image_url":"中文\n\"abc"});
    assert_eq!(
        fingerprint(&image),
        format!("{:x}", Sha256::digest(image.to_string()))
    );
    let rows = json!([{"role":"user","content":"a\nb","_usage":1},{"_responses_output":[1],"role":"assistant"}]);
    let mut digest = HashWriter(Sha256::new().chain_update(b"["));
    for (index, row) in rows.as_array().unwrap().iter().enumerate() {
        assert_eq!(
            digest.prefix(),
            fingerprint(&json!(&rows.as_array().unwrap()[..index]))
        );
        digest.append(index, row);
    }
    let wire =
        json!([{"role":"user","content":"a\nb"},{"_responses_output":[1],"role":"assistant"}]);
    assert_eq!(
        digest.prefix(),
        format!("{:x}", Sha256::digest(wire.to_string()))
    );
}
pub fn managed_anchor(history: &Value, model: &str, scope: &Value) -> Value {
    json!({"history_hash":fingerprint(history),"model":model,
        "scope":super::context::digest(scope),"kind":"managed_prefix"})
}
pub(crate) fn policy(data: &Value) -> Result<Value> {
    let mut result = data["policy"].as_object().cloned().unwrap_or_default();
    if let Some(connections) = result.remove("connections") {
        ensure!(
            connections.is_object(),
            "budget connection metadata must be an object"
        );
        let scope = data["budget_connection"].as_str().unwrap_or_default();
        result.remove("context_window");
        result.remove("models");
        if let Some(models) = connections.get(scope) {
            result.insert("models".into(), models.clone());
        }
    }
    if let Some(models) = result.remove("models") {
        let model = super::text(data, "model")?;
        ensure!(
            models.is_object(),
            "budget model metadata must be an object"
        );
        result.remove("context_window");
        if let Some(selected) = models.get(model) {
            result.extend(
                selected
                    .as_object()
                    .context("invalid model budget metadata")?
                    .clone(),
            );
        }
    }
    Ok(Value::Object(result))
}
fn positive(value: &Value, name: &str) -> Result<u64> {
    value
        .as_u64()
        .filter(|n| *n > 0)
        .with_context(|| format!("{name} must be a positive integer"))
}
fn ratio(policy: &Value, key: &str, default: f64, zero: bool) -> Result<f64> {
    let number = match policy.get(key) {
        Some(v) => v.as_f64().context("invalid ratio")?,
        None => default,
    };
    ensure!(
        number.is_finite() && (0.0..1.0).contains(&number) && (zero || number > 0.0),
        "invalid {key}"
    );
    Ok(number)
}
pub(crate) struct Counter {
    image: Option<u64>,
    measured_image: Option<(String, u64)>,
}
impl Counter {
    pub(crate) fn new(policy: &Value) -> Result<Self> {
        ensure!(
            policy
                .get("tokenizer")
                .is_none_or(|value| value == "utf8_bytes"),
            "BPE tokenizers are not bundled; omit budget.tokenizer to use usage with conservative byte estimates"
        );
        Ok(Self {
            image: policy["image_tokens"].as_u64().filter(|n| *n > 0),
            measured_image: None,
        })
    }
    fn measure(&self, value: &Value) -> Result<i_context_budget::weight::Weight> {
        i_context_budget::weight::Source::Journal
            .measure(value, &|image| {
                self.measured_image
                    .as_ref()
                    .filter(|(hash, _)| fingerprint(image) == *hash)
                    .map(|(_, tokens)| *tokens)
                    .or(self.image)
            })
            .context("image_tokens is required for images or estimate overflowed")
    }
    pub(crate) fn count(&self, value: &Value) -> Result<u64> {
        Ok(self.measure(value)?.tokens)
    }
}
fn first_image(value: &Value) -> Option<&Value> {
    if i_context_budget::weight::is_image(value) {
        return Some(value);
    }
    if let Some(items) = value.as_array() {
        return items.iter().find_map(first_image);
    }
    value
        .as_object()?
        .iter()
        .filter(|(key, _)| !key.starts_with('_'))
        .find_map(|(_, value)| first_image(value))
}

fn isolated_image_usage(saved: &Value) -> Option<u64> {
    let usage = &saved["tokens"];
    let detail = usage["prompt_tokens_details"]["image_tokens"]
        .as_u64()
        .or_else(|| usage["input_tokens_details"]["image_tokens"].as_u64())?;
    let input = usage["prompt_tokens"]
        .as_u64()
        .or_else(|| usage["input_tokens"].as_u64())?;
    (detail > 0 && detail <= input).then_some(detail)
}
pub(crate) fn usage_total(usage: &Value) -> Option<u64> {
    let (input, output, cache): (&str, &str, &[&str]) = if usage.get("prompt_tokens").is_some() {
        ("prompt_tokens", "completion_tokens", &[])
    } else if usage.get("input_tokens").is_some() {
        (
            "input_tokens",
            "output_tokens",
            &["cache_read_input_tokens", "cache_creation_input_tokens"],
        )
    } else {
        return None;
    };
    // Missing or malformed usage is unknown, not zero. Cache subcounts are optional.
    let total = usage[input]
        .as_u64()?
        .checked_add(usage[output].as_u64()?)?;
    cache.iter().try_fold(total, |sum, field| {
        sum.checked_add(usage.get(field).map_or(Some(0), Value::as_u64)?)
    })
}
pub(crate) fn budget(mut data: Value) -> Result<Value> {
    let policy = policy(&data)?;
    if policy["enabled"] == false {
        data.as_object_mut().unwrap().extend(
            json!({"estimated_input_tokens":0,"compact":false,"fits":true,"source":"disabled"})
                .as_object()
                .unwrap()
                .clone(),
        );
        return Ok(data);
    }
    if policy.get("context_window").is_none()
        && (data["policy"].get("connections").is_some() || data["policy"].get("models").is_some())
    {
        data.as_object_mut().unwrap().extend(
            json!({"estimated_input_tokens":0,"compact":false,"fits":true,"source":"unknown_context_window"})
                .as_object().unwrap().clone(),
        );
        return Ok(data);
    }
    let window = positive(&policy["context_window"], "context_window")?;
    let fold_old_outputs = policy.get("fold_old_outputs").map_or(Ok(true), |value| {
        value.as_bool().context("fold_old_outputs must be boolean")
    })?;
    let fold_old_replies = policy.get("fold_old_replies").map_or(Ok(true), |value| {
        value.as_bool().context("fold_old_replies must be boolean")
    })?;
    let fold_old_inputs = policy.get("fold_old_inputs").map_or(Ok(false), |value| {
        value.as_bool().context("fold_old_inputs must be boolean")
    })?;
    ensure!(
        policy.get("auto_summary").is_none_or(Value::is_boolean),
        "auto_summary must be boolean"
    );
    ensure!(
        window <= 1_000_000_000_000,
        "context_window is implausibly large"
    );
    let output = positive(&data["max_tokens"], "max_tokens")?;
    let pressure: PressureThresholds = policy
        .get("pressure_percent")
        .map(|v| serde_json::from_value(v.clone()))
        .transpose()
        .context("invalid pressure_percent")?
        .unwrap_or_default();
    ensure!(
        pressure.valid(),
        "pressure_percent requires 0 < notice < advise < fold < urgent < 100"
    );
    // A compact_plan plugin may make a paid summary request; the new
    // reversible fold threshold must not move that boundary.
    let compact_ratio = (policy.get("compact_ratio").is_some() || data["summary_policy"] == true)
        .then(|| ratio(&policy, "compact_ratio", 0.8, false))
        .transpose()?;
    let limits = Limits::new(
        window,
        output,
        compact_ratio,
        ratio(&policy, "safety_ratio", SAFETY_RATIO, true)?,
        pressure,
    )
    .context("output reservation + safety margin exhaust the context window")?;
    let trigger = limits.trigger;
    let mut counter = Counter::new(&policy)?;
    let empty = json!([]);
    let schemas = if data["compact"] == true {
        0
    } else {
        counter.count(data.get("tools").unwrap_or(&empty))?
            + counter.count(data.get("plugin_tools").unwrap_or(&empty))?
    };
    let history = data["history"].as_array().context("missing history")?;
    let mut source = "estimate";
    let mut usage_prefix_messages = None;

    let mut measured_image_tokens = None;
    let scope = data.get("provider_scope").map(super::context::digest);
    let reuse = data["reuse_budget_prefix"] == true;
    let mut cache = PREFIX.take();
    let common = if reuse {
        cache
            .iter()
            .zip(history)
            .take_while(|(old, row)| old.image_policy == counter.image && same_json(&old.row, row))
            .count()
    } else {
        0
    };
    cache.truncate(common);
    let mut bytes: usize = cache.iter().map(|v| v.weight).sum();
    let mut images = cache.iter().map(|v| v.images).sum::<u64>();
    let mut content_estimate = cache
        .iter()
        .try_fold(schemas, |total, row| total.checked_add(row.tokens))
        .context("usage overflow")?;
    let mut measurements = Vec::with_capacity(history.len() - common);
    for row in &history[common..] {
        let w = counter.measure(row)?;
        content_estimate = content_estimate
            .checked_add(w.tokens)
            .and_then(|n| n.checked_add(4))
            .context("usage overflow")?;
        images += w.images;
        measurements.push(w);
    }
    let image_count = |i: usize, cache: &[CachedRow]| {
        if i < common {
            cache[i].images
        } else {
            measurements[i - common].images
        }
    };
    let mut estimate = content_estimate;
    let mut estimated_image_count = images;
    // Only reserialize the suffix after the first changed message.
    let mut digest = HashWriter(Sha256::new().chain_update(b"["));
    let mut hashed = 0;
    let mut matched = None;
    for index in 0..history.len() {
        let saved = &history[index]["_usage"];
        if let Some(total) = usage_total(&saved["tokens"])
            && (saved["anchor"]["kind"] != "managed_prefix"
                || saved["tokens"]["prompt_tokens"]
                    .as_u64()
                    .is_some_and(|input| input > 0))
            && saved["anchor"]["model"] == data["model"]
            && saved["anchor"].get("scope").and_then(Value::as_str) == scope.as_deref()
        {
            if hashed < common.min(index) {
                hashed = common.min(index);
                digest = cache[hashed - 1].digest.clone();
            }
            while hashed < index {
                digest.append(hashed, &history[hashed]);
                if reuse && cache.len() == hashed && hashed < 4096 {
                    let weight = cache_weight(&history[hashed]);
                    bytes += weight;
                    if bytes <= 2 * 1024 * 1024 {
                        let row = &history[hashed];
                        cache.push(CachedRow {
                            row: row.clone(),
                            digest: digest.clone(),
                            weight,
                            tokens: measurements[hashed - common].tokens + 4,
                            images: measurements[hashed - common].images,
                            image_policy: counter.image,
                        });
                    }
                }
                hashed += 1;
            }
            if saved["anchor"]["history_hash"] == digest.prefix() {
                matched = Some((index, total));
            }
        }
    }
    if let Some((index, total)) = matched {
        let saved = &history[index]["_usage"];
        let prefix = &history[..index];
        if let Some(tokens) = isolated_image_usage(saved)
            && (0..index).map(|i| image_count(i, &cache)).sum::<u64>() == 1
            && let Some(image) = prefix.iter().find_map(first_image)
        {
            counter.measured_image = Some((fingerprint(image), tokens));
            measured_image_tokens = Some(tokens);
        }
        // Managed anchors bind the unchanged schemas in their request scope.
        let (total, schema_delta) = if saved["anchor"]["kind"] == "managed_prefix" {
            let output = saved["tokens"]["completion_tokens"]
                .as_u64()
                .unwrap_or_default();
            let replay = counter
                .count(&history[index])?
                .checked_add(4)
                .context("usage overflow")?;
            (
                total
                    .checked_add(replay.saturating_sub(output))
                    .context("usage overflow")?,
                0,
            )
        } else {
            (total, schemas)
        };
        estimate = total.checked_add(schema_delta).context("usage overflow")?;
        for (i, row) in history.iter().enumerate().skip(index + 1) {
            let weight = if counter.measured_image.is_some() && image_count(i, &cache) > 0 {
                counter
                    .count(row)?
                    .checked_add(4)
                    .context("usage overflow")?
            } else if i < common {
                cache[i].tokens
            } else {
                measurements[i - common].tokens + 4
            };
            estimate = estimate.checked_add(weight).context("usage overflow")?;
        }
        source = "usage+estimate";
        usage_prefix_messages = Some(index);
        estimated_image_count = (index..history.len()).map(|i| image_count(i, &cache)).sum();
    }
    PREFIX.set(cache);
    let tokens = limits.tool_bytes(
        estimate,
        data["pending_tools"].as_u64().unwrap_or(1),
        ratio(&policy, "tool_output_ratio", TOOL_RATIO, false)?,
    );
    data.as_object_mut().unwrap().extend(json!({"estimated_input_tokens":estimate,"content_estimate_tokens":content_estimate,"context_window":window,
        "input_trigger":trigger,"reserved_output_tokens":output,"safety_tokens":limits.safety,"source":source,
        "pressure_percent":limits.pressure,"fold_target":limits.fold_target(estimate),"image_target":limits.image_target(estimate),
        "capacity":limits.capacity,"state":limits.state(estimate),"window_source":"configured",
        "image_count":images,"image_tokens_per_part":counter.image,
        "image_count_estimated":estimated_image_count,"usage_prefix_messages":usage_prefix_messages,
        "measured_image_tokens":measured_image_tokens,
        "compact":estimate>=trigger,"fold_old_outputs":fold_old_outputs,"fold_old_replies":fold_old_replies,
        "fold_old_inputs":fold_old_inputs,
        "fits":estimate<limits.capacity,"tool_output_tokens":tokens,"tool_output_bytes":tokens}).as_object().unwrap().clone());
    Ok(data)
}
pub(crate) fn handle(event: &str, mut data: Value) -> Result<Value> {
    match event {
        "context_budget" => budget(data),
        "before_request" => {
            data["budget_anchor"] = json!({"history_hash":fingerprint(&data["history"]),"model":data["body"]["model"],
                "scope":data.get("provider_scope").map(super::context::digest)});
            Ok(data)
        }
        _ => Ok(data),
    }
}

#[cfg(test)]
#[test]
fn connection_budget_never_borrows_another_models_window() {
    let mut data = json!({
        "policy":{"context_window":9999,"models":{"same":{"context_window":8888}},
            "connections":{"local":{"same":{"context_window":2048,"fold_old_outputs":false,
                "fold_old_replies":false,"fold_old_inputs":true}}}},
        "model":"same","budget_connection":"local","max_tokens":256,"history":[]
    });
    let chosen = handle("context_budget", data.clone()).unwrap();
    assert_eq!(chosen["context_window"], 2048);
    assert_eq!(chosen["fold_old_outputs"], false);
    assert_eq!(chosen["fold_old_replies"], false);
    assert_eq!(chosen["fold_old_inputs"], true);
    for key in ["budget_connection", "model"] {
        let mut unknown = data.clone();
        unknown[key] = json!("other");
        let result = budget(unknown).unwrap();
        assert_eq!(result["source"], "unknown_context_window");
        assert_eq!(result["compact"], false);
        assert!(result.get("context_window").is_none());
    }
    assert_eq!(handle("other", data.clone()).unwrap(), data);
    data["policy"] = json!({"context_window":2048});
    for key in [
        "fold_old_outputs",
        "fold_old_replies",
        "fold_old_inputs",
        "auto_summary",
        "compact_ratio",
        "tool_output_ratio",
    ] {
        let mut bad = data.clone();
        bad["policy"][key] = json!(0);
        assert!(budget(bad).is_err(), "{key}");
    }
    data["policy"]["safety_ratio"] = json!(0);
    assert_eq!(budget(data).unwrap()["safety_tokens"], 0);
}

#[cfg(test)]
#[test]
fn reusing_history_rechecks_output_reservations_before_allocating_parallel_tool_bytes() {
    let mut request = json!({
        "history":[{"role":"user","content":"保留原始输入".repeat(10)}],
        "policy":{"context_window":4096,"safety_ratio":0,"tool_output_ratio":0.5},
        "pending_tools":3,"max_tokens":256,"reuse_budget_prefix":true
    });
    let initial = budget(request.clone()).unwrap();
    let used = initial["estimated_input_tokens"].as_u64().unwrap();
    assert!(used > 0 && used < 1000);
    for (spare, per_call) in [(7, 2), (6, 1), (1, 0), (0, 0)] {
        request["max_tokens"] = json!(4096 - used - spare);
        let result = handle("context_budget", request.clone()).unwrap();
        assert_eq!(result["estimated_input_tokens"], used);
        assert_eq!(result["capacity"], used + spare);
        assert_eq!(result["tool_output_bytes"], per_call);
        assert_eq!(result["fits"], spare != 0);
        assert_eq!(result["history"], request["history"]);
        if spare == 0 {
            assert_eq!(result["state"], "hard_limit");
            assert_eq!(result["compact"], true);
        }
    }
    request["max_tokens"] = json!(4096);
    assert!(
        budget(request.clone())
            .unwrap_err()
            .to_string()
            .contains("exhaust")
    );
    request["max_tokens"] = json!(256);
    for (key, value) in [
        ("safety_ratio", -0.01),
        ("compact_ratio", 1.0),
        ("tool_output_ratio", 1.1),
    ] {
        let mut bad = request.clone();
        bad["policy"][key] = json!(value);
        assert!(budget(bad).unwrap_err().to_string().contains(key));
    }
    assert_eq!(budget(request).unwrap(), initial);
}

#[cfg(test)]
#[test]
fn cached_suffix_after_stale_anchor_matches_cold_budget() {
    let scope = json!({"workspace":"fixture"});
    let prefix = json!([{"role":"user","content":"first"}]);
    let earlier = managed_anchor(&prefix, "test", &scope);
    let stale = managed_anchor(
        &json!([{"role":"user","content":"unrelated"}]),
        "test",
        &scope,
    );
    let image = json!({"type":"image_url","image_url":{"url":"data:image/png;base64,fixture"}});
    let mut data = json!({"policy":{"context_window":10000,"image_tokens":256},
    "provider_scope":scope,"model":"test","max_tokens":500,"history":[
        prefix[0],
        {"role":"assistant","_usage":{"anchor":earlier,"tokens":{"prompt_tokens":200,"completion_tokens":2}}},
        {"role":"user","content":[image]},
        {"role":"assistant","_usage":{"anchor":stale,"tokens":{"prompt_tokens":1,"completion_tokens":1}}}
    ]});
    let cold = budget(data.clone()).unwrap();
    assert_eq!(cold["usage_prefix_messages"], 1);
    assert_eq!(cold["image_count_estimated"], 1);
    data["reuse_budget_prefix"] = json!(true);
    for _ in 0..2 {
        let mut next = budget(data.clone()).unwrap();
        next.as_object_mut().unwrap().remove("reuse_budget_prefix");
        assert_eq!(next, cold);
    }
    data["history"][0]["content"] = json!("revised");
    assert_eq!(budget(data).unwrap()["source"], "estimate");
}

#[cfg(test)]
#[test]
fn only_an_isolated_explicit_image_measurement_calibrates_the_same_image() {
    let image = json!({"type":"image_url","image_url":{"url":"data:image/png;base64,fixture","detail":"high"}});
    let prefix = json!([{"role":"user","content":[image]}]);
    let scope = json!({"identity":"fixture"});
    let history = json!([prefix[0],{"role":"assistant","content":"OK","_usage":{
        "tokens":{"prompt_tokens":120,"prompt_tokens_details":{"image_tokens":52},"completion_tokens":9},
        "anchor":managed_anchor(&prefix,"fixture",&scope)
    }},{"role":"user","content":[image]}]);
    let data = json!({"policy":{"context_window":50000,"image_tokens":8192},"max_tokens":4096,
        "model":"fixture","provider_scope":scope,"history":history});
    let matched = budget(data.clone()).unwrap();
    assert_eq!(matched["measured_image_tokens"], 52);
    for invalid in [0, 121] {
        let mut bad = data.clone();
        bad["history"][1]["_usage"]["tokens"]["prompt_tokens_details"]["image_tokens"] =
            json!(invalid);
        assert!(budget(bad).unwrap()["measured_image_tokens"].is_null());
    }
    let mut changed = data.clone();
    changed["history"][2]["content"][0]["image_url"]["detail"] = json!("low");
    let different = budget(changed).unwrap();
    assert_eq!(
        different["estimated_input_tokens"].as_u64().unwrap()
            - matched["estimated_input_tokens"].as_u64().unwrap(),
        8192 - 52
    );
    let mut no_signal = data;
    no_signal["history"][1]["_usage"]["tokens"]["prompt_tokens_details"] = json!({});
    assert!(budget(no_signal).unwrap()["measured_image_tokens"].is_null());
}

#[cfg(test)]
#[test]
#[ignore = "synthetic long-session measurement"]
fn measure_long_prefix() {
    let prefix = vec![json!({"role":"user","content":"a".repeat(256)}); 3000];
    let scope = json!({"model":"fixture"});
    let anchor = managed_anchor(&json!(prefix), "fixture", &scope);
    let mut history = prefix;
    history.push(json!({"role":"assistant","content":"done","_usage":{
        "tokens":{"prompt_tokens":140000,"completion_tokens":9},"anchor":anchor}}));
    history.push(json!({"role":"user","content":[{"type":"input_image","image_url":"x".repeat(4*1024*1024)}]}));
    let mut data = json!({"policy":{"context_window":500000,"image_tokens":8192},
        "max_tokens":4096,"model":"fixture","provider_scope":scope,"history":history,"tools":[]});
    for reuse in [false, true] {
        data["reuse_budget_prefix"] = json!(reuse);
        let mut times = Vec::new();
        for _ in 0..7 {
            let input = data.clone();
            let start = std::time::Instant::now();
            let output = budget(input).unwrap();
            times.push(start.elapsed().as_micros());
            assert_eq!(output["source"], "usage+estimate");
            assert_eq!(output["image_count"], 1);
        }
        times.sort();
        println!("budget reuse={reuse} median_us={}", times[3]);
    }
}

#[test]
fn managed_budget_uses_a_matched_prefix_without_double_counting_tools_or_old_images() {
    let prefix = json!([{"role":"user","content":[
        {"type":"text","text":"read the figure"},
        {"type":"image_url","image_url":{"url":"data:image/png;base64,fixture"}}
    ]}]);
    let scope = json!({"epoch":"same-task","tools":"same"});
    let anchor = managed_anchor(&prefix, "test-model", &scope);
    let mut history = prefix.as_array().unwrap().clone();
    history.push(json!({"role":"assistant","content":"read","_usage":{
        "tokens":{"prompt_tokens":120,"completion_tokens":9},"anchor":anchor
    }}));
    let suffix = json!([{"role":"user","content":"continue"}]);
    history.extend(suffix.as_array().unwrap().clone());
    let policy = json!({"context_window":50000,"image_tokens":8192});
    let data = json!({"policy":policy,"max_tokens":4096,"model":"test-model",
        "provider_scope":scope,"history":history,"tools":[{"name":"read"}]});
    let result = budget(data.clone()).unwrap();
    assert_eq!(result["source"], "usage+estimate");
    // The session keeps a verified blob reference while the provider saw a data URL.
    let mut resumed = data.clone();
    let url = &mut resumed["history"][0]["content"][1]["image_url"]["url"];
    *url = json!({"_i_image_blob":i_protocol::image_blob_id(url.as_str().unwrap())});
    for reuse in [false, true, true] {
        resumed["reuse_budget_prefix"] = json!(reuse);
        let next = budget(resumed.clone()).unwrap();
        assert_eq!(next["source"], "usage+estimate");
        assert_eq!(
            next["estimated_input_tokens"],
            result["estimated_input_tokens"]
        );
    }
    resumed["history"][0]["content"][1]["image_url"]["detail"] = json!("high");
    assert_eq!(budget(resumed.clone()).unwrap()["source"], "estimate");
    resumed["history"][0]["content"][1]["image_url"] =
        json!({"url":{"_i_image_blob":i_protocol::image_blob_id("data:image/png;base64,other")}});
    assert_eq!(budget(resumed).unwrap()["source"], "estimate");
    let mut cached = data.clone();
    cached["reuse_budget_prefix"] = json!(true);
    for _ in 0..2 {
        assert_eq!(
            budget(cached.clone()).unwrap()["estimated_input_tokens"],
            result["estimated_input_tokens"]
        );
        assert_eq!(PREFIX.with_borrow(Vec::len), 1);
    }
    let mut different = cached.clone();
    different["policy"]["image_tokens"] = json!(4096);
    let mut cold = different.clone();
    cold["reuse_budget_prefix"] = json!(false);
    let mut warm = budget(different).unwrap();
    warm["reuse_budget_prefix"] = json!(false);
    assert_eq!(warm, budget(cold).unwrap());
    budget(cached.clone()).unwrap();
    cached["history"][0]["content"][0]["text"] = json!("changed");
    assert_eq!(budget(cached).unwrap()["source"], "estimate");
    budget(data.clone()).unwrap();
    assert_eq!(PREFIX.with_borrow(Vec::len), 0);
    let counter = Counter::new(&policy).unwrap();
    let replay = counter.count(&json!([&data["history"][1]])).unwrap();
    assert_eq!(
        result["estimated_input_tokens"],
        120 + 9.max(replay) + counter.count(&suffix).unwrap()
    );
    assert_eq!(result["image_count"], 1);
    assert_eq!(result["image_tokens_per_part"], 8192);
    for (field, value) in [
        ("/provider_scope/epoch", json!("next-task")),
        ("/provider_scope/tools", json!("different")),
        ("/history/0/content/0/text", json!("changed prefix")),
        ("/history/1/_usage/tokens/prompt_tokens", json!(0)),
    ] {
        let mut changed = data.clone();
        *changed.pointer_mut(field).unwrap() = value;
        assert_eq!(budget(changed).unwrap()["source"], "estimate", "{field}");
    }
}
