//! User-only session operations. History and workspace files are separate.
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::collections::BTreeSet;

pub fn branch(history: &[Value], folds: Value, at: Option<usize>) -> Result<Value> {
    ensure!(!history.is_empty(), "no saved history to fork");
    let end = at.unwrap_or(history.len());
    if at.is_some() {
        ensure!(
            end > 0 && history.get(end).is_some_and(super::compression::user_input),
            "fork index must identify a user input; it and later messages are omitted"
        );
    }
    let history = super::history::checked_history(json!(&history[..end]))?;
    let mut run = super::harness::Run::new();
    run.restore_folds(&history, folds);
    let outputs = history
        .iter()
        .filter(|message| message["role"] == "tool")
        .filter_map(|message| message["content"].as_str())
        .filter_map(|text| {
            text.lines()
                .next()?
                .strip_prefix("[Tool output ")?
                .split_once(':')
                .map(|(id, _)| id)
        })
        .filter(|id| {
            !id.is_empty()
                && id.len() <= 96
                && id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')
        })
        .collect::<BTreeSet<_>>();
    Ok(json!({"history":history,"folds":run.fold_snapshot(),"outputs":outputs}))
}

/// Visible text and arguments only. Never count opaque replay data or base64 as text.
pub fn context_sizes(
    messages: &[Value],
) -> (
    usize,
    usize,
    std::collections::BTreeMap<&'static str, usize>,
) {
    let mut roles = std::collections::BTreeMap::new();
    let mut bytes = 0;
    let mut images = 0;
    for message in messages {
        let content = &message["content"];
        let mut text = content.as_str().map_or(0, str::len);
        for part in content.as_array().into_iter().flatten() {
            text += part["text"].as_str().map_or(0, str::len);
            images += usize::from(matches!(
                part["type"].as_str(),
                Some("image_url" | "input_image" | "image")
            ));
        }
        bytes += text;
        let role = match message["role"].as_str() {
            Some("system") => "system",
            Some("user") => "user",
            Some("assistant") => "assistant",
            Some("tool") => "tool",
            _ => "other",
        };
        *roles.entry(role).or_insert(0usize) += text;
        if role == "assistant" {
            let args: usize = message["tool_calls"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|call| call["function"]["arguments"].as_str())
                .map(str::len)
                .sum();
            if args > 0 {
                *roles.entry("tool_arguments").or_default() += args;
                bytes += args;
            }
        }
    }
    (bytes, images, roles)
}

fn projection_delta(before: &Value, after: &Value) -> Value {
    let changes = |old: &Value, new: &Value| {
        let changed = |a: &Value, b: &Value| {
            a.as_object()
                .into_iter()
                .flatten()
                .filter(|(k, v)| {
                    k.split(':').all(|part| part.parse::<usize>().is_ok()) && b.get(*k) != Some(*v)
                })
                .map(|(k, _)| k.clone())
                .take(24)
                .collect::<Vec<_>>()
        };
        json!({"removed_or_replaced":changed(old,new),"added_or_replaced":changed(new,old)})
    };
    json!({"tool_batches":changes(before,after),
        "images":changes(&before["image_folds"],&after["image_folds"]),
        "replies":changes(&before["reply_folds"],&after["reply_folds"]),
        "summary_changed":before["prefix_summary"]!=after["prefix_summary"]})
}

#[test]
fn projection_delta_shows_indices_without_disclosing_notes() {
    let diff = projection_delta(
        &json!({"2":"secret","reply_folds":{"3":"secret"}}),
        &json!({"2":"replacement","image_folds":{"5:0":"secret"}}),
    );
    assert_eq!(diff["tool_batches"]["added_or_replaced"], json!(["2"]));
    assert_eq!(diff["replies"]["removed_or_replaced"], json!(["3"]));
    assert_eq!(diff["images"]["added_or_replaced"], json!(["5:0"]));
    assert!(!diff.to_string().contains("secret"));
}

/// Compare adjacent saved projections over the same original history. The
/// ordinary report contains indices only; excerpts require an explicit index.
pub fn version_report(
    history: &[Value],
    versions: &[&Value],
    index: Option<usize>,
) -> Result<Value> {
    let current = *versions.first().context("missing current projection")?;
    let Some(index) = index else {
        let mut report =
            context_report(history, current.clone(), versions.get(1).copied().cloned());
        if versions.len() > 1 {
            report["preview_command"] = json!("/context diff [1-4]");
            report["fold_changes_newest_first"] = json!(
                versions
                    .windows(2)
                    .map(|p| projection_delta(p[1], p[0]))
                    .collect::<Vec<_>>()
            );
            report["undo_depth"] = json!(versions.len() - 1);
        }
        return Ok(report);
    };
    let current = *versions
        .get(index.checked_sub(1).context("invalid fold index")?)
        .context("no such fold version")?;
    let prior = *versions.get(index).context("no such fold version")?;
    let project = |snapshot: &Value| {
        let mut run = super::harness::Run::new();
        run.restore_folds(history, snapshot.clone());
        run.request_view(history)
    };
    let after = project(current);
    let before = project(prior);
    let start = before
        .iter()
        .zip(after.iter())
        .take_while(|(a, b)| a == b)
        .count();
    let tail = before[start..]
        .iter()
        .rev()
        .zip(after[start..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let preview = |rows: &[Value]| {
        let changed = &rows[start..rows.len() - tail];
        let samples:Vec<_>=changed.iter().take(24).enumerate().map(|(i,row)|{
            // Explicit local inspection only. Never dump raw message objects,
            // system prompts, attachments, tool arguments or reasoning fields.
            let role=match row["role"].as_str(){
                Some("assistant")=>"assistant",
                Some("tool")=>"tool",
                _=>return json!({"row":start+i,"omitted":true}),
            };
            let text=row["content"].as_str();
            json!({"row":start+i,"role":role,"text":text.map(|s|&s[..s.floor_char_boundary(s.len().min(1024))]),"bytes":text.map(str::len)})
        }).collect();
        json!({"rows":samples,"omitted_rows":changed.len().saturating_sub(24)})
    };
    Ok(
        json!({"version":index,"changes":projection_delta(prior,current),"before":preview(&before),"after":preview(&after)}),
    )
}

pub fn context_report(history: &[Value], folds: Value, previous: Option<Value>) -> Value {
    let mut run = super::harness::Run::new();
    run.restore_folds(history, folds);
    let folds = run.fold_snapshot();
    let view = run.request_view(history);
    let note = folds["prefix_summary"]["note"].as_str();
    let measure = context_sizes;
    let (original_bytes, original_images, original_roles) = measure(history);
    let (projected_bytes, projected_images, projected_roles) = measure(&view);
    let indexes: Vec<_> = history
        .iter()
        .enumerate()
        .filter(|(_, m)| super::compression::user_input(m))
        .map(|(i, _)| i)
        .rev()
        .take(8)
        .collect();
    let mut report = json!(i_context_budget::ProjectionStats::from_snapshot(
        history.len(),
        &folds
    ));
    report["projected_messages"] = json!(view.len());
    let mut batches: Vec<_> = folds
        .as_object()
        .into_iter()
        .flat_map(|map| map.keys())
        .filter_map(|key| key.parse::<usize>().ok())
        .collect();
    batches.sort_unstable_by(|a, b| b.cmp(a));
    batches.truncate(12);
    report["latest_folded_batch_indexes"] = json!(batches);
    report["text_bytes_removed"] = json!(original_bytes.saturating_sub(projected_bytes));
    report["images_omitted"] = json!(original_images.saturating_sub(projected_images));
    report["summary_preview"] =
        json!(note.map(|text| &text[..text.floor_char_boundary(text.len().min(700))]));
    report["recent_user_indexes"] = json!(indexes);
    let tokens = projected_roles
        .iter()
        .map(|(role, n)| (*role, n.div_ceil(4)))
        .collect::<std::collections::BTreeMap<_, _>>();
    let total = tokens.values().sum::<usize>();
    report["estimated_text_tokens"] = json!({
        "basis":"UTF-8 bytes / 4, excludes images, schema and provider framing",
        "total":total,
        "by_role":tokens.iter().map(|(role,count)| (*role,json!({"tokens":count,"percent":(count*1000).checked_div(total).map(|p|p as f64/10.0)}))).collect::<std::collections::BTreeMap<_,_>>()
    });
    report["text_bytes"] = json!({"original":original_bytes,"projected":projected_bytes,
        "original_by_role":original_roles,"projected_by_role":projected_roles,
        "saved_percent":(original_bytes.saturating_sub(projected_bytes)*100).checked_div(original_bytes)});
    report["can_undo"] = json!(previous.is_some());
    if let Some(snapshot) = previous {
        let mut prior = super::harness::Run::new();
        prior.restore_folds(history, snapshot);
        let before = prior.request_view(history);
        let common = before
            .iter()
            .zip(view.iter())
            .take_while(|(a, b)| a == b)
            .count();
        let suffix = before[common..]
            .iter()
            .rev()
            .zip(view[common..].iter().rev())
            .take_while(|(a, b)| a == b)
            .count();
        let (old_bytes, old_images, _) = measure(&before);
        report["previous_projection"] = json!({"messages":before.len(),"text_bytes":old_bytes,"images":old_images,
            "text_bytes_delta":projected_bytes as i64-old_bytes as i64,
            "unchanged_prefix":common,"unchanged_tail":suffix,
            "replaced_rows":before.len()-common-suffix,"replacement_rows":view.len()-common-suffix});
    }
    report
}

#[test]
fn context_report_compares_the_last_projection_without_dumping_hidden_text() {
    let history = vec![
        json!({"role":"system","content":"rules"}),
        json!({"role":"user","content":"task"}),
        json!({"role":"assistant","content":"sensitive".repeat(3000)}),
        json!({"role":"user","content":"next"}),
    ];
    let mut run = super::harness::Run::new();
    run.context_history(&history, &json!({"action":"fold_reply","index":2}))
        .unwrap();
    let report = context_report(&history, run.fold_snapshot(), Some(Value::Null));
    assert_eq!(report["text_bytes"]["original_by_role"]["assistant"], 27000);
    assert_eq!(report["previous_projection"]["unchanged_prefix"], 2);
    assert_eq!(report["previous_projection"]["unchanged_tail"], 1);
    assert!(report["estimated_text_tokens"]["by_role"]["user"]["percent"].is_number());
    assert!(
        report["previous_projection"]["text_bytes_delta"]
            .as_i64()
            .unwrap()
            < 0
    );
    assert!(!report.to_string().contains("sensitive"));
}

pub fn branch_json(history: &str, folds: &str, at: Option<usize>) -> Result<Value> {
    let history: Vec<Value> = serde_json::from_str(history).context("invalid history")?;
    branch(&history, serde_json::from_str(folds)?, at)
}
