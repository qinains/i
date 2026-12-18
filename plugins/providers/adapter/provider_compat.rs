use super::super::presets::compat::{Effort, Policy, Replay, Wire};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

// Allocate only on the disposable wire copy. Reserve even valid IDs that
// occur later, including result IDs, so a new ID cannot bind an orphan.
fn short_ids(messages: &mut [Value]) {
    let mut used = HashSet::new();
    for message in messages.iter() {
        for id in message["tool_calls"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|c| &c["id"])
            .chain([&message["tool_call_id"]])
        {
            if let Some(s) = id.as_str() {
                used.insert(s.to_owned());
            }
        }
    }
    let mut aliases = HashMap::new();
    let mut next = 0u64;
    let mut rewrite = |id: &mut Value| {
        let Some(old) = id.as_str() else { return };
        if old.is_empty() || old.len() == 9 && old.bytes().all(|b| b.is_ascii_alphanumeric()) {
            return;
        }
        let alias = aliases.entry(old.to_owned()).or_insert_with(|| {
            loop {
                let id = format!("{next:09}");
                next += 1;
                if used.insert(id.clone()) {
                    break id;
                }
            }
        });
        *id = json!(alias);
    };
    for message in messages {
        if message["role"] == "assistant" {
            for call in message
                .get_mut("tool_calls")
                .and_then(Value::as_array_mut)
                .into_iter()
                .flatten()
            {
                if let Some(id) = call.get_mut("id") {
                    rewrite(id)
                }
            }
        } else if message["role"] == "tool"
            && let Some(id) = message.get_mut("tool_call_id")
        {
            rewrite(id);
        }
    }
}

fn replay(mode: Replay, messages: &mut [Value]) {
    match mode {
        Replay::Native => return,
        Replay::ShortIds => return short_ids(messages),
        _ => {}
    }
    for msg in messages.iter_mut().filter(|m| m["role"] == "assistant") {
        if mode == Replay::Strict {
            msg.as_object_mut().unwrap().remove("reasoning_content");
            continue;
        }
        let calls = msg["tool_calls"].as_array().is_some_and(|c| !c.is_empty());
        if calls && msg["content"].is_null() {
            msg["content"] = json!("");
        }
        if (calls || mode == Replay::All) && msg["reasoning_content"].is_null() {
            msg["reasoning_content"] = json!("");
        }
    }
}

pub(super) fn adapt(policy: &Policy, body: &mut Value) {
    let fields = body.as_object_mut().expect("chat request object");
    if policy.wire == Wire::Chat
        && let Some(Value::Array(messages)) = fields.get_mut("messages")
    {
        replay(policy.replay, messages);
    }
    use Effort::*;
    if policy.effort == Native {
        return;
    }
    let nested = policy.wire == Wire::Responses;
    let key = if nested { "effort" } else { "reasoning_effort" };
    let options = if nested {
        let Some(Value::Object(obj)) = fields.get_mut("reasoning") else {
            return;
        };
        obj.remove("summary");
        obj
    } else {
        &mut *fields
    };
    let raw = options.remove(key);
    if let Some(Value::String(effort)) = raw
        && !matches!(effort.as_str(), "auto" | "default")
    {
        let enabled = effort != "none";
        match policy.effort {
            Qwen => {
                options.entry("enable_thinking").or_insert(json!(enabled));
            }
            Toggle => {
                options
                    .entry("thinking")
                    .or_insert(json!({"type":if enabled {"enabled"}else{"disabled"}}));
            }
            Router => {
                if let Some(obj) = options
                    .entry("reasoning")
                    .or_insert(json!({}))
                    .as_object_mut()
                    && !obj.contains_key("max_tokens")
                    && !obj.contains_key("enabled")
                {
                    obj.entry("effort").or_insert(json!(effort));
                }
            }
            Omit | Native => {}
            _ => {
                let value = match (policy.effort, effort.as_str()) {
                    (DefaultOrNone, _) if enabled => "default",
                    (Required | Extended, "none") | (_, "minimal") => "low",
                    (Extended, "max" | "xhigh") => "xhigh",
                    (_, "max" | "xhigh") => "high",
                    (_, s) => s,
                };
                options.insert(key.into(), json!(value));
            }
        }
    }
    if nested && options.is_empty() {
        fields.remove("reasoning");
    }
}
