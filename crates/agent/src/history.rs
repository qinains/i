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
pub fn checked_history(value: Value) -> Result<Vec<Value>> {
    let Value::Array(messages) = value else {
        anyhow::bail!("history must be an array")
    };
    ensure!(
        messages.first().is_some_and(|m| m["role"] == "system"),
        "missing system message"
    );
    let mut pending = Vec::new();
    for message in &messages {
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
    Ok(messages)
}

pub fn validate_summary(summary: &str) -> Result<()> {
    ensure!(
        !summary.trim().is_empty() && summary.len() <= 128000,
        "analysis summary must contain 1..128000 bytes"
    );
    Ok(())
}
pub fn response_text(response: &Value) -> Result<String> {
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
