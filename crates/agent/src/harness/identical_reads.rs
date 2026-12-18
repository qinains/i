//! Request-only compression. Never suppress a read, mutate its receipt,
//! or refer to a source that was removed by an edit or fold.
use serde_json::{Value, json};
use std::{borrow::Cow, collections::HashMap};

pub(super) fn compact(view: &mut Cow<'_, [Value]>) {
    let mut batch = HashMap::new();
    let mut seen = HashMap::new();
    let mut changes = Vec::new();
    for (index, row) in view.iter().enumerate() {
        if row["role"] != "tool" {
            batch.clear();
            if row["role"] != "assistant" {
                seen.clear();
                continue;
            }
            for call in row["tool_calls"].as_array().into_iter().flatten() {
                let f = &call["function"];
                if f["name"] == "read" {
                    if let (Some(id), Some(args)) = (call["id"].as_str(), f["arguments"].as_str()) {
                        batch.insert(id, args);
                    }
                } else {
                    // A tool can mutate the workspace, including through a plugin.
                    seen.clear();
                }
            }
            continue;
        }
        let Some(args) = row["tool_call_id"].as_str().and_then(|id| batch.remove(id)) else {
            continue;
        };
        let Some(output) = row["content"].as_str() else {
            continue;
        };
        if output.len() < 1024
            || output.starts_with("ERROR:")
            || output.starts_with('[')
            || output.contains("\"error\"")
            || output.contains("[Tool output ")
        {
            continue;
        }
        // HashMap checks equality of both strings, not just a content digest.
        let original = *seen.entry((args, output)).or_insert(index);
        if index != original {
            changes.push((index, original));
        }
    }
    for (index, original) in changes {
        view.to_mut()[index]["content"] = json!(format!(
            "[Read completed: identical to earlier read at projected row {original} (zero-based). Reuse its contents.]"
        ));
    }
}

#[test]
fn only_identical_visible_reads_in_one_turn_are_replaced() {
    let mut rows = vec![
        json!({"role":"system","content":"rules"}),
        json!({"role":"user","content":"check"}),
    ];
    let text = "file text".repeat(200);
    for (i, (name, args, output)) in [
        ("read", "a", text.clone()),
        ("read", "b", text.clone()),
        ("read", "a", text.clone()),
        ("read", "a", format!("{text}changed")),
        ("edit", "a", text.clone()),
        ("read", "a", text.clone()),
        ("read", "a", format!("ERROR: {text}")),
        ("read", "a", format!("ERROR: {text}")),
    ]
    .into_iter()
    .enumerate()
    {
        let id = format!("c{i}");
        rows.push(json!({"role":"assistant","tool_calls":[{"id":id,"function":{"name":name,"arguments":args}}]}));
        rows.push(json!({"role":"tool","tool_call_id":id,"content":output}));
    }
    let mut view = Cow::Borrowed(rows.as_slice());
    compact(&mut view);
    assert!(view[7]["content"].as_str().unwrap().contains("row 3"));
    assert_eq!(view[7]["tool_call_id"], "c2");
    assert_eq!(rows[7]["content"], text);
    assert_eq!(view[8..], rows[8..]);
    assert_eq!(view[..7], rows[..7]);
    let mut folded = Cow::Borrowed(&rows[4..]);
    compact(&mut folded);
    assert_eq!(folded[3], rows[7]);
}
