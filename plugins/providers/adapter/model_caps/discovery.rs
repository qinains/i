use super::{remember, report};
use crate::{connections, model_settings, option, paths::AppPaths, proxy};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{io::Read, time::Duration};

pub(crate) fn endpoint(config: &Value, backend: &[String]) -> (String, String) {
    let protocol = option(backend, "--protocol")
        .or_else(|| config["protocol"].as_str().map(str::to_owned))
        .unwrap_or_else(|| "openai".to_owned());
    let url = option(backend, "--base-url")
        .or_else(|| config["base_url"].as_str().map(str::to_owned))
        .or_else(|| std::env::var("API_BASE_URL").ok())
        .unwrap_or_default();
    (protocol, url)
}

fn public_router(protocol: &str, url: &str) -> bool {
    protocol == "openrouter" && url.trim_end_matches('/') == "https://openrouter.ai/api/v1"
}

pub(super) fn official_chat(protocol: &str, url: &str) -> bool {
    matches!(protocol, "openai" | "deepseek")
        && matches!(
            url.trim_end_matches('/'),
            "https://api.deepseek.com"
                | "https://api.deepseek.com/v1"
                | "https://api.deepseek.com/chat/completions"
                | "https://api.deepseek.com/v1/chat/completions"
        )
}

pub(crate) fn direct_chat(config: &Value, backend: &[String]) -> bool {
    let (protocol, url) = endpoint(config, backend);
    official_chat(&protocol, &url)
        && config["provider"]["managed_connection"].is_null()
        && config["provider"]["completion"].is_null()
}

// Derive the wire-only switch at the final destination; never persist it in a
// configuration that may be reused with a different --base-url.
pub fn apply_chat_thinking(
    provider: &Value,
    protocol: &str,
    url: &str,
    extra: &mut serde_json::Map<String, Value>,
) {
    if !official_chat(protocol, url)
        || !provider["managed_connection"].is_null()
        || !provider["completion"].is_null()
    {
        return;
    }
    if let Some(thinking) = extra.get("thinking") {
        if thinking["type"] == "disabled"
            && extra.get("reasoning_effort").is_some_and(|e| e != "none")
            || thinking["type"] == "enabled"
                && extra.get("reasoning_effort").is_some_and(|e| e == "none")
        {
            extra.remove("reasoning_effort");
        }
        return;
    }
    let mode = match extra.get("reasoning_effort").and_then(Value::as_str) {
        None | Some("" | "auto" | "default") => return,
        Some("none") => "disabled",
        Some(_) => "enabled",
    };
    extra.insert("thinking".into(), json!({"type":mode}));
}

// Keep this lookup in sync with the native runner. Validate the destination
// before looking up any key, including credentials stored by deployment.
pub(crate) fn deepseek_key(config: &Value, backend: &[String]) -> Result<String> {
    let (protocol, url) = endpoint(config, backend);
    ensure!(
        official_chat(&protocol, &url)
            && config["provider"]["completion"].is_null()
            && config["provider"]["managed_connection"].is_null(),
        "only the official DeepSeek Chat API supports direct catalog checks"
    );
    let name = option(backend, "--api-key-env")
        .or_else(|| config["api_key_env"].as_str().map(str::to_owned))
        .unwrap_or_else(|| "API_KEY".into());
    let key = option(backend, "--api-key")
        .or_else(|| config["api_key"].as_str().map(str::to_owned))
        .or_else(|| std::env::var(&name).ok())
        .unwrap_or_default();
    let key = crate::deployment_key(&name, key)?;
    ensure!(
        !key.is_empty() && key.bytes().all(|b| b.is_ascii_graphic()),
        "missing or invalid DeepSeek API key"
    );
    Ok(key)
}

/// An opaque per-account, per-endpoint cache key. Model IDs are separate
/// entries because a single safe catalogue request covers the whole account.
pub fn scope(provider: &Value, protocol: &str, url: &str, key: &str) -> Option<String> {
    let account = match provider["managed_connection"].as_str() {
        Some("chatgpt") if provider["exec"][2].is_string() => {
            crate::managed_budget_identity(provider)?
        }
        // The Claude helper has one profile per isolated login directory.
        Some("claude") => provider["exec"][2]
            .as_str()
            .filter(|s| !s.is_empty())?
            .to_owned(),
        None if provider["completion"].is_null() && public_router(protocol, url) => "public".into(),
        None if provider["completion"].is_null()
            && official_chat(protocol, url)
            && !key.is_empty() =>
        {
            format!("{:x}", Sha256::digest(key.as_bytes()))
        }
        _ => return None,
    };
    Some(crate::context::digest(&json!([
        "catalog-v2",
        provider["managed_connection"],
        protocol,
        url.trim_end_matches('/'),
        account
    ])))
}

pub fn config_scope(config: &Value, backend: &[String]) -> Option<String> {
    let (protocol, url) = endpoint(config, backend);
    let provider = &config["provider"];
    let key = if provider["managed_connection"].is_null() && !public_router(&protocol, &url) {
        deepseek_key(config, backend).ok()?
    } else {
        String::new()
    };
    scope(provider, &protocol, &url, &key)
}

fn client_config(config: &Value) -> Result<ureq::config::Config> {
    let routing = match config["proxy"].as_str() {
        None => proxy::snapshot("model")?,
        Some("") => proxy::Setting::Direct,
        Some(url) => proxy::Setting::Url(url.to_owned()),
    };
    let proxy = routing
        .download_proxy()
        .map_err(|_| anyhow::anyhow!("invalid model proxy"))?;
    Ok(ureq::Agent::config_builder()
        .proxy(proxy)
        .https_only(true)
        .max_redirects(0)
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(15)))
        .timeout_connect(Some(Duration::from_secs(5)))
        .timeout_resolve(Some(Duration::from_secs(5)))
        .tls_config(
            ureq::tls::TlsConfig::builder()
                .provider(ureq::tls::TlsProvider::NativeTls)
                .root_certs(ureq::tls::RootCerts::PlatformVerifier)
                .build(),
        )
        .build())
}

fn direct_catalog(config: &Value, key: Option<&str>) -> Result<Value> {
    let agent = ureq::Agent::new_with_config(client_config(config)?);
    let request = match key {
        Some(key) => agent
            .get("https://api.deepseek.com/models")
            .header("Authorization", format!("Bearer {key}")),
        None => agent.get("https://openrouter.ai/api/v1/models"),
    };
    let mut response = request
        .call()
        .map_err(|_| anyhow::anyhow!("Model catalog unavailable; check network/proxy"))?;
    ensure!(
        response.status().is_success(),
        "Model catalog unavailable (HTTP {})",
        response.status().as_u16()
    );
    let mut bytes = Vec::new();
    response
        .body_mut()
        .as_reader()
        .take(8_000_001)
        .read_to_end(&mut bytes)
        .map_err(|_| anyhow::anyhow!("interrupted model catalog response"))?;
    ensure!(bytes.len() <= 8_000_000, "model catalog exceeds limit");
    serde_json::from_slice(&bytes).map_err(|_| anyhow::anyhow!("invalid model catalog"))
}

/// Metadata-only, never an inference request. Recheck the identity after I/O,
/// before publishing anything for new tasks.
pub fn refresh(paths: &AppPaths, backend: &[String]) -> Result<Value> {
    let config = model_settings::current(paths, backend)?;
    let model = model_settings::selected(&config, backend).0;
    let provider = &config["provider"];
    let (protocol, url) = endpoint(&config, backend);
    let router = public_router(&protocol, &url);
    let key = if provider["managed_connection"].is_null() && !router {
        super::deepseek_key(&config, backend)?
    } else {
        String::new()
    };
    let selected = scope(provider, &protocol, &url, &key)
        .context("could not identify the active model account")?;
    let data = if provider["managed_connection"].is_string() {
        connections::managed_catalog(paths, provider)?
    } else {
        direct_catalog(&config, (!router).then_some(key.as_str()))?
    };
    let current = model_settings::current(paths, backend)?;
    ensure!(
        config_scope(&current, backend).as_ref() == Some(&selected)
            && model_settings::selected(&current, backend).0 == model,
        "model connection changed during catalog check; retry"
    );
    remember(paths, &selected, &data)?;
    Ok(report(paths, &selected, &model))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn thinking_switch_is_only_derived_for_direct_official_chat() {
        let official = "https://api.deepseek.com/v1/chat/completions";
        for protocol in ["openai", "deepseek"] {
            for (effort, expected) in [
                ("low", "enabled"),
                ("high", "enabled"),
                ("max", "enabled"),
                ("none", "disabled"),
            ] {
                let mut policy = json!({"reasoning_effort":effort});
                apply_chat_thinking(
                    &Value::Null,
                    protocol,
                    official,
                    policy.as_object_mut().unwrap(),
                );
                let prepared = crate::providers::adapter::provider::handle(
                    "provider_prepare",
                    json!({"version":1,"protocol":protocol,"base_url":official,
                          "model":"test","history":[],"max_tokens":64,"tools":[],
                          "plugin_tools":[],"extra_body":policy}),
                )
                .unwrap();
                assert_eq!(prepared["url"], official);
                assert_eq!(prepared["body"]["reasoning_effort"], effort);
                assert_eq!(prepared["body"]["thinking"]["type"], expected);
            }
        }
        for (provider, protocol, url) in [
            (Value::Null, "anthropic", official),
            (Value::Null, "responses", official),
            (
                Value::Null,
                "deepseek",
                "https://api.deepseek.com.example.org",
            ),
            (json!({"completion":"plugin"}), "openai", official),
            (json!({"managed_connection":"chatgpt"}), "openai", official),
        ] {
            let mut policy = json!({"reasoning_effort":"none"});
            apply_chat_thinking(&provider, protocol, url, policy.as_object_mut().unwrap());
            assert!(policy.get("thinking").is_none());
        }
        for policy in [
            json!({}),
            json!({"reasoning_effort":"auto"}),
            json!({"thinking":{"type":"disabled"}}),
        ] {
            let mut effective = policy.clone();
            apply_chat_thinking(
                &Value::Null,
                "deepseek",
                official,
                effective.as_object_mut().unwrap(),
            );
            assert_eq!(policy, effective);
        }
    }

    #[test]
    fn direct_scope_binds_effective_protocol_key_and_endpoint() {
        let config = json!({"protocol":"deepseek","base_url":"https://api.deepseek.com/","api_key":"test-key"});
        let scope_id = config_scope(&config, &[]).unwrap();
        assert_eq!(
            scope(
                &Value::Null,
                "deepseek",
                "https://api.deepseek.com",
                "test-key"
            )
            .unwrap(),
            scope_id
        );
        assert_eq!(scope_id.len(), 64);
        for (flag, value) in [
            ("--api-key", "other"),
            ("--protocol", "openai"),
            ("--base-url", "https://api.deepseek.com/v1"),
        ] {
            let different = config_scope(&config, &[flag.into(), value.into()]).unwrap();
            assert_ne!(scope_id, different);
        }
        for url in [
            "http://api.deepseek.com",
            "https://api.deepseek.com.example.org",
            "https://api.deepseek.com@other.invalid",
            "https://api.deepseek.com?token=other",
            "https://api.deepseek.com/path",
            "https://api.deepseek.com:8443",
        ] {
            let args = ["--base-url".to_owned(), url.to_owned()];
            assert!(config_scope(&config, &args).is_none());
            assert!(deepseek_key(&config, &args).is_err());
        }
        assert!(deepseek_key(&config, &["--protocol".into(), "anthropic".into()]).is_err());
        assert!(deepseek_key(&config, &["--api-key".into(), "value\r\nheader".into()]).is_err());
        let client = client_config(&json!({"proxy":""})).unwrap();
        assert_eq!(client.max_redirects(), 0);
        assert!(client.https_only());
    }
}
