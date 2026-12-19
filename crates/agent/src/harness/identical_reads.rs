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
                if matches!(f["name"].as_str(), Some("read" | "shell")) {
                    if let (Some(id), Some(args)) = (call["id"].as_str(), f["arguments"].as_str()) {
                        batch.insert(id, (args, f["name"] == "shell"));
                    }
                } else {
                    // A tool can mutate the workspace, including through a plugin.
                    seen.clear();
                }
            }
            continue;
        }
        let Some((args, shell)) = row["tool_call_id"].as_str().and_then(|id| batch.remove(id))
        else {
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
        let (header, body) = if shell {
            let Some((status, body)) = output.split_once('\n') else {
                continue;
            };
            if !status.starts_with(
                "status: exit status: 0; timed_out: false; cancelled: false; elapsed: ",
            ) || !body.starts_with("stdout:\n")
                || !body.contains("\nstderr:\n")
                || body.len() < 1024
                || body.contains("[...")
            {
                continue;
            }
            (status, body)
        } else {
            ("", output)
        };
        // Compare both streams after execution; keep this invocation's timing.
        let original = *seen.entry((shell, args, body)).or_insert(index);
        if index != original {
            let label = if shell {
                format!("{header}\n[Shell completed: same command and output as")
            } else {
                "[Read completed: identical to".into()
            };
            // Only collapse plain, single-call pairs. Native replay metadata
            // and mixed batches must stay bound to the exact original call.
            let pair = shell && args.len() >= 512 && index > 0 && {
                let call = &view[index - 1];
                call["role"] == "assistant"
                    && (call["content"].is_null() || call["content"] == "")
                    && call["tool_calls"]
                        .as_array()
                        .is_some_and(|calls| calls.len() == 1)
                    && call.as_object().is_some_and(|obj| {
                        obj.keys()
                            .all(|k| matches!(k.as_str(), "role" | "content" | "tool_calls"))
                    })
                    && row.as_object().is_some_and(|obj| {
                        obj.keys()
                            .all(|k| matches!(k.as_str(), "role" | "content" | "tool_call_id"))
                    })
            };
            changes.push((index, original, label, pair));
        }
    }
    let removed: Vec<_> = changes
        .iter()
        .filter(|change| change.3)
        .map(|change| change.0)
        .collect();
    for (index, original, label, pair) in changes {
        let original = original - removed.partition_point(|&i| i < original);
        let content = json!(format!(
            "{label} projected row {original} (zero-based). Reuse its contents.]"
        ));
        if pair {
            view.to_mut()[index - 1] = json!({"role":"assistant","content":content});
        } else {
            view.to_mut()[index]["content"] = content;
        }
    }
    if !removed.is_empty() {
        let mut next = removed.into_iter().peekable();
        let mut index = 0;
        view.to_mut().retain(|_| {
            let keep = next.next_if_eq(&index).is_none();
            index += 1;
            keep
        });
    }
}

#[test]
fn repeated_long_commands_keep_references_stable_and_native_pairs_intact() {
    let mut rows = vec![
        json!({"role":"system","content":"rules"}),
        json!({"role":"user","content":"task"}),
    ];
    for (i, cmd) in ["a", "a", "b", "b", "b"].into_iter().enumerate() {
        let mut call = json!({"role":"assistant","content":"","tool_calls":[{"id":i.to_string(),"type":"function","function":{"name":"shell","arguments":json!({"command":cmd.repeat(600)}).to_string()}}]});
        if i == 4 {
            call["_responses_output"] = json!([]);
        }
        rows.push(call);
        rows.push(json!({"role":"tool","tool_call_id":i.to_string(),"content":format!("status: exit status: 0; timed_out: false; cancelled: false; elapsed: {i}s; timeout: 10s\nstdout:\n{}\nstderr:\n","x".repeat(1500))}));
    }
    let mut view = Cow::Borrowed(rows.as_slice());
    compact(&mut view);
    assert_eq!(view.len(), 10);
    assert!(view[4]["content"].as_str().unwrap().contains("row 3"));
    assert!(view[7]["content"].as_str().unwrap().contains("row 6"));
    assert_eq!(view[8], rows[10]);
    assert_eq!(view[9]["tool_call_id"], "4");
    assert!(crate::history::checked_history(json!(view)).is_ok());
}

#[test]
fn shell_receipts_keep_timing_and_never_hide_failures_or_changes() {
    let mut rows = Vec::new();
    for (i, (cmd, exit, err)) in [
        ("ls", 0, ""),
        ("ls", 0, ""),
        ("ls", 1, ""),
        ("ls", 0, "warn"),
        ("pwd", 0, ""),
        ("ls", 0, ""),
    ]
    .into_iter()
    .enumerate()
    {
        if i == 5 {
            rows.push(json!({"role":"user","content":"new"}));
        }
        rows.push(json!({"role":"assistant","tool_calls":[{"id":i.to_string(),"function":{"name":"shell","arguments":json!({"command":cmd}).to_string()}}]}));
        rows.push(json!({"role":"tool","tool_call_id":i.to_string(),"content":format!("status: exit status: {exit}; timed_out: false; cancelled: false; elapsed: {i}s; timeout: 10s\nstdout:\n{}\nstderr:\n{err}","x".repeat(1500))}));
    }
    let mut view = Cow::Borrowed(rows.as_slice());
    compact(&mut view);
    let duplicate = view[3]["content"].as_str().unwrap();
    assert!(duplicate.contains("elapsed: 1s") && duplicate.contains("row 1"));
    assert_eq!(view[..3], rows[..3]);
    assert_eq!(view[4..], rows[4..]);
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
