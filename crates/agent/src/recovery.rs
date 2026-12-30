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
        let mut row = json!({"role":"tool","tool_call_id":call["id"],"content":output});
        if let Some(item) = item.filter(|item| item["status"] == "finished") {
            let result = &item["result"];
            if let Some(receipt) = result.get("_i_goal_receipt") {
                row["_i_goal_receipt"] = receipt.clone();
            }
            if call["function"]["name"] == "fleet_collect"
                && let Some(receipt) = result.get("_i_fleet_collection")
            {
                row["_i_fleet_collection"] = receipt.clone();
            }
            if result["_i_output_pending"] == true || result["_i_archive_pending"] == true {
                // A receipt prevents replay, but is not a complete Goal checkpoint.
                row["_i_tool_outcome"] = json!("output_unavailable");
            }
        }
        history.push(row);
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
    fn images_are_validated_across_the_entire_recovered_batch() {
        let history = [json!({"role":"system","content":"rules"})];
        let calls = ["first", "second"].map(
            |id| json!({"id":id,"type":"function","function":{"name":"read","arguments":"{}"}}),
        );
        let image = json!({"type":"image_url","image_url":{"url":"data:image/gif;base64,R0lGODlhAQABAIAAAAAAAP///ywAAAAAAQABAAACAUwAOw=="}});
        let mut journal = json!({"assistant":{"role":"assistant","tool_calls":calls},"calls":[
            {"id":"first","status":"finished","result":{"output":"one","images":vec![image.clone(); 7]}},
            {"id":"second","status":"finished","result":{"output":"two","images":[image]}}
        ]});
        let rows = recover(&history, Some(&journal)).unwrap();
        assert_eq!(rows.len(), 5);
        assert_eq!(rows[2]["content"], "one");
        assert_eq!(rows[3]["content"], "two");
        assert_eq!(rows[4]["role"], "user");
        assert_eq!(rows[4]["_i_tool_images"], true);
        let parts = rows[4]["content"].as_array().unwrap();
        assert_eq!(parts.len(), 16);
        assert!(field(&parts[0], "text").unwrap().contains("first"));
        assert!(field(&parts[14], "text").unwrap().contains("second"));
        assert_eq!(parts[15], image);

        for (invalid, message) in [
            (json!([image, image]), "excessive recovery images"),
            (json!({}), "invalid recovery images"),
            (
                json!([{"type":"text"}]),
                "invalid/excessive recovery images",
            ),
            (
                json!([{"type":"image_url","image_url":{"url":"file:fixture"}}]),
                "data URL",
            ),
            (
                json!([{"type":"image_url","image_url":{"url":"data:image/gif;base64,!"}}]),
                "invalid recovery image base64",
            ),
            (
                json!([{"type":"image_url","image_url":{"url":"data:image/png;base64,R0lGODlh"}}]),
                "bytes or MIME",
            ),
        ] {
            journal["calls"][1]["result"]["images"] = invalid;
            let error = recover(&history, Some(&journal)).unwrap_err();
            assert!(error.to_string().contains(message), "{error}");
        }
        journal["calls"][1]["result"]["images"] = json!([image]);
        assert_eq!(recover(&history, Some(&journal)).unwrap(), rows);
    }

    #[test]
    fn unfinished_entries_cannot_supply_answers_or_collection_receipts() {
        let history = [json!({"role":"system","content":"rules"})];
        let calls = ["ask_user", "write", "fleet_collect"].map(
            |name| json!({"id":name,"type":"function","function":{"name":name,"arguments":"{}"}}),
        );
        let stale = json!({"output":"yes","_i_goal_receipt":"done","_i_fleet_collection":"old"});
        let mut journal = json!({"assistant":{"role":"assistant","tool_calls":calls},"calls":[
            {"id":"fleet_collect","status":"finished","result":{"output":"saved"}},
            {"id":"write","result":stale},
            {"id":"ask_user","status":"waiting_user","result":stale}
        ]});
        let rows = recover(&history, Some(&journal)).unwrap();
        assert_eq!(rows.len(), 5);
        assert_eq!(rows[2]["tool_call_id"], "ask_user");
        let reply = |index: usize| field(&rows[index], "content").unwrap();
        assert!(reply(2).contains("no answer was saved"));
        assert!(reply(3).contains("not executed"));
        assert_eq!(rows[4]["content"], "saved");
        for row in &rows[2..] {
            assert!(row.get("_i_goal_receipt").is_none());
            assert!(row.get("_i_fleet_collection").is_none());
        }
        assert_eq!(recover(&rows, None).unwrap(), rows);
        for invalid in [
            json!({"id":"ask_user","status":"finished","result":stale}),
            json!({"id":"other","status":"pending"}),
        ] {
            let mut bad = journal.clone();
            bad["calls"].as_array_mut().unwrap().push(invalid);
            assert!(recover(&history, Some(&bad)).is_err());
        }
        journal["calls"][1]["status"] = json!("approved");
        assert!(recover(&history, Some(&journal)).is_err());
    }

    #[test]
    fn archived_collection_marker_only_survives_on_its_collection_call() {
        let calls = ["fleet_collect", "read"].map(|name| {
            json!({"id":name,"type":"function",
            "function":{"name":name,"arguments":"{}"}})
        });
        let receipt = json!({"fleet":"fixture","output_id":"key"});
        let results = ["fleet_collect", "read"].map(|id| {
            json!({"id":id,"status":"finished",
            "result":{"output":"saved","_i_fleet_collection":receipt}})
        });
        let journal = json!({"assistant":{"role":"assistant","tool_calls":calls},"calls":results});
        let rows = recover(
            &[json!({"role":"system","content":"rules"})],
            Some(&journal),
        )
        .unwrap();
        assert_eq!(rows[2]["_i_fleet_collection"], receipt);
        assert!(rows[3].get("_i_fleet_collection").is_none());
    }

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
            {"id":"completed","status":"finished","result":{"output":"saved","_i_goal_receipt":"done"}},
            {"id":"unknown","status":"started"},{"id":"queued","status":"pending"},
            {"id":"approval","status":"waiting_approval"},{"id":"executing","status":"executing"},
        ]});
        let recovered = recover(&history, Some(&journal)).unwrap();
        assert_eq!(recovered[3]["content"], "saved");
        assert_eq!(recovered[3]["_i_goal_receipt"], "done");
        let mut partial = journal.clone();
        partial["calls"][0]["result"]["_i_archive_pending"] = json!(true);
        assert_eq!(
            recover(&history, Some(&partial)).unwrap()[3]["_i_tool_outcome"],
            "output_unavailable"
        );
        partial["calls"][0]["result"]
            .as_object_mut()
            .unwrap()
            .remove("_i_archive_pending");
        partial["calls"][0]["result"]["_i_output_pending"] = json!(true);
        let row = &recover(&history, Some(&partial)).unwrap()[3];
        assert_eq!(row["_i_tool_outcome"], "output_unavailable");
        assert!(
            i_protocol::goal_progress::Work::default()
                .observe(row)
                .is_err()
        );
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
