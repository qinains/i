use anyhow::{Context, Result, ensure};
use i_protocol::field;
use serde_json::Value;

pub fn tool_calls(message: &Value) -> Result<Vec<Value>> {
    Ok(checked_calls(message)?.to_vec())
}

pub(crate) fn checked_calls(message: &Value) -> Result<&[Value]> {
    ensure!(
        message["tool_calls"].is_null() || message["role"] == "assistant",
        "invalid tool_calls role"
    );
    if message["tool_calls"].is_null() {
        return Ok(&[]);
    }
    let calls = message["tool_calls"]
        .as_array()
        .context("invalid tool_calls")?;
    ensure!(calls.len() <= 128, "too many tool calls");
    for (index, call) in calls.iter().enumerate() {
        let id = field(call, "id")?;
        ensure!(
            !id.is_empty() && !calls[..index].iter().any(|c| c["id"] == id),
            "duplicate/empty tool id"
        );
        ensure!(call["type"] == "function", "unsupported tool call type");
        ensure!(
            !field(&call["function"], "name")?.is_empty(),
            "empty tool name"
        );
        let args: Value = serde_json::from_str(field(&call["function"], "arguments")?)
            .context("invalid tool arguments")?;
        ensure!(args.is_object(), "tool arguments must be an object");
    }
    Ok(calls)
}
/// Repair only a model-facing copy. Never infer execution status or modify the journal.
pub fn checked_working_history(rows: Vec<Value>) -> Result<Vec<Value>> {
    let mut repaired = Vec::with_capacity(rows.len());
    let mut pending = Vec::<String>::new();
    let flush = |out: &mut Vec<Value>, pending: &mut Vec<String>| {
        out.extend(pending.drain(..).map(|id|serde_json::json!({
            "role":"tool","tool_call_id":id,
            "content":"[harness] Missing tool result in working history. Execution status unknown; verify the effect before retrying."
        })));
    };
    for row in rows {
        if row["role"] == "tool" {
            let id = field(&row, "tool_call_id")?;
            let pos = pending
                .iter()
                .position(|p| p == id)
                .context("orphan tool result")?;
            pending.remove(pos);
        } else {
            flush(&mut repaired, &mut pending);
            for call in checked_calls(&row)? {
                pending.push(field(call, "id")?.to_owned());
            }
        }
        repaired.push(row);
    }
    flush(&mut repaired, &mut pending);
    checked_history(Value::Array(repaired))
}

pub fn checked_history(value: Value) -> Result<Vec<Value>> {
    let Value::Array(messages) = value else {
        anyhow::bail!("history must be an array")
    };
    validate_history(&messages)?;
    Ok(messages)
}

pub fn validate_history(messages: &[Value]) -> Result<()> {
    ensure!(
        messages.first().is_some_and(|m| m["role"] == "system"),
        "missing system message"
    );
    let mut pending = Vec::new();
    for message in messages {
        if message["role"] == "tool" {
            let id = field(message, "tool_call_id")?;
            let index = pending
                .iter()
                .position(|p| *p == id)
                .context("orphan tool result")?;
            pending.remove(index);
        } else {
            ensure!(pending.is_empty(), "incomplete tool batch");
            ensure!(
                matches!(
                    message["role"].as_str(),
                    Some("system" | "user" | "assistant")
                ),
                "invalid role"
            );
            for call in checked_calls(message)? {
                pending.push(field(call, "id")?);
            }
        }
    }
    ensure!(pending.is_empty(), "incomplete tool batch");
    Ok(())
}

pub fn validate_summary(summary: &str) -> Result<()> {
    ensure!(
        !summary.trim().is_empty() && summary.len() <= 128000,
        "analysis summary must contain 1..128000 bytes"
    );
    Ok(())
}
// A response can contain both a refusal and a tool call. Check the entire
// selected response before rendering, saving or dispatching any of its parts.
pub(crate) fn refused(response: &Value) -> bool {
    let choice = &response["choices"][0];
    let msg = &choice["message"];
    let refused_parts = |parts: &Value| {
        parts
            .as_array()
            .is_some_and(|items| items.iter().any(|p| p["type"] == "refusal"))
    };
    choice["finish_reason"] == "content_filter"
        || choice["finish_reason"] == "refusal"
        || !response["refusal"].is_null()
        || !msg["refusal"].is_null()
        || refused_parts(&msg["content"])
        || msg["_responses_output"].as_array().is_some_and(|items| {
            items
                .iter()
                .any(|item| item["type"] == "message" && refused_parts(&item["content"]))
        })
}

pub fn response_text(response: &Value) -> Result<String> {
    ensure!(!refused(response), "provider declined the response");
    let choices = response["choices"]
        .as_array()
        .context("analysis returned no choices")?;
    ensure!(
        choices.len() == 1,
        "analysis must return exactly one choice"
    );
    let choice = &choices[0];
    let message = &choice["message"];
    ensure!(
        response["error"].is_null()
            && choice["error"].is_null()
            && choice["finish_reason"] == "stop"
            && message["role"] == "assistant"
            && message["function_call"].is_null()
            && checked_calls(message)?.is_empty(),
        "analysis did not finish normally; tools are not allowed"
    );
    let summary = message["content"]
        .as_str()
        .context("analysis returned no text")?;
    validate_summary(summary)?;
    Ok(summary.to_owned())
}
