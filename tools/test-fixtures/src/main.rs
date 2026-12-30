use serde_json::{Value, json};
use std::{
    fs,
    io::{self, BufRead, Write},
    path::Path,
    thread,
    time::Duration,
};

mod pty;
mod scenarios;

fn append(path: &Path, text: &str) {
    use std::fs::OpenOptions;
    OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .unwrap()
        .write_all(text.as_bytes())
        .unwrap();
}

fn handle(mode: &str, config: &Value, event: &Value, count: u64) -> Result<Value, String> {
    let data = &event["data"];
    Ok(match mode {
        "analysis-filter" => {
            let serialized = data.to_string();
            assert!(data.get("api_key").is_none());
            for denied in config["denied"].as_array().unwrap() {
                assert!(!serialized.contains(denied.as_str().unwrap()));
            }
            if config["phases"] == true {
                assert!(data.get("history").is_none());
                if event["event"] == "analysis_prepare" {
                    assert_eq!(data["transcript"]["messages"][0]["role"], "user");
                    json!({"summary":"local reflection","state":{"prepared":true}})
                } else {
                    assert_eq!(event["event"], "analysis_result");
                    assert_eq!(data["state"]["prepared"], true);
                    json!({"summary":format!("{} checked",data["summary"].as_str().unwrap())})
                }
            } else {
                json!({"summary":config["summary"]})
            }
        }
        "analysis-policy" => {
            if event["event"] == "analysis_prepare" {
                json!({"prompt":"Review the evidence; no actions"})
            } else {
                data.clone()
            }
        }
        "analysis-provider" | "connection-provider" => {
            assert_eq!(event["event"], "provider_complete");
            assert!(data.get("api_key").is_none());
            if mode == "analysis-provider" {
                assert_eq!(data["compact"], true);
                assert_eq!(data["tools"], json!([]));
                assert_eq!(data["plugin_tools"], json!([]));
                assert!(!data.to_string().contains("HOST_SECRET"));
            }
            let reason = config["reason"].as_str().unwrap_or("stop");
            let mut message = json!({"role":"assistant","content":config["content"]});
            if reason == "tool_calls" {
                message["tool_calls"] = json!([{"id":"blocked","type":"function","function":{"name":"write","arguments":"{}"}}]);
            }
            json!({"version":1,"response":{"choices":[{"finish_reason":reason,"message":message}]}})
        }
        "pool" => {
            json!({"pid":std::process::id(),"n":count,"cwd":std::env::current_dir().unwrap()})
        }
        "effect-error" => {
            append(Path::new("effects"), &format!("{}\n", std::process::id()));
            return Err("side effect already happened".into());
        }
        "append-tool" => {
            append(
                &Path::new(event["workspace"].as_str().unwrap()).join("calls.txt"),
                "once\n",
            );
            json!({"output":"done"})
        }
        _ => {
            return scenarios::handle(mode, config, event, count)
                .unwrap_or_else(|| Err("unknown fixture mode".into()));
        }
    })
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mode = args.get(1).expect("fixture mode required");
    if mode == "--data-dir" {
        let directory = Path::new(&args[2]);
        fs::create_dir_all(directory).unwrap();
        let owner = std::env::current_exe().unwrap();
        let owner = owner.parent().unwrap();
        if let Ok(expected) = fs::read_to_string(owner.join("expected-proxy")) {
            assert_eq!(std::env::var("HTTPS_PROXY").unwrap(), expected);
            assert_eq!(std::env::var("https_proxy").unwrap(), expected);
            assert_eq!(
                std::env::var("NO_PROXY").unwrap(),
                "localhost,127.0.0.1,::1"
            );
            append(&owner.join("proxy-phases"), &format!("{}\n", args[3]));
        }
        match args[3].as_str() {
            "login" => {
                if std::env::current_exe()
                    .unwrap()
                    .parent()
                    .unwrap()
                    .join("slow-login")
                    .exists()
                {
                    thread::sleep(Duration::from_secs(5));
                }
                if std::env::current_exe()
                    .unwrap()
                    .parent()
                    .unwrap()
                    .join("deny-login")
                    .exists()
                {
                    eprintln!("fixture login rejected (HTTP 401)");
                    std::process::exit(1);
                }
                fs::write(directory.join("active-account"), "account-B").unwrap();
                println!("{}", json!({"signed_in":true,"id":"fixture-account"}));
            }
            "models" => {
                if owner.join("deny-models").exists() {
                    eprintln!(
                        "ChatGPT session refresh failed (HTTP 400): session renewal was rejected; run /login chatgpt"
                    );
                    std::process::exit(1);
                }
                if let Ok(catalog) = fs::read_to_string(owner.join("model-catalog.json")) {
                    println!("{catalog}");
                    return;
                }
                println!(
                    "{}",
                    json!({"models":[{"slug":"fixture-model","visibility":"list"},{"slug":"gpt-6.2-sol","visibility":"list"},{"slug":"hidden-model","visibility":"hide"}]})
                );
            }
            "status" => println!("{}", json!({"active":"fixture-account","accounts":[]})),
            "logout" => println!(
                "{}",
                json!({"signed_out":true,"remote_revocation_confirmed":false})
            ),
            "worker" => {
                for line in io::stdin().lock().lines() {
                    let request: Value = serde_json::from_str(&line.unwrap()).unwrap();
                    assert_eq!(request["event"], "provider_complete");
                    assert!(request["data"].get("api_key").is_none());
                    let auth_failures = owner.join("signing-keys-failures");
                    if let Ok(count) = fs::read_to_string(&auth_failures) {
                        assert_eq!(request["data"]["host_retries_signing_keys"], true);
                        let count: u32 = count.parse().unwrap();
                        if count > 0 {
                            fs::write(&auth_failures, (count - 1).to_string()).unwrap();
                            println!(
                                "{}",
                                json!({"id":request["id"],"error":"fixture signing keys failure","error_kind":"auth_signing_keys_unavailable"})
                            );
                            continue;
                        }
                    }
                    let refresh_failures = owner.join("refresh-failures");
                    if let Ok(count) = fs::read_to_string(&refresh_failures) {
                        let count: u32 = count.parse().unwrap();
                        if count > 0 {
                            fs::write(&refresh_failures, (count - 1).to_string()).unwrap();
                            let delay = fs::read_to_string(owner.join("refresh-retry-after"))
                                .ok()
                                .and_then(|seconds| seconds.parse::<u64>().ok())
                                .unwrap_or(2);
                            println!(
                                "{}",
                                json!({"id":request["id"],"error":"fixture refresh rejection",
                                "error_kind":"auth_refresh_not_applied","retry_after_seconds":delay})
                            );
                            continue;
                        }
                    }
                    if let Ok(mode) = fs::read_to_string(owner.join("check-worker-reuse")) {
                        let pid = std::process::id().to_string();
                        if request["data"]["history"]
                            .as_array()
                            .unwrap()
                            .iter()
                            .any(|m| m["role"] == "tool")
                        {
                            let first =
                                fs::read_to_string(owner.join("first-model-worker")).unwrap();
                            if mode == "change-proxy" {
                                assert_ne!(pid, first);
                                assert_eq!(request["id"], 1);
                                assert_eq!(
                                    std::env::var("HTTPS_PROXY").unwrap(),
                                    "http://127.0.0.1:4567"
                                );
                            } else {
                                assert_eq!(pid, first);
                                assert_eq!(request["id"], 2);
                            }
                        } else {
                            assert_eq!(request["id"], 1);
                            fs::write(owner.join("first-model-worker"), pid).unwrap();
                            if mode == "change-proxy" {
                                let config = owner.parent().unwrap().join("config/proxy.json");
                                fs::write(
                                    config,
                                    json!({"chatgpt":"http://127.0.0.1:4567"}).to_string(),
                                )
                                .unwrap();
                            }
                            println!(
                                "{}",
                                json!({"id":request["id"],"data":{"version":1,"response":{"choices":[{
                                    "finish_reason":"tool_calls","message":{"role":"assistant","content":"","tool_calls":[{
                                        "id":"fixture-status","type":"function","function":{"name":"runtime_status","arguments":"{}"}
                                    }]}
                                }],"usage":{"prompt_tokens":1200,"prompt_tokens_details":{"cached_tokens":0},"completion_tokens":12}}}})
                            );
                            continue;
                        }
                    }
                    let fault = owner.join("connect-failure-once");
                    if let Ok(sequence) = fs::read_to_string(&fault) {
                        let kind = if let Some((kind, rest)) = sequence.split_once('\n') {
                            fs::write(&fault, rest).unwrap();
                            kind
                        } else {
                            fs::remove_file(&fault).unwrap();
                            sequence.as_str()
                        };
                        if let Ok(previous) =
                            fs::read_to_string(owner.join("replayed-history.json"))
                        {
                            assert_eq!(request["data"]["history"].to_string(), previous);
                        }
                        fs::write(
                            owner.join("replayed-history.json"),
                            request["data"]["history"].to_string(),
                        )
                        .unwrap();
                        if let Some((phase, hint)) = kind.split_once('/') {
                            println!(
                                "{}",
                                json!({"id":request["id"],"error":"fixture failure",
                                    "diagnostic_phase":phase, "recovery_hint":hint})
                            );
                            continue;
                        }
                        let mut reply = json!({"id":request["id"],"error":"fixture connect failure","error_kind":kind});
                        if let Some((code, seconds)) = kind.split_once(':') {
                            reply["error_kind"] = json!(code);
                            reply["diagnostic_phase"] = json!("http_rejection");
                            reply["retry_after_seconds"] = json!(seconds.parse::<u64>().unwrap());
                        }
                        if matches!(
                            kind,
                            "unclassified_fixture_error"
                                | "response_body_interrupted"
                                | "function_arguments_interrupted"
                        ) {
                            reply["diagnostic_phase"] = json!("response_body");
                        }
                        println!("{reply}");
                        continue;
                    }
                    if let Ok(expected) = fs::read_to_string(owner.join("replayed-history.json")) {
                        assert_eq!(request["data"]["history"].to_string(), expected);
                        fs::remove_file(owner.join("replayed-history.json")).unwrap();
                    }
                    if let Ok(expected) =
                        fs::read_to_string(owner.join("expected-session-history.json"))
                    {
                        let expected: Value = serde_json::from_str(&expected).unwrap();
                        let user_messages: Vec<_> = request["data"]["history"]
                            .as_array()
                            .unwrap()
                            .iter()
                            .filter(|message| message["role"] == "user")
                            .map(|message| message["content"].clone())
                            .collect();
                        assert_eq!(json!(user_messages), expected);
                    }
                    if let Ok(expected) = fs::read_to_string(owner.join("expected-model.json")) {
                        let expected: Value = serde_json::from_str(&expected).unwrap();
                        assert_eq!(request["data"]["model"], expected["model"]);
                        assert_eq!(
                            request["data"]["extra_body"]["reasoning"]["effort"],
                            expected["effort"]
                        );
                    }
                    if let Ok(mode) = fs::read_to_string(owner.join("cache-prefix-fixture")) {
                        let inputs: Vec<_> = request["data"]["history"]
                            .as_array()
                            .unwrap()
                            .iter()
                            .filter(|message| message["role"] == "user")
                            .map(|message| message["content"].as_str().unwrap())
                            .collect();
                        let last = inputs.last().unwrap();
                        let count_path = owner.join("cache-prefix-count");
                        let index = fs::read_to_string(&count_path)
                            .ok()
                            .map(|text| text.parse::<u64>().unwrap())
                            .unwrap_or(0);
                        assert_eq!(
                            inputs.len() as u64,
                            if mode == "same" { index + 1 } else { 1 }
                        );
                        assert_eq!(
                            last.starts_with("Synthetic cache fixture"),
                            mode == "fresh" || index == 0
                        );
                        let prefix = inputs[0].split_once("\n\nDo not summarize").unwrap().0;
                        assert!(
                            !request["data"]["history"]
                                .to_string()
                                .contains("CACHE_PRIVATE_SENTINEL")
                        );
                        let first_prefix = owner.join("cache-prefix-expected");
                        if index == 0 {
                            fs::write(&first_prefix, prefix).unwrap();
                        } else {
                            assert_eq!(fs::read_to_string(&first_prefix).unwrap(), prefix);
                        }
                        let answer = last.rsplit_once("label: ").unwrap().1;
                        assert!(answer.starts_with(&format!("FIXTURE_{index}_")));
                        fs::write(count_path, (index + 1).to_string()).unwrap();
                        println!(
                            "{}",
                            json!({"id":request["id"],"data":{"version":1,"response":{
                                "choices":[{"finish_reason":"stop","message":{"role":"assistant","content":answer}}],
                                "usage":{"prompt_tokens":10000,"prompt_tokens_details":{"cached_tokens":if index == 0 {0} else {8000}},"completion_tokens":16}
                            }}})
                        );
                        continue;
                    }
                    println!(
                        "{}",
                        json!({"id":request["id"],"data":{"version":1,"response":{
                            "choices":[{"finish_reason":"stop","message":{"role":"assistant","content":"fixture connection reply"}}],
                            "usage":{"prompt_tokens":120,"prompt_tokens_details":{"cached_tokens":30},"completion_tokens":16}
                        }}})
                    );
                }
            }
            _ => panic!("unknown connection fixture command"),
        }
        return;
    }
    if mode == "console-menu-pty" {
        pty::run(args.get(2).expect("console binary required"));
        return;
    }
    let config: Value =
        serde_json::from_str(args.get(2).map(String::as_str).unwrap_or("{}")).unwrap();
    match mode.as_str() {
        "invalid-json" => {
            println!("not json");
            return;
        }
        "error-exit" => {
            eprintln!("fixture failure");
            std::process::exit(1);
        }
        "stderr-flood" => {
            io::stderr().write_all(&vec![b'x'; 30000]).unwrap();
            io::stderr().flush().unwrap();
            thread::sleep(Duration::from_secs(30));
            return;
        }
        "block-stdin" => {
            thread::sleep(Duration::from_millis(700));
            fs::write("late-effect", "bad").unwrap();
            return;
        }
        _ => {}
    }
    for (index, line) in io::stdin().lock().lines().enumerate() {
        let event: Value = serde_json::from_str(&line.unwrap()).unwrap();
        let id = event["id"].clone();
        let reply = match mode.as_str() {
            "mismatch" => json!({"id":id.as_u64().unwrap()+1,"data":{}}),
            "nonobject" => json!({"id":id,"data":[]}),
            "oversize" => {
                io::stdout()
                    .write_all(&vec![b'x'; 48 * 1024 * 1024 + 1])
                    .unwrap();
                io::stdout().flush().unwrap();
                return;
            }
            "eof" => return,
            _ => match handle(mode, &config, &event, index as u64 + 1) {
                Ok(data) => json!({"id":id,"data":data}),
                Err(error) => json!({"id":id,"error":error}),
            },
        };
        println!("{reply}");
        io::stdout().flush().unwrap();
    }
}
