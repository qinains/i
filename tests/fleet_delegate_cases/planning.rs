use super::multi::Fixture;
use super::recovery::next;
use super::*;

const MIGRATE: &str = "Migrate adapters across modules";

fn review_prediction() -> Value {
    let mut reply = final_reply();
    reply["choices"][0]["message"]["content"] = json!(
        json!({
            "conclusion":"verify","evidence":["test"],"risks":["check:1"],"remaining":[]
        })
        .to_string()
    );
    reply
}

#[test]
fn background_review_is_billed_and_delivered_but_not_attributed_to_a_later_attempt() {
    let dir = tempfile::tempdir().unwrap();
    let f = Fixture::task(dir.path(), grants(), false, REVIEW);
    let mut child = f.spawn_mode(Some("fleet"));
    let (socket, _) = next(&f.listener, &mut child);
    respond(
        socket,
        tool_reply(
            TOOL,
            json!({
                "tasks":[FIRST],"context":"check 1: smoke test","review":true,"background":true
            }),
        ),
    );
    let mut requests = std::array::from_fn(|_| next(&f.listener, &mut child));
    requests.sort_by_key(|(_, body)| body["messages"].to_string().contains(PRIVATE));
    let [(worker, input), (parent, body)] = requests;
    assert!(!input["messages"].to_string().contains(PRIVATE));
    let started: Value = serde_json::from_str(tool_output(&body)).unwrap();
    let mut collect = tool_reply("fleet_collect", json!({"fleet":started["fleet"]}));
    collect["choices"][0]["message"]["tool_calls"][0]["id"] = json!("call_2");
    respond(parent, collect);
    respond(worker, review_prediction());
    let (parent, body) = next(&f.listener, &mut child);
    assert!(body["messages"].to_string().contains("check:1"));
    f.finish(child, parent);
    let data = report(dir.path());
    assert!(data["agent"].get("review_findings").is_none());
    assert_eq!(data["usage"]["resources"]["delegate"]["requests"], 1);
    assert_eq!(data["usage"]["resources"]["delegate"]["pending"], 0);
}

#[cfg(all(unix, feature = "bundled"))]
#[test]
fn steering_during_verification_retracts_review_credit_without_a_second_review() {
    use i_session::steering;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let session = root.join("session.json");
    let config = root.join(".app/config");
    fs::create_dir_all(&config).unwrap();
    let inbox = steering::session_path(&workspace_store(root), &session).unwrap();
    let turn = steering::begin_turn(&inbox, false, None).unwrap();
    fs::write(config.join("fleet.json"), grants().to_string()).unwrap();
    let mut rates = priced_config();
    rates["plugins"] = json!("steering.json");
    fs::write(config.join("rates.json"), rates.to_string()).unwrap();
    fs::write(
        config.join("steering.json"),
        json!({"tools":[],"hooks":[{
            "module":"steering","events":["before_turn","after_save"],
            "exec":[env!("CARGO_BIN_EXE_i"),"--runtime","steering","--queue",inbox]
        }]})
        .to_string(),
    )
    .unwrap();
    let verify = root.join("verify.json");
    // Wait on an explicit handshake, not a race against a fixed sleep.
    fs::write(
        &verify,
        json!({"checks":[{"kind":"command","timeout_seconds":15,
            "argv":["sh","-c","echo run >> started; while [ ! -f proceed ]; do sleep 0.02; done"]
        }]})
        .to_string(),
    )
    .unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_i"));
    support::isolate(&mut cmd, root);
    let mut child = cmd
        .arg("-C")
        .arg(root)
        .arg("--session")
        .arg(&session)
        .arg("--config")
        .arg(config.join("rates.json"))
        .arg("--verify")
        .arg(verify)
        .arg("--task-report")
        .arg(root.join("report.json"))
        .env(steering::INBOX_ENV, &inbox)
        .env(steering::TURN_ENV, turn)
        .args([
            "--base-url",
            &format!("http://{}/v1", listener.local_addr().unwrap()),
            "--model",
            "test-model",
            "--agent-mode",
            "fleet",
            "--allow-all",
            REVIEW,
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let (parent, _) = next(&listener, &mut child);
    respond(
        parent,
        tool_reply(
            TOOL,
            json!({"tasks":[FIRST],"context":"check 1: smoke test","review":true}),
        ),
    );
    let (worker, request) = next(&listener, &mut child);
    assert_eq!(request["messages"].as_array().unwrap().len(), 2);
    respond(worker, review_prediction());
    let (parent, _) = next(&listener, &mut child);
    respond(parent, final_reply());
    let deadline = Instant::now() + Duration::from_secs(10);
    while !root.join("started").exists() {
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(10));
    }
    steering::enqueue_local(&inbox, "change the scope").unwrap();
    fs::write(root.join("proceed"), "ok").unwrap();
    let (parent, request) = next(&listener, &mut child);
    assert!(request["messages"].to_string().contains("change the scope"));
    respond(parent, final_reply());
    let result = child.wait_with_output().unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let data = report(root);
    assert_eq!(data["delivery"]["status"], "verified");
    assert_eq!(data["usage"]["resources"]["delegate"]["requests"], 1);
    assert_eq!(
        data["agent"]["review_findings"],
        json!({
            "corroborated":0,"not_observed":0,"unverified":1,"duplicate":0
        })
    );
    assert_eq!(
        fs::read_to_string(root.join("started")).unwrap(),
        "run\nrun\n"
    );
}

fn request() -> Value {
    tool_reply(
        TOOL,
        json!({"related":true,"tasks":["fix A","fix B","fix C","fix D","fix E","fix F"]}),
    )
}

#[test]
fn shared_jobs_are_charged_once_and_return_to_original_positions() {
    for invalid in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let mut policy = grants();
        policy["global"]["requests"] = json!(4);
        let f = Fixture::task(root, policy, false, MIGRATE);
        let mut child = f.spawn_mode(Some("auto"));
        let (socket, _) = next(&f.listener, &mut child);
        respond(socket, request());
        let mut workers = Vec::new();
        for _ in 0..2 {
            let (socket, body) = next(&f.listener, &mut child);
            assert_eq!(body["messages"].as_array().unwrap().len(), 2, "{body}");
            let input: Value =
                serde_json::from_str(body["messages"][1]["content"].as_str().unwrap()).unwrap();
            let items = input["items"].as_array().unwrap();
            assert_eq!(items.len(), 3);
            let mut replies = Vec::new();
            for item in items {
                let task = item["task"].as_u64().unwrap();
                assert_eq!(
                    item["instruction"],
                    format!("fix {}", (b'A' + task as u8 - 1) as char)
                );
                replies.push(format!("{task}: result-{task}"));
            }
            workers.push((socket, replies));
        }
        workers.sort_by(|a, b| a.1.cmp(&b.1));
        for (socket, mut replies) in workers.into_iter().rev() {
            if invalid && replies[0].starts_with("1:") {
                replies[1] = replies[0].clone();
            }
            let mut reply = final_reply();
            reply["choices"][0]["message"]["content"] = json!(replies.join("\n"));
            respond(socket, reply);
        }
        let (socket, summary) = next(&f.listener, &mut child);
        f.finish(child, socket);
        let output = tool_output(&summary);
        let report = report(root);
        let usage = &report["usage"]["resources"];
        assert_eq!(usage["requests"], 4);
        assert_eq!(usage["delegate"]["requests"], 2);
        assert_eq!(usage["delegate"]["pending"], 0);
        assert!(
            report["agent"]["recent"]
                .as_array()
                .unwrap()
                .iter()
                .any(|r| r["decision"] == "grouped" && r["tasks"] == 6 && r["requests"] == 2)
        );
        if invalid {
            assert!(
                output.contains("Do not replay") && !output.contains("result-"),
                "{output}"
            );
            assert_eq!(report["agent"]["reason"], "parent_takeover");
        } else {
            let data: Value = serde_json::from_str(output).unwrap();
            let rows = data["results"].as_array().unwrap();
            assert_eq!(rows.len(), 2);
            let answers = rows
                .iter()
                .flat_map(|r| r["answers"].as_array().unwrap().iter())
                .cloned()
                .collect::<Vec<_>>();
            assert_eq!(
                answers,
                (1..=6)
                    .map(|id| json!({"task":id,"answer":format!("result-{id}")}))
                    .collect::<Vec<_>>()
            );
            let state = fleet_result(root, &["status", data["fleet"].as_str().unwrap()]);
            assert_eq!(state["origin"]["groups"], json!([[1, 2, 3], [4, 5, 6]]));
            assert_eq!(state["origin"]["routes"].as_array().unwrap().len(), 2);
        }
    }
}

#[test]
fn serial_auto_keeps_review_without_creating_a_speculative_graph() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let mut policy = grants();
    policy["global"]["concurrency"] = json!(1);
    let f = Fixture::task(root, policy, false, MIGRATE);
    let mut child = f.spawn_mode(Some("auto"));
    let (parent, _) = next(&f.listener, &mut child);
    respond(parent, tool_reply(TOOL, json!({"tasks":[FIRST,SECOND]})));
    let (parent, body) = next(&f.listener, &mut child);
    assert!(!workspace_store(root).join("fleets").exists());
    assert!(tool_output(&body).contains("Continue locally"));
    let schema = body["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["function"]["name"] == TOOL)
        .unwrap();
    assert_eq!(
        schema["function"]["parameters"]["required"],
        json!(["tasks", "review"])
    );
    let mut review = tool_reply(
        TOOL,
        json!({"tasks":[FIRST],"context":"smoke","review":true}),
    );
    review["choices"][0]["message"]["tool_calls"][0]["id"] = json!("call_2");
    respond(parent, review);
    let (worker, body) = next(&f.listener, &mut child);
    assert_eq!(body["messages"].as_array().unwrap().len(), 2);
    respond(worker, review_prediction());
    let (parent, body) = next(&f.listener, &mut child);
    assert!(body["messages"].to_string().contains("check:1"));
    f.finish(child, parent);
    let data = report(root);
    assert_eq!(data["agent"]["route"]["reason"], "serial_capacity");
    assert_eq!(data["usage"]["resources"]["requests"], 4);
    assert_eq!(data["usage"]["resources"]["delegate"]["requests"], 1);
    assert_eq!(data["usage"]["resources"]["delegate"]["pending"], 0);
}

#[test]
fn auto_avoids_a_third_paid_batch_for_six_short_shared_instructions() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let mut policy = grants();
    policy["global"]["concurrency"] = json!(4);
    let f = Fixture::task(root, policy, false, MIGRATE);
    let mut child = f.spawn_mode(Some("auto"));
    let (socket, _) = next(&f.listener, &mut child);
    respond(socket, request());
    let mut workers = 0;
    let (parent, summary) = loop {
        let (socket, body) = next(&f.listener, &mut child);
        if body["messages"].as_array().unwrap().len() != 2 {
            break (socket, body);
        }
        workers += 1;
        let input: Value =
            serde_json::from_str(body["messages"][1]["content"].as_str().unwrap()).unwrap();
        let answers = input["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| format!("{}: ok", item["task"]))
            .collect::<Vec<_>>();
        let mut reply = final_reply();
        reply["choices"][0]["message"]["content"] = json!(answers.join("\n"));
        respond(socket, reply);
    };
    f.finish(child, parent);
    let result: Value = serde_json::from_str(tool_output(&summary)).unwrap();
    let positions = result["results"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|row| row["answers"].as_array().unwrap())
        .map(|a| a["task"].as_u64().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(positions, [1, 2, 3, 4, 5, 6]);
    assert_eq!(workers, 2);
    let data = report(root);
    let id = data["attempt_id"].as_str().unwrap();
    assert_eq!(
        id,
        format!("{:032x}", u128::from_str_radix(id, 16).unwrap())
    );
    assert_eq!(data["usage"]["resources"]["delegate"]["requests"], 2);
    assert_eq!(data["usage"]["resources"]["delegate"]["pending"], 0);
    let groups = data["agent"]["recent"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["decision"] == "grouped")
        .unwrap();
    assert_eq!(groups["requests"], 2);
    assert_eq!(groups["tasks"], 6);
}

#[test]
fn serial_or_insufficient_slots_return_to_parent_without_creating_a_graph() {
    for (slots, requests, micros, context, reason) in [
        (1, 8, 2_000_000, 8192, "capacity"),
        (2, 3, 2_000_000, 8192, "capacity"),
        (2, 8, 5_000, 8192, "budget"),
        (2, 8, 17_000, 8192, "budget"),
        (2, 8, 2_000_000, 100, "context"),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let mut policy = grants();
        policy["global"]["concurrency"] = json!(slots);
        policy["global"]["requests"] = json!(requests);
        policy["global"]["micros"] = json!(micros);
        policy["context_tokens"] = json!(context);
        let f = Fixture::task(dir.path(), policy, false, MIGRATE);
        let mut child = f.spawn_mode(None);
        let (socket, _) = next(&f.listener, &mut child);
        respond(socket, request());
        let (socket, summary) = next(&f.listener, &mut child);
        f.finish(child, socket);
        assert!(
            tool_output(&summary).contains("Continue locally"),
            "{reason}: {}",
            tool_output(&summary)
        );
        assert!(!summary["tools"].to_string().contains(TOOL));
        let report = report(dir.path());
        assert_eq!(report["agent"]["reason"], "cost_tradeoff");
        assert_eq!(report["agent"]["recent"][0]["reason"], reason);
        assert_eq!(report["usage"]["resources"]["delegate"]["requests"], 0);
        assert!(!workspace_store(dir.path()).join("fleets").exists());
    }
}
