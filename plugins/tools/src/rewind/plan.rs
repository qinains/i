use super::{FileChange, display};
use crate::platform::FileSystem;
use anyhow::{Context, Result, ensure};
use serde_json::Value;
#[cfg(test)]
use serde_json::json;

fn rewind_group(rows: &[Value]) -> Option<String> {
    let turn = rows.first()?["turn"].as_str()?;
    (turn.len() == 32
        && turn.bytes().all(|c| c.is_ascii_hexdigit())
        && rows
            .iter()
            .enumerate()
            .all(|(i, r)| r["turn"] == turn && r["position"].as_u64() == Some(i as u64)))
    .then(|| format!("turn-{turn}-{}", rows.len()))
}

#[test]
fn group_preview_id_rejects_truncated_or_extended_groups() {
    let rows: Vec<_> = (0..3)
        .map(|i| json!({"position":i,"turn":"a".repeat(32)}))
        .collect();
    assert_ne!(rewind_group(&rows), rewind_group(&rows[..2]));
    assert!(rewind_group(&rows[1..]).is_none());
    assert!(rewind_group(&[rows[0].clone(), rows[2].clone()]).is_none());
}

fn rewind_change(row: &Value) -> Result<FileChange> {
    let mut row = row.clone();
    if let Some(fields) = row.as_object_mut() {
        fields.remove("position");
        fields.remove("turn");
    }
    Ok(serde_json::from_value(row)?)
}

pub fn list(changes: &[Value]) -> String {
    let mut lines = Vec::new();
    for group in changes.chunk_by(|a, b| a["turn"] == b["turn"]).rev() {
        if let Some(key) = rewind_group(group) {
            lines.push(format!("{key}  ({} recorded changes)", group.len()));
        }
        for record in group.iter().rev() {
            lines.push(format!(
                "{}  {}",
                record["id"].as_str().unwrap_or_default(),
                display(record["path"].as_str().unwrap_or_default())
            ));
        }
    }
    if lines.is_empty() {
        "No saved structured file changes.".into()
    } else {
        lines.join("\n")
    }
}

#[derive(serde::Serialize)]
pub struct Review {
    pub text: String,
    pub page: usize,
    pub pages: usize,
    pub files: usize,
}

fn resolve(changes: &[Value], id: &str) -> Result<Vec<FileChange>> {
    let plan = if id.starts_with("turn-") {
        let group = changes
            .chunk_by(|a, b| a["turn"] == b["turn"])
            .find(|group| rewind_group(group).as_deref() == Some(id))
            .context(
                "unknown, incomplete or changed turn; preview the retained files separately",
            )?;
        FileChange::combine(
            group
                .iter()
                .map(rewind_change)
                .collect::<Result<Vec<_>>>()?,
        )?
    } else {
        vec![rewind_change(
            changes
                .iter()
                .rev()
                .find(|value| value["id"] == id)
                .context("unknown file change ID")?,
        )?]
    };
    ensure!(!plan.is_empty(), "no net changes to rewind");
    Ok(plan)
}

/// Caller holds the workspace lease for the complete check/apply sequence.
pub async fn review<F: FileSystem>(
    fs: &F,
    changes: &[Value],
    id: &str,
    apply: bool,
    check_path: impl Fn(&str) -> Result<()>,
) -> Result<Review> {
    review_with_intent(fs, changes, id, apply, check_path, None, |_| Ok(())).await
}

/// A durable intent binds recovery to the same ordered set of validated
/// changes. No caller-supplied paths or contents are taken from the intent.
pub async fn review_with_intent<F: FileSystem>(
    fs: &F,
    changes: &[Value],
    id: &str,
    apply: bool,
    check_path: impl Fn(&str) -> Result<()>,
    pending: Option<&[String]>,
    begin: impl FnOnce(&[String]) -> Result<()>,
) -> Result<Review> {
    let (id, page) = match id.split_once('@') {
        Some((base, number)) => {
            ensure!(!apply, "page numbers are for preview only");
            (
                base,
                number.parse::<usize>().context("invalid preview page")?,
            )
        }
        None => (id, 1),
    };
    let plan = resolve(changes, id)?;
    let keys: Vec<_> = plan.iter().map(|change| change.id.clone()).collect();
    if let Some(saved) = pending {
        ensure!(
            saved == keys && keys.len() > 1,
            "rewind recovery plan changed"
        );
    }
    let mut remaining = Vec::new();
    let mut lines = Vec::new();
    let mut pages = 1;
    for change in &plan {
        check_path(&change.path)?;
        if pending.is_some() {
            let path = fs.resolve_path(&change.path, false)?;
            if super::read(fs, &path).await? == change.before {
                lines.push(format!("Already restored: {}", display(&change.path)));
                continue;
            }
        }
        let (diff, count) = change.preview_page(fs, page).await?;
        remaining.push(change);
        pages = pages.max(count);
        if !apply && !diff.is_empty() {
            lines.push(diff);
        }
    }
    ensure!(page <= pages, "preview page out of range (1..={pages})");
    if apply {
        if pending.is_none() && keys.len() > 1 {
            begin(&keys)?;
        }
        let done = plan.len() - remaining.len();
        for (index, change) in remaining.into_iter().enumerate() {
            let n = done + index;
            let diff = change.apply(fs, true).await.with_context(|| {
                format!(
                    "rewind stopped after {n}/{} files; inspect workspace",
                    plan.len()
                )
            })?;
            lines.push(diff);
        }
    }
    Ok(Review {
        text: lines.join("\n"),
        page,
        pages,
        files: plan.len(),
    })
}
