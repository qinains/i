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

pub fn context_report(history: &[Value], folds: Value, can_undo: bool) -> Value {
    let mut run = super::harness::Run::new();
    run.restore_folds(history, folds);
    let folds = run.fold_snapshot();
    let view = run.project(history);
    let count = |name: &str| folds[name].as_object().map_or(0, serde_json::Map::len);
    let cut = folds["prefix_summary"]["cut"].as_u64();
    let note = folds["prefix_summary"]["note"].as_str();
    let measure = |messages: &[Value]| {
        messages
            .iter()
            .fold((0usize, 0usize), |(bytes, images), message| {
                let content = &message["content"];
                let text = content.as_str().map_or(0, str::len);
                content.as_array().into_iter().flatten().fold(
                    (bytes + text, images),
                    |(bytes, images), part| {
                        (
                            bytes + part["text"].as_str().map_or(0, str::len),
                            images + usize::from(part["type"] == "image_url"),
                        )
                    },
                )
            })
    };
    let (original_bytes, original_images) = measure(history);
    let (projected_bytes, projected_images) = measure(&view);
    let indexes: Vec<_> = history
        .iter()
        .enumerate()
        .filter(|(_, m)| super::compression::user_input(m))
        .map(|(i, _)| i)
        .rev()
        .take(8)
        .collect();
    json!({"original_messages":history.len(),"projected_messages":view.len(),"summary_cut":cut,
        "text_bytes_removed":original_bytes.saturating_sub(projected_bytes),"images_omitted":original_images.saturating_sub(projected_images),
        "summary_preview":note.map(|text|&text[..text.floor_char_boundary(text.len().min(700))]),
        "folded_tool_batches":folds.as_object().map_or(0,|rows|rows.keys().filter(|key|key.parse::<usize>().is_ok()).count()),
        "folded_replies":count("reply_folds"),"folded_inputs":count("input_folds"),
        "folded_images":count("image_folds"),"folded_attempts":count("attempt_folds"),
        "recent_user_indexes":indexes,"can_undo":can_undo})
}

pub fn branch_json(history: &str, folds: &str, at: Option<usize>) -> Result<Value> {
    let history: Vec<Value> = serde_json::from_str(history).context("invalid history")?;
    branch(&history, serde_json::from_str(folds)?, at)
}
