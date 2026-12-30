use super::*;

fn inspected_turn(root: &Path, base: &str, task: &str, mode: &str) -> Vec<Value> {
    let out = inspected_output(root, base, task, mode);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{stderr}");
    let samples: Vec<_> = dashboard_samples(&stderr).collect();
    assert!(samples.iter().any(|s| s["stage"] == "metrics.turn"));
    samples
        .into_iter()
        .filter(|s| s["stage"] == "debug.fold")
        .collect()
}

fn inspected_output(root: &Path, base: &str, task: &str, mode: &str) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_i"));
    support::isolate(&mut command, root);
    command
        .arg("-C")
        .arg(root)
        .arg("--config")
        .arg(root.join("api.json"))
        .arg("--session")
        .arg(root.join("session.json"))
        .args(["--base-url", base, "--model", "test-model", task])
        .env_remove("I_FREEHAND")
        .env("I_APPROVAL_TOKEN", "test-channel")
        .env("I_CONSOLE_NET", mode)
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

#[test]
fn dashboard_history_matches_the_provider_only_after_a_fold_or_unfold_commits() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let manifest = root.join("lean.json");
    fs::write(&manifest, r#"{"harness":"lean","tools":[]}"#).unwrap();
    fs::write(
        root.join("api.json"),
        json!({"plugins":manifest,"network_retries":0}).to_string(),
    )
    .unwrap();
    let proof = "proof_for_the_model_only";
    fs::write(root.join("note.txt"), proof.repeat(48)).unwrap();
    let call = |id: &str, args| {
        let mut reply = tool_reply("context_history", args);
        reply["choices"][0]["message"]["tool_calls"][0]["id"] = json!(id);
        (200, reply)
    };
    let fold = json!({"action":"fold","batch":2,"note":"recorded proof"});
    let (base, worker) = server(vec![
        (
            200,
            tool_reply("read", json!({"files":[{"path":"note.txt"}]})),
        ),
        call(
            "preview",
            json!({"action":"batch","preview":true,"operations":[fold]}),
        ),
        call(
            "invalid",
            json!({"action":"batch","operations":[fold,{"action":"unfold","batch":999}]}),
        ),
        call("accept", json!({"action":"batch","operations":[fold]})),
        call("inspect", json!({"action":"list","limit":4})),
        call("restore", json!({"action":"unfold","batch":2})),
        (200, final_reply()),
    ]);
    let frames = inspected_turn(root, &base, "inspect_fixture", "debug");
    let requests = worker.join().unwrap();
    assert_eq!(requests.len(), 7);
    let view = |i: usize| requests[i]["messages"].as_array().unwrap();
    let last = |i| view(i).last().unwrap()["content"].as_str().unwrap();
    assert!(last(2).contains("\"preview\":true"), "{}", last(2));
    assert!(last(3).contains("operation 2"), "{}", last(3));
    for i in [1, 2, 3, 6] {
        assert_eq!(view(i)[3], view(1)[3]);
        assert!(view(i)[3]["content"].as_str().unwrap().contains(proof));
    }
    for i in [4, 5] {
        assert!(
            view(i)[3]["content"]
                .as_str()
                .unwrap()
                .contains("[Folded tool batch 2")
        );
        assert!(!requests[i].to_string().contains(proof));
    }
    assert_eq!(frames.len(), 2);
    for (frame, i) in frames.iter().zip([4, 6]) {
        let trace = &frame["body"];
        assert_eq!(trace["event"], "history");
        assert_eq!(trace["tail"], 0);
        // The current context_history call and result are appended as a pair
        // only after projection. The system instruction is not an editable item.
        let history = &view(i - 1)[1..];
        assert_eq!(view(i).len(), history.len() + 3);
        assert_eq!(trace["retained"], history.len() - 1);
        for side in ["before", "after"] {
            let rows = trace[side]["rows"].as_array().unwrap();
            assert_eq!(rows.len(), history.len());
            assert_eq!(rows[2][1], "tool");
            for (j, row) in rows.iter().enumerate() {
                assert_eq!(row[3], if j == 2 { 0 } else { j + 1 });
                assert_eq!(history[j] == view(i)[j + 1], j != 2);
            }
        }
        for private in [proof, "inspect_fixture", "recorded proof", "note.txt"] {
            assert!(!trace.to_string().contains(private));
        }
    }
    let size = |i: usize, side: &str| frames[i]["body"][side]["rows"][2][2].as_u64().unwrap();
    assert!(size(0, "before") > size(0, "after"));
    assert_eq!(size(0, "before"), size(1, "after"));
    assert_eq!(size(0, "after"), size(1, "before"));
    let saved = i_session::session_log::read(&root.join("session.json")).unwrap();
    assert!(saved["messages"][3].to_string().contains(proof));
}

#[test]
fn dashboard_tracks_effective_automatic_folds_and_only_committed_summaries() {
    for (profile, success) in [("budget", true), ("compact", true), ("compact", false)] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let session = seed_history(root);
        fs::write(root.join("api.json"), json!({
            "network_retries":0, "plugins":profile_manifest(root,profile), "budget":test_budget("omit")
        }).to_string()).unwrap();
        let replies = match (profile, success) {
            ("budget", _) => vec![(200, final_reply())],
            (_, true) => vec![
                (200, answer("chat", "local_mock_summary")),
                (200, final_reply()),
            ],
            (_, false) => vec![(200, answer("chat", &"not_smaller".repeat(5000)))],
        };
        let (base, worker) = server(replies);
        let out = inspected_output(root, &base, "continue", "debug");
        let stderr = String::from_utf8_lossy(&out.stderr);
        let frames: Vec<_> = dashboard_samples(&stderr)
            .filter(|s| s["stage"] == "debug.fold")
            .collect();
        let sent = worker.join().unwrap();
        let saved = i_session::session_log::read(&session).unwrap();
        let summary = profile == "compact";
        assert_eq!(out.status.success(), success, "{:?}", out.status);
        assert_eq!(sent.len(), if summary && success { 2 } else { 1 });
        assert_eq!(
            session.with_extension("precompact.json").exists(),
            summary && success
        );
        if !success {
            assert!(
                stderr.contains("compaction did not reduce estimated tokens")
                    || stderr.contains("compacted history still exceeds context budget")
            );
            assert!(frames.is_empty());
            assert_eq!(saved["messages"][3]["tool_call_id"], "old_call");
            assert!(!saved.to_string().contains("not_smaller"));
            continue;
        }
        assert_eq!(frames.len(), 1);
        let trace = &frames[0]["body"];
        assert_eq!(trace["event"], if summary { "summary" } else { "fold" });
        assert_eq!(trace["before"]["total"], 7);
        let request = &sent.last().unwrap()["messages"];
        assert_eq!(
            trace["after"]["total"],
            request.as_array().unwrap().len() - 1
        );
        assert_eq!(trace["tail"], 0);
        assert_eq!(trace["retained"], if summary { 4 } else { 5 });
        let before = &trace["before"]["rows"];
        let after = &trace["after"]["rows"];
        assert_eq!(before[1][1], "call");
        assert_eq!(before[2][1], "tool");
        assert_eq!(before[1][3], 0);
        assert_eq!(before[2][3], 0);
        let replacement = usize::from(!summary);
        assert_eq!(after[replacement][3], 0);
        for old in 4..=7 {
            let new = old - 2 + replacement;
            assert_eq!(before[old - 1][3], new);
            assert_eq!(after[new - 1][3], old);
            assert_eq!(before[old - 1][2], after[new - 1][2]);
        }
        assert!(!request.to_string().contains("old output"));
        assert!(request.to_string().contains(if summary {
            "local_mock_summary"
        } else {
            "[Folded tool batch 2"
        }));
        for private in [
            "local_mock_summary",
            "old_call",
            "old output",
            "old goal",
            "continue",
        ] {
            assert!(!trace.to_string().contains(private));
        }
    }
}

#[test]
fn dashboard_only_counts_accepted_edits_and_distinguishes_the_new_turn() {
    for (mode, oversized) in [("debug", false), ("debug", true), ("1", false)] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::write(
            root.join("api.json"),
            json!({"budget":{"context_window":40000}}).to_string(),
        )
        .unwrap();
        let (base, worker) = server(vec![(200, final_reply()), (200, final_reply())]);
        assert!(inspected_turn(root, &base, "keep_this_user", mode).is_empty());
        let file = root.join("session.json.context/transcript.json");
        let mut edited: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        let before = edited["items"].clone();
        assert_eq!(before.as_array().unwrap().len(), 2);
        edited["items"][1]["content"] =
            json!("private_rewrite".repeat(if oversized { 30000 } else { 1 }));
        fs::write(&file, edited.to_string()).unwrap();
        let folds = inspected_turn(root, &base, "fresh_tail", mode);
        let requests = worker.join().unwrap();
        assert_eq!(requests.len(), 2);
        let sent = &requests[1]["messages"];
        // Local provenance contributes to working-copy bytes but never goes to the provider.
        assert_eq!(sent[1], json!({"role":"user","content":"keep_this_user"}));
        assert_eq!(sent[3], json!({"role":"user","content":"fresh_tail"}));
        if oversized {
            assert_eq!(sent[2]["content"], before[1]["content"]);
            assert!(sent.to_string().contains("rejected your transcript edit"));
            assert!(!sent.to_string().contains("private_rewrite"));
            assert!(folds.is_empty());
            continue;
        }
        assert_eq!(sent[2]["content"], "private_rewrite");
        if mode != "debug" {
            assert!(folds.is_empty());
            continue;
        }
        assert_eq!(folds.len(), 1);
        let trace = &folds[0]["body"];
        assert_eq!(trace["event"], "edit");
        assert_eq!(trace["tail"], 1);
        assert_eq!(trace["retained"], 1);
        assert_eq!(trace["before"]["total"], 2);
        assert_eq!(trace["after"]["total"], 3);
        assert_eq!(trace["before"]["rows"][0][3], 1);
        assert_eq!(trace["before"]["rows"][1][3], 0);
        let accepted: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        for (i, label) in ["user", "reply", "user"].iter().enumerate() {
            let item = &accepted["items"][i];
            assert_eq!(item["role"], sent[i + 1]["role"]);
            assert_eq!(item["content"], sent[i + 1]["content"]);
            assert_eq!(
                trace["after"]["rows"][i],
                json!([i + 1, label, item.to_string().len(), usize::from(i == 0)])
            );
            assert!(
                !folds[0]
                    .to_string()
                    .contains(item["content"].as_str().unwrap())
            );
        }
    }
}

#[test]
fn bound_replacement_compactor_can_return_local_summary_without_model_summary_call() {
    let dir = tempfile::tempdir().unwrap();
    let session = seed_history(dir.path());
    let script = dir.path().join("replacement.py");
    fs::write(
        &script,
        support::python(
            r#"import json,sys,os
from pathlib import Path
e=json.load(sys.stdin);d=e['data'];event=e['event'];root=Path(e['workspace'])
with (root/'replacement.log').open('a') as f: f.write(json.dumps([event,os.getpid()])+'\n')
if event=='compact_plan':
    d['cut']=4;d['state']={'chosen':'replacement'}
if event=='before_compact':
    assert d['state']['chosen']=='replacement'
    assert d['cut']==4 and len(d['messages'])==3
    d['summary']='LOCAL REPLACEMENT SUMMARY';d['retained_images']=[];d['state']['prepared']=True
if event=='after_compact':
    assert d['state']['prepared'];d['summary']+=' [custom postprocessing]'
json.dump(d,sys.stdout)
"#,
        ),
    )
    .unwrap();
    let python = Command::new("python3")
        .args(["-c", "import sys; print(sys.executable)"])
        .output()
        .unwrap();
    assert!(python.status.success());
    let python = String::from_utf8(python.stdout).unwrap().trim().to_owned();
    let settings = dir.path().join(".app/config");
    fs::create_dir_all(&settings).unwrap();
    fs::write(
        settings.join("bindings.json"),
        json!({"compact":{"exec":[python,script]}}).to_string(),
    )
    .unwrap();
    let mut command = plugin_command();
    support::isolate(&mut command, dir.path());
    let manifest = command.args(["manifest", "compact"]).output().unwrap();
    assert!(
        manifest.status.success(),
        "{}",
        String::from_utf8_lossy(&manifest.stderr)
    );
    fs::write(dir.path().join("hooks.json"), manifest.stdout).unwrap();
    let config = dir.path().join("api.json");
    fs::write(
        &config,
        json!({"network_retries":0,"plugins":"hooks.json","budget":test_budget("omit")})
            .to_string(),
    )
    .unwrap();
    let (base, worker) = server(vec![(200, final_reply())]);
    let result = run(
        dir.path(),
        &base,
        &[
            "--config",
            config.to_str().unwrap(),
            "--session",
            session.to_str().unwrap(),
            "continue",
        ],
    );
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let requests = worker.join().unwrap();
    assert_eq!(requests.len(), 1);
    assert!(requests[0].get("tools").is_some());
    assert!(
        requests[0]
            .to_string()
            .contains("LOCAL REPLACEMENT SUMMARY [custom postprocessing]")
    );
    assert!(!requests[0].to_string().contains("data:image"));
    let saved = i_session::session_log::read(&session).unwrap();
    let backup: Value =
        serde_json::from_slice(&fs::read(session.with_extension("precompact.json")).unwrap())
            .unwrap();
    assert_eq!(saved["messages"][0], backup["messages"][0]);
    assert_eq!(requests[0]["messages"][0], backup["messages"][0]);
    assert_eq!(backup["messages"][3]["tool_call_id"], "old_call");
    let events: Vec<Value> = fs::read_to_string(dir.path().join("replacement.log"))
        .unwrap()
        .lines()
        .map(|s| serde_json::from_str(s).unwrap())
        .collect();
    assert_eq!(
        events
            .iter()
            .map(|v| v[0].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["compact_plan", "before_compact", "after_compact"]
    );
    assert!(
        events.iter().all(|v| v[1] == events[0][1]),
        "replacement worker should be reused"
    );
}

#[test]
fn replacement_failures_and_invalid_candidates_never_fall_back_or_commit() {
    for mode in [
        "zero",
        "outside",
        "tool",
        "string",
        "empty",
        "object",
        "expand",
        "over_budget",
        "fail",
        "missingbaseline",
        "unknownfits",
    ] {
        let dir = tempfile::tempdir().unwrap();
        let session = seed_history(dir.path());
        let script = format!(
            r#"import json,sys
from pathlib import Path
e=json.load(sys.stdin);d=e['data'];mode={mode:?}
if e['event']=='context_budget':
    if mode=='missingbaseline': d.pop('content_estimate_tokens',None)
    if mode=='unknownfits': d.pop('fits',None)
if e['event']=='compact_plan': d['cut']={{'zero':0,'outside':999,'tool':3,'string':'4'}}.get(mode,4)
if e['event']=='before_compact':
    if mode=='fail': raise RuntimeError('replacement failed, do not retry')
    d['summary']={{'empty':'','object':{{'tool_calls':[{{'name':'write'}}]}},'expand':'x'*20000,'over_budget':'x'*50000}}.get(mode,'local')
json.dump(d,sys.stdout)
"#
        );
        fs::write(dir.path().join("replacement.py"), support::python(&script)).unwrap();
        let hooks = json!([{"events":["context_budget","before_request"],"exec":[plugin_binary(),"--runtime","budget"]},
            {"events":["context_budget","compact_plan","before_compact","after_compact"],"exec":["python3","replacement.py"]}]);
        fs::write(
            dir.path().join("hooks.json"),
            json!({"tools":[],"hooks":hooks}).to_string(),
        )
        .unwrap();
        let config = dir.path().join("api.json");
        fs::write(
            &config,
            json!({"network_retries":0,"plugins":"hooks.json","budget":test_budget("omit")})
                .to_string(),
        )
        .unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let result = run(
            dir.path(),
            &format!("http://{}/v1", listener.local_addr().unwrap()),
            &[
                "--config",
                config.to_str().unwrap(),
                "--session",
                session.to_str().unwrap(),
                "continue",
            ],
        );
        assert!(!result.status.success(), "{mode}");
        let error = String::from_utf8_lossy(&result.stderr);
        let expected = match mode {
            "zero" | "outside" => "invalid compaction cut",
            "tool" => "splits tool batch",
            "string" => "cut",
            "empty" => "empty compaction summary",
            "object" => "summary",
            "expand" => "did not reduce",
            "over_budget" => "still exceeds",
            "fail" => "replacement failed",
            "missingbaseline" => "missing compaction baseline",
            "unknownfits" => "valid context_budget output",
            _ => unreachable!(),
        };
        assert!(error.contains(expected), "{mode}: {error}");
        assert!(
            matches!(listener.accept(),Err(e) if e.kind()==std::io::ErrorKind::WouldBlock),
            "unexpected HTTP in {mode}"
        );
        assert!(!session.with_extension("precompact.json").exists());
        let saved = i_session::session_log::read(&session).unwrap();
        assert_eq!(saved["messages"][3]["tool_call_id"], "old_call");
        assert!(saved.to_string().contains("data:image/png"));
        assert_eq!(
            saved["messages"].as_array().unwrap().last().unwrap()["content"],
            "continue"
        );
    }
}

#[test]
fn budget_without_compactor_folds_without_rewriting_history_or_calling_a_summary() {
    let dir = tempfile::tempdir().unwrap();
    let session = seed_history(dir.path());
    let config = dir.path().join("api.json");
    fs::write(
        &config,
        json!({"plugins":profile_manifest(dir.path(),"budget"),"budget":test_budget("omit")})
            .to_string(),
    )
    .unwrap();
    let (base, worker) = server(vec![(200, final_reply())]);
    let result = run(
        dir.path(),
        &base,
        &[
            "--config",
            config.to_str().unwrap(),
            "--session",
            session.to_str().unwrap(),
            "continue",
        ],
    );
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let requests = worker.join().unwrap();
    assert!(requests[0].get("tools").is_some());
    assert!(requests[0].to_string().contains("[Folded tool batch 2"));
    assert!(!requests[0].to_string().contains("old output"));
    assert!(!session.with_extension("precompact.json").exists());
    let saved = i_session::session_log::read(&session).unwrap();
    assert_eq!(saved["messages"][3]["tool_call_id"], "old_call");
    assert!(
        saved["messages"][3]["content"]
            .as_str()
            .unwrap()
            .contains("old output")
    );
    assert_eq!(saved["context_folds"]["2"]["ids"], json!(["old_call"]));
}
