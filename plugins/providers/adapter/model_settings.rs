//! Host-owned model settings. No credential export or generation requests.
use super::{option, paths::AppPaths, state, without};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    path::{Path, PathBuf},
};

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
pub(crate) fn base(paths: &AppPaths, backend: &[String]) -> Result<Value> {
    let file = file(paths, backend);
    let value = if file.try_exists()? {
        serde_json::from_slice(&state::read_bounded(&file, 1_000_000)?)?
    } else {
        json!({})
    };
    ensure!(value.is_object(), "Invalid model configuration");
    Ok(value)
}

pub use i_context_budget::compaction::Strategy;
pub mod scoped;

// Project files are untrusted. Only a soft compaction enum may be inherited;
// never load credentials, executable paths, prompts or permissions from here.
fn project_file(root: &Path) -> Result<PathBuf> {
    let dir = root.join(".i");
    let path = dir.join("context.json");
    ensure!(
        !dir.is_symlink() && !path.is_symlink(),
        "Invalid project context path"
    );
    Ok(path)
}

pub fn project_strategy(root: &Path) -> Result<Option<Strategy>> {
    let path = project_file(root)?;
    if !path.try_exists()? {
        return Ok(None);
    }
    ensure!(path.is_file(), "Invalid project context file");
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct ContextPolicy {
        strategy: Strategy,
    }
    let policy: ContextPolicy = serde_json::from_slice(&state::read_bounded(&path, 512)?)?;
    Ok(Some(policy.strategy))
}

pub fn set_project_strategy(root: &Path, choice: Option<Strategy>) -> Result<()> {
    let path = project_file(root)?;
    if choice.is_none() && !path.try_exists()? {
        return Ok(());
    }
    fs::create_dir_all(path.parent().unwrap())?;
    let lock = path.with_extension("lock");
    ensure!(!lock.is_symlink(), "Invalid project context lock");
    let _guard = state::Lock::acquire(&lock)?;
    project_strategy(root)?;
    if let Some(strategy) = choice {
        state::atomic(&path, &json!({"strategy":strategy}))?;
    } else if path.try_exists()? {
        fs::remove_file(path)?;
    }
    Ok(())
}

// Unlike model choices, the working-history policy follows the session
// across provider switches. Do not write it into a shared configuration.
fn context_file(dir: &Path, session: &Path) -> Result<PathBuf> {
    let folder = dir.join("session-contexts");
    ensure!(!folder.is_symlink(), "Invalid session context directory");
    let session = std::path::absolute(session)?;
    let id = Sha256::digest(session.as_os_str().as_encoded_bytes());
    let path = folder.join(format!("{id:x}.json"));
    ensure!(!path.is_symlink(), "Invalid session context file");
    Ok(path)
}

pub fn session_strategy(dir: &Path, session: &Path) -> Result<Option<Strategy>> {
    let path = context_file(dir, session)?;
    if !path.try_exists()? {
        return Ok(None);
    }
    Ok(Some(serde_json::from_slice(&state::read_bounded(
        &path, 128,
    )?)?))
}

pub fn set_session_strategy(dir: &Path, session: &Path, choice: Option<Strategy>) -> Result<()> {
    let path = context_file(dir, session)?;
    fs::create_dir_all(path.parent().unwrap())?;
    let _guard = state::Lock::acquire(&path.with_extension("lock"))?;
    if let Some(strategy) = choice {
        state::atomic(&path, &json!(strategy))?;
    } else if path.try_exists()? {
        fs::remove_file(path)?;
    }
    Ok(())
}

pub fn context_strategy(paths: &AppPaths, backend: &[String]) -> Result<Option<Strategy>> {
    let value = base(paths, backend)?;
    let budget = &value["budget"];
    ensure!(budget.is_null() || budget.is_object(), "Invalid budget");
    let policy = &budget["compaction"];
    ensure!(
        policy.is_null() || policy.is_object(),
        "Invalid compaction policy"
    );
    Ok(serde_json::from_value(policy["strategy"].clone())?)
}

pub fn set_context_strategy(
    paths: &AppPaths,
    backend: &[String],
    strategy: Option<Strategy>,
) -> Result<()> {
    let file = file(paths, backend);
    if let Some(parent) = file.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }
    ensure!(!file.is_symlink(), "Configuration cannot be a symlink");
    let lock = file.with_extension("lock");
    ensure!(lock != file, "Configuration conflicts with lock path");
    let _guard = state::Lock::acquire(&lock)?;
    // Never persist session model overrides or resolved provider defaults.
    let mut value = base(paths, backend)?;
    let budget = &mut value["budget"];
    ensure!(budget.is_null() || budget.is_object(), "Invalid budget");
    let policy = &mut budget["compaction"];
    ensure!(
        policy.is_null() || policy.is_object(),
        "Invalid compaction policy"
    );
    match strategy {
        Some(strategy) => policy["strategy"] = json!(strategy),
        None => {
            if policy
                .as_object_mut()
                .and_then(|p| p.remove("strategy"))
                .is_none()
            {
                return Ok(());
            }
            if policy == &json!({}) {
                budget.as_object_mut().unwrap().remove("compaction");
            }
            if budget == &json!({}) {
                value.as_object_mut().unwrap().remove("budget");
            }
        }
    }
    ensure!(
        serde_json::to_vec_pretty(&value)?.len() <= 1_000_000,
        "Configuration too large"
    );
    state::atomic(&file, &value)
}

// Keep credentials, endpoints and the session path out of the preference file.
fn preference(
    dir: &Path,
    session: &Path,
    provider: &Value,
    protocol: &str,
    url: &str,
) -> Result<PathBuf> {
    let session = std::path::absolute(session)?;
    let scope = (
        &provider["managed_connection"],
        &provider["exec"][2],
        protocol,
        url.trim_end_matches('/'),
    );
    let id = Sha256::new()
        .chain_update(session.as_os_str().as_encoded_bytes())
        .chain_update([0])
        .chain_update(serde_json::to_vec(&scope)?)
        .finalize();
    let folder = dir.join("session-models");
    ensure!(!folder.is_symlink(), "Invalid session model directory");
    Ok(folder.join(format!("{id:x}.json")))
}

pub fn current(paths: &AppPaths, backend: &[String]) -> Result<Value> {
    let mut value = base(paths, backend)?;
    if let Some(session) = option(backend, "--session") {
        let layers = scoped::Layers::load(
            &scoped::workspace(backend)?,
            Some(&paths.config_dir),
            Some(Path::new(&session)),
            &value,
            backend,
        )?;
        layers.apply(
            &mut value,
            backend,
            option(backend, "--model").is_none() && option(backend, "-m").is_none(),
        )?;
    }
    Ok(value)
}
pub fn edit(config: &mut Value, model: Option<&str>, effort: Option<&str>) -> Result<()> {
    if let Some(model) = model {
        ensure!(
            !model.is_empty() && model.len() <= 256 && !model.chars().any(char::is_control),
            "Invalid model ID"
        );
    }
    let effort = effort.unwrap_or("auto");
    ensure!(
        super::model_caps::valid_effort(effort),
        "Invalid effort ID; use 1–32 ASCII letters, digits, underscores or hyphens"
    );
    let protocol = config["protocol"].as_str().unwrap_or("openai").to_owned();
    use super::presets::compat::{Wire, policy};
    let wire = policy(&protocol, "")
        .context("Configure a supported provider protocol first")?
        .wire;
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
    match wire {
        Wire::Responses => {
            let reasoning = extra.entry("reasoning").or_insert(json!({}));
            let object = reasoning
                .as_object_mut()
                .context("reasoning must be an object")?;
            // Replace the wire form as well as the picker's effort shortcut.
            if let Some(experimental) = object
                .get_mut("experimental")
                .and_then(Value::as_object_mut)
                && experimental.remove("persistent").is_some()
                && experimental.is_empty()
            {
                object.remove("experimental");
            }
            if auto {
                object.remove("effort");
            } else {
                object.insert("effort".into(), json!(effort));
            }
            if object.is_empty() {
                extra.remove("reasoning");
            }
        }
        Wire::Messages => {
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
pub(super) fn effort_choices(facts: &Value, protocol: &str, fallback: &[&str]) -> Vec<String> {
    let mut choices = Vec::new();
    let advertised = facts["supported_reasoning_efforts"].as_array();
    let levels = advertised
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .chain(fallback.iter().copied().filter(|_| advertised.is_none()));
    for effort in std::iter::once("auto")
        .chain(levels)
        .chain((facts["can_disable_thinking"] == true).then_some("none"))
    {
        if effort != "default"
            && !choices.iter().any(|level| level == effort)
            && super::model_caps::check(facts, Some(effort), false, true).is_ok()
            && edit(&mut json!({"protocol":protocol}), None, Some(effort)).is_ok()
        {
            choices.push(effort.to_owned());
        }
    }
    choices
}

pub fn selection(paths: &AppPaths, backend: &[String]) -> Result<(String, String, bool)> {
    let value = current(paths, backend)?;
    Ok(selected(&value, backend))
}

pub(super) fn selected(value: &Value, backend: &[String]) -> (String, String, bool) {
    let reasoning = &value["extra_body"]["reasoning"];
    let effort = reasoning["effort"]
        .as_str()
        .or_else(|| {
            (reasoning["experimental"]["persistent"]["deadline"] == "24h").then_some("persistent")
        })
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
        option(backend, "--effort").unwrap_or_else(|| effort.into()),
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
        "Model: {model}\nThinking effort: {effort}\nConnection: {connection}\nContext window: {window}\n/model MODEL [EFFORT] | /model status\nEffort values are provider/model-dependent; auto uses the provider default. No model request is sent by these commands."
    ))
}
pub fn change(
    paths: &AppPaths,
    backend: &mut Vec<String>,
    model: Option<&str>,
    effort: Option<&str>,
) -> Result<String> {
    if let Some(session) = option(backend, "--session") {
        let mut value = base(paths, backend)?;
        let (protocol, url) = super::model_caps::endpoint(&value, backend);
        let file = preference(
            &paths.config_dir,
            Path::new(&session),
            &value["provider"],
            &protocol,
            &url,
        )?;
        let selected = match model {
            Some(id) => id.to_owned(),
            None => selection(paths, backend)?.0,
        };
        bind_config_budget(&mut value);
        value["protocol"] = json!(protocol);
        edit(&mut value, Some(&selected), effort)?;
        let facts =
            super::model_caps::for_config(&value, backend, std::slice::from_ref(&selected))?;
        super::model_caps::check(&facts[&selected], effort, false, true)?;
        fs::create_dir_all(file.parent().unwrap())?;
        let _guard = state::Lock::acquire(&file.with_extension("lock"))?;
        ensure!(!file.is_symlink(), "Invalid session model file");
        state::atomic(
            &file,
            &json!({"model":selected,"effort":effort.unwrap_or("auto")}),
        )?;
        *backend = without(&without(&without(backend, "--model"), "-m"), "--effort");
        return Ok(format!(
            "Saved for this session only · applies next turn.\n{}",
            status(paths, backend)?
        ));
    }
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
        *backend = without(&without(&without(backend, "--model"), "-m"), "--effort");
    }
    Ok(format!(
        "Saved model settings; applies to your next task.\n{}",
        status(paths, backend)?
    ))
}
pub fn command(args: &[&str], paths: &AppPaths, backend: &mut Vec<String>) -> Result<String> {
    match args {
        ["/model", "status"] => status(paths, backend),
        ["/model", "list"] => bail!("Use /model to open the model picker."),
        ["/model", "effort" | "thinking", ..] => {
            bail!("Use /model to select a model and its thinking effort.")
        }
        ["/model", model] => change(paths, backend, Some(model), None),
        ["/model", model, effort] => change(paths, backend, Some(model), Some(effort)),
        _ => bail!("Usage: /model [status|MODEL [EFFORT]]"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn responses_effort_switch_replaces_the_wire_deadline_without_losing_other_settings()
    -> Result<()> {
        let mut config = json!({"protocol":"responses","model":"gpt-6.3-astra","extra_body":{
            "reasoning":{"summary":"auto","experimental":{"persistent":{"deadline":"24h"},"other":true}},
            "text":{"verbosity":"low"}
        }});
        assert_eq!(selected(&config, &[]).1, "persistent");
        for effort in ["auto", "high", "persistent", "default"] {
            let mut edited = config.clone();
            edit(&mut edited, None, Some(effort))?;
            let mut expected = json!({"reasoning":{"summary":"auto","experimental":{"other":true}},"text":{"verbosity":"low"}});
            if !matches!(effort, "auto" | "default") {
                expected["reasoning"]["effort"] = json!(effort);
            }
            assert_eq!(edited["extra_body"], expected);
        }
        config["extra_body"] =
            json!({"reasoning":{"experimental":{"persistent":{"deadline":"24h"}}}});
        edit(&mut config, None, Some("auto"))?;
        assert_eq!(config["extra_body"], json!({}));
        assert_eq!(selected(&config, &[]).1, "auto");
        Ok(())
    }

    #[test]
    fn responses_session_auto_overrides_persistent_without_rewriting_the_user_config() -> Result<()>
    {
        let root = tempfile::tempdir()?;
        let paths = AppPaths {
            config_dir: root.path().to_owned(),
            data_dir: root.path().join("data"),
            cache_dir: root.path().join("cache"),
            runtime_dir: root.path().join("runtime"),
        };
        let config = paths.config_dir.join("config.json");
        let original = json!({"protocol":"responses","model":"gpt-6.3-astra",
            "extra_body":{"reasoning":{"experimental":{"persistent":{"deadline":"24h"}}}}});
        state::atomic(&config, &original)?;
        let mut flags = vec![
            "--session".into(),
            root.path().join("test.json").display().to_string(),
        ];
        command(&["/model", "gpt-6.3-astra", "auto"], &paths, &mut flags)?;
        assert_eq!(current(&paths, &flags)?["extra_body"], json!({}));
        assert_eq!(selection(&paths, &flags)?.1, "auto");
        assert_eq!(
            serde_json::from_slice::<Value>(&fs::read(config)?)?,
            original
        );
        assert_eq!(selection(&paths, &[])?.1, "persistent");
        Ok(())
    }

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
    fn project_context_is_opt_in_and_never_loads_other_configuration() -> Result<()> {
        let root = tempfile::tempdir()?;
        let dir = root.path();
        assert_eq!(project_strategy(dir)?, None);
        assert!(!dir.join(".i").exists());
        set_project_strategy(dir, Some(Strategy::Adaptive))?;
        assert_eq!(project_strategy(dir)?, Some(Strategy::Adaptive));
        set_project_strategy(dir, None)?;
        assert_eq!(project_strategy(dir)?, None);
        let file = dir.join(".i/context.json");
        fs::write(&file, r#"{"strategy":"model-managed","provider":{}}"#)?;
        assert!(project_strategy(dir).is_err());
        assert!(set_project_strategy(dir, None).is_err());
        assert!(file.exists());
        Ok(())
    }

    #[test]
    fn session_context_is_independent_and_reset_inherits_the_user_policy() -> Result<()> {
        let root = tempfile::tempdir()?;
        let paths = AppPaths {
            config_dir: root.path().join("config"),
            data_dir: root.path().join("data"),
            cache_dir: root.path().join("cache"),
            runtime_dir: root.path().join("runtime"),
        };
        let dir = &paths.config_dir;
        let a = root.path().join("one/session.json");
        let b = root.path().join("two/session.json");
        set_context_strategy(&paths, &[], Some(Strategy::Adaptive))?;
        set_session_strategy(dir, &a, Some(Strategy::ModelManaged))?;
        assert_eq!(session_strategy(dir, &a)?, Some(Strategy::ModelManaged));
        assert_eq!(session_strategy(dir, &b)?, None);
        assert_eq!(context_strategy(&paths, &[])?, Some(Strategy::Adaptive));
        set_session_strategy(dir, &a, None)?;
        assert_eq!(session_strategy(dir, &a)?, None);
        assert_eq!(context_strategy(&paths, &[])?, Some(Strategy::Adaptive));
        Ok(())
    }

    #[test]
    fn context_strategy_preserves_provider_budget_and_session_overrides() {
        let root = tempfile::tempdir().unwrap();
        let paths = AppPaths {
            config_dir: root.path().join("config"),
            data_dir: root.path().join("data"),
            cache_dir: root.path().join("cache"),
            runtime_dir: root.path().join("runtime"),
        };
        let path = root.path().join("custom.json");
        let flags = vec![
            "--config".into(),
            path.display().to_string(),
            "--session".into(),
            "demo".into(),
            "--model".into(),
            "override".into(),
        ];
        let original = json!({"model":"default","budget":{"enabled":true,"connections":{},"compaction":{"summary_model":"small"}}});
        state::atomic(&path, &original).unwrap();
        for choice in [Some(Strategy::ModelManaged), Some(Strategy::Adaptive), None] {
            set_context_strategy(&paths, &flags, choice).unwrap();
            assert_eq!(context_strategy(&paths, &flags).unwrap(), choice);
        }
        assert_eq!(base(&paths, &flags).unwrap(), original);
        assert!(!paths.config_dir.exists());
        set_context_strategy(&paths, &[], Some(Strategy::ModelManaged)).unwrap();
        assert_eq!(
            base(&paths, &[]).unwrap(),
            json!({"budget":{"compaction":{"strategy":"model-managed"}}})
        );
        set_context_strategy(&paths, &[], None).unwrap();
        assert_eq!(base(&paths, &[]).unwrap(), json!({}));
        state::atomic(&path, &json!({"budget":42})).unwrap();
        assert!(set_context_strategy(&paths, &flags, None).is_err());
        assert_eq!(base(&paths, &flags).unwrap()["budget"], 42);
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
        assert!(change(&paths, &mut backend, Some("new"), Some("bad effort")).is_err());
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
        assert!(edit(&mut config, None, Some("bad effort")).is_err());
        assert!(edit(&mut config, Some("bad\nmodel"), None).is_err());
    }
}
