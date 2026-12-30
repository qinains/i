use super::*;

#[test]
fn child_admission_rechecks_scoped_denials_and_current_catalog() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let paths = AppPaths {
        config_dir: root.into(),
        cache_dir: root.into(),
        data_dir: root.into(),
        runtime_dir: root.into(),
    };
    let scope = "c".repeat(64);
    let generation = "a".repeat(32);
    let mut catalog = json!({
        "checked_at":std::time::UNIX_EPOCH.elapsed()?.as_secs(),
        "generations":{"analyst":generation},
        "models":{"analyst":{"context_window":4096,"supported_reasoning_efforts":["high"]}}
    });
    let file = root.join(format!("model-facts-{scope}.json"));
    fs::write(&file, catalog.to_string())?;
    let key = policy::Model::catalog(
        "claude",
        &scope,
        "analyst",
        "high",
        &json!({"generation":generation}),
    )
    .key;
    let settings: Settings = serde_json::from_value(json!({
        "global":{"routing":true,"collaboration":true,"delegate":true,"child_routing":true,
                  "requests":5,"concurrency":2,"micros":100000},
        "models":{(key):"analyst"},"min_quality":0,"min_reliability":0,"context_tokens":1024
    }))?;
    let resources = serde_json::from_value(json!({
        "rates":{"analyst":{"input":2,"cached":1,"output":4}}
    }))?;
    let pick = |provider: &str, task: Value| {
        let p = settings.resolve(root, None, &serde_json::from_value(task)?)?;
        ChildRouter {
            provider: provider.into(),
            effort: "high".into(),
            manual: false,
        }
        .select(
            &settings,
            &p,
            Request {
                paths: &paths,
                scope: Some(&scope),
                model: "parent",
                resources: &resources,
                input: 128,
                output: 256,
            },
        )
    };
    let allowed = pick("claude", json!({}))?;
    assert_eq!(allowed.model, "analyst");
    assert_eq!(allowed.quote, 1280);
    assert!(pick("unsupported", json!({})).is_err());
    for deny in [
        json!({"delegate":false}),
        json!({"local_only":true}),
        json!({"allow":[]}),
    ] {
        assert!(pick("claude", deny).is_err());
    }
    catalog["models"]["analyst"]["supported_reasoning_efforts"] = json!(["low"]);
    fs::write(&file, catalog.to_string())?;
    assert!(pick("claude", json!({})).is_err());
    catalog["models"]["analyst"]["supported_reasoning_efforts"] = json!(["high"]);
    catalog["checked_at"] = json!(0);
    fs::write(&file, catalog.to_string())?;
    assert!(pick("claude", json!({})).is_err());
    assert_eq!(fs::read_to_string(file)?, catalog.to_string());
    Ok(())
}

#[tokio::test]
async fn truncated_http_body_is_network_not_model_error() -> Result<()> {
    use std::io::{BufRead, BufReader, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    let url = format!("http://{}/", listener.local_addr()?);
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()?;
    let server = std::thread::spawn(move || -> std::io::Result<()> {
        let (mut socket, _) = listener.accept()?;
        socket.set_read_timeout(Some(Duration::from_secs(5)))?;
        for line in BufReader::new(&socket).lines() {
            if line?.is_empty() {
                break;
            }
        }
        socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 32\r\nConnection: close\r\n\r\n{")
    });
    let response = client.get(url).send().await?;
    let error = response
        .bytes()
        .await
        .context(blockers::Kind::ProviderInvalidResponse)
        .unwrap_err();
    server.join().unwrap()?;
    let selection = Selection {
        goal_task: None,
        receipts: Default::default(),
        reliability: 100,
        model: "analyst".into(),
        quote: 1280,
        input: 128,
        work: None,
        profile: None,
        reason: String::new(),
    };
    assert_eq!(selection.failure(&error), "network");
    Ok(())
}
