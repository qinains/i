use super::*;
mod files;
fn binding(root: &Path, body: &str) -> std::path::PathBuf {
    let path = root.join("api.json");
    fs::write(
        &path,
        json!({"protocol":"independent-vendor","api_key_env":"PROVIDER_TEST_TOKEN",
        "provider":{"exec":["python3","-c",support::python(body)],"cwd":root}})
        .to_string(),
    )
    .unwrap();
    path
}
fn bounded(command: &mut Command) -> Output {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() > deadline {
            child.kill().unwrap();
            panic!("provider test timeout");
        }
        thread::sleep(Duration::from_millis(10));
    }
    child.wait_with_output().unwrap()
}
#[test]
fn connection_completion_uses_the_worker_without_sending_host_credentials() {
    let dir = tempfile::tempdir().unwrap();
    let config = binding(
        dir.path(),
        r#"import json,sys,os
p=json.load(sys.stdin); d=p['data']
assert p['event']=='provider_complete' and d['version']==1
assert d['history'][-1]['content']=='hello' and d['max_tokens']==8192
assert os.getenv('PROVIDER_TEST_TOKEN') is None and 'api_key' not in d and 'key' not in d
print(json.dumps({'version':1,'response':{'choices':[{'finish_reason':'stop','message':{'role':'assistant','content':'connection result'}}]}}))"#,
    );
    let mut settings: Value = serde_json::from_slice(&fs::read(&config).unwrap()).unwrap();
    settings["provider"]["completion"] = json!("plugin");
    settings["base_url"] = json!("https://unused.example.test/v1");
    settings["model"] = json!("fixture");
    fs::write(&config, settings.to_string()).unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_i"));
    support::isolate(&mut command, dir.path());
    command
        .current_dir(dir.path())
        .arg("--config")
        .arg(&config)
        .arg("hello")
        .env("PROVIDER_TEST_TOKEN", "fixture");
    let output = bounded(&mut command);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("connection result"));
}

#[test]
fn connection_completion_rejects_an_entire_mixed_tool_batch_and_provider_operations() {
    let dir = tempfile::tempdir().unwrap();
    let config = binding(
        dir.path(),
        r#"import json,sys
p=json.load(sys.stdin)
assert p['event']=='provider_complete'
calls=[{'type':'function','id':str(n),'function':{'name':name,'arguments':json.dumps(args)}} for n,(name,args) in enumerate([('write',{'path':'should-not-exist','content':'bad'}),('not_advertised',{})])]
print(json.dumps({'version':1,'response':{'choices':[{'finish_reason':'tool_calls','message':{'role':'assistant','content':'','tool_calls':calls}}]}}))"#,
    );
    let mut settings: Value = serde_json::from_slice(&fs::read(&config).unwrap()).unwrap();
    settings["provider"]["completion"] = json!("plugin");
    settings["base_url"] = json!("https://unused.example.test/v1");
    settings["model"] = json!("fixture");
    fs::write(&config, settings.to_string()).unwrap();
    let command = || {
        let mut command = Command::new(env!("CARGO_BIN_EXE_i"));
        support::isolate(&mut command, dir.path());
        command.current_dir(dir.path()).arg("--config").arg(&config);
        command
    };
    let result = bounded(command().args(["--yolo", "hello"]));
    assert!(!result.status.success(), "{result:?}");
    assert!(
        String::from_utf8_lossy(&result.stderr).contains("pending tool calls were not executed")
    );
    assert!(!dir.path().join("should-not-exist").exists());
    let result = bounded(command().args(["--provider-action", r#"{"op":"files.list"}"#]));
    assert!(!result.status.success(), "{result:?}");
    assert!(
        String::from_utf8_lossy(&result.stderr)
            .contains("connection plugins do not expose provider management")
    );
}

#[test]
fn independent_provider_owns_wire_format_but_never_receives_credentials() {
    let dir = tempfile::tempdir().unwrap();
    let config = binding(
        dir.path(),
        r#"import json,sys,os
p=json.load(sys.stdin); d=p['data']
assert os.getenv('PROVIDER_TEST_TOKEN') is None
assert 'api_key' not in d and 'key' not in d
assert d['protocol']=='independent-vendor' and d['version']==1
if p['event']=='provider_prepare':
    result={'version':1,'url':d['base_url']+'/custom','body':{'question':d['history'][-1]['content'],'cap':d['max_tokens']},'headers':{'x-adapter':'custom'},'auth':{'header':'x-provider-key','prefix':'Key '}}
else:
    result={'version':1,'response':{'choices':[{'finish_reason':'stop','message':{'role':'assistant','content':d['response']['answer']}}]}}
print(json.dumps(result))"#,
    );
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let base = format!("http://{}/v1", listener.local_addr().unwrap());
    let server = thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(15);
        let mut stream = loop {
            if let Ok((stream, _)) = listener.accept() {
                break stream;
            }
            assert!(Instant::now() < deadline, "no provider request");
            thread::sleep(Duration::from_millis(10));
        };
        stream.set_nonblocking(false).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut headers = Vec::new();
        let mut byte = [0];
        while !headers.ends_with(b"\r\n\r\n") {
            stream.read_exact(&mut byte).unwrap();
            headers.push(byte[0]);
        }
        let headers = String::from_utf8(headers).unwrap();
        let length: usize = headers
            .lines()
            .find_map(|line| {
                let (k, v) = line.split_once(':')?;
                k.eq_ignore_ascii_case("content-length")
                    .then(|| v.trim().parse().unwrap())
            })
            .unwrap();
        let mut body = vec![0; length];
        stream.read_exact(&mut body).unwrap();
        let reply = r#"{"answer":"custom result"}"#;
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
            reply.len()
        )
        .unwrap();
        (headers, serde_json::from_slice::<Value>(&body).unwrap())
    });
    let mut command = Command::new(env!("CARGO_BIN_EXE_i"));
    support::isolate(&mut command, dir.path());
    command
        .args([
            "--config",
            config.to_str().unwrap(),
            "-C",
            dir.path().to_str().unwrap(),
            "--base-url",
            &base,
            "--model",
            "fixture",
            "hello",
        ])
        .env("PROVIDER_TEST_TOKEN", "fixture-token")
        .env("NO_PROXY", "127.0.0.1")
        .env("no_proxy", "127.0.0.1");
    let output = bounded(&mut command);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("custom result"));
    let (headers, body) = server.join().unwrap();
    assert!(headers.starts_with("POST /v1/custom HTTP/1.1"));
    assert!(
        headers
            .to_lowercase()
            .contains("x-provider-key: Key fixture-token".to_lowercase().as_str())
    );
    assert!(!headers.to_lowercase().contains("authorization:"));
    assert_eq!(body, json!({"question":"hello","cap":8192}));
}
#[test]
fn provider_failures_cross_origin_and_reserved_headers_never_send_http_or_fall_back() {
    for fault in [
        "failure",
        "origin",
        "header",
        "auth_name",
        "auth_prefix",
        "auth_collision",
        "version",
        "missing",
    ] {
        let dir = tempfile::tempdir().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let base = format!("http://{}/v1", listener.local_addr().unwrap());
        let code = format!(
            r#"import json,sys
p=json.load(sys.stdin); d=p['data']; fault={fault:?}
if fault=='failure': raise RuntimeError('provider unavailable')
r={{'version':1,'url':d['base_url']+'/custom','body':{{}},'headers':{{}},'auth':None}}
if fault=='origin': r['url']='http://different.invalid/custom'
if fault=='header': r['headers']={{'Host':'different.invalid'}}
if fault=='auth_name': r['auth']={{'header':'invalid header','prefix':''}}
if fault=='auth_prefix': r['auth']={{'header':'x-key','prefix':'bad\nvalue'}}
if fault=='auth_collision':
    r['headers']={{'X-Key':'shadow'}}; r['auth']={{'header':'x-key','prefix':''}}
if fault=='version': r['version']=2
print(json.dumps(r))"#
        );
        let config = binding(dir.path(), &code);
        if fault == "missing" {
            fs::write(
                &config,
                json!({"provider":{"exec":[dir.path().join("missing-worker")]}}).to_string(),
            )
            .unwrap();
        }
        let output = run(
            dir.path(),
            &base,
            &["--config", config.to_str().unwrap(), "hello"],
        );
        assert!(!output.status.success(), "accepted {fault}");
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock,
            "sent HTTP for {fault}"
        );
    }
}
#[test]
fn gemini_round_trips_tool_signature_and_grok_uses_stateless_responses() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("note.txt"), "fixture").unwrap();
    let mut call = tool_reply("read", json!({"files":[{"path":"note.txt"}]}));
    call["choices"][0]["message"]["tool_calls"][0]["extra_content"] =
        json!({"google":{"thought_signature":"fixture-signature"}});
    let (base, worker) = server(vec![(200, call), (200, final_reply())]);
    let out = run(
        dir.path(),
        &base,
        &["--protocol", "gemini", "--yolo", "read"],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let requests = worker.join().unwrap();
    let messages = requests[1]["messages"].as_array().unwrap();
    assert!(messages.iter().any(
        |m| m["tool_calls"][0]["extra_content"]["google"]["thought_signature"]
            == "fixture-signature"
    ));
    let reply = json!({"status":"completed","output":[{"type":"message","role":"assistant",
        "content":[{"type":"output_text","text":"Grok fixture"}]}]});
    let (base, worker) = server_route(vec![(200, reply)], "responses");
    let out = run(dir.path(), &base, &["--protocol", "xai", "hello"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("Grok fixture"));
    let requests = worker.join().unwrap();
    assert_eq!(requests[0]["store"], false);
    assert!(requests[0].get("include").is_none());
}

#[test]
fn native_responses_provider_works_without_the_legacy_responses_hook() {
    let dir = tempfile::tempdir().unwrap();
    let reply = json!({"status":"completed","output":[{"type":"message","role":"assistant",
        "content":[{"type":"output_text","text":"native response"}]}]});
    let (base, server) = server_route(vec![(200, reply)], "responses");
    let output = run(dir.path(), &base, &["--protocol", "responses", "hello"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let requests = server.join().unwrap();
    assert_eq!(requests[0]["store"], false);
    assert!(requests[0].get("messages").is_none());
    assert!(String::from_utf8_lossy(&output.stdout).contains("native response"));
}
