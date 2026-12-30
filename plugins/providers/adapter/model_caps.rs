//! Optional provider facts only. Absence of metadata is not a negative capability.
use anyhow::{Result, ensure};
use serde_json::{Value, json};

mod catalog;
mod discovery;
pub use catalog::report;
pub(crate) use catalog::{remember, visible_models};
/// Store only an opaque model/account binding in the session meter.
pub fn meter_key(scope: &str, model: &str) -> String {
    crate::context::digest(&json!(["main-input-v1", scope, model]))
}

pub fn prompt_models(
    paths: &crate::paths::AppPaths,
    config: &Value,
    backend: &[String],
) -> Vec<String> {
    config_scope(config, backend)
        .and_then(|scope| visible_models(paths, &scope))
        .unwrap_or_default()
}
pub(crate) use discovery::deepseek_key;
pub(crate) use discovery::direct_chat;
pub(crate) use discovery::endpoint;
pub use discovery::{apply_chat_thinking, config_scope, refresh, scope};

#[test]
fn public_catalog_only_uses_the_canonical_endpoint_and_typed_facts() {
    let scope = |url, key| scope(&Value::Null, "openrouter", url, key);
    let url = "https://openrouter.ai/api/v1";
    assert!(scope(url, "").is_some());
    assert_eq!(scope(url, "a"), scope(url, "b"));
    assert!(scope("https://openrouter.ai.example/api/v1", "a").is_none());
    let row = facts(
        &json!({"context_length":4096,"architecture":{"input_modalities":["text","file","video"]},"pricing":{"prompt":"0.000002","completion":"-1"},"supported_parameters":["tools"],"secret":"ignore"}),
    );
    assert_eq!(
        row,
        json!({"context_window":4096,"supports_file":true,"supports_video":true,"supports_vision":false,"supports_tools":true,"usd_per_million":{"prompt":2.0}})
    );
    assert_eq!(row, facts(&row));
}

fn facts(row: &Value) -> Value {
    let mut facts = json!({});
    for (key, fallback) in [
        ("context_window", &row["context_length"]),
        (
            "max_output_tokens",
            &row["top_provider"]["max_completion_tokens"],
        ),
    ] {
        if let Some(n) = row
            .get(key)
            .unwrap_or(fallback)
            .as_u64()
            .filter(|n| (1..=1_000_000_000_000).contains(n))
        {
            facts[key] = json!(n);
        }
    }
    if let Some(name) = row["name"].as_str().filter(|name| {
        name.starts_with("DeepSeek-")
            && name.len() <= 80
            && name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"-._".contains(&c))
    }) {
        facts["name"] = json!(name);
    }
    // Protocol-specific update restrictions are not a declaration of tool support.
    for key in ["system_prompt_update", "tool_update"] {
        let value = &row["api_capabilities"]["anthropic_messages"][key];
        if matches!(
            value.as_str(),
            Some("leading-only" | "addition-only" | "in-history")
        ) {
            facts["api_capabilities"]["anthropic_messages"][key] = value.clone();
        }
    }
    for (key, mode) in [
        ("supports_vision", "image"),
        ("supports_video", "video"),
        ("supports_file", "file"),
    ] {
        if let Some(v) = row[key].as_bool().or_else(|| {
            let modes = row
                .get("input_modalities")
                .unwrap_or(&row["architecture"]["input_modalities"])
                .as_array()?;
            if modes.iter().any(|m| m == mode) {
                return Some(true);
            }
            (!modes.is_empty()
                && modes.iter().all(|m| {
                    matches!(
                        m.as_str(),
                        Some("text" | "audio" | "image" | "video" | "file")
                    )
                }))
            .then_some(false)
        }) {
            facts[key] = json!(v);
        }
    }
    // Informational base rates only. Never replace a configured billing policy.
    for key in ["prompt", "completion", "input_cache_read"] {
        if let Some(rate) = row["usd_per_million"][key]
            .as_f64()
            .or_else(|| {
                row["pricing"][key]
                    .as_str()?
                    .parse::<f64>()
                    .ok()
                    .map(|n| n * 1_000_000.0)
            })
            .filter(|n| (0.0..=1e9).contains(n))
        {
            facts["usd_per_million"][key] = json!(rate);
        }
    }
    if let Some(v) = row["supports_tools"].as_bool().or_else(|| {
        row["supported_parameters"]
            .as_array()?
            .iter()
            .any(|p| p == "tools")
            .then_some(true)
    }) {
        facts["supports_tools"] = json!(v);
    }
    if let Some(list) = row["supported_reasoning_efforts"]
        .as_array()
        .or_else(|| row["supported_reasoning_levels"].as_array())
        .or_else(|| row["effort"]["supported_levels"].as_array())
    {
        let ids: Option<Vec<_>> = list
            .iter()
            .map(|r| {
                r.as_str()
                    .or_else(|| r["effort"].as_str())
                    .filter(|s| valid_effort(s))
            })
            .collect();
        if let Some(ids) = ids
            && (1..=16).contains(&ids.len())
        {
            if let Some(default) = row["default_reasoning_effort"]
                .as_str()
                .or_else(|| row["effort"]["default_level"].as_str())
                .filter(|default| ids.contains(default))
            {
                facts["default_reasoning_effort"] = json!(default);
            }
            facts["supported_reasoning_efforts"] = json!(ids);
        }
    }
    facts
}

fn merge(
    budget: &mut Value,
    scope: &str,
    model: &str,
    metadata: &Value,
    evidence_scope: Option<(&str, &str)>,
) -> Result<Value> {
    let policy =
        crate::budget::policy(&json!({"policy":budget,"budget_connection":scope,"model":model}))?;
    let mut result = facts(metadata);
    let window = result["context_window"].as_u64();
    let output = result["max_output_tokens"].as_u64();
    let configured = facts(&policy);
    result
        .as_object_mut()
        .unwrap()
        .extend(configured.as_object().unwrap().clone());
    if !configured["supports_vision"].is_boolean()
        && metadata["generation"].is_string()
        && let Some((cache_scope, effort)) = evidence_scope
        && super::model_evaluation::hide_image_tool(cache_scope, model, metadata, effort)
    {
        result["offer_image_tool"] = json!(false);
    }
    // The DeepSeek directory lists levels while thinking is enabled. Turning
    // thinking off is a separate choice, not a missing reasoning level.
    if metadata["supported_reasoning_efforts"].is_array()
        && configured["supported_reasoning_efforts"].is_null()
        && scope
            .split_once(':')
            .is_some_and(|(protocol, url)| discovery::official_chat(protocol, url))
    {
        result["can_disable_thinking"] = json!(true);
    }
    if let Some(cap) = output {
        result["max_output_tokens"] =
            json!(cap.min(result["max_output_tokens"].as_u64().unwrap_or(cap)));
    }
    if let Some(cap) = window.or_else(|| {
        result["context_window"]
            .as_u64()
            .filter(|_| result["supports_vision"] == true)
    }) {
        let window = cap.min(policy["context_window"].as_u64().unwrap_or(cap));
        result["context_window"] = json!(window);
        if (budget.is_object() || budget.is_null()) && policy["enabled"] != false {
            crate::model_settings::bind_legacy_budget(budget, scope, model);
            let entries = &mut budget["connections"][scope];
            ensure!(
                entries.is_null() || entries.is_object(),
                "invalid connection policy"
            );
            let entry = &mut entries[model];
            ensure!(entry.is_null() || entry.is_object(), "invalid model policy");
            entry["context_window"] = json!(window);
            // Catalog windows do not include a per-image estimate. Use the
            // same planning allowance as the Lean summary, never a billing rate.
            if policy.get("image_tokens").is_none() && result["supports_vision"] != false {
                entry["image_tokens"] = json!(8192);
            }
        }
    }
    Ok(result)
}

pub(crate) fn for_config(config: &Value, backend: &[String], models: &[String]) -> Result<Value> {
    let mut bound = config.clone();
    crate::model_settings::bind_config_budget(&mut bound);
    let (protocol, url) = discovery::endpoint(config, backend);
    let scope = crate::model_settings::budget_connection(&bound["provider"], &protocol, &url);
    let catalog = catalog::cached(config_scope(config, backend).as_deref());
    let mut map = json!({});
    for model in models {
        map[model] = merge(&mut bound["budget"], &scope, model, &catalog[model], None)?;
    }
    Ok(map)
}

pub fn resolve(
    budget: &mut Value,
    scope: &str,
    model: &str,
    cache_scope: Option<&str>,
    effort: &str,
) -> Result<Value> {
    let catalog = catalog::cached(cache_scope);
    let metadata = &catalog[model];
    let mut resolved = merge(
        budget,
        scope,
        model,
        metadata,
        cache_scope.map(|s| (s, effort)),
    )?;
    if metadata["generation"].is_string() {
        resolved["catalog_generation"] = metadata["generation"].clone();
    }
    Ok(resolved)
}

// Catalog, command and settings paths accept the same bounded identifier format.
pub(super) fn valid_effort(effort: &str) -> bool {
    !effort.is_empty()
        && effort.len() <= 32
        && effort
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

pub fn check(facts: &Value, effort: Option<&str>, images: bool, tools: bool) -> Result<()> {
    ensure!(
        !tools || facts["supports_tools"] != false,
        "selected model does not support tools; choose a tool-capable model"
    );
    ensure!(
        !images || facts["supports_vision"] != false,
        "selected model does not accept images; fold earlier images or switch to a vision model"
    );
    if let Some(e) = effort.filter(|e| !matches!(*e, "" | "auto" | "default"))
        && let Some(supported) = facts["supported_reasoning_efforts"].as_array()
    {
        ensure!(
            (e == "none" && facts["can_disable_thinking"] == true)
                || supported.iter().any(|v| v == e),
            "selected model does not support this effort; choose auto in /model"
        );
    }
    Ok(())
}

#[test]
fn deepseek_catalog_separates_endpoint_rules_from_tool_support() {
    let response = json!({
        "id":"deepseek-flash","name":"DeepSeek-V4.1-Flash",
        "context_window":1048576,"max_output_tokens":393216,
        "input_modalities":["text","image"],
        "effort":{"supported_levels":["low","high","max"],"default_level":"high"},
        "api_capabilities":{"anthropic_messages":{"system_prompt_update":"in-history","tool_update":"addition-only"}}
    });
    let caps = facts(&response);
    assert_eq!(facts(&caps), caps);
    assert_eq!(caps["name"], "DeepSeek-V4.1-Flash");
    assert_eq!(caps["max_output_tokens"], 393216);
    assert_eq!(caps["supports_vision"], true);
    assert!(caps["supports_tools"].is_null());
    assert_eq!(caps["default_reasoning_effort"], "high");
    assert_eq!(caps["api_capabilities"], response["api_capabilities"]);
    let effective = merge(
        &mut json!({}),
        "deepseek:https://api.deepseek.com",
        "deepseek-flash",
        &caps,
        None,
    )
    .unwrap();
    assert!(effective.get("generation").is_none());
    assert!(check(&effective, Some("none"), true, true).is_ok());
    let explicit = merge(
        &mut json!({"supported_reasoning_levels":["low"]}),
        "deepseek:https://api.deepseek.com",
        "deepseek-flash",
        &caps,
        None,
    )
    .unwrap();
    assert!(check(&explicit, Some("none"), true, true).is_err());
    assert!(check(&caps, Some("none"), true, true).is_err());
    assert!(check(&caps, Some("low"), true, true).is_ok());
    assert!(check(&caps, Some("medium"), true, true).is_err());
    assert!(facts(&json!({"input_modalities":[]}))["supports_vision"].is_null());
    assert!(facts(&json!({"input_modalities":["unknown"]}))["supports_vision"].is_null());
}

#[test]
fn directory_bounds_only_the_active_budget_and_never_raises_limits() {
    let meta = json!({"context_window":32000,"max_output_tokens":4000,"generation":"cache-only"});
    for mut budget in [Value::Null, json!({}), json!({"enabled":true})] {
        let caps = merge(&mut budget, "connection", "small", &meta, None).unwrap();
        assert_eq!(
            budget["connections"]["connection"]["small"]["context_window"],
            32000
        );
        assert!(caps.get("generation").is_none());
        assert_eq!(
            budget["connections"]["connection"]["small"]["image_tokens"],
            8192
        );
    }
    let mut disabled = json!({"enabled":false});
    merge(&mut disabled, "connection", "small", &meta, None).unwrap();
    assert_eq!(disabled, json!({"enabled":false}));
    for (limit, expected) in [(2000, 2000), (6000, 4000)] {
        let mut budget =
            json!({"context_window":16000, "max_output_tokens":limit, "supports_vision":true});
        let caps = merge(&mut budget, "connection", "small", &meta, None).unwrap();
        assert_eq!(caps["context_window"], 16000);
        assert_eq!(caps["max_output_tokens"], expected);
        assert_eq!(caps["supports_vision"], true);
    }
}

#[test]
fn scoped_model_checks_keep_unknowns_and_respect_smaller_limits() {
    let mut budget = json!({"connections":{"managed:chatgpt":{"small":{"context_window":50000}}}});
    let meta = json!({"context_window":32000,"input_modalities":["text"],"supported_reasoning_levels":[{"effort":"low"}],"secret":"private"});
    let caps = merge(&mut budget, "managed:chatgpt", "small", &meta, None).unwrap();
    assert_eq!(
        budget["connections"]["managed:chatgpt"]["small"]["context_window"],
        32000
    );
    assert!(!caps.to_string().contains("private"));
    assert!(check(&caps, Some("high"), false, true).is_err());
    assert!(check(&caps, None, true, true).is_err());
    assert!(check(&caps, Some("low"), false, true).is_ok());
    assert!(check(&json!({"supports_tools":false}), None, false, true).is_err());
    assert!(check(&json!({}), Some("high"), true, true).is_ok());
    assert_eq!(
        merge(
            &mut budget,
            "managed:chatgpt",
            "small",
            &json!({"context_window":90000}),
            None
        )
        .unwrap()["context_window"],
        32000
    );
    assert_eq!(
        merge(&mut budget, "managed:claude", "small", &Value::Null, None).unwrap(),
        json!({})
    );
}
