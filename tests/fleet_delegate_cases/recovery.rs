use super::*;
use i_session::steering;
use std::process::Child;

mod dispatch_state;

fn poll_request(listener: &TcpListener) -> Option<TcpStream> {
    // Never let accept outlive the caller's deadline, including after a restart.
    listener.set_nonblocking(true).unwrap();
    match listener.accept() {
        Ok((socket, _)) => Some(socket),
        Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => None,
        Err(err) => panic!("poll model listener: {err}"),
    }
}

#[test]
fn idle_blocking_listener_does_not_stall_request_checks() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let waiter = thread::spawn(move || {
        let mut socket = poll_request(&listener);
        tx.send(socket.is_none()).unwrap();
        // A completed connect does not guarantee immediate accept readiness.
        let deadline = Instant::now() + Duration::from_secs(5);
        while socket.is_none() {
            assert!(Instant::now() < deadline, "first request after idle");
            thread::sleep(Duration::from_millis(1));
            socket = poll_request(&listener);
        }
        (listener, socket.unwrap())
    });
    let idle = rx.recv_timeout(Duration::from_secs(5));
    // A real request after the idle poll also releases a regressed blocking accept.
    let client = TcpStream::connect_timeout(&addr, Duration::from_secs(5)).unwrap();
    let (listener, socket) = waiter.join().unwrap();
    assert_eq!(idle, Ok(true));
    assert_eq!(socket.peer_addr().unwrap(), client.local_addr().unwrap());
    assert!(poll_request(&listener).is_none());
}

pub(super) fn next(listener: &TcpListener, child: &mut Child) -> (TcpStream, Value) {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if let Some(socket) = poll_request(listener) {
            let body = request(&socket);
            return (socket, body);
        }
        if child.try_wait().unwrap().is_some() || Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            let mut err = String::new();
            child
                .stderr
                .take()
                .unwrap()
                .read_to_string(&mut err)
                .unwrap();
            panic!("expected model request: {err}");
        }
        thread::sleep(Duration::from_millis(10));
    }
}

pub(super) fn local_exit(listener: &TcpListener, mut child: Child) -> Output {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let exited = child.try_wait().unwrap().is_some();
        let extra = poll_request(listener).is_some();
        if extra || Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("expected local exit without replay; extra request: {extra}");
        }
        if exited {
            return child.wait_with_output().unwrap();
        }
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
#[should_panic(expected = "expected local exit without replay; extra request: true")]
fn local_exit_rejects_a_queued_request_even_after_process_exit() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let _extra = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_i"));
    support::isolate(&mut cmd, dir.path());
    let mut child = cmd.arg("--version").stdout(Stdio::null()).spawn().unwrap();
    assert!(child.wait().unwrap().success());
    local_exit(&listener, child);
}

pub(super) fn stopped_locally(listener: &TcpListener, child: Child) -> String {
    let out = local_exit(listener, child);
    assert!(!out.status.success());
    String::from_utf8(out.stderr).unwrap()
}

#[test]
fn crash_replays_local_receipt_once_only_to_its_original_turn_and_goal() {
    for case in [
        "reopen",
        "revision",
        "different_turn",
        "unconfirmed",
        "offline",
        "after_save",
        "cancel",
        "revoke",
        "revision_live",
        "second_wave",
        "ready_at_boundary",
        "paged_after_save",
        "archive_failure",
    ] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let config = root.join(".app/config");
        fs::create_dir_all(&config).unwrap();
        fs::write(config.join("fleet.json"), grants().to_string()).unwrap();
        let settings = config.join("rates.json");
        fs::write(&settings, priced_config().to_string()).unwrap();
        let store = workspace_store(root);
        let session = root.join("session.json");
        let inbox = steering::session_path(&store, &session).unwrap();
        let turn = steering::begin_turn(&inbox, false, Some(("goal".into(), 7))).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let base = format!("http://{}/v1", listener.local_addr().unwrap());
        let hook = root.join("hook.json");
        let spawn = |turn: &str| {
            let mut cmd = Command::new(env!("CARGO_BIN_EXE_i"));
            support::isolate(&mut cmd, root);
            if hook.exists() {
                cmd.arg("--plugins").arg(&hook);
            }
            cmd.arg("-C")
                .arg(root)
                .arg("--session")
                .arg(&session)
                .arg("--config")
                .arg(&settings)
                .env(steering::INBOX_ENV, &inbox)
                .env(steering::TURN_ENV, turn)
                .args([
                    "--base-url",
                    &base,
                    "--model",
                    "test-model",
                    "--max-steps",
                    "3",
                    "--max-tokens",
                    "2048",
                    "--allow-all",
                    REVIEW,
                ])
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap()
        };
        if case == "paged_after_save" {
            let fail = support::python(
                r#"import json,sys
d=json.load(sys.stdin)['data']
if any('_i_fleet_collection' in m for m in d['messages']): sys.exit(1)
json.dump(d,sys.stdout)
"#,
            );
            fs::write(&hook,json!({"tools":[],"hooks":[{"events":["after_save"],"exec":["python3","-c",fail]}]}).to_string()).unwrap();
        }
        if case == "archive_failure" {
            fs::write(
                root.join("session.json.outputs"),
                b"refuse archive creation",
            )
            .unwrap();
        }
        if case == "ready_at_boundary" {
            // Hold the first save of the running receipt, not the analyst. This
            // independently exercises completion before the parent's next step.
            fs::write(
                root.join("hold.py"),
                support::python(
                    r#"import json,sys,time,pathlib
d=json.load(sys.stdin)['data']
if any(m.get('role')=='tool' and 'running' in str(m.get('content')) for m in d['messages']):
    for _ in range(1500):
        if pathlib.Path('release').exists():break
        time.sleep(.01)
    else: raise RuntimeError('missing release')
json.dump(d,sys.stdout)
"#,
                ),
            )
            .unwrap();
            fs::write(&hook,json!({"tools":[],"hooks":[{"events":["before_save"],"exec":["python3","hold.py"]}]}).to_string()).unwrap();
        }
        let mut child = spawn(&turn);
        let (first, _) = next(&listener, &mut child);
        respond(
            first,
            tool_reply(TOOL, json!({"background":true,"tasks":[FIRST]})),
        );
        let a = next(&listener, &mut child);
        if case == "ready_at_boundary" {
            assert!(!a.1["messages"].to_string().contains(PRIVATE));
            let mut answer = final_reply();
            answer["choices"][0]["message"]["content"] = json!(BACKGROUND_RESULT);
            respond(a.0, answer);
            let entry = fs::read_dir(store.join("fleets"))
                .unwrap()
                .map(|r| r.unwrap().path())
                .find(|p| p.extension().is_some_and(|ext| ext == "sqlite"))
                .unwrap();
            let name = entry.file_stem().unwrap().to_str().unwrap();
            let end = Instant::now() + Duration::from_secs(8);
            while fleet_result(root, &["status", name])["state"]["review"] != 1 {
                assert!(Instant::now() < end);
                thread::sleep(Duration::from_millis(10));
            }
            fs::write(root.join("release"), "ok").unwrap();
            let (socket, body) = next(&listener, &mut child);
            assert!(body["messages"].to_string().contains(BACKGROUND_RESULT));
            assert!(!body.to_string().contains("_i_fleet_result"));
            respond(socket, final_reply());
            let out = child.wait_with_output().unwrap();
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
            assert_eq!(
                fleet_result(root, &["status", name])["delivery"]["events"][0]["acknowledged"],
                true
            );
            use i_protocol::harness::HarnessEvent::{FleetDelivered, FleetReady, FleetStarted};
            let events = steering::timeline(&inbox)
                .unwrap()
                .into_iter()
                .filter(|event| event.fleet_id.as_deref() == Some(name))
                .map(|event| event.kind)
                .collect::<Vec<_>>();
            assert_eq!(events, [FleetStarted, FleetReady, FleetDelivered]);
            continue;
        }
        let b = next(&listener, &mut child);
        let ((parent, body), (worker, _)) = if a.1["messages"].to_string().contains(PRIVATE) {
            (a, b)
        } else {
            (b, a)
        };
        let receipt: Value = serde_json::from_str(tool_output(&body)).unwrap();
        let name = receipt["fleet"].as_str().unwrap();
        let status = || fleet_result(root, &["status", name]);
        if matches!(case, "paged_after_save" | "archive_failure") {
            release_background(Case::PagedCollect(8192), parent, &body, worker);
            let error = stopped_locally(&listener, child);
            assert_eq!(status()["delivery"]["events"][0]["acknowledged"], false);
            let saved = i_session::session_log::read(&session).unwrap();
            let rows = saved["messages"].as_array().unwrap();
            let collected = rows.iter().find(|r| r["tool_call_id"] == "call_2").unwrap();
            if case == "archive_failure" {
                assert!(error.contains("background delivery missing"), "{error}");
                assert!(collected["_i_fleet_collection"].is_null());
                assert!(
                    collected["content"]
                        .as_str()
                        .unwrap()
                        .starts_with("[Full tool output not yet saved]")
                );
                continue;
            }
            assert!(error.contains("after_save"), "{error}");
            assert_eq!(collected["_i_fleet_collection"]["fleet"], name);
            fs::remove_file(&hook).unwrap();
            let mut resumed = spawn(&turn);
            let (socket, next_request) = next(&listener, &mut resumed);
            let wire = next_request.to_string();
            assert!(!wire.contains("_i_fleet_collection"));
            assert!(!wire.contains("Host: background fleet returned"));
            assert_eq!(wire.matches("[Tool output ").count(), 1);
            assert_eq!(status()["delivery"]["events"][0]["acknowledged"], true);
            assert_eq!(status()["budget"]["settled"], 1);
            respond(socket, final_reply());
            assert!(resumed.wait_with_output().unwrap().status.success());
            continue;
        }
        // Hold the response until we have observed the in-flight request. A POST is
        // neither a delivery nor proof that the worker has settled its budget.
        let pending = status();
        assert_eq!(pending["state"]["sent"], 1, "{case}: {pending}");
        assert_eq!(pending["delivery"]["events"], json!([]));
        assert_eq!(pending["budget"]["settled"], 0);
        if case == "offline" {
            // The child POST was read but its response was lost.
            drop(worker);
        } else if case != "unconfirmed" {
            let mut answer = final_reply();
            answer["choices"][0]["message"]["content"] = json!(BACKGROUND_RESULT);
            respond(worker, answer);
        }
        let expected = match case {
            "unconfirmed" => "sent",
            "offline" => "unknown",
            _ => "review",
        };
        let deadline = Instant::now() + Duration::from_secs(15);
        let mut before = pending;
        while before["state"][expected] != 1 {
            assert!(Instant::now() < deadline, "{case}: {before}");
            thread::sleep(Duration::from_millis(30));
            before = status();
        }
        if matches!(case, "revision_live" | "second_wave") {
            if case == "revision_live" {
                assert_eq!(
                    steering::begin_turn(&inbox, true, Some(("goal".into(), 8))).unwrap(),
                    turn
                );
                respond(parent, final_reply());
            } else {
                let mut reply = tool_reply(TOOL, json!({"tasks":[SECOND]}));
                reply["choices"][0]["message"]["tool_calls"][0]["id"] = json!("second");
                respond(parent, reply);
            }
            let (socket, body) = next(&listener, &mut child);
            let messages = body["messages"].to_string();
            assert_eq!(messages.contains(BACKGROUND_RESULT), case == "second_wave");
            assert!(messages.contains(if case == "second_wave" {
                "collect the existing fleet first"
            } else {
                "superseded or revoked"
            }));
            respond(socket, final_reply());
            assert!(child.wait_with_output().unwrap().status.success());
            assert_eq!(
                status()["delivery"]["events"][0]["acknowledged"],
                case == "second_wave"
            );
            continue;
        }
        child.kill().unwrap();
        child.wait().unwrap();
        drop(parent);
        let scope = &before["delivery"]["scope"];
        assert_eq!(scope["turn_id"], turn);
        assert_eq!(scope["session_id"], steering::session_id(&session).unwrap());
        assert_eq!(scope["goal_id"], "goal");
        assert_eq!(scope["goal_revision"], 7);
        let active = steering::begin_turn(
            &inbox,
            case != "different_turn",
            Some(("goal".into(), if case == "revision" { 8 } else { 7 })),
        )
        .unwrap();
        if matches!(case, "reopen" | "offline") {
            // A narrower new-call preference must not drop outstanding holds or receipts.
            i_services::fleet::mode::Preference::Solo
                .save(&session)
                .unwrap();
        }
        if expected != "review" {
            assert!(stopped_locally(&listener, spawn(&active)).contains("unconfirmed work"));
            let state = status();
            assert_eq!(state["state"]["unknown"], 1);
            assert_eq!(state["budget"]["unconfirmed"], 1);
            assert_eq!(state["delivery"]["events"], json!([]));
            continue;
        }
        assert_eq!(before["delivery"]["events"][0]["acknowledged"], false);
        if case == "cancel" {
            fleet_result(root, &["cancel", name]);
        }
        if case == "revoke" {
            let mut denied = grants();
            denied["global"]["delegate"] = json!(false);
            fs::write(config.join("fleet.json"), denied.to_string()).unwrap();
        }
        if case == "after_save" {
            fs::write(&hook,json!({"tools":[],"hooks":[{"events":["after_save"],"exec":["python3","-c","import sys; sys.exit(1)"]}]}).to_string()).unwrap();
            let error = stopped_locally(&listener, spawn(&active));
            assert!(error.contains("after_save"), "{error}");
            let snapshot = i_session::session_log::read(&session).unwrap();
            assert!(snapshot["messages"].to_string().contains(BACKGROUND_RESULT));
            assert_eq!(status()["delivery"]["events"][0]["acknowledged"], false);
            fs::remove_file(&hook).unwrap();
        }
        for attempt in 0..2 {
            let mut resumed = spawn(&active);
            let (socket, body) = next(&listener, &mut resumed);
            assert!(body["messages"].to_string().contains(PRIVATE));
            if case == "reopen" {
                assert!(!body["tools"].to_string().contains(TOOL));
            }
            let delivered = matches!(case, "reopen" | "after_save");
            assert_eq!(
                body["messages"]
                    .to_string()
                    .matches(BACKGROUND_RESULT)
                    .count(),
                usize::from(delivered),
                "{case}: {body}"
            );
            let state = status();
            assert_eq!(state["delivery"]["events"][0]["acknowledged"], delivered);
            assert_eq!(state["budget"], before["budget"]);
            if attempt == 0 {
                // Crash after the checkpoint but before publishing a final answer.
                resumed.kill().unwrap();
                resumed.wait().unwrap();
            } else {
                respond(socket, final_reply());
                let out = resumed.wait_with_output().unwrap();
                assert!(
                    out.status.success(),
                    "{case}: {}",
                    String::from_utf8_lossy(&out.stderr)
                );
            }
        }
        assert_eq!(
            fleet_result(root, &["results", name])[0]["answer"],
            BACKGROUND_RESULT
        );
    }
}
