//! Model-facing working files. The execution journal always uses canonical messages.
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;
mod stats;
pub use stats::EditStats;

#[cfg(test)]
mod tests;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Format {
    #[default]
    Chat,
    Responses,
    Anthropic,
}

impl Format {
    pub fn clear_replay(rows: &mut [Value]) {
        for row in rows.iter_mut().filter(|r| r["role"] == "assistant") {
            if let Some(fields) = row.as_object_mut() {
                for key in [
                    "_i_replay_scope",
                    "extra_content",
                    "_responses_output",
                    "_anthropic_content",
                    "reasoning_content",
                    "reasoning",
                    "reasoning_details",
                    "thinking",
                    "signature",
                    "thought_signature",
                ] {
                    fields.remove(key);
                }
                for call in fields
                    .get_mut("tool_calls")
                    .and_then(Value::as_array_mut)
                    .into_iter()
                    .flatten()
                {
                    if let Some(fields) = call.as_object_mut() {
                        for key in ["extra_content", "thought_signature", "signature", "index"] {
                            fields.remove(key);
                        }
                    }
                }
            }
        }
    }

    // Older archives and non-file hosts can contain several API dialects.
    // Keep only the current provider's uninterrupted suffix of signed output.
    pub fn project(self, view: &mut std::borrow::Cow<'_, [Value]>) {
        if let Some(last) = view.iter().rposition(|r| {
            r["role"] == "assistant"
                && ((self != Self::Responses && r.get("_responses_output").is_some())
                    || (self != Self::Anthropic && r.get("_anthropic_content").is_some())
                    || (self != Self::Chat
                        && r.get("reasoning_content").is_some()
                        && r.get("_responses_output").is_none()
                        && r.get("_anthropic_content").is_none()))
        }) {
            let rows = view.to_mut();
            Self::clear_replay(&mut rows[..=last]);
            let boundary = rows
                .iter()
                .enumerate()
                .skip(last + 1)
                .find(|(_, r)| r["role"] != "tool")
                .map_or(rows.len(), |(i, _)| i);
            rows.insert(boundary,json!({"role":"user","content":"[harness] Converted history to the current API; earlier reasoning was not carried over."}));
        }
        if self != Self::Anthropic
            || !view.iter().any(|r| {
                r["tool_calls"].as_array().is_some_and(|calls| {
                    calls.iter().any(|c| {
                        c["id"]
                            .as_str()
                            .is_some_and(|s| s.len() > 64 || !s.chars().all(valid_id_char))
                    })
                })
            })
        {
            return;
        }
        let mut ids = AnthropicIds::default();
        for row in view.to_mut() {
            if let Some(calls) = row.get_mut("tool_calls").and_then(Value::as_array_mut) {
                for call in calls {
                    ids.rewrite(call.get_mut("id"));
                }
            }
            if let Some(blocks) = row
                .get_mut("_anthropic_content")
                .and_then(Value::as_array_mut)
            {
                for block in blocks.iter_mut().filter(|b| b["type"] == "tool_use") {
                    ids.rewrite(block.get_mut("id"));
                }
            }
            ids.rewrite(row.get_mut("tool_call_id"));
        }
    }
    pub fn from_protocol(protocol: &str) -> Self {
        match protocol {
            "responses" | "xai" | "grok" => Self::Responses,
            "anthropic" | "bailian-plan" | "ark-plan" => Self::Anthropic,
            _ => Self::Chat,
        }
    }

    pub fn encode(self, rows: &[Value]) -> Result<std::borrow::Cow<'_, [Value]>> {
        use std::borrow::Cow;
        match self {
            Self::Chat => Ok(Cow::Borrowed(rows)),
            Self::Responses => responses(rows).map(Cow::Owned),
            Self::Anthropic => anthropic(rows).map(Cow::Owned),
        }
    }

    // Only the unchanged, host-originated assistant output can carry opaque
    // provider state. Never trust a new reasoning item, signature or replay ID.
    pub fn decode(self, items: Vec<Value>, known: &[Value]) -> Result<Vec<Value>> {
        if self == Self::Chat {
            return Ok(items);
        }
        let mut saved = HashMap::new();
        for row in known.iter().filter(|r| r["role"] == "assistant") {
            if self == Self::Responses {
                if let Some(output) = row["_responses_output"].as_array()
                    && let Some(first) = output.first()
                {
                    saved.insert(first, (output.as_slice(), row));
                }
            } else if let Some(content) = row.get("_anthropic_content") {
                saved.insert(content, (&[][..], row));
            }
        }
        let mut rows = Vec::new();
        let mut rest = items.as_slice();
        while let Some((item, tail)) = rest.split_first() {
            rest = tail;
            match self {
                Self::Responses => {
                    if let Some(&(output, row)) = saved.get(item)
                        && tail.starts_with(&output[1..])
                    {
                        rows.push(row.clone());
                        rest = &tail[output.len() - 1..];
                    } else {
                        decode_response(item, &mut rows)?;
                    }
                }
                Self::Anthropic => {
                    if item["role"] == "assistant"
                        && let Some(&(_, row)) = saved.get(&item["content"])
                    {
                        rows.push(row.clone());
                    } else {
                        decode_anthropic(item, &mut rows)?;
                    }
                }
                Self::Chat => unreachable!(),
            }
        }
        Ok(rows)
    }
}

fn text<'a>(value: &'a Value, key: &str) -> Result<&'a str> {
    value[key]
        .as_str()
        .with_context(|| format!("missing string: {key}"))
}

pub fn responses_input(history: &Value) -> Result<Value> {
    let rows = history.as_array().context("missing history")?;
    validate_tool_pairs(rows)?;
    Ok(Value::Array(responses(rows)?))
}

/// Check the actual projection, not the durable transcript. Budget estimates
/// and editable partial views are not requests and may contain open batches.
pub fn validate_tool_pairs(rows: &[Value]) -> Result<()> {
    let mut pending = Vec::new();
    for row in rows {
        let assistant = row["role"] == "assistant";
        if row["role"] == "tool" {
            let id = text(row, "tool_call_id")?;
            let index = pending
                .iter()
                .position(|p| *p == id)
                .context("orphan tool result")?;
            pending.swap_remove(index);
        } else {
            ensure!(pending.is_empty(), "incomplete tool batch");
        }
        if !row["tool_calls"].is_null() {
            ensure!(assistant, "invalid tool_calls role");
            let calls = row["tool_calls"].as_array().context("invalid tool_calls")?;
            ensure!(calls.len() <= 128, "too many tool calls");
            for call in calls {
                let id = text(call, "id")?;
                ensure!(
                    !id.is_empty() && !pending.contains(&id),
                    "duplicate/empty tool id"
                );
                pending.push(id);
            }
        }
        for (key, kind, id) in [
            ("_responses_output", "function_call", "call_id"),
            ("_anthropic_content", "tool_use", "id"),
        ] {
            if let Some(replay) = row.get(key) {
                ensure!(assistant, "unexpected tool replay");
                let mut expected = pending.iter();
                for block in replay.as_array().context("invalid replay")? {
                    if block["type"] == kind {
                        ensure!(
                            Some(text(block, id)?) == expected.next().copied(),
                            "tool replay mismatch"
                        );
                    }
                    ensure!(
                        block["type"] != "function_call_output" && block["type"] != "tool_result",
                        "unexpected replay result"
                    );
                }
                ensure!(expected.next().is_none(), "missing tool replay");
            }
        }
    }
    ensure!(pending.is_empty(), "incomplete tool batch");
    Ok(())
}

fn responses(history: &[Value]) -> Result<Vec<Value>> {
    let mut items = Vec::new();
    for message in history {
        if let Some(output) = message.get("_responses_output") {
            items.extend(output.as_array().context("invalid replay state")?.clone());
            continue;
        }
        let role = text(message, "role")?;
        if role == "tool" {
            items.push(
                json!({"type":"function_call_output","call_id":message["tool_call_id"],"output":message["content"]}),
            );
            continue;
        }
        let mut content = message["content"].clone();
        if let Some(parts) = content.as_array() {
            content = Value::Array(
                parts
                    .iter()
                    .map(|part| {
                        Ok(match text(part, "type")? {
                            "text" => json!({"type":"input_text","text":part["text"]}),
                            "file" => json!({"type":"input_image","file_id":text(part,"file_id")?}),
                            "image_url" => {
                                let mut result = json!({"type":"input_image","image_url":part["image_url"]["url"]});
                                if let Some(detail) = part["image_url"].get("detail") {
                                    result["detail"] = detail.clone();
                                }
                                result
                            }
                            _ => bail!("unsupported input content part"),
                        })
                    })
                    .collect::<Result<_>>()?,
            );
        }
        if !content.is_null() && content != "" && content != json!([]) {
            items.push(json!({"role":role,"content":content}));
        }
        if let Some(calls) = message["tool_calls"].as_array() {
            for call in calls {
                items.push(json!({"type":"function_call","call_id":call["id"],"name":call["function"]["name"],"arguments":call["function"]["arguments"]}));
            }
        }
    }
    Ok(items)
}

fn add_call(rows: &mut Vec<Value>, id: &str, name: &str, args: &str) -> Result<()> {
    if rows.last().is_none_or(|r| {
        r["role"] != "assistant"
            || r.get("_responses_output").is_some()
            || r.get("_anthropic_content").is_some()
    }) {
        rows.push(json!({"role":"assistant","content":""}));
    }
    let row = rows.last_mut().unwrap();
    if row["tool_calls"].is_null() {
        row["tool_calls"] = json!([]);
    }
    row["tool_calls"]
        .as_array_mut()
        .context("invalid call batch")?
        .push(json!({"id":id,"type":"function","function":{"name":name,"arguments":args}}));
    Ok(())
}

fn decode_response(item: &Value, rows: &mut Vec<Value>) -> Result<()> {
    match item.get("type").map_or(Some("message"), Value::as_str) {
        Some("function_call") => add_call(
            rows,
            text(item, "call_id")?,
            text(item, "name")?,
            text(item, "arguments")?,
        )?,
        Some("function_call_output") => {
            rows.push(json!({
                "role":"tool",
                "tool_call_id":text(item,"call_id")?,
                "content":text(item,"output")?
            }));
        }
        Some("reasoning") => {} // unmatched opaque data is deliberately dropped
        Some("message") => {
            let role = text(item, "role")?;
            ensure!(matches!(role, "assistant" | "user"), "invalid message role");
            let mut content = item["content"].clone();
            if let Some(parts) = content.as_array_mut() {
                for part in &mut *parts {
                    *part = match text(part, "type")? {
                        "input_text" | "output_text" => {
                            json!({"type":"text","text":text(part,"text")?})
                        }
                        "refusal" => json!({"type":"text","text":text(part,"refusal")?}),
                        "input_image" if role == "user" => {
                            let mut image = json!({"url":part["image_url"]});
                            if let Some(detail) = part.get("detail") {
                                image["detail"] = detail.clone();
                            }
                            json!({"type":"image_url","image_url":image})
                        }
                        _ => bail!("unsupported response part"),
                    };
                }
                if role == "assistant" {
                    content = json!(
                        parts
                            .iter()
                            .filter_map(|p| p["text"].as_str())
                            .collect::<Vec<_>>()
                            .join("\n")
                    );
                }
            }
            rows.push(json!({"role":role,"content":content}));
        }
        _ => bail!("unsupported response item"),
    }
    Ok(())
}

/// Responses allows call IDs that Messages rejects. Use one mapping for
/// calls and results, including when a valid ID collides with a generated ID.
#[derive(Default)]
struct AnthropicIds {
    ids: HashMap<String, String>,
    used: std::collections::HashSet<String>,
}

fn valid_id_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '-')
}

impl AnthropicIds {
    fn rewrite(&mut self, field: Option<&mut Value>) {
        if let Some(Value::String(s)) = field {
            *s = self.map(s);
        }
    }
    pub fn map(&mut self, raw: &str) -> String {
        use sha2::{Digest, Sha256};
        self.ids
            .entry(raw.to_owned())
            .or_insert_with(|| {
                if !raw.is_empty()
                    && raw.len() <= 64
                    && raw.chars().all(valid_id_char)
                    && self.used.insert(raw.to_owned())
                {
                    return raw.to_owned();
                }
                let stem: String = raw
                    .chars()
                    .take(48)
                    .map(|c| if valid_id_char(c) { c } else { '_' })
                    .collect();
                let stem = stem.trim_matches('_');
                let stem = if stem.is_empty() { "call" } else { stem };
                let hash = format!("{:x}", Sha256::digest(raw.as_bytes()));
                let mut id = format!("{stem}_{}", &hash[..12]);
                let mut n = 0;
                while !self.used.insert(id.clone()) {
                    n += 1;
                    id = format!("call_{}_{n}", &hash[..24]);
                }
                id
            })
            .clone()
    }
}

fn anthropic(rows: &[Value]) -> Result<Vec<Value>> {
    let mut ids = AnthropicIds::default();
    let mut result = Vec::new();
    for row in rows {
        let role = text(row, "role")?;
        if role == "tool" {
            result.push(json!({"role":"user","content":[{"type":"tool_result","tool_use_id":ids.map(text(row,"tool_call_id")?),"content":row["content"],"is_error":row["content"].as_str().is_some_and(|s|s.starts_with("ERROR:"))}]}));
            continue;
        }
        let mut blocks = Vec::new();
        if let Some(saved) = row["_anthropic_content"].as_array() {
            blocks = saved.clone();
            for block in &mut blocks {
                if block["type"] == "tool_use" {
                    block["id"] = json!(ids.map(text(block, "id")?));
                }
            }
        } else {
            if let Some(s) = row["content"].as_str().filter(|s| !s.is_empty()) {
                blocks.push(json!({"type":"text","text":s}));
            }
            for part in row["content"].as_array().into_iter().flatten() {
                blocks.push(match text(part,"type")? {
                    "text"=>part.clone(),
                    "image_url"=> json!({"type":"image","source":{"type":"url","url":part["image_url"]["url"]}}),
                    _=>bail!("unsupported Messages part"),
                });
            }
            for call in row["tool_calls"].as_array().into_iter().flatten() {
                let func = &call["function"];
                let args: Value = serde_json::from_str(text(func, "arguments")?)?;
                blocks.push(json!({"type":"tool_use","id":ids.map(text(call,"id")?),"name":text(func,"name")?,"input":args}));
            }
        }
        result.push(json!({"role":role,"content":blocks}));
    }
    Ok(result)
}

fn decode_anthropic(item: &Value, rows: &mut Vec<Value>) -> Result<()> {
    let role = text(item, "role")?;
    ensure!(
        matches!(role, "assistant" | "user"),
        "invalid Messages role"
    );
    if item["content"].is_string() {
        rows.push(json!({"role":role,"content":item["content"]}));
        return Ok(());
    }
    let mut parts = Vec::new();
    let mut calls = Vec::new();
    for part in item["content"]
        .as_array()
        .context("missing message blocks")?
    {
        match text(part,"type")? {
            "text"=>parts.push(json!({"type":"text","text":text(part,"text")?})),
            "image" if role=="user" && part["source"]["type"]=="url"=>parts.push(json!({"type":"image_url","image_url":{"url":part["source"]["url"]}})),
            "tool_result" if role=="user" && parts.is_empty()=>rows.push(json!({"role":"tool","tool_call_id":text(part,"tool_use_id")?,"content":text(part,"content")?})),
            "tool_use" if role=="assistant" && part["input"].is_object()=>calls.push(part),
            "thinking"|"redacted_thinking" if role=="assistant"=>{},
            _=>bail!("unsupported Messages block"),
        }
    }
    if !parts.is_empty() || !calls.is_empty() {
        let content = match parts.as_slice() {
            [] => json!(""),
            [part] if part["type"] == "text" => part["text"].clone(),
            _ => Value::Array(parts),
        };
        rows.push(json!({"role":role,"content":content}));
    }
    for call in calls {
        add_call(
            rows,
            text(call, "id")?,
            text(call, "name")?,
            &serde_json::to_string(&call["input"])?,
        )?;
    }
    Ok(())
}
