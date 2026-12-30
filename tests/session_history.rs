#![cfg(feature = "native")]

mod support;

use anyhow::Result;
use i_session::session_log::{Writer, inspect};
use serde_json::{Value, json};
use std::{path::Path, process::Command};

fn history(root: &Path, args: &[&str]) -> Result<(Vec<Value>, String)> {
    let mut command = Command::new(env!("CARGO_BIN_EXE_i"));
    support::isolate(&mut command, root);
    let output = command
        .current_dir(root)
        .args(["--session", "saved.json", "--sessions"])
        .args(args)
        .output()?;
    let status = String::from_utf8(output.stderr)?;
    assert!(output.status.success(), "{args:?}: {status}");
    let stdout = String::from_utf8(output.stdout)?;
    assert!(stdout.is_empty() || stdout.ends_with('\n'));
    let rows = stdout
        .lines()
        .map(serde_json::from_str)
        .collect::<serde_json::Result<_>>()?;
    Ok((rows, status))
}

#[test]
fn history_search_only_excerpts_dialogue_text_at_utf8_byte_offsets() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dunce::canonicalize(dir.path())?;
    let path = root.join("saved.json");
    let rows = [
        json!({"role":"user","content":[
            {"type":"input_text","text":"é"},
            {"type":"image_url","text":"match metadata","image_url":{"url":"match"}},
            {"type":"text","text":""},
            {"type":"text","text":"文match here"}
        ]}),
        json!({"role":"assistant","content":[
            {"type":"output_text","text":"ma"},{"type":"text","text":"tch"}
        ]}),
        json!({"role":"assistant","content":null,"tool_calls":[{"id":"match"}]}),
        json!({"role":"tool","content":format!("àmatch{}", "文".repeat(130))}),
    ];
    Writer::open(&path, &root)?.commit(&rows, &Value::Null)?;
    let before = inspect(&path)?;
    let (hits, status) = history(&root, &["search", "--history-query", "match"])?;
    assert_eq!(
        hits,
        [
            json!([0, "user", "é\n文".len(), "match here"]),
            json!([3, "tool", "à".len(), format!("match{}", "文".repeat(123))]),
        ]
    );
    assert!(!status.contains("metadata"));
    assert!(!status.contains("--history-start"));
    let (split, _) = history(&root, &["search", "--history-query", "ma\ntch"])?;
    assert!(split.is_empty());
    assert_eq!(inspect(&path)?, before);
    Ok(())
}

#[test]
fn history_cursor_tracks_scanned_rows_not_matches_or_page_size() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dunce::canonicalize(dir.path())?;
    let path = root.join("saved.json");
    let mut rows = vec![json!({"role":"user","content":"skip"}); 4097];
    for n in 0..51 {
        rows.push(json!({"role":"user","content":format!("hit {n}")}));
    }
    Writer::open(&path, &root)?.commit(&rows, &Value::Null)?;
    let query = ["search", "--history-query", "hit"];
    let (empty, status) = history(&root, &query)?;
    assert!(empty.is_empty());
    assert!(status.contains("--history-start 4096]"), "{status}");
    let next = |start| history(&root, &[&query[..], &["--history-start", start]].concat());
    let (hits, status) = next("4096")?;
    assert_eq!(hits.len(), 50);
    for (n, row) in hits.iter().enumerate() {
        assert_eq!(*row, json!([4097 + n, "user", 0, format!("hit {n}")]));
    }
    assert!(status.contains("--history-start 4147]"), "{status}");
    let (last, status) = next("4147")?;
    assert_eq!(last, [json!([4147, "user", 0, "hit 50"])]);
    assert!(!status.contains("--history-start"));
    let (page, status) = history(&root, &["page", "--history-start", "4095"])?;
    assert_eq!(page.len(), 50);
    assert_eq!(page[0], json!([4095, rows[4095]]));
    assert_eq!(page[49], json!([4144, rows[4144]]));
    assert!(status.contains("--history-start 4145]"), "{status}");
    assert_eq!(inspect(&path)?["messages"], json!(rows));
    Ok(())
}
