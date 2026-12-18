use super::*;
use sha2::{Digest, Sha256};

fn setup(root: &Path, deny: bool) -> std::path::PathBuf {
    let app = root.join(".app");
    let data = app.join("data");
    let config = app.join("config");
    fs::create_dir_all(&data).unwrap();
    fs::create_dir_all(&config).unwrap();
    let exe = data.join(format!(
        "connection-fixture{}",
        std::env::consts::EXE_SUFFIX
    ));
    fs::copy(support::fixture_binary(), &exe).unwrap();
    let digest = format!("{:x}", Sha256::digest(fs::read(&exe).unwrap()));
    fs::write(
        config.join("native-plugins.json"),
        json!({"chatgpt":{"enabled":true,"executable":exe.file_name().unwrap().to_str().unwrap(),"sha256":digest}})
            .to_string(),
    )
    .unwrap();
    if deny {
        let auth = data.join("connections/accounts/chatgpt");
        fs::create_dir_all(&auth).unwrap();
        fs::write(auth.join("deny-login"), "fixture").unwrap();
        fs::write(data.join("deny-login"), "fixture").unwrap();
    }
    config.join("config.json")
}
fn console(root: &Path, input: &[u8]) -> Output {
    session_console(root, input, None)
}
fn session_console(root: &Path, input: &[u8], name: Option<&str>) -> Output {
    let mut cmd = plugin_command();
    support::isolate(&mut cmd, root);
    let mut child = cmd
        .args([
            "console",
            "--bin",
            env!("CARGO_BIN_EXE_i"),
            "--no-logo",
            "-C",
            root.to_str().unwrap(),
        ])
        .args(name.map(|name| format!("--session-name={name}")))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    use std::io::BufRead;
    let stderr = child.stderr.take().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let reader = thread::spawn(move || {
        let mut bytes = Vec::new();
        for line in std::io::BufReader::new(stderr).lines() {
            let line = line.unwrap();
            if line.contains("Select a model")
                || line.contains("Choose a model number")
                || line.contains("Model catalog unavailable:")
                || line.contains("plugin operation failed")
            {
                let _ = tx.send(());
            }
            bytes.extend_from_slice(line.as_bytes());
            bytes.push(b'\n');
        }
        bytes
    });
    let mut stdin = child.stdin.take().unwrap();
    let prefix = if input.starts_with(b"/login chatgpt\n") {
        Some(b"/login chatgpt\n".as_slice())
    } else if input.starts_with(b"/model\n") {
        Some(b"/model\n".as_slice())
    } else {
        None
    };
    if let Some(prefix) = prefix {
        stdin.write_all(prefix).unwrap();
        if let Err(error) = rx.recv_timeout(Duration::from_secs(15)) {
            let _ = child.kill();
            let _ = child.wait();
            drop(stdin);
            panic!(
                "login result prompt: {error}; {}",
                String::from_utf8_lossy(&reader.join().unwrap())
            );
        }
        stdin.write_all(&input[prefix.len()..]).unwrap();
    } else {
        stdin.write_all(input).unwrap();
    }
    drop(stdin);
    let mut output = child.wait_with_output().unwrap();
    output.stderr = reader.join().unwrap();
    output
}
#[test]
fn unified_login_selects_model_and_executes_next_task_without_manual_config() {
    let root = tempfile::tempdir().unwrap();
    let file = setup(root.path(), false);
    let output = console(root.path(), b"/login chatgpt\n1\nhello\n/exit\n");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let value: Value = serde_json::from_slice(&fs::read(file).unwrap()).unwrap();
    assert_eq!(value["model"], "fixture-model");
    assert_eq!(value["protocol"], "responses");
    assert_eq!(value["provider"]["managed_connection"], "chatgpt");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("1  fixture-model  [no reference rate]"),
        "{stderr}"
    );
    assert!(stderr.contains("2  gpt-6.2-sol  [$2/10]"), "{stderr}");
    assert!(
        stderr.contains("input 120; cached input 30; output 16"),
        "{stderr}"
    );
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("fixture connection reply"),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}
#[cfg(feature = "bundled")]
#[test]
fn chatgpt_retries_the_same_model_step_after_timeout_or_tls_interruption() {
    let root = tempfile::tempdir().unwrap();
    setup(root.path(), false);
    let output = console(root.path(), b"/login chatgpt\n1\n/exit\n");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let data = root.path().join(".app/data");
    for (kind, diagnostic) in [
        ("connect_timeout", "connection timeout"),
        (
            "connect_interrupted",
            "connection interrupted during TLS/proxy setup",
        ),
        ("connect_unreachable", "proxy or remote host unreachable"),
    ] {
        fs::write(data.join("connect-failure-once"), kind).unwrap();
        let output = console(root.path(), b"hello after a failed connection\n/exit\n");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{stderr}");
        assert!(
            stderr.contains(&format!("{diagnostic}; retry 1 in 1s")),
            "{stderr}"
        );
        assert!(
            stderr.contains(&format!("\"last_safe_failure_kind\":\"{kind}\"")),
            "{stderr}"
        );
        assert!(stderr.contains("\"safe_retries\":1"), "{stderr}");
        assert!(String::from_utf8_lossy(&output.stdout).contains("fixture connection reply"));
        assert!(!data.join("replayed-history.json").exists());
    }
}
#[cfg(feature = "bundled")]
#[test]
fn signing_keys_retry_beyond_two_failures_with_the_current_task() {
    let root = tempfile::tempdir().unwrap();
    setup(root.path(), false);
    let output = console(root.path(), b"/login chatgpt\n1\n/exit\n");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    fs::write(root.path().join(".app/data/signing-keys-failures"), "3").unwrap();
    let output = console(
        root.path(),
        b"continue the same task after three failures\n/exit\n",
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert_eq!(
        stderr
            .matches("signing keys temporarily unavailable (before token refresh)")
            .count(),
        3
    );
    assert!(stderr.contains("retry 3 in 4s"), "{stderr}");
    assert!(String::from_utf8_lossy(&output.stdout).contains("fixture connection reply"));
}

#[cfg(feature = "bundled")]
#[test]
fn temporary_refresh_failure_waits_for_retry_after_and_preserves_task() {
    let root = tempfile::tempdir().unwrap();
    setup(root.path(), false);
    let output = console(root.path(), b"/login chatgpt\n1\n/exit\n");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    fs::write(root.path().join(".app/data/refresh-failures"), "1").unwrap();
    let output = console(root.path(), b"continue after refresh rejection\n/exit\n");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert!(
        stderr.contains(
            "session refresh temporarily unavailable (no inference submitted); retry 1 in 2s"
        ),
        "{stderr}"
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("fixture connection reply"));
}

#[cfg(feature = "bundled")]
#[test]
fn temporary_refresh_stops_at_the_configured_retry_limit() {
    let root = tempfile::tempdir().unwrap();
    let config = setup(root.path(), false);
    let output = console(root.path(), b"/login chatgpt\n1\n/exit\n");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let mut settings: Value = serde_json::from_slice(&fs::read(&config).unwrap()).unwrap();
    settings["network_retries"] = json!(1);
    fs::write(&config, serde_json::to_vec(&settings).unwrap()).unwrap();
    let failures = root.path().join(".app/data/refresh-failures");
    fs::write(&failures, "4").unwrap();
    let output = console(root.path(), b"stop after configured limit\n/exit\n");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("session refresh retry limit reached; inference was not submitted"),
        "{stderr}"
    );
    assert!(
        stderr.contains("\"failure_stage\":\"before_model_submission\""),
        "{stderr}"
    );
    assert!(
        stderr.contains("\"failure_kind\":\"auth_refresh_not_applied\""),
        "{stderr}"
    );
    assert_eq!(fs::read_to_string(failures).unwrap(), "2");
    assert!(!String::from_utf8_lossy(&output.stdout).contains("fixture connection reply"));
}

#[cfg(feature = "bundled")]
fn meter(output: &Output) -> Value {
    let stderr = String::from_utf8_lossy(&output.stderr);
    let line = stderr
        .lines()
        .find_map(|line| line.strip_prefix("[task resources: ")?.strip_suffix(']'))
        .unwrap_or_else(|| panic!("no task resources: {stderr}"));
    serde_json::from_str(line).unwrap()
}

#[cfg(feature = "bundled")]
#[test]
fn local_retry_confirmation_resumes_only_the_interrupted_request() {
    let root = tempfile::tempdir().unwrap();
    let config = setup(root.path(), false);
    assert!(
        console(root.path(), b"/login chatgpt\n1\n/exit\n")
            .status
            .success()
    );
    let mut settings: Value = serde_json::from_slice(&fs::read(&config).unwrap()).unwrap();
    settings.as_object_mut().unwrap().remove("network_retries");
    settings["managed_attempt_limit"] = json!(4);
    fs::write(&config, settings.to_string()).unwrap();
    let path = root.path().join(".app/data/connect-failure-once");
    for (answer, success) in [(0, false), (1, true)] {
        fs::write(
            &path,
            "response_transport_uncertain\nresponse_transport_uncertain",
        )
        .unwrap();
        let mut command = Command::new(env!("CARGO_BIN_EXE_i"));
        support::isolate(&mut command, root.path());
        let mut child = command
            .arg("-C")
            .arg(root.path())
            .arg("--config")
            .arg(&config)
            .arg("one request")
            .env("I_APPROVAL_TOKEN", "fixture")
            .env("I_CONSOLE_QUESTIONS", "1")
            .env("I_CONSOLE_TOOL_DETAILS", "1")
            .env("I_CONSOLE_LIVE_RETRY", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        writeln!(child.stdin.take().unwrap(), "{}", json!({"choice":answer})).unwrap();
        let output = child.wait_with_output().unwrap();
        let err = String::from_utf8_lossy(&output.stderr);
        assert_eq!(err.matches(":question:").count(), 1, "{err}");
        assert_eq!(output.status.success(), success, "{err}");
    }
}

#[cfg(feature = "bundled")]
#[test]
fn network_switch_does_not_reset_the_uncertain_replay_budget() {
    let root = tempfile::tempdir().unwrap();
    let config = setup(root.path(), false);
    assert!(
        console(root.path(), b"/login chatgpt\n1\n/exit\n")
            .status
            .success()
    );
    let mut settings: Value = serde_json::from_slice(&fs::read(&config).unwrap()).unwrap();
    settings.as_object_mut().unwrap().remove("network_retries");
    settings["managed_attempt_limit"] = json!(6);
    fs::write(config, serde_json::to_vec(&settings).unwrap()).unwrap();
    let data = root.path().join(".app/data");
    let path = data.join("connect-failure-once");
    fs::write(&path, "response_transport_uncertain\nconnect_interrupted\nresponse_transport_uncertain\nnot_expected").unwrap();
    let output = console(root.path(), b"one logical request\n/exit\n");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{stderr}");
    let resources = meter(&output);
    let net = &resources["network"];
    assert_eq!(net["managed_worker_attempts"], 3, "{stderr}");
    assert_eq!(net["uncertain_retries"], 1);
    assert_eq!(net["safe_retries"], 1);
    assert_eq!(net["attempts"][2]["stage"], "submission_unknown");
    assert_eq!(fs::read_to_string(path).unwrap(), "not_expected");
}

#[cfg(feature = "bundled")]
#[test]
fn bounded_managed_attempts_retry_safe_errors_only_and_record_each_attempt() {
    let root = tempfile::tempdir().unwrap();
    let config = setup(root.path(), false);
    let output = console(root.path(), b"/login chatgpt\n1\n/exit\n");
    assert!(output.status.success());
    let mut settings: Value = serde_json::from_slice(&fs::read(&config).unwrap()).unwrap();
    settings["managed_attempt_limit"] = json!(2);
    settings["network_retries"] = json!(4);
    fs::write(&config, serde_json::to_vec(&settings).unwrap()).unwrap();
    let data = root.path().join(".app/data");

    fs::write(data.join("connect-failure-once"), "connect_interrupted").unwrap();
    let output = console(root.path(), b"safe failure\n/exit\n");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let network = &meter(&output)["network"];
    assert_eq!(network["managed_worker_attempts"], 2);
    assert_eq!(network["safe_retries"], 1);
    assert_eq!(network["attempts"][0]["stage"], "before_model_submission");
    assert_eq!(
        network["attempts"][0]["failure_kind"],
        "connect_interrupted"
    );
    assert_eq!(network["attempts"][0]["diagnostic_phase"], "connector");
    assert_eq!(network["attempts"][1]["stage"], "worker_reply_received");
    assert!(!data.join("replayed-history.json").exists());

    fs::write(
        data.join("connect-failure-once"),
        "response_transport_uncertain",
    )
    .unwrap();
    let output = console(root.path(), b"recover after network switch\n/exit\n");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let network = &meter(&output)["network"];
    assert_eq!(network["managed_worker_attempts"], 2);
    assert_eq!(network["safe_retries"], 0);
    assert_eq!(network["uncertain_retries"], 1);
    assert_eq!(network["attempts"][0]["stage"], "submission_unknown");
    assert!(!data.join("replayed-history.json").exists());

    let failures = data.join("refresh-failures");
    fs::write(&failures, "5").unwrap();
    let output = console(root.path(), b"stop at the hard attempt cap\n/exit\n");
    assert!(!output.status.success());
    let capped = meter(&output);
    assert_eq!(capped["network"]["managed_worker_attempts"], 2);
    assert_eq!(capped["network"]["attempts"].as_array().unwrap().len(), 2);
    assert_eq!(capped["failure_kind"], "auth_refresh_not_applied");
    assert_eq!(fs::read_to_string(&failures).unwrap(), "3");
    fs::remove_file(failures).unwrap();

    fs::write(
        data.join("connect-failure-once"),
        "unclassified_fixture_error",
    )
    .unwrap();
    let output = console(root.path(), b"do not retry unknown submission\n/exit\n");
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("provider_invalid_response"));
    let unknown = meter(&output);
    assert_eq!(unknown["diagnostic_phase"], "response_body");
    assert_eq!(unknown["failure_stage"], "response_incomplete_or_invalid");
    let network = &unknown["network"];
    assert_eq!(network["managed_worker_attempts"], 1);
    assert_eq!(network["safe_retries"], 0);
    assert_eq!(network["attempts"][0]["stage"], unknown["failure_stage"]);
    assert_eq!(network["attempts"][0]["diagnostic_phase"], "response_body");
    assert!(data.join("replayed-history.json").is_file());
}

#[cfg(feature = "bundled")]
#[test]
fn bounded_managed_attempts_preserve_earlier_submission_uncertainty() {
    let root = tempfile::tempdir().unwrap();
    let config = setup(root.path(), false);
    let login = console(root.path(), b"/login chatgpt\n1\n/exit\n");
    assert!(login.status.success());
    let mut settings: Value = serde_json::from_slice(&fs::read(&config).unwrap()).unwrap();
    settings["managed_attempt_limit"] = json!(2);
    settings["network_retries"] = json!(4);
    fs::write(config, serde_json::to_vec(&settings).unwrap()).unwrap();
    let data = root.path().join(".app/data");
    let sequence = data.join("connect-failure-once");
    fs::write(
        &sequence,
        "response_transport_uncertain\nconnect_interrupted\nnot_expected",
    )
    .unwrap();
    let output = console(root.path(), b"disconnect on the last attempt\n/exit\n");
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    let resources = meter(&output);
    assert_eq!(resources["network"]["managed_worker_attempts"], 2);
    assert_eq!(
        resources["network"]["attempts"][1]["stage"],
        "before_model_submission"
    );
    assert_eq!(resources["failure_stage"], "submission_unknown");
    assert!(!stderr.contains("inference was not submitted"));
    assert_eq!(fs::read_to_string(&sequence).unwrap(), "not_expected");
}

#[cfg(feature = "bundled")]
#[test]
fn loaned_attempt_is_not_spent_when_backoff_is_cancelled() {
    let root = tempfile::tempdir().unwrap();
    let config = setup(root.path(), false);
    assert!(
        console(root.path(), b"/login chatgpt\n1\n/exit\n")
            .status
            .success()
    );
    let mut settings: Value = serde_json::from_slice(&fs::read(&config).unwrap()).unwrap();
    settings["managed_attempt_limit"] = json!(2);
    settings["network_retries"] = json!(1);
    fs::write(&config, serde_json::to_vec(&settings).unwrap()).unwrap();
    let data = root.path().join(".app/data");
    fs::write(data.join("refresh-failures"), "5").unwrap();
    fs::write(data.join("refresh-retry-after"), "120").unwrap();
    let cancel = root.path().join("cancel");
    let mut command = Command::new(env!("CARGO_BIN_EXE_i"));
    support::isolate(&mut command, root.path());
    let mut child = command
        .arg("-C")
        .arg(root.path())
        .arg("--config")
        .arg(config)
        .arg("wait for a safe retry")
        .env("I_CONSOLE_CANCEL_FILE", &cancel)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let stderr = child.stderr.take().unwrap();
    let (notice, seen) = std::sync::mpsc::channel();
    let reader = thread::spawn(move || {
        use std::io::BufRead;
        let mut messages = Vec::new();
        for line in std::io::BufReader::new(stderr).lines() {
            let line = line.unwrap();
            if line.contains("retry 1 in 120s") {
                let _ = notice.send(());
            }
            messages.push(line);
        }
        messages.join("\n")
    });
    if seen.recv_timeout(Duration::from_secs(8)).is_err() {
        let _ = child.kill();
        let _ = child.wait();
        panic!("no retry to cancel: {}", reader.join().unwrap());
    }
    fs::write(cancel, "").unwrap();
    let end = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            assert!(!status.success());
            break;
        }
        if Instant::now() > end {
            let _ = child.kill();
            let _ = child.wait();
            panic!("task did not cancel");
        }
        thread::sleep(Duration::from_millis(20));
    }
    let stderr = reader.join().unwrap();
    assert!(stderr.contains("\"managed_worker_attempts\":1"), "{stderr}");
    assert!(stderr.contains("\"safe_retries\":0"), "{stderr}");
    assert_eq!(
        fs::read_to_string(data.join("refresh-failures")).unwrap(),
        "4"
    );
}

#[cfg(feature = "bundled")]
#[test]
#[ignore = "requires Node.js; run explicitly for the cache benchmark runner"]
fn cache_benchmark_exercises_both_session_modes_without_live_network() {
    for (mode, turns, budget) in [("fresh", 4, "4"), ("same", 3, "4")] {
        let root = tempfile::tempdir().unwrap();
        let config = setup(root.path(), false);
        assert!(
            console(root.path(), b"/login chatgpt\n1\n/exit\n")
                .status
                .success()
        );
        let mut settings: Value = serde_json::from_slice(&fs::read(&config).unwrap()).unwrap();
        settings["model"] = json!("gpt-6.2-sol");
        let configured = settings.to_string();
        fs::write(&config, &configured).unwrap();
        let data = root.path().join(".app/data");
        let proxy = config.parent().unwrap().join("proxy.json");
        fs::write(&proxy, r#"{"chatgpt":"http://127.0.0.1:1234"}"#).unwrap();
        fs::write(data.join("cache-prefix-fixture"), mode).unwrap();
        let note = root.path().join("private-note");
        fs::write(&note, "CACHE_PRIVATE_SENTINEL").unwrap();
        let report = root.path().join("report.json");
        if mode == "same" {
            fs::write(data.join("connect-failure-once"), "connect_interrupted").unwrap();
        }
        let mut command = Command::new("node");
        support::isolate(&mut command, root.path());
        command
            .args([
                "scripts/eval_cache_prefix.mjs",
                "--run",
                env!("CARGO_BIN_EXE_i"),
                "--attempt-budget",
                budget,
            ])
            .arg("--report")
            .arg(&report);
        if mode == "same" {
            command.arg("--same-session");
        }
        let output = command.output().unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        let result: Value = serde_json::from_slice(&fs::read(report).unwrap()).unwrap();
        assert_eq!(result["managed_attempts_observed"], 4);
        assert_eq!(result["runs"].as_array().unwrap().len(), turns);
        assert_eq!(result["usage"]["cold"]["cache_hit_ratio"], 0.0);
        assert_eq!(result["usage"]["warm"]["cache_hit_ratio"], 0.8);
        assert_eq!(result["usage"]["all"]["priced"], turns);
        assert_eq!(
            fs::read_to_string(data.join("cache-prefix-count")).unwrap(),
            turns.to_string()
        );
        assert_eq!(
            fs::read_to_string(proxy).unwrap(),
            r#"{"chatgpt":"http://127.0.0.1:1234"}"#
        );
        assert_eq!(fs::read_to_string(config).unwrap(), configured);
        assert_eq!(fs::read_to_string(note).unwrap(), "CACHE_PRIVATE_SENTINEL");
    }
}

#[cfg(feature = "bundled")]
#[test]
fn chatgpt_reuses_the_worker_for_the_same_proxy_and_reconnects_when_it_changes() {
    for mode in ["reuse", "change-proxy"] {
        let root = tempfile::tempdir().unwrap();
        setup(root.path(), false);
        fs::write(root.path().join(".app/data/check-worker-reuse"), mode).unwrap();
        let output = console(root.path(), b"/login chatgpt\n1\nlist workspace\n/exit\n");
        assert!(
            output.status.success(),
            "{mode}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            String::from_utf8_lossy(&output.stdout).contains("fixture connection reply"),
            "{mode}"
        );
    }
}
#[cfg(feature = "bundled")]
#[test]
fn managed_meter_calibrates_a_matching_prefix_but_not_across_a_proxy_change() {
    for (mode, source) in [("reuse", "usage+estimate"), ("change-proxy", "estimate")] {
        let root = tempfile::tempdir().unwrap();
        let config_path = setup(root.path(), false);
        assert!(
            console(root.path(), b"/login chatgpt\n1\n/exit\n")
                .status
                .success()
        );
        let mut config: Value = serde_json::from_slice(&fs::read(&config_path).unwrap()).unwrap();
        config["budget"] = json!({"context_window":50000,"image_tokens":8192});
        config["max_tokens"] = json!(4096);
        config["plugins"] = json!(profile_manifest(root.path(), "lean"));
        fs::write(&config_path, config.to_string()).unwrap();
        fs::write(root.path().join(".app/data/check-worker-reuse"), mode).unwrap();
        let report = root.path().join("report.json");
        let mut command = Command::new(env!("CARGO_BIN_EXE_i"));
        support::isolate(&mut command, root.path());
        let output = command
            .args(["-C"])
            .arg(root.path())
            .arg("--config")
            .arg(config_path)
            .arg("--task-report")
            .arg(&report)
            .arg("list workspace")
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{mode}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let report: Value = serde_json::from_slice(&fs::read(report).unwrap()).unwrap();
        assert_eq!(report["usage"]["resources"]["requests"], 2, "{mode}");
        assert_eq!(
            report["context_estimate"]["source"], source,
            "{mode}: {report}"
        );
        assert_eq!(report["usage"]["resources"]["last_usage"]["input"], 120);
        assert_eq!(report["usage"]["resources"]["last_usage"]["cached"], 30);
    }
}

#[test]
fn managed_meter_reuses_a_saved_prefix_only_for_the_same_connection_identity() {
    let root = tempfile::tempdir().unwrap();
    let config_path = setup(root.path(), false);
    assert!(
        console(root.path(), b"/login chatgpt\n1\n/exit\n")
            .status
            .success()
    );
    let mut config: Value = serde_json::from_slice(&fs::read(&config_path).unwrap()).unwrap();
    config["budget"] = json!({"context_window":50000,"image_tokens":8192});
    config["max_tokens"] = json!(4096);
    config["plugins"] = json!(profile_manifest(root.path(), "lean"));
    fs::write(&config_path, config.to_string()).unwrap();
    let account = Path::new(config["provider"]["exec"][2].as_str().unwrap()).join("accounts.json");
    let session = root.path().join("session.json");
    for (turn, identity, source) in [
        (1, "first", "estimate"),
        (2, "first", "usage+estimate"),
        (3, "second", "estimate"),
    ] {
        fs::write(
            &account,
            json!({"host":"fixture","active":identity,"accounts":[{
                "id":identity,"issuer":"fixture","subject":identity,"client_id":"fixture",
                "credentials":{"scopes":["fixture"]}
            }]})
            .to_string(),
        )
        .unwrap();
        let report = root.path().join(format!("report-{turn}.json"));
        let mut command = Command::new(env!("CARGO_BIN_EXE_i"));
        support::isolate(&mut command, root.path());
        let output = command
            .arg("-C")
            .arg(root.path())
            .arg("--config")
            .arg(&config_path)
            .arg("--session")
            .arg(&session)
            .arg("--task-report")
            .arg(&report)
            .arg(format!("Fixture turn {turn}"))
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let report: Value = serde_json::from_slice(&fs::read(report).unwrap()).unwrap();
        assert_eq!(
            report["context_estimate"]["source"], source,
            "turn {turn}: {report}"
        );
    }
}

#[cfg(feature = "bundled")]
#[test]
fn resume_loads_saved_history_and_new_starts_fresh_without_deleting_it() {
    let root = tempfile::tempdir().unwrap();
    setup(root.path(), false);
    let first = console(root.path(), b"/login chatgpt\n1\nsaved question\n/exit\n");
    let original = String::from_utf8_lossy(&first.stderr);
    assert!(first.status.success(), "{original}");
    let saved = original
        .lines()
        .find_map(|line| line.strip_prefix("[session: ")?.strip_suffix(']'))
        .unwrap();
    let name = Path::new(saved).file_stem().unwrap().to_str().unwrap();
    let expected = root.path().join(".app/data/expected-session-history.json");
    fs::write(
        &expected,
        json!(["saved question", "follow-up question"]).to_string(),
    )
    .unwrap();
    let second = console(
        root.path(),
        "/resume\n1\n/rename 构建验证\nfollow-up question\n/exit\n".as_bytes(),
    );
    let resumed = String::from_utf8_lossy(&second.stderr);
    assert!(second.status.success(), "{resumed}");
    assert!(!resumed.lines().next().unwrap().contains(name), "{resumed}");
    assert!(
        resumed.contains("next task uses this conversation"),
        "{resumed}"
    );
    assert!(
        resumed.contains("1. saved question") && resumed.contains("Session renamed: 构建验证"),
        "{resumed}"
    );
    assert!(String::from_utf8_lossy(&second.stdout).contains("fixture connection reply"));

    let snapshot = fs::read(saved).unwrap();
    fs::write(&expected, json!(["fresh question"]).to_string()).unwrap();
    let third = console(
        root.path(),
        format!("/resume\n/resume {name}\n/new\nfresh question\n/exit\n").as_bytes(),
    );
    let fresh = String::from_utf8_lossy(&third.stderr);
    assert!(third.status.success(), "{fresh}");
    assert!(fresh.contains("[new session:"), "{fresh}");
    assert!(fresh.contains("1. 构建验证"), "{fresh}");
    assert!(String::from_utf8_lossy(&third.stdout).contains("fixture connection reply"));
    assert_eq!(fs::read(saved).unwrap(), snapshot);
}

#[cfg(feature = "bundled")]
#[test]
fn task_cards_follow_the_selected_console_session_and_do_not_submit_a_task() {
    let root = tempfile::tempdir().unwrap();
    setup(root.path(), false);
    fs::write(
        root.path().join("task brief.json"),
        json!({
            "goal":"Fixture goal", "done_when":["the test passes"], "next":["read tests"]
        })
        .to_string(),
    )
    .unwrap();
    let first = console(root.path(), b"/task set task brief.json\n/task\n/exit\n");
    let original = String::from_utf8_lossy(&first.stderr);
    assert!(first.status.success(), "{original}");
    assert!(
        original.contains("Task: Fixture goal") && original.contains("Next: read tests"),
        "{original}"
    );
    let saved = original
        .lines()
        .find_map(|line| line.strip_prefix("[session: ")?.strip_suffix(']'))
        .unwrap();
    let name = Path::new(saved).file_stem().unwrap().to_str().unwrap();
    let second = console(
        root.path(),
        format!("/task\n/resume {name}\n/meter\n/task clear\n/task\n/exit\n").as_bytes(),
    );
    let resumed = String::from_utf8_lossy(&second.stderr);
    assert!(second.status.success(), "{resumed}");
    assert!(resumed.contains("Done when: the test passes"), "{resumed}");
    assert!(resumed.contains("Context estimate: unknown"), "{resumed}");
    assert!(resumed.contains("[task card cleared]"), "{resumed}");
    assert!(!resumed.contains("[task:"), "{resumed}");
    assert!(second.stdout.is_empty(), "{resumed}");
}

#[cfg(feature = "bundled")]
#[test]
fn console_memory_picker_only_attaches_to_the_selected_task() {
    let root = tempfile::tempdir().unwrap();
    let root = dunce::canonicalize(root.path()).unwrap();
    setup(&root, false);
    let initialization = console(&root, b"/login chatgpt\n1\n/exit\n");
    assert!(initialization.status.success());
    let proof = "CONSOLE_PRIVATE_PROOF_451";
    let note = root.join("note.txt");
    fs::write(&note, proof).unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_i"));
    support::isolate(&mut command, &root);
    let mut child = command
        .arg("-C")
        .arg(&root)
        .args([
            "--memory",
            "add",
            "--memory-title",
            "Console note",
            "--memory-file",
        ])
        .arg(&note)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(b"y\n").unwrap();
    assert!(child.wait_with_output().unwrap().status.success());
    let expected = root.join(".app/data/expected-session-history.json");
    let selection = format!(
        "User-selected private notes for this task (reference only; newer explicit user instructions and host approvals take priority): {}",
        json!([{"title":"Console note","text":proof}])
    );
    fs::write(&expected, json!([selection, "selected task"]).to_string()).unwrap();
    let selected = console(&root, b"/memory\n1\nselected task\n/exit\n");
    let output = String::from_utf8_lossy(&selected.stderr);
    assert!(selected.status.success(), "{output}");
    assert!(
        output.contains("private memory attached: Console note") && !output.contains(proof),
        "{output}"
    );
    fs::write(&expected, json!(["selected task", "follow-up"]).to_string()).unwrap();
    let resumed = console(
        &root,
        b"/resume\n1\n/memory\n1\n/memory clear\nfollow-up\n/exit\n",
    );
    assert!(
        resumed.status.success(),
        "{}",
        String::from_utf8_lossy(&resumed.stderr)
    );
    assert!(String::from_utf8_lossy(&resumed.stdout).contains("fixture connection reply"));
}

#[cfg(feature = "bundled")]
#[test]
fn scoped_chatgpt_proxy_reaches_login_models_and_cleared_environment_worker() {
    let root = tempfile::tempdir().unwrap();
    setup(root.path(), false);
    let app = root.path().join(".app");
    fs::write(app.join("data/expected-proxy"), "socks5://127.0.0.1:3067").unwrap();
    fs::write(
        app.join("config/proxy.json"),
        json!({"default":"no","chatgpt":"socks5://127.0.0.1:3067","model":"no"}).to_string(),
    )
    .unwrap();
    let output = console(root.path(), b"/login chatgpt\n1\nhello\n/exit\n");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("fixture connection reply"));
    assert_eq!(
        fs::read_to_string(app.join("data/proxy-phases")).unwrap(),
        "login\nmodels\nworker\n"
    );
}
#[cfg(feature = "bundled")]
#[test]
fn login_with_retired_generated_search_manifest_can_execute_and_restart() {
    let root = tempfile::tempdir().unwrap();
    let file = setup(root.path(), false);
    let config = file.parent().unwrap();
    let manifest = config.join("desktop.json");
    let retired = root
        .path()
        .join("retired")
        .join(format!("i-plugins{}", std::env::consts::EXE_SUFFIX));
    let legacy = json!({"tools":[
        {"name":"search","description":"retired search","parameters":{"type":"object"},"exec":[retired,"search"],"cwd":config},
        {"name":"find_files","description":"retired glob","parameters":{"type":"object"},"exec":[retired,"search"],"cwd":config}],
        "hooks":[{"events":["session_load"],"exec":[retired,"cache"],"cwd":config}]});
    fs::write(&manifest, legacy.to_string()).unwrap();
    fs::write(&file, json!({"plugins":"desktop.json"}).to_string()).unwrap();
    for input in [
        b"/login chatgpt\n1\nhello\n/exit\n".as_slice(),
        b"hello again\n/exit\n",
    ] {
        let output = console(root.path(), input);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            String::from_utf8_lossy(&output.stdout).contains("fixture connection reply"),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(&manifest).unwrap()).unwrap(),
        legacy
    );
}
#[cfg(feature = "bundled")]
#[test]
fn model_menu_uses_existing_login_and_effort_reaches_the_connection_worker() {
    let root = tempfile::tempdir().unwrap();
    let file = setup(root.path(), false);
    let output = console(root.path(), b"/login chatgpt\n1\n/exit\n");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let before: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    fs::write(
        root.path().join(".app/data/expected-model.json"),
        json!({"model":"fixture-model","effort":"high"}).to_string(),
    )
    .unwrap();
    let output = session_console(
        root.path(),
        b"/model\n1\nauto\n/model fixture-model high\nhello\n/exit\n",
        Some("alpha"),
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("fixture connection reply"),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let after: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    assert_eq!(after, before);
    let other = session_console(root.path(), b"/model status\n/exit\n", Some("beta"));
    assert!(String::from_utf8_lossy(&other.stderr).contains("Thinking effort: auto"));
    let cancelled = console(root.path(), b"/model\n1\n/cancel\n/exit\n");
    assert!(cancelled.status.success());
    assert!(
        String::from_utf8_lossy(&cancelled.stderr)
            .contains("Choose thinking effort for fixture-model")
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(&file).unwrap()).unwrap(),
        after
    );
    let output = session_console(
        root.path(),
        b"/model status\n/model fixture-model auto\n/exit\n",
        Some("alpha"),
    );
    assert!(String::from_utf8_lossy(&output.stderr).contains("Thinking effort: high"));
    let after: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    assert!(after["extra_body"].get("reasoning").is_none());
    assert_eq!(after["provider"], before["provider"]);
}
#[test]
fn rejected_catalog_refresh_preserves_connection_and_allows_explicit_model_selection() {
    let root = tempfile::tempdir().unwrap();
    let file = setup(root.path(), false);
    let output = console(root.path(), b"/login chatgpt\n1\n/exit\n");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let before = fs::read(&file).unwrap();
    fs::write(root.path().join(".app/data/deny-models"), "").unwrap();
    let output = console(root.path(), b"/model\n/exit\n");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert!(
        stderr.contains("session refresh failed (HTTP 400)"),
        "{stderr}"
    );
    assert!(stderr.contains("Use /model MODEL_ID"), "{stderr}");
    assert_eq!(fs::read(&file).unwrap(), before);
    let output = session_console(root.path(), b"/model gpt-6.2-sol\n/exit\n", Some("alpha"));
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let before: Value = serde_json::from_slice(&before).unwrap();
    let after: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    assert_eq!(after, before);
    let resumed = session_console(root.path(), b"/model status\n/exit\n", Some("alpha"));
    assert!(String::from_utf8_lossy(&resumed.stderr).contains("Model: gpt-6.2-sol"));
    assert!(output.stdout.is_empty());
}
#[test]
fn unified_login_failure_or_model_cancel_preserves_existing_config() {
    for (deny, input) in [
        (true, b"/login chatgpt\n/exit\n".as_slice()),
        (false, b"/login chatgpt\n/cancel\n/exit\n".as_slice()),
    ] {
        let root = tempfile::tempdir().unwrap();
        let file = setup(root.path(), deny);
        let original = b"{\"model\":\"old-model\",\"base_url\":\"https://example.invalid\"}";
        fs::write(&file, original).unwrap();
        let output = console(root.path(), input);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(fs::read(file).unwrap(), original);
        if deny {
            assert!(String::from_utf8_lossy(&output.stderr).contains("HTTP 401"));
        }
    }
}

#[test]
fn cancelling_model_selection_does_not_change_existing_account_credentials() {
    let root = tempfile::tempdir().unwrap();
    let file = setup(root.path(), false);
    let auth = root.path().join(".app/data/connections/accounts/chatgpt");
    fs::create_dir_all(&auth).unwrap();
    fs::write(auth.join("active-account"), "account-A").unwrap();
    let original=json!({"model":"old","base_url":"https://example.invalid","provider":{"exec":["fixture","--data-dir",auth,"worker"]}}).to_string();
    fs::write(&file, &original).unwrap();
    let output = console(root.path(), b"/login chatgpt\n/cancel\n/exit\n");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        fs::read_to_string(auth.join("active-account")).unwrap(),
        "account-A"
    );
    assert_eq!(fs::read_to_string(file).unwrap(), original);
}

#[test]
fn oauth_wait_can_be_cancelled_without_waiting_for_callback_timeout() {
    let root = tempfile::tempdir().unwrap();
    setup(root.path(), false);
    fs::write(root.path().join(".app/data/slow-login"), "fixture").unwrap();
    let mut cmd = plugin_command();
    support::isolate(&mut cmd, root.path());
    let mut child = cmd
        .args(["console", "--no-logo", "-C", root.path().to_str().unwrap()])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let start = Instant::now();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"/login chatgpt\n/cancel\n/exit\n")
        .unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        start.elapsed() < Duration::from_secs(3),
        "cancellation blocked on native OAuth child"
    );
    assert!(String::from_utf8_lossy(&output.stderr).contains("login cancelled"));
}
