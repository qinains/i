use super::multi::Fixture;
use super::recovery::{next, stopped_locally};
use super::*;
use i_services::fleet::ledger;
use std::process::Child;

const FILE: &str = "rates.txt";
const SOURCE: &str = "not-for-analysts\nbase=74\nfee=5\n";

fn policy() -> Value {
    let mut policy = grants();
    policy["global"]["requests"] = json!(12);
    policy["analysis"] = json!({"rounds":3,"task_ms":1000,"overhead_ms":10,"micros_per_second":1});
    let cap = json!({"requests":20,"micros":10000000,"tokens":1000000,"concurrency":2});
    policy["ledger"] = json!({"workspace":cap,"goal":cap,"turn":cap,"graph":cap,
        "reserve_requests":1,"reserve_micros":1,"reserve_tokens":1,"expires_at":4102444800u64});
    policy
}

fn inquiry() -> Value {
    json!({"tasks":[FIRST],"context":EXCERPT,"rounds":3,"evidence":[
        {"path":FILE,"start_line":2,"end_line":2},
        {"path":FILE,"start_line":3,"end_line":3}
    ]})
}

fn delegate(socket: TcpStream, id: &str, args: Value) {
    let mut reply = tool_reply(TOOL, args);
    reply["choices"][0]["message"]["tool_calls"][0]["id"] = json!(id);
    respond(socket, reply);
}

fn output<'a>(body: &'a Value, id: &str) -> &'a str {
    body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["role"] == "tool" && row["tool_call_id"] == id)
        .unwrap()["content"]
        .as_str()
        .unwrap()
}

fn start(root: &Path, policy: Value, args: Value) -> (Fixture<'_>, Child) {
    fs::write(root.join(FILE), SOURCE).unwrap();
    let f = Fixture::task(root, policy, true, REVIEW);
    let mut child = f.spawn_mode(Some("fleet"));
    let (parent, _) = next(&f.listener, &mut child);
    respond(parent, tool_reply("read", json!({"files":[{"path":FILE}]})));
    let (parent, page) = next(&f.listener, &mut child);
    assert!(tool_output(&page).contains("not-for-analysts"));
    delegate(parent, "investigate", args);
    (f, child)
}

fn analyst(f: &Fixture<'_>, child: &mut Child) -> (TcpStream, Value) {
    let (socket, body) = next(&f.listener, child);
    assert!(body["tools"].is_null() || body["tools"] == json!([]));
    let messages = &body["messages"];
    assert_eq!(messages.as_array().unwrap().len(), 2);
    let wire = messages.to_string();
    assert!(!wire.contains(PRIVATE) && !wire.contains("not-for-analysts"));
    let input: Value = serde_json::from_str(messages[1]["content"].as_str().unwrap()).unwrap();
    assert_eq!(input["task"], FIRST);
    (socket, input)
}

fn answer(socket: TcpStream, object: Value) {
    let mut reply = final_reply();
    reply["choices"][0]["message"]["content"] = json!(object.to_string());
    respond(socket, reply);
}

fn settled(root: &Path, f: &Fixture<'_>, parents: u64, calls: u64) -> Value {
    let total = parents + calls;
    f.check_goal(total, total);
    let data = report(root);
    let usage = &data["usage"]["resources"];
    assert_eq!(usage["requests"], total);
    assert_eq!(usage["priced_responses"], total);
    assert_eq!(usage["delegate"]["requests"], calls);
    assert_eq!(usage["delegate"]["pending"], 0);
    let agent = &data["agent"];
    assert_eq!(agent["batches"], u64::from(calls > 0));
    let store = workspace_store(root);
    if calls == 0 {
        assert!(!store.join("fleets").exists());
    } else {
        let name = agent["recent"][0]["fleet"].as_str().unwrap();
        assert_eq!(
            ledger::totals(&store, name).unwrap().unwrap(),
            ledger::Totals {
                requests: calls,
                confirmed_micros: 189 * calls,
                pending: 0,
                pending_micros: 0
            }
        );
    }
    data
}

fn fixture_git(root: &Path, args: &[&str]) {
    let result = std::process::Command::new("git")
        .current_dir(root)
        .env_clear()
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .args([
            "-c",
            "user.name=test",
            "-c",
            "user.email=test@example.invalid",
            "-c",
            "core.hooksPath=/dev/null",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(result.status.success());
}

#[test]
fn patch_reference_needs_explicit_consent_and_never_resends_the_diff_to_parent() {
    use sha2::{Digest, Sha256};
    let temp = tempfile::tempdir().unwrap();
    // Match the CLI's workspace identity (no verbatim prefix on normal Windows paths).
    let home = dunce::canonicalize(temp.path()).unwrap();
    let root = home.join("repo");
    let config = home.join(".app/config");
    fs::create_dir(&root).unwrap();
    fs::create_dir_all(&config).unwrap();
    let mut policy = grants();
    policy["analysis"] = json!({"peer_reviews":true});
    fs::write(config.join("fleet.json"), policy.to_string()).unwrap();
    fs::write(config.join("config.json"), priced_config().to_string()).unwrap();
    fixture_git(&root, &["init", "-q"]);
    fs::write(root.join("note"), "previous\n").unwrap();
    fixture_git(&root, &["add", "note"]);
    fixture_git(&root, &["commit", "-qm", "fixture"]);
    let head = Command::new("git")
        .current_dir(&root)
        .args(["rev-parse", "HEAD"])
        .output()
        .unwrap();
    let base = String::from_utf8(head.stdout).unwrap();
    let cli = |args: &[&str]| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_i"));
        support::isolate(&mut cmd, &home);
        let out = cmd.current_dir(&root).args(args).output().unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice::<Value>(&out.stdout).unwrap()
    };
    let paths = cli(&["--runtime", "paths", "-C", root.to_str().unwrap()]);
    let store = Path::new(paths["workspace_data"].as_str().unwrap());
    fs::create_dir_all(store.join("sessions")).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let start = |session: &str| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_i"));
        support::isolate(&mut cmd, &home);
        cmd.current_dir(&root)
            .arg("-C")
            .arg(&root)
            .arg("--session")
            .arg(store.join("sessions").join(session))
            .args([
                "--base-url",
                &url,
                "--agent-mode",
                "fleet",
                "--model",
                "test-model",
                "--max-steps",
                "4",
                "--max-tokens",
                "2048",
                "--allow-all",
                REVIEW,
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
    };
    let finish = |socket, child: Child| {
        respond(socket, final_reply());
        let out = super::recovery::local_exit(&listener, child);
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    let mut child = start("demo.json");
    let (parent, _) = next(&listener, &mut child);
    respond(
        parent,
        tool_reply("read", json!({"files":[{"path":"note"}]})),
    );
    let (parent, _) = next(&listener, &mut child);
    delegate(
        parent,
        "proposal",
        json!({"proposal":true,"tasks":[FIRST],"evidence":[{"path":"note","start_line":1,"end_line":1}]}),
    );
    let (agent, _) = next(&listener, &mut child);
    answer(agent, json!({"files":{"note":"replacement\n"}}));
    let (parent, body) = next(&listener, &mut child);
    finish(parent, child);
    let receipt: Value = serde_json::from_str(output(&body, "proposal")).unwrap();
    let name = receipt["fleet"].as_str().unwrap();
    let reply = receipt["results"][0]["answer"].as_str().unwrap();
    let expires = std::time::UNIX_EPOCH.elapsed().unwrap().as_secs() + 1800;
    let grant = json!({"workspace":root,"write":true,"owner":"native","fleet":name,
        "base":base.trim(),"expires":expires,"paths":["note"],"checks":[{"path":"note","contains":"replacement"}],
        "delegate_reply_sha256":format!("{:x}",Sha256::digest(reply.as_bytes()))});
    fs::write(config.join("fleet-patches.json"), grant.to_string()).unwrap();
    let step = |action| cli(&["--fleet", "patch", name, action, "1", "1"]);
    step("stage");
    let proof = step("check");
    let original = fs::read(proof["file"].as_str().unwrap()).unwrap();
    let path = config.join("fleet-patch-review.json");
    let permit = json!({"review":true,"workspace":root,"fleet":name,"patch":proof["patch"],"evidence":proof["evidence"],"expires":expires-1,"base_url":url,"model":"test-model"});
    let mut accepted = Value::Null;
    for case in [
        "missing",
        "expired",
        "other",
        "wrong_model",
        "wrong_workspace",
        "wrong_evidence",
        "wrong_url",
        "wrong_ref",
        "wrong_patch",
        "denied",
        "changed",
        "ok",
        "wrong_graph",
        "unchanged",
        "tampered",
        "revoked",
        "head_moved",
    ] {
        let mut policy = permit.clone();
        let mut args = json!({"review":true,"tasks":[SECOND],"patch_ref":proof["evidence"]});
        match case {
            "expired" => policy["expires"] = json!(0),
            "wrong_model" => policy["model"] = json!("another"),
            "wrong_workspace" => policy["workspace"] = json!(home),
            "wrong_graph" => policy["fleet"] = accepted.clone(),
            "wrong_evidence" => {
                args["patch_ref"] = json!("c".repeat(64));
                policy["evidence"] = args["patch_ref"].clone();
            }
            "wrong_url" => policy["base_url"] = json!("different"),
            "wrong_ref" => args["patch_ref"] = json!("a".repeat(64)),
            "wrong_patch" => policy["patch"] = json!("b".repeat(64)),
            "denied" => policy["review"] = json!(false),
            "changed" => fs::write(root.join("note"), "changed\n").unwrap(),
            "unchanged" => args["since"] = accepted.clone(),
            _ => {}
        }
        if case != "missing" {
            fs::write(&path, policy.to_string()).unwrap();
        }
        let mut child = start(if case == "other" {
            "other.json"
        } else {
            "demo.json"
        });
        let (parent, _) = next(&listener, &mut child);
        delegate(parent, case, args);
        let (mut socket, mut body) = next(&listener, &mut child);
        let sent = body["messages"].as_array().unwrap().len() == 2;
        if sent {
            let input: Value =
                serde_json::from_str(body["messages"][1]["content"].as_str().unwrap()).unwrap();
            assert!(input["context"].as_str().unwrap().contains("+replacement"));
            if case == "revoked" {
                policy["review"] = json!(false);
                fs::write(&path, policy.to_string()).unwrap();
            }
            if case == "tampered" {
                fs::write(proof["file"].as_str().unwrap(), "{}").unwrap();
            }
            if case == "head_moved" {
                fixture_git(&root, &["commit", "--allow-empty", "-qm", "advance HEAD"]);
            }
            answer(
                socket,
                json!({"conclusion":"checked","risks":[],"remaining":[],"evidence":["note"]}),
            );
            (socket, body) = next(&listener, &mut child);
        }
        finish(socket, child);
        let result = output(&body, case);
        assert_eq!(
            sent,
            matches!(case, "ok" | "revoked" | "tampered" | "head_moved"),
            "{case}: {result}"
        );
        assert!(!result.contains("+replacement"));
        assert!(!body.to_string().contains("diff --git a/note"));
        if matches!(case, "revoked" | "tampered" | "head_moved") {
            let name = result
                .split_whitespace()
                .find(|s| s.starts_with("auto-"))
                .unwrap();
            let status = cli(&["--fleet", "status", name]);
            assert_eq!(status["cancelled"], true);
            assert_eq!(status["origin"]["patch_ref"], proof["evidence"]);
        }
        if case == "ok" {
            let receipt: Value = serde_json::from_str(result).expect(result);
            accepted = receipt["fleet"].clone();
            cli(&[
                "--fleet",
                "review",
                accepted.as_str().unwrap(),
                "1",
                "1",
                "accept",
            ]);
            assert!(result.contains("checked"));
        } else if case == "unchanged" {
            assert_eq!(
                serde_json::from_str::<Value>(result).unwrap()["delta"]["unchanged"],
                1
            );
        } else {
            assert!(!result.contains("checked"), "{case}: {result}");
        }
        if case == "changed" {
            fs::write(root.join("note"), "previous\n").unwrap();
        }
        if case == "tampered" {
            fs::write(proof["file"].as_str().unwrap(), &original).unwrap();
        }
    }
    assert_eq!(fs::read_to_string(root.join("note")).unwrap(), "previous\n");
    assert!(!store.join("patches/approved.json").exists());
    step("clean");
}

#[test]
fn incremental_review_dispatches_only_changes_against_an_accepted_scope() {
    fn context(body: &Value, id: &str) -> Value {
        let call = body["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["tool_calls"][0]["id"] == id)
            .unwrap();
        let args: Value = serde_json::from_str(
            call["tool_calls"][0]["function"]["arguments"]
                .as_str()
                .unwrap(),
        )
        .unwrap();
        args["context"].clone()
    }

    fn section(id: usize, edit: &str) -> String {
        format!(
            "diff --git a/mod{id} b/mod{id}\nindex abc..de{id} 100644\n--- a/mod{id}\n+++ b/mod{id}\n@@ -1 +1 @@\n-previous{id}\n+{edit}\n"
        )
    }
    for case in [
        "changes",
        "open_risk",
        "manifest",
        "migration",
        "unfinished",
        "unsupported",
        "same",
        "removed",
        "pending",
        "moved",
        "task",
        "disabled",
        "no_git",
        "invalid",
        "indices",
        "automatic_reordered",
        "automatic_reordered_pending",
        "automatic",
        "automatic_pending",
        "automatic_moved",
        "mixed",
    ] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let git = |args: &[&str]| fixture_git(root, args);
        if case != "no_git" {
            git(&["init", "-q"]);
            git(&["commit", "--allow-empty", "-qm", "fixture"]);
        }
        let mut config = policy();
        config["analysis"]["peer_reviews"] = json!(case != "disabled");
        let patch = (0..6).map(|id| section(id, "shared")).collect::<String>();
        let patch = if case == "mixed" {
            patch
                .replacen("+shared\n", "+exception\n+extra\n", 1)
                .replacen("@@ -1 +1 @@", "@@ -1 +1,2 @@", 1)
        } else {
            patch
        };
        let mut args = json!({"tasks":[FIRST],"context":patch,"review":true});
        let (f, mut child) = start(root, config, args.clone());
        let (socket, input) = analyst(&f, &mut child);
        let compact = input["context"].as_str().unwrap();
        assert_eq!(compact.matches("+shared").count(), 1);
        if case == "mixed" {
            assert!(compact.contains("+exception\n+extra\n"));
            assert!(compact.len() < patch.len());
        }
        let mut reply =
            json!({"conclusion":"checked","evidence":["mod1"],"risks":[],"remaining":[]});
        let expand = matches!(
            case,
            "open_risk" | "unfinished" | "unsupported" | "manifest" | "migration"
        );
        match case {
            "open_risk" => reply["risks"] = json!(["untrusted prior claim"]),
            "unfinished" => reply["remaining"] = json!(["untrusted prior claim"]),
            "unsupported" => reply["evidence"] = json!([]),
            _ => {}
        }
        answer(socket, reply.clone());
        let (parent, summary) = next(&f.listener, &mut child);
        assert_eq!(context(&summary, "investigate"), compact);
        let first: Value = serde_json::from_str(output(&summary, "investigate")).unwrap();
        let name = first["fleet"].as_str().unwrap();
        if !case.ends_with("pending") {
            fleet_result(root, &["review", name, "1", "1", "accept"]);
        }
        if case.starts_with("automatic") || case == "mixed" {
            args["context"] = json!(compact);
        } else {
            args["since"] = json!(name);
        }
        let unchanged = (0..4).map(|id| section(id, "shared")).collect::<String>();
        match case {
            "manifest" | "migration" => {
                let path = if case == "manifest" {
                    "lib/Cargo.toml"
                } else {
                    "db/migrations/01.sql"
                };
                args["context"] = json!(
                    unchanged + &section(4, "changed").replace("mod4", path) + &section(6, "added")
                );
            }
            "changes" | "open_risk" | "unfinished" | "unsupported" => {
                args["context"] = json!(unchanged + &section(4, "changed") + &section(6, "added"))
            }
            "same" => args["context"] = json!(compact),
            "indices" => args["context"] = json!(patch.replace("abc..", "acc..")),
            "automatic_reordered" | "automatic_reordered_pending" => {
                args["context"] = json!(
                    (0..6)
                        .rev()
                        .map(|id| section(id, "shared"))
                        .collect::<String>()
                );
            }
            "removed" => args["context"] = json!(unchanged),
            "task" => args["tasks"] = json!([SECOND]),
            "moved" | "automatic_moved" => git(&["commit", "--allow-empty", "-qm", "next"]),
            "invalid" => args["context"] = json!("not a diff"),
            _ => {}
        }
        delegate(parent, "delta", args);
        let (mut socket, mut body) = next(&f.listener, &mut child);
        let dispatched = body["messages"].as_array().unwrap().len() == 2;
        if case.starts_with("automatic") || case == "mixed" {
            assert!(!dispatched, "{case} repeated a paid review");
        }
        if dispatched {
            let input: Value =
                serde_json::from_str(body["messages"][1]["content"].as_str().unwrap()).unwrap();
            let text = input["context"].as_str().unwrap();
            if case == "indices" {
                assert_eq!(text.matches("index acc..").count(), 6);
            } else if expand {
                for expected in ["mod0", "mod3", "+shared", "+changed", "+added"] {
                    assert!(text.contains(expected), "{case}: missing {expected}");
                }
                assert!(!text.contains("mod5"));
                assert!(!text.contains("untrusted prior claim"));
            } else {
                assert!(text.contains("+changed") && text.contains("+added"));
                assert!(
                    !text.contains("mod0") && !text.contains("mod5") && !text.contains("+shared")
                );
            }
            answer(socket, reply);
            (socket, body) = next(&f.listener, &mut child);
        }
        f.finish(child, socket);
        assert_eq!(
            dispatched,
            expand || matches!(case, "changes" | "indices"),
            "{case}"
        );
        let result = output(&body, "delta");
        assert_eq!(context(&body, "investigate"), compact);
        if matches!(case, "automatic" | "mixed" | "same") {
            assert_eq!(
                context(&body, "delta"),
                format!("[history: same patch as {name}]")
            );
        } else if case.starts_with("automatic_reordered") {
            let history = context(&body, "delta");
            let patch = history.as_str().unwrap();
            assert!(patch.find("mod5").unwrap() < patch.find("mod0").unwrap());
        } else if case.starts_with("automatic") {
            assert_eq!(context(&body, "delta"), compact);
        }
        if expand {
            let receipt: Value = serde_json::from_str(result).unwrap();
            assert_eq!(receipt["delta"]["scope"], "full");
            let reason = if matches!(case, "manifest" | "migration") {
                "cross_file_change"
            } else {
                "baseline_incomplete"
            };
            assert_eq!(receipt["delta"]["reason"], reason);
            assert_eq!(receipt["delta"]["unchanged"], 4);
        } else if case == "indices" {
            let receipt: Value = serde_json::from_str(result).unwrap();
            assert_eq!(receipt["delta"]["changed"], 6);
            assert_eq!(receipt["delta"]["unchanged"], 0);
        } else if matches!(case, "automatic" | "mixed" | "automatic_reordered") {
            let receipt: Value = serde_json::from_str(result).unwrap();
            assert_eq!(receipt["delta"]["since"], name);
            assert_eq!(receipt["delta"]["unchanged"], 6);
            assert_eq!(receipt["results"], json!([]));
            assert_eq!(report(root)["agent"]["reused"], 1);
        } else if case.starts_with("automatic") {
            assert!(result.contains("not reusable"), "{result}");
            assert_ne!(report(root)["agent"]["reused"], 1);
        } else if matches!(case, "changes" | "same" | "removed") {
            let receipt: Value = serde_json::from_str(result).unwrap();
            assert_eq!(receipt["delta"]["since"], name);
            assert_eq!(
                receipt["delta"]["unchanged"],
                if case == "same" { 6 } else { 4 }
            );
            assert_eq!(
                receipt["delta"]["removed"],
                match case {
                    "same" => 0,
                    "removed" => 2,
                    _ => 1,
                }
            );
            assert_eq!(receipt["delta"]["added"], usize::from(dispatched));
            assert_eq!(receipt["delta"]["changed"], usize::from(dispatched));
            assert_eq!(
                receipt["results"].as_array().unwrap().len(),
                usize::from(dispatched)
            );
        } else {
            assert!(!result.contains("\"delta\":"), "{result}");
        }
        assert_eq!(
            report(root)["usage"]["resources"]["delegate"]["requests"],
            1 + u64::from(dispatched)
        );
    }
}

#[test]
fn peer_requires_an_accepted_review_same_sources_and_same_revision() {
    for case in ["approved", "unreviewed", "moved", "changed", "denied"] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let git = |args: &[&str]| fixture_git(root, args);
        git(&["init", "-q"]);
        git(&["commit", "--allow-empty", "-qm", "fixture"]);
        let mut config = policy();
        config["analysis"]["peer_reviews"] = json!(case != "denied");
        let mut args = inquiry();
        args["rounds"] = json!(1);
        args["review"] = json!(true);
        let (f, mut child) = start(root, config, args.clone());
        let (socket, first) = analyst(&f, &mut child);
        assert!(!first.to_string().contains("untrusted_peer_review"));
        let review = json!({"conclusion":"total 79","evidence":[FILE],"risks":[],"remaining":[]});
        answer(socket, review.clone());
        let (socket, body) = next(&f.listener, &mut child);
        let result: Value = serde_json::from_str(output(&body, "investigate")).unwrap();
        let name = result["fleet"].as_str().unwrap();
        if case != "unreviewed" {
            fleet_result(root, &["review", name, "1", "1", "accept"]);
        }
        if case == "moved" {
            git(&["commit", "--allow-empty", "-qm", "move"]);
        }
        if case == "changed" {
            args["evidence"] = json!([args["evidence"][0]]);
        }
        args["tasks"] = json!([SECOND]);
        args["peer"] = json!(name);
        delegate(socket, "peer", args);
        if case == "approved" {
            let (socket, body) = next(&f.listener, &mut child);
            let input: Value =
                serde_json::from_str(body["messages"][1]["content"].as_str().unwrap()).unwrap();
            let context: Value = serde_json::from_str(input["context"].as_str().unwrap()).unwrap();
            assert_eq!(context["untrusted_peer_review"], review);
            assert!(!body.to_string().contains(PRIVATE));
            answer(socket, review);
        }
        let (socket, body) = next(&f.listener, &mut child);
        assert_eq!(
            output(&body, "peer").contains("total 79"),
            case == "approved"
        );
        f.finish(child, socket);
        assert_eq!(
            report(root)["usage"]["resources"]["delegate"]["requests"],
            if case == "approved" { 2 } else { 1 }
        );
    }
}

#[test]
fn scoped_search_and_clarification_end_without_an_extra_request() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let (f, mut child) = start(root, policy(), inquiry());
    let (socket, _) = analyst(&f, &mut child);
    answer(socket, json!({"read":[1,2],"search":"fee="}));
    let (socket, body) = analyst(&f, &mut child);
    assert!(!body.to_string().contains("base=74"));
    assert_eq!(
        body["new_untrusted_evidence"],
        json!([
            {"id":1,"content":""},{"id":2,"content":"3: fee=5\n"}
        ])
    );
    answer(socket, json!({"question":"Is the fee included?"}));
    let (socket, body) = next(&f.listener, &mut child);
    let out: Value = serde_json::from_str(output(&body, "investigate")).unwrap();
    assert_eq!(
        out["results"][0]["question_for_parent"],
        "Is the fee included?"
    );
    assert!(out["results"][0]["answer"].is_null());
    f.finish(child, socket);
    settled(root, &f, 3, 2);
    let name = out["fleet"].as_str().unwrap();
    let steps = fleet_result(root, &["status", name])["steps"].clone();
    assert_eq!(steps[0]["action"], "search");
    assert_eq!(steps[1]["action"], "question");
    assert!(!steps.to_string().contains("fee"));
    let posted = fleet_result(root, &["reconcile", name, "receipts"]);
    assert_eq!(posted["posted"], 0);
    assert_eq!(posted["report"]["ledger"]["pending"], 0);
}

#[test]
fn accepted_evidence_can_be_reused_after_restart_without_a_new_model_read() {
    for case in [
        "hit", "changed", "pending", "task", "range", "fresh", "session", "policy",
    ] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::write(root.join(FILE), SOURCE).unwrap();
        let mut args = json!({"tasks":[FIRST],"review":true,"evidence":[
            {"path":FILE,"start_line":2,"end_line":2}
        ]});
        let f = Fixture::task(root, policy(), false, REVIEW);
        let mut child = f.spawn_mode(Some("fleet"));
        let (parent, _) = next(&f.listener, &mut child);
        respond(parent, tool_reply("read", json!({"files":[{"path":FILE}]})));
        let (parent, _) = next(&f.listener, &mut child);
        delegate(parent, "original", args.clone());
        let (socket, _) = analyst(&f, &mut child);
        let brief =
            json!({"conclusion":"inspect base","evidence":[FILE],"risks":[],"remaining":[]});
        answer(socket, brief.clone());
        let (parent, body) = next(&f.listener, &mut child);
        let result: Value = serde_json::from_str(output(&body, "original")).unwrap();
        let name = result["fleet"].as_str().unwrap();
        f.finish(child, parent);
        if case != "pending" {
            fleet_result(root, &["review", name, "1", "1", "accept"]);
        }
        let before = fleet_result(root, &["status", name]);
        assert!(!before["origin"].to_string().contains("base=74"));
        fs::rename(root.join("report.json"), root.join("original.json")).unwrap();
        let mut settings = policy();
        if case == "policy" {
            settings["analysis"]["task_ms"] = json!(1100);
        }
        let mut resumed = Fixture::task(root, settings, case == "session", REVIEW);
        // Keep the accepted provider address and the original nonblocking socket.
        resumed.listener = f.listener;
        if case != "fresh" {
            args["reuse"] = json!(name);
        }
        match case {
            "changed" => fs::write(root.join(FILE), SOURCE.replace("fee=5", "fee=6")).unwrap(),
            "task" => args["tasks"] = json!([SECOND]),
            "range" => args["evidence"][0]["end_line"] = json!(3),
            _ => {}
        }
        let mut child = resumed.spawn_mode(Some("fleet"));
        let (parent, _) = next(&resumed.listener, &mut child);
        delegate(parent, "revisit", args);
        let (parent, body) = next(&resumed.listener, &mut child);
        let text = output(&body, "revisit");
        resumed.finish(child, parent);
        let report = report(root);
        assert_eq!(report["usage"]["resources"]["delegate"]["requests"], 0);
        assert_eq!(
            report["agent"]["reused"].as_u64().unwrap_or(0),
            u64::from(case == "hit"),
            "{case}: {text}"
        );
        if case == "hit" {
            let result: Value = serde_json::from_str(text).unwrap();
            assert_eq!(result["results"][0]["review"], brief);
            assert_eq!(result["results"][0]["state"], "done");
        } else {
            assert!(!text.contains("inspect base"), "{case}");
        }
        assert_eq!(fleet_result(root, &["status", name]), before);
    }
}

#[test]
fn selected_pages_are_metered_once_and_only_matching_accepted_advice_can_be_reused() {
    for case in ["hit", "unreviewed", "changed_task", "duplicate"] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let mut args = inquiry();
        args["review"] = json!(true);
        let (f, mut child) = start(root, policy(), args.clone());
        let (socket, index) = analyst(&f, &mut child);
        assert_eq!(
            index,
            json!({"context":EXCERPT,"task":FIRST,"rounds_left":3,
            "sources":[{"id":1,"source":args["evidence"][0]},{"id":2,"source":args["evidence"][1]}]})
        );
        answer(socket, json!({"read":[2]}));
        let (socket, first) = analyst(&f, &mut child);
        assert_eq!(first["rounds_left"], 2);
        assert_eq!(first["sources"], index["sources"]);
        assert_eq!(
            first["new_untrusted_evidence"],
            json!([{"id":2,"content":"3: fee=5\n"}])
        );
        assert!(!first.to_string().contains("base=74"));
        answer(socket, json!({"read":[1],"note":"add five"}));
        let (socket, last) = analyst(&f, &mut child);
        assert_eq!(last["rounds_left"], 1);
        assert_eq!(last["note"], "add five");
        assert_eq!(last["sources"], index["sources"]);
        assert_eq!(
            last["new_untrusted_evidence"],
            json!([{"id":1,"content":"2: base=74\n"}])
        );
        assert!(!last.to_string().contains("fee=5"));
        assert!(
            last["instruction"]
                .as_str()
                .unwrap()
                .contains("No more reads")
        );
        let brief = json!({"conclusion":"total 79","evidence":[FILE],"risks":[],"remaining":[]});
        answer(socket, brief.clone());
        let (parent, body) = next(&f.listener, &mut child);
        let result: Value = serde_json::from_str(output(&body, "investigate")).unwrap();
        assert_eq!(result["results"][0]["review"], brief);
        assert_eq!(result["results"][0]["state"], "review");
        let name = result["fleet"].as_str().unwrap();
        if case != "unreviewed" {
            let accepted = fleet_result(root, &["review", name, "1", "1", "accept"]);
            assert_eq!(accepted["complete"], true);
        }
        let before = fleet_result(root, &["status", name]);
        assert_eq!(before["budget"]["settled"], 1);
        assert_eq!(before["origin"]["rounds"], 3);
        if case != "duplicate" {
            args["reuse"] = json!(name);
        }
        if case == "changed_task" {
            args["tasks"] = json!([SECOND]);
        }
        delegate(parent, "again", args);
        let (socket, body) = next(&f.listener, &mut child);
        let text = output(&body, "again");
        if case == "hit" {
            let cached: Value = serde_json::from_str(text).unwrap();
            assert_eq!(cached["fleet"], name);
            assert_eq!(cached["results"][0]["review"], brief);
            assert_eq!(cached["results"][0]["state"], "done");
        } else if case == "duplicate" {
            assert!(text.contains("Inspect existing status"), "{text}");
        } else {
            assert!(text.contains("no matching accepted result"), "{text}");
            assert!(!text.contains("total 79"));
        }
        f.finish(child, socket);
        assert_eq!(fleet_result(root, &["status", name]), before);
        let agent = &settled(root, &f, 4, 3)["agent"];
        assert_eq!(agent["recent"][0]["calls"], 3);
        assert_eq!(agent["recent"][0]["ok"], true);
        assert_eq!(
            agent["reused"].as_u64().unwrap_or(0),
            u64::from(case == "hit")
        );
        assert!(!agent.to_string().contains("total 79"));
    }
}

#[test]
fn patch_review_shares_only_identical_lines_and_keeps_each_exception() {
    let patch = (0..6).map(|id| {
        let last = if id == 5 { "exception" } else { "new" };
        format!("diff --git a/mod{id} b/mod{id}\nindex abc..de{id} 100644\n--- a/mod{id}\n+++ b/mod{id}\n@@ -1,2 +1,2 @@\n-old shared code\n+new shared code\n-before{id}\n+{last}{id}\n")
    }).collect::<String>();
    for review in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let args = json!({"tasks":[FIRST],"context":patch,"review":review});
        let (f, mut child) = start(root, policy(), args);
        let (socket, input) = analyst(&f, &mut child);
        let context = input["context"].as_str().unwrap();
        answer(
            socket,
            json!({"conclusion":"exception","evidence":["mod5"],"risks":[],"remaining":[]}),
        );
        let (parent, summary) = next(&f.listener, &mut child);
        f.finish(child, parent);
        settled(root, &f, 3, 1);
        assert!(output(&summary, "investigate").contains("exception"));
        if review {
            assert!(context.len() < patch.len());
            assert_eq!(context.matches("+new shared code").count(), 1);
            assert!(context.contains("+exception5"));
            for id in 0..6 {
                assert!(context.contains(&format!(
                    "file mod{id}\nindex abc..de{id} 100644\n-before{id}\n"
                )));
            }
        } else {
            assert_eq!(context, patch);
        }
    }
}

#[test]
fn shared_replacement_uses_one_sample_and_binds_every_original_file() {
    for case in [
        "pass",
        "different",
        "unseen",
        "oversize",
        "stale",
        "extra_paths",
    ] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let paths = (0..6).map(|i| format!("adapter{i}.rs")).collect::<Vec<_>>();
        for (i, path) in paths.iter().enumerate() {
            let rule = if case == "different" && i == 5 {
                "different"
            } else {
                "old shared mapping"
            };
            fs::write(root.join(path), format!("not-for-analysts {i}\n{rule}\n")).unwrap();
        }
        if case == "oversize" {
            fs::write(
                root.join(&paths[5]),
                format!(
                    "not-for-analysts 5\nold shared mapping\n{}",
                    "x".repeat(8192)
                ),
            )
            .unwrap();
        }
        let f = Fixture::task(root, policy(), true, REVIEW);
        let mut child = f.spawn_mode(Some("fleet"));
        let (socket, _) = next(&f.listener, &mut child);
        let files = paths
            .iter()
            .take(if case == "unseen" { 5 } else { 6 })
            .map(|path| json!({"path":path,"start_line":1,"end_line":2}))
            .collect::<Vec<_>>();
        respond(socket, tool_reply("read", json!({"files":files})));
        let (socket, _) = next(&f.listener, &mut child);
        delegate(
            socket,
            "template",
            json!({"tasks":[FIRST],"proposal":true,
            "evidence":[{"path":paths[0],"start_line":2,"end_line":2,"also":paths[1..]}]}),
        );
        let sent = !matches!(case, "different" | "unseen" | "oversize");
        let proposal = json!({"replacement":"new mapping"});
        if sent {
            let (socket, input) = analyst(&f, &mut child);
            let context = input["context"].as_str().unwrap();
            assert_eq!(context.matches("old shared mapping").count(), 1);
            assert!(!context.contains("adapter5.rs"));
            if case == "stale" {
                fs::write(
                    root.join(&paths[5]),
                    "changed outside range\nold shared mapping\n",
                )
                .unwrap();
            }
            answer(
                socket,
                if case == "extra_paths" {
                    json!({"replacement":"new mapping","paths":["other"]})
                } else {
                    proposal.clone()
                },
            );
        }
        let (parent, summary) = next(&f.listener, &mut child);
        assert!(
            summary["messages"].as_array().unwrap().len() > 2,
            "{case}: unexpected child request"
        );
        f.finish(child, parent);
        let result = output(&summary, "template");
        settled(root, &f, 3, u64::from(sent));
        if case == "pass" {
            let receipt: Value = serde_json::from_str(result).unwrap();
            assert_eq!(receipt["results"][0]["answer"], proposal.to_string());
            let status = fleet_result(root, &["status", receipt["fleet"].as_str().unwrap()]);
            assert_eq!(status["origin"]["sources"][0]["also"], json!(paths[1..]));
        } else {
            assert!(!result.contains("new mapping"), "{result}");
        }
        assert!(!workspace_store(root).join("patches").exists());
        assert!(
            fs::read_to_string(root.join(&paths[0]))
                .unwrap()
                .contains("old shared mapping")
        );
    }
}

#[test]
fn proposal_is_advice_only_with_one_metered_chance_to_correct_scope() {
    for case in ["one_shot", "corrected", "invalid", "read_after_correction"] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let mut args = inquiry();
        args["proposal"] = json!(true);
        let rounds = match case {
            "one_shot" => 1,
            "read_after_correction" => 4,
            _ => 3,
        };
        let mut config = policy();
        config["analysis"]["rounds"] = json!(4);
        args["rounds"] = json!(rounds);
        let (f, mut child) = start(root, config, args.clone());
        let (mut socket, _) = analyst(&f, &mut child);
        if rounds > 1 {
            let ids = if rounds == 4 { vec![1] } else { vec![1, 2] };
            answer(socket, json!({"read":ids}));
            let (request, input) = analyst(&f, &mut child);
            assert_eq!(
                input["new_untrusted_evidence"].as_array().unwrap().len(),
                ids.len()
            );
            answer(request, json!({"files":{"other.txt":"not authorized"}}));
            let (correct, correction) = analyst(&f, &mut child);
            assert_eq!(correction["rounds_left"], rounds - 2);
            assert!(
                correction["instruction"]
                    .as_str()
                    .unwrap()
                    .contains("corrected")
            );
            assert!(!correction.to_string().contains("other.txt"));
            socket = correct;
        }
        let proposal = json!({"files":{(FILE):"base=75\nfee=5\n"}});
        answer(
            socket,
            match case {
                "invalid" => json!({"files":{}}),
                "read_after_correction" => json!({"read":[2]}),
                _ => proposal.clone(),
            },
        );
        let (parent, summary) = next(&f.listener, &mut child);
        f.finish(child, parent);
        let text = output(&summary, "investigate");
        let calls = rounds.min(3);
        let agent = &settled(root, &f, 3, calls)["agent"];
        assert_eq!(agent["recent"][0]["calls"], calls);
        if matches!(case, "invalid" | "read_after_correction") {
            assert!(text.contains("interrupted or invalid reply"));
            assert_eq!(agent["reason"], "parent_takeover");
        } else {
            let result: Value = serde_json::from_str(text).unwrap();
            assert_eq!(result["results"][0]["answer"], proposal.to_string());
            let name = result["fleet"].as_str().unwrap();
            let state = fleet_result(root, &["status", name]);
            assert_eq!(state["state"], json!({"review":1}));
            assert_eq!(state["origin"]["proposal"], true);
            assert_eq!(state["origin"]["parent"], "demo");
            assert!(state["origin"]["goal"]["goal_id"].is_string());
            assert_eq!(state["origin"]["sources"], args["evidence"]);
            assert!(state["origin"]["evidence_proof"].is_string());
            assert!(state["origin"]["reuse_key"].is_null());
        }
        assert!(!text.contains("other.txt"));
        assert_eq!(fs::read_to_string(root.join(FILE)).unwrap(), SOURCE);
        assert!(!root.join("other.txt").exists());
    }
}

#[test]
fn invalid_or_unauthorized_requests_never_create_a_graph_or_send_child_input() {
    for (field, value, reason) in [
        ("rounds", json!(4), "$.rounds maximum is 3"),
        ("background", json!(true), "one foreground task"),
        ("tasks", json!([FIRST, SECOND]), "one foreground task"),
        ("evidence", json!([]), "one foreground task"),
        ("reuse", json!("bad"), "accepted foreground fleet"),
        (
            "reuse",
            json!(format!("auto-{}", "a".repeat(32))),
            "missing accepted fleet",
        ),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let mut args = inquiry();
        args[field] = value;
        let (f, mut child) = start(dir.path(), policy(), args);
        let (parent, body) = next(&f.listener, &mut child);
        f.finish(child, parent);
        let error = output(&body, "investigate");
        assert!(error.contains(reason), "{field}: {error}");
        settled(dir.path(), &f, 3, 0);
    }
}

#[test]
fn admission_reserves_the_maximum_number_of_rounds_and_parent_synthesis() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = policy();
    config["global"]["requests"] = json!(5);
    let (f, mut child) = start(dir.path(), config, inquiry());
    let (parent, body) = next(&f.listener, &mut child);
    f.finish(child, parent);
    let error = output(&body, "investigate");
    assert!(error.contains("request budget exhausted"), "{error}");
    settled(dir.path(), &f, 3, 0);
}

#[test]
fn every_follow_up_requires_fresh_evidence_policy_budget_and_a_new_source() {
    for case in [
        "empty",
        "repeated",
        "outside",
        "blank_question",
        "oversize_question",
        "blank_search",
        "oversize_search",
        "duplicate_page",
        "revoked_checkpoint",
        "note",
        "early_final",
        "exhausted",
        "context",
        "goal",
        "evidence",
        "revoked",
        "ledger",
    ] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let mut config = policy();
        if case == "ledger" {
            config["ledger"]["graph"]["requests"] = json!(2);
        }
        if case == "context" {
            config["context_tokens"] = json!(1500);
        }
        let mut args = inquiry();
        if case == "exhausted" {
            args["rounds"] = json!(2);
        }
        let (f, mut child) = start(root, config.clone(), args);
        let (socket, _) = analyst(&f, &mut child);
        match case {
            "revoked_checkpoint" => {
                let path = fs::read_dir(workspace_store(root).join("fleets"))
                    .unwrap()
                    .map(|e| e.unwrap().path())
                    .find(|p| p.extension().is_some_and(|e| e == "sqlite"))
                    .unwrap();
                fleet_result(
                    root,
                    &["cancel", path.file_stem().unwrap().to_str().unwrap()],
                );
            }
            "goal" => {
                let path = workspace_store(root).join("goals/demo.json");
                let mut goal: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
                goal["constraints"] = json!(["new requirement"]);
                fs::write(path, goal.to_string()).unwrap();
            }
            "evidence" => fs::write(root.join(FILE), "new version").unwrap(),
            "revoked" => {
                config["global"]["delegate"] = json!(false);
                fs::write(root.join(".app/config/fleet.json"), config.to_string()).unwrap();
            }
            _ => {}
        }
        let query = match case {
            "empty" => json!({"read":[]}),
            "blank_question" => json!({"question":" "}),
            "oversize_question" => json!({"question":"x".repeat(513)}),
            "blank_search" => json!({"read":[1],"search":" "}),
            "oversize_search" => json!({"read":[1],"search":"x".repeat(129)}),
            "duplicate_page" => json!({"read":[1,1]}),
            "outside" => json!({"read":[3]}),
            "note" => json!({"read":[1],"note":"x".repeat(513)}),
            "context" => json!({"read":[1],"note":"x".repeat(512)}),
            "early_final" => json!({"answer":"blind guess"}),
            _ => json!({"read":[1]}),
        };
        answer(socket, query);
        let mut calls = 1;
        if matches!(case, "repeated" | "exhausted") {
            let (socket, _) = analyst(&f, &mut child);
            let id = if case == "repeated" { 1 } else { 2 };
            answer(socket, json!({"read":[id]}));
            calls += 1;
        }
        let (parent, summary) = next(&f.listener, &mut child);
        assert!(summary["messages"].to_string().contains(PRIVATE), "{case}");
        f.finish(child, parent);
        assert!(!summary["tools"].to_string().contains(TOOL));
        let text = output(&summary, "investigate");
        assert!(
            text.contains("Do not replay") && !text.contains("blind guess"),
            "{case}: {text}"
        );
        let agent = &settled(root, &f, 3, calls)["agent"];
        assert_eq!(agent["reason"], "parent_takeover");
        let observation = &agent["recent"][0];
        assert_eq!(observation["calls"], calls);
        assert_eq!(observation["ok"], false);
        let state = fleet_result(root, &["status", observation["fleet"].as_str().unwrap()]);
        assert_eq!(state["state"], json!({"unknown":1}));
    }
}

#[test]
fn lost_follow_up_receipt_keeps_exactly_one_hold_without_replay() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let (f, mut child) = start(root, policy(), inquiry());
    let (socket, _) = analyst(&f, &mut child);
    answer(socket, json!({"read":[1]}));
    let (socket, _) = analyst(&f, &mut child);
    drop(socket);
    stopped_locally(&f.listener, child);
    f.check_goal(4, 3);
    let data = report(root);
    let recent = &data["agent"]["recent"][0];
    assert_eq!(recent["calls"], 2);
    assert_eq!(recent["ok"], false);
    let name = recent["fleet"].as_str().unwrap();
    let totals = ledger::totals(&workspace_store(root), name)
        .unwrap()
        .unwrap();
    assert_eq!(
        (totals.requests, totals.confirmed_micros, totals.pending),
        (2, 189, 1)
    );
    assert_eq!(recent["quote_micros"], totals.pending_micros);
    let usage = &data["usage"]["resources"];
    assert_eq!(usage["requests"], 4);
    assert_eq!(usage["unpriced_requests"], 1);
    assert_eq!(usage["delegate"]["requests"], 2);
    assert_eq!(usage["delegate"]["pending"], 1);
    assert_eq!(usage["delegate"]["reserved_micros"], totals.pending_micros);
    assert_eq!(
        fleet_result(root, &["status", name])["budget"]["unconfirmed"],
        1
    );
}

#[test]
fn auto_compares_saved_time_with_the_whole_wave_but_manual_parallel_is_explicit() {
    for (mode, price) in [("auto", 1), ("auto", 1_000_000), ("parallel", 1)] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let mut config = policy();
        config["analysis"]["micros_per_second"] = json!(price);
        let f = Fixture::task(root, config, true, REVIEW);
        let mut child = f.spawn_mode(Some(mode));
        let (parent, _) = next(&f.listener, &mut child);
        if mode == "parallel" {
            fs::write(workspace_store(root).join("fleet-timing.json"), "invalid").unwrap();
        }
        respond(parent, tool_reply(TOOL, json!({"tasks":[FIRST,SECOND]})));
        let mut workers = 0;
        let (parent, summary) = loop {
            let (socket, body) = next(&f.listener, &mut child);
            if body["messages"].to_string().contains(PRIVATE) {
                break (socket, body);
            }
            workers += 1;
            assert!(workers <= 2);
            respond(socket, final_reply());
        };
        f.finish(child, parent);
        let agent = &settled(root, &f, 2, workers)["agent"];
        if workers == 0 {
            assert_eq!(mode, "auto");
            assert_eq!(agent["reason"], "cost_tradeoff");
            assert!(!summary["tools"].to_string().contains(TOOL));
            assert!(tool_output(&summary).contains("Parallel gain does not cover"));
            let score = &agent["recent"][0];
            // Memory pressure can reduce live capacity to one lane.
            assert!(price == 1 || score["lanes"] == 1);
            assert_eq!(score["value_micros"], 0);
        } else {
            assert_eq!(workers, 2);
            let name = agent["recent"][0]["fleet"].as_str().unwrap();
            let state = fleet_result(root, &["status", name]);
            let score = &state["origin"]["tradeoff"];
            if mode == "auto" {
                assert_eq!(price, 1_000_000);
                assert_eq!(score["saved_ms"], 990);
                assert_eq!(score["value_micros"], 990_000);
                let quoted: u64 = agent["recent"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|r| r["quote_micros"].as_u64().unwrap())
                    .sum();
                assert_eq!(score["quote_micros"], quoted);
                assert!(quoted < 990_000);
            } else {
                assert!(score.is_null());
            }
        }
    }
}
