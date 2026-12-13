use crate::history::{checked_history, tool_calls};
use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use i_protocol::{field, image_mime};
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// Reconstruct a native or browser batch without reauthorizing or executing any call.
pub fn recover(history: &[Value], journal: Option<&Value>) -> Result<Vec<Value>> {
    let mut history = checked_history(json!(history))?;
    let Some(journal) = journal else {
        return Ok(history);
    };
    ensure!(
        journal["assistant"]["role"] == "assistant",
        "invalid recovery journal assistant"
    );
    let calls = tool_calls(&journal["assistant"])?;
    ensure!(!calls.is_empty(), "invalid recovery journal batch");
    let mut saved = BTreeMap::new();
    for item in journal["calls"]
        .as_array()
        .context("invalid recovery journal calls")?
    {
        let id = field(item, "id")?;
        ensure!(
            calls.iter().any(|call| call["id"] == id) && saved.insert(id, item).is_none(),
            "unknown/duplicate recovery journal call"
        );
        ensure!(
            item.get("status").is_none()
                || matches!(
                    item["status"].as_str(),
                    Some(
                        "pending"
                            | "waiting_approval"
                            | "waiting_user"
                            | "started"
                            | "executing"
                            | "finished"
                    )
                ),
            "invalid recovery journal status"
        );
    }
    history.push(journal["assistant"].clone());
    let mut images = Vec::new();
    for call in calls {
        let item = saved.get(field(&call, "id")?).copied();
        let output = match item.and_then(|item| item["status"].as_str()) {
            Some("finished") => {
                let result = &item.context("missing recovery result")?["result"];
                let output = field(result, "output")?;
                if let Some(saved_images) = result.get("images") {
                    for image in saved_images.as_array().context("invalid recovery images")? {
                        ensure!(
                            images.len() / 2 < 8 && image["type"] == "image_url",
                            "invalid/excessive recovery images"
                        );
                        let url = field(&image["image_url"], "url")?;
                        ensure!(
                            url.len() <= 12 * 1024 * 1024,
                            "recovery image exceeds encoded size limit"
                        );
                        let (header, encoded) = url
                            .split_once(";base64,")
                            .context("recovery image must be a data URL")?;
                        let bytes = STANDARD
                            .decode(encoded)
                            .context("invalid recovery image base64")?;
                        ensure!(
                            bytes.len() <= 8 * 1024 * 1024
                                && header == format!("data:{}", image_mime(&bytes)?),
                            "invalid recovery image bytes or MIME"
                        );
                        images.push(
                            json!({"type":"text","text":format!("Image from tool {}",call["id"])}),
                        );
                        images.push(image.clone());
                    }
                }
                output
            }
            Some("started" | "executing") => {
                "INTERRUPTED: execution outcome unknown. Inspect workspace files; do not automatically repeat this operation."
            }
            Some("waiting_approval") => {
                "INTERRUPTED: waiting for approval; not executed. No previous approval is valid."
            }
            Some("waiting_user") => {
                "INTERRUPTED: waiting for the user's answer; no answer was saved."
            }
            _ => "INTERRUPTED: not executed. No previous approval is valid.",
        };
        history.push(json!({"role":"tool","tool_call_id":call["id"],"content":output}));
    }
    if !images.is_empty() {
        history.push(json!({"role":"user","_i_tool_images":true,"content":images}));
    }
    checked_history(json!(history))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interrupted_batch_preserves_known_results_and_never_renews_approval() {
        let history = [
            json!({"role":"system","content":"rules"}),
            json!({"role":"user","content":"test"}),
        ];
        let calls: Vec<_> = ["completed", "unknown", "queued", "approval", "executing"]
            .into_iter()
            .map(|id| json!({"id":id,"type":"function","function":{"name":"write","arguments":"{}"}}))
            .collect();
        let journal = json!({"assistant":{"role":"assistant","content":null,"tool_calls":calls},"calls":[
            {"id":"completed","status":"finished","result":{"output":"saved"}},
            {"id":"unknown","status":"started"},{"id":"queued","status":"pending"},
            {"id":"approval","status":"waiting_approval"},{"id":"executing","status":"executing"},
        ]});
        let recovered = recover(&history, Some(&journal)).unwrap();
        assert_eq!(recovered[3]["content"], "saved");
        assert!(
            recovered[4]["content"]
                .as_str()
                .unwrap()
                .contains("do not automatically repeat")
        );
        assert!(
            recovered[5]["content"]
                .as_str()
                .unwrap()
                .contains("No previous approval is valid")
        );
        assert_eq!(recovered[5]["tool_call_id"], "queued");
        assert!(
            recovered[6]["content"]
                .as_str()
                .unwrap()
                .contains("waiting for approval; not executed")
        );
        assert!(
            recovered[7]["content"]
                .as_str()
                .unwrap()
                .contains("execution outcome unknown")
        );
    }
}
