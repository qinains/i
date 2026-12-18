//! Assemble one bounded Chat Completions SSE response before exposing tool calls.
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};

fn append(out: &mut Value, value: &Value) -> Result<()> {
    if value.is_null() {
        return Ok(());
    }
    let s = value.as_str().context("invalid delta")?;
    if out.is_null() {
        *out = json!("");
    }
    if let Value::String(text) = out {
        text.push_str(s)
    } else {
        bail!("invalid stream field")
    }
    Ok(())
}

pub fn decode(bytes: &[u8]) -> Result<Value> {
    let mut message = json!({"role":"assistant","content":""});
    let mut calls = Vec::new();
    let mut usage = Value::Null;
    let mut finish = None;
    let mut done = false;
    for line in std::str::from_utf8(bytes)?.lines() {
        if line.is_empty() || line.starts_with(':') {
            continue;
        }
        ensure!(!done, "data after end of stream");
        let data = line
            .strip_prefix("data:")
            .context("expected SSE data")?
            .trim();
        if data == "[DONE]" {
            done = true;
            continue;
        }
        let event: Value = serde_json::from_str(data)?;
        ensure!(event["error"].is_null(), "provider stream error");
        if !event["usage"].is_null() {
            usage = event["usage"].clone();
        }
        let choices = event["choices"].as_array().context("missing choices")?;
        if choices.is_empty() {
            continue;
        }
        ensure!(
            finish.is_none() && choices.len() == 1 && choices[0]["index"] == 0,
            "unexpected choice"
        );
        let choice = &choices[0];
        let delta = &choice["delta"];
        ensure!(
            delta.is_object()
                && (delta["role"].is_null() || delta["role"] == "assistant")
                && delta["refusal"].is_null()
                && delta["function_call"].is_null(),
            "unsupported delta"
        );
        for key in ["content", "reasoning_content", "reasoning"] {
            if !delta[key].is_null() {
                append(&mut message[key], &delta[key])?;
            }
        }
        if !delta["tool_calls"].is_null() {
            for part in delta["tool_calls"]
                .as_array()
                .context("invalid tool delta")?
            {
                let index = part["index"].as_u64().context("missing tool index")?;
                ensure!(
                    index <= calls.len() as u64 && index < 256,
                    "invalid tool index"
                );
                if index == calls.len() as u64 {
                    calls.push(json!({"type":"function","function":{"arguments":""}}));
                }
                let call = &mut calls[index as usize];
                ensure!(
                    part["type"].is_null() || part["type"] == "function",
                    "unsupported tool type"
                );
                for key in ["id", "extra_content", "thought_signature"] {
                    if !part[key].is_null() {
                        ensure!(
                            call[key].is_null() || call[key] == part[key],
                            "conflicting tool metadata"
                        );
                        call[key] = part[key].clone();
                    }
                }
                for key in ["name", "arguments"] {
                    append(&mut call["function"][key], &part["function"][key])?;
                }
            }
        }
        if let Some(reason) = choice["finish_reason"].as_str() {
            ensure!(
                reason
                    == if calls.is_empty() {
                        "stop"
                    } else {
                        "tool_calls"
                    },
                "incomplete response"
            );
            finish = Some(reason.to_owned());
        }
    }
    ensure!(done && finish.is_some(), "incomplete stream");
    if !calls.is_empty() {
        for call in &calls {
            ensure!(
                call["id"].as_str().is_some_and(|s| !s.is_empty())
                    && call["function"]["name"]
                        .as_str()
                        .is_some_and(|s| !s.is_empty())
                    && serde_json::from_str::<Value>(
                        call["function"]["arguments"].as_str().unwrap_or("")
                    )
                    .is_ok_and(|v| v.is_object()),
                "incomplete tool call"
            );
        }
        message["tool_calls"] = Value::Array(calls);
    }
    Ok(json!({"choices":[{"index":0,"message":message,"finish_reason":finish}],"usage":usage}))
}

#[test]
fn waits_for_complete_tools_and_trailing_usage() {
    let events = [
        json!({"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"a","function":{"name":"read","arguments":"{"}}]}}]}),
        json!({"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"function":{"arguments":"}"}}]},"finish_reason":"tool_calls"}]}),
        json!({"choices":[],"usage":{"prompt_tokens":10,"prompt_tokens_details":{"cached_tokens":3}}}),
    ];
    let mut data = events
        .iter()
        .map(|e| format!("data: {e}\r\n\r\n"))
        .collect::<String>();
    assert!(decode(data.as_bytes()).is_err());
    data.push_str("data: [DONE]\n\n");
    let result = decode(data.as_bytes()).unwrap();
    assert_eq!(
        result["choices"][0]["message"]["tool_calls"][0]["function"]["arguments"],
        "{}"
    );
    assert_eq!(result["usage"]["prompt_tokens_details"]["cached_tokens"], 3);
    assert!(
        decode(
            data.replace(
                r#""finish_reason":"tool_calls""#,
                r#""finish_reason":"length""#
            )
            .as_bytes()
        )
        .is_err()
    );
}
