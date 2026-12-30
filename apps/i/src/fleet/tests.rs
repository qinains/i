use super::*;

#[test]
fn malformed_batches_and_unsafe_delegation_policies_never_admit_work() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = dunce::canonicalize(tmp.path())?;
    let route = TurnRoute {
        root: &root,
        session: None,
        task: None,
        scope: None,
        provider: "deepseek",
        effort: "auto",
        manual: false,
        vision: false,
        output: 512,
    };
    let config = json!({"global":{"collaboration":true,"delegate":true,"requests":10,"micros":10000,"concurrency":2},
        "context_tokens":8192,"min_quality":0,"min_reliability":0,"models":{}});
    let resolve = |data| delegate::Grant::resolve(&serde_json::from_value(data)?, &route);
    assert!(resolve(config.clone())?.is_some());
    for (field, v) in [
        ("local_only", json!(true)),
        ("allow", json!([])),
        ("requests", json!(0)),
        ("requests", json!(1_000_001)),
        ("micros", json!(0)),
        ("concurrency", json!(0)),
        ("min_quality", json!(1)),
        ("min_reliability", json!(1)),
    ] {
        let mut bad = config.clone();
        bad["global"][field] = v;
        assert!(resolve(bad)?.is_none(), "{field}");
    }
    for args in [
        json!({"tasks":[]}),
        json!({"tasks":[" "]}),
        json!({"tasks":["A"," A"]}),
        json!({"tasks":["x".repeat(2049)]}),
        json!({"tasks":["A"],"context":"x".repeat(8193)}),
        json!({"tasks":["A"],"model":"unsolicited"}),
        json!({"tasks":vec!["X";9]}),
    ] {
        assert!(delegate::Batch::parse(&args).is_err());
    }
    delegate::Batch::parse(&json!({"tasks":["x".repeat(2048)],"context":"x".repeat(8192)}))?;
    Ok(())
}
#[test]
fn host_turn_routing_is_scoped_pinned_and_budgeted() -> Result<()> {
    use i_services::{fleet::settings::Settings, paths::AppPaths};
    let tmp = tempfile::tempdir()?;
    let canonical = dunce::canonicalize(tmp.path())?;
    let root = canonical.as_path();
    let paths = AppPaths {
        config_dir: root.into(),
        cache_dir: root.into(),
        data_dir: root.into(),
        runtime_dir: root.into(),
    };
    let session = root.join("test.json");
    let scope = "a".repeat(64);
    let generation = "b".repeat(32);
    let facts = json!({"supports_tools":true,"context_window":16000,"supports_vision":false});
    let catalog = json!({"checked_at":std::time::UNIX_EPOCH.elapsed()?.as_secs(),"generations":{"small":generation,"large":generation},"models":{"small":facts,"large":facts}});
    fs::write(
        root.join(format!("model-facts-{scope}.json")),
        catalog.to_string(),
    )?;
    let key = |model| {
        i_services::model_evaluation::fleet_profile(&paths, &scope, "chatgpt", model, "auto")
            .unwrap()
            .key
    };
    let config = json!({"global":{"routing":true,"strategy":"economy","concurrency":2,"requests":9,"micros":100000},"workspaces":{(root.to_str().unwrap()):{"requests":4}},"sessions":{(session.to_str().unwrap()):{"requests":3}},"min_quality":40,"min_reliability":40,"context_tokens":1000,"models":{(key("small")):"small",(key("large")):"large"}});
    fs::write(root.join("fleet.json"), config.to_string())?;
    let mut route = TurnRoute {
        root,
        session: Some(&session),
        task: Some(r#"{"requests":100}"#),
        scope: Some(&scope),
        provider: "chatgpt",
        effort: "auto",
        manual: false,
        vision: false,
        output: 1000,
    };
    let mut model = String::from("large");
    let mut resources: task_usage::ResourcePolicy = serde_json::from_value(
        json!({"max_requests":6,"rates":{"small":{"input":1,"cached":0,"output":2},"large":{"input":4,"cached":1,"output":8}}}),
    )?;
    let launch = |r: &TurnRoute,
                  settings: Settings,
                  m: &mut String,
                  p: &mut task_usage::ResourcePolicy|
     -> Result<()> {
        if let Some(pin) = r.select_with(settings, &paths, m, p)? {
            pin.commit(&session_lock::SessionLock::acquire(r.session.unwrap())?)?;
        }
        Ok(())
    };
    let pick = |r: &TurnRoute, m: &mut String, p: &mut task_usage::ResourcePolicy| {
        launch(r, Settings::load(root)?.unwrap(), m, p)
    };
    let mut off = config.clone();
    off["global"]["routing"] = json!(false);
    launch(
        &route,
        serde_json::from_value(off)?,
        &mut model,
        &mut resources.clone(),
    )?;
    assert_eq!(model, "large");
    assert!(!root.join("fleet-pins").exists());
    let scoped = root.join("scoped.json");
    let mut floors = config.clone();
    floors["global"]["min_quality"] = json!(45);
    floors["workspaces"][root.to_str().unwrap()]["min_reliability"] = json!(48);
    floors["sessions"][scoped.to_str().unwrap()]["context_tokens"] = json!(5000);
    let mut constrained = TurnRoute {
        session: Some(&scoped),
        task: Some(r#"{"min_quality":1,"min_reliability":1,"context_tokens":1,"micros":7000}"#),
        ..route
    };
    let resolve = |r: &TurnRoute, m: &mut String| {
        launch(
            r,
            serde_json::from_value(floors.clone())?,
            m,
            &mut resources.clone(),
        )
    };
    let mut selected = model.clone();
    resolve(&constrained, &mut selected)?;
    assert_eq!(selected, "small");
    for rule in [
        r#"{"context_tokens":1,"micros":6999}"#,
        r#"{"context_tokens":15001}"#,
        r#"{"min_quality":51}"#,
        r#"{"min_reliability":51}"#,
        r#"{"min_quality":101}"#,
        r#"{"context_tokens":0}"#,
    ] {
        constrained.task = Some(rule);
        selected = "large".into();
        assert!(resolve(&constrained, &mut selected).is_err(), "{rule}");
        assert_eq!(selected, "large");
    }
    constrained.manual = true;
    constrained.task = Some(r#"{"min_reliability":51}"#);
    assert!(resolve(&constrained, &mut selected).is_err());
    constrained.manual = false;
    constrained.task = Some(r#"{"min_quality":50,"min_reliability":50,"context_tokens":15000}"#);
    resolve(&constrained, &mut selected)?;
    assert_eq!(selected, "small");
    let limits = serde_json::from_value::<Settings>(floors)?.resolve(
        root,
        Some(&scoped),
        &serde_json::from_str(r#"{"min_quality":1,"min_reliability":1,"context_tokens":1}"#)?,
    )?;
    let values = json!(limits);
    assert_eq!(values["min_quality"], 45);
    assert_eq!(values["min_reliability"], 48);
    assert_eq!(values["context_tokens"], 5000);
    assert!(!scoped.exists());
    let manual_session = root.join("manual.json");
    let mut fixed = config.clone();
    fixed["workspaces"][root.to_str().unwrap()]["strategy"] = json!("manual");
    fixed["sessions"][manual_session.to_str().unwrap()]["strategy"] = json!("speed");
    let mut forced = TurnRoute {
        session: Some(&manual_session),
        task: Some(r#"{"strategy":"economy"}"#),
        ..route
    };
    let mut current = String::from("large");
    let select_fixed = |r: &TurnRoute, m: &mut String| {
        launch(
            r,
            serde_json::from_value(fixed.clone())?,
            m,
            &mut resources.clone(),
        )
    };
    select_fixed(&forced, &mut current)?;
    assert_eq!(current, "large");
    for rule in [
        r#"{"strategy":"economy","micros":3000}"#,
        r#"{"strategy":"local"}"#,
        r#"{"allow":[]}"#,
    ] {
        forced.task = Some(rule);
        assert!(select_fixed(&forced, &mut current).is_err());
        assert_eq!(current, "large");
    }
    forced.task = None;
    current = "small".into();
    pick(&forced, &mut current, &mut resources.clone())?;
    assert_eq!(current, "large");
    // A task cannot reactivate automatic selection or change a pin after an
    // explicit workspace denial. Use an independent session for this check.
    let denied_session = root.join("denied.json");
    let mut denied = config.clone();
    denied["workspaces"][root.to_str().unwrap()]["routing"] = json!(false);
    let restricted = TurnRoute {
        task: Some(r#"{"routing":true,"strategy":"economy"}"#),
        session: Some(&denied_session),
        ..route
    };
    let mut restricted_model = model.clone();
    launch(
        &restricted,
        serde_json::from_value(denied)?,
        &mut restricted_model,
        &mut resources.clone(),
    )?;
    assert_eq!(restricted_model, "large");
    assert!(!denied_session.exists());
    pick(&route, &mut model, &mut resources)?;
    assert_eq!(model, "small");
    assert_eq!(
        task_usage::TaskUsage::with_policy(&resources, &model)?.resources()["request_limit"],
        3
    );
    // A competing launch has selected a different model, but cannot open the session.
    let busy = session_lock::SessionLock::acquire(&session)?;
    let competing = TurnRoute {
        manual: true,
        ..route
    };
    let mut other = "large".to_owned();
    let pending = competing.select_with(
        Settings::load(root)?.unwrap(),
        &paths,
        &mut other,
        &mut resources.clone(),
    )?;
    assert!(session_lock::SessionLock::acquire(&session).is_err());
    drop(pending);
    drop(busy);
    pick(&route, &mut model, &mut resources.clone())?;
    assert_eq!(model, "small");
    let stale = route
        .select_with(
            Settings::load(root)?.unwrap(),
            &paths,
            &mut model,
            &mut resources.clone(),
        )?
        .unwrap();
    pick(&competing, &mut other, &mut resources.clone())?;
    assert!(
        stale
            .commit(&session_lock::SessionLock::acquire(&session)?)
            .is_err()
    );
    pick(&route, &mut model, &mut resources.clone())?;
    assert_eq!(model, "large");
    let wrong = route
        .select_with(
            Settings::load(root)?.unwrap(),
            &paths,
            &mut model,
            &mut resources.clone(),
        )?
        .unwrap();
    assert!(
        wrong
            .commit(&session_lock::SessionLock::acquire(&scoped)?)
            .is_err()
    );
    model = "small".into();
    pick(&competing, &mut model, &mut resources.clone())?;
    let candidate = route
        .select_with(
            Settings::load(root)?.unwrap(),
            &paths,
            &mut model,
            &mut resources.clone(),
        )?
        .unwrap();
    let file = candidate.file.clone();
    let original = fs::read(&file)?;
    fs::write(&file, b"{")?;
    let lock = session_lock::SessionLock::acquire(&session)?;
    assert!(candidate.commit(&lock).is_err());
    drop(lock);
    assert!(pick(&route, &mut model, &mut resources.clone()).is_err());
    assert_eq!(fs::read(&file)?, b"{");
    #[cfg(unix)]
    {
        let outside = root.join("other-pin.json");
        fs::write(&outside, &original)?;
        fs::remove_file(&file)?;
        std::os::unix::fs::symlink(&outside, &file)?;
        assert!(pick(&route, &mut model, &mut resources.clone()).is_err());
        assert!(file.is_symlink());
        assert_eq!(fs::read(&outside)?, original);
        fs::remove_file(&file)?;
    }
    fs::write(&file, vec![b'x'; 257])?;
    assert!(pick(&route, &mut model, &mut resources.clone()).is_err());
    assert_eq!(fs::metadata(&file)?.len(), 257);
    fs::write(&file, original)?;
    pick(&route, &mut model, &mut resources.clone())?;
    assert_eq!(model, "small");
    let existing = root.join("existing.json");
    fs::write(&existing, b"{}")?;
    let mut previous = TurnRoute {
        session: Some(&existing),
        task: Some(r#"{"strategy":"manual"}"#),
        ..route
    };
    let mut fallback = String::from("unlisted");
    assert!(pick(&previous, &mut fallback, &mut resources.clone()).is_err());
    fallback = "large".into();
    pick(&previous, &mut fallback, &mut resources.clone())?;
    previous.task = None;
    fallback = "small".into();
    pick(&previous, &mut fallback, &mut resources.clone())?;
    assert_eq!(fallback, "large");
    assert_eq!(fs::read(&existing)?, b"{}");
    route.manual = true;
    model = "large".into();
    pick(&route, &mut model, &mut resources)?;
    assert_eq!(model, "large");
    route.manual = false;
    // Turning off ranking is not an explicit model switch. In particular a
    // cheaper authorized default must not bypass a newly ineligible pin.
    let small_only = json!({"routing":false,"allow":[key("small")]}).to_string();
    for rule in [
        small_only.as_str(),
        r#"{"strategy":"manual","micros":3000}"#,
    ] {
        route.task = Some(rule);
        model = "small".into();
        assert!(
            pick(&route, &mut model, &mut resources.clone()).is_err(),
            "{rule}"
        );
        assert_eq!(model, "small");
    }
    for rule in [r#"{"routing":false}"#, r#"{"strategy":"manual"}"#] {
        route.task = Some(rule);
        for default in ["small", "unlisted"] {
            model = default.into();
            pick(&route, &mut model, &mut resources.clone())?;
            assert_eq!(model, "large");
        }
    }
    route.task = None;
    model = "small".into();
    pick(&route, &mut model, &mut resources)?;
    assert_eq!(model, "large");
    let disabled = TurnRoute {
        manual: true,
        task: Some(r#"{"routing":false}"#),
        ..route
    };
    let mut replacement = String::from("small");
    pick(&disabled, &mut replacement, &mut resources.clone())?;
    assert_eq!(replacement, "small");
    pick(&route, &mut model, &mut resources.clone())?;
    assert_eq!(model, "small");
    route.vision = true;
    assert!(pick(&route, &mut model, &mut resources).is_err());
    route.vision = false;
    let mut isolated = resources.clone();
    route.task = Some(r#"{"routing":false,"requests":0}"#);
    assert!(pick(&route, &mut model, &mut isolated).is_err());
    route.task = None;
    route.provider = "claude";
    assert!(pick(&route, &mut model, &mut resources).is_err());
    // Exercise the real settings -> ledger -> host route without a live connection.
    let mut speed = config.clone();
    speed["global"]["evaluation"] = json!(true);
    fs::write(root.join("fleet.json"), speed.to_string())?;
    for (name, calls, ms) in [("small", 10, 1000), ("large", 1, 200)] {
        let id = sha2::Sha256::digest(serde_json::to_vec(&json!([
            "model-evaluation-v1",
            scope,
            name
        ]))?);
        let row = json!({"effort":"auto","generation":generation,"at":catalog["checked_at"],
            "work":"edit","cost":if calls == 10 {0.03} else {0.012},"requests":calls,"finished":true,"checked":true,"elapsed_ms":ms,
            "host_verified":true,"checks":1,"first_check":true,
            "cached":0,"input":0,"tools":0,"errors":0,"bad_json":0,"repeated":0,"folds":0});
        let mut activity = vec![row; 5];
        for (i, sample) in activity.iter_mut().enumerate() {
            sample["turn"] = json!(format!("aa3aac56-8058-49e9-9f31-{calls:011}{i}"));
        }
        fs::write(
            root.join(format!("model-evaluation-{id:x}.json")),
            json!({"activity":activity}).to_string(),
        )?;
    }
    let mut fresh = TurnRoute {
        provider: "chatgpt",
        session: None,
        ..route
    };
    fresh.task = Some(r#"{"strategy":"speed","work":"edit"}"#);
    pick(&fresh, &mut model, &mut resources)?;
    assert_eq!(model, "large");
    fresh.task = Some(r#"{"strategy":"speed","work":"edit","evaluation":false}"#);
    pick(&fresh, &mut model, &mut resources)?;
    assert_eq!(model, "small");
    fresh.task = Some(r#"{"strategy":"balanced","work":"edit"}"#);
    pick(&fresh, &mut model, &mut resources)?;
    assert_eq!(model, "large");
    fresh.task = Some(r#"{"strategy":"balanced","work":"edit","evaluation":false}"#);
    pick(&fresh, &mut model, &mut resources)?;
    assert_eq!(model, "small");
    // Missing timers must not beat measured latency on fallback.
    let id = sha2::Sha256::digest(serde_json::to_vec(&json!([
        "model-evaluation-v1",
        scope,
        "small"
    ]))?);
    let file = root.join(format!("model-evaluation-{id:x}.json"));
    let mut ledger: Value = serde_json::from_slice(&fs::read(&file)?)?;
    for row in ledger["activity"].as_array_mut().unwrap() {
        row["elapsed_ms"] = json!(0);
    }
    let saved = serde_json::to_vec(&ledger)?;
    fs::write(&file, &saved)?;
    for rule in [
        r#"{"strategy":"speed","work":"edit"}"#,
        r#"{"strategy":"speed","evaluation":false}"#,
    ] {
        fresh.task = Some(rule);
        model = "small".into();
        pick(&fresh, &mut model, &mut resources.clone())?;
        assert_eq!(model, "large", "{rule}");
    }
    fresh.manual = true;
    model = "small".into();
    pick(&fresh, &mut model, &mut resources.clone())?;
    assert_eq!(model, "small");
    assert_eq!(fs::read(&file)?, saved);
    // Five copies of one fast turn must not qualify as five independent checks.
    for row in ledger["activity"].as_array_mut().unwrap() {
        row["elapsed_ms"] = json!(1);
        row["turn"] = json!("aa3aac56-8058-49e9-9f31-90b61b3bdafa");
    }
    let copies = serde_json::to_vec(&ledger)?;
    fs::write(&file, &copies)?;
    fresh.task = Some(r#"{"strategy":"speed","work":"edit"}"#);
    pick(&fresh, &mut model, &mut resources.clone())?;
    assert_eq!(model, "small");
    fresh.manual = false;
    pick(&fresh, &mut model, &mut resources.clone())?;
    assert_eq!(model, "large");
    assert_eq!(fs::read(&file)?, copies);
    fresh.task = Some(r#"{"strategy":"quality","work":"edit"}"#);
    for (name, rating) in [("small", "wrong"), ("large", "good")] {
        let id = sha2::Sha256::digest(serde_json::to_vec(&json!([
            "model-evaluation-v1",
            scope,
            name
        ]))?);
        let path = root.join(format!("model-evaluation-{id:x}.json"));
        let mut data: Value = serde_json::from_slice(&fs::read(&path)?)?;
        for (i, row) in data["activity"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .enumerate()
        {
            row["turn"] = json!(format!("aa3aac56-8058-49e9-9f31-90b61b3bdaf{i}"));
            row["feedback"] = json!(rating);
        }
        fs::write(&path, serde_json::to_vec(&data)?)?;
        pick(&fresh, &mut model, &mut resources.clone())?;
        assert_eq!(model, name);
    }
    fresh.task = Some(r#"{"strategy":"quality","work":"edit","evaluation":false}"#);
    pick(&fresh, &mut model, &mut resources.clone())?;
    assert_eq!(model, "small");
    assert!(!session.exists());
    Ok(())
}

#[cfg(unix)]
#[test]
fn killed_local_worker_is_reconciled_without_redispatch() -> Result<()> {
    use i_services::fleet::graph::Graph;
    use std::os::unix::process::ExitStatusExt;
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("graph.sqlite");
    let mut graph = Graph::create(
        &path,
        serde_json::from_value(json!({"version":1,"budget":2,"concurrency":1,"tasks":[
            {"id":1,"op":"count","instruction":"a","input":"aabb"},
            {"id":2,"op":"sum","depends_on":[1]}
        ]}))?,
        &Value::Null,
    )?;
    let child = Command::new("/bin/sh")
        .env_clear()
        .current_dir(temp.path())
        .args(["-c", "read -r task && kill -9 $$"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let mut process = Process::attach(child)?;
    let failed = graph.drain(
        "lost",
        1,
        || Ok(()),
        |batch, pulse| {
            process.exchange(
                serde_json::to_vec(batch)?,
                pulse,
                Duration::from_secs(1),
                Duration::from_secs(5),
            )
        },
    );
    assert!(failed.is_err());
    assert_eq!(process.child.wait()?.signal(), Some(9));
    assert_eq!(graph.status()?["state"], json!({"unknown":1,"waiting":1}));
    drop(graph);
    let mut graph = Graph::open(&path)?;
    let mut calls = 0;
    assert_eq!(
        graph.drain(
            "next",
            1,
            || Ok(()),
            |batch, _| {
                calls += 1;
                assert_eq!(
                    serde_json::to_value(batch)?,
                    json!([{"op":"sum","values":[2]}])
                );
                Ok(vec![2])
            }
        )?,
        2
    );
    assert_eq!(calls, 1);
    assert_eq!(
        graph.status()?["budget"],
        json!({"available":0,"reserved":0,"settled":2,"unconfirmed":0})
    );
    assert_eq!(graph.page(1)?[0]["result"], 2);
    Ok(())
}

#[cfg(unix)]
#[test]
fn supervised_worker_bounds_partial_frames_and_stops_on_lost_lease() -> Result<()> {
    let mut db = i_services::fleet::Coordinator::open(Path::new(":memory:"))?;
    db.plan(1, 1, 1, "mock-a", "mock-b")?;
    let leases = db.claim("test", 0, 60, 1)?;
    for (script, expected) in [
        ("read x; printf '['; read y", "timeout"),
        ("read x; exit 0", "disconnected"),
        ("read x; read y", "revoked"),
        ("read x && read -r beat <&2 && echo '[1]'", "success"),
    ] {
        // Use fd 2 as a separate gate: a fast child must not race the first pulse.
        let (gate, mut signal) = std::io::pipe()?;
        let child = Command::new("/bin/sh")
            .env_clear()
            .arg("-c")
            .arg(script)
            .stderr(gate)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        let mut process = Process::attach(child)?;
        let mut beats = 0;
        let result = process.call(
            &leases,
            &mut || {
                beats += 1;
                ensure!(expected != "revoked", "revoked");
                if expected == "success" && beats == 1 {
                    signal.write_all(b"pulse\n")?;
                }
                Ok(())
            },
            Duration::from_millis(20),
            Duration::from_millis(500),
        );
        if expected == "success" {
            assert_eq!(result?, vec![1]);
        } else {
            assert!(result.unwrap_err().to_string().contains(expected));
        }
        if expected != "disconnected" {
            assert!(beats > 0);
        }
    }
    Ok(())
}

#[cfg(unix)]
#[test]
fn disconnected_only_worker_is_replaced_for_unsent_sibling_only() -> Result<()> {
    let starts = std::cell::Cell::new(0);
    let failure = i_services::fleet::simulate_limited(3, [11, 2, 7], [1, 1], |slot| {
        assert_eq!(slot, 0);
        let script = match starts.get() {
            0 => "read x; exit 1",
            1 => "read x; echo '[3]'",
            _ => panic!("restart loop"),
        };
        starts.set(starts.get() + 1);
        let child = Command::new("/bin/sh")
            .env_clear()
            .arg("-c")
            .arg(script)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        let mut process = Process::attach(child)?;
        Ok(
            move |batch: &[Lease], pulse: &mut dyn FnMut() -> Result<()>| {
                process.call(
                    batch,
                    pulse,
                    Duration::from_millis(50),
                    Duration::from_secs(2),
                )
            },
        )
    })
    .unwrap_err();
    assert_eq!(starts.get(), 2);
    let detail = format!("{failure:#}");
    for key in [
        "disconnected",
        r#""done":1"#,
        r#""unknown":1"#,
        r#""waiting":1"#,
        r#""unconfirmed":2"#,
        r#""settled":2"#,
        r#""available":7"#,
    ] {
        assert!(detail.contains(key), "{detail}");
    }
    Ok(())
}

#[cfg(unix)]
#[test]
fn rejected_child_can_move_to_fresh_process_only_with_spare_budget() -> Result<()> {
    for (budget, valid) in [(12, false), (13, false), (13, true)] {
        let starts = std::cell::Cell::new(0);
        let result = i_services::fleet::simulate_limited(3, [budget, 2, 7], [1, 1], |slot| {
            assert_eq!(slot, 0);
            let script = match starts.get() {
                0 => "read x; echo '[99]'; read x; echo '[3]'",
                1 if valid => "read x; echo '[2]'; read x; echo '[6]'",
                1 => "read x; echo '[98]'",
                _ => panic!("retry loop"),
            };
            starts.set(starts.get() + 1);
            let child = Command::new("/bin/sh")
                .env_clear()
                .arg("-c")
                .arg(script)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()?;
            let mut process = Process::attach(child)?;
            Ok(
                move |batch: &[Lease], pulse: &mut dyn FnMut() -> Result<()>| {
                    process.call(
                        batch,
                        pulse,
                        Duration::from_millis(50),
                        Duration::from_secs(2),
                    )
                },
            )
        });
        assert_eq!(starts.get(), if budget == 12 { 1 } else { 2 });
        if valid {
            let report = with_process_count(result?)?;
            assert_eq!(report["worker_processes"], 2);
            assert_eq!(report["workers"], json!([1, 2]));
            assert_eq!(report["result"], 6);
            assert_eq!(report["retry_units"], 2);
            assert_eq!(
                report["budget"],
                json!({"available":0,"reserved":0,"settled":13,"unconfirmed":0})
            );
        } else {
            let err = format!("{:#}", result.unwrap_err());
            assert!(err.contains(r#""rejected":1"#), "{err}");
            assert!(
                err.contains(if budget == 12 {
                    r#""settled":4"#
                } else {
                    r#""settled":6"#
                }),
                "{err}"
            );
        }
    }
    Ok(())
}
