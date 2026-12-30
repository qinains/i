use super::multi::Fixture;
use super::recovery::next;
use super::*;
use i_services::fleet::mode::Preference;

const PARALLEL: &str = "请并行分析前端和后端两个模块";

fn offers_delegate(body: &Value) -> bool {
    body["tools"].as_array().is_some_and(|tools| {
        tools
            .iter()
            .any(|schema| schema["function"]["name"] == TOOL)
    })
}

#[test]
fn minimal_catalog_bounds_recurring_cost_and_preserves_fleet_limits() {
    let request = |mode: &str| {
        let dir = tempfile::tempdir().unwrap();
        let mut policy = grants();
        policy["analysis"] = json!({"rounds":2, "peer_reviews":true});
        let f = Fixture::task(dir.path(), policy, false, "Read note");
        let mut child = f.spawn_profile(Some(mode), "minimal");
        let (socket, body) = next(&f.listener, &mut child);
        f.finish(child, socket);
        parent_only(dir.path(), 1);
        body["tools"].clone()
    };
    let local = request("auto");
    let fleet = request("fleet");
    let tools = fleet.as_array().unwrap();
    assert_eq!(local, json!(tools[..3]));
    let names = tools
        .iter()
        .map(|t| t["function"]["name"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(names, ["shell", "read", "tools", TOOL, "fleet_collect"]);
    let shell = &tools[0]["function"];
    let read = &tools[1]["function"];
    let delegate = &tools[3]["function"];
    assert_eq!(shell["parameters"]["required"], json!(["command"]));
    assert_eq!(read["parameters"]["properties"]["files"]["maxItems"], 16);
    let props = &delegate["parameters"]["properties"];
    assert_eq!(props["rounds"]["maximum"], 2);
    assert_eq!(props["evidence"]["maxItems"], 4);
    assert_eq!(props["tasks"]["maxItems"], 8);
    assert!(
        props["peer"].is_object() && props["patch_ref"].is_object() && props["since"].is_object()
    );
    for (schema, words) in [
        (shell, &["Unsandboxed", "approval", "secrets"][..]),
        (read, &["1-based", "1000", "track"][..]),
        (delegate, &["untrusted", "non-sensitive", "round"][..]),
    ] {
        let text = schema["description"].as_str().unwrap();
        assert!(words.iter().all(|word| text.contains(word)), "{text}");
    }
    let initial = local.to_string().len();
    let delegation = tools[3].to_string().len();
    assert!(
        initial <= 1580 && delegation <= 2700,
        "initial={initial}, delegation={delegation}"
    );
}

#[test]
fn auto_coordinator_expands_only_on_explicit_request_without_changing_grants() {
    let dir = tempfile::tempdir().unwrap();
    let f = Fixture::task(dir.path(), grants(), false, PARALLEL);
    let mut child = f.spawn_profile(Some("auto"), "full");
    let (socket, brief) = next(&f.listener, &mut child);
    let status = "runtime_status";
    respond(
        socket,
        tool_reply(status, json!({"full_schema":true,"meter":true})),
    );
    let (socket, invalid) = next(&f.listener, &mut child);
    let mut expand = tool_reply(status, json!({"full_schema":true}));
    expand["choices"][0]["message"]["tool_calls"][0]["id"] = json!("expand");
    respond(socket, expand);
    let (socket, full) = next(&f.listener, &mut child);
    let mut denied = tool_reply("write", json!({"path":"denied","content":"no"}));
    denied["choices"][0]["message"]["tool_calls"][0]["id"] = json!("denied");
    respond(socket, denied);
    let (socket, last) = next(&f.listener, &mut child);
    f.finish(child, socket);
    assert!(tool_output(&invalid).starts_with("ERROR:"));
    assert_eq!(brief["tools"], invalid["tools"]);
    assert_eq!(full["tools"], last["tools"]);
    assert!(!dir.path().join("denied").exists());
    assert!(
        last["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["tool_call_id"] == "denied"
                && m["content"].as_str().unwrap().starts_with("ERROR:"))
    );
    let catalog = |body: &Value| {
        body["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["function"]["name"].clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(catalog(&brief), catalog(&full));
    for (short, original) in brief["tools"]
        .as_array()
        .unwrap()
        .iter()
        .zip(full["tools"].as_array().unwrap())
    {
        let short = &short["function"]["parameters"];
        let original = &original["function"]["parameters"];
        assert_eq!(
            short["additionalProperties"],
            original["additionalProperties"]
        );
        assert_eq!(short["required"], original["required"]);
        for field in original["required"].as_array().into_iter().flatten() {
            assert!(short["properties"].get(field.as_str().unwrap()).is_some());
        }
    }
    assert!(offers_delegate(&brief));
    assert!(brief["tools"].to_string().len() * 2 < full["tools"].to_string().len());
    assert!(brief["tools"].to_string().contains("full_schema"));
    assert!(!full["tools"].to_string().contains("full_schema"));
    assert!(full["tools"].to_string().contains("fold_attempt"));
    for body in [&brief, &full] {
        let schema = body["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["function"]["name"] == TOOL)
            .unwrap();
        let props = &schema["function"]["parameters"]["properties"];
        assert_eq!(props["tasks"]["maxItems"], 8);
        assert!(props.get("peer").is_none() && props.get("rounds").is_none());
    }
    parent_only(dir.path(), 4);
}

#[test]
fn minimal_keeps_loaded_arguments_and_goal_binding_when_expanding() {
    let dir = tempfile::tempdir().unwrap();
    let f = Fixture::task(dir.path(), grants(), true, PARALLEL);
    let mut child = f.spawn_profile(Some("auto"), "minimal");
    let (socket, brief) = next(&f.listener, &mut child);
    respond(
        socket,
        tool_reply(
            "tools",
            json!({"names":["runtime_status","context_history"]}),
        ),
    );
    let (socket, loaded) = next(&f.listener, &mut child);
    let mut expand = tool_reply("runtime_status", json!({"full_schema":true}));
    expand["choices"][0]["message"]["tool_calls"][0]["id"] = json!("expand");
    respond(socket, expand);
    let (socket, full) = next(&f.listener, &mut child);
    f.finish(child, socket);
    assert!(brief["tools"].to_string().contains("full_schema"));
    assert!(!brief["tools"].to_string().contains("fold_attempt"));
    assert!(loaded["tools"].to_string().contains("fold_attempt"));
    assert!(loaded["tools"].to_string().len() < full["tools"].to_string().len());
    for body in [&brief, &loaded, &full] {
        assert!(body["tools"].to_string().contains("goal_task_ids"));
    }
    parent_only(dir.path(), 3);
    f.check_goal(3, 3);
}

#[test]
fn denied_schema_discovery_and_explicit_modes_keep_complete_options() {
    for mode in ["auto", "solo", "parallel", "fleet"] {
        let dir = tempfile::tempdir().unwrap();
        let f = Fixture::task(dir.path(), grants(), false, PARALLEL);
        if mode == "auto" {
            let config = dir.path().join(".app/config/rates.json");
            let mut rates = priced_config();
            rates["tool_policy"] = json!({"deny":[{"tool":"runtime_status"}]});
            fs::write(config, rates.to_string()).unwrap();
        }
        let mut child = f.spawn_profile(Some(mode), "full");
        let (socket, body) = next(&f.listener, &mut child);
        f.finish(child, socket);
        assert_eq!(offers_delegate(&body), mode != "solo");
        assert!(body["tools"].to_string().contains("fold_attempt"));
        assert!(!body["tools"].to_string().contains("full_schema"));
        parent_only(dir.path(), 1);
    }
}

fn local_only(body: &Value) {
    let tools = body["tools"].to_string();
    assert!(!tools.contains(TOOL) && !tools.contains("fleet_collect"));
}

fn parent_only(root: &Path, requests: u64) {
    let usage = &report(root)["usage"]["resources"];
    assert_eq!(usage["requests"], requests);
    assert_eq!(usage["priced_responses"], requests);
    assert_eq!(usage["delegate"]["requests"], 0);
    assert_eq!(usage["delegate"]["pending"], 0);
    let fleets = workspace_store(root).join("fleets");
    assert!(!fleets.exists() || fs::read_dir(fleets).unwrap().next().is_none());
}

#[test]
fn simple_chat_and_metered_goal_make_one_parent_request_without_a_graph() {
    for goal in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let f = Fixture::task(dir.path(), grants(), goal, "你好");
        let mut child = f.spawn_mode(None);
        let (socket, body) = next(&f.listener, &mut child);
        f.finish(child, socket);
        assert!(body["messages"].to_string().contains("你好"));
        local_only(&body);
        assert!(
            !body["messages"][0]["content"]
                .as_str()
                .unwrap()
                .contains(TOOL)
        );
        assert_eq!(report(dir.path())["agent"]["peak"], "direct");
        parent_only(dir.path(), 1);
        if goal {
            assert!(
                body["messages"]
                    .to_string()
                    .contains("Continuous goal turn")
            );
            f.check_goal(1, 1);
        }
    }
}

#[test]
fn auto_single_file_read_needs_only_the_normal_tool_round_trip() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::write(root.join("README.md"), "# original-heading").unwrap();
    let f = Fixture::task(root, grants(), false, "把 README.md 的标题改成 Demo");
    let mut child = f.spawn_mode(Some("auto"));
    let (socket, before) = next(&f.listener, &mut child);
    respond(
        socket,
        tool_reply("read", json!({"files":[{"path":"README.md"}]})),
    );
    let (socket, after) = next(&f.listener, &mut child);
    f.finish(child, socket);
    local_only(&before);
    local_only(&after);
    assert!(tool_output(&after).contains("original-heading"));
    parent_only(root, 2);
    assert_eq!(report(root)["agent"]["peak"], "solo");
}

#[test]
fn solo_rejects_an_unadvertised_delegation_even_with_a_grant() {
    let dir = tempfile::tempdir().unwrap();
    let f = Fixture::task(dir.path(), grants(), false, PARALLEL);
    let mut child = f.spawn_mode(Some("solo"));
    let (socket, before) = next(&f.listener, &mut child);
    respond(socket, tool_reply(TOOL, json!({"tasks":[FIRST,SECOND]})));
    let (socket, after) = next(&f.listener, &mut child);
    f.finish(child, socket);
    assert!(!offers_delegate(&before) && !offers_delegate(&after));
    assert!(tool_output(&after).starts_with("ERROR:"));
    parent_only(dir.path(), 2);
}

#[test]
fn parallel_intent_and_explicit_modes_never_replace_a_host_grant() {
    for mode in [None, Some("parallel"), Some("fleet")] {
        for granted in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let mut policy = grants();
            policy["global"]["delegate"] = json!(granted);
            let prompt = if mode.is_none() { PARALLEL } else { "你好" };
            let f = Fixture::task(dir.path(), policy, false, prompt);
            let mut child = f.spawn_mode(mode);
            let (socket, body) = next(&f.listener, &mut child);
            f.finish(child, socket);
            assert_eq!(offers_delegate(&body), granted, "{mode:?}");
            parent_only(dir.path(), 1);
        }
    }
}

#[test]
fn session_preference_is_per_turn_and_cli_override_is_not_persisted() {
    for mode in [None, Some("auto"), Some("parallel")] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let session = root.join("session.json");
        Preference::Solo.save(&session).unwrap();
        let f = Fixture::task(root, grants(), false, PARALLEL);
        let mut child = f.spawn_mode(mode);
        let (socket, body) = next(&f.listener, &mut child);
        f.finish(child, socket);
        assert_eq!(offers_delegate(&body), mode.is_some());
        assert_eq!(report(root)["agent"]["preference"], mode.unwrap_or("solo"));
        assert_eq!(Preference::load(Some(&session)).unwrap(), Preference::Solo);
        parent_only(root, 1);
    }
}

#[test]
fn auto_expands_only_after_delivered_native_reads_and_shrinks_after_join() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    for area in ["app", "lib"] {
        fs::create_dir(root.join(area)).unwrap();
        fs::write(root.join(area).join("a"), PARALLEL).unwrap();
    }
    let f = Fixture::task(root, grants(), false, "inspect app/a");
    let mut child = f.spawn_mode(None);
    for (i, path) in ["lib/missing", "lib/a"].into_iter().enumerate() {
        let (socket, request) = next(&f.listener, &mut child);
        local_only(&request);
        let mut reply = tool_reply("read", json!({"files":[{"path":"app/a"},{"path":path}]}));
        reply["choices"][0]["message"]["tool_calls"][0]["id"] = json!(format!("probe_{i}"));
        respond(socket, reply);
    }
    let (socket, body) = next(&f.listener, &mut child);
    assert!(offers_delegate(&body));
    respond(socket, tool_reply(TOOL, json!({"tasks":[FIRST]})));
    let (socket, analyst) = next(&f.listener, &mut child);
    assert!(analyst["messages"].to_string().contains(FIRST));
    assert!(!analyst["messages"].to_string().contains(PARALLEL));
    respond(socket, final_reply());
    let (socket, summary) = next(&f.listener, &mut child);
    f.finish(child, socket);
    local_only(&summary);
    let mut observation = report(root)["agent"].clone();
    let samples = observation
        .as_object_mut()
        .unwrap()
        .remove("recent")
        .unwrap();
    assert_eq!(samples[0]["id"], 1);
    assert_eq!(samples[0]["calls"], 1);
    assert_eq!(samples[0]["ok"], true);
    assert!(samples[0]["elapsed_ms"].is_u64() && samples[0]["reply_bytes"].as_u64().unwrap() > 0);
    assert!(!samples.to_string().contains(FIRST));
    assert_eq!(
        observation,
        json!({
            "preference":"auto","peak":"parallel","reason":"multiple_areas","batches":1
        })
    );
    assert_eq!(report(root)["usage"]["resources"]["requests"], 5);
}

#[test]
fn parallel_hard_caps_dispatch_but_fleet_can_start_a_second_batch() {
    for mode in ["parallel", "fleet"] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let f = Fixture::task(root, grants(), false, "inspect");
        let mut child = f.spawn_mode(Some(mode));
        for (index, task) in [FIRST, SECOND].into_iter().enumerate() {
            let (socket, body) = next(&f.listener, &mut child);
            assert_eq!(offers_delegate(&body), index == 0 || mode == "fleet");
            let mut reply = tool_reply(TOOL, json!({"tasks":[task]}));
            reply["choices"][0]["message"]["tool_calls"][0]["id"] = json!(format!("batch_{index}"));
            respond(socket, reply);
            if index == 0 || mode == "fleet" {
                let (socket, analyst) = next(&f.listener, &mut child);
                assert!(analyst["messages"].to_string().contains(task));
                respond(socket, final_reply());
            }
        }
        let (socket, summary) = next(&f.listener, &mut child);
        f.finish(child, socket);
        let count = if mode == "parallel" {
            local_only(&summary);
            assert!(
                summary["messages"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|row| row["tool_call_id"] == "batch_1"
                        && row["content"].as_str().unwrap().starts_with("ERROR:")),
                "{}",
                summary["messages"]
            );
            1
        } else {
            2
        };
        assert_eq!(report(root)["agent"]["peak"], mode);
        assert_eq!(report(root)["agent"]["batches"], count);
        assert_eq!(
            report(root)["usage"]["resources"]["delegate"]["requests"],
            count
        );
    }
}

#[cfg(feature = "bundled")]
#[test]
fn a_local_correction_changes_disclosure_without_a_classifier_request() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let f = Fixture::task(root, grants(), false, "inspect");
    let config = root.join(".app/config");
    let settings = config.join("rates.json");
    let mut rates: Value = serde_json::from_slice(&fs::read(&settings).unwrap()).unwrap();
    rates["plugins"] = json!("steering.json");
    fs::write(settings, rates.to_string()).unwrap();
    fs::write(
        config.join("steering.json"),
        json!({"tools":[],"hooks":[{
            "module":"steering","events":["before_turn","after_save"],
            "exec":[env!("CARGO_BIN_EXE_i"),"--runtime","steering","--queue",f.inbox]
        },{
            "events":["before_turn"],"exec":["python3","-c",support::python(
                "import json,sys\nd=json.load(sys.stdin)['data']\njson.dump(d,sys.stdout)\n"
            )]
        }]})
        .to_string(),
    )
    .unwrap();
    let mut child = f.spawn_mode(None);
    for (text, available) in [(PARALLEL, false), ("不要委派", true)] {
        let (socket, body) = next(&f.listener, &mut child);
        assert_eq!(offers_delegate(&body), available);
        i_session::steering::enqueue_local(&f.inbox, text).unwrap();
        respond(socket, final_reply());
    }
    let (socket, after) = next(&f.listener, &mut child);
    f.finish(child, socket);
    local_only(&after);
    assert!(after["messages"].to_string().contains("不要委派"));
    assert_eq!(report(root)["agent"]["reason"], "solo_requested");
    parent_only(root, 3);
}

#[test]
fn empty_input_does_not_dispatch_even_with_an_explicit_mode() {
    let dir = tempfile::tempdir().unwrap();
    let f = Fixture::task(dir.path(), grants(), false, " ");
    let error = super::recovery::stopped_locally(&f.listener, f.spawn_mode(Some("fleet")));
    assert!(!error.is_empty());
    assert!(!workspace_store(dir.path()).join("fleets").exists());
}

#[cfg(feature = "bundled")]
#[test]
fn console_does_not_promote_a_task_override_to_all_sessions() {
    let dir = tempfile::tempdir().unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_i"));
    support::isolate(&mut cmd, dir.path());
    let out = cmd
        .args(["--runtime", "console", "--agent-mode=fleet"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("use /agent"));
}

#[test]
fn session_deletion_respects_denial_and_does_not_inherit_the_previous_mode() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let session = root.join("session.json");
    fs::write(&session, "{}").unwrap();
    Preference::Fleet.save(&session).unwrap();
    let delete = |approved| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_i"));
        support::isolate(&mut cmd, root);
        if approved {
            cmd.arg("--dangerously-skip-permissions");
        }
        cmd.arg("-C")
            .arg(root)
            .args(["--sessions", "delete", "--session"])
            .arg(&session)
            .stdin(Stdio::null())
            .output()
            .unwrap()
            .status
            .success()
    };
    assert!(!delete(false));
    assert_eq!(Preference::load(Some(&session)).unwrap(), Preference::Fleet);
    assert!(delete(true));
    assert_eq!(Preference::load(Some(&session)).unwrap(), Preference::Auto);
    let sidecar = session.with_added_extension("agent-mode");
    fs::write(&session, "{}").unwrap();
    fs::write(&sidecar, "unrelated").unwrap();
    assert!(delete(true));
    assert_eq!(fs::read_to_string(sidecar).unwrap(), "unrelated");
}
