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

fn fixture_account(root: &Path, config: &Value) -> std::path::PathBuf {
    let directory = Path::new(config["provider"]["exec"][2].as_str().unwrap());
    assert!(directory.is_absolute());
    // Canonicalize both sides: Windows may add a verbatim prefix to an ordinary path.
    let directory = directory.canonicalize().unwrap();
    let data = root.join(".app/data").canonicalize().unwrap();
    assert_eq!(
        directory.strip_prefix(data).unwrap().parent(),
        Some(Path::new("connections/accounts/chatgpt"))
    );
    let account = directory.join("accounts.json");
    assert!(account.symlink_metadata().unwrap().is_file());
    account
}

fn console(root: &Path, input: &[u8]) -> Output {
    session_console(root, input, None)
}
fn session_console(root: &Path, input: &[u8], name: Option<&str>) -> Output {
    let mut cmd = plugin_command();
    support::isolate(&mut cmd, root);
    let mut child = cmd
        .env("I_OFFLINE_RATES", "1")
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
fn offline_model_picker_distinguishes_cached_builtin_and_missing_rates() {
    let root = tempfile::tempdir().unwrap();
    let config = setup(root.path(), false);
    let login = console(root.path(), b"/login chatgpt\n1\n/exit\n");
    assert!(login.status.success());
    let before = fs::read(&config).unwrap();
    let cache = root.path().join(".app/cache");
    fs::create_dir_all(&cache).unwrap();
    let file = cache.join("chatgpt-standard-rates.json");
    let now = std::time::UNIX_EPOCH.elapsed().unwrap().as_secs();
    for (checked, label) in [(now, "checked 0h ago"), (1, "stale · checked ")] {
        let snapshot = json!({"checked":checked,"prices":{"fixture-model":[7,1,21]}}).to_string();
        fs::write(&file, &snapshot).unwrap();
        let output = console(root.path(), b"/model\n/cancel\n/exit\n");
        let text = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{text}");
        assert!(text.contains("1  fixture-model  [$7/21]"), "{text}");
        assert!(
            text.contains("2  gpt-6.2-sol  [$2/10 · built-in]"),
            "{text}"
        );
        assert!(text.contains(&format!("Rate snapshot ({label}")), "{text}");
        assert_eq!(fs::read_to_string(&file).unwrap(), snapshot);
        assert_eq!(fs::read(&config).unwrap(), before);
        assert!(!cache.join("chatgpt-rates.attempt").exists());
        assert!(!String::from_utf8_lossy(&output.stdout).contains("fixture connection reply"));
    }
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
fn local_uncertain_retry_needs_separate_consent_and_stops_at_limits() {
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
    let transport = [
        (None, None, 4, 4, false, 0),
        (Some(2), None, 4, 4, false, 0),
        (None, Some(json!(0)), 4, 4, false, 0),
        (Some(0), Some(json!(2)), 4, 4, false, 0),
        (None, Some(json!(2)), 4, 4, true, 0),
        (None, Some(json!(2)), 1, 4, false, 0),
        (None, Some(json!(2)), 4, 1, false, 0),
        (Some(1), Some(json!(2)), 4, 4, false, 1),
        (None, Some(json!(1)), 4, 4, false, 1),
        (None, Some(json!(2)), 2, 4, false, 1),
        (None, Some(json!(2)), 4, 4, false, 2),
        (None, Some(json!("unlimited")), 6, 6, false, 4),
        (None, Some(json!("unlimited")), 2, 6, false, 1),
    ];
    let body = [
        (Some(2), None, 4, 4, false, 0),
        (Some(2), Some(json!(1)), 4, 4, false, 1),
        (Some(2), Some(json!(2)), 4, 4, false, 2),
    ];
    let arguments = [
        (true, 4, (None, Some(json!("unlimited")), 6, 6, false, 4)),
        (false, 2, (None, Some(json!("unlimited")), 4, 4, false, 0)),
        (true, 2, (None, Some(json!(1)), 6, 6, false, 1)),
        (true, 2, (None, Some(json!("unlimited")), 4, 4, true, 0)),
        (true, 2, (None, Some(json!("unlimited")), 1, 4, false, 0)),
        (true, 2, (None, Some(json!("unlimited")), 4, 1, false, 0)),
        (true, 2, (Some(0), Some(json!(1)), 4, 4, false, 0)),
        (true, 2, (None, None, 4, 4, false, 0)),
        (true, 1, (None, Some(json!(1)), 4, 4, false, 1)),
    ];
    let cases = transport
        .into_iter()
        .map(|case| ("response_transport_uncertain", case))
        .chain(
            body.into_iter()
                .map(|case| ("response_body_interrupted", case)),
        )
        .map(|(kind, case)| (kind, false, if case.5 == 4 { 4 } else { 2 }, case))
        .chain(arguments.into_iter().map(|(enabled, faults, case)| {
            ("function_arguments_interrupted", enabled, faults, case)
        }));
    for (kind, enabled, faults, (limit, replay_limit, request_limit, attempts, shared, expected)) in
        cases
    {
        let tool_stream = kind == "function_arguments_interrupted";
        settings["retry_interrupted_tools"] = json!(enabled);
        settings["network_retries"] = json!(limit);
        settings["managed_attempt_limit"] = json!(attempts);
        settings["resources"]["max_requests"] = json!(request_limit);
        if let Some(cap) = replay_limit {
            settings["uncertain_retries"] = cap;
        } else {
            settings
                .as_object_mut()
                .unwrap()
                .remove("uncertain_retries");
        }
        fs::write(&config, settings.to_string()).unwrap();
        fs::write(&path, vec![kind; faults].join("\n")).unwrap();
        let mut command = Command::new(env!("CARGO_BIN_EXE_i"));
        support::isolate(&mut command, root.path());
        let inbox = root.path().join("transport-events.json");
        let turn = i_session::steering::begin_turn(&inbox, false, None).unwrap();
        if shared {
            command.env("I_CONSOLE_SHARED_TASK", "fixture");
        } else {
            command
                .env(i_session::steering::INBOX_ENV, &inbox)
                .env(i_session::steering::TURN_ENV, &turn);
        }
        let output = command
            .arg("-C")
            .arg(root.path())
            .arg("--config")
            .arg(&config)
            .arg("one request")
            .env("I_APPROVAL_TOKEN", "fixture")
            .env("I_CONSOLE_QUESTIONS", "1")
            .env("I_CONSOLE_TOOL_DETAILS", "1")
            .env("I_CONSOLE_LIVE_RETRY", "1")
            .stdin(Stdio::null())
            .output()
            .unwrap();
        let err = String::from_utf8_lossy(&output.stderr);
        assert!(!err.contains(":question:"), "{err}");
        assert_eq!(err.matches(":retry:").count(), expected, "{err}");
        assert_eq!(output.status.success(), expected == faults, "{err}");
        if expected == faults {
            if tool_stream {
                assert!(
                    err.contains(":retry:2:response_transport_uncertain:1"),
                    "{err}"
                );
            } else {
                assert!(
                    err.contains(":retry:1:") && err.contains(":retry:2:"),
                    "{err}"
                );
            }
            assert!(!path.exists());
        } else {
            assert!(err.contains(":submission-unknown"), "{err}");
            if expected == 0 {
                assert_eq!(fs::read_to_string(&path).unwrap(), kind);
            } else {
                assert!(!path.exists());
            }
        }
        let last = err
            .split('\x1e')
            .filter_map(|s| s.strip_prefix("fixture:resources:"))
            .next_back()
            .unwrap();
        let usage: Value = serde_json::from_str(last).unwrap();
        assert_eq!(usage["requests"], expected + 1);
        if tool_stream {
            let network = err
                .split('\x1e')
                .find_map(|s| s.strip_prefix("fixture:network:"))
                .unwrap();
            let summary: i_protocol::NetworkSummary = serde_json::from_str(network).unwrap();
            assert_eq!(summary.tool_retries, expected as u64);
            assert_eq!(
                summary.tool_interruptions,
                (expected + 1).min(faults) as u64
            );
            assert_eq!(summary.attempts, expected as u64 + 1);
        }
        use i_protocol::harness::HarnessEvent::{NetworkLost, NetworkRestored};
        let events: Vec<_> = i_session::steering::timeline(&inbox)
            .unwrap()
            .into_iter()
            .filter(|row| row.turn_id == turn && matches!(row.kind, NetworkLost | NetworkRestored))
            .map(|row| row.kind)
            .collect();
        if shared {
            assert!(events.is_empty());
        } else if expected == faults {
            assert_eq!(events, [NetworkLost, NetworkRestored]);
        } else {
            assert_eq!(events, [NetworkLost]);
        }
        let _ = fs::remove_file(root.path().join(".app/data/replayed-history.json"));
    }
}

#[cfg(feature = "bundled")]
#[test]
fn steering_during_uncertain_reconnect_does_not_send_another_request() {
    use std::io::{BufRead, BufReader};
    let root = tempfile::tempdir().unwrap();
    let config = setup(root.path(), false);
    assert!(
        console(root.path(), b"/login chatgpt\n1\n/exit\n")
            .status
            .success()
    );
    let mut settings: Value = serde_json::from_slice(&fs::read(&config).unwrap()).unwrap();
    settings["network_retries"] = json!(3);
    settings["uncertain_retries"] = json!("unlimited");
    fs::write(&config, settings.to_string()).unwrap();
    let fault = root.path().join(".app/data/connect-failure-once");
    // A later failure before submission cannot resolve the first uncertain POST.
    for (attempt, failure) in [
        (1, "response_transport_uncertain"),
        (2, "response_transport_uncertain\nconnect_interrupted"),
    ] {
        let inbox = root.path().join(format!("inbox-{attempt}.json"));
        let turn = i_session::steering::begin_turn(&inbox, false, None).unwrap();
        fs::write(&fault, format!("{failure}\nnot_expected")).unwrap();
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
            .env(i_session::steering::INBOX_ENV, &inbox)
            .env(i_session::steering::TURN_ENV, turn)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut frames = BufReader::new(child.stderr.take().unwrap());
        let mut stderr = Vec::new();
        let mut retries = 0;
        loop {
            let start = stderr.len();
            if frames.read_until(0x1e, &mut stderr).unwrap() == 0 {
                break;
            }
            if stderr[start..].starts_with(b"fixture:retry:") {
                retries += 1;
                if retries == attempt {
                    i_session::steering::enqueue_local(&inbox, "inspect only").unwrap();
                }
            }
        }
        let err = String::from_utf8_lossy(&stderr);
        assert!(!child.wait().unwrap().success(), "{err}");
        assert!(err.contains(":submission-unknown"), "{err}");
        assert_eq!(retries, attempt, "{err}");
        assert_eq!(err.matches("fixture:retry-done").count(), retries, "{err}");
        assert_eq!(fs::read_to_string(&fault).unwrap(), "not_expected");
        assert!(i_session::steering::has_pending(&inbox).unwrap());
    }
}

#[cfg(feature = "bundled")]
#[test]
fn temporary_refusals_recover_after_four_retries_without_user_input() {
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
    let fault = data.join("connect-failure-once");
    let refusal = "subscription_sharing_user_unavailable:0";
    fs::write(
        &fault,
        format!("{refusal}\n{refusal}\nrate_limit_exceeded:0\n{refusal}"),
    )
    .unwrap();
    let started = std::time::Instant::now();
    let output = console(root.path(), b"wait for provider\n/exit\n");
    let resources = meter(&output);
    let net = &resources["network"];
    assert_eq!(net["managed_worker_attempts"], 5);
    assert!(output.status.success());
    assert!(started.elapsed().as_secs() >= 14);
    assert_eq!(net["safe_retries"], 4);
    assert_eq!(net["uncertain_retries"], 0);
    assert_eq!(resources["requests"], 1);
    assert!(!fault.exists() && !data.join("replayed-history.json").exists());
}

#[cfg(feature = "bundled")]
#[test]
fn network_switch_stops_at_first_uncertain_submission_without_consent() {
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
    fs::write(
        &path,
        "connect_interrupted\nresponse_transport_uncertain\nnot_expected",
    )
    .unwrap();
    let output = console(root.path(), b"one logical request\n/exit\n");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{stderr}");
    let resources = meter(&output);
    let net = &resources["network"];
    assert_eq!(net["managed_worker_attempts"], 2, "{stderr}");
    assert_eq!(net["uncertain_retries"], 0);
    assert_eq!(net["safe_retries"], 1);
    assert_eq!(net["attempts"][1]["stage"], "submission_unknown");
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
        "subscription_sharing_user_unavailable:1",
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
    assert_eq!(network["safe_retries"], 1);
    assert_eq!(network["uncertain_retries"], 0);
    assert_eq!(network["attempts"][0]["stage"], "provider_rejected");
    assert_eq!(network["attempts"][0]["diagnostic_phase"], "http_rejection");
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
    let notice = String::from_utf8_lossy(&output.stderr);
    assert!(
        (notice.contains("Response incomplete or invalid")
            || notice.contains("厂商响应不完整或无效"))
            && notice.contains("/recover"),
        "{notice}"
    );
    assert!(!notice.contains("Turn failed:"));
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
fn bounded_managed_attempts_hold_on_limit_and_invalid_refusal() {
    for (failure, limit, retries, expected) in [
        ("rate_limit_exceeded:2", 2, 4, 2),
        ("rate_limit_exceeded:2", 6, 1, 2),
        ("subscription_sharing_user_unavailable:301", 2, 4, 1),
        ("subscription_sharing_user_unavailable:0", 1, 4, 1),
        ("subscription_sharing_user_unavailable:0", 2, 0, 1),
        ("unknown:1", 2, 4, 1),
    ] {
        let root = tempfile::tempdir().unwrap();
        let config = setup(root.path(), false);
        assert!(
            console(root.path(), b"/login chatgpt\n1\n/exit\n")
                .status
                .success()
        );
        let mut settings: Value = serde_json::from_slice(&fs::read(&config).unwrap()).unwrap();
        settings["managed_attempt_limit"] = json!(limit);
        settings["network_retries"] = json!(retries);
        fs::write(config, settings.to_string()).unwrap();
        let file = root.path().join(".app/data/connect-failure-once");
        fs::write(&file, format!("{failure}\n{failure}\nnever")).unwrap();
        let start = std::time::Instant::now();
        let output = console(root.path(), b"refused\n/exit\n");
        assert!(!output.status.success());
        let resources = meter(&output);
        assert_eq!(resources["failure_stage"], "provider_rejected");
        assert_eq!(resources["network"]["managed_worker_attempts"], expected);
        assert!(!String::from_utf8_lossy(&output.stderr).contains("inference was not submitted"));
        if expected == 2 {
            assert!(start.elapsed().as_secs() >= 2);
        }
        assert_eq!(
            fs::read_to_string(file).unwrap(),
            if expected == 2 {
                "never".to_owned()
            } else {
                format!("{failure}\nnever")
            }
        );
    }
}

#[cfg(feature = "bundled")]
#[test]
fn recovery_hints_require_the_matching_phase_and_never_grant_a_retry() {
    for (phase, hint, language, expected) in [
        (
            "http_rejection",
            "astra_persistent",
            "zh-CN",
            "退出持续推理",
        ),
        (
            "http_rejection",
            "astra_persistent",
            "en",
            "exit persistent mode",
        ),
        (
            "response_body",
            "tool_stream_interrupted",
            "zh-CN",
            "本次待处理的工具未执行",
        ),
        (
            "response_body",
            "tool_stream_interrupted",
            "en",
            "Pending tools were not executed",
        ),
        (
            "response_body",
            "tool_stream_after_completion",
            "zh-CN",
            "已收到完成事件",
        ),
        (
            "response_body",
            "tool_stream_after_completion",
            "en",
            "A completion event was received",
        ),
        (
            "response_body",
            "tool_stream_partial_frame",
            "en",
            "an incomplete trailing event",
        ),
        (
            "response_body",
            "tool_stream_partial_frame",
            "zh-CN",
            "末尾有未收完整的事件",
        ),
        ("http_rejection", "tool_stream_partial_frame", "en", ""),
        ("http_rejection", "tool_stream_after_completion", "en", ""),
        ("response_body", "astra_persistent", "en", ""),
        ("http_rejection", "tool_stream_interrupted", "en", ""),
        ("http_rejection", "PRIVATE_UNKNOWN", "en", ""),
    ] {
        let root = tempfile::tempdir().unwrap();
        let config = setup(root.path(), false);
        assert!(
            console(root.path(), b"/login chatgpt\n1\n/exit\n")
                .status
                .success()
        );
        let mut settings: Value = serde_json::from_slice(&fs::read(&config).unwrap()).unwrap();
        settings["managed_attempt_limit"] = json!(3);
        settings["network_retries"] = json!(2);
        settings["uncertain_retries"] = json!(1);
        settings["retry_interrupted_tools"] = json!(true);
        fs::write(config, settings.to_string()).unwrap();
        fs::write(
            root.path().join(".app/config/language.json"),
            json!(language).to_string(),
        )
        .unwrap();
        let sequence = root.path().join(".app/data/connect-failure-once");
        fs::write(&sequence, format!("{phase}/{hint}\nnever")).unwrap();
        let output = console(root.path(), b"read a fixture\n/exit\n");
        let text = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success());
        assert!(!text.contains("PRIVATE_UNKNOWN"));
        assert!(text.contains(expected), "{phase} {hint}: {text}");
        let switch = !expected.is_empty() && phase == "http_rejection";
        for command in ["/model gpt-6.3-astra auto", "/model status"] {
            assert_eq!(text.matches(command).count(), usize::from(switch), "{text}");
        }
        if !expected.is_empty() && phase == "response_body" {
            if hint == "tool_stream_after_completion" {
                assert!(
                    !text.contains("未收到完成事件")
                        && !text.contains("without a completion event")
                );
                assert!(text.contains(if language == "zh-CN" {
                    "本次待处理的工具未执行"
                } else {
                    "Pending tools were not executed"
                }));
            }
            for command in ["/events network", "/history", "/recover"] {
                assert_eq!(text.matches(command).count(), 1, "{text}");
            }
            assert!(
                text.contains(if language == "zh-CN" {
                    "重发可能重复计费"
                } else {
                    "Resending may incur duplicate charges"
                }),
                "{text}"
            );
        } else {
            assert!(!text.contains("Pending tools were not executed"));
        }
        let resources = meter(&output);
        let network = &resources["network"];
        assert_eq!(resources["requests"], 1);
        assert_eq!(network["managed_worker_attempts"], 1);
        assert_eq!(network["safe_retries"], 0);
        assert_eq!(network["uncertain_retries"], 0);
        assert_eq!(network["attempts"][0]["diagnostic_phase"], phase);
        assert_eq!(fs::read_to_string(sequence).unwrap(), "never");
    }
}

#[cfg(feature = "bundled")]
#[test]
fn standalone_stream_interruption_keeps_billing_and_recovery_advice() {
    for (hint, language, warning, event) in [
        (
            "tool_stream_interrupted",
            "zh-CN",
            "请求可能已计费",
            "未收到完成事件",
        ),
        (
            "tool_stream_interrupted",
            "en",
            "may have been billed",
            "without a completion event",
        ),
        (
            "tool_stream_partial_frame",
            "zh-CN",
            "请求可能已计费",
            "末尾有未收完整的事件",
        ),
        (
            "tool_stream_partial_frame",
            "en",
            "may have been billed",
            "an incomplete trailing event",
        ),
        (
            "tool_stream_after_completion",
            "zh-CN",
            "请求可能已计费",
            "已收到完成事件",
        ),
        (
            "tool_stream_after_completion",
            "en",
            "may have been billed",
            "A completion event was received",
        ),
    ] {
        let root = tempfile::tempdir().unwrap();
        let config = setup(root.path(), false);
        assert!(
            console(root.path(), b"/login chatgpt\n1\n/exit\n")
                .status
                .success()
        );
        fs::write(
            root.path().join(".app/config/language.json"),
            json!(language).to_string(),
        )
        .unwrap();
        let sequence = root.path().join(".app/data/connect-failure-once");
        fs::write(&sequence, format!("response_body/{hint}\nnever")).unwrap();
        let mut command = Command::new(env!("CARGO_BIN_EXE_i"));
        support::isolate(&mut command, root.path());
        let output = command
            .arg("-C")
            .arg(root.path())
            .arg("--config")
            .arg(config)
            .arg("one request")
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert!(!output.status.success());
        let text = String::from_utf8_lossy(&output.stderr);
        for expected in [warning, event, "/events network", "/history", "/recover"] {
            assert_eq!(text.matches(expected).count(), 1, "{text}");
        }
        assert_eq!(fs::read_to_string(sequence).unwrap(), "never");
    }
}

#[cfg(feature = "bundled")]
#[test]
fn conflicting_retry_code_cannot_override_provider_rejection() {
    // A suffixed fixture code sends http_rejection and Retry-After. Neither
    // a pre-submit code nor an uncertain retry allowance can authorize replay.
    for code in [
        "connect_timeout",
        "connect_interrupted",
        "connect_unreachable",
        "auth_signing_keys_unavailable",
        "auth_refresh_not_applied",
        "response_transport_uncertain",
    ] {
        let root = tempfile::tempdir().unwrap();
        let config = setup(root.path(), false);
        assert!(
            console(root.path(), b"/login chatgpt\n1\n/exit\n")
                .status
                .success()
        );
        let mut settings: Value = serde_json::from_slice(&fs::read(&config).unwrap()).unwrap();
        settings["managed_attempt_limit"] = json!(3);
        settings["network_retries"] = json!(2);
        settings["uncertain_retries"] = json!(1);
        fs::write(config, settings.to_string()).unwrap();
        let data = root.path().join(".app/data");
        let sequence = data.join("connect-failure-once");
        fs::write(&sequence, format!("{code}:0\nnever")).unwrap();
        let output = console(root.path(), b"conflicting failure\n/exit\n");
        assert!(!output.status.success(), "{code}");
        let resources = meter(&output);
        let network = &resources["network"];
        assert_eq!(network["managed_worker_attempts"], 1, "{code}: {network}");
        assert_eq!(network["safe_retries"], 0);
        assert_eq!(network["uncertain_retries"], 0);
        assert_eq!(resources["requests"], 1);
        assert_eq!(
            resources["failure_stage"], "provider_rejected",
            "{code}: {network}"
        );
        assert_eq!(network["attempts"][0]["stage"], "provider_rejected");
        assert_eq!(network["attempts"][0]["diagnostic_phase"], "http_rejection");
        assert!(network["last_safe_failure_kind"].is_null());
        assert_eq!(fs::read_to_string(sequence).unwrap(), "never");
        assert!(data.join("replayed-history.json").is_file());
    }
}

// Drive the same task channel as an interactive console. Piped console input
// intentionally leaves tool details off and prints the full error chain.
#[cfg(feature = "bundled")]
fn interrupted_console_task(root: &Path, config: &Path) -> Output {
    let inbox = root.join("transport-events.json");
    let turn = i_session::steering::begin_turn(&inbox, false, None).unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_i"));
    support::isolate(&mut command, root);
    command
        .arg("-C")
        .arg(root)
        .arg("--config")
        .arg(config)
        .arg("one request")
        .env("I_APPROVAL_TOKEN", "fixture")
        .env("I_CONSOLE_QUESTIONS", "1")
        .env("I_CONSOLE_TOOL_DETAILS", "1")
        .env("I_CONSOLE_LIVE_RETRY", "1")
        .env("I_CONSOLE_CANCEL_FILE", root.join("cancel"))
        .env(i_session::steering::INBOX_ENV, &inbox)
        .env(i_session::steering::TURN_ENV, turn)
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

#[cfg(feature = "bundled")]
#[test]
fn uncertain_console_diagnostics_distinguish_transport_body_and_tool_arguments() {
    for (kind, phase, en, zh) in [
        (
            "response_transport_uncertain",
            "response_transport",
            "Interrupted while waiting for the model response",
            "等待模型响应时连接中断",
        ),
        (
            "response_body_interrupted",
            "response_body",
            "Interrupted while reading the model response",
            "读取模型回复时连接中断",
        ),
        (
            "function_arguments_interrupted",
            "response_body",
            "Interrupted while receiving tool arguments; incomplete call discarded",
            "接收工具参数时连接中断，已丢弃不完整的调用",
        ),
    ] {
        // The noninteractive report includes the per-attempt trace; an
        // interactive task streams the budget and network summary separately.
        for (language, expected) in [("en", None), ("en", Some(en)), ("zh-CN", Some(zh))] {
            let root = tempfile::tempdir().unwrap();
            let config = setup(root.path(), false);
            assert!(
                console(root.path(), b"/login chatgpt\n1\n/exit\n")
                    .status
                    .success()
            );
            let mut settings: Value = serde_json::from_slice(&fs::read(&config).unwrap()).unwrap();
            settings["managed_attempt_limit"] = json!(2);
            settings["uncertain_retries"] = json!(0);
            settings["resources"]["max_requests"] = json!(2);
            fs::write(&config, settings.to_string()).unwrap();
            fs::write(
                root.path().join(".app/config/language.json"),
                json!(language).to_string(),
            )
            .unwrap();
            let sequence = root.path().join(".app/data/connect-failure-once");
            fs::write(&sequence, format!("{kind}\nnever")).unwrap();
            let Some(expected) = expected else {
                let output = console(root.path(), b"check local changes\n/exit\n");
                assert!(!output.status.success());
                let resources = meter(&output);
                let network = &resources["network"];
                assert_eq!(resources["requests"], 1);
                assert_eq!(network["managed_worker_attempts"], 1);
                assert_eq!(network["safe_retries"], 0);
                assert_eq!(network["uncertain_retries"], 0);
                assert_eq!(network["attempts"][0]["stage"], "submission_unknown");
                assert_eq!(network["attempts"][0]["diagnostic_phase"], phase);
                assert_eq!(fs::read_to_string(sequence).unwrap(), "never");
                continue;
            };
            let output = interrupted_console_task(root.path(), &config);
            let text = String::from_utf8_lossy(&output.stderr);
            assert!(!output.status.success());
            let resources: Value = serde_json::from_str(
                text.split('\x1e')
                    .filter_map(|s| s.strip_prefix("fixture:resources:"))
                    .next_back()
                    .unwrap(),
            )
            .unwrap();
            let summary: i_protocol::NetworkSummary = serde_json::from_str(
                text.split('\x1e')
                    .find_map(|s| s.strip_prefix("fixture:network:"))
                    .unwrap(),
            )
            .unwrap();
            assert_eq!(resources["requests"], 1);
            assert_eq!((summary.attempts, summary.failed), (1, 1));
            assert_eq!(
                (
                    summary.safe_retries,
                    summary.uncertain_retries,
                    summary.tool_retries
                ),
                (0, 0, 0)
            );
            assert_eq!(
                summary.tool_interruptions,
                u64::from(kind == "function_arguments_interrupted")
            );
            assert_eq!(fs::read_to_string(sequence).unwrap(), "never");
            assert!(text.contains(expected), "{kind} {language}: {text}");
            assert!(!text.contains("fixture connect failure") && !text.contains("Caused by:"));
            assert_eq!(text.matches("fixture:submission-unknown").count(), 1);
            for frame in [
                ":invalid-response",
                ":tool-approval:",
                ":question:",
                ":retry:",
            ] {
                assert!(!text.contains(frame), "{text}");
            }
        }
    }
}

#[cfg(feature = "bundled")]
#[test]
fn interrupted_tool_tail_preserves_the_logical_stage_and_never_retries_that_tail() {
    for replay in [true, false] {
        let root = tempfile::tempdir().unwrap();
        let config = setup(root.path(), false);
        assert!(
            console(root.path(), b"/login chatgpt\n1\n/exit\n")
                .status
                .success()
        );
        let mut settings: Value = serde_json::from_slice(&fs::read(&config).unwrap()).unwrap();
        settings["managed_attempt_limit"] = json!(4);
        settings["network_retries"] = json!(3);
        settings["uncertain_retries"] = json!(2);
        settings["retry_interrupted_tools"] = json!(true);
        fs::write(&config, settings.to_string()).unwrap();
        fs::write(root.path().join(".app/config/language.json"), r#""zh-CN""#).unwrap();
        let sequence = root.path().join(".app/data/connect-failure-once");
        let first = if replay {
            "response_transport_uncertain\n"
        } else {
            ""
        };
        fs::write(
            &sequence,
            format!("{first}response_body/tool_stream_partial_frame\nnever"),
        )
        .unwrap();
        let output = interrupted_console_task(root.path(), &config);
        assert!(!output.status.success());
        let text = String::from_utf8_lossy(&output.stderr);
        let summary: i_protocol::NetworkSummary = serde_json::from_str(
            text.split('\x1e')
                .find_map(|s| s.strip_prefix("fixture:network:"))
                .unwrap(),
        )
        .unwrap();
        let count = u64::from(replay);
        assert_eq!(summary.attempts, 1 + count);
        assert_eq!(summary.failed, summary.attempts);
        assert_eq!(summary.uncertain_retries, count);
        assert_eq!((summary.safe_retries, summary.tool_retries), (0, 0));
        let usage: Value = serde_json::from_str(
            text.split('\x1e')
                .filter_map(|s| s.strip_prefix("fixture:resources:"))
                .next_back()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(usage["requests"], 1 + count);
        assert_eq!(fs::read_to_string(sequence).unwrap(), "never");
        assert_eq!(text.matches(":retry:").count(), usize::from(replay));
        assert!(!text.contains(":tool-approval:") && !text.contains(":question:"));
        assert_eq!(
            text.matches(":submission-unknown").count(),
            usize::from(replay)
        );
        assert_eq!(
            text.matches(":invalid-response").count(),
            usize::from(!replay)
        );
        assert_eq!(
            text.matches("model_submission_unknown").count(),
            usize::from(replay),
            "{text}"
        );
        assert_eq!(
            text.matches("provider_invalid_response").count(),
            usize::from(!replay)
        );
        assert!(text.contains("worker diagnostic phase: response_body"));
        for message in [
            "末尾有未收完整的事件",
            "本次待处理的工具未执行",
            "/events network",
            "/history",
        ] {
            assert_eq!(text.matches(message).count(), 1, "{text}");
        }
    }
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
    assert_eq!(resources["network"]["managed_worker_attempts"], 1);
    assert_eq!(resources["failure_stage"], "submission_unknown");
    assert!(!stderr.contains("inference was not submitted"));
    assert_eq!(
        fs::read_to_string(&sequence).unwrap(),
        "connect_interrupted\nnot_expected"
    );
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
    let account = fixture_account(root.path(), &config);
    let session = root.path().join("session.json");
    let mut previous_key = None;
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
        let saved = i_session::session_meter::Totals::read(&session).unwrap();
        let meter = serde_json::to_value(&saved).unwrap();
        let key = meter["last_main"][0].as_str().unwrap();
        assert_eq!(key.len(), 64);
        assert_eq!(saved.main_input(key), Some(120));
        if let Some(old) = previous_key.replace(key.to_owned()) {
            assert_eq!(saved.main_input(&old).is_some(), turn == 2);
        }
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
#[cfg(feature = "bundled")]
#[test]
fn model_menu_round_trips_provider_defined_efforts_without_changing_the_connection() {
    let root = tempfile::tempdir().unwrap();
    let file = setup(root.path(), false);
    let data = root.path().join(".app/data");
    let model = "next-model";
    let future = format!("fixture-{}", std::process::id());
    fs::write(
        data.join("model-catalog.json"),
        json!({"models":[
            {"slug":"fixture-model","visibility":"list"},
            {"slug":model,"visibility":"list","context_window":131072,
             "supported_reasoning_levels":[{"effort":"ultra"},{"effort":"persistent"},{"effort":future}]}
        ]}).to_string(),
    ).unwrap();
    assert!(
        console(root.path(), b"/login chatgpt\n1\n/exit\n")
            .status
            .success()
    );
    let before = fs::read(&file).unwrap();
    let config: Value = serde_json::from_slice(&before).unwrap();
    // The catalog cache is scoped to the active identity, even for a mock connection.
    let account = fixture_account(root.path(), &config);
    let identity = json!({"host":"mock.invalid","active":"fixture","accounts":[{
        "id":"fixture","issuer":"mock.invalid","subject":"fixture","client_id":"fixture",
        "credentials":{"scopes":[]}
    }]})
    .to_string();
    fs::write(&account, &identity).unwrap();
    for effort in ["ultra", "persistent", future.as_str()] {
        let selection = format!("/model\n2\n{effort}\n/exit\n");
        let chosen = session_console(root.path(), selection.as_bytes(), Some(effort));
        let menu = String::from_utf8_lossy(&chosen.stderr);
        assert!(
            chosen.status.success() && menu.contains(&format!("auto, ultra, persistent, {future}")),
            "{menu}"
        );
        assert!(!menu.contains("plugin operation failed"), "{menu}");
        fs::write(
            data.join("expected-model.json"),
            json!({"model":model,"effort":effort}).to_string(),
        )
        .unwrap();
        let resumed = session_console(root.path(), b"/model status\nhello\n/exit\n", Some(effort));
        let status = String::from_utf8_lossy(&resumed.stderr);
        assert!(
            resumed.status.success() && status.contains(&format!("Thinking effort: {effort}")),
            "{status}"
        );
        assert!(
            String::from_utf8_lossy(&resumed.stdout).contains("fixture connection reply"),
            "{status}"
        );
        assert_eq!(fs::read(&file).unwrap(), before);
        assert_eq!(fs::read_to_string(&account).unwrap(), identity);
    }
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
