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

#[test]
fn feedback_menu_updates_one_turn_and_work_evidence_stays_versioned() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let paths = AppPaths {
        config_dir: root.into(),
        cache_dir: root.into(),
        data_dir: root.into(),
        runtime_dir: root.into(),
    };
    let mut backend = [
        "--api-key",
        "fixture",
        "--model",
        "fixture",
        "--protocol",
        "deepseek",
        "--base-url",
        "https://api.deepseek.com",
    ]
    .map(str::to_string)
    .to_vec();
    let account = model_caps::config_scope(&json!({}), &backend).unwrap();
    model_caps::remember(
        &paths,
        &account,
        &json!({"data":[{"id":"fixture","context_window":16000}]}),
    )?;
    let generation = model_caps::report(&paths, &account, "fixture")["generation"]
        .as_str()
        .unwrap()
        .to_string();
    let file = path(&paths, &account, "fixture")?;
    let id = uuid::Uuid::new_v4();
    let sample = || activity::Activity {
        turn: Some(uuid::Uuid::new_v4()),
        at: now(),
        requests: 1,
        work: Work::Edit,
        checked: Some(false),
        host_verified: true,
        effort: Some("auto".into()),
        generation: Some(generation.clone()),
        ..Default::default()
    };
    update(&file, |l| {
        l.activity = vec![
            activity::Activity {
                turn: Some(id),
                checked: Some(true),
                ..sample()
            },
            activity::Activity {
                generation: Some("old".into()),
                ..sample()
            },
            activity::Activity {
                effort: Some("high".into()),
                ..sample()
            },
            activity::Activity {
                work: Work::Inspect,
                ..sample()
            },
            activity::Activity { at: 1, ..sample() },
            activity::Activity {
                checked: None,
                ..sample()
            },
        ];
        Ok(())
    })?;
    let mut menu = crate::connections::Menu::default();
    let mut run = |cmd: &str| menu.handle(cmd, &paths, &mut backend, false);
    assert!(run("/model history")?.unwrap().contains(&id.to_string()));
    assert!(
        run("/model history")?
            .unwrap()
            .contains("rechecked after failure unknown")
    );
    for label in ["wrong", "incomplete", "good", "clear"] {
        run(&format!("/model feedback {id} {label}"))?;
        let history = run("/model history")?.unwrap();
        assert!(
            history.contains(match label {
                "clear" => "rated incomplete unknown",
                "incomplete" => "rated incomplete 1/1 (100.0%)",
                _ => "rated incomplete 0/1 (0.0%)",
            }),
            "{history}"
        );
        let l = load(&file)?;
        assert_eq!(
            json!(l.activity[0].feedback),
            if label == "clear" {
                Value::Null
            } else {
                json!(label)
            }
        );
        assert!(l.activity.iter().skip(1).all(|a| a.feedback.is_none()));
        let m = fleet_profile_for(
            &paths,
            &account,
            "deepseek",
            "fixture",
            "auto",
            Some(Work::Edit),
        )?;
        assert_eq!(m.verified, Some((1, 1)));
        assert_eq!(m.quality, 66);
    }
    let before = fs::read(&file)?;
    let history = run("/model history")?.unwrap();
    assert!(history.contains("checked tasks 1/2"), "{history}");
    assert!(run(&format!("/model feedback {id} typo")).is_err());
    assert!(run(&format!("/model feedback {} good", uuid::Uuid::new_v4())).is_err());
    assert_eq!(fs::read(&file)?, before);
    update(&file, |l| {
        l.activity.extend([
            activity::Activity {
                turn: Some(id),
                finished: true,
                elapsed_ms: 1,
                ..sample()
            },
            activity::Activity {
                at: now() + DAY,
                ..sample()
            },
            activity::Activity {
                requests: 0,
                ..sample()
            },
            activity::Activity {
                turn: None,
                ..sample()
            },
            activity::Activity {
                turn: None,
                finished: true,
                checked: Some(true),
                ..sample()
            },
            activity::Activity {
                turn: None,
                finished: true,
                ..sample()
            },
        ]);
        Ok(())
    })?;
    let saved = fs::read(&file)?;
    let m = fleet_profile_for(
        &paths,
        &account,
        "deepseek",
        "fixture",
        "auto",
        Some(Work::Edit),
    )?;
    assert_eq!(m.verified, Some((0, 0))); // Neither anonymous receipt is attributable.
    assert!(m.latency_missing);
    let history = run("/model history")?.unwrap();
    assert!(history.contains("checked tasks 0/1"), "{history}");
    assert_eq!(history.matches(&id.to_string()).count(), 2);
    assert!(run(&format!("/model feedback {id} good")).is_err());
    assert_eq!(fs::read(&file)?, saved);
    assert!(
        history.contains(
            "Routing Edit · checks 0/0 · negative 0/0 · feedback cap pending (need 5 more)"
        ),
        "{history}"
    );
    assert!(history.contains("Routing Inspect · checks 0/1"));
    let mut ids = Vec::new();
    update(&file, |l| {
        for _ in 0..5 {
            let a = activity::Activity {
                finished: true,
                checked: Some(true),
                ..sample()
            };
            ids.push(a.turn.unwrap());
            l.activity.push(a);
        }
        Ok(())
    })?;
    for id in &ids {
        run(&format!("/model feedback {id} wrong"))?;
    }
    for (label, expected) in [
        ("wrong", "5/5 · feedback cap 43.4%"),
        ("good", "4/5 · feedback cap 62.4%"),
        ("clear", "4/4 · feedback cap pending (need 1 more)"),
    ] {
        run(&format!("/model feedback {} {label}", ids[0]))?;
        let saved = fs::read(&file)?;
        let history = run("/model history")?.unwrap();
        assert!(
            history.contains(&format!("Routing Edit · checks 5/5 · negative {expected}")),
            "{history}"
        );
        assert!(
            !run("/model capabilities")?
                .unwrap()
                .contains("Routing Edit")
        );
        assert_eq!(fs::read(&file)?, saved);
    }
    assert!(!menu.working());
    Ok(())
}

#[test]
fn quality_route_uses_comparable_verified_confidence_from_ledger() -> Result<()> {
    use crate::fleet::policy::{Need, Policy, Strategy, choose};
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let paths = AppPaths {
        config_dir: root.into(),
        cache_dir: root.into(),
        data_dir: root.into(),
        runtime_dir: root.into(),
    };
    let scope = "a".repeat(64);
    model_caps::remember(
        &paths,
        &scope,
        &json!({"data":[{"id":"few","context_window":16000},{"id":"many","context_window":16000}]}),
    )?;
    let mut models = Vec::new();
    for (name, passed, n, cost) in [("few", 5, 5, 1), ("many", 16, 20, 2)] {
        let generation = model_caps::report(&paths, &scope, name)["generation"]
            .as_str()
            .unwrap()
            .to_string();
        update(&path(&paths, &scope, name)?, |ledger| {
            ledger.activity = (0..n)
                .map(|i| activity::Activity {
                    at: now(),
                    finished: true,
                    turn: Some(uuid::Uuid::new_v4()),
                    requests: 1,
                    checked: Some(i < passed),
                    host_verified: true,
                    work: Work::Edit,
                    effort: Some("auto".into()),
                    generation: Some(generation.clone()),
                    ..Default::default()
                })
                .collect();
            Ok(())
        })?;
        let mut m = fleet_profile_for(&paths, &scope, "deepseek", name, "auto", Some(Work::Edit))?;
        assert_eq!(m.verified, Some((passed, n)));
        m.authorized = true;
        m.cost_micros = Some(cost);
        models.push(m);
    }
    let mut policy = Policy {
        routing: true,
        work: Some(Work::Edit),
        strategy: Strategy::Quality,
        allow: models.iter().map(|m| m.key.clone()).collect(),
        requests: 1,
        micros: 2,
        concurrency: 1,
        ..Default::default()
    };
    let need = Need::default();
    assert_eq!(choose(&policy, &need, &models)?.0.model, "few");
    policy.evaluation = true;
    let (selected, why) = choose(&policy, &need, &models)?;
    assert_eq!(selected.model, "many");
    assert!(why.contains("Wilson 95% lower 58.4%") && why.contains("16/20"));
    policy.strategy = Strategy::Balanced;
    let (selected, why) = choose(&policy, &need, &models)?;
    assert_eq!(selected.model, "many");
    assert!(why.contains("Wilson 95% lower 58.4%") && why.contains("quality cap"));
    // A lower per-request quote can hide costly rework. Only use complete,
    // comparable reference costs, including the expense of failed turns.
    policy.strategy = Strategy::Economy;
    for (missing, expected) in [(true, "few"), (false, "many")] {
        let mut priced = Vec::new();
        for original in &models {
            let name = &original.model;
            let ledger_file = path(&paths, &scope, name)?;
            update(&ledger_file, |l| {
                for row in &mut l.activity {
                    row.cost = match (name.as_str(), row.checked) {
                        ("few", _) => Some(0.25),
                        (_, Some(false)) if missing => None,
                        (_, Some(false)) => Some(0.5),
                        _ => Some(0.0625),
                    };
                }
                Ok(())
            })?;
            let before = fs::read(&ledger_file)?;
            let mut item =
                fleet_profile_for(&paths, &scope, "deepseek", name, "auto", Some(Work::Edit))?;
            item.authorized = true;
            item.cost_micros = original.cost_micros;
            priced.push(item);
            assert_eq!(fs::read(&ledger_file)?, before);
        }
        let (winner, why) = choose(&policy, &need, &priced)?;
        assert_eq!(winner.model, expected, "{why}");
        assert_eq!(
            why.contains("reference USD/pass $0.187500"),
            !missing,
            "{why}"
        );
        assert_eq!(why.contains("success-adjusted quote"), missing);
        if !missing {
            for fixed in [
                Need {
                    manual: Some(&priced[0].key),
                    ..Default::default()
                },
                Need {
                    pinned: Some(&priced[0].key),
                    tool_cycle: true,
                    ..Default::default()
                },
            ] {
                let (winner, why) = choose(&policy, &fixed, &priced)?;
                assert_eq!(winner.model, "few");
                assert!(!why.contains("USD/pass"));
            }
            let mut probe = priced.clone();
            for cost in [0., -1., f64::INFINITY] {
                probe[0].reference_per_pass = Some(cost);
                let (winner, why) = choose(&policy, &need, &probe)?;
                assert_eq!(winner.model, "few");
                assert_eq!(why.contains("USD/pass"), cost == 0.);
            }
            probe[0].reference_per_pass = Some(0.000002);
            probe[1].reference_per_pass = Some(0.);
            assert_eq!(choose(&policy, &need, &probe)?.0.model, "few");
        }
        policy.micros = 1;
        assert_eq!(choose(&policy, &need, &priced)?.0.model, "few");
        policy.micros = 2;
        policy.evaluation = false;
        assert_eq!(choose(&policy, &need, &priced)?.0.model, "few");
        policy.evaluation = true;
    }
    {
        let mut policy = policy.clone();
        let mut rated = models.clone();
        for (name, label) in [("few", "good"), ("many", "bad")] {
            let file = path(&paths, &scope, name)?;
            let ids = load(&file)?
                .activity
                .iter()
                .take(5)
                .map(|a| a.turn.unwrap().to_string())
                .collect::<Vec<_>>();
            for id in ids {
                activity::feedback(&file, &id, label)?;
            }
        }
        let file = path(&paths, &scope, "many")?;
        let id = load(&file)?.activity[0].turn.unwrap().to_string();
        for (label, capped) in [
            ("bad", true),
            ("slow", false),
            ("wrong", true),
            ("expensive", false),
            ("incomplete", true),
            ("clear", false),
            ("good", false),
        ] {
            activity::feedback(&file, &id, label)?;
            let saved = fs::read(&file)?;
            for (item, orig) in rated.iter_mut().zip(&models) {
                *item = fleet_profile_for(
                    &paths,
                    &scope,
                    "deepseek",
                    &orig.model,
                    "auto",
                    Some(Work::Edit),
                )?;
                item.authorized = true;
                item.cost_micros = orig.cost_micros;
                item.reference_per_pass = None; // isolate feedback from the earlier asymmetric rework costs
                item.latency_ms = 100;
                assert_eq!(item.verified, orig.verified);
                assert_eq!(item.quality, orig.quality);
            }
            if label == "bad" {
                assert!((rated[1].feedback_cap.unwrap() - 0.4345).abs() < 0.001);
                assert_eq!(rated[0].feedback_cap, Some(1.));
                for strategy in [Strategy::Economy, Strategy::Speed] {
                    policy.strategy = strategy;
                    let (winner, why) = choose(&policy, &need, &rated)?;
                    assert!(!why.contains("feedback cap"));
                    let mut original = rated.clone();
                    for model in &mut original {
                        model.feedback_cap = None;
                    }
                    assert_eq!(choose(&policy, &need, &original)?.0.key, winner.key);
                }
                policy.strategy = Strategy::Quality;
                rated[0].authorized = false;
                assert_eq!(choose(&policy, &need, &rated)?.0.model, "many");
                rated[0].authorized = true;
                let manual = Need {
                    manual: Some(&rated[1].key),
                    ..Default::default()
                };
                assert_eq!(choose(&policy, &manual, &rated)?.0.model, "many");
                policy.micros = 1;
                assert!(choose(&policy, &manual, &rated).is_err());
                policy.micros = 2;
            }
            for strategy in [Strategy::Quality, Strategy::Balanced] {
                policy.strategy = strategy;
                let (winner, why) = choose(&policy, &need, &rated)?;
                assert_eq!(
                    winner.model,
                    if capped { "few" } else { "many" },
                    "{label}: {why}"
                );
                assert_eq!(
                    why.contains("feedback cap"),
                    capped || label == "good",
                    "{why}"
                );
                let fixed = Need {
                    pinned: Some(&rated[1].key),
                    ..Default::default()
                };
                let (winner, why) = choose(&policy, &fixed, &rated)?;
                assert_eq!(winner.model, "many");
                assert!(!why.contains("feedback cap"));
            }
            assert_eq!(fs::read(&file)?, saved);
        }
    }
    for name in ["few", "many"] {
        update(&path(&paths, &scope, name)?, |l| {
            for row in &mut l.activity {
                row.feedback = None;
            }
            Ok(())
        })?;
    }
    let timers = path(&paths, &scope, "few")?;
    for (values, expected) in [
        ([0, 0, 0, 0, 0], 60_000),
        ([0, 0, 0, 1, 1], 1),
        ([0, 0, 0, 11, 101], 11),
    ] {
        update(&timers, |ledger| {
            for (row, ms) in ledger.activity.iter_mut().zip(values) {
                row.requests = 10;
                row.elapsed_ms = ms;
            }
            Ok(())
        })?;
        let observed =
            fleet_profile_for(&paths, &scope, "deepseek", "few", "auto", Some(Work::Edit))?;
        assert_eq!(observed.latency_ms, expected);
        let mut slow = models[1].clone();
        slow.latency_ms = 70_000;
        slow.latency_missing = false;
        let mut observed = observed;
        observed.authorized = true;
        observed.cost_micros = Some(1);
        policy.strategy = Strategy::Speed;
        let pair = [observed, slow];
        let (winner, _) = choose(&policy, &need, &pair)?;
        assert_eq!(
            winner.model,
            if expected == 60_000 { "many" } else { "few" }
        );
        let (_, reason) = choose(&policy, &need, &pair[..1])?;
        assert_eq!(reason.contains("latency unknown"), expected == 60_000);
        assert_eq!(pair[0].reference_ms_per_pass, None);
        assert_eq!(pair[0].verified, Some((5, 5)));
    }
    // Faster requests can still mean slower delivery after multiple calls.
    policy.strategy = Strategy::Speed;
    for (missing, expected) in [(true, "few"), (false, "many")] {
        let mut timed = models.clone();
        for item in &mut timed {
            let name = &item.model;
            update(&path(&paths, &scope, name)?, |ledger| {
                for row in &mut ledger.activity {
                    if name == "few" {
                        row.requests = 10;
                        row.elapsed_ms = 1000;
                    } else {
                        row.elapsed_ms = if missing && row.checked == Some(false) {
                            0
                        } else {
                            201
                        };
                    }
                }
                Ok(())
            })?;
            let mut observed =
                fleet_profile_for(&paths, &scope, "deepseek", name, "auto", Some(Work::Edit))?;
            observed.cost_micros = item.cost_micros;
            observed.authorized = true;
            *item = observed;
        }
        let (winner, why) = choose(&policy, &need, &timed)?;
        assert_eq!(winner.model, expected, "{why}");
        assert_eq!(why.contains("reference ms/pass 252"), !missing, "{why}");
        policy.evaluation = false;
        assert_eq!(choose(&policy, &need, &timed)?.0.model, "few");
        policy.evaluation = true;
        policy.micros = 1;
        assert_eq!(choose(&policy, &need, &timed)?.0.model, "few");
        policy.micros = 2;
        let fixed = Need {
            pinned: Some(&timed[0].key),
            ..Default::default()
        };
        assert_eq!(choose(&policy, &fixed, &timed)?.0.model, "few");
    }
    policy.strategy = Strategy::Economy;
    // Keep the same raw results, but make the successes older than the failures.
    let file = path(&paths, &scope, "many")?;
    for (old, expected) in [(Some(true), "few"), (Some(false), "many"), (None, "many")] {
        update(&file, |l| {
            for row in &mut l.activity {
                row.at = if row.checked == old {
                    now() - PERIOD
                } else {
                    now()
                };
            }
            Ok(())
        })?;
        let before = fs::read(&file)?;
        let mut candidates = models.clone();
        candidates[0].latency_ms = 100;
        candidates[0].latency_missing = false;
        let mut candidate =
            fleet_profile_for(&paths, &scope, "deepseek", "many", "auto", Some(Work::Edit))?;
        assert_eq!(candidate.verified, Some((16, 20)));
        assert_eq!(candidate.quality, models[1].quality);
        candidate.authorized = true;
        candidate.cost_micros = Some(2);
        candidates[1] = candidate;
        for strategy in [Strategy::Quality, Strategy::Balanced] {
            policy.strategy = strategy;
            assert_eq!(choose(&policy, &need, &candidates)?.0.model, expected);
            let (_, why) = choose(&policy, &need, &candidates[1..])?;
            assert!(why.contains("Wilson 95% lower 58.4%"));
            assert_eq!(why.contains("age cap"), old == Some(true));
            if old == Some(true) {
                assert!(why.contains("age cap 39.1%"), "{why}");
            }
        }
        policy.strategy = Strategy::Speed;
        assert!(
            !choose(&policy, &need, &candidates[1..])?
                .1
                .contains("age cap")
        );
        let economy = &mut policy;
        economy.strategy = Strategy::Economy;
        economy.micros = 5;
        candidates[0].cost_micros = Some(5);
        candidates[1].cost_micros = Some(4);
        let (winner, why) = choose(economy, &need, &candidates)?;
        assert_eq!(winner.model, expected, "{why}");
        assert_eq!(why.contains("age-adjusted comparison"), old == Some(true));
        let fixed = Need {
            pinned: Some(&candidates[1].key),
            ..Default::default()
        };
        let (winner, why) = choose(economy, &fixed, &candidates)?;
        assert_eq!(winner.model, "many");
        assert!(!why.contains("age-adjusted"));
        economy.micros = 4;
        let (winner, why) = choose(economy, &need, &candidates)?;
        assert_eq!(winner.model, "many");
        assert_eq!(why.contains("age cap 39.1%"), old == Some(true));
        economy.micros = 5;
        economy.evaluation = false;
        assert_eq!(choose(economy, &need, &candidates)?.0.model, "many");
        economy.micros = 2;
        economy.evaluation = true;
        assert_eq!(fs::read(&file)?, before);
    }
    policy.strategy = Strategy::Balanced;
    let mut pair = models.clone();
    for item in &mut pair {
        item.reference_per_pass = Some(0.01);
        item.reference_ms_per_pass = Some(100);
        item.latency_ms = 100;
    }
    for (cost, ms, winner) in [
        (Some(0.04), Some(100), "few"),
        (Some(0.01), Some(40000), "few"),
        (None, Some(100), "many"),
        (Some(0.01), None, "many"),
    ] {
        pair[1].reference_per_pass = cost;
        pair[1].reference_ms_per_pass = ms;
        let (chosen, why) = choose(&policy, &need, &pair)?;
        assert_eq!(chosen.model, winner, "{why}");
        assert_eq!(why.contains("USD/pass"), cost.is_some());
        assert_eq!(why.contains("ms/pass"), ms.is_some());
    }
    pair[1].reference_ms_per_pass = Some(1);
    pair[1].reference_per_pass = Some(f64::MAX);
    assert_eq!(choose(&policy, &need, &pair)?.0.model, "few");
    pair[1].reference_per_pass = Some(0.);
    pair[1].latency_ms = 100_000;
    assert_eq!(choose(&policy, &need, &pair)?.0.model, "few");
    pair[1].latency_ms = 1;
    policy.micros = 1;
    assert_eq!(choose(&policy, &need, &pair)?.0.model, "few");
    policy.micros = 2;
    let pinned = Need {
        pinned: Some(&pair[0].key),
        ..Default::default()
    };
    let (selected, reason) = choose(&policy, &pinned, &pair)?;
    assert_eq!(selected.model, "few");
    assert!(!reason.contains("/pass"));
    // Confidence cannot erase latency, budget or reliability costs.
    let latency = models[1].latency_ms;
    models[1].latency_ms = latency + 100_000;
    assert_eq!(choose(&policy, &need, &models)?.0.model, "few");
    models[1].latency_ms = latency;
    let reliability = models[1].reliability;
    models[1].reliability = 0;
    assert_eq!(choose(&policy, &need, &models)?.0.model, "few");
    models[1].reliability = reliability;
    policy.micros = 100_000;
    models[1].cost_micros = Some(100_000);
    assert_eq!(choose(&policy, &need, &models)?.0.model, "few");
    models[1].cost_micros = Some(2);
    policy.micros = 2;
    let quality = models[1].quality;
    models[1].quality = 10;
    assert_eq!(choose(&policy, &need, &models)?.0.model, "few");
    models[1].quality = quality;
    policy.strategy = Strategy::Speed;
    let (selected, why) = choose(&policy, &need, &models)?;
    assert_eq!(selected.model, "few");
    assert!(!why.contains("Wilson"));
    policy.strategy = Strategy::Balanced;
    policy.evaluation = false;
    let (selected, why) = choose(&policy, &need, &models)?;
    assert_eq!(selected.model, "few");
    assert!(!why.contains("Wilson"));
    policy.evaluation = true;
    for strategy in [Strategy::Balanced, Strategy::Quality] {
        policy.strategy = strategy;
        models[0].verified = Some((5, 5));
        for forced in [
            Need {
                manual: Some(&models[0].key),
                ..Default::default()
            },
            Need {
                pinned: Some(&models[0].key),
                tool_cycle: true,
                ..Default::default()
            },
        ] {
            let (selected, why) = choose(&policy, &forced, &models)?;
            assert_eq!(selected.model, "few");
            assert!(!why.contains("Wilson"));
        }
        policy.micros = 1;
        assert_eq!(choose(&policy, &need, &models)?.0.model, "few");
        policy.micros = 2;
        for evidence in [None, Some((4, 4)), Some((6, 5))] {
            models[0].verified = evidence;
            let (selected, why) = choose(&policy, &need, &models)?;
            assert_eq!(selected.model, "few");
            assert!(!why.contains("Wilson"));
        }
    }
    Ok(())
}
