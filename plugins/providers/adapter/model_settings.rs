//! Host-owned model settings. No credential export or generation requests.
use super::{option, paths::AppPaths, state, without};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{fs, path::PathBuf};

pub fn budget_connection(provider: &Value, protocol: &str, url: &str) -> String {
    provider["managed_connection"].as_str().map_or_else(
        || format!("{protocol}:{}", url.trim_end_matches('/')),
        |id| format!("managed:{id}"),
    )
}

pub fn bind_legacy_budget(budget: &mut Value, connection: &str, model: &str) {
    let Some(policy) = budget.as_object_mut() else {
        return;
    };
    if policy.contains_key("connections") {
        return;
    }
    let mut models = policy.remove("models").unwrap_or_else(|| json!({}));
    if let Some(window) = policy.remove("context_window")
        && let Some(models) = models.as_object_mut()
        && !model.is_empty()
    {
        models
            .entry(model)
            .or_insert_with(|| json!({"context_window":window}));
    }
    if models.as_object().is_none_or(|models| !models.is_empty()) {
        policy.insert("connections".into(), json!({connection:models}));
    }
}

pub fn bind_config_budget(config: &mut Value) {
    let connection = budget_connection(
        &config["provider"],
        config["protocol"].as_str().unwrap_or("openai"),
        config["base_url"]
            .as_str()
            .map(str::to_owned)
            .or_else(|| std::env::var("API_BASE_URL").ok())
            .as_deref()
            .unwrap_or_default(),
    );
    let model = config["model"]
        .as_str()
        .map(str::to_owned)
        .or_else(|| std::env::var("API_MODEL").ok())
        .unwrap_or_default();
    if let Some(budget) = config.get_mut("budget") {
        bind_legacy_budget(budget, &connection, &model);
    }
}
fn file(paths: &AppPaths, backend: &[String]) -> PathBuf {
    option(backend, "--config")
        .map(PathBuf::from)
        .unwrap_or_else(|| paths.config_dir.join("config.json"))
}
pub fn current(paths: &AppPaths, backend: &[String]) -> Result<Value> {
    let file = file(paths, backend);
    let value = if file.try_exists()? {
        serde_json::from_slice(&state::read_bounded(&file, 1_000_000)?)?
    } else {
        json!({})
    };
    ensure!(value.is_object(), "Invalid model configuration");
    Ok(value)
}
pub(super) fn edit(config: &mut Value, model: Option<&str>, effort: Option<&str>) -> Result<()> {
    if let Some(model) = model {
        ensure!(
            !model.is_empty() && model.len() <= 256 && !model.chars().any(char::is_control),
            "Invalid model ID"
        );
    }
    let effort = effort.unwrap_or("auto");
    ensure!(
        [
            "auto", "default", "none", "minimal", "low", "medium", "high", "xhigh", "max"
        ]
        .contains(&effort),
        "Unknown effort; use auto, none, minimal, low, medium, high, xhigh or max (availability depends on model)"
    );
    let protocol = config["protocol"].as_str().unwrap_or("openai").to_owned();
    ensure!(
        ["openai", "responses", "deepseek", "anthropic"].contains(&protocol.as_str()),
        "Configure a supported provider protocol first"
    );
    if let Some(model) = model {
        bind_config_budget(config);
        config["model"] = json!(model);
    }
    if config.get("extra_body").is_none() {
        config["extra_body"] = json!({});
    }
    ensure!(
        config["extra_body"].is_object(),
        "extra_body must be an object"
    );
    let extra = config["extra_body"].as_object_mut().unwrap();
    let auto = matches!(effort, "auto" | "default");
    match protocol.as_str() {
        "responses" => {
            let reasoning = extra.entry("reasoning").or_insert(json!({}));
            let object = reasoning
                .as_object_mut()
                .context("reasoning must be an object")?;
            if auto {
                object.remove("effort");
            } else {
                object.insert("effort".into(), json!(effort));
            }
            if object.is_empty() {
                extra.remove("reasoning");
            }
        }
        "anthropic" => {
            ensure!(
                !matches!(effort, "minimal"),
                "Claude does not accept minimal effort; use low or auto"
            );
            let output = extra.entry("output_config").or_insert(json!({}));
            let output = output
                .as_object_mut()
                .context("output_config must be an object")?;
            if auto || effort == "none" {
                output.remove("effort");
            } else {
                output.insert("effort".into(), json!(effort));
            }
            if output.is_empty() {
                extra.remove("output_config");
            }
            if auto {
                extra.remove("thinking");
            } else {
                extra.insert(
                    "thinking".into(),
                    json!({"type":if effort=="none" {"disabled"}else{"adaptive"}}),
                );
            }
        }
        _ => {
            if auto {
                extra.remove("reasoning_effort");
            } else {
                extra.insert("reasoning_effort".into(), json!(effort));
            }
        }
    }
    Ok(())
}
pub fn selection(paths: &AppPaths, backend: &[String]) -> Result<(String, String, bool)> {
    let value = current(paths, backend)?;
    Ok(selected(&value, backend))
}

pub(super) fn selected(value: &Value, backend: &[String]) -> (String, String, bool) {
    let effort = value["extra_body"]["reasoning"]["effort"]
        .as_str()
        .or_else(|| value["extra_body"]["reasoning_effort"].as_str())
        .or_else(|| value["extra_body"]["output_config"]["effort"].as_str())
        .unwrap_or(if value["extra_body"]["thinking"]["type"] == "disabled" {
            "none"
        } else {
            "auto"
        });
    let effort = if super::model_caps::direct_chat(value, backend) {
        match value["extra_body"]["thinking"]["type"].as_str() {
            Some("disabled") => "none",
            Some("enabled") if effort == "none" => "auto",
            _ => effort,
        }
    } else {
        effort
    };
    let model = option(backend, "--model")
        .or_else(|| option(backend, "-m"))
        .or_else(|| value["model"].as_str().map(str::to_owned))
        .or_else(|| std::env::var("API_MODEL").ok())
        .unwrap_or_default();
    (
        model,
        effort.into(),
        value["provider"]["completion"] == "plugin",
    )
}
pub fn status(paths: &AppPaths, backend: &[String]) -> Result<String> {
    let (model, effort, _) = selection(paths, backend)?;
    let model = if model.is_empty() {
        "(not configured)"
    } else {
        &model
    };
    let mut config = current(paths, backend)?;
    bind_config_budget(&mut config);
    let protocol = option(backend, "--protocol")
        .unwrap_or_else(|| config["protocol"].as_str().unwrap_or("openai").to_owned());
    let url = option(backend, "--base-url")
        .or_else(|| config["base_url"].as_str().map(str::to_owned))
        .or_else(|| std::env::var("API_BASE_URL").ok())
        .unwrap_or_default();
    let scope = budget_connection(&config["provider"], &protocol, &url);
    let cache_scope = super::model_caps::config_scope(&config, backend);
    let facts = super::model_caps::resolve(
        &mut config["budget"],
        &scope,
        model,
        cache_scope.as_deref(),
        &effort,
    )?;
    let connection = config["provider"]["managed_connection"]
        .as_str()
        .unwrap_or("direct");
    let policy = super::budget::policy(
        &json!({"policy":config["budget"],"budget_connection":scope,"model":model}),
    )?;
    let window = if policy["enabled"] == false {
        "disabled".to_owned()
    } else if let Some(window) = policy["context_window"].as_u64() {
        if facts["catalog_generation"].is_string() {
            format!(
                "{window} tokens (effective for this connection/model, including catalog limits)"
            )
        } else {
            format!("{window} tokens (configured for this connection/model)")
        }
    } else {
        "unknown (no window configured for this connection/model)".to_owned()
    };
    Ok(format!(
        "Model: {model}\nThinking effort: {effort}\nConnection: {connection}\nContext window: {window}\n/model MODEL [EFFORT] | /model effort LEVEL | /model status\nEffort values are provider/model-dependent; auto uses the provider default. No model request is sent by these commands."
    ))
}
pub fn change(
    paths: &AppPaths,
    backend: &mut Vec<String>,
    model: Option<&str>,
    effort: Option<&str>,
) -> Result<String> {
    let file = file(paths, backend);
    fs::create_dir_all(
        file.parent()
            .filter(|path| !path.as_os_str().is_empty())
            .unwrap_or_else(|| std::path::Path::new(".")),
    )?;
    ensure!(!file.is_symlink(), "Configuration cannot be a symlink");
    let _guard = state::Lock::acquire(&file.with_extension("lock"))?;
    let mut value = current(paths, backend)?;
    edit(&mut value, model, effort)?;
    if effort.is_some() && super::model_caps::direct_chat(&value, backend) {
        value["extra_body"]
            .as_object_mut()
            .unwrap()
            .remove("thinking");
    }
    let selected = if let Some(id) = model {
        id.to_owned()
    } else {
        selection(paths, backend)?.0
    };
    if !selected.is_empty() {
        let facts =
            super::model_caps::for_config(&value, backend, std::slice::from_ref(&selected))?;
        super::model_caps::check(&facts[&selected], effort, false, true)?;
    }
    if file.try_exists()? {
        state::atomic(
            &file.with_extension(format!("{}.backup.json", uuid::Uuid::new_v4())),
            &current(paths, backend)?,
        )?;
    }
    state::atomic(&file, &value)?;
    if model.is_some() {
        *backend = without(&without(backend, "--model"), "-m");
    }
    Ok(format!(
        "Saved model settings; applies to your next task.\n{}",
        status(paths, backend)?
    ))
}
pub fn command(args: &[&str], paths: &AppPaths, backend: &mut Vec<String>) -> Result<String> {
    match args {
        ["/model", "status"] => status(paths, backend),
        ["/model", "effort" | "thinking", effort] => change(paths, backend, None, Some(effort)),
        ["/model", model] => change(paths, backend, Some(model), None),
        ["/model", model, effort] => change(paths, backend, Some(model), Some(effort)),
        _ => bail!("Usage: /model [list|status|MODEL [EFFORT]|effort LEVEL]"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn deepseek_explicit_effort_replaces_conflicting_thinking_mode() {
        let root = tempfile::tempdir().unwrap();
        let paths = AppPaths {
            config_dir: root.path().to_owned(),
            data_dir: root.path().join("data"),
            cache_dir: root.path().join("cache"),
            runtime_dir: root.path().join("runtime"),
        };
        let url = "https://api.deepseek.com";
        state::atomic(&paths.config_dir.join("config.json"),&json!({"model":"fixture","protocol":"deepseek","base_url":url,"extra_body":{"thinking":{"type":"disabled"},"reasoning_effort":"high"}})).unwrap();
        assert_eq!(selection(&paths, &[]).unwrap().1, "none");
        for (level, mode) in [("high", "enabled"), ("none", "disabled"), ("auto", "")] {
            change(&paths, &mut vec![], None, Some(level)).unwrap();
            assert_eq!(selection(&paths, &[]).unwrap().1, level);
            let mut cfg = current(&paths, &[]).unwrap();
            crate::model_caps::apply_chat_thinking(
                &Value::Null,
                "deepseek",
                url,
                cfg["extra_body"].as_object_mut().unwrap(),
            );
            assert_eq!(
                cfg["extra_body"]["thinking"]["type"]
                    .as_str()
                    .unwrap_or_default(),
                mode
            );
        }
    }
    #[test]
    fn status_reports_effective_window_without_echoing_endpoint_or_credentials() {
        let root = tempfile::tempdir().unwrap();
        let paths = AppPaths {
            config_dir: root.path().to_owned(),
            data_dir: root.path().join("data"),
            cache_dir: root.path().join("cache"),
            runtime_dir: root.path().join("runtime"),
        };
        state::atomic(
            &paths.config_dir.join("config.json"),
            &json!({
                "model":"fixture","protocol":"responses","base_url":"https://example.invalid/v1",
                "api_key":"NOT_FOR_STATUS","budget":{"context_window":32000}
            }),
        )
        .unwrap();
        let original = status(&paths, &[]).unwrap();
        assert!(original.contains("Connection: direct"));
        assert!(original.contains("Context window: 32000 tokens (configured"));
        assert!(!original.contains("example.invalid") && !original.contains("NOT_FOR_STATUS"));
        let switched = status(&paths, &["--model".into(), "another".into()]).unwrap();
        assert!(switched.contains("Context window: unknown"));
    }
    #[test]
    fn legacy_budget_is_bound_to_the_original_connection_and_model() {
        let mut config = json!({"model":"large","protocol":"responses","provider":{"managed_connection":"chatgpt"},
            "budget":{"context_window":500000,"models":{"small":{"context_window":32000}}}});
        edit(&mut config, Some("unknown"), None).unwrap();
        let resolve = |connection, model| {
            crate::budget::policy(&json!({"policy":config["budget"],
            "budget_connection":connection,"model":model}))
            .unwrap()
        };
        assert_eq!(
            resolve("managed:chatgpt", "large")["context_window"],
            500000
        );
        assert_eq!(resolve("managed:chatgpt", "small")["context_window"], 32000);
        assert!(resolve("managed:chatgpt", "unknown")["context_window"].is_null());
        assert!(resolve("managed:claude", "large")["context_window"].is_null());
    }
    #[test]
    fn changes_are_atomic_backed_up_and_invalid_effort_preserves_config() {
        let root = tempfile::tempdir().unwrap();
        let paths = AppPaths {
            config_dir: root.path().join("config"),
            data_dir: root.path().join("data"),
            cache_dir: root.path().join("cache"),
            runtime_dir: root.path().join("runtime"),
        };
        fs::create_dir_all(&paths.config_dir).unwrap();
        let original = json!({"model":"old","protocol":"responses","provider":{"managed_connection":"chatgpt"},"max_tokens":1234,"api_key":"SYNTHETIC_ONLY","extra_body":{"text":{"verbosity":"low"}}});
        let file = paths.config_dir.join("config.json");
        state::atomic(&file, &original).unwrap();
        let mut backend = vec!["--model".into(), "override".into(), "-C".into(), ".".into()];
        assert!(change(&paths, &mut backend, Some("new"), Some("bogus")).is_err());
        assert_eq!(current(&paths, &backend).unwrap(), original);
        let output = change(&paths, &mut backend, Some("new"), Some("high")).unwrap();
        assert!(!output.contains("SYNTHETIC_ONLY"));
        assert_eq!(backend, vec!["-C", "."]);
        let value = current(&paths, &backend).unwrap();
        assert_eq!(value["model"], "new");
        assert_eq!(value["api_key"], "SYNTHETIC_ONLY");
        assert_eq!(value["provider"], original["provider"]);
        let backups: Vec<_> = fs::read_dir(&paths.config_dir)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().ends_with("backup.json"))
            .collect();
        assert_eq!(backups.len(), 1);
        assert_eq!(
            serde_json::from_slice::<Value>(&fs::read(backups[0].path()).unwrap()).unwrap(),
            original
        );
    }
    #[test]
    fn switches_model_and_effort_without_touching_connection_or_other_options() {
        let mut config = json!({"model":"old","protocol":"responses","provider":{"managed_connection":"chatgpt","exec":["private-helper"]},"max_tokens":65536,"extra_body":{"text":{"verbosity":"low"},"reasoning":{"summary":"auto"}}});
        let provider = config["provider"].clone();
        edit(&mut config, Some("new"), Some("high")).unwrap();
        assert_eq!(config["model"], "new");
        assert_eq!(
            config["extra_body"]["reasoning"],
            json!({"summary":"auto","effort":"high"})
        );
        assert_eq!(config["provider"], provider);
        assert_eq!(config["max_tokens"], 65536);
        edit(&mut config, Some("next"), None).unwrap();
        assert!(config["extra_body"]["reasoning"].get("effort").is_none());
        assert_eq!(config["extra_body"]["text"]["verbosity"], "low");
    }
    #[test]
    fn adapters_use_different_effort_fields_and_reject_invalid_input() {
        for (protocol, key) in [
            ("openai", "reasoning_effort"),
            ("deepseek", "reasoning_effort"),
        ] {
            let mut config = json!({"protocol":protocol});
            edit(&mut config, None, Some("low")).unwrap();
            assert_eq!(config["extra_body"][key], "low");
        }
        let mut config = json!({"protocol":"anthropic","extra_body":{"output_config":{"format":{"type":"json_schema"}}}});
        edit(&mut config, None, Some("high")).unwrap();
        assert_eq!(config["extra_body"]["output_config"]["effort"], "high");
        assert_eq!(config["extra_body"]["thinking"]["type"], "adaptive");
        assert!(
            config["extra_body"]["output_config"]
                .get("format")
                .is_some()
        );
        assert!(edit(&mut config, None, Some("bogus")).is_err());
        assert!(edit(&mut config, Some("bad\nmodel"), None).is_err());
    }
}
