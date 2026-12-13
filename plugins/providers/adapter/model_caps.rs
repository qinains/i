//! Optional provider facts only. Absence of metadata is not a negative capability.
use crate::{paths::AppPaths, state};
use anyhow::{Result, ensure};
use serde_json::{Value, json};
use std::fs;

fn facts(row: &Value) -> Value {
    let mut facts = json!({});
    if let Some(window) = row["context_window"]
        .as_u64()
        .filter(|n| (1..=1_000_000_000_000).contains(n))
    {
        facts["context_window"] = json!(window);
    }
    let vision = row["supports_vision"].as_bool().or_else(|| {
        let modes = row["input_modalities"].as_array()?;
        (!modes.is_empty() && modes.iter().all(Value::is_string))
            .then(|| modes.iter().any(|m| m == "image"))
    });
    if let Some(v) = vision {
        facts["supports_vision"] = json!(v);
    }
    if let Some(v) = row["supports_tools"].as_bool() {
        facts["supports_tools"] = json!(v);
    }
    if let Some(list) = row["supported_reasoning_efforts"]
        .as_array()
        .or_else(|| row["supported_reasoning_levels"].as_array())
    {
        let ids: Option<Vec<_>> = list
            .iter()
            .map(|r| {
                r.as_str().or_else(|| r["effort"].as_str()).filter(|s| {
                    !s.is_empty()
                        && s.len() <= 32
                        && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                })
            })
            .collect();
        if let Some(ids) = ids
            && (1..=16).contains(&ids.len())
        {
            facts["supported_reasoning_efforts"] = json!(ids);
        }
    }
    facts
}

pub(crate) fn remember(paths: &AppPaths, id: &str, data: &Value) -> Result<()> {
    ensure!(matches!(id, "chatgpt" | "claude"), "unsupported catalog");
    let mut entries = json!({});
    for row in data["models"]
        .as_array()
        .or_else(|| data["data"].as_array())
        .into_iter()
        .flatten()
        .take(100)
    {
        if let Some(model) = row["id"]
            .as_str()
            .or_else(|| row["slug"].as_str())
            .filter(|s| !s.is_empty() && s.len() <= 256)
        {
            let selected = facts(row);
            if selected != json!({}) {
                entries[model] = selected;
            }
        }
    }
    let path = paths.cache_dir.join(format!("model-facts-{id}.json"));
    if entries == json!({}) && !path.exists() {
        return Ok(());
    }
    fs::create_dir_all(&paths.cache_dir)?;
    state::atomic(&path, &entries)
}

fn cached(scope: &str) -> Option<Value> {
    let id = scope.strip_prefix("managed:")?;
    if !matches!(id, "chatgpt" | "claude") {
        return None;
    }
    let path = AppPaths::desktop()
        .ok()?
        .cache_dir
        .join(format!("model-facts-{id}.json"));
    if fs::symlink_metadata(&path)
        .ok()?
        .modified()
        .ok()?
        .elapsed()
        .ok()?
        .as_secs()
        > 86400
    {
        return None;
    }
    serde_json::from_slice(&state::read_bounded(&path, 256 * 1024).ok()?).ok()
}

fn merge(budget: &mut Value, scope: &str, model: &str, metadata: &Value) -> Result<Value> {
    let policy =
        crate::budget::policy(&json!({"policy":budget,"budget_connection":scope,"model":model}))?;
    let mut result = facts(metadata);
    result
        .as_object_mut()
        .unwrap()
        .extend(facts(&policy).as_object().unwrap().clone());
    if let Some(cap) = metadata["context_window"]
        .as_u64()
        .filter(|n| (1..=1_000_000_000_000).contains(n))
    {
        let window = cap.min(policy["context_window"].as_u64().unwrap_or(cap));
        result["context_window"] = json!(window);
        if budget["connections"].is_object() && policy["enabled"] != false {
            let entries = &mut budget["connections"][scope];
            ensure!(
                entries.is_null() || entries.is_object(),
                "invalid connection policy"
            );
            let entry = &mut entries[model];
            ensure!(entry.is_null() || entry.is_object(), "invalid model policy");
            entry["context_window"] = json!(window);
        }
    }
    Ok(result)
}

pub(crate) fn for_config(config: &Value, models: &[String]) -> Result<Value> {
    let mut bound = config.clone();
    crate::model_settings::bind_config_budget(&mut bound);
    let url = bound["base_url"]
        .as_str()
        .map(str::to_owned)
        .or_else(|| std::env::var("API_BASE_URL").ok())
        .unwrap_or_default();
    let scope = crate::model_settings::budget_connection(
        &bound["provider"],
        bound["protocol"].as_str().unwrap_or("openai"),
        &url,
    );
    let catalog = cached(&scope).unwrap_or_default();
    let mut map = json!({});
    for model in models {
        map[model] = merge(&mut bound["budget"], &scope, model, &catalog[model])?;
    }
    Ok(map)
}

pub fn resolve(budget: &mut Value, scope: &str, model: &str) -> Result<Value> {
    let catalog = cached(scope).unwrap_or_default();
    merge(budget, scope, model, &catalog[model])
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
            supported.iter().any(|v| v == e),
            "selected model does not support this effort; use /model effort auto"
        );
    }
    Ok(())
}

#[test]
fn scoped_model_checks_keep_unknowns_and_respect_smaller_limits() {
    let mut budget = json!({"connections":{"managed:chatgpt":{"small":{"context_window":50000}}}});
    let meta = json!({"context_window":32000,"input_modalities":["text"],"supported_reasoning_levels":[{"effort":"low"}],"secret":"private"});
    let caps = merge(&mut budget, "managed:chatgpt", "small", &meta).unwrap();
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
            &json!({"context_window":90000})
        )
        .unwrap()["context_window"],
        32000
    );
    assert_eq!(
        merge(&mut budget, "managed:claude", "small", &Value::Null).unwrap(),
        json!({})
    );
}
