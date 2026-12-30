use super::*;
use std::io::{BufRead, BufReader};
use std::net::TcpStream;

mod autonomy;
mod evidence;
mod inquiry;
mod modes;
mod multi;
mod planning;
mod recovery;

const TOOL: &str = "fleet_delegate";
const PRIVATE: &str = "parent-only-7dc31";
const REVIEW: &str = "Independently review correctness and recovery. Ref: parent-only-7dc31";
const EXCERPT: &str = "shared-excerpt-e24";
const FIRST: &str = "instruction A";
const SECOND: &str = "instruction B";
const EARLY: &str = "premature-final-578";
const BACKGROUND_RESULT: &str = "background-answer-c42";

#[derive(Clone, Copy, PartialEq, Debug)]
enum Case {
    Chat,
    Rendered,
    Goal,
    Disabled,
    Private,
    Unpriced,
    Restricted,
    Denied,
    Limited,
    Revoked,
    UnsafeReply,
    Duplicate,
    Partial,
    MidRevocation,
    Collect,
    PagedCollect(usize),
    EarlyFinish,
    WrongFleet,
    EarlyGoal,
    BundledGoal,
    StepLimit,
    RateLimited,
    Recall,
    NoParentSlot,
    NoSynthesisBudget,
    MultiChoice,
    BestOf,
    Ephemeral,
    InvalidChild,
    CollectAndDispatch,
}

fn request(socket: &TcpStream) -> Value {
    socket.set_nonblocking(false).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    socket
        .set_write_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut reader = BufReader::new(socket);
    let mut headers = reader
        .by_ref()
        .lines()
        .map(Result::unwrap)
        .take_while(|line| !line.is_empty());
    assert_eq!(
        headers.next().unwrap(),
        "POST /v1/chat/completions HTTP/1.1"
    );
    let mut length = None;
    for line in headers {
        let (key, value) = line.split_once(':').unwrap();
        if key.eq_ignore_ascii_case("content-length") {
            length = Some(value.trim().parse::<usize>().unwrap());
        }
    }
    let mut bytes = vec![0; length.unwrap()];
    reader.read_exact(&mut bytes).unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

fn respond(mut socket: TcpStream, mut reply: Value) {
    reply["usage"] = json!({"prompt_tokens":120,"prompt_tokens_details":{"cached_tokens":90},"completion_tokens":12});
    let body = reply.to_string();
    write!(socket, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
}

fn grants() -> Value {
    json!({"global":{"collaboration":true,"delegate":true,"requests":8,"micros":2000000,
        "concurrency":2},"models":{},"min_quality":0,"min_reliability":0,"context_tokens":8192})
}

fn priced_config() -> Value {
    json!({"resources":{"rates":{"test-model":{"input":2.0,"cached":0.1,"output":10.0}}}})
}

// Do not answer either request until both are on the wire. The delegate can
// arrive before or after its parent's next request.
fn release_background(case: Case, parent: TcpStream, body: &Value, worker: TcpStream) {
    let reply = if matches!(
        case,
        Case::Collect
            | Case::PagedCollect(_)
            | Case::WrongFleet
            | Case::EarlyGoal
            | Case::BundledGoal
            | Case::CollectAndDispatch
    ) {
        let started: Value = serde_json::from_str(tool_output(body)).unwrap();
        let mut call = match case {
            Case::WrongFleet => tool_reply("fleet_collect", json!({"fleet":"other"})),
            Case::EarlyGoal => tool_reply("update_goal", json!({"status":"complete"})),
            _ => tool_reply("fleet_collect", json!({"fleet":started["fleet"]})),
        };
        call["choices"][0]["message"]["tool_calls"][0]["id"] = json!("call_2");
        if matches!(case, Case::BundledGoal | Case::CollectAndDispatch) {
            let mut goal = if case == Case::BundledGoal {
                tool_reply("update_goal", json!({"status":"complete"}))
            } else {
                tool_reply(TOOL, json!({"background":true,"tasks":[SECOND]}))
            };
            let mut update = goal["choices"][0]["message"]["tool_calls"][0].take();
            update["id"] = json!("call_3");
            call["choices"][0]["message"]["tool_calls"]
                .as_array_mut()
                .unwrap()
                .push(update);
        }
        call
    } else {
        let mut early = final_reply();
        early["choices"][0]["message"]["content"] = json!(EARLY);
        early
    };
    if case == Case::RateLimited {
        let mut parent = parent;
        write!(parent, "HTTP/1.1 429 Too Many Requests\r\nRetry-After: 1\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}").unwrap();
    } else {
        respond(parent, reply);
    }
    thread::sleep(Duration::from_millis(40));
    let mut answer = final_reply();
    answer["choices"][0]["message"]["content"] = json!(BACKGROUND_RESULT);
    if let Case::PagedCollect(len) = case {
        answer["choices"][0]["message"]["content"] = json!("x".repeat(len));
    }
    if case == Case::InvalidChild {
        respond(worker, tool_reply("read", json!({})));
    } else {
        respond(worker, answer);
    }
}

fn fixture(root: &Path, case: Case) -> Vec<Value> {
    let background = matches!(
        case,
        Case::Collect
            | Case::PagedCollect(_)
            | Case::EarlyFinish
            | Case::WrongFleet
            | Case::EarlyGoal
            | Case::Recall
            | Case::BundledGoal
            | Case::StepLimit
            | Case::RateLimited
            | Case::Ephemeral
            | Case::InvalidChild
            | Case::CollectAndDispatch
    );
    let dir = root.join(".app/config");
    fs::create_dir_all(&dir).unwrap();
    let mut policy = grants();
    let mut config = priced_config();
    match case {
        Case::Disabled => {
            policy["global"].as_object_mut().unwrap().remove("delegate");
        }
        Case::Limited => policy["global"]["requests"] = json!(2),
        Case::Collect | Case::EarlyFinish => policy["global"]["requests"] = json!(4),
        Case::MidRevocation => policy["global"]["concurrency"] = json!(1),
        Case::NoParentSlot => policy["global"]["concurrency"] = json!(1),
        Case::NoSynthesisBudget => policy["global"]["requests"] = json!(3),
        Case::MultiChoice => config["extra_body"] = json!({"n": 4}),
        Case::BestOf => config["extra_body"] = json!({"best_of": 3}),
        Case::Denied => config["tool_policy"] = json!({"deny":[{"tool":TOOL}]}),
        Case::Unpriced => config = json!({}),
        _ => {}
    }
    let grants = dir.join("fleet.json");
    let settings = dir.join("rates.json");
    fs::write(&grants, policy.to_string()).unwrap();
    fs::write(&settings, config.to_string()).unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let base = format!("http://{}/v1", listener.local_addr().unwrap());
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_i"));
    support::isolate(&mut cmd, root);
    if case == Case::Rendered {
        let manifest = root.join("hooks.json");
        let render = support::python(
            "import json,sys\nd=json.load(sys.stdin)['data']\nd['output']='rendered'\njson.dump(d,sys.stdout)",
        );
        fs::write(
            &manifest,
            json!({"tools":[],"hooks":[{"events":["after_tool"],
            "exec":["python3","-c",render]}]})
            .to_string(),
        )
        .unwrap();
        cmd.arg("--plugins").arg(manifest);
    }
    if matches!(
        case,
        Case::Goal | Case::UnsafeReply | Case::EarlyGoal | Case::BundledGoal | Case::RateLimited
    ) {
        cmd.env("I_APPROVAL_TOKEN", "fixture")
            .env(i_protocol::goal_input::GOAL_ENV, "1");
    }
    if case == Case::Restricted {
        cmd.args(["--fleet-task", r#"{"delegate":false}"#]);
    }
    if case == Case::Private {
        cmd.arg("--private-turn");
    }
    if background {
        cmd.args(["--max-tokens", "2048"]);
    }
    if case == Case::Chat {
        let sessions = workspace_store(root).join("sessions");
        fs::create_dir_all(&sessions).unwrap();
        cmd.arg("--session").arg(sessions.join("demo.json"));
    } else if case == Case::Ephemeral {
        cmd.env("I_CONSOLE_NET", "1");
    } else {
        cmd.arg("--session").arg(root.join("session.json"));
    }
    let mut child = cmd
        .arg("-C")
        .arg(root)
        .arg("--config")
        .arg(settings)
        .arg("--task-report")
        .arg(root.join("report.json"))
        .args([
            "--base-url",
            &base,
            "--model",
            "test-model",
            "--allow-all",
            "--max-steps",
            if case == Case::Duplicate || (background && case != Case::StepLimit) {
                "3"
            } else {
                "2"
            },
            REVIEW,
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut requests = Vec::new();
    let mut held = None;
    let deadline = Instant::now() + Duration::from_secs(30);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() >= deadline {
            let _ = child.kill();
            let out = child.wait_with_output().unwrap();
            panic!(
                "{case:?}: timeout ({} requests, pending child: {}): {}",
                requests.len(),
                held.is_some(),
                String::from_utf8_lossy(&out.stderr)
            );
        }
        let socket = match listener.accept() {
            Ok((socket, _)) => socket,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(5));
                continue;
            }
            Err(e) => panic!("{e}"),
        };
        let body = request(&socket);
        let messages = body["messages"].to_string();
        if requests.is_empty() {
            if case == Case::Revoked {
                policy["global"]["delegate"] = json!(false);
                fs::write(&grants, policy.to_string()).unwrap();
            }
            let async_request =
                background || matches!(case, Case::NoParentSlot | Case::NoSynthesisBudget);
            let tasks = if matches!(case, Case::UnsafeReply | Case::MultiChoice | Case::BestOf)
                || async_request
            {
                vec![FIRST]
            } else {
                vec![FIRST, SECOND]
            };
            let mut args = json!({"context":EXCERPT,"tasks":tasks});
            if async_request {
                args["background"] = json!(true);
            }
            respond(socket, tool_reply(TOOL, args));
        } else if background && requests.len() < 3 {
            if let Some((peer, other)) = held.take() {
                if case == Case::Recall {
                    policy["global"]["delegate"] = json!(false);
                    fs::write(&grants, policy.to_string()).unwrap();
                }
                if messages.contains(PRIVATE) {
                    release_background(case, socket, &body, peer);
                } else {
                    release_background(case, peer, &other, socket);
                }
            } else {
                held = Some((socket, body.clone()));
            }
        } else if case == Case::Duplicate && messages.contains(PRIVATE) && requests.len() == 3 {
            let mut again = tool_reply(TOOL, json!({"tasks":[FIRST,SECOND],"context":EXCERPT}));
            again["choices"][0]["message"]["tool_calls"][0]["id"] = json!("call_2");
            respond(socket, again);
        } else if messages.contains(PRIVATE) || matches!(case, Case::MultiChoice | Case::BestOf) {
            respond(socket, final_reply());
        } else if case == Case::MidRevocation {
            policy["global"]["delegate"] = json!(false);
            fs::write(&grants, policy.to_string()).unwrap();
            respond(socket, final_reply());
        } else if case == Case::UnsafeReply {
            respond(
                socket,
                tool_reply("shell", json!({"command":"echo unsafe > child-executed"})),
            );
        } else {
            // Neither child can finish before the other request is on the wire.
            let mut answer = final_reply();
            let first = messages.contains(FIRST);
            answer["choices"][0]["message"]["content"] =
                json!(if first { "answer A" } else { "answer B" });
            if let Some((peer, other)) = held.take() {
                let (a, b) = if first {
                    ((socket, answer), (peer, other))
                } else {
                    ((peer, other), (socket, answer))
                };
                respond(
                    b.0,
                    if case == Case::Partial {
                        tool_reply("read", json!({}))
                    } else {
                        b.1
                    },
                );
                thread::sleep(Duration::from_millis(25));
                respond(a.0, a.1);
            } else {
                held = Some((socket, answer));
            }
        }
        requests.push(body);
    }
    let out = child.wait_with_output().unwrap();
    if matches!(case, Case::StepLimit | Case::RateLimited) {
        assert!(!out.status.success(), "{case:?}: unexpected success");
        assert!(!String::from_utf8_lossy(&out.stdout).contains(EARLY));
        return requests;
    }
    assert!(
        out.status.success(),
        "{case:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(held.is_none(), "{case:?}: incomplete pair");
    if background {
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            stdout.contains("All done.") && !stdout.contains(EARLY),
            "{case:?}: {stdout}"
        );
    }
    requests
}

#[test]
fn repeated_batch_does_not_spend_twice_and_partial_results_are_preserved() {
    for (case, expected, states) in [
        (Case::Duplicate, 5, json!({"review":2})),
        (Case::Partial, 4, json!({"review":1,"unknown":1})),
        (Case::MidRevocation, 3, json!({"review":1,"cancelled":1})),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let requests = fixture(root, case);
        assert_eq!(requests.len(), expected, "{case:?}");
        assert_eq!(
            report(root)["usage"]["resources"]["priced_responses"],
            expected
        );
        let files = fs::read_dir(workspace_store(root).join("fleets"))
            .unwrap()
            .map(|r| r.unwrap().path())
            .filter(|p| p.extension().is_some_and(|e| e == "sqlite"))
            .collect::<Vec<_>>();
        assert_eq!(files.len(), 1);
        let name = files[0].file_stem().unwrap().to_str().unwrap();
        let state = fleet_result(root, &["status", name]);
        assert_eq!(state["state"], states, "{case:?}");
        if case != Case::Duplicate {
            let response = tool_output(requests.last().unwrap());
            assert!(response.contains(name) && !response.contains("answer A"));
        }
    }
}

fn report(root: &Path) -> Value {
    serde_json::from_slice(&fs::read(root.join("report.json")).unwrap()).unwrap()
}

fn fleet(root: &Path, args: &[&str]) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_i"));
    support::isolate(&mut cmd, root);
    cmd.current_dir(root)
        .arg("--fleet")
        .args(args)
        .output()
        .unwrap()
}

fn fleet_result(root: &Path, args: &[&str]) -> Value {
    let output = fleet(root, args);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

fn check_usage(root: &Path) {
    let usage = &report(root)["usage"];
    let resources = &usage["resources"];
    assert_eq!(resources["requests"], 4);
    assert_eq!(resources["delegate"]["requests"], 2);
    assert_eq!(resources["delegate"]["pending"], 0);
    assert_eq!(resources["priced_responses"], 4);
    assert_eq!(usage["cached_input"]["tokens"], 360);
    assert!((resources["estimated_usd"].as_f64().unwrap() - 4.0 * 0.000189).abs() < 1e-12);
}

fn tool_output(body: &Value) -> &str {
    body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["role"] == "tool" && m["tool_call_id"] == "call_1")
        .unwrap()["content"]
        .as_str()
        .unwrap()
}

fn tool_records(session: &Path) -> Vec<Value> {
    let snapshot: Value = serde_json::from_slice(&fs::read(session).unwrap()).unwrap();
    let generation = snapshot["log_generation"].as_str().unwrap();
    let name = session.file_name().unwrap().to_str().unwrap();
    let journal =
        fs::read_to_string(session.with_file_name(format!("{name}.journal-{generation}"))).unwrap();
    journal
        .lines()
        .map(|line| serde_json::from_str::<Value>(line.split_once(' ').unwrap().1).unwrap())
        .map(|mut row| row["change"].take())
        .filter(|change| change["op"] == "tool")
        .collect()
}

#[test]
fn rendered_fleet_keeps_the_placeholder_without_saving_unfiltered_text() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let requests = fixture(root, Case::Rendered);
    assert_eq!(tool_output(&requests[3]), "rendered");
    check_usage(root);
    let rows = tool_records(&root.join("session.json"));
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[1]["result"]["_i_output_pending"], true);
    assert_eq!(rows[2]["result"]["output"], "rendered");
    assert!(!Value::Array(rows).to_string().contains("answer A"));
}

#[test]
fn parent_collects_parallel_isolated_replies_and_accounts_for_all_requests() {
    for case in [Case::Chat, Case::Goal] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let requests = fixture(root, case);
        assert_eq!(requests.len(), 4, "{case:?}: {requests:#?}");
        let tools = &requests[0]["tools"];
        assert!(tools.to_string().contains(TOOL));
        assert_eq!(
            tools.to_string().contains("update_goal"),
            case == Case::Goal
        );
        for child in &requests[1..3] {
            assert_eq!(child["model"], "test-model");
            assert!(child.get("tools").is_none_or(|t| t == &json!([])));
            let raw = child.to_string();
            assert!(raw.contains(EXCERPT));
            assert_ne!(raw.contains(FIRST), raw.contains(SECOND));
            assert!(
                !raw.contains(PRIVATE) && !raw.contains("call_1") && !raw.contains("update_goal")
            );
        }
        let text = tool_output(&requests[3]);
        let result: Value = serde_json::from_str(text).unwrap();
        assert!(!text.contains("ticket") && !text.contains("fence"));
        assert_eq!(result["results"].as_array().unwrap().len(), 2);
        for (i, expected) in ["answer A", "answer B"].into_iter().enumerate() {
            let row = &result["results"][i];
            assert_eq!(row["id"], i + 1);
            assert_eq!(row["epoch"], 1);
            assert_eq!(row["answer"], expected);
            assert_eq!(row["state"], "review");
        }
        let name = result["fleet"].as_str().unwrap();
        let state = fleet_result(root, &["status", name]);
        assert_eq!(state["state"], json!({"review":2}));
        assert_eq!(state["complete"], false);
        assert_eq!(
            state["budget"],
            json!({"settled":2,"reserved":0,"unconfirmed":0,"available":0})
        );
        check_usage(root);
        if case == Case::Chat {
            assert_eq!(state["origin"]["parent"], "demo");
            let sessions = workspace_store(root).join("sessions");
            let rows = tool_records(&sessions.join("demo.json"));
            assert_eq!(rows[0]["status"], "executing");
            assert_eq!(rows.len(), 2, "unexpected intermediate receipt: {rows:?}");
            assert_eq!(rows[1]["id"], rows[0]["id"]);
            assert_eq!(rows[1]["status"], "finished");
            assert_eq!(rows[1]["result"]["output"], text);
            assert_eq!(rows[1]["result"]["_i_harness_outcome"], "tool_finished");
            assert_eq!(rows[1]["result"]["_i_goal_receipt"], "done");
            let pull = fleet(root, &["pull", name, "other"]);
            assert!(!pull.status.success());
            assert!(String::from_utf8_lossy(&pull.stderr).contains("cannot be dispatched"));
            let child = fleet_result(root, &["fork", name, "1", "1"]);
            let id = child["session"].as_str().unwrap();
            assert_eq!(child["resume"], format!("/resume {id}"));
            let file = workspace_store(root)
                .join("sessions")
                .join(format!("{id}.json"));
            let snapshot = i_session::session_log::read(&file).unwrap();
            assert_eq!(snapshot["fork_origin"]["parent"], "demo");
            assert_eq!(snapshot["fork_origin"]["fleet"], name);
            let messages = snapshot["messages"].to_string();
            assert!(
                messages.contains("answer A")
                    && !messages.contains("answer B")
                    && !messages.contains(PRIVATE)
            );
            assert_eq!(fleet_result(root, &["status", name]), state);
        }
    }
}

#[test]
fn background_reply_during_retry_after_prevents_replaying_stale_parent_input() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let requests = fixture(root, Case::RateLimited);
    assert_eq!(requests.len(), 3);
    let saved = i_session::session_log::read(&root.join("session.json")).unwrap();
    let rows = saved["messages"].as_array().unwrap();
    let deliveries: Vec<_> = rows
        .iter()
        .filter(|r| r["_i_fleet_result"].is_string())
        .collect();
    assert_eq!(deliveries.len(), 1, "{rows:?}");
    assert!(
        deliveries[0]["content"]
            .as_str()
            .unwrap()
            .contains(BACKGROUND_RESULT)
    );
    let usage = &report(root)["usage"]["resources"];
    assert_eq!(usage["delegate"]["pending"], 0);
    assert_eq!(usage["priced_responses"], 2);
    assert_eq!(usage["unpriced_requests"], 1);
}

#[test]
fn step_limit_settles_background_work_without_publishing_a_stale_answer() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let requests = fixture(root, Case::StepLimit);
    assert_eq!(requests.len(), 3);
    let parent = requests[1..]
        .iter()
        .find(|r| r["messages"].to_string().contains(PRIVATE))
        .unwrap();
    let receipt: Value = serde_json::from_str(tool_output(parent)).unwrap();
    let state = fleet_result(root, &["status", receipt["fleet"].as_str().unwrap()]);
    assert_eq!(state["state"], json!({"review":1}));
    assert_eq!(state["budget"]["unconfirmed"], 0);
    let usage = &report(root)["usage"]["resources"];
    assert_eq!(usage["delegate"]["pending"], 0);
    assert_eq!(usage["priced_responses"], 3);
}

#[test]
fn background_without_checkpoint_or_valid_result_does_not_acknowledge() {
    for case in [
        Case::Ephemeral,
        Case::InvalidChild,
        Case::CollectAndDispatch,
    ] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let requests = fixture(root, case);
        assert_eq!(requests.len(), 4);
        let parent = requests[1..3]
            .iter()
            .find(|r| r["messages"].to_string().contains(PRIVATE))
            .unwrap();
        let receipt: Value = serde_json::from_str(tool_output(parent)).unwrap();
        let state = fleet_result(root, &["status", receipt["fleet"].as_str().unwrap()]);
        let history = requests[3]["messages"].to_string();
        assert_eq!(
            history.contains(BACKGROUND_RESULT),
            case != Case::InvalidChild
        );
        let events = &state["delivery"]["events"];
        match case {
            Case::Ephemeral => {
                assert_eq!(events[0]["acknowledged"], false);
                assert!(!root.join("session.json").exists());
            }
            Case::InvalidChild => {
                assert_eq!(events, &json!([]));
                assert_eq!(state["failures"], json!({"model":1}));
                assert_eq!(state["budget"]["unconfirmed"], 1);
            }
            _ => {
                assert!(history.contains("collect the existing fleet first"));
                assert_eq!(events[0]["acknowledged"], true);
                assert_eq!(
                    report(root)["usage"]["resources"]["delegate"]["requests"],
                    1
                );
            }
        }
    }
}

#[test]
fn paged_collect_confirms_the_archived_advice_without_a_second_delivery() {
    let envelope = json!({"fleet":"a".repeat(37),"results":[{"id":1,"state":"review",
        "epoch":1,"answer":""}]})
    .to_string()
    .len();
    for len in [4095 - envelope, 4096 - envelope, 4097 - envelope, 8192] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let requests = fixture(root, Case::PagedCollect(len));
        assert_eq!(requests.len(), 4);
        assert!(!requests[3].to_string().contains("_i_fleet_collection"));
        let session = root.join("session.json");
        let saved = i_session::session_log::read(&session).unwrap();
        let results = saved["messages"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|row| row["tool_call_id"] == "call_2")
            .collect::<Vec<_>>();
        assert_eq!(results.len(), 1);
        let result = results[0];
        let receipt = &result["_i_fleet_collection"];
        let started: Value = serde_json::from_str(tool_output(&requests[3])).unwrap();
        let name = started["fleet"].as_str().unwrap();
        let full = if len + envelope > 4096 {
            assert_eq!(receipt["fleet"], name);
            assert_eq!(receipt["call_id"], "call_2");
            let id = receipt["output_id"].as_str().unwrap();
            assert!(
                result["content"]
                    .as_str()
                    .unwrap()
                    .starts_with(&format!("[Tool output {id}:"))
            );
            i_session::output_archive::complete(&session, id, len + envelope)
                .unwrap()
                .unwrap()
        } else {
            assert!(receipt.is_null());
            result["content"].as_str().unwrap().to_owned()
        };
        assert_eq!(full.len(), len + envelope);
        assert_eq!(
            serde_json::from_str::<Value>(&full).unwrap()["results"][0]["answer"],
            "x".repeat(len)
        );
        let state = fleet_result(root, &["status", name]);
        assert_eq!(state["delivery"]["events"][0]["acknowledged"], true);
        assert_eq!(state["budget"]["settled"], 1);
        assert_eq!(
            report(root)["usage"]["resources"]["delegate"]["requests"],
            1
        );
    }
}

#[test]
fn background_dispatch_allows_the_parent_to_collect_before_publishing() {
    for case in [
        Case::Collect,
        Case::EarlyFinish,
        Case::WrongFleet,
        Case::EarlyGoal,
        Case::BundledGoal,
        Case::Recall,
    ] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let requests = fixture(root, case);
        assert_eq!(requests.len(), 4, "{case:?}");
        let pair = &requests[1..3];
        let is_parent = |request: &Value| request["messages"].to_string().contains(PRIVATE);
        assert_ne!(is_parent(&pair[0]), is_parent(&pair[1]));
        let (parent, worker) = if is_parent(&pair[0]) {
            (&pair[0], &pair[1])
        } else {
            (&pair[1], &pair[0])
        };
        assert!(worker["messages"].to_string().contains(FIRST));
        assert!(parent["tools"].to_string().contains("fleet_collect"));
        let started: Value = serde_json::from_str(tool_output(parent)).unwrap();
        assert_eq!(started["status"], "running");
        assert!(!parent.to_string().contains(BACKGROUND_RESULT));
        let name = started["fleet"].as_str().unwrap();
        let messages = requests[3]["messages"].as_array().unwrap();
        if case == Case::Recall {
            assert!(!requests[3].to_string().contains(BACKGROUND_RESULT));
            assert!(requests[3].to_string().contains("revoked"));
            assert_eq!(report(root)["usage"]["resources"]["priced_responses"], 4);
            continue;
        }
        if matches!(case, Case::WrongFleet | Case::EarlyGoal) {
            let reply = messages
                .iter()
                .find(|row| row["tool_call_id"] == "call_2")
                .unwrap();
            let text = reply["content"].as_str().unwrap();
            assert!(
                text.contains(if case == Case::EarlyGoal {
                    "SKIPPED"
                } else {
                    "no matching background fleet"
                }),
                "{text}"
            );
        }
        let collected = messages
            .iter()
            .find(|row| {
                row["content"]
                    .as_str()
                    .is_some_and(|s| s.contains(BACKGROUND_RESULT))
            })
            .unwrap();
        if matches!(case, Case::Collect | Case::BundledGoal) {
            if case == Case::BundledGoal {
                let goal = messages
                    .iter()
                    .find(|m| m["tool_call_id"] == "call_3")
                    .unwrap();
                assert!(
                    goal["content"].as_str().unwrap().contains("SKIPPED"),
                    "{goal}"
                );
            }
            assert_eq!(collected["role"], "tool");
            assert_eq!(collected["tool_call_id"], "call_2");
            let result: Value =
                serde_json::from_str(collected["content"].as_str().unwrap()).unwrap();
            assert_eq!(result["fleet"], name);
            assert_eq!(result["results"][0]["id"], 1);
            assert_eq!(result["results"][0]["state"], "review");
            assert_eq!(result["results"][0]["answer"], BACKGROUND_RESULT);
        } else {
            assert_ne!(collected["role"], "tool");
            assert!(collected["content"].as_str().unwrap().contains(name));
            let saved = i_session::session_log::read(&root.join("session.json")).unwrap();
            assert!(!saved["messages"].to_string().contains(EARLY));
            let row = saved["messages"]
                .as_array()
                .unwrap()
                .iter()
                .find(|r| r["_i_fleet_result"] == name)
                .unwrap();
            assert_eq!(row["_i_verification"], true);
            assert!(
                row["_i_verification_status"].is_null(),
                "must not reset prior Goal evidence"
            );
        }
        let state = fleet_result(root, &["status", name]);
        assert_eq!(state["state"], json!({"review":1}));
        assert_eq!(state["delivery"]["events"][0]["acknowledged"], true);
        assert_eq!(state["budget"]["unconfirmed"], 0);
        let usage = &report(root)["usage"]["resources"];
        assert_eq!(usage["requests"], 4);
        assert_eq!(usage["delegate"]["requests"], 1);
        assert_eq!(usage["delegate"]["pending"], 0);
        assert_eq!(usage["priced_responses"], 4);
        assert!((usage["estimated_usd"].as_f64().unwrap() - 4.0 * 0.000189).abs() < 1e-12);
    }
}

#[test]
fn connection_worker_receives_serial_compact_tool_free_delegates() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let app = root.join(".app/config");
    fs::create_dir_all(&app).unwrap();
    fs::write(app.join("fleet.json"), grants().to_string()).unwrap();
    let worker = support::python(
        r#"import json,sys
p=json.load(sys.stdin); d=p['data']
assert p['event']=='provider_complete' and d['model']=='test-model'
last=d['history'][-1]
message={'role':'assistant','content':''}
if d['compact']:
    assert d['tools']==[] and d['plugin_tools']==[] and d['reuse_input_prefix'] is False
    assert d['max_tokens']==1024 and 'parent-only' not in str(d['history'])
    task=json.loads(last['content'])
    assert task['context']=='excerpt'
    message['content']='reply '+task['task']
elif not any(row.get('role')=='tool' for row in d['history']):
    args={'context':'excerpt','tasks':['one','two']}
    message['tool_calls']=[{'type':'function','id':'call_1','function':{'name':'fleet_delegate','arguments':json.dumps(args)}}]
else:
    assert any(row.get('tool_call_id')=='call_1' and 'reply two' in row['content'] for row in d['history'])
    message['content']='done'
choice={'message':message,'finish_reason':'tool_calls' if 'tool_calls' in message else 'stop'}
usage={'prompt_tokens':120,'prompt_tokens_details':{'cached_tokens':90},'completion_tokens':12}
json.dump({'version':1,'response':{'choices':[choice],'usage':usage}},sys.stdout)
"#,
    );
    let mut config = priced_config();
    config["provider"] = json!({"completion":"plugin","cwd":root,"exec":["python3","-c",worker]});
    let path = app.join("worker.json");
    fs::write(&path, config.to_string()).unwrap();
    let session = root.join("session.json");
    let output = run(
        root,
        "http://127.0.0.1:1/v1",
        &[
            "--config",
            path.to_str().unwrap(),
            "--allow-all",
            "--session",
            session.to_str().unwrap(),
            "--task-report",
            root.join("report.json").to_str().unwrap(),
            REVIEW,
        ],
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let checkpoint = i_session::session_log::read(&session).unwrap();
    let result: Value = serde_json::from_str(tool_output(&checkpoint)).unwrap();
    assert_eq!(result["results"][0]["answer"], "reply one");
    assert_eq!(result["results"][1]["answer"], "reply two");
    let state = fleet_result(root, &["status", result["fleet"].as_str().unwrap()]);
    assert_eq!(state["limit"], 1);
    assert_eq!(state["peak_leases"], 1);
    check_usage(root);
}

#[test]
fn refusal_or_revocation_never_contacts_a_child() {
    for case in [
        Case::Disabled,
        Case::Private,
        Case::Unpriced,
        Case::Restricted,
        Case::Denied,
        Case::Limited,
        Case::Revoked,
        Case::NoParentSlot,
        Case::NoSynthesisBudget,
        Case::MultiChoice,
        Case::BestOf,
    ] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let requests = fixture(root, case);
        assert_eq!(requests.len(), 2, "{case:?}");
        if matches!(
            case,
            Case::Disabled
                | Case::Restricted
                | Case::Private
                | Case::Unpriced
                | Case::MultiChoice
                | Case::BestOf
        ) {
            assert!(!requests[0]["tools"].to_string().contains(TOOL));
            assert!(!requests[0]["messages"].to_string().contains(TOOL));
        }
        assert!(!tool_output(&requests[1]).contains("answer A"));
        assert_eq!(report(root)["usage"]["resources"]["requests"], 2);
        let store = workspace_store(root);
        assert!(
            !store.join("fleets").exists()
                || fs::read_dir(store.join("fleets")).unwrap().next().is_none(),
            "{case:?}"
        );
    }
}

#[test]
fn child_tool_calls_are_not_executed_replayed_or_accepted() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let requests = fixture(root, Case::UnsafeReply);
    assert_eq!(requests.len(), 3);
    assert!(!root.join("child-executed").exists());
    assert!(!tool_output(&requests[2]).contains("echo unsafe"));
    let session = i_session::session_log::read(&root.join("session.json")).unwrap();
    let messages = session["messages"].as_array().unwrap();
    let tool = messages.iter().find(|m| m["role"] == "tool").unwrap();
    assert_eq!(tool["_i_goal_receipt"], "failed");
    assert!(!requests[2].to_string().contains("_i_goal_receipt"));
    let store = workspace_store(root);
    let graphs: Vec<_> = fs::read_dir(store.join("fleets"))
        .unwrap()
        .filter_map(|f| {
            let p = f.unwrap().path();
            (p.extension()? == "sqlite")
                .then(|| p.file_stem().unwrap().to_string_lossy().to_string())
        })
        .collect();
    assert_eq!(graphs.len(), 1);
    let state = fleet_result(root, &["status", &graphs[0]]);
    assert_eq!(state["failures"], json!({"model":1}));
    assert_eq!(state["budget"]["unconfirmed"], 1);
    assert_eq!(state["complete"], false);
    assert_eq!(report(root)["usage"]["resources"]["priced_responses"], 3);
}
