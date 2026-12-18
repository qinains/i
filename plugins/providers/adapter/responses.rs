use super::text;
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};

pub(crate) use i_protocol::working::responses_input as input;
pub(crate) fn normalize(response: &Value) -> Result<Value> {
    ensure!(response["refusal"].is_null(), "provider declined this turn");
    ensure!(
        response["status"] == "completed",
        "Responses not completed: {} {} {}",
        response["status"],
        response["incomplete_details"],
        response["error"]
    );
    let output = response["output"].as_array().context("missing output")?;
    let (mut texts, mut calls) = (Vec::new(), Vec::new());
    for item in output {
        match text(item, "type")? {
            "function_call" => {
                ensure!(
                    item["arguments"].is_string(),
                    "function arguments must be a JSON string"
                );
                calls.push(json!({"id":item["call_id"],"type":"function","function":{"name":item["name"],"arguments":item["arguments"]}}));
            }
            "message" => {
                ensure!(item["role"] == "assistant", "expected assistant output");
                for part in item["content"].as_array().context("missing content")? {
                    texts.push(match text(part, "type")? {
                        "output_text" => text(part, "text")?,
                        "refusal" => text(part, "refusal")?,
                        _ => bail!("unsupported output content"),
                    });
                }
            }
            "reasoning" => {}
            kind => bail!("unsupported output item: {kind}"),
        }
    }
    Ok(
        json!({"usage":response["usage"],"choices":[{"finish_reason":if calls.is_empty(){"stop"}else{"tool_calls"},
        "message":{"role":"assistant","content":texts.join("\n"),"tool_calls":calls,"_responses_output":output}}]}),
    )
}
pub(crate) fn restore_metadata(response: &mut Value, metadata: &Value) -> Result<()> {
    if metadata.is_null() {
        return Ok(());
    }
    ensure!(
        metadata["version"] == 1
            && metadata.as_object().is_some_and(|fields| fields
                .keys()
                .all(|key| matches!(key.as_str(), "version" | "responses_output"))),
        "invalid trusted adapter metadata"
    );
    let replay = normalize(&json!({"status":"completed","output":metadata["responses_output"]}))?;
    let canonical = &response["choices"][0]["message"];
    let saved = &replay["choices"][0]["message"];
    ensure!(
        ["role", "content", "tool_calls"]
            .iter()
            .all(|key| canonical[*key] == saved[*key]),
        "trusted Responses output does not match canonical assistant message"
    );
    response["choices"][0]["message"]["_responses_output"] = metadata["responses_output"].clone();
    Ok(())
}

pub(crate) fn handle(event: &str, mut data: Value) -> Result<Value> {
    if event == "before_request" {
        ensure!(
            data["body"].get("input").is_none(),
            "Responses already prepared; remove the legacy responses hook when selecting the responses provider"
        );
        data["url"] = json!(format!(
            "{}/responses",
            text(&data, "url")?
                .strip_suffix("/chat/completions")
                .context("Responses adapter requires protocol=openai")?
        ));
        let body = &data["body"];
        let mut result = body.as_object().context("missing body")?.clone();
        for key in [
            "messages",
            "tools",
            "tool_choice",
            "max_completion_tokens",
            "max_tokens",
        ] {
            result.remove(key);
        }
        result.insert("input".into(), input(&data["history"])?);
        result.insert("store".into(), json!(false));
        let include = result.entry("include").or_insert_with(|| json!([]));
        let include = include
            .as_array_mut()
            .context("Responses include must be an array")?;
        ensure!(
            include.iter().all(Value::is_string),
            "Responses include entries must be strings"
        );
        if !include
            .iter()
            .any(|item| item == "reasoning.encrypted_content")
        {
            include.push(json!("reasoning.encrypted_content"));
        }
        result.insert(
            "max_output_tokens".into(),
            body.get("max_completion_tokens")
                .unwrap_or(&body["max_tokens"])
                .clone(),
        );
        if data["compact"] != true
            && let Some(tools) = body["tools"].as_array().filter(|t| !t.is_empty())
        {
            let tools = tools
                .iter()
                .map(|tool| {
                    let mut function = tool["function"].clone();
                    function["type"] = json!("function");
                    function["strict"] = json!(false);
                    function
                })
                .collect::<Vec<_>>();
            result.insert("tools".into(), json!(tools));
            result.insert("tool_choice".into(), json!("auto"));
        }
        data["body"] = Value::Object(result);
    } else if event == "after_response" {
        // Only the host forwards this sibling field; remote response fields are untrusted.
        data["adapter_metadata"] =
            json!({"version":1,"responses_output":data["response"]["output"]});
        data["response"] = normalize(&data["response"])?;
    }
    Ok(data)
}
