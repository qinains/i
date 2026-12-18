//! Replaceable wire adapters. Credentials and HTTP execution belong to the host.
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
#[path = "provider_wire.rs"]
mod wire;
#[derive(Clone, Copy, PartialEq)]
enum Protocol {
    Openai,
    Anthropic,
}
fn field<'a>(value: &'a Value, name: &str) -> Result<&'a str> {
    super::text(value, name)
}

// Apply vendor conventions to the disposable wire copy, never the session log.
fn adapt_chat(kind: &str, body: &mut Value) {
    let fields = body.as_object_mut().expect("chat request object");
    if matches!(kind, "deepseek" | "mimo" | "kimi" | "kimi-global")
        && let Some(messages) = fields.get_mut("messages").and_then(Value::as_array_mut)
    {
        for msg in messages.iter_mut().filter(|m| m["role"] == "assistant") {
            let calls = msg["tool_calls"].as_array().is_some_and(|c| !c.is_empty());
            if calls && msg["content"].is_null() {
                msg["content"] = json!("");
            }
            if (calls || matches!(kind, "deepseek" | "mimo")) && msg["reasoning_content"].is_null()
            {
                msg["reasoning_content"] = json!("");
            }
        }
    }
    if !matches!(
        kind,
        "qwen" | "glm" | "zai" | "mimo" | "kimi" | "kimi-global" | "openrouter"
    ) {
        return;
    }
    let Some(Value::String(effort)) = fields.get("reasoning_effort") else {
        return;
    };
    let effort = effort.clone();
    fields.remove("reasoning_effort");
    if matches!(effort.as_str(), "auto" | "default") {
        return;
    }
    let enabled = effort != "none";
    match kind {
        "qwen" => {
            fields.entry("enable_thinking").or_insert(json!(enabled));
        }
        "openrouter" => {
            let options = fields.entry("reasoning").or_insert(json!({}));
            if let Some(options) = options.as_object_mut()
                && !options.contains_key("max_tokens")
            {
                options.entry("effort").or_insert(json!(effort));
            }
        }
        _ => {
            fields
                .entry("thinking")
                .or_insert(json!({"type": if enabled { "enabled" } else { "disabled" }}));
        }
    }
}

pub(crate) fn handle(event: &str, data: Value) -> Result<Value> {
    ensure!(data["version"] == 1, "unsupported provider contract");
    let kind = super::presets::canonical(field(&data, "protocol")?);
    let responses = matches!(kind, "responses" | "xai");
    let protocol = match kind {
        "openai" | "deepseek" | "responses" => Protocol::Openai,
        "bailian-plan" | "ark-plan" => Protocol::Anthropic,
        _ if super::presets::find(kind).is_some() => Protocol::Openai,
        "anthropic" => Protocol::Anthropic,
        _ => bail!("unknown provider adapter: {kind}"),
    };
    match event {
        "provider_prepare" => {
            for key in data["extra_body"]
                .as_object()
                .context("missing extra_body")?
                .keys()
            {
                ensure!(
                    !"model messages system tools tool_choice max_tokens stream input instructions \
                    max_output_tokens max_completion_tokens store previous_response_id conversation background"
                        .split_whitespace()
                        .any(|reserved| reserved == key),
                    "extra_body cannot override reserved field: {key}"
                );
            }
            let base = field(&data, "base_url")?;
            let base = if responses {
                base.trim_end_matches('/')
                    .strip_suffix("/responses")
                    .unwrap_or(base)
            } else {
                base
            };
            let history = data["history"].as_array().context("missing history")?;
            let max_tokens = data["max_tokens"].as_u64().context("missing max_tokens")?;
            // Built-ins grow on discovery; keep the existing wire prefix intact.
            let mut definitions = data["plugin_tools"]
                .as_array()
                .context("missing plugin tools")?
                .clone();
            definitions.extend(
                data["tools"]
                    .as_array()
                    .context("missing tools")?
                    .iter()
                    .map(|t| t["function"].clone()),
            );
            let mut body = wire::request_body(
                protocol,
                field(&data, "model")?,
                history,
                max_tokens,
                &definitions,
            )?;
            if protocol == Protocol::Openai
                && (data["use_max_tokens"] == true || !(responses || kind == "openai"))
            {
                body.as_object_mut()
                    .unwrap()
                    .remove("max_completion_tokens");
                body["max_tokens"] = json!(max_tokens);
            }
            if data["compact"] == true || definitions.is_empty() {
                body.as_object_mut().unwrap().remove("tools");
                body.as_object_mut().unwrap().remove("tool_choice");
            }
            body.as_object_mut().unwrap().extend(
                data["extra_body"]
                    .as_object()
                    .context("missing extra_body")?
                    .clone(),
            );
            if protocol == Protocol::Openai && !responses {
                adapt_chat(kind, &mut body);
            }
            let mut prepared = json!({"version":1,"url":wire::endpoint(base,protocol),"body":body,
                "headers":{},"auth":{"header":"authorization","prefix":"Bearer "}});
            if protocol == Protocol::Anthropic {
                prepared["headers"] = json!({"anthropic-version":"2023-06-01"});
                if kind == "anthropic" {
                    prepared["auth"] = json!({"header":"x-api-key","prefix":""});
                }
            } else if responses {
                let converted = super::responses::handle(
                    "before_request",
                    json!({"url":prepared["url"],
                    "body":prepared["body"],"history":history,"compact":data["compact"]}),
                )?;
                prepared["url"] = converted["url"].clone();
                prepared["body"] = converted["body"].clone();
                if kind == "xai" && data["extra_body"].get("include").is_none() {
                    prepared["body"].as_object_mut().unwrap().remove("include");
                }
            }
            Ok(prepared)
        }
        "provider_parse" => {
            let mut response = if responses {
                super::responses::handle("after_response", json!({"response":data["response"]}))?["response"].take()
            } else {
                wire::normalize_response(protocol, data["response"].clone())?
            };
            if protocol == Protocol::Openai && !responses {
                super::responses::restore_metadata(&mut response, &data["adapter_metadata"])?;
            }
            Ok(json!({"version":1,"response":response}))
        }
        _ => bail!("unknown provider event: {event}"),
    }
}
