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

pub fn context_report(history: &[Value], folds: Value, previous: Option<Value>) -> Value {
    let mut run = super::harness::Run::new();
    run.restore_folds(history, folds);
    let folds = run.fold_snapshot();
    let view = run.request_view(history);
    let note = folds["prefix_summary"]["note"].as_str();
    let measure = |messages: &[Value]| {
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
        }
        (bytes, images, roles)
    };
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
    report["text_bytes_removed"] = json!(original_bytes.saturating_sub(projected_bytes));
    report["images_omitted"] = json!(original_images.saturating_sub(projected_images));
    report["summary_preview"] =
        json!(note.map(|text| &text[..text.floor_char_boundary(text.len().min(700))]));
    report["recent_user_indexes"] = json!(indexes);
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
