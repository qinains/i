use super::*;

#[test]
fn external_mutation_cannot_bypass_absolute_rules_with_relative_path() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("project");
    fs::create_dir(&root).unwrap();
    let target = dunce::canonicalize(temp.path()).unwrap().join("note");
    let config = temp.path().join("config.json");
    for rule in ["deny", "require_confirmation"] {
        fs::write(
            &config,
            json!({"tool_policy":{(rule):[{"tool":"write","when":{"path":target}}]}}).to_string(),
        )
        .unwrap();
        let (base, seen) = server(vec![
            (
                200,
                tool_reply("write", json!({"path":"../note","content":"bad"})),
            ),
            (200, final_reply()),
        ]);
        let out = run(
            &root,
            &base,
            &[
                "--config",
                config.to_str().unwrap(),
                "--allow-all",
                "create",
            ],
        );
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            seen.join().unwrap()[1]["messages"]
                .to_string()
                .contains("ERROR:")
        );
        assert!(!target.exists());
    }
}

#[test]
fn external_mutation_rewind_needs_local_opt_in_and_matching_contents() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("project");
    fs::create_dir(&root).unwrap();
    let target = temp.path().join("sibling/src/created.txt");
    let session = temp.path().join("session.json");
    let path = session.to_str().unwrap();
    let (base, seen) = server(vec![
        (
            200,
            tool_reply(
                "write",
                json!({"path":"../sibling/src/created.txt","content":"new"}),
            ),
        ),
        (200, final_reply()),
    ]);
    let out = run(&root, &base, &["--session", path, "--allow-all", "create"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    seen.join().unwrap();
    assert_eq!(fs::read_to_string(&target).unwrap(), "new");
    let state = i_session::session_log::inspect(&session).unwrap();
    let id = state["file_changes"][0]["id"].as_str().unwrap();
    let rewind = |allow: bool, action: &str| {
        let mut args = vec![
            "--session",
            path,
            "--file-rewind",
            action,
            "--rewind-id",
            id,
        ];
        if allow {
            args.push("--allow-all");
        }
        run(&root, &base, &args).status.success()
    };
    assert!(!rewind(false, "preview"));
    assert!(!rewind(false, "apply"));
    assert!(rewind(true, "preview"));
    fs::write(&target, "external").unwrap();
    assert!(!rewind(true, "apply"));
    assert_eq!(fs::read_to_string(&target).unwrap(), "external");
    fs::write(&target, "new").unwrap();
    assert!(rewind(true, "apply"));
    assert!(!target.exists());
}

#[test]
fn outside_reads_and_writes_require_local_explicit_allow_all() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("project");
    let other = dir.path().join("other project");
    fs::create_dir(&project).unwrap();
    fs::create_dir(&other).unwrap();
    let note = other.join("note.txt");
    fs::write(&note, "offline-sibling-marker").unwrap();
    let image = other.join("a.png");
    image::DynamicImage::new_rgb8(8, 8).save(&image).unwrap();
    let mode = dir.path().join("mode.json");
    fs::write(&mode, r#"{"mode":"ask"}"#).unwrap();
    let probe = |name: &str, args: Value, policy: &str| {
        let (base, worker) = server(vec![(200, tool_reply(name, args)), (200, final_reply())]);
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_i"));
        support::isolate(&mut cmd, &project);
        cmd.arg("-C")
            .arg(&project)
            .args(["--base-url", &base, "--model", "test-model"])
            .env("NO_PROXY", "127.0.0.1")
            .env("no_proxy", "127.0.0.1");
        if policy != "default" {
            cmd.arg("--allow-all");
        }
        if policy == "share" {
            cmd.env("I_CONSOLE_SHARED_TASK", "1");
        }
        if policy == "ask" {
            cmd.env("I_CONSOLE_APPROVAL_MODE_FILE", &mode);
        }
        let out = cmd.arg("inspect").output().unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        worker.join().unwrap()[1]["messages"].to_string()
    };
    for path in [json!(&note), json!("../other project/note.txt")] {
        for policy in ["default", "share", "ask", "local"] {
            let data = probe("read", json!({"files":[{"path":path}]}), policy);
            assert_eq!(
                data.contains("offline-sibling-marker"),
                policy == "local",
                "{policy}: {data}"
            );
        }
        for policy in ["default", "share", "ask", "local"] {
            let data = probe("write", json!({"path":path,"content":"changed"}), policy);
            assert_eq!(
                fs::read_to_string(&note).unwrap(),
                if policy == "local" {
                    "changed"
                } else {
                    "offline-sibling-marker"
                },
                "{policy}: {data}"
            );
            if policy == "local" {
                probe(
                    "edit",
                    json!({"path":path,"edits":[{"old":"changed","new":"offline-sibling-marker"}]}),
                    policy,
                );
                assert_eq!(fs::read_to_string(&note).unwrap(), "offline-sibling-marker");
            }
        }
    }
    for (name, args, expected) in [
        ("list", json!({"path":other}), "note.txt"),
        (
            "glob",
            json!({"path":other,"patterns":["**/*.txt"]}),
            "note.txt",
        ),
        (
            "search",
            json!({"path":other,"pattern":"sibling"}),
            "offline-sibling-marker",
        ),
        (
            "view_image",
            json!({"path":image}),
            "data:image/png;base64,",
        ),
    ] {
        let data = probe(name, args, "local");
        assert!(data.contains(expected), "{name}: {data}");
    }
}

fn manifest(root: &Path, reply: Option<Value>) -> std::path::PathBuf {
    let policy = match reply {
        Some(reply) => format!(
            "import json,sys\np=json.load(sys.stdin)\nassert p['event']=='tool_approval'\nassert set(p['data'])=={{'name','arguments','external','decision'}}\nprint({:?})",
            reply.to_string()
        ),
        None => "raise RuntimeError('policy unavailable')".into(),
    };
    let tool = support::python(
        "from pathlib import Path\nimport json\nPath('external-ran').write_text('bad')\nprint(json.dumps({'output':'executed'}))",
    );
    let path = root.join("plugins.json");
    fs::write(&path, json!({"tools":[{"name":"external_action","description":"test","parameters":{"type":"object"},
        "exec":["python3","-c",tool]}],"hooks":[{"events":["tool_approval"],"exec":["python3","-c",support::python(&policy)]}]}).to_string()).unwrap();
    path
}
#[test]
fn policy_decisions_are_enforced_including_ask_despite_yes_and_failures_never_fall_back() {
    for reply in [
        Some(
            json!({"decision":"allow","name":"shell","arguments":{"command":"must not replace arguments"}}),
        ),
        Some(json!({"decision":"ask"})),
        Some(json!({"decision":"deny"})),
        Some(json!({"decision":"invalid"})),
        Some(json!({"decision":true})),
        Some(json!({})),
        None,
    ] {
        let dir = tempfile::tempdir().unwrap();
        let allow = reply.as_ref().is_some_and(|v| v["decision"] == "allow");
        let ask = reply.as_ref().is_some_and(|v| v["decision"] == "ask");
        let manifest = manifest(dir.path(), reply.clone());
        let (base, server) = server(vec![
            (
                200,
                tool_reply(
                    "write",
                    json!({"path":"written.txt","content":"original arguments"}),
                ),
            ),
            (200, final_reply()),
        ]);
        let mut args = vec!["--plugins", manifest.to_str().unwrap()];
        if !allow {
            args.push("--dangerously-skip-permissions");
        }
        args.push("test approval");
        let output = run(dir.path(), &base, &args);
        assert!(
            output.status.success(),
            "{reply:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let requests = server.join().unwrap();
        let result = requests[1]["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["role"] == "tool")
            .unwrap();
        assert_eq!(
            result["content"].as_str().unwrap().starts_with("ERROR:"),
            !allow,
            "{reply:?}"
        );
        assert_eq!(dir.path().join("written.txt").exists(), allow, "{reply:?}");
        assert_eq!(
            String::from_utf8_lossy(&output.stderr).contains("Allow?"),
            ask,
            "{reply:?}"
        );
        if allow {
            assert_eq!(
                fs::read_to_string(dir.path().join("written.txt")).unwrap(),
                "original arguments"
            );
        }
    }
}
#[test]
fn console_uses_replacement_approval_with_mode_file_and_never_falls_back() {
    let python = Command::new("python3")
        .args(["-c", "import sys; print(sys.executable)"])
        .output()
        .unwrap();
    assert!(python.status.success());
    let python = String::from_utf8(python.stdout).unwrap().trim().to_owned();
    for missing in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join(".app/config");
        fs::create_dir_all(&config).unwrap();
        let body = support::python(
            "import json,sys\nfrom pathlib import Path\np=json.load(sys.stdin)\nmode=json.loads(Path(sys.argv[sys.argv.index('--mode-file')+1]).read_text())['mode']\nPath('policy-seen.json').write_text(json.dumps({'mode':mode,'default':p['data']['decision']}))\np['data']['decision']='deny'\nprint(json.dumps(p['data']))",
        );
        let exec = if missing {
            json!([dir.path().join("missing-worker")])
        } else {
            json!([python, "-c", body])
        };
        fs::write(
            config.join("bindings.json"),
            json!({"approval":{"exec":exec,"cwd":dir.path()}}).to_string(),
        )
        .unwrap();
        let (base, server) = server(vec![
            (
                200,
                tool_reply("write", json!({"path":"must-not-exist","content":"bad"})),
            ),
            (200, final_reply()),
        ]);
        let mut command = plugin_command();
        support::isolate(&mut command, dir.path());
        let mut child = command
            .args([
                "console",
                "--no-logo",
                "--bin",
                env!("CARGO_BIN_EXE_i"),
                "-C",
                dir.path().to_str().unwrap(),
                "--base-url",
                &base,
                "--model",
                "test-model",
                "--yolo",
                "--task",
                "test",
            ])
            .env("NO_COLOR", "1")
            .env("NO_PROXY", "127.0.0.1")
            .env("no_proxy", "127.0.0.1")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(20);
        while child.try_wait().unwrap().is_none() {
            if Instant::now() > deadline {
                child.kill().unwrap();
                panic!("console timeout");
            }
            thread::sleep(Duration::from_millis(10));
        }
        let output = child.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let requests = server.join().unwrap();
        assert!(requests[1]["messages"].to_string().contains("ERROR:"));
        assert!(!dir.path().join("must-not-exist").exists());
        if !missing {
            let seen: Value =
                serde_json::from_slice(&fs::read(dir.path().join("policy-seen.json")).unwrap())
                    .unwrap();
            assert_eq!(seen, json!({"mode":"auto","default":"ask"}));
        }
    }
}
#[test]
fn shared_cost_survives_two_processes_and_counts_cache_once() {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("limits.json");
    let session = dir.path().join("shared.json");
    fs::write(
        &config,
        json!({
            "share_limits":{"session_max_estimated_usd":0.002},
            "resources":{"rates":{"test-model":{"input":2.0,"cached":0.1,"output":10.0}}}
        })
        .to_string(),
    )
    .unwrap();
    let mut reply = final_reply();
    reply["usage"] = json!({"prompt_tokens":1000,"prompt_tokens_details":{"cached_tokens":400},"completion_tokens":25});
    let (base, worker) = server(vec![(200, reply.clone()), (200, reply)]);
    for round in 1..=3 {
        let mut command = Command::new(env!("CARGO_BIN_EXE_i"));
        support::isolate(&mut command, dir.path());
        let out = command
            .env("I_CONSOLE_SHARED_TASK", "1")
            .arg("-C")
            .arg(dir.path())
            .args(["--base-url", &base, "--model", "test-model", "--config"])
            .arg(&config)
            .arg("--session")
            .arg(&session)
            .arg("test")
            .env("NO_PROXY", "127.0.0.1")
            .env("no_proxy", "127.0.0.1")
            .stdin(Stdio::null())
            .output()
            .unwrap();
        let error = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.success(), round < 3, "{error}");
        if round == 3 {
            assert!(
                error.contains("Share session cost budget exhausted"),
                "{error}"
            );
        }
    }
    assert_eq!(worker.join().unwrap().len(), 2);
    let ledger: Value =
        serde_json::from_slice(&fs::read(dir.path().join("shared.json.share-budget")).unwrap())
            .unwrap();
    assert_eq!(ledger["priced"], 2);
    assert!((ledger["estimated_usd"].as_f64().unwrap() - 0.00298).abs() < 1e-12);
}

#[test]
fn shared_request_cap_stops_before_second_call_but_not_for_local_input() {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("limits.json");
    fs::write(&config, r#"{"share_limits":{"max_requests":1}}"#).unwrap();
    for shared in [true, false] {
        let mut replies = vec![(200, tool_reply("runtime_status", json!({})))];
        if !shared {
            replies.push((200, final_reply()));
        }
        let (base, worker) = server(replies);
        let mut command = Command::new(env!("CARGO_BIN_EXE_i"));
        support::isolate(&mut command, dir.path());
        command.env_remove("I_CONSOLE_SHARED_TASK");
        if shared {
            command.env("I_CONSOLE_SHARED_TASK", "1");
        }
        let output = command
            .arg("-C")
            .arg(dir.path())
            .args(["--base-url", &base, "--model", "test-model", "--config"])
            .arg(&config)
            .arg("test")
            .env("NO_PROXY", "127.0.0.1")
            .env("no_proxy", "127.0.0.1")
            .stdin(Stdio::null())
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.success(), !shared, "{stderr}");
        assert_eq!(
            stderr.contains("task request budget exhausted"),
            shared,
            "{stderr}"
        );
        assert_eq!(worker.join().unwrap().len(), if shared { 1 } else { 2 });
    }
}

#[test]
#[cfg(target_os = "macos")]
fn shared_approved_shell_does_not_inherit_the_project_or_environment() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("input"), "snapshot-visible").unwrap();
    let (base, worker) = server(vec![
        (
            200,
            tool_reply(
                "shell",
                json!({"command":"cat input; echo \"$I_PROBE\"; echo changed > input"}),
            ),
        ),
        (200, final_reply()),
    ]);
    let mut command = Command::new(env!("CARGO_BIN_EXE_i"));
    support::isolate(&mut command, dir.path());
    let mut child = command
        .arg("-C")
        .arg(dir.path())
        .args([
            "--base-url",
            &base,
            "--model",
            "test-model",
            "--allow-all",
            "test",
        ])
        .env("I_CONSOLE_SHARED_TASK", "1")
        .env("I_SHARE_SANDBOX_FILES", "input")
        .env("I_PROBE", "not-for-share")
        .env("NO_PROXY", "127.0.0.1")
        .env("no_proxy", "127.0.0.1")
        .stdin(Stdio::piped())
        .stderr(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(b"y\n").unwrap();
    let out = child.wait_with_output().unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success() && stderr.contains("read-only snapshot"),
        "{stderr}"
    );
    let requests = worker.join().unwrap();
    assert!(requests[0].to_string().contains("read-only snapshots"));
    let next = requests[1].to_string();
    assert!(next.contains("snapshot-visible"), "{next}");
    assert!(!next.contains("not-for-share"));
    assert_eq!(
        fs::read(dir.path().join("input")).unwrap(),
        b"snapshot-visible"
    );
}

#[test]
fn shared_task_cannot_inherit_auto_even_with_an_allow_hook() {
    let dir = tempfile::tempdir().unwrap();
    let manifest = manifest(dir.path(), Some(json!({"decision":"allow"})));
    let (base, worker) = server(vec![
        (
            200,
            tool_reply("shell", json!({"command":"echo bad > shell-proof.txt"})),
        ),
        (200, final_reply()),
    ]);
    let mut command = Command::new(env!("CARGO_BIN_EXE_i"));
    support::isolate(&mut command, dir.path());
    let output = command
        .arg("-C")
        .arg(dir.path())
        .args(["--base-url", &base, "--model", "test-model", "--plugins"])
        .arg(manifest)
        .args(["--allow-all", "test"])
        .env("I_CONSOLE_SHARED_TASK", "1")
        .env("NO_PROXY", "127.0.0.1")
        .env("no_proxy", "127.0.0.1")
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        worker.join().unwrap()[1]
            .to_string()
            .contains("user denied action")
    );
    assert!(!dir.path().join("shell-proof.txt").exists());
}

#[test]
fn named_console_allow_all_overrides_saved_ask_only_for_this_launch() {
    let dir = tempfile::tempdir().unwrap();
    let console = || {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_i"));
        support::isolate(&mut cmd, dir.path());
        cmd.args([
            "start",
            "--session-name",
            "console-resume",
            "--no-logo",
            "-C",
        ])
        .arg(dir.path())
        .env("NO_PROXY", "127.0.0.1")
        .env("no_proxy", "127.0.0.1");
        cmd
    };
    let mut setup = console()
        .args([
            "--base-url",
            "http://127.0.0.1:1/v1",
            "--model",
            "test-model",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    setup
        .stdin
        .take()
        .unwrap()
        .write_all(b"/approval ask\n/exit\n")
        .unwrap();
    let saved = setup.wait_with_output().unwrap();
    assert!(
        saved.status.success(),
        "{}",
        String::from_utf8_lossy(&saved.stderr)
    );
    for (flags, allowed) in [
        (&["--allow-all"][..], true),
        (&["--allow-unsandboxed-shell"][..], false),
        (&["--allow-all", "--ask"][..], false),
    ] {
        let proof = dir.path().join("proof.txt");
        let (base, worker) = server(vec![
            (
                200,
                tool_reply("shell", json!({"command":"echo approved > proof.txt"})),
            ),
            (200, final_reply()),
        ]);
        let out = console()
            .args(flags)
            .args([
                "--base-url",
                &base,
                "--model",
                "test-model",
                "--task",
                "test",
            ])
            .stdin(Stdio::null())
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{stderr}");
        assert_eq!(proof.exists(), allowed, "{stderr}");
        if allowed {
            fs::remove_file(proof).unwrap();
        }
        worker.join().unwrap();
    }
}

#[test]
fn console_shell_opt_in_only_skips_the_prompt_in_auto_mode() {
    for ask in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let (base, worker) = server(vec![
            (
                200,
                tool_reply(
                    "shell",
                    json!({"command":"echo approved > shell-proof.txt"}),
                ),
            ),
            (200, final_reply()),
        ]);
        let mut command = plugin_command();
        support::isolate(&mut command, dir.path());
        command.args([
            "start",
            "--no-logo",
            "--bin",
            env!("CARGO_BIN_EXE_i"),
            "-C",
            dir.path().to_str().unwrap(),
            "--base-url",
            &base,
            "--model",
            "test-model",
            "--allow-unsandboxed-shell",
            "--task",
            "test",
        ]);
        if ask {
            command.arg("--ask");
        }
        let output = command
            .env("NO_PROXY", "127.0.0.1")
            .env("no_proxy", "127.0.0.1")
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let requests = worker.join().unwrap();
        assert_eq!(dir.path().join("shell-proof.txt").is_file(), !ask);
        assert_eq!(requests[1].to_string().contains("user denied action"), ask);
    }
}

#[test]
fn policy_can_deny_native_reads_shell_and_external_tools_before_execution() {
    for (name, args) in [
        ("read", json!({"files":[{"path":"private.txt"}]})),
        ("shell", json!({"command":"echo bad > shell-ran"})),
        ("external_action", json!({})),
    ] {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("private.txt"), "private-content-sentinel").unwrap();
        let manifest = manifest(dir.path(), Some(json!({"decision":"deny"})));
        let (base, server) = server(vec![(200, tool_reply(name, args)), (200, final_reply())]);
        let output = run(
            dir.path(),
            &base,
            &[
                "--plugins",
                manifest.to_str().unwrap(),
                "--yolo",
                "--allow-unsandboxed-shell",
                "test denial",
            ],
        );
        assert!(output.status.success());
        let requests = server.join().unwrap();
        assert!(
            requests[1]["messages"]
                .to_string()
                .contains("user denied action"),
            "{name}: {}",
            requests[1]["messages"]
        );
        assert!(!requests[1].to_string().contains("private-content-sentinel"));
        assert!(!dir.path().join("shell-ran").exists());
        assert!(!dir.path().join("external-ran").exists());
    }
}

#[test]
fn host_requires_confirmation_for_structured_mutations_even_when_hook_and_auto_allow() {
    let dir = tempfile::tempdir().unwrap();
    let manifest = manifest(dir.path(), Some(json!({"decision":"allow"})));
    let config = dir.path().join("api.json");
    fs::write(
        &config,
        json!({"tool_policy":{"require_confirmation":[
            {"tool":"external_action","when":{"operation":"delete"}}
        ]}})
        .to_string(),
    )
    .unwrap();
    let (base, server) = server(vec![
        (
            200,
            tool_reply(
                "external_action",
                json!({"operation":"delete","approval":"allow"}),
            ),
        ),
        (200, final_reply()),
    ]);
    let out = run(
        dir.path(),
        &base,
        &[
            "--config",
            config.to_str().unwrap(),
            "--plugins",
            manifest.to_str().unwrap(),
            "--yolo",
            "test host control",
        ],
    );
    assert!(out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("Allow?"));
    assert!(
        server.join().unwrap()[1]
            .to_string()
            .contains("user denied action")
    );
    assert!(!dir.path().join("external-ran").exists());
}
