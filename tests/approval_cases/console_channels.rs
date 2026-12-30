use super::*;
use anyhow::Result;
use i_protocol::goal_input::{GOAL_ENV, PROPOSAL_ENV, PROPOSAL_TOOL, STAGED};
use i_services::terminal;

struct Turn {
    frames: Vec<String>,
    receipt: String,
}

// A pipe stands in for the console. No real PTY job or autonomous goal runs here.
fn turn(root: &Path, channel: &str, tool: &str, args: Value, policy: Value) -> Result<Turn> {
    let config = root.join("config.json");
    fs::write(
        &config,
        json!({"tool_policy":policy,"network_retries":0}).to_string(),
    )?;
    fs::create_dir_all(root.join("sessions"))?;
    let mut replies = Vec::new();
    if tool == terminal::TOOL {
        // The default tool set discloses terminal on demand, not on the first request.
        let mut lookup = tool_reply("tools", json!({"names":[tool]}));
        lookup["choices"][0]["message"]["tool_calls"][0]["id"] = json!("lookup");
        replies.push((200, lookup));
    }
    let index = replies.len();
    replies.extend([(200, tool_reply(tool, args)), (200, final_reply())]);
    let (base, server) = server(replies);
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_i"));
    support::isolate(&mut cmd, root);
    let mut child = cmd
        .arg("-C")
        .arg(root)
        .arg("--session")
        .arg(root.join("sessions/sample.json"))
        .arg("--config")
        .arg(config)
        .args([
            "--base-url",
            &base,
            "--model",
            "fixture",
            "--allow-all",
            "review",
        ])
        .env_remove(PROPOSAL_ENV)
        .env_remove(GOAL_ENV)
        .env_remove(terminal::ENV)
        .env_remove("I_CONSOLE_SHARED_TASK")
        .env_remove("I_GOAL_REVIEW")
        .env("I_APPROVAL_TOKEN", "fixture")
        .env(channel, "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    writeln!(child.stdin.take().unwrap(), "\"simulated console receipt\"")?;
    let output = child.wait_with_output()?;
    let log = String::from_utf8(output.stderr)?;
    assert!(output.status.success(), "{log}");
    let requests = server.join().unwrap();
    assert_eq!(requests.len(), index + 2);
    assert!(
        requests[index]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["function"]["name"] == tool)
    );
    let last = requests[index + 1]["messages"]
        .as_array()
        .unwrap()
        .last()
        .unwrap();
    assert_eq!(last["role"], "tool");
    assert_eq!(last["tool_call_id"], "call_1");
    let frames = log
        .split('\x1e')
        .filter_map(|s| s.strip_prefix("fixture:"))
        .filter(|s| s.starts_with("terminal:") || s.starts_with("goal-draft:"))
        .map(|s| s.trim().to_owned())
        .collect();
    Ok(Turn {
        frames,
        receipt: last["content"].as_str().unwrap().into(),
    })
}

#[test]
fn cancelled_before_launch_preserves_the_checkpoint_and_unread_goal_notice() -> Result<()> {
    for lost_owner in [false, true] {
        let dir = tempfile::tempdir()?;
        let root = dunce::canonicalize(dir.path())?;
        let session = root.join("sample.json");
        let cancel = root.join("task.cancel");
        let notice = cancel.with_extension("goal");
        let original = json!("Session goal: must remain unread").to_string();
        fs::write(&notice, &original)?;
        let prior = [
            json!({"role":"system","content":"fixture"}),
            json!({"role":"user","content":"original"}),
            json!({"role":"assistant","content":"saved"}),
        ];
        i_session::session_log::Writer::open(&session, &root)?.commit(&prior, &Value::Null)?;
        let checkpoint = i_session::session_log::read(&session)?;
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_i"));
        support::isolate(&mut cmd, &root);
        cmd.env_remove(GOAL_ENV)
            .env_remove("I_CONSOLE_SHARED_TASK")
            .env_remove("I_CONSOLE_OWNER_LEASE")
            .env("I_APPROVAL_TOKEN", "fixture")
            .env("I_CONSOLE_CANCEL_FILE", &cancel);
        if lost_owner {
            cmd.env("I_CONSOLE_OWNER_LEASE", root.join("absent.lease"));
        } else {
            fs::write(&cancel, b"stop")?;
        }
        let endpoint = TcpListener::bind("127.0.0.1:0")?;
        endpoint.set_nonblocking(true)?;
        let base = format!("http://{}/v1", endpoint.local_addr()?);
        let result = cmd
            .arg("-C")
            .arg(&root)
            .arg("--session")
            .arg(&session)
            .args([
                "--base-url",
                &base,
                "--model",
                "fixture",
                "pending local input",
            ])
            .stdin(Stdio::null())
            .output()?;
        let stderr = String::from_utf8_lossy(&result.stderr);
        assert!(!result.status.success());
        assert!(stderr.to_lowercase().contains("cancel"), "{stderr}");
        assert_eq!(
            endpoint.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
        assert_eq!(fs::read_to_string(notice)?, original);
        assert_eq!(i_session::session_log::read(&session)?, checkpoint);
    }
    Ok(())
}

#[test]
fn goal_notice_only_reaches_an_ordinary_local_turn() -> Result<()> {
    const NOTICE: &str = "Session goal: notice-only-016";
    const NOTE: &str = "selected-note-016";
    for mode in [
        "local",
        "private",
        "shared",
        "memory",
        "standalone",
        "goal",
        "continuation",
    ] {
        let dir = tempfile::tempdir()?;
        let root = dunce::canonicalize(dir.path())?;
        let session = root.join("sample.json");
        let cancel = root.join("task.cancel");
        let notice = cancel.with_extension("goal");
        let original = json!(NOTICE).to_string();
        fs::write(&notice, &original)?;
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_i"));
        support::isolate(&mut cmd, &root);
        cmd.env_remove(GOAL_ENV)
            .env_remove("I_CONSOLE_SHARED_TASK")
            .env("I_APPROVAL_TOKEN", "fixture")
            .env("I_CONSOLE_CANCEL_FILE", &cancel)
            .arg("-C")
            .arg(&root)
            .arg("--session")
            .arg(&session);
        let mut task = "inspect fixture";
        match mode {
            "private" => {
                cmd.arg("--private-turn");
            }
            "shared" => {
                cmd.env("I_CONSOLE_SHARED_TASK", "1");
            }
            "memory" => {
                cmd.arg("--use-memory").arg(save_private_note(&root, NOTE));
            }
            "standalone" => {
                cmd.env_remove("I_APPROVAL_TOKEN");
            }
            "goal" => {
                cmd.env(GOAL_ENV, "1");
            }
            "continuation" => task = "Continue with the queued steering instructions.",
            _ => {}
        }
        let (base, worker) = server(vec![(200, final_reply())]);
        let output = cmd
            .args(["--base-url", &base, "--model", "fixture", task])
            .output()?;
        assert!(
            output.status.success(),
            "{mode}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let requests = worker.join().unwrap();
        assert_eq!(requests.len(), 1, "{mode}");
        let sent = requests[0]["messages"].to_string();
        assert!(sent.contains(task), "{mode}");
        assert_eq!(sent.contains(NOTE), mode == "memory", "{mode}");
        let allowed = mode == "local";
        assert_eq!(sent.matches(NOTICE).count(), usize::from(allowed), "{mode}");
        if allowed {
            assert!(!notice.try_exists()?);
        } else {
            assert_eq!(fs::read_to_string(&notice)?, original, "{mode}");
        }
        if mode == "private" {
            assert!(!session.try_exists()?);
        } else {
            let saved = i_session::session_log::read(&session)?["messages"].to_string();
            assert_eq!(saved.contains(NOTICE), allowed, "{mode}");
            assert!(!saved.contains(NOTE));
        }
    }
    Ok(())
}

#[test]
fn proposal_can_only_emit_one_validated_draft_and_never_creates_a_goal() -> Result<()> {
    for (args, expected) in [
        (
            json!({"objective":"  check release\nverify tests  "}),
            "No goal has been created",
        ),
        (
            json!({"objective":"/goal auto 3 deploy"}),
            "invalid goal objective",
        ),
        (
            json!({"objective":"check release","approved":true}),
            "remove unsupported fields",
        ),
    ] {
        let dir = tempfile::tempdir()?;
        let result = turn(dir.path(), PROPOSAL_ENV, PROPOSAL_TOOL, args, json!({}))?;
        assert!(result.receipt.contains(expected), "{}", result.receipt);
        if expected.starts_with("No goal") {
            assert_eq!(
                result.frames,
                [r#"goal-draft:"check release\nverify tests""#]
            );
        } else {
            assert!(result.frames.is_empty());
        }
        assert!(!dir.path().join("goals/sample.json").try_exists()?);
    }
    Ok(())
}

#[test]
fn terminal_reads_are_not_authorization_to_start_send_or_stop() -> Result<()> {
    for (args, denial) in [
        (json!({"action":"list"}), None),
        (json!({"action":"tail","job":1}), None),
        (
            json!({"action":"start","command":"pwd"}),
            Some("tool denied by host policy"),
        ),
        (
            json!({"action":"send","job":1,"line":"pwd"}),
            Some("tool denied by host policy"),
        ),
        (
            json!({"action":"stop","job":1}),
            Some("tool denied by host policy"),
        ),
        (
            json!({"action":"send","job":1,"line":"one\ntwo"}),
            Some("expected a single line"),
        ),
    ] {
        let dir = tempfile::tempdir()?;
        let policy = json!({"deny":[{"tool":"shell","when":{"command":"pwd"}},
            {"tool":terminal::TOOL,"when":{"action":"stop"}}]});
        let result = turn(
            dir.path(),
            terminal::ENV,
            terminal::TOOL,
            args.clone(),
            policy,
        )?;
        if let Some(message) = denial {
            assert!(
                result.receipt.contains(message),
                "{args}: {}",
                result.receipt
            );
            assert!(result.frames.is_empty());
        } else {
            assert_eq!(result.frames, [format!("terminal:{args}")]);
            assert_eq!(result.receipt, "simulated console receipt");
        }
    }
    Ok(())
}

#[test]
fn goal_queries_and_updates_do_not_commit_to_the_goal_file() -> Result<()> {
    for (tool, args, expected) in [
        ("get_goal", json!({}), "verify release"),
        (
            "update_goal",
            json!({"status":"active","evidence":"review started","review":[],
                "tasks":[{"id":0,"task":"verify release","status":"in_progress","note":"working","depends_on":[]}]}),
            STAGED,
        ),
    ] {
        let dir = tempfile::tempdir()?;
        let goal = dir.path().join("goals/sample.json");
        fs::create_dir(goal.parent().unwrap())?;
        let original = json!({"objective":"verify release","done":false}).to_string();
        fs::write(&goal, &original)?;
        let result = turn(dir.path(), GOAL_ENV, tool, args, json!({}))?;
        assert!(result.receipt.contains(expected), "{}", result.receipt);
        assert!(result.frames.is_empty());
        assert_eq!(fs::read_to_string(goal)?, original);
    }
    Ok(())
}
