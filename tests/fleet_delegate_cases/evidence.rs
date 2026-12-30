use super::multi::Fixture;
use super::recovery::next;
use super::*;

const FILE: &str = "rule.rs";
const SOURCE: &str = "parent-confidential\nshare-only-this\nnot-selected\n";

fn read(socket: TcpStream, first: usize, last: usize) {
    respond(
        socket,
        tool_reply(
            "read",
            json!({"files":[{"path":FILE,"start_line":first,"end_line":last}]}),
        ),
    );
}

fn delegate(socket: TcpStream, id: &str, tasks: &[&str], line: usize) {
    let mut reply = tool_reply(
        TOOL,
        json!({
            "context":EXCERPT,"tasks":tasks,
            "evidence":[{"path":FILE,"start_line":line,"end_line":line}]
        }),
    );
    reply["choices"][0]["message"]["tool_calls"][0]["id"] = json!(id);
    respond(socket, reply);
}

#[test]
fn scoped_evidence_groups_related_ranges_without_broadcasting_siblings() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::write(
        root.join(FILE),
        "shared-rule\norders-only\nsecond-order-line\naccounts-only\n",
    )
    .unwrap();
    let f = Fixture::task(root, grants(), false, REVIEW);
    let mut child = f.spawn_mode(Some("fleet"));
    let (socket, _) = next(&f.listener, &mut child);
    read(socket, 1, 4);
    let (socket, _) = next(&f.listener, &mut child);
    let mut call = tool_reply(
        TOOL,
        json!({"tasks":[FIRST, SECOND], "context":EXCERPT, "evidence":[
            {"path":FILE,"start_line":1,"end_line":1},
            {"path":FILE,"start_line":2,"end_line":2,"task":1},
            {"path":FILE,"start_line":3,"end_line":3,"task":1},
            {"path":FILE,"start_line":4,"end_line":4,"task":2}
        ]}),
    );
    call["choices"][0]["message"]["tool_calls"][0]["id"] = json!("group");
    respond(socket, call);
    let mut inputs = Vec::new();
    for _ in 0..2 {
        let (socket, body) = next(&f.listener, &mut child);
        assert_eq!(body["messages"].as_array().unwrap().len(), 2, "{body}");
        inputs.push(body["messages"][1]["content"].as_str().unwrap().to_owned());
        respond(socket, final_reply());
    }
    let (socket, _) = next(&f.listener, &mut child);
    f.finish(child, socket);
    for task in [FIRST, SECOND] {
        let input = inputs.iter().find(|i| i.contains(task)).unwrap();
        assert!(input.contains("shared-rule") && input.contains(EXCERPT));
        assert_eq!(input.contains("orders-only"), task == FIRST);
        assert_eq!(input.contains("second-order-line"), task == FIRST);
        assert_eq!(input.contains("accounts-only"), task == SECOND);
    }
    let usage = &report(root)["usage"]["resources"];
    assert_eq!(usage["requests"], 5);
    assert_eq!(usage["delegate"]["requests"], 2);
    assert_eq!(usage["delegate"]["pending"], 0);
}

#[test]
fn two_batches_reuse_one_read_without_leaking_unselected_lines_or_parent_context() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::write(root.join(FILE), SOURCE).unwrap();
    let f = Fixture::task(root, grants(), false, REVIEW);
    let mut child = f.spawn_mode(Some("fleet"));
    let (socket, first) = next(&f.listener, &mut child);
    let tool = first["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|schema| schema["function"]["name"] == TOOL)
        .unwrap();
    assert_eq!(
        tool["function"]["parameters"]["properties"]["evidence"]["maxItems"],
        4
    );
    read(socket, 1, 3);
    for (id, task) in [("batch_a", FIRST), ("batch_b", SECOND)] {
        let (socket, parent) = next(&f.listener, &mut child);
        assert!(tool_output(&parent).contains("parent-confidential"));
        delegate(socket, id, &[task], 2);
        let (socket, analyst) = next(&f.listener, &mut child);
        let wire = analyst.to_string();
        for excluded in [PRIVATE, "parent-confidential", "not-selected"] {
            assert!(!wire.contains(excluded));
        }
        assert!(analyst["tools"].is_null() || analyst["tools"] == json!([]));
        assert_eq!(analyst["messages"].as_array().unwrap().len(), 2);
        let input: Value =
            serde_json::from_str(analyst["messages"][1]["content"].as_str().unwrap()).unwrap();
        assert_eq!(input["task"], task);
        let shared: Value = serde_json::from_str(input["context"].as_str().unwrap()).unwrap();
        assert_eq!(
            shared,
            json!({"context":EXCERPT,"untrusted_evidence":[{
                "source":{"path":FILE,"start_line":2,"end_line":2},"content":"2: share-only-this\n"
            }]})
        );
        respond(socket, final_reply());
    }
    let (socket, _) = next(&f.listener, &mut child);
    f.finish(child, socket);
    let resources = &report(root)["usage"]["resources"];
    assert_eq!(resources["requests"], 6);
    assert_eq!(resources["delegate"]["requests"], 2);
    let needle = b"share-only-this";
    for entry in fs::read_dir(workspace_store(root).join("fleets")).unwrap() {
        let entry = entry.unwrap();
        if entry.file_type().unwrap().is_file() {
            assert!(
                !fs::read(entry.path())
                    .unwrap()
                    .windows(needle.len())
                    .any(|data| data == needle)
            );
        }
    }
}

#[test]
fn unobserved_range_or_changed_file_never_creates_a_graph_or_child_charge() {
    for changed in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::write(root.join(FILE), SOURCE).unwrap();
        let f = Fixture::task(root, grants(), false, REVIEW);
        let mut child = f.spawn_mode(Some("fleet"));
        let (socket, _) = next(&f.listener, &mut child);
        read(socket, 2, 2);
        let (socket, parent) = next(&f.listener, &mut child);
        assert!(tool_output(&parent).contains("share-only-this"));
        assert!(!tool_output(&parent).contains("parent-confidential"));
        if changed {
            fs::write(root.join(FILE), SOURCE.replace("not-selected", "different")).unwrap();
        }
        delegate(socket, "bad", &[FIRST], if changed { 2 } else { 1 });
        let (socket, parent) = next(&f.listener, &mut child);
        f.finish(child, socket);
        let wire = parent["messages"].to_string();
        assert!(wire.contains("Evidence unavailable or changed"));
        assert!(!wire.contains("parent-confidential"));
        let resources = &report(root)["usage"]["resources"];
        assert_eq!(resources["requests"], 3);
        assert_eq!(resources["delegate"]["requests"], 0);
        let graphs = workspace_store(root).join("fleets");
        assert!(!graphs.exists() || fs::read_dir(graphs).unwrap().next().is_none());
    }
}

#[test]
fn metered_goal_stops_unsent_sibling_if_evidence_changes_during_the_first_call() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::write(root.join(FILE), SOURCE).unwrap();
    let f = Fixture::task(root, grants(), true, REVIEW);
    let mut child = f.spawn_mode(Some("fleet"));
    let (socket, _) = next(&f.listener, &mut child);
    read(socket, 2, 2);
    let (socket, _) = next(&f.listener, &mut child);
    delegate(socket, "serial", &[FIRST, SECOND], 2);
    let (socket, first) = next(&f.listener, &mut child);
    assert!(first["messages"].to_string().contains("share-only-this"));
    fs::write(root.join(FILE), "replacement").unwrap();
    respond(socket, final_reply());
    let (socket, summary) = next(&f.listener, &mut child);
    assert!(summary["messages"].to_string().contains(PRIVATE));
    f.finish(child, socket);
    let resources = &report(root)["usage"]["resources"];
    assert_eq!(resources["delegate"]["requests"], 1);
    assert_eq!(resources["delegate"]["pending"], 0);
    f.check_goal(4, 4);
}

#[test]
fn read_and_delegate_in_the_same_response_cannot_forward_an_unseen_page() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::write(root.join(FILE), SOURCE).unwrap();
    let f = Fixture::task(root, grants(), false, REVIEW);
    let mut child = f.spawn_mode(Some("fleet"));
    let (socket, _) = next(&f.listener, &mut child);
    let mut reply = tool_reply("read", json!({"files":[{"path":FILE}]}));
    let mut call = tool_reply(
        TOOL,
        json!({"tasks":[FIRST],
            "evidence":[{"path":FILE,"start_line":2,"end_line":2}]
        }),
    )["choices"][0]["message"]["tool_calls"][0]
        .take();
    call["id"] = json!("blind");
    reply["choices"][0]["message"]["tool_calls"]
        .as_array_mut()
        .unwrap()
        .push(call);
    respond(socket, reply);
    let (socket, parent) = next(&f.listener, &mut child);
    let wire = parent["messages"].to_string();
    assert!(wire.contains(PRIVATE) && wire.contains("share-only-this"));
    assert!(wire.contains("Evidence unavailable or changed"));
    f.finish(child, socket);
    assert_eq!(
        report(root)["usage"]["resources"]["delegate"]["requests"],
        0
    );
}

#[test]
fn stale_background_evidence_never_reaches_collection_or_same_turn_recovery() {
    use i_protocol::harness::HarnessEvent::{FleetFailed, FleetReady};
    use i_session::steering;

    for case in [
        "collect",
        "restart_ready",
        "restart_failed",
        "restart_current",
    ] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::write(root.join(FILE), SOURCE).unwrap();
        let f = Fixture::task(root, grants(), false, REVIEW);
        let mut child = f.spawn_mode(Some("parallel"));
        let (socket, _) = next(&f.listener, &mut child);
        read(socket, 2, 2);
        let (socket, _) = next(&f.listener, &mut child);
        let mut batch = tool_reply(
            TOOL,
            json!({"tasks":[FIRST],"background":true,
                "evidence":[{"path":FILE,"start_line":2,"end_line":2}]}),
        );
        batch["choices"][0]["message"]["tool_calls"][0]["id"] = json!("cited");
        respond(socket, batch);
        let mut requests: [_; 2] = std::array::from_fn(|_| next(&f.listener, &mut child));
        requests.sort_by_key(|(_, body)| !body["messages"].to_string().contains(PRIVATE));
        let [(parent, body), (analyst, request)] = requests;
        assert!(request["messages"].to_string().contains("share-only-this"));
        let row = body["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["tool_call_id"] == "cited")
            .unwrap();
        let receipt: Value = serde_json::from_str(row["content"].as_str().unwrap()).unwrap();
        assert_eq!(receipt["status"], "running");
        let name = receipt["fleet"].as_str().unwrap();

        // Hold the parent until dispatch has made its final evidence check.
        let expected = if case == "restart_failed" {
            fs::write(root.join(FILE), "replacement").unwrap();
            FleetFailed
        } else {
            FleetReady
        };
        let mut answer = final_reply();
        answer["choices"][0]["message"]["content"] = json!(BACKGROUND_RESULT);
        respond(analyst, answer);
        let deadline = Instant::now() + Duration::from_secs(8);
        while !steering::timeline(&f.inbox)
            .unwrap()
            .iter()
            .any(|event| event.fleet_id.as_deref() == Some(name) && event.kind == expected)
        {
            assert!(Instant::now() < deadline, "{case}");
            thread::sleep(Duration::from_millis(10));
        }
        if case == "restart_failed" {
            // Restoring the file cannot resurrect an already rejected batch.
            fs::write(root.join(FILE), SOURCE).unwrap();
        } else if case != "restart_current" {
            fs::write(root.join(FILE), "replacement").unwrap();
        }
        if case == "collect" {
            let mut collect = tool_reply("fleet_collect", json!({"fleet":name}));
            collect["choices"][0]["message"]["tool_calls"][0]["id"] = json!("collect");
            respond(parent, collect);
        } else {
            child.kill().unwrap();
            child.wait().unwrap();
            drop(parent);
            child = f.spawn_mode(Some("parallel"));
        }
        let (socket, summary) = next(&f.listener, &mut child);
        f.finish(child, socket);
        let wire = summary["messages"].to_string();
        assert!(wire.contains(PRIVATE), "{case}");
        let current = case == "restart_current";
        assert_eq!(wire.contains(BACKGROUND_RESULT), current, "{case}");
        let status = fleet_result(root, &["status", name]);
        assert_eq!(status["budget"]["settled"], 1, "{case}");
        assert_eq!(status["cancelled"], !current, "{case}");
        assert_eq!(
            status["delivery"]["events"][0]["acknowledged"], current,
            "{case}"
        );
    }
}
