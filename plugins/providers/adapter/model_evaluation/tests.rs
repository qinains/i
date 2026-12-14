use super::*;

#[test]
#[ignore = "explicitly opted-in synthetic probes on current managed account; up to six paid requests"]
fn live_managed_synthetic_probes() -> Result<()> {
    let Ok(expected) = std::env::var("I_LIVE_MODEL_PROBE") else {
        return Ok(());
    };
    let mut paths = AppPaths::desktop()?;
    let config = model_settings::current(&paths, &[])?;
    managed::validate(&paths, &config)?;
    ensure!(config["model"] == expected, "unexpected selected model");
    let temp = tempfile::tempdir()?;
    paths.cache_dir = temp.path().to_owned();
    let mut backend = Vec::new();
    let mut menu = crate::connections::Menu::default();
    for cmd in ["/model check", "/model test tools", "/model test"] {
        let mut job = None;
        command(
            &mut job,
            &paths,
            &backend,
            &cmd.split_whitespace().skip(1).collect::<Vec<_>>(),
        )?;
        while job.is_some() {
            thread::sleep(std::time::Duration::from_millis(50));
            Job::poll(&mut job)?;
        }
        let result = menu
            .handle("/model capabilities", &paths, &mut backend, false)?
            .unwrap();
        println!("{result}");
        ensure!(result.contains("catalog fresh"), "catalog check failed");
        if cmd != "/model check" {
            ensure!(
                result.contains("0 API/transport errors"),
                "managed probe transport error"
            );
        }
    }
    Ok(())
}

fn output(images: &str) -> Value {
    json!({"model":"fixture","provider":"deepseek","version":1,"dry_run":false,"max_requests":4,"requests":4,
        "attempts":[{"status":"ok","input_tokens":88,"output_tokens":5,"cached_tokens":0},
                    {"status":"ok","input_tokens":90,"output_tokens":5,"cached_tokens":64},
                    {"status":"ok","input_tokens":5,"output_tokens":3,"cached_tokens":0},
                    {"status":if images=="unsupported"{"http_error"}else{"ok"},"probe":"images","input_tokens":30,"cached_tokens":0,"output_tokens":2}],
        "capabilities":{"tools":"pass","parallel_tools":"unknown","cache":"pass","images":images,"json":"pass","calculation":"fail"},
        "unexpected":"not persisted"})
}

#[test]
fn explicit_rejections_require_same_generation_and_valid_age() {
    let mut data = Ledger::default();
    let mut facts = json!({"name":"DeepSeek-Flash","supports_vision":true,"generation":"a"});
    let time = now();
    for (outcome, hidden) in [
        ("fail", false),
        ("unsupported", false),
        ("unknown", false),
        ("unsupported", true),
        ("unknown", true),
        ("fail", true),
        ("pass", false),
        ("unsupported", false),
        ("unsupported", true),
    ] {
        let mut sample = Sample::parse(&output(outcome), "fixture", true, &facts).unwrap();
        sample.at = time;
        data.tests.push(sample);
        assert_eq!(data.hide_image_tool(&facts, time, "none"), hidden);
        assert!(!data.hide_image_tool(&facts, time, "high"));
    }
    assert!(!data.hide_image_tool(&facts, time + 2 * PERIOD, "none"));
    assert!(!data.hide_image_tool(&facts, time - 1, "none"));
    facts["generation"] = json!("b");
    assert!(!data.hide_image_tool(&facts, time, "none"));
}

#[test]
fn drift_requires_repeated_evidence_within_the_same_mode_and_generation() {
    let mut data = Ledger::default();
    let facts = json!({"generation":"a"});
    for outcome in ["pass", "pass", "unknown", "fail", "fail"] {
        assert!(data.drift(&facts, now(), "none").is_empty());
        data.tests
            .push(Sample::parse(&output(outcome), "fixture", true, &facts).unwrap());
    }
    assert_eq!(data.drift(&facts, now(), "none"), ["images: pass -> fail"]);
    assert!(data.drift(&facts, now(), "high").is_empty());
    assert!(
        data.drift(&json!({"generation":"b"}), now(), "none")
            .is_empty()
    );
}

#[test]
fn probe_records_allowlisted_evidence_not_text_and_fails_closed_on_limit() {
    let mut reply = output("pass");
    let sample = Sample::parse(&reply, "fixture", true, &Value::Null).unwrap();
    assert_eq!(
        (sample.input, sample.cached, sample.output),
        (Some(213), Some(64), Some(15))
    );
    assert!(!json!(sample).to_string().contains("not persisted"));
    assert!(Sample::parse(&reply, "fixture", false, &Value::Null).is_err());
    assert!(Sample::parse(&reply, "other", true, &Value::Null).is_err());
    reply["attempts"][0]["input_tokens"] = Value::Null;
    assert!(
        Sample::parse(&reply, "fixture", true, &Value::Null)
            .unwrap()
            .input
            .is_none()
    );
    reply["requests"] = json!(5);
    assert!(Sample::parse(&reply, "fixture", true, &Value::Null).is_err());
}

#[test]
fn automatic_reservations_are_opt_in_atomic_and_survive_restart() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("ledger.json");
    update(&file, |data| {
        assert!(!data.reserve(1, true));
        assert!(data.reserve(1, false));
        assert!(!data.reserve(3600, false));
        assert!(data.reserve(3601, false));
        data.automatic = true;
        Ok(())
    })
    .unwrap();
    thread::scope(|s| {
        let workers = (0..4)
            .map(|_| s.spawn(|| update(&file, |l| Ok(l.reserve(12, true))).unwrap()))
            .collect::<Vec<_>>();
        let count = workers
            .into_iter()
            .map(|w| w.join().unwrap())
            .filter(|ok| *ok)
            .count();
        assert_eq!(count, 1);
    });
    let mut ledger = load(&file).unwrap();
    assert!(!ledger.reserve(12 + PERIOD - 1, true));
    assert!(ledger.reserve(12 + PERIOD, true));
    ledger.automatic = false;
    assert!(!ledger.reserve(12 + 2 * PERIOD, true));
}

#[test]
fn local_menu_reads_are_offline_and_do_not_change_settings() {
    let tmp = tempfile::tempdir().unwrap();
    let paths = AppPaths {
        config_dir: tmp.path().join("config"),
        cache_dir: tmp.path().join("cache"),
        data_dir: tmp.path().join("data"),
        runtime_dir: tmp.path().join("runtime"),
    };
    let mut backend: Vec<_> = [
        "--api-key",
        "never-print-fixture",
        "--model",
        "fixture",
        "--protocol",
        "deepseek",
        "--base-url",
        "https://api.deepseek.com",
    ]
    .into_iter()
    .map(str::to_string)
    .collect();
    let original = backend.clone();
    let mut menu = crate::connections::Menu::default();
    for cmd in ["/model capabilities", "/model history"] {
        let answer = menu
            .handle(cmd, &paths, &mut backend, false)
            .unwrap()
            .unwrap();
        assert!(answer.contains("missing or stale"));
        assert!(!answer.contains("never-print-fixture"));
        assert!(!menu.working());
    }
    assert!(
        menu.handle("/model test auto typo", &paths, &mut backend, false)
            .is_err()
    );
    assert!(!paths.config_dir.exists() && !paths.cache_dir.exists());
    assert_eq!(backend, original);
    let account = model_caps::config_scope(&json!({}), &backend).unwrap();
    let file = path(&paths, &account, "fixture").unwrap();
    let catalog = json!({"data":[{"id":"fixture","name":"DeepSeek-Flash","context_window":1048576,"input_modalities":["text","image"]}]});
    model_caps::remember(&paths, &account, &catalog).unwrap();
    assert!(maintain(&paths, &backend).is_none());
    update(&file, |l| {
        l.activity.push(activity::Activity {
            generation: Some("old".into()),
            requests: 12,
            ..Default::default()
        });
        Ok(())
    })
    .unwrap();
    let local = menu
        .handle("/model capabilities", &paths, &mut backend, false)
        .unwrap()
        .unwrap();
    assert!(local.contains("images yes") && !local.contains("12 requests"));
    let history = menu
        .handle("/model history", &paths, &mut backend, false)
        .unwrap()
        .unwrap();
    assert!(history.contains("12 requests"));
    assert_ne!(file, path(&paths, &account, "other").unwrap());
    fs::create_dir_all(&paths.config_dir).unwrap();
    let settings = paths.config_dir.join("config.json");
    let text = json!({"proxy":""}).to_string();
    fs::write(&settings, &text).unwrap();
    menu.handle("/model test auto on", &paths, &mut backend, false)
        .unwrap();
    assert!(load(&file).unwrap().automatic);
    let enabled = load(&file).unwrap();
    assert!(enabled.enabled("auto") && !enabled.enabled("high"));
    // Missing catalog entries must not start a new background worker each turn.
    model_caps::remember(&paths, &account, &json!({"data":[{"id":"other"}]})).unwrap();
    assert!(maintain(&paths, &backend).is_none());
    menu.handle("/model test auto off", &paths, &mut backend, false)
        .unwrap();
    assert!(!load(&file).unwrap().automatic);
    model_caps::remember(&paths, &account, &catalog).unwrap();
    backend[1] = "different-key".into();
    let other = menu
        .handle("/model history", &paths, &mut backend, false)
        .unwrap()
        .unwrap();
    assert!(!other.contains("12 requests") && !other.contains("DeepSeek-Flash"));
    *backend.last_mut().unwrap() = "http://127.0.0.1:1".into();
    assert!(maintain(&paths, &backend).is_none());
    assert!(
        menu.handle("/model test", &paths, &mut backend, false)
            .is_err()
    );
    assert_eq!(fs::read_to_string(settings).unwrap(), text);
}
