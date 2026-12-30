use super::multi::Fixture;
use super::recovery::next;
use super::*;

fn offered(body: &Value) -> bool {
    body["tools"].to_string().contains(TOOL)
}

#[test]
fn foreground_handoff_refills_without_a_barrier_but_never_after_cancel() {
    use i_services::fleet::graph::Graph;
    for cancel in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let f = Fixture::task(root, grants(), false, REVIEW);
        let mut child = f.spawn_mode(Some("fleet"));
        let (parent, _) = next(&f.listener, &mut child);
        respond(
            parent,
            tool_reply(TOOL, json!({"tasks":[FIRST, SECOND, "third input"]})),
        );
        let (slow, _) = next(&f.listener, &mut child);
        let (fast, _) = next(&f.listener, &mut child);
        let path = fs::read_dir(workspace_store(root).join("fleets"))
            .unwrap()
            .map(|e| e.unwrap().path())
            .find(|p| p.extension().is_some_and(|e| e == "sqlite"))
            .unwrap();
        let mut graph = Graph::open(&path).unwrap();
        assert_eq!(graph.status().unwrap()["budget"]["unconfirmed"], 2);
        if cancel {
            graph.cancel().unwrap();
        }
        respond(fast, final_reply());
        if !cancel {
            let (third, body) = next(&f.listener, &mut child);
            assert!(body["messages"].to_string().contains("third input"));
            assert_eq!(graph.status().unwrap()["budget"]["settled"], 1);
            respond(third, final_reply());
        }
        respond(slow, final_reply());
        let (parent, body) = next(&f.listener, &mut child);
        assert!(body["messages"].to_string().contains(PRIVATE));
        f.finish(child, parent);
        let status = graph.status().unwrap();
        let sent = if cancel { 2 } else { 3 };
        assert_eq!(status["spent"], sent);
        assert_eq!(
            report(root)["usage"]["resources"]["delegate"]["requests"],
            sent
        );
        if cancel {
            assert_eq!(status["state"]["cancelled"], 1);
            assert_eq!(status["state"]["unknown"], 2);
        } else {
            assert_eq!(status["budget"]["settled"], 3);
        }
    }
}

#[test]
fn blocked_middle_task_does_not_cancel_an_independent_sibling() {
    blocked_middle(false);
}

#[test]
fn a_retired_task_and_a_failed_sibling_do_not_publish_partial_advice() {
    blocked_middle(true);
}

fn blocked_middle(fail_last: bool) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let f = Fixture::task(root, grants(), true, REVIEW);
    let path = workspace_store(root).join("goals/demo.json");
    let load = || serde_json::from_slice::<Value>(&fs::read(&path).unwrap()).unwrap();
    let mut goal = load();
    goal["checklist"] = json!([{"task":"first","status":"todo"},{"task":"second","status":"todo"},{"task":"third","status":"todo"}]);
    fs::write(&path, goal.to_string()).unwrap();
    let mut child = f.spawn_mode(None);
    let (parent, _) = next(&f.listener, &mut child);
    respond(
        parent,
        tool_reply(
            TOOL,
            json!({"tasks":[FIRST,SECOND,"independent third"],"goal_task_ids":[1,2,3]}),
        ),
    );
    let (first, body) = next(&f.listener, &mut child);
    assert!(body["messages"].to_string().contains(FIRST));
    let mut latest = load();
    latest["checklist"][1]["status"] = json!("blocked");
    fs::write(&path, latest.to_string()).unwrap();
    let mut stale = final_reply();
    stale["choices"][0]["message"]["content"] = json!("obsolete-response");
    respond(first, stale);
    let (third, body) = next(&f.listener, &mut child);
    if body["messages"].to_string().contains(PRIVATE)
        || !body["messages"].to_string().contains("independent third")
    {
        child.kill().unwrap();
        child.wait().unwrap();
        panic!("independent task not dispatched");
    }
    let mut current = final_reply();
    current["choices"][0]["message"]["content"] = json!("retained-response");
    if fail_last {
        // The first task is still applicable, but the batch did not complete.
        current["choices"][0]["finish_reason"] = json!("length");
    } else {
        let mut latest = load();
        latest["checklist"][0]["task"] = json!("amended");
        fs::write(&path, latest.to_string()).unwrap();
    }
    respond(third, current);
    let (parent, body) = next(&f.listener, &mut child);
    f.finish(child, parent);
    assert!(tool_output(&body).contains("unsent=[2]"));
    assert_eq!(tool_output(&body).contains("retained-response"), !fail_last);
    assert_eq!(
        tool_output(&body).contains("Current untrusted advice:"),
        !fail_last
    );
    assert!(!tool_output(&body).contains("obsolete-response"));
    assert_eq!(
        report(root)["usage"]["resources"]["delegate"]["requests"],
        2
    );
    f.check_goal(4, 4);
}

#[test]
fn a_goal_change_without_a_wakeup_stops_the_next_paid_sibling() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let f = Fixture::task(root, grants(), true, REVIEW);
    let path = workspace_store(root).join("goals/demo.json");
    let load = || serde_json::from_slice::<Value>(&fs::read(&path).unwrap()).unwrap();
    let mut goal = load();
    goal["checklist"] = json!([{"task":"first","status":"todo"},{"task":"second","status":"todo"}]);
    fs::write(&path, goal.to_string()).unwrap();
    let mut child = f.spawn_mode(None);
    let (parent, _) = next(&f.listener, &mut child);
    respond(
        parent,
        tool_reply(TOOL, json!({"tasks":[FIRST,SECOND],"goal_task_ids":[1,2]})),
    );
    let (first, body) = next(&f.listener, &mut child);
    assert!(body["messages"].to_string().contains(FIRST));
    let mut latest = load();
    latest["checklist"][1]["status"] = json!("blocked");
    fs::write(&path, latest.to_string()).unwrap();
    respond(first, final_reply());
    let (socket, summary) = next(&f.listener, &mut child);
    if !summary["messages"].to_string().contains(PRIVATE) {
        child.kill().unwrap();
        child.wait().unwrap();
        panic!("blocked sibling was dispatched");
    }
    f.finish(child, socket);
    assert!(tool_output(&summary).contains("unsent=[2]"));
    assert!(!offered(&summary));
    assert_eq!(
        report(root)["usage"]["resources"]["delegate"]["requests"],
        1
    );
    assert_eq!(load()["checklist"][1]["status"], "blocked");
    f.check_goal(3, 3);
}

#[test]
fn goal_uses_ready_prerequisites_not_repeated_prompt_or_completed_tasks() {
    for (prerequisite, expected) in [("todo", false), ("done", true), ("blocked", false)] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let f = Fixture::task(root, grants(), true, "inspect the repository");
        let path = workspace_store(root).join("goals/demo.json");
        let mut goal: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        goal["checklist"] = json!([
            {"task":"prepare", "status":prerequisite, "note":"in parallel"},
            {"task":"inspect api","status":"todo","depends_on":[1]},
            {"task":"inspect web","status":"todo","depends_on":[1]}
        ]);
        fs::write(&path, goal.to_string()).unwrap();
        let mut child = f.spawn_mode(None);
        let (socket, first) = next(&f.listener, &mut child);
        f.finish(child, socket);
        assert_eq!(offered(&first), expected, "{prerequisite}");
        assert_eq!(report(root)["usage"]["resources"]["requests"], 1);
        assert!(!workspace_store(root).join("fleets").exists());
        f.check_goal(1, 1);
    }
}

#[test]
fn implementation_and_its_test_do_not_open_delegation() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    for dir in ["src", "tests"] {
        fs::create_dir(root.join(dir)).unwrap();
        fs::write(root.join(dir).join("parser.rs"), "example").unwrap();
    }
    let f = Fixture::task(root, grants(), false, "inspect parser");
    let mut child = f.spawn_mode(None);
    let (socket, first) = next(&f.listener, &mut child);
    assert!(!offered(&first));
    respond(
        socket,
        tool_reply(
            "read",
            json!({"files":[{"path":"src/parser.rs"},{"path":"tests/parser.rs"}]}),
        ),
    );
    let (socket, second) = next(&f.listener, &mut child);
    f.finish(child, socket);
    assert!(!offered(&second));
    assert_eq!(report(root)["agent"]["peak"], "solo");
}

#[test]
fn a_malformed_analyst_yields_to_the_parent_without_replay() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let mut policy = grants();
    policy["global"]["concurrency"] = json!(1);
    let f = Fixture::task(root, policy, false, REVIEW);
    let mut child = f.spawn_mode(Some("fleet"));
    let (socket, _) = next(&f.listener, &mut child);
    respond(socket, tool_reply(TOOL, json!({"tasks":[FIRST,SECOND]})));
    let (socket, first) = next(&f.listener, &mut child);
    assert!(first["messages"].to_string().contains(FIRST));
    respond(socket, tool_reply("shell", json!({"command":"untrusted"})));
    let (socket, after) = next(&f.listener, &mut child);
    f.finish(child, socket);
    assert!(!offered(&after));
    let output = tool_output(&after);
    assert!(
        output.contains("parent") && output.contains("unsent=[2]") && !output.contains("untrusted"),
        "{output}"
    );
    assert_eq!(
        report(root)["usage"]["resources"]["delegate"]["requests"],
        1
    );
    assert_eq!(report(root)["agent"]["reason"], "parent_takeover");
}

#[test]
fn goal_rechecks_work_before_creating_a_graph_and_delivers_only_a_review_brief() {
    for case in [
        "ready",
        "blocked",
        "stale",
        "missing",
        "invalid",
        "bad_review",
    ] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let f = Fixture::task(root, grants(), true, "inspect the repository");
        let path = workspace_store(root).join("goals/demo.json");
        let mut goal: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        goal["checklist"] = json!([
            {"task":"review parser","status":"todo"},
            {"task":"review engine","status":"todo"},
            {"task":"deploy","status":"todo","depends_on":[1,2]}
        ]);
        fs::write(&path, goal.to_string()).unwrap();
        let mut child = f.spawn_mode(None);
        let (socket, first) = next(&f.listener, &mut child);
        assert!(offered(&first));
        if case == "stale" {
            // Preserve the host's reservation for the in-flight parent.
            goal = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
            goal["checklist"][0]["task"] = json!("different requirement");
            fs::write(&path, goal.to_string()).unwrap();
        }
        let mut args = json!({"review":true,"tasks":["check change"],"context":EXCERPT});
        if case != "missing" {
            args["goal_task_ids"] = match case {
                "blocked" => json!([3]),
                "invalid" => json!([1, 1]),
                _ => json!([1]),
            };
        }
        respond(socket, tool_reply(TOOL, args));
        let accepted = matches!(case, "ready" | "bad_review");
        let brief = json!({"conclusion":"boundary unchecked","evidence":["parser:3"],"risks":["overflow"],"remaining":["test largest input"]});
        if accepted {
            let (socket, body) = next(&f.listener, &mut child);
            assert!(
                body["messages"][0]["content"]
                    .as_str()
                    .unwrap()
                    .contains("Independent reviewer")
            );
            assert!(body["tools"].is_null() || body["tools"] == json!([]));
            assert!(!body["messages"].to_string().contains("deploy"));
            let mut answer = final_reply();
            answer["choices"][0]["message"]["content"] = if case == "ready" {
                json!(serde_json::to_string_pretty(&brief).unwrap())
            } else {
                json!("PASS")
            };
            respond(socket, answer);
        }
        let (socket, parent) = next(&f.listener, &mut child);
        f.finish(child, socket);
        let output = tool_output(&parent);
        if case == "ready" {
            let result: Value = serde_json::from_str(output).unwrap();
            assert_eq!(
                result["results"][0],
                json!({"id":1,"state":"review","epoch":1,"review":brief})
            );
            assert!(!offered(&parent));
            let name = result["fleet"].as_str().unwrap();
            assert_eq!(
                fleet_result(root, &["status", name])["origin"]["goal_task_ids"],
                json!([1])
            );
        } else if case == "bad_review" {
            assert!(!offered(&parent));
            assert!(output.contains("parent") && !output.contains("PASS"));
        } else {
            assert!(output.starts_with("ERROR:"), "{case}: {output}");
            assert!(!workspace_store(root).join("fleets").exists());
        }
        let count = if accepted { 3 } else { 2 };
        f.check_goal(count, count);
        assert_eq!(report(root)["usage"]["resources"]["requests"], count);
    }
}
