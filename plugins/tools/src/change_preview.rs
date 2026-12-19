use serde_json::{Value, json};
use similar::{ChangeTag, TextDiff};

const MAX_INPUT: usize = 256 * 1024;
const MAX_LINES: usize = 8192;
const MAX_ROWS: usize = 64;
const MAX_ROW_BYTES: usize = 240;

pub(super) fn unavailable(path: &str) -> Value {
    json!({"path":super::text::clip(path, 512),"rows":[],"omitted":true})
}

pub fn preview(path: &str, before: Option<&str>, after: &str) -> Value {
    let old = before.unwrap_or("");
    if old == after
        || old.len().max(after.len()) > MAX_INPUT
        || old.lines().count().max(after.lines().count()) > MAX_LINES
    {
        return if old == after {
            json!({"path":super::text::clip(path, 512),"rows":[],"new_file":before.is_none()})
        } else {
            unavailable(path)
        };
    }
    let diff = TextDiff::configure()
        .timeout(std::time::Duration::from_millis(40))
        .diff_lines(old, after);
    let mut rows = Vec::new();
    let mut truncated = false;
    let mut bytes = 0;
    'groups: for (index, group) in diff.grouped_ops(2).into_iter().enumerate() {
        if rows.len() >= MAX_ROWS {
            truncated = true;
            break;
        }
        if index != 0 {
            rows.push(json!({"kind":"gap"}));
        }
        for op in &group {
            for change in diff.iter_changes(op) {
                if rows.len() >= MAX_ROWS || bytes >= 12_000 {
                    truncated = true;
                    break 'groups;
                }
                let text = change.value().strip_suffix('\n').unwrap_or(change.value());
                let text = text.strip_suffix('\r').unwrap_or(text);
                let shortened = text.len() > MAX_ROW_BYTES;
                bytes += 96 + text.len().min(MAX_ROW_BYTES);
                rows.push(json!({
                    "kind": match change.tag() {ChangeTag::Equal=>"context",ChangeTag::Delete=>"remove",ChangeTag::Insert=>"add"},
                    "old":change.old_index().map(|n|n+1), "new":change.new_index().map(|n|n+1),
                    "text":if shortened {format!("{}...", &text[..text.floor_char_boundary(MAX_ROW_BYTES)])} else {text.into()},
                    "no_newline":change.missing_newline(),
                }));
            }
        }
    }
    let (mut added, mut removed) = (0, 0);
    for op in diff.ops() {
        if op.tag() != similar::DiffTag::Equal {
            added += op.new_range().len();
            removed += op.old_range().len();
        }
    }
    json!({"path":super::text::clip(path, 512),"rows":rows,"truncated":truncated,"new_file":before.is_none(),"added":added,"removed":removed})
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn comparisons_use_actual_line_numbers_and_split_distant_changes() {
        let middle = (1..=12).map(|i| format!("same {i}\n")).collect::<String>();
        let diff = preview(
            "f",
            Some(&format!("before\n{middle}last\n")),
            &format!("after\n{middle}tail"),
        );
        let rows = diff["rows"].as_array().unwrap();
        assert_eq!(rows[0]["kind"], "remove");
        assert_eq!(rows[1]["new"], 1);
        assert!(rows.iter().any(|r| r["kind"] == "gap"));
        assert!(
            rows.iter()
                .any(|r| r["new"] == 14 && r["no_newline"] == true)
        );
        assert!(preview("f", None, &"x".repeat(MAX_INPUT + 1))["omitted"] == true);
    }
}
