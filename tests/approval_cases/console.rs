use super::*;
use anyhow::Result;

struct ShellTurn {
    files: Vec<Value>,
    receipt: String,
    state: Value,
}

fn shell_turn(root: &Path, command: &str, policy: Value, paths: Value) -> Result<ShellTurn> {
    let session = root.join("session.json");
    let settings = root.join("config.json");
    fs::write(
        &settings,
        json!({"tool_policy":policy,"network_retries":0}).to_string(),
    )?;
    let (base, fixture) = server(vec![
        (200, tool_reply("shell", json!({"command":command}))),
        (200, final_reply()),
    ]);
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_i"));
    support::isolate(&mut cmd, root);
    let out = cmd
        .arg("-C")
        .arg(root)
        .arg("--session")
        .arg(&session)
        .arg("--config")
        .arg(settings)
        .args([
            "--base-url",
            &base,
            "--model",
            "fixture",
            "--allow-unsandboxed-shell",
            "review local changes",
        ])
        .env("I_CONSOLE_TOOL_DETAILS", "1")
        .env("I_APPROVAL_TOKEN", "fixture")
        .env("I_SHELL_REWIND_PATHS", paths.to_string())
        .env_remove("I_NO_SHELL_DIFF")
        .stdin(Stdio::null())
        .output()?;
    let log = String::from_utf8(out.stderr)?;
    assert!(out.status.success(), "{log}");
    let requests = fixture.join().unwrap();
    assert_eq!(requests.len(), 2);
    let result = requests[1]["messages"].as_array().unwrap().last().unwrap();
    assert_eq!(result["role"], "tool");
    assert_eq!(result["tool_call_id"], "call_1");
    assert!(result.get("_i_tool_diff").is_none());
    let events = log
        .split('\x1e')
        .filter_map(|item| item.strip_prefix("fixture:tool-view:"))
        .map(serde_json::from_str::<Value>)
        .collect::<serde_json::Result<Vec<_>>>()?;
    let completed: Vec<_> = events
        .iter()
        .filter(|item| item["type"] == "tool_result")
        .collect();
    assert_eq!(completed.len(), 1, "{events:?}");
    let files = completed[0]["display"]["diff"]["files"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let state = i_session::session_log::inspect(&session)?;
    assert!(state["journal"].is_null());
    assert!(!requests[1].to_string().contains("original fixture line"));
    Ok(ShellTurn {
        files,
        receipt: result["content"].as_str().unwrap().to_owned(),
        state,
    })
}

#[test]
fn shell_review_is_not_permission_and_only_explicit_paths_can_be_rewound() -> Result<()> {
    for (policy, reason) in [
        (json!({"deny":[{"tool":"shell"}]}), "denied by host policy"),
        (
            json!({"require_confirmation":[{"tool":"shell"}]}),
            "user denied",
        ),
    ] {
        let dir = tempfile::tempdir()?;
        let result = shell_turn(
            dir.path(),
            "printf unexpected > note",
            policy,
            json!(["note"]),
        )?;
        assert!(result.receipt.contains(reason), "{}", result.receipt);
        assert!(result.files.is_empty());
        assert!(result.state["file_changes"].is_null());
        assert!(!dir.path().join("note").exists());
    }
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let note = root.join("note");
    fs::write(&note, "original fixture line\n")?;
    let result = shell_turn(
        root,
        "printf changed > note; printf new > inferred; printf partial; exit 7",
        json!({}),
        json!(["note"]),
    )?;
    assert!(result.receipt.contains("partial") && result.receipt.contains("7"));
    assert_eq!(result.files.len(), 2);
    assert_eq!(result.files[0]["path"], "inferred");
    assert_eq!(result.files[0]["status"], "A");
    assert_eq!(result.files[1]["path"], "note");
    assert_eq!(result.files[1]["status"], "M");
    assert!(
        result.files[1]["rows"]
            .to_string()
            .contains("original fixture line")
    );
    let changes = result.state["file_changes"].as_array().unwrap();
    assert_eq!(changes.len(), 1);
    let id = changes[0]["id"].as_str().unwrap();
    let path = root.join("session.json");
    let rewind = |action| {
        run(
            root,
            "http://127.0.0.1:1",
            &[
                "--session",
                path.to_str().unwrap(),
                "--file-rewind",
                action,
                "--rewind-id",
                id,
            ],
        )
    };
    assert!(rewind("preview").status.success());
    assert_eq!(fs::read_to_string(&note)?, "changed");
    fs::write(&note, "user revision")?;
    assert!(!rewind("apply").status.success());
    assert_eq!(fs::read_to_string(&note)?, "user revision");
    fs::write(&note, "changed")?;
    assert!(rewind("apply").status.success());
    assert_eq!(fs::read_to_string(&note)?, "original fixture line\n");
    assert_eq!(fs::read_to_string(root.join("inferred"))?, "new");
    assert!(!root.join("session.json.rewind-pending").exists());
    Ok(())
}

#[test]
fn shell_preview_distinguishes_moves_local_loops_and_omitted_binary_data() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    fs::create_dir(root.join("notes"))?;
    fs::write(root.join("draft.txt"), "original fixture line\n")?;
    let moved = shell_turn(root, "mv draft.txt notes/", json!({}), json!([]))?;
    assert_eq!(
        moved.files,
        [json!({"path":"notes/draft.txt","from":"draft.txt","status":"R","added":0,"removed":0})]
    );
    assert!(!root.join("draft.txt").exists());
    assert_eq!(
        fs::read_to_string(root.join("notes/draft.txt"))?,
        "original fixture line\n"
    );
    assert!(moved.state["file_changes"].is_null());

    let dir = tempfile::tempdir()?;
    let root = dir.path();
    fs::create_dir(root.join("local"))?;
    fs::create_dir(root.join("local/copy"))?;
    for path in ["a.txt", "b.txt", "other.md"] {
        fs::write(root.join("local").join(path), "original fixture line\n")?;
    }
    let changed = shell_turn(
        root,
        r#"cd local
for file in *.txt; do printf 'added\n' >> "$file"; done
cp a.txt b.txt copy/
name=result
printf '\000binary' > "$name.bin"
printf local > .hidden
printf 'done\n'"#,
        json!({}),
        json!([]),
    )?;
    assert_eq!(
        changed
            .files
            .iter()
            .map(|f| f["path"].as_str().unwrap())
            .collect::<Vec<_>>(),
        [
            "local/a.txt",
            "local/b.txt",
            "local/copy/a.txt",
            "local/copy/b.txt",
            "local/result.bin"
        ]
    );
    assert_eq!(changed.files[4]["omitted"], true);
    assert!(changed.files[4].get("rows").is_none());
    assert_eq!(fs::read_to_string(root.join("local/.hidden"))?, "local");
    assert_eq!(
        fs::read_to_string(root.join("local/other.md"))?,
        "original fixture line\n"
    );
    assert_eq!(
        fs::read_to_string(root.join("local/copy/a.txt"))?,
        "original fixture line\nadded\n"
    );
    assert!(changed.state["file_changes"].is_null());
    Ok(())
}
