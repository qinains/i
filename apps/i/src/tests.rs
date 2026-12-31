use super::*;
use tempfile::TempDir;

mod archive_inputs;
mod handoff;

#[test]
#[ignore = "read-only check of an explicitly selected idle session"]
fn inspect_working_set() -> Result<()> {
    let path = PathBuf::from(std::env::var("I_TEST_SESSION")?);
    let root = PathBuf::from(std::env::var("I_TEST_WORKSPACE")?);
    let writer = i_session::session_log::Writer::open_for_turn(&path, &root)?;
    let (history, folds) = recovered_session(writer.state(), &root)?;
    let mut run = lean::Run::new();
    run.restore_session_folds(&history, folds.clone(), |h| writer.outgoing(h))?;
    let migrated = run.fold_snapshot();
    assert_eq!(
        folds["prefix_summary"]["cut"],
        migrated["prefix_summary"]["cut"]
    );
    assert_eq!(
        folds["image_folds"].as_object().map(|m| m.len()),
        migrated["image_folds"].as_object().map(|m| m.len())
    );
    run.restore_session_folds(&history, migrated, |_| {
        panic!("unexpected second migration")
    })?;
    let context = run.project(&history);
    let temp = tempfile::tempdir()?;
    let scratch = temp.path().join("copy.json");
    let mut work = transcript::Transcript::open(&scratch, &history, || context.to_vec())?;
    work.sync(&history)?;
    work.accept(&history)?;
    drop(work);
    let restored = transcript::Transcript::open(&scratch, &history, || {
        panic!("working snapshot was not reused")
    })?;
    ensure!(
        restored.rows()[1..] == context[1..],
        "working snapshot changed messages"
    );
    let outgoing = writer.outgoing(&context)?;
    let full = writer.outgoing(&history)?;
    let mut baseline = lean::Run::new();
    baseline.restore_folds(&full, folds);
    assert!(
        baseline.project(&full) == outgoing,
        "projection differed from eager restore"
    );
    eprintln!(
        "archive rows={} bytes={} projected rows={} request history bytes={}",
        history.len(),
        serde_json::to_vec(&history)?.len(),
        context.len(),
        serde_json::to_vec(&outgoing)?.len()
    );
    Ok(())
}

#[test]
fn resume_keeps_folded_images_cold_and_checks_reopened_content() -> Result<()> {
    use i_session::session_log::Writer;
    let dir = TempDir::new()?;
    let root = dir.path();
    let path = root.join("session.json");
    let url = "data:image/png;base64,ZXhhbXBsZQ==";
    let rows = vec![
        json!({"role":"system","content":"sys"}),
        json!({"role":"user","content":[{"type":"image_url","image_url":{"url":url}}]}),
        json!({"role":"assistant","content":"done"}),
        json!({"role":"user","content":"next"}),
    ];
    let mut run = lean::Run::new();
    assert_eq!(run.trim_old_images(&rows, 1), 1);
    run.commit_summary(&rows, 3, "prior task".into())?;
    let legacy = run.fold_snapshot();
    Writer::open(&path, root)?.commit(&rows, &legacy)?;
    let mut writer = Writer::open_for_turn(&path, root)?;
    let (refs, folds) = recovered_session(writer.state(), root)?;
    assert!(refs[1]["content"][0]["image_url"]["url"]["_i_image_blob"].is_string());
    run.restore_session_folds(&refs, folds, |h| writer.outgoing(h))?;
    let migrated = run.fold_snapshot();
    assert_eq!(migrated["prefix_summary"]["cut"], 3);
    assert_eq!(migrated["image_folds"].as_object().unwrap().len(), 1);
    assert_eq!(writer.outgoing(&refs)?.as_ref(), rows);
    writer.commit(&refs, &migrated)?;
    drop(writer);
    let mut eager = lean::Run::new();
    eager.restore_folds(&rows, migrated.clone());
    assert_eq!(eager.fold_snapshot(), legacy);
    let blob = root
        .join("session.json.blobs")
        .join(format!("{}.img", i_protocol::image_blob_id(url)));
    fs::write(blob, "corrupt")?;
    let writer = Writer::open_for_turn(&path, root)?;
    let (mut refs, folds) = recovered_session(writer.state(), root)?;
    run.restore_session_folds(&refs, folds, |_| panic!("unexpected expansion"))?;
    let projected = run.project(&refs);
    assert!(matches!(
        writer.outgoing(&projected)?,
        std::borrow::Cow::Borrowed(_)
    ));
    assert!(writer.outgoing(&refs).is_err());
    refs[2]["content"] = json!("changed");
    run.restore_folds(&refs, migrated);
    assert!(run.fold_snapshot()["prefix_summary"].is_null());
    Ok(())
}

#[test]
fn native_command_future_stays_small_on_windows_sized_stacks() -> Result<()> {
    // Debug builds can keep several copies in nested poll frames on a 1 MiB stack.
    let args = Args::try_parse_from(["i", "test"])?;
    let root = TempDir::new()?;
    let command = commands::execute(args, i18n::I18n::load("en", root.path()));
    let bytes = std::mem::size_of_val(&command);
    assert!(bytes <= 32 * 1024, "native command future: {bytes} bytes");
    Ok(())
}

#[test]
fn parallel_reads_fit_windows_sized_stacks() {
    // Measure the actual dispatch future without constructing or polling a live host.
    fn size<A, B, C, F: std::future::Future>(_: impl FnOnce(A, B, C) -> F) -> usize {
        std::mem::size_of::<F>()
    }
    let bytes = size(NativeHost::dispatch_reads);
    assert!(bytes <= 32 * 1024, "parallel reads future: {bytes} bytes");
}

#[test]
fn auto_approval_flag_names_replace_yes() {
    for flag in ["--yolo", "--dangerously-skip-permissions"] {
        assert!(Args::try_parse_from(["i", flag, "test"]).unwrap().yes);
    }
    assert!(Args::try_parse_from(["i", "--yes", "test"]).is_err());
    assert!(!Args::try_parse_from(["i", "test"]).unwrap().yes);
}

async fn session_command(root: &Path, path: &Path, flags: &[&str]) -> Result<()> {
    let args = Args::try_parse_from(
        [
            "i",
            "--dir",
            root.to_str().unwrap(),
            "--session",
            path.to_str().unwrap(),
        ]
        .into_iter()
        .chain(flags.iter().copied()),
    )?;
    commands::execute(args, i18n::I18n::load("en", root)).await
}

#[tokio::test]
async fn history_commands_preserve_pending_calls_on_denial_and_read() -> Result<()> {
    use i_session::session_log::{Writer, inspect};
    let (_dir, ws) = workspace();
    let path = ws.root.join("saved.json");
    let mut writer = Writer::open(&path, &ws.root)?;
    writer.commit(&[json!({"role":"user","content":"saved"})], &Value::Null)?;
    writer.begin(&json!({"calls":[{"id":"pending","status":"waiting_approval"}]}))?;
    drop(writer);
    let before = inspect(&path)?;
    let owner = session_lock::SessionLock::acquire(&path)?;
    let long = "x".repeat(1025);
    for (flags, reason) in [
        (&["search"][..], "--history-query"),
        (&["search", "--history-query", "  "], "--history-query"),
        (&["search", "--history-query", &long], "--history-query"),
        (&["page", "--history-query", "saved"], "--history-query"),
        (
            &["verify-history", "--history-start", "0"],
            "--history-start",
        ),
        (
            &["page", "--session-bundle", "unused"],
            "unexpected session bundle",
        ),
        (&["verify-history"], "session is in use"),
        (&["reindex-history"], "session is in use"),
        (&["search", "--history-query", "saved"], "session is in use"),
    ] {
        let args = [&["--sessions"][..], flags].concat();
        let error = session_command(&ws.root, &path, &args).await.unwrap_err();
        assert!(error.to_string().contains(reason), "{flags:?}: {error:#}");
        assert_eq!(inspect(&path)?, before);
    }
    drop(owner);
    let other = TempDir::new()?;
    let verify = ["--sessions", "verify-history"];
    let error = session_command(other.path(), &path, &verify)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("workspace mismatch"));
    let error = session_command(&ws.root, &path, &["--sessions", "reindex-history"])
        .await
        .unwrap_err();
    assert!(error.to_string().contains("no eligible sealed blocks"));
    session_command(&ws.root, &path, &verify).await?;
    session_command(
        &ws.root,
        &path,
        &["--sessions", "search", "--history-query", "absent"],
    )
    .await?;
    assert_eq!(inspect(&path)?, before);
    Ok(())
}

#[tokio::test]
async fn task_card_changes_require_valid_input_and_exclusive_access() -> Result<()> {
    use i_session::session_log::inspect;
    let (_dir, ws) = workspace();
    let path = ws.root.join("saved.json");
    let file = ws.root.join("card.json");
    let set = [
        "--task-card",
        "set",
        "--task-card-file",
        file.to_str().unwrap(),
    ];
    let clear = ["--task-card", "clear"];
    assert!(session_command(&ws.root, &path, &clear).await.is_err());
    assert!(!path.exists());
    fs::write(
        &file,
        json!({"goal":"review","constraints":["read only"]}).to_string(),
    )?;
    session_command(&ws.root, &path, &set).await?;
    let before = inspect(&path)?;
    assert_eq!(before["task_card"]["goal"], "review");
    session_command(&ws.root, &path, &["--task-card", "show"]).await?;
    let owner = session_lock::SessionLock::acquire(&path)?;
    fs::write(&file, json!({"goal":"replace"}).to_string())?;
    for flags in [&clear[..], &set] {
        let error = session_command(&ws.root, &path, flags).await.unwrap_err();
        assert!(error.to_string().contains("session is in use"));
        assert_eq!(inspect(&path)?, before);
    }
    drop(owner);
    for invalid in [
        Value::Null,
        json!({"goal":" "}),
        json!({"goal":"edit","auto_approve":true}),
        json!({"goal":"edit","next":["a\u{1b}"]}),
        json!({"goal":"edit","done_when":vec!["x";13]}),
        json!({"goal":"edit","evidence":["x".repeat(1025)]}),
    ] {
        fs::write(&file, invalid.to_string())?;
        assert!(session_command(&ws.root, &path, &set).await.is_err());
        assert_eq!(inspect(&path)?, before);
    }
    session_command(&ws.root, &path, &clear).await?;
    let after = inspect(&path)?;
    assert!(after.get("task_card").is_none());
    assert_eq!(after["messages"], before["messages"]);
    Ok(())
}

fn rpc(exec: &Value, input: &Value, dir: &Path, limit: usize) -> Result<Value> {
    let home = tempfile::tempdir()?;
    let mut input = input.clone();
    input["paths"] = json!({"config_dir":home.path().join("config"),"data_dir":home.path().join("data"),
        "cache_dir":home.path().join("cache"),"runtime_dir":home.path().join("runtime")});
    Worker::start(exec, dir, limit)?.call(input, Duration::from_secs(3))
}

#[derive(Clone, Copy)]
enum Protocol {
    Openai,
    Anthropic,
    Responses,
}
fn provider_fixture(protocol: Protocol, event: &str, mut data: Value) -> Result<Value> {
    data["version"] = json!(1);
    data["protocol"] = json!(match protocol {
        Protocol::Openai => "openai",
        Protocol::Anthropic => "anthropic",
        Protocol::Responses => "responses",
    });
    native_bundle::provider(&json!({"event":event,"data":data}))
}
fn prepared(
    protocol: Protocol,
    base: &str,
    model: &str,
    history: &[Value],
    max_tokens: usize,
) -> Result<Value> {
    provider_fixture(
        protocol,
        "provider_prepare",
        json!({"base_url":base,"model":model,"history":history,
        "max_tokens":max_tokens,"tools":tools(),"plugin_tools":[],"extra_body":{}}),
    )
}
fn endpoint(base: &str, protocol: Protocol) -> String {
    prepared(protocol, base, "test", &[], 1).unwrap()["url"]
        .as_str()
        .unwrap()
        .into()
}
fn request_body(
    protocol: Protocol,
    model: &str,
    history: &[Value],
    max_tokens: usize,
) -> Result<Value> {
    Ok(prepared(
        protocol,
        "https://provider.invalid",
        model,
        history,
        max_tokens,
    )?["body"]
        .take())
}
fn normalize_response(protocol: Protocol, response: Value) -> Result<Value> {
    Ok(
        provider_fixture(protocol, "provider_parse", json!({"response":response}))?["response"]
            .take(),
    )
}
fn workspace() -> (TempDir, Workspace) {
    let dir = tempfile::tempdir().unwrap();
    let workspace = Workspace {
        root: dunce::canonicalize(dir.path()).unwrap(),
        yes: true,
        recovering_effects: false,
        interrupted: Default::default(),
        timeout: Some(Duration::from_millis(100)),
        io_limit: 24000,
        meter: Default::default(),
        read_versions: Default::default(),
    };
    (dir, workspace)
}

#[test]
fn images_check_signatures_size_and_path() {
    let (_dir, ws) = workspace();
    for (bytes, mime) in [
        (b"\x89PNG\r\n\x1a\n".as_slice(), "image/png"),
        (&[0xff, 0xd8, 0xff], "image/jpeg"),
        (b"GIF89a", "image/gif"),
        (b"GIF87a", "image/gif"),
        (b"RIFF1234WEBP", "image/webp"),
    ] {
        assert_eq!(image_mime(bytes).unwrap(), mime);
    }
    assert!(image_mime(b"<svg/>").is_err());
    assert!(ws.image("../escape.png").is_err());
    let file = fs::File::create(ws.root.join("large.png")).unwrap();
    file.set_len(8 * 1024 * 1024 + 1).unwrap();
    assert!(
        ws.image("large.png")
            .unwrap_err()
            .to_string()
            .contains("8 MiB")
    );
}

#[test]
fn protocol_endpoints_and_truncated_tool_responses() {
    assert_eq!(
        endpoint("https://api.deepseek.com/anthropic/", Protocol::Anthropic),
        "https://api.deepseek.com/anthropic/v1/messages"
    );
    assert_eq!(
        endpoint("http://localhost/v1", Protocol::Anthropic),
        "http://localhost/v1/messages"
    );
    assert_eq!(
        endpoint("http://localhost/v1/", Protocol::Openai),
        "http://localhost/v1/chat/completions"
    );
    let response = json!({"type":"message","role":"assistant","stop_reason":"max_tokens",
        "content":[{"type":"tool_use","id":"x","name":"shell","input":{"command":"echo test"}}]});
    assert!(normalize_response(Protocol::Anthropic, response).is_err());
    let response = json!({"type":"message","role":"assistant","stop_reason":"max_tokens",
        "content":[{"type":"text","text":"unfinished"}]});
    assert_eq!(
        normalize_response(Protocol::Anthropic, response).unwrap()["choices"][0]["finish_reason"],
        "max_tokens"
    );
}

#[test]
fn api_config_validation() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("api.json");
    fs::write(&path, r#"{"protocol":"anthropic","base_url":"http://localhost","model":"test","api_key_env":"CUSTOM_KEY","max_tokens":1024,"extra_body":{"temperature":0.2}}"#).unwrap();
    let config = load_config(Some(&path)).unwrap();
    assert_eq!(config.protocol.as_deref(), Some("anthropic"));
    assert_eq!(config.max_tokens, Some(1024));
    assert_eq!(config.api_key_env.as_deref(), Some("CUSTOM_KEY"));
    assert_eq!(config.extra_body["temperature"], 0.2);
    fs::write(
        &path,
        r#"{"api_key":"direct-key","api_key_env":"FALLBACK_KEY"}"#,
    )
    .unwrap();
    let config = load_config(Some(&path)).unwrap();
    assert_eq!(config.api_key.as_deref(), Some("direct-key"));
    assert_eq!(config.api_key_env.as_deref(), Some("FALLBACK_KEY"));
    assert!(!config.uncertain_retries.allows(0));
    fs::write(&path, r#"{"uncertain_retries":3,"network_retries":2}"#).unwrap();
    let retries = load_config(Some(&path)).unwrap().uncertain_retries;
    assert!(retries.allows(2));
    assert!(!retries.allows(3));
    fs::write(&path, r#"{"uncertain_retries":"unlimited"}"#).unwrap();
    assert!(
        load_config(Some(&path))
            .unwrap()
            .uncertain_retries
            .allows(u64::MAX)
    );
    for invalid in [
        r#"{"protocol":123}"#,
        r#"{"max_tokens":"wrong"}"#,
        r#"{"network_retries":9}"#,
        r#"{"network_retries":-1}"#,
        r#"{"uncertain_retries":4}"#,
        r#"{"uncertain_retries":-1}"#,
        r#"{"uncertain_retries":true}"#,
        r#"{"uncertain_retries":"forever"}"#,
        r#"{"proxy":true}"#,
    ] {
        fs::write(&path, invalid).unwrap();
        assert!(load_config(Some(&path)).is_err(), "accepted {invalid}");
    }
    assert!(load_config(None).unwrap().model.is_none());
}

#[test]
fn responses_converts_history_and_does_not_leak_protocol_metadata() {
    let history = vec![
        json!({"role":"system","content":"test"}),
        json!({"role":"user","content":"hello"}),
        json!({"role":"assistant","content":null,"tool_calls":[{"id":"c1","type":"function",
            "function":{"name":"read","arguments":"{\"path\":\"a\"}"}}]}),
        json!({"role":"tool","tool_call_id":"c1","content":"ERROR: missing"}),
    ];
    let data = prepared(
        Protocol::Responses,
        "http://localhost/v1",
        "model",
        &history,
        123,
    )
    .unwrap();
    let request = &data["body"];
    assert_eq!(request["input"][2]["type"], "function_call");
    assert_eq!(request["input"][2]["call_id"], "c1");
    assert_eq!(request["input"][3]["type"], "function_call_output");
    assert_eq!(request["max_output_tokens"], 123);
    assert_eq!(data["url"], "http://localhost/v1/responses");
    let response = json!({"status":"completed","output":[{"type":"message","role":"assistant",
        "content":[{"type":"refusal","refusal":"Cannot do that"}]}]});
    let data = normalize_response(Protocol::Responses, response).unwrap();
    let message = data["choices"][0]["message"].clone();
    assert_eq!(message["content"], "Cannot do that");
    let request = request_body(Protocol::Openai, "model", &[message], 123).unwrap();
    assert!(request["messages"][0].get("_responses_output").is_none());
}

#[test]
fn plugin_manifest_validation() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("plugins.json");
    let valid = json!({"name":"test_plugin","description":"test","parameters":{"type":"object"},"exec":["true"]});
    fs::write(&path, json!({"tools":[valid]}).to_string()).unwrap();
    assert_eq!(load_plugins(Some(&path)).unwrap().tools.len(), 1);
    assert!(load_plugins(None).unwrap().tools.is_empty());
    for bad in [
        json!({"tools":[valid, valid]}),
        json!({"tools":[{"name":"read"}]}),
        json!({}),
        json!({"tools":[{"name":"bad name"}]}),
        json!({"tools":[{"name":"x","description":"x","exec":["true"],"parameters":{"type":"string"}}]}),
    ] {
        fs::write(&path, bad.to_string()).unwrap();
        assert!(load_plugins(Some(&path)).is_err());
    }
}

#[test]
fn history_validator_rejects_orphans_duplicates_and_unfinished_batches() {
    let system = json!({"role":"system","content":"system"});
    let call = json!({"role":"assistant","content":null,"tool_calls":[{"id":"a","type":"function","function":{"name":"read","arguments":"{}"}}]});
    let result = json!({"role":"tool","tool_call_id":"a","content":"done"});
    assert!(checked_history(json!([system, call, result])).is_ok());
    for bad in [
        json!([]),
        json!([system, result]),
        json!([system, call]),
        json!([system,call,{"role":"user","content":"interrupt"},result]),
        json!([system,{"role":"assistant","tool_calls":[{"id":"a"},{"id":"a"}]}]),
        json!([system,{"role":"user","tool_calls":[]}]),
        json!([system,{"role":"assistant","tool_calls":"bad"}]),
    ] {
        assert!(checked_history(bad).is_err());
    }
}

#[test]
fn transcript_redaction_removes_images_and_private_adapter_state() {
    let mut value = json!([{"role":"user","content":[{"type":"image_url","image_url":{"url":"data:image/png;base64,private"}}]},
        {"role":"assistant","content":"visible result","_responses_output":[{"encrypted_content":"private"}]}]);
    value = native_bundle::compact(
        &json!({"prompt":"summary","messages":value,"policy":{"images":"omit"}}),
    )
    .unwrap();
    assert!(!value.to_string().contains("private"));
    assert!(value.to_string().contains("visible result"));
    assert!(value.to_string().contains("handled separately"));
}

#[test]
fn rpc_rejects_bad_json_failures_and_excessive_output() {
    let dir = tempfile::tempdir().unwrap();
    for code in [
        "print('not json')",
        "raise RuntimeError('fixture failure')",
        "import sys,time; sys.stderr.write('x'*30000); sys.stderr.flush(); time.sleep(30)",
    ] {
        let start = Instant::now();
        assert!(
            rpc(
                &json!(["python3", "-c", code]),
                &json!({}),
                dir.path(),
                24000
            )
            .is_err()
        );
        assert!(start.elapsed() < Duration::from_secs(5));
    }
}

#[test]
fn worker_pool_reuses_processes_and_separates_working_directories() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join("sub")).unwrap();
    let code = "import json,os,sys\nn=0\nfor line in sys.stdin:\n e=json.loads(line); n+=1; print(json.dumps({'id':e['id'],'data':{'pid':os.getpid(),'n':n,'cwd':os.getcwd()}}),flush=True)";
    let entry = json!({"exec":["python3","-c",code]});
    let mut plugins = load_plugins(None).unwrap();
    plugins.dir = dir.path().into();
    let first = plugins.call(&entry, "tool", json!({})).unwrap();
    let second = plugins.call(&entry, "before_turn", json!({})).unwrap();
    assert_eq!(first["pid"], second["pid"]);
    assert_eq!(second["n"], 2);
    let mut other = entry.clone();
    other["cwd"] = json!("sub");
    let third = plugins.call(&other, "tool", json!({})).unwrap();
    assert_ne!(third["pid"], first["pid"]);
    other["cwd"] = json!(".");
    assert_eq!(plugins.call(&other, "tool", json!({})).unwrap()["n"], 3);
    drop(plugins);
    #[cfg(unix)]
    for pid in [first["pid"].to_string(), third["pid"].to_string()] {
        assert!(
            !Command::new("kill")
                .args(["-0", &pid])
                .stderr(Stdio::null())
                .status()
                .unwrap()
                .success()
        );
    }
}
#[test]
fn failed_worker_operations_are_not_replayed_and_next_call_restarts() {
    let dir = tempfile::tempdir().unwrap();
    let code = "import json,os,sys\nfrom pathlib import Path\nfor line in sys.stdin:\n e=json.loads(line)\n with Path('effects').open('a') as f: f.write(str(os.getpid())+'\\n')\n print(json.dumps({'id':e['id'],'error':'side effect already happened'}),flush=True)";
    let mut plugins = load_plugins(None).unwrap();
    plugins.dir = dir.path().into();
    let entry = json!({"exec":["python3","-c",code]});
    assert!(plugins.call(&entry, "tool", json!({})).is_err());
    assert_eq!(
        fs::read_to_string(dir.path().join("effects"))
            .unwrap()
            .lines()
            .count(),
        1
    );
    assert_eq!(plugins.worker_count(), 0);
    assert!(plugins.call(&entry, "tool", json!({})).is_err());
    let lines = fs::read_to_string(dir.path().join("effects")).unwrap();
    let lines: Vec<_> = lines.lines().collect();
    assert_eq!(lines.len(), 2);
    assert_ne!(lines[0], lines[1]);
}
#[test]
fn worker_queue_cancellation_keeps_the_active_call_and_skips_dispatch() {
    let dir = tempfile::tempdir().unwrap();
    let mut plugins = load_plugins(None).unwrap();
    plugins.dir = dir.path().into();
    let code = r#"import json,sys,time,pathlib
for line in sys.stdin:
    e=json.loads(line)
    if e['id']==1:
        pathlib.Path('begun').touch()
        time.sleep(1)
    print(json.dumps({'id':e['id'],'data':{'n':e['id']}}),flush=True)"#;
    let entry = json!({"exec":["python3","-c",code]});
    thread::scope(|scope| {
        let active = scope.spawn(|| plugins.call(&entry, "tool", json!({})));
        let started = Instant::now();
        while !dir.path().join("begun").exists() {
            assert!(started.elapsed() < Duration::from_secs(5));
            thread::sleep(Duration::from_millis(5));
        }
        let queued = Instant::now();
        let err = plugins
            .call_with_cancel(
                &entry,
                "tool",
                json!({}),
                Some(&|| queued.elapsed() >= Duration::from_millis(50)),
            )
            .unwrap_err();
        assert!(err.to_string().contains("cancelled"));
        assert!(queued.elapsed() < Duration::from_millis(750));
        assert_eq!(active.join().unwrap().unwrap()["n"], 1);
        assert_eq!(plugins.call(&entry, "tool", json!({})).unwrap()["n"], 2);
    });
}

#[tokio::test]
async fn worker_connection_reuse_requires_matching_launch_settings() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir(dir.path().join("sub")).unwrap();
    let pool = Arc::new(worker::ConnectionWorker::default());
    let code = "import json,sys\nfor line in sys.stdin:\n i=json.loads(line)['id']; print(json.dumps({'id':i,'data':{'n':i,'arg':sys.argv[1]}}),flush=True)";
    for (arg, cwd, limit, expected) in [
        ("a", "", 24000, 1),
        ("a", "", 24000, 2),
        ("b", "", 24000, 1),
        ("b", "sub", 24000, 1),
        ("b", "sub", 12000, 1),
    ] {
        let reply = Worker::complete(
            json!(["python3", "-c", code, arg]),
            dir.path().join(cwd),
            limit,
            None,
            Some(pool.clone()),
            json!({}),
        )
        .await
        .unwrap();
        assert_eq!(reply, json!({"n":expected,"arg":arg}));
    }
}

#[test]
fn worker_cancellation_interrupts_pending_reply_without_replay() {
    let dir = tempfile::tempdir().unwrap();
    let code = "import sys,time\nfrom pathlib import Path\nsys.stdin.readline()\nPath('begun').touch()\ntime.sleep(10)";
    let mut worker = Worker::start(&json!(["python3", "-c", code]), dir.path(), 1000).unwrap();
    let start = Instant::now();
    let err = worker
        .call_inner(
            json!({}),
            Duration::from_secs(8),
            Some(&|| dir.path().join("begun").exists()),
        )
        .unwrap_err();
    drop(worker);
    assert!(err.to_string().contains("cancelled"));
    assert!(start.elapsed() < Duration::from_secs(5));
}

#[test]
fn worker_expired_deadline_does_not_send_or_consume_an_id() {
    let dir = tempfile::tempdir().unwrap();
    let code = r#"import json,sys
for line in sys.stdin:
    msg=json.loads(line)
    print(json.dumps({'id':msg['id'],'data':msg}),flush=True)"#;
    let mut worker = Worker::start(&json!(["python3", "-c", code]), dir.path(), 1000).unwrap();
    let error = worker
        .call(json!({"skip":true}), Duration::ZERO)
        .unwrap_err();
    assert_eq!(worker::diagnostic_phase(&error), Some("worker_preflight"));
    for managed in [true, false] {
        assert_eq!(
            completion_failure_kind(&error, managed),
            blockers::Kind::BeforeSubmission
        );
    }
    assert!(!error.is::<worker::RetryableConnect>());
    let result = worker
        .call(json!({"next":true}), Duration::from_secs(3))
        .unwrap();
    assert_eq!(result, json!({"id":1,"next":true}));
}

#[tokio::test]
async fn worker_preflight_is_host_only_and_never_grants_retry() {
    let dir = tempfile::tempdir().unwrap();
    let code = r#"import json,sys
msg=json.loads(sys.stdin.readline())
print(json.dumps({'id':msg['id'],'error':'failed','diagnostic_phase':'worker_preflight'}),flush=True)"#;
    for (exec, expected) in [
        (json!([]), blockers::Kind::BeforeSubmission),
        (
            json!(["python3", "-c", code]),
            blockers::Kind::SubmissionUnknown,
        ),
    ] {
        let error = Worker::complete(exec, dir.path().into(), 1000, None, None, json!({}))
            .await
            .unwrap_err();
        assert_eq!(completion_failure_kind(&error, true), expected);
        assert!(!error.is::<worker::RetryableConnect>());
    }
}

#[test]
fn worker_stderr_limit_counts_across_requests_without_exposing_logs() {
    let dir = tempfile::tempdir().unwrap();
    let code = r#"import json,sys,time
for line in sys.stdin:
    msg=json.loads(line)
    sys.stderr.write('private')
    sys.stderr.flush()
    if msg['id']==2:
        time.sleep(10)
    print(json.dumps({'id':msg['id'],'data':{}}),flush=True)"#;
    let mut worker = Worker::start(&json!(["python3", "-c", code]), dir.path(), 7).unwrap();
    let timeout = Duration::from_secs(3);
    worker.call(json!({}), timeout).unwrap();
    let error = worker.call(json!({}), timeout).unwrap_err();
    assert_eq!(worker::diagnostic_phase(&error), Some("worker_stderr"));
    assert_eq!(
        completion_failure_kind(&error, true),
        blockers::Kind::SubmissionUnknown
    );
    assert!(!format!("{error:#}").contains("private"));
}

#[test]
fn worker_timeout_covers_blocked_stdin_and_kills_the_process() {
    let dir = tempfile::tempdir().unwrap();
    let code = "import time\nfrom pathlib import Path\ntime.sleep(0.7)\nPath('late-effect').write_text('bad')";
    let mut worker = Worker::start(&json!(["python3", "-c", code]), dir.path(), 1000).unwrap();
    let start = Instant::now();
    assert!(
        worker
            .call(
                json!({"payload":"x".repeat(1_000_000)}),
                Duration::from_millis(100)
            )
            .is_err()
    );
    drop(worker);
    assert!(start.elapsed() < Duration::from_secs(2));
    thread::sleep(Duration::from_millis(800));
    assert!(!dir.path().join("late-effect").exists());
}
#[test]
fn worker_rejects_mismatched_ids_eof_and_oversized_frames() {
    let dir = tempfile::tempdir().unwrap();
    for code in [
        "import json,sys\ne=json.loads(sys.stdin.readline()); print(json.dumps({'id':e['id']+1,'data':{}}),flush=True)",
        "import json,sys\ne=json.loads(sys.stdin.readline()); print(json.dumps({'id':e['id'],'data':[]} ),flush=True)",
        "import sys\nsys.stdin.readline(); sys.stdout.write('x'*(48*1024*1024+1)); sys.stdout.flush()",
        "import sys\nsys.stdin.readline()",
    ] {
        let mut worker = Worker::start(&json!(["python3", "-c", code]), dir.path(), 24000).unwrap();
        assert!(worker.call(json!({}), Duration::from_secs(3)).is_err());
    }
}

#[tokio::test]
async fn closed_worker_pipe_has_diagnostics_but_is_not_replayable() {
    let dir = tempfile::tempdir().unwrap();
    let code = "import os,sys,time\nsys.stdin.readline()\nos.close(1)\ntime.sleep(2)";
    let refusal = Worker::complete(
        json!(["python3", "-c", code]),
        dir.path().into(),
        24000,
        None,
        None,
        json!({}),
    )
    .await
    .unwrap_err();
    assert_eq!(worker::diagnostic_phase(&refusal), Some("worker_ipc"));
    assert_eq!(worker::io_failure_kind(&refusal), Some("unexpected_eof"));
    assert!(refusal.downcast_ref::<worker::RetryableConnect>().is_none());
    assert!(worker::exit_details(&refusal).is_none());
    assert_eq!(
        completion_failure_kind(&refusal, true),
        blockers::Kind::SubmissionUnknown
    );
}

#[tokio::test]
async fn checked_connector_marker_reports_pre_submission_but_unmanaged_claim_does_not() {
    let dir = tempfile::tempdir().unwrap();
    let code = "import json,sys\nreq=json.loads(sys.stdin.readline()); print(json.dumps({'id':req['id'],'error':'opaque','error_kind':'connect_interrupted'}),flush=True)";
    let failure = Worker::complete(
        json!(["python3", "-c", code]),
        dir.path().into(),
        24000,
        None,
        None,
        json!({}),
    )
    .await
    .unwrap_err();
    assert_eq!(
        completion_failure_kind(&failure, true),
        blockers::Kind::BeforeSubmission
    );
    assert_eq!(
        completion_failure_kind(&failure, false),
        blockers::Kind::SubmissionUnknown
    );
}
#[cfg(unix)]
#[test]
fn native_file_reads_reject_pipes_without_blocking() {
    let dir = tempfile::tempdir().unwrap();
    let pipe = dir.path().join("pipe.png");
    assert!(
        Command::new("mkfifo")
            .arg(&pipe)
            .status()
            .unwrap()
            .success()
    );
    let root = dir.path().to_path_buf();
    let (send, receive) = mpsc::channel();
    thread::spawn(move || {
        let workspace = Workspace {
            root,
            yes: false,
            recovering_effects: false,
            interrupted: Default::default(),
            io_limit: 24000,
            timeout: Some(Duration::from_secs(1)),
            meter: Default::default(),
            read_versions: Default::default(),
        };
        send.send(read_text(&pipe).is_err() && workspace.image("pipe.png").is_err())
            .unwrap();
    });
    assert!(receive.recv_timeout(Duration::from_secs(2)).unwrap());
}
#[test]
fn clipping_handles_unicode() {
    assert_eq!(clip("你好abc", 4), "你...\n[truncated]");
    assert_eq!(clip("abc", 3), "abc");
}

#[test]
fn truncation_marks_the_last_visible_line_and_accounts_for_the_suffix() {
    let text = "nsh/examples/rust\r\nmore";
    let limit = "nsh/examples/rust\r\n".len();
    assert_eq!(clip(text, limit), "nsh/examples/rust...\n[truncated]");
    assert_eq!(clipped_len(text, limit), clip(text, limit).len());
    assert_eq!(clipped_len("你好abc", 4), clip("你好abc", 4).len());
}

#[cfg(unix)]
#[test]
fn shell_stdout_truncation_marks_the_last_visible_line() {
    let (_dir, mut ws) = workspace();
    ws.io_limit = "nsh/examples/rust\n".len();
    let (output, timed_out) = ws
        .shell(
            "printf '%s\\n' nsh/examples/rust another-path",
            ws.timeout.unwrap(),
            &|| false,
        )
        .unwrap();
    assert!(!timed_out);
    assert!(
        output.contains("stdout:\nnsh/examples/rust...\n[truncated]"),
        "{output}"
    );
    assert!(!output.contains("another-path"));
}

#[test]
fn replacement_must_be_unique() {
    assert_eq!(
        replace_once("hello world", "world", "Rust", None).unwrap(),
        "hello Rust"
    );
    assert!(replace_once("aaa", "a", "b", None).is_err());
    assert!(replace_once("aaa", "aa", "b", None).is_err());
    assert!(replace_once("abc", "z", "b", None).is_err());
    assert!(replace_once("abc", "", "b", None).is_err());
}

#[test]
fn replacement_with_line_number() {
    let text = "line1\napi_key_env: Option<String>,\nline3\napi_key_env: Option<String>,\nline5";
    // Replace on line 2
    let result = replace_once(
        text,
        "api_key_env: Option<String>,",
        "api_key: Option<String>,\n    api_key_env: Option<String>,",
        Some(2),
    )
    .unwrap();
    assert_eq!(
        result,
        "line1\napi_key: Option<String>,\n    api_key_env: Option<String>,\nline3\napi_key_env: Option<String>,\nline5"
    );
    // Replace on line 4
    let result = replace_once(
        text,
        "api_key_env: Option<String>,",
        "api_key: Option<String>,\n    api_key_env: Option<String>,",
        Some(4),
    )
    .unwrap();
    assert_eq!(
        result,
        "line1\napi_key_env: Option<String>,\nline3\napi_key: Option<String>,\n    api_key_env: Option<String>,\nline5"
    );
    // Error: old not found on specified line
    assert!(replace_once(text, "notfound", "x", Some(2)).is_err());
    // Error: line out of range
    assert!(replace_once(text, "line1", "x", Some(100)).is_err());
    // Error: old appears multiple times on the same line
    assert!(replace_once("aaa", "a", "b", Some(1)).is_err());
}

#[tokio::test]
async fn file_tools_round_trip() {
    let (_dir, ws) = workspace();
    let plugins = load_plugins(None).unwrap();
    ws.tool(
        "write",
        &json!({"path":"sub/a.txt","content":"one\ntwo\nthree\n"}),
        &plugins,
        8,
        &|| false,
    )
    .await
    .unwrap();
    let output = ws
        .tool(
            "read",
            &json!({"files":[{"path":"sub/a.txt","start_line":2,"end_line":2}]}),
            &plugins,
            8,
            &|| false,
        )
        .await
        .unwrap();
    let read: Value = serde_json::from_str(output["output"].as_str().unwrap()).unwrap();
    assert_eq!(read["results"][0]["content"], "2: two\n");
    ws.tool(
        "edit",
        &json!({"path":"sub/a.txt","edits":[{"old":"two","new":"二"}]}),
        &plugins,
        8,
        &|| false,
    )
    .await
    .unwrap();
    assert_eq!(
        fs::read_to_string(ws.root.join("sub/a.txt")).unwrap(),
        "one\n二\nthree\n"
    );
    assert!(
        ws.tool(
            "read",
            &json!({"path":"sub/a.txt","offset":0}),
            &plugins,
            8,
            &|| false
        )
        .await
        .is_err()
    );
    assert!(
        ws.tool("unknown", &json!({}), &plugins, 8, &|| false)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn native_write_and_edit_keep_original_output_size_policy() {
    let (_dir, ws) = workspace();
    let plugins = load_plugins(None).unwrap();
    let content = "x".repeat(2_000_001);
    ws.tool(
        "write",
        &json!({"path":"large.txt","content":content}),
        &plugins,
        8,
        &|| false,
    )
    .await
    .unwrap();
    assert_eq!(
        fs::metadata(ws.root.join("large.txt")).unwrap().len(),
        2_000_001
    );
    fs::write(ws.root.join("small.txt"), "old").unwrap();
    ws.tool(
        "edit",
        &json!({"path":"small.txt","edits":[{"old":"old","new":content}]}),
        &plugins,
        8,
        &|| false,
    )
    .await
    .unwrap();
    assert_eq!(
        fs::metadata(ws.root.join("small.txt")).unwrap().len(),
        2_000_001
    );
}

#[tokio::test]
async fn cancelled_archive_does_not_commit_after_its_last_approval_boundary() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let (_dir, ws) = workspace();
    fs::write(ws.root.join("a.txt"), "keep").unwrap();
    let plugins = load_plugins(None).unwrap();
    let checkpoints = AtomicUsize::new(0);
    let result = ws
        .tool(
            "download",
            &json!({"paths":["a.txt"],"filename":"cancelled.zip"}),
            &plugins,
            8,
            &|| checkpoints.fetch_add(1, Ordering::SeqCst) >= 2,
        )
        .await;
    assert!(result.is_err(), "cancelled download committed its archive");
    assert!(!ws.root.join(".i/downloads/cancelled.zip").exists());
    assert_eq!(fs::read_to_string(ws.root.join("a.txt")).unwrap(), "keep");
}

#[test]
fn rejects_escaping_paths() {
    let (_dir, ws) = workspace();
    for path in ["../secret", "/etc/passwd", "a/../../b", ""] {
        assert!(ws.path(path).is_err(), "allowed {path}");
    }
    assert!(ws.path("new/nested/file").is_ok());
}

#[cfg(unix)]
#[test]
fn rejects_symlink_escape_and_dangling_link() {
    use std::os::unix::fs::symlink;
    let (_dir, ws) = workspace();
    let outside = tempfile::tempdir().unwrap();
    symlink(outside.path(), ws.root.join("escape")).unwrap();
    assert!(ws.path("escape/new/file").is_err());
    symlink(outside.path().join("missing"), ws.root.join("dangling")).unwrap();
    assert!(ws.path("dangling").is_err());
}

#[test]
fn session_round_trip_preserves_request_bytes_and_argument_text() {
    let (dir, ws) = workspace();
    let path = dir.path().join("round-trip.json");
    let arguments = r#"{ "z": 1, "a": { "b": 2, "a": "中文" } }"#;
    let history = vec![
        json!({"role":"system","content":"Stable system prefix."}),
        json!({"role":"user","content":"保留格式\n  indented text"}),
        json!({"role":"assistant","content":null,"tool_calls":[{
            "id":"call_stable","type":"function","function":{"name":"write","arguments":arguments}}]}),
        json!({"role":"tool","tool_call_id":"call_stable","content":"{\"z\":1, \"a\":2}"}),
    ];
    let mut restored = history.clone();
    for _ in 0..3 {
        save_session(Some(&path), &ws.root, &restored).unwrap();
        restored = load_session(Some(&path), &ws.root).unwrap();
        assert_eq!(restored, history);
        assert_eq!(
            restored[2]["tool_calls"][0]["function"]["arguments"],
            arguments
        );
        for protocol in [Protocol::Openai, Protocol::Anthropic] {
            let before = request_body(protocol, "test-model", &history, 1024).unwrap();
            let after = request_body(protocol, "test-model", &restored, 1024).unwrap();
            assert_eq!(
                serde_json::to_vec(&before).unwrap(),
                serde_json::to_vec(&after).unwrap()
            );
        }
    }
}
#[test]
fn sessions_round_trip_and_reject_different_workspace() {
    let (_dir, ws) = workspace();
    let path = ws.root.join("state/session.json");
    let mut messages = load_session(Some(&path), &ws.root).unwrap();
    messages.push(json!({"role":"user","content":"hello"}));
    save_session(Some(&path), &ws.root, &messages).unwrap();
    assert_eq!(load_session(Some(&path), &ws.root).unwrap(), messages);
    assert!(load_session(Some(&path), Path::new("/different")).is_err());
    messages.push(json!({"role":"assistant","content":"done"}));
    save_session(Some(&path), &ws.root, &messages).unwrap();
    assert_eq!(load_session(Some(&path), &ws.root).unwrap(), messages);
}

#[test]
fn shell_runs_on_native_platform() {
    let (_dir, mut ws) = workspace();
    ws.timeout = Some(Duration::from_secs(5));
    let (output, timed_out) = ws
        .shell("echo portable", ws.timeout.unwrap(), &|| false)
        .unwrap();
    assert!(!timed_out);
    assert!(
        output.contains("portable") && output.contains("timed_out: false"),
        "{output}"
    );
}

#[tokio::test]
async fn download_does_not_replace_a_file_created_after_the_overwrite_check() -> Result<()> {
    let (_dir, ws) = workspace();
    let plugins = load_plugins(None)?;
    let target = ws.root.join(".i/downloads/report.zip");
    std::fs::write(ws.root.join("notes"), b"export me")?;
    let result = ws
        .dispatch_tool(
            "download",
            &json!({"paths":["notes"],"filename":"report.zip"}),
            &plugins,
            8,
            ToolLifecycle {
                api: None,
                parallel_read: false,
                load_output: &|_, _| unreachable!(),
                waiting: &|| panic!("first save needs no overwrite approval"),
                executing: || {
                    std::fs::create_dir_all(target.parent().unwrap())?;
                    std::fs::write(&target, b"another writer")?;
                    Ok(())
                },
                cancelled: &|| false,
                record: None,
            },
        )
        .await;
    assert!(result.is_err(), "unexpected overwrite: {result:?}");
    assert_eq!(std::fs::read(&target)?, b"another writer");
    assert_eq!(std::fs::read_dir(target.parent().unwrap())?.count(), 1);
    Ok(())
}

#[tokio::test]
async fn recovery_confines_auto_reads_and_checks_the_whole_batch_before_reading() -> Result<()> {
    let (_dir, mut ws) = workspace();
    let mut plugins = load_plugins(None)?;
    plugins.allow_all = true;
    let outside = ws.root.join("outside");
    std::fs::write(&outside, "external fixture")?;
    ws.root.push("project");
    std::fs::create_dir(&ws.root)?;
    std::fs::write(ws.root.join("note"), "local fixture")?;
    let read = |path: &str| json!({"files":[{"path":path}]});
    let mixed = json!({"files":[{"path":"note"},{"path":"../outside"}]});
    ws.recovering_effects = true;
    let error = ws
        .tool("read", &mixed, &plugins, 8, &|| false)
        .await
        .unwrap_err();
    assert_eq!(error.to_string(), "path cannot contain '..'");
    assert!(ws.read_versions.checkpoint(&ws.root).is_empty());
    let local = ws
        .tool("read", &read("note"), &plugins, 8, &|| false)
        .await?;
    assert!(field(&local, "output")?.contains("local fixture"));
    assert!(!ws.read_versions.checkpoint(&ws.root).is_empty());
    ws.recovering_effects = false;
    let external = ws
        .tool("read", &read("../outside"), &plugins, 8, &|| false)
        .await?;
    assert!(field(&external, "output")?.contains("external fixture"));
    Ok(())
}

#[tokio::test]
async fn recovery_never_auto_approves_plugin_or_confirmation_required_reads() -> Result<()> {
    let (_dir, mut ws) = workspace();
    let mut plugins = load_plugins(None)?;
    plugins.allow_all = true;
    ws.recovering_effects = true;
    std::fs::write(ws.root.join("note"), "local fixture")?;
    let args = json!({"files":[{"path":"note"}]});
    for plugin in [false, true] {
        if plugin {
            plugins.tool_policy = Default::default();
            plugins.tools.push(json!({"name":"read","risk":"low"}));
        } else {
            plugins.tool_policy =
                serde_json::from_value(json!({"require_confirmation":[{"tool":"read"}]}))?;
        }
        let error = ws
            .dispatch_tool(
                "read",
                &args,
                &plugins,
                8,
                ToolLifecycle {
                    api: None,
                    parallel_read: false,
                    load_output: &|_, _| unreachable!(),
                    waiting: &|| anyhow::bail!(blockers::Kind::ApprovalDenied),
                    executing: || panic!("denied read must not start"),
                    cancelled: &|| false,
                    record: None,
                },
            )
            .await
            .unwrap_err();
        assert_eq!(blockers::terminal(&error), blockers::Kind::ApprovalDenied);
        assert!(ws.read_versions.checkpoint(&ws.root).is_empty());
    }
    Ok(())
}

#[tokio::test]
async fn interrupted_download_requires_fresh_approval_even_in_auto_mode() -> Result<()> {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let (_dir, mut ws) = workspace();
    let mut plugins = load_plugins(None)?;
    plugins.allow_all = true;
    let args = json!({"filename":"report.zip"});
    ws.interrupted = execution::InterruptedEffects::from_journal(&json!({
        "assistant":{"role":"assistant","tool_calls":[{"id":"old","type":"function",
            "function":{"name":"download","arguments":args.to_string()}}]},
        "calls":[{"id":"old","status":"executing"}]
    }))?;
    let downloads = ws.root.join(".i/downloads");
    std::fs::write(ws.root.join("notes"), b"export me")?;
    let prompts = AtomicUsize::new(0);
    let starts = AtomicUsize::new(0);
    let deny = || {
        prompts.fetch_add(1, Ordering::Relaxed);
        anyhow::bail!(blockers::Kind::ApprovalDenied)
    };
    let lifecycle = || ToolLifecycle {
        api: None,
        parallel_read: false,
        load_output: &|_, _| unreachable!(),
        waiting: &deny,
        executing: || {
            starts.fetch_add(1, Ordering::Relaxed);
            Ok(())
        },
        cancelled: &|| false,
        record: None,
    };
    for attempt in 1..=2 {
        let error = ws
            .dispatch_tool("download", &args, &plugins, 8, lifecycle())
            .await
            .unwrap_err();
        assert_eq!(blockers::terminal(&error), blockers::Kind::ApprovalDenied);
        assert_eq!(prompts.load(Ordering::Relaxed), attempt);
        assert_eq!(starts.load(Ordering::Relaxed), 0);
        assert!(!downloads.exists());
    }
    let other = json!({"filename":"other.zip"});
    ws.dispatch_tool("download", &other, &plugins, 8, lifecycle())
        .await?;
    assert_eq!(prompts.load(Ordering::Relaxed), 2);
    assert_eq!(starts.load(Ordering::Relaxed), 1);
    let mut archive = zip::ZipArchive::new(std::fs::File::open(downloads.join("other.zip"))?)?;
    assert_eq!(archive.len(), 1);
    assert_eq!(
        std::io::read_to_string(archive.by_name("notes")?)?,
        "export me"
    );
    assert_eq!(std::fs::read_dir(downloads)?.count(), 1);
    Ok(())
}

#[tokio::test]
async fn download_checks_cancellation_before_publishing_an_approved_replacement() -> Result<()> {
    use std::sync::atomic::{AtomicBool, Ordering};
    let (_dir, ws) = workspace();
    let mut plugins = load_plugins(None)?;
    plugins.allow_all = true;
    let args = json!({"paths":["notes"],"filename":"report.zip"});
    let target = ws.root.join(".i/downloads/report.zip");
    std::fs::write(ws.root.join("notes"), b"export me")?;
    let first = ws.tool("download", &args, &plugins, 8, &|| false).await?;
    assert!(
        first["output"]
            .as_str()
            .unwrap()
            .contains("report.zip (1 entries)")
    );
    let before = std::fs::read(&target)?;
    assert!(before.starts_with(b"PK\x03\x04"));
    std::fs::write(ws.root.join("notes"), b"changed")?;
    let cancelled = AtomicBool::new(false);
    let result = ws
        .dispatch_tool(
            "download",
            &args,
            &plugins,
            8,
            ToolLifecycle {
                api: None,
                parallel_read: false,
                load_output: &|_, _| unreachable!(),
                waiting: &|| panic!("local auto mode"),
                executing: || {
                    cancelled.store(true, Ordering::Relaxed);
                    Ok(())
                },
                cancelled: &|| cancelled.load(Ordering::Relaxed),
                record: None,
            },
        )
        .await;
    assert_eq!(result.unwrap_err().to_string(), "cancelled");
    assert_eq!(std::fs::read(&target)?, before);
    ws.tool("download", &args, &plugins, 8, &|| false).await?;
    assert_ne!(std::fs::read(&target)?, before);
    assert_eq!(std::fs::read_dir(target.parent().unwrap())?.count(), 1);
    Ok(())
}

#[tokio::test]
async fn download_failed_replacement_leaves_no_staged_zip_or_modified_directory() -> Result<()> {
    let (_dir, ws) = workspace();
    let mut plugins = load_plugins(None)?;
    plugins.allow_all = true;
    let target = ws.root.join(".i/downloads/report.zip");
    std::fs::create_dir_all(&target)?;
    std::fs::write(target.join("existing"), b"keep")?;
    std::fs::write(ws.root.join("notes"), b"export me")?;
    let error = ws
        .tool(
            "download",
            &json!({"paths":["notes"],"filename":"report.zip"}),
            &plugins,
            8,
            &|| false,
        )
        .await
        .unwrap_err();
    assert_eq!(std::fs::read(target.join("existing"))?, b"keep");
    assert_eq!(
        std::fs::read_dir(target.parent().unwrap())?.count(),
        1,
        "{error:#}"
    );
    Ok(())
}

#[tokio::test]
async fn download_refused_overwrite_and_invalid_selection_leave_the_zip_alone() -> Result<()> {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let (_dir, ws) = workspace();
    let plugins = load_plugins(None)?;
    let target = ws.root.join(".i/downloads/report.zip");
    std::fs::create_dir_all(target.parent().unwrap())?;
    std::fs::write(&target, "do not replace")?;
    std::fs::write(ws.root.join("notes"), b"export me")?;
    let prompts = AtomicUsize::new(0);
    for (source, expected) in [("missing", 0), ("notes", 1)] {
        let result = ws
            .dispatch_tool(
                "download",
                &json!({"paths":[source],"filename":"report.zip"}),
                &plugins,
                8,
                ToolLifecycle {
                    api: None,
                    parallel_read: false,
                    load_output: &|_, _| unreachable!(),
                    waiting: &|| {
                        prompts.fetch_add(1, Ordering::Relaxed);
                        anyhow::bail!("overwrite approval unavailable")
                    },
                    executing: || panic!("no permission to write"),
                    cancelled: &|| false,
                    record: None,
                },
            )
            .await;
        let error = result.unwrap_err();
        assert_eq!(prompts.load(Ordering::Relaxed), expected);
        assert_eq!(
            error.to_string() == "overwrite approval unavailable",
            expected == 1
        );
        assert_eq!(std::fs::read(&target)?, b"do not replace");
        assert_eq!(std::fs::read_dir(target.parent().unwrap())?.count(), 1);
    }
    Ok(())
}

#[tokio::test]
async fn retained_shell_stdin_is_opt_in_authorized_and_cancellable() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    let (_dir, mut ws) = workspace();
    ws.timeout = Some(Duration::from_secs(5));
    let args = json!({"command":"python3 -I -S -B -c \"import json,sys; print(sum(map(int,json.load(sys.stdin).values())))\"","output_ids":["left","right","left"]});
    let mut plugins = validate(&json!({"tools":[],"shell_output_inputs":true}), None).unwrap();
    let loads = AtomicUsize::new(0);
    let starts = AtomicUsize::new(0);
    let cancelled = AtomicBool::new(false);
    let cancel_after_read = AtomicBool::new(false);
    let load = |id: &str, _limit: usize| {
        loads.fetch_add(1, Ordering::Relaxed);
        cancelled.store(cancel_after_read.load(Ordering::Relaxed), Ordering::Relaxed);
        Ok(if id == "left" { "23" } else { "19" }.to_owned())
    };
    let check = || cancelled.load(Ordering::Relaxed);
    let lifecycle = || ToolLifecycle {
        api: None,
        parallel_read: false,
        waiting: &|| Ok(()),
        executing: || {
            starts.fetch_add(1, Ordering::Relaxed);
            Ok(())
        },
        cancelled: &check,
        record: None,
        load_output: &load,
    };
    let disabled = load_plugins(None).unwrap();
    assert!(
        ws.dispatch_tool("shell", &args, &disabled, 8, lifecycle())
            .await
            .is_err()
    );
    plugins.allow_all = true;
    plugins.output_paging = false;
    let error = ws
        .dispatch_tool("shell", &args, &plugins, 8, lifecycle())
        .await
        .unwrap_err();
    assert_eq!(
        error.to_string(),
        "output inputs unavailable or too many IDs"
    );
    assert_eq!(loads.load(Ordering::Relaxed), 0);
    assert_eq!(starts.load(Ordering::Relaxed), 0);
    plugins.output_paging = true;
    plugins.tool_policy=serde_json::from_value(json!({"deny":[{"tool":"read_tool_output","when":{"complete":true,"destination":"shell"}}]})).unwrap();
    assert!(
        ws.dispatch_tool("shell", &args, &plugins, 8, lifecycle())
            .await
            .is_err()
    );
    assert_eq!(loads.load(Ordering::Relaxed), 0);
    assert_eq!(starts.load(Ordering::Relaxed), 0);
    plugins.tool_policy = Default::default();
    let result = ws
        .dispatch_tool("shell", &args, &plugins, 8, lifecycle())
        .await
        .unwrap();
    assert!(
        result["output"].as_str().unwrap().contains("42"),
        "{result}"
    );
    assert_eq!(loads.load(Ordering::Relaxed), 2);
    assert_eq!(starts.load(Ordering::Relaxed), 1);
    cancel_after_read.store(true, Ordering::Relaxed);
    let error = ws
        .dispatch_tool("shell", &args, &plugins, 8, lifecycle())
        .await
        .unwrap_err();
    assert!(error.to_string().contains("cancelled"));
    assert_eq!(loads.load(Ordering::Relaxed), 3);
    assert_eq!(starts.load(Ordering::Relaxed), 1);
}

#[cfg(windows)]
#[test]
fn windows_shell_times_out_process_tree() {
    let (_dir, ws) = workspace();
    let start = Instant::now();
    let (output, timed_out) = ws
        .shell("ping -n 30 127.0.0.1 > nul", ws.timeout.unwrap(), &|| false)
        .unwrap();
    assert!(timed_out);
    assert!(output.contains("timed_out: true"));
    assert!(start.elapsed() < Duration::from_secs(5));
}

#[cfg(unix)]
#[test]
fn shell_captures_output_and_exit_status() {
    let (_dir, mut ws) = workspace();
    ws.timeout = Some(Duration::from_secs(5));
    let (output, _) = ws
        .shell(
            "printf hello; printf error >&2; exit 7",
            ws.timeout.unwrap(),
            &|| false,
        )
        .unwrap();
    assert!(output.contains("exit status: 7"), "{output}");
    assert!(output.contains("stdout:\nhello"));
    assert!(output.contains("stderr:\nerror"));
}

#[cfg(unix)]
#[test]
fn shell_times_out_pipelines() {
    let (_dir, ws) = workspace();
    let start = Instant::now();
    let (output, timed_out) = ws
        .shell("sleep 10 | sleep 10", ws.timeout.unwrap(), &|| false)
        .unwrap();
    assert!(timed_out);
    assert!(output.contains("timed_out: true"), "{output}");
    assert!(
        output.contains("elapsed:") && output.contains("Do not retry"),
        "{output}"
    );
    assert!(start.elapsed() < Duration::from_secs(3));
}

#[cfg(unix)]
#[test]
fn shell_drains_large_output_without_deadlock() {
    let (_dir, mut ws) = workspace();
    ws.timeout = Some(Duration::from_secs(5));
    let (output, _) = ws
        .shell("head -c 100000 /dev/zero", ws.timeout.unwrap(), &|| false)
        .unwrap();
    assert!(output.contains("timed_out: false"));
    assert!(output.contains("[truncated]"));
    assert!(output.len() < ws.io_limit + 500);
}

#[test]
fn shell_default_allows_long_builds_and_distinguishes_explicit_zero() {
    assert_eq!(Args::try_parse_from(["i"]).unwrap().timeout, None);
    assert_eq!(
        Args::try_parse_from(["i", "--timeout", "0"])
            .unwrap()
            .timeout,
        Some(0)
    );
    assert_eq!(
        shell_call_timeout(&json!({}), None).unwrap(),
        Duration::from_secs(120)
    );
    assert_eq!(
        shell_call_timeout(&json!({"timeout_seconds":600}), None).unwrap(),
        Duration::from_secs(600)
    );
    assert_eq!(
        Args::try_parse_from(["i", "--timeout", "75"])
            .unwrap()
            .timeout,
        Some(75)
    );
}

#[test]
fn shell_call_timeout_only_tightens_a_configured_host_limit() {
    let host = Duration::from_secs(10);
    assert_eq!(
        shell_call_timeout(&json!({}), Some(Duration::ZERO)).unwrap(),
        Duration::ZERO
    );
    assert_eq!(shell_call_timeout(&json!({}), Some(host)).unwrap(), host);
    assert_eq!(
        shell_call_timeout(&json!({"timeout_seconds":20}), Some(host)).unwrap(),
        host
    );
    for host in [Some(host), Some(Duration::ZERO), None] {
        assert_eq!(
            shell_call_timeout(&json!({"timeout_seconds":1}), host).unwrap(),
            Duration::from_secs(1)
        );
        for invalid in [json!(0), json!(-1), json!("2"), json!(1.5), json!(86401)] {
            assert!(shell_call_timeout(&json!({"timeout_seconds":invalid}), host).is_err());
        }
    }
}

#[cfg(unix)]
#[test]
fn shell_without_timeout_runs_to_completion_or_explicit_cancellation() {
    let (_dir, ws) = workspace();
    let (output, _) = ws
        .shell("printf completed", Duration::ZERO, &|| false)
        .unwrap();
    assert!(
        output.contains("timed_out: false")
            && output.contains("timeout: none")
            && output.contains("completed")
    );
    let start = Instant::now();
    let (output, timed_out) = ws
        .shell("sleep 10 | sleep 10", Duration::ZERO, &|| {
            start.elapsed() >= Duration::from_millis(100)
        })
        .unwrap();
    assert!(!timed_out);
    assert!(
        output.contains("timed_out: false; cancelled: true"),
        "{output}"
    );
    assert!(start.elapsed() < Duration::from_secs(3));
}
#[test]
fn reconnect_delay_doubles_until_five_minutes() {
    let delays: Vec<_> = (0..12)
        .map(|attempt| reconnect_delay(attempt).as_secs())
        .collect();
    assert_eq!(delays, [1, 2, 4, 8, 16, 32, 64, 128, 256, 300, 300, 300]);
    assert_eq!(reconnect_delay(u32::MAX).as_secs(), 300);
    assert_eq!(reconnect_with_jitter(0, 100), Duration::from_secs(1));
    assert_eq!(reconnect_with_jitter(12, 0), Duration::from_secs(300));
    assert_eq!(reconnect_with_jitter(12, 60), Duration::from_secs(240));
}
#[test]
#[ignore = "local disk benchmark; no model requests"]
fn measure_session_checkpoints_and_recovery() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("benchmark.json");
    let root = dir.path();
    for mib in [1, 8, 32] {
        let messages = [
            json!({"role":"system","content":"benchmark"}),
            json!({"role":"user","content":"measure persistence"}),
            json!({"role":"assistant","content":"x".repeat(mib * 1024 * 1024)}),
        ];
        let journal = json!({
            "assistant":{"role":"assistant","content":null,"tool_calls":[{"id":"benchmark","type":"function",
                "function":{"name":"read","arguments":"{}"}}]},
            "calls":[{"id":"benchmark","status":"waiting_approval"}],
        });
        let mut writes = Vec::new();
        let mut reads = Vec::new();
        let wal_path = dir.path().join("wal.json");
        let mut writer = i_session::session_log::Writer::open(&wal_path, root).unwrap();
        writer.commit(&messages, &Value::Null).unwrap();
        let mut wal_writes = Vec::new();
        let mut wal_reads = Vec::new();
        let mut bytes = 0;
        for _ in 0..12 {
            let started = std::time::Instant::now();
            super::save_session_state(Some(&path), root, &messages, Some(&journal), &Value::Null)
                .unwrap();
            writes.push(started.elapsed().as_secs_f64() * 1000.0);
            bytes = std::fs::metadata(&path).unwrap().len();
            let started = std::time::Instant::now();
            let (recovered, _) = super::load_session_checkpoint(Some(&path), root).unwrap();
            reads.push(started.elapsed().as_secs_f64() * 1000.0);
            assert!(
                recovered.last().unwrap()["content"]
                    .as_str()
                    .unwrap()
                    .contains("not executed")
            );
            writer.begin(&json!({"assistant":journal["assistant"],"calls":[{"id":"benchmark","status":"pending"}]})).unwrap();
            let started = std::time::Instant::now();
            writer.tool("benchmark", "waiting_approval", None).unwrap();
            wal_writes.push(started.elapsed().as_secs_f64() * 1000.0);
            let started = std::time::Instant::now();
            let (recovered, _) = super::load_session_checkpoint(Some(&wal_path), root).unwrap();
            wal_reads.push(started.elapsed().as_secs_f64() * 1000.0);
            assert!(
                recovered.last().unwrap()["content"]
                    .as_str()
                    .unwrap()
                    .contains("not executed")
            );
            writer.commit(&messages, &Value::Null).unwrap();
        }
        let stats = |mut values: Vec<f64>| {
            values.sort_by(f64::total_cmp);
            json!({"p50": values[values.len().div_ceil(2)-1], "p95":values[(values.len()*95).div_ceil(100)-1]})
        };
        let log = std::fs::read_dir(root)
            .unwrap()
            .filter_map(|entry| entry.ok())
            .find(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("wal.json.journal-")
            })
            .unwrap();
        let log = std::fs::read_to_string(log.path()).unwrap();
        let status_bytes = log
            .lines()
            .find(|line| line.contains("\"op\":\"tool\""))
            .unwrap()
            .len()
            + 1;
        println!(
            "SESSION_BENCH {}",
            json!({"mib":mib,"samples":12,"bytes_per_checkpoint":bytes,
            "checkpoint_ms":stats(writes),"resume_ms":stats(reads),"wal_status_bytes":status_bytes,
            "wal_status_ms":stats(wal_writes),"wal_resume_ms":stats(wal_reads)})
        );
        drop(writer);
        std::fs::remove_file(&wal_path).unwrap();
        i_session::session_log::remove_log(&wal_path).unwrap();
    }
}

#[cfg(unix)]
#[test]
fn module_upgrades_are_lazy_and_release_the_worker_on_unload() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("plugins.json");
    let script = "import json,os,sys\nfor line in sys.stdin:\n print(json.dumps({'id':json.loads(line)['id'],'data':{'pid':os.getpid()}}),flush=True)";
    for version in 1..=6 {
        fs::write(dir.path().join("sample.json"), json!({"id":"sample","version":version,"tools":[{"name":"example","description":"Example","parameters":{"type":"object"}}]}).to_string()).unwrap();
        let write_manifest = |disabled: bool| {
            fs::write(&path,json!({"tools":[],"modules":{"sample":{"declaration":"sample.json","exec":["/usr/bin/env","python3","-c",script],"grants":["tool:example"],"disabled":disabled}}}).to_string()).unwrap()
        };
        write_manifest(false);
        let plugins = load_plugins(Some(&path)).unwrap();
        assert_eq!(plugins.worker_count(), 0);
        let entry = &plugins.tools[0];
        assert_eq!(entry["module_version"], version);
        let pid = plugins.call(entry, "tool", json!({})).unwrap()["pid"]
            .as_u64()
            .unwrap();
        assert_eq!(plugins.worker_count(), 1);
        drop(plugins);
        write_manifest(true);
        assert!(load_plugins(Some(&path)).unwrap().tools.is_empty());
        assert!(
            !Command::new("kill")
                .args(["-0", &pid.to_string()])
                .stderr(Stdio::null())
                .status()
                .unwrap()
                .success()
        );
    }
}
