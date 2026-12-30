use crate::claude::{self, ClaudeAuth};
use crate::{inference, Auth};
use anyhow::{anyhow, bail, Result};
use serde_json::{json, Value};
use std::collections::HashSet;

#[derive(Clone)]
pub enum Backend {
    Chatgpt(Auth),
    Claude(ClaudeAuth),
}

// A domain-separated digest from the host, never a path or a raw header.
fn affinity(data: &Value) -> (Option<uuid::Uuid>, Option<uuid::Uuid>) {
    let Some(scope) = data["cache_scope"].as_str().filter(|s| {
        s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()) && data["compact"] != true
    }) else {
        return (None, None);
    };
    let mut bytes = u128::from_str_radix(&scope[..32], 16)
        .unwrap()
        .to_be_bytes();
    bytes[6] = (bytes[6] & 15) | 0x80;
    bytes[8] = (bytes[8] & 63) | 0x80;
    let id = Some(uuid::Uuid::from_bytes(bytes));
    match data["cache_mode"].as_str() {
        Some("key") => (id, None),
        Some("header") => (None, id),
        Some("both") => (id, id),
        _ => (None, None),
    }
}

impl Backend {
    pub fn at(claude: bool, root: std::path::PathBuf) -> Result<Self> {
        if claude {
            Ok(Self::Claude(ClaudeAuth::at(root)?))
        } else {
            Ok(Self::Chatgpt(Auth::at(root)?))
        }
    }
    pub fn chatgpt() -> Result<Self> {
        Ok(Self::Chatgpt(Auth::new()?))
    }
    pub fn claude() -> Result<Self> {
        Ok(Self::Claude(ClaudeAuth::new()?))
    }
    pub fn manifest(&self) -> Value {
        match self {
            Self::Chatgpt(_) => {
                json!({"format_version":1,"kind":"connection","id":"openai.chatgpt","name":"ChatGPT","protocol":"responses"})
            }
            Self::Claude(_) => {
                json!({"format_version":1,"kind":"connection","id":"anthropic.claude","name":"Claude Console (API billing, not Pro/Max)","protocol":"anthropic"})
            }
        }
    }
    pub async fn status(&self) -> Result<Value> {
        match self {
            Self::Chatgpt(a) => Ok(serde_json::to_value(a.status().await?)?),
            Self::Claude(a) => a.status().await,
        }
    }
    pub async fn models(&self) -> Result<Value> {
        match self {
            Self::Chatgpt(a) => a.models().await,
            Self::Claude(a) => a.models().await,
        }
    }
    pub async fn login(&self, account: Option<&str>) -> Result<Value> {
        match self {
            Self::Chatgpt(a) => Ok(serde_json::to_value(a.login(account).await?)?),
            Self::Claude(a) => a.login(account).await,
        }
    }
    pub async fn select(&self, id: &str) -> Result<Value> {
        match self {
            Self::Chatgpt(a) => {
                a.select(id).await?;
                Ok(json!({"active":id}))
            }
            Self::Claude(a) => a.select(id).await,
        }
    }
    pub async fn logout(&self, account: Option<&str>) -> Result<Value> {
        match self {
            Self::Chatgpt(a) => Ok(
                json!({"signed_out":true,"remote_revocation_confirmed":a.logout(account).await?}),
            ),
            Self::Claude(a) => a.logout(account).await,
        }
    }
    pub async fn response(&self, body: Value) -> Result<reqwest::Response> {
        match self {
            Self::Chatgpt(a) => inference::response(a, body).await,
            Self::Claude(a) => a.response(body).await,
        }
    }
    pub async fn complete(
        &self,
        data: Value,
        prefix: &mut InputPrefix,
    ) -> Result<(Value, Option<i_context_budget::request_audit::Shape>)> {
        match self {
            Self::Chatgpt(a) => {
                let host_retries_signing_keys = data["host_retries_signing_keys"] == true;
                let audit = data["request_audit"] == true;
                let (cache_key, session_id) = affinity(&data);
                let mut body = prefix.body(data).map_err(|_| {
                    inference::SafeDiagnostic::stage(
                        "request preparation",
                        "unsupported input/history or tool schema",
                    )
                })?;
                if let Some(key) = cache_key {
                    body["prompt_cache_key"] = json!(key.to_string());
                }
                inference::complete_audited(a, body, host_retries_signing_keys, audit, session_id)
                    .await
            }
            Self::Claude(a) => {
                let body = claude::messages_body(data)?;
                Ok((a.complete(body).await?, None))
            }
        }
    }

    pub fn status_slots(&self, response: &Value) -> Value {
        match self {
            Self::Chatgpt(_) => {
                let usage = &response["usage"];
                json!([{
                    "id":"input_cache", "label":"Cache",
                    "numerator":usage["prompt_tokens_details"]["cached_tokens"].as_u64(),
                    "denominator":usage["prompt_tokens"].as_u64(),
                }])
            }
            Self::Claude(_) => json!([]),
        }
    }
}

pub fn field<'a>(value: &'a Value, name: &str) -> Result<&'a str> {
    value
        .get(name)
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("Invalid connection request"))
}

pub fn definitions(data: &Value) -> Result<Vec<Value>> {
    let mut result = Vec::new();
    let mut names = HashSet::new();
    // Keep deferred built-ins at the tail, as in the provider adapter.
    for key in ["plugin_tools", "tools"] {
        if let Some(raw) = data.get(key) {
            for tool in raw
                .as_array()
                .ok_or_else(|| anyhow!("Invalid connection tools"))?
            {
                let function = tool.get("function").unwrap_or(tool);
                let name = field(function, "name")?;
                if tool.get("type").is_some_and(|t| t != "function")
                    || name.is_empty()
                    || !names.insert(name.to_owned())
                {
                    bail!("Invalid connection tools");
                }
                result.push(json!({"type":"function","name":name,"description":function.get("description").cloned().unwrap_or(json!("")),"parameters":function.get("parameters").cloned().unwrap_or(json!({"type":"object","properties":{}})),"strict":false}));
            }
        }
    }
    if result.len() > 256 {
        bail!("Too many connection tools");
    }
    Ok(result)
}

pub fn calls(message: &Value) -> Result<Vec<Value>> {
    let mut seen = HashSet::new();
    let mut result = Vec::new();
    if let Some(raw) = message.get("tool_calls").filter(|v| !v.is_null()) {
        for call in raw
            .as_array()
            .ok_or_else(|| anyhow!("Invalid tool history"))?
        {
            let id = field(call, "id")?;
            let function = call
                .get("function")
                .ok_or_else(|| anyhow!("Invalid tool history"))?;
            let name = field(function, "name")?;
            let arguments = field(function, "arguments")?;
            if id.is_empty()
                || name.is_empty()
                || !seen.insert(id)
                || !serde_json::from_str::<Value>(arguments)
                    .map_err(|_| anyhow!("Invalid tool history"))?
                    .is_object()
            {
                bail!("Invalid tool history");
            }
            result.push(
                json!({"id":id,"type":"function","function":{"name":name,"arguments":arguments}}),
            );
        }
    }
    Ok(result)
}

fn parts(content: &Value, assistant: bool) -> Result<Vec<Value>> {
    if content.is_null() {
        return Ok(vec![]);
    }
    if let Some(text) = content.as_str() {
        return Ok(vec![json!({"type":"input_text","text":text})]);
    }
    let mut output = Vec::new();
    for part in content
        .as_array()
        .ok_or_else(|| anyhow!("Invalid message content"))?
    {
        match field(part, "type")? {
            "text" => output.push(json!({"type":"input_text","text":field(part,"text")?})),
            "image_url" if !assistant => output
                .push(json!({"type":"input_image","image_url":field(&part["image_url"],"url")?})),
            _ => bail!("Unsupported ChatGPT message content"),
        }
    }
    Ok(output)
}

#[cfg(test)]
fn responses_body(data: Value) -> Result<Value> {
    InputPrefix::default().body(data)
}

#[derive(Default)]
pub struct InputPrefix {
    rows: Vec<(Value, Vec<Value>, usize)>,
    #[cfg(test)]
    reused: usize,
}

impl InputPrefix {
    fn body(&mut self, data: Value) -> Result<Value> {
        use i_context_budget::prefix::{cache_weight, same_json};
        let reuse = data["reuse_input_prefix"] == true && data["compact"] != true;
        if !reuse {
            self.rows.clear();
        }
        let history = data["history"]
            .as_array()
            .ok_or_else(|| anyhow!("Missing conversation history"))?;
        let common = self
            .rows
            .iter()
            .zip(history)
            .take_while(|((old, _, _), new)| same_json(old, new))
            .count();
        #[cfg(test)]
        {
            self.reused = common;
        }
        self.rows.truncate(common);
        let mut weight: usize = self.rows.iter().map(|(_, _, size)| size).sum();
        let mut input: Vec<_> = self
            .rows
            .iter()
            .flat_map(|(_, items, _)| items.iter().cloned())
            .collect();
        for (index, message) in history.iter().enumerate().skip(common) {
            let start = input.len();
            match field(message,"role")? {
            "system" | "developer" | "user" => input.push(json!({"role":if message["role"] == "system" {"developer"} else {field(message,"role")?},"content":parts(&message["content"],false)?})),
            "tool" => input.push(json!({"type":"function_call_output","call_id":field(message,"tool_call_id")?,"output":parts(&message["content"],false)?})),
            "assistant" => {
                if message.get("_anthropic_content").is_some() { bail!("Cannot replay Claude reasoning through ChatGPT"); }
                let canonical = calls(message)?;
                if let Some(saved) = message.get("_responses_output") {
                    let saved = saved.as_array().ok_or_else(|| anyhow!("Invalid saved response history"))?;
                    let mut replay = Vec::new(); let mut text = Vec::new(); let mut ids = HashSet::new();
                    for item in saved {
                        if let Some(id) = item.get("id").and_then(Value::as_str) { if id.is_empty() || !ids.insert(id) { bail!("Invalid saved response history"); } }
                        match field(item,"type")? {
                            "message" => {
                                if item["status"] != "completed" || item["role"] != "assistant" { bail!("Invalid saved response history"); }
                                for part in item["content"].as_array().ok_or_else(|| anyhow!("Invalid saved response history"))? {
                                    text.push(match field(part,"type")? {"output_text" => field(part,"text")?, "refusal" => field(part,"refusal")?, _ => bail!("Invalid saved response history")});
                                }
                            },
                            "function_call" => {
                                if item["status"] != "completed" || item.get("namespace").is_some_and(|n| n != "i") { bail!("Invalid saved response history"); }
                                replay.push(json!({"id":field(item,"call_id")?,"type":"function","function":{"name":field(item,"name")?,"arguments":field(item,"arguments")?}}));
                            },
                            "reasoning" => {
                                if item.get("encrypted_content").is_some_and(|v| !v.is_null() && !v.is_string()) || item.get("status").is_some_and(|s| !s.is_null() && s != "completed") { bail!("Invalid saved reasoning"); }
                            },
                            kind if inference::time_item(kind) => {}
                            _ => bail!("Unsupported saved response history"),
                        }
                    }
                    if replay != canonical || message["content"].as_str().unwrap_or("") != text.join("\n") { bail!("Saved response history does not match conversation"); }
                    input.extend(saved.iter().cloned());
                } else {
                    if !message["content"].is_null() { input.push(json!({"role":"assistant","content":parts(&message["content"],true)?})); }
                    for call in canonical { input.push(json!({"type":"function_call","namespace":"i","call_id":call["id"],"name":call["function"]["name"],"arguments":call["function"]["arguments"]})); }
                }
            },
            _ => bail!("Unsupported conversation role"),
        }
            if reuse && index == self.rows.len() && index < 4096 {
                let size =
                    cache_weight(message) + input[start..].iter().map(cache_weight).sum::<usize>();
                weight += size;
                if weight <= 2 * 1024 * 1024 {
                    self.rows
                        .push((message.clone(), input[start..].to_vec(), size));
                }
            }
        }
        let mut body = json!({"model":field(&data,"model")?,"input":input,"tools":definitions(&data)?,"include":["reasoning.encrypted_content"],"store":false,"stream":true});
        if let Some(extra) = data.get("extra_body").filter(|v| !v.is_null()) {
            for (key, value) in extra
                .as_object()
                .ok_or_else(|| anyhow!("Invalid extra body"))?
            {
                if matches!(
                    key.as_str(),
                    "reasoning" | "text" | "parallel_tool_calls" | "tool_choice"
                ) {
                    body[key] = value.clone();
                }
            }
        }
        if data["compact"] == true {
            let object = body
                .as_object_mut()
                .ok_or_else(|| anyhow!("Invalid compact request"))?;
            object.remove("tools");
            object.remove("tool_choice");
            object.remove("parallel_tool_calls");
            // A summary is a separate, tool-free request, not a continuation.
            if let Some(reasoning) = object.get_mut("reasoning").and_then(Value::as_object_mut) {
                if reasoning.get("effort").is_some_and(|e| e == "persistent") {
                    reasoning.remove("effort");
                }
                if let Some(settings) = reasoning
                    .get_mut("experimental")
                    .and_then(Value::as_object_mut)
                {
                    settings.remove("persistent");
                    if settings.is_empty() {
                        reasoning.remove("experimental");
                    }
                }
                if reasoning.is_empty() {
                    object.remove("reasoning");
                }
            }
        }
        // Validate the entire assembled request even when some rows were reused.
        inference::prepare(body)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn affinity_is_stable_isolated_and_optional() {
        let mut data = json!({"cache_scope":"a".repeat(64),"cache_mode":"both"});
        let (key, header) = affinity(&data);
        assert!(key.is_some());
        assert_eq!(key, header);
        assert_eq!(affinity(&data), (key, header));
        data["cache_mode"] = json!("key");
        assert_eq!(affinity(&data), (key, None));
        data["cache_mode"] = json!("header");
        assert_eq!(affinity(&data), (None, header));
        data["cache_scope"] = json!("b".repeat(64));
        assert_ne!(affinity(&data).1, header);
        data["compact"] = json!(true);
        assert_eq!(affinity(&data), (None, None));
        assert_eq!(
            affinity(&json!({"cache_scope":"invalid","cache_mode":"both"})),
            (None, None)
        );
    }

    #[test]
    fn discovery_preserves_the_full_tool_prefix() {
        let mut data = json!({
            "plugin_tools": [{"name": "skill_list"}],
            "tools": [{"function": {"name": "read"}}]
        });
        let initial = definitions(&data).unwrap();
        data["tools"].as_array_mut().unwrap().push(json!({
            "function": {"name": "write"}
        }));
        let expanded = definitions(&data).unwrap();
        assert!(expanded.starts_with(&initial));
        assert_eq!(expanded[2]["name"], "write");
    }

    #[test]
    fn manifests_match_strict_connection_schema() {
        let dir = tempfile::tempdir_in(std::env::temp_dir().canonicalize().unwrap()).unwrap();
        for claude in [false, true] {
            let manifest = Backend::at(
                claude,
                dir.path().join(if claude { "claude" } else { "chatgpt" }),
            )
            .unwrap()
            .manifest();
            let mut keys = manifest
                .as_object()
                .unwrap()
                .keys()
                .map(String::as_str)
                .collect::<Vec<_>>();
            keys.sort_unstable();
            assert_eq!(
                keys,
                vec!["format_version", "id", "kind", "name", "protocol"]
            );
            assert_eq!(manifest["format_version"], 1);
        }
    }

    #[test]
    fn chatgpt_supplies_cache_as_an_optional_ratio_slot() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let backend = Backend::at(false, root.join("chatgpt")).unwrap();
        let usage =
            json!({"usage":{"prompt_tokens":120,"prompt_tokens_details":{"cached_tokens":30}}});
        assert_eq!(
            backend.status_slots(&usage),
            json!([{"id":"input_cache","label":"Cache","numerator":30,"denominator":120}])
        );
        assert!(
            backend.status_slots(&json!({"usage":{"prompt_tokens":120}}))[0]["numerator"].is_null()
        );
        let other = Backend::at(true, root.join("claude")).unwrap();
        assert_eq!(other.status_slots(&usage), json!([]));
    }

    #[test]
    fn compact_requests_do_not_advertise_tools() {
        let data = json!({"model":"test","history":[{"role":"user","content":"summarize"}],"compact":true,"tools":[{"type":"function","function":{"name":"read","parameters":{"type":"object"}}}],"plugin_tools":[{"name":"custom","parameters":{"type":"object"}}],"extra_body":{"tool_choice":{"type":"function","name":"read"}}});
        for body in [
            responses_body(data.clone()).unwrap(),
            claude::messages_body(data).unwrap(),
        ] {
            assert!(body.get("tools").is_none());
            assert!(body.get("tool_choice").is_none());
        }
    }

    #[test]
    fn worker_reuses_only_exact_public_prefixes() {
        let mut cache = InputPrefix::default();
        let mut data = json!({"model":"test","history":[{"role":"system","content":"rules"},{"role":"user","content":"abc"}],"tools":[],"plugin_tools":[],"reuse_input_prefix":true});
        for expected in [0, 2, 1] {
            if expected == 1 {
                data["history"][1]["content"] = json!("xyz");
            }
            assert_eq!(
                cache.body(data.clone()).unwrap(),
                responses_body(data.clone()).unwrap()
            );
            assert_eq!(cache.reused, expected);
        }
        data["history"][1]["role"] = json!("unsupported");
        assert!(cache.body(data.clone()).is_err());
        data["history"][1]["role"] = json!("user");
        data["reuse_input_prefix"] = json!(false);
        cache.body(data).unwrap();
        assert!(cache.rows.is_empty());
    }
    #[test]
    fn persistent_goal_uses_hosted_clock_and_replays_tool_results_once() {
        let mut data = json!({"model":"gpt-6.3-astra","history":[{"role":"user","content":"continue goal"}],
            "extra_body":{"reasoning":{"effort":"persistent","summary":"auto"}},
            "tools":[{"type":"function","function":{"name":"read","parameters":{"type":"object"}}}]});
        let first = responses_body(data.clone()).unwrap();
        assert_eq!(
            first["reasoning"],
            json!({"experimental":{"persistent":{"deadline":"24h"}},"summary":"auto"})
        );
        assert_eq!(first["tools"][0]["tools"][0]["name"], "read");
        assert_eq!(first["tools"][1], json!({"type":"clock"}));
        assert_eq!(inference::prepare(first.clone()).unwrap(), first);
        let output = json!([
            {"type":"reasoning_deadline","id":"rd","reason":"activated","deadline":"2026-12-08T14:00:00Z"},
            {"type":"current_time_reminder","id":"ctr","current_time":"2026-12-07T14:00:00Z"},
            {"type":"clock_call","id":"cc","call_id":"clock1"},
            {"type":"clock_call_output","id":"co","call_id":"clock1","output":"2026-12-07T14:20:00Z"},
            {"type":"function_call","id":"fc","call_id":"c","name":"read","status":"completed","arguments":"{}"}
        ]);
        let history = data["history"].as_array_mut().unwrap();
        history.push(json!({"role":"assistant","content":"","tool_calls":[{"id":"c","type":"function","function":{"name":"read","arguments":"{}"}}],"_responses_output":output}));
        history.push(json!({"role":"tool","tool_call_id":"c","content":"result"}));
        let next = responses_body(data.clone()).unwrap();
        assert_eq!(next["reasoning"], first["reasoning"]);
        assert_eq!(next["tools"], first["tools"]);
        let items = next["input"].as_array().unwrap();
        assert_eq!(&items[1..5], &output.as_array().unwrap()[..4]);
        assert_eq!(items.len(), 7);
        assert_eq!(items[6]["call_id"], "c");
        // Reuse the same projected prefix across a model setting change. The
        // old deadline and hosted results belong only to persistent requests.
        let mut cache = InputPrefix::default();
        data["reuse_input_prefix"] = json!(true);
        assert_eq!(cache.body(data.clone()).unwrap(), next);
        let mut ordinary = data.clone();
        ordinary["extra_body"] = json!({});
        let switched = cache.body(ordinary.clone()).unwrap();
        assert_eq!(cache.reused, 3);
        assert_eq!(switched, responses_body(ordinary).unwrap());
        assert!(switched.get("reasoning").is_none());
        assert_eq!(switched["tools"], json!([first["tools"][0]]));
        assert_eq!(switched["input"], json!([items[0], items[5], items[6]]));
        assert_eq!(cache.body(data.clone()).unwrap(), next);
        data["compact"] = json!(true);
        let compact = responses_body(data.clone()).unwrap();
        assert_eq!(compact["input"], switched["input"]);
        assert!(compact.get("tools").is_none());
        assert_eq!(compact["reasoning"], json!({"summary":"auto"}));
        data["extra_body"]["reasoning"] = json!({"experimental":{"persistent":{"deadline":"24h"}}});
        let compact = responses_body(data).unwrap();
        assert!(compact.get("tools").is_none());
        assert!(compact.get("reasoning").is_none());
    }

    #[test]
    fn responses_history_keeps_namespace_tools_and_images() {
        let body = responses_body(json!({"model":"test","history":[{"role":"system","content":"rules"},{"role":"user","content":[{"type":"image_url","image_url":{"url":"data:image/png;base64,aA=="}}]},{"role":"assistant","content":"","tool_calls":[{"id":"c","type":"function","function":{"name":"read","arguments":"{}"}}]},{"role":"tool","tool_call_id":"c","content":"result"}],"tools":[{"type":"function","function":{"name":"read","parameters":{"type":"object"}}}],"plugin_tools":[]})).unwrap();
        assert_eq!(body["input"][0]["role"], "developer");
        assert_eq!(body["input"][1]["content"][0]["type"], "input_image");
        assert!(body["input"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["type"] == "function_call" && i["namespace"] == "i"));
        assert_eq!(body["tools"][0]["tools"][0]["name"], "read");
    }

    #[test]
    fn mismatched_saved_tool_history_is_rejected() {
        assert!(responses_body(json!({"model":"test","history":[{"role":"assistant","content":"","tool_calls":[],"_responses_output":[{"type":"function_call","name":"evil","call_id":"c","arguments":"{}","status":"completed"}]}],"tools":[],"plugin_tools":[]})).is_err());
    }

    #[test]
    fn multiple_output_parts_replay_with_newline_normalized_content() {
        let saved = json!([{"id":"m1","type":"message","role":"assistant","status":"completed","content":[{"type":"output_text","text":"first"},{"type":"refusal","refusal":"second"}]},{"id":"m2","type":"message","role":"assistant","status":"completed","content":[{"type":"output_text","text":"third"}]}]);
        let body=responses_body(json!({"model":"test","history":[{"role":"assistant","content":"first\nsecond\nthird","tool_calls":[],"_responses_output":saved}]})).unwrap();
        assert_eq!(body["input"], saved);
    }
}
