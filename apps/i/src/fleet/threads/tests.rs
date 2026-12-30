use super::*;
use i_services::{
    goal::{Goal, documents},
    goal_budget::{Limits, Meter},
    paths::AppPaths,
};

#[test]
fn local_writer_turn_ends_before_execution_and_on_authorization_error() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("graph.sqlite");
    let mut slow = Graph::create(
        &path,
        serde_json::from_value(json!({"version":1,"budget":4,"concurrency":2,"tasks":[
            {"id":1,"op":"count","instruction":"a","input":"a"},
            {"id":2,"op":"count","instruction":"b","input":"bb"},
            {"id":3,"op":"count","instruction":"c","input":"ccc"},
            {"id":4,"op":"sum","depends_on":[1,2,3]}
        ]}))?,
        &Value::Null,
    )?;
    let mut fast = Graph::open(&path)?;
    let writers = tokio::sync::Mutex::new(());
    let allowed = || {
        assert!(writers.try_lock().is_err());
        Ok(())
    };
    let initial = fast.status()?;
    let denied = drain_local::<()>(
        &mut fast,
        "denied",
        2,
        &writers,
        || bail!("denied"),
        |_, _| unreachable!(),
    );
    assert_eq!(denied.unwrap_err().to_string(), "denied");
    assert!(writers.try_lock().is_ok());
    assert_eq!(fast.status()?, initial);

    // Keep the first worker in its callback while the other drains both
    // independent jobs. No timing assumption about which thread starts first.
    let (slow_count, metrics) =
        drain_local(&mut slow, "slow", 2, &writers, allowed, |batch, pulse| {
            assert!(writers.try_lock().is_ok());
            assert_eq!(batch.len(), 1);
            if matches!(batch[0], LocalTask::Count { .. }) {
                pulse()?;
                let (count, _) =
                    drain_local(&mut fast, "fast", 2, &writers, allowed, |work, _| {
                        work.iter().map(LocalTask::compute).collect()
                    })?;
                assert_eq!(count, 2);
                assert_eq!(
                    fast.status()?["state"],
                    json!({"sent":1,"done":2,"waiting":1})
                );
            }
            batch.iter().map(LocalTask::compute).collect()
        })?;
    assert_eq!(slow_count, 2);
    assert!(metrics["writer_queue_us"].is_u64());
    assert_eq!(fast.page(3)?[0]["result"], 6);
    assert_eq!(
        fast.status()?["budget"],
        json!({"settled":4,"reserved":0,"unconfirmed":0,"available":0})
    );
    Ok(())
}

#[test]
fn local_writer_revoked_after_dispatch_retains_charge_and_releases_turn() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("graph.sqlite");
    let plan = json!({"version":1,"budget":1,"concurrency":1,
                      "tasks":[{"id":1,"op":"count","instruction":"a","input":"aa"}]});
    let mut graph = Graph::create(&path, serde_json::from_value(plan)?, &Value::Null)?;
    let writers = tokio::sync::Mutex::new(());
    let calls = std::cell::Cell::new(0);
    let compute = |batch: &[LocalTask], _: Pulse<'_>| {
        calls.set(calls.get() + 1);
        batch.iter().map(LocalTask::compute).collect()
    };
    let result = drain_local(
        &mut graph,
        "old",
        1,
        &writers,
        || {
            ensure!(calls.get() == 0, "revoked");
            Ok(())
        },
        compute,
    );
    assert_eq!(result.unwrap_err().to_string(), "revoked");
    assert!(writers.try_lock().is_ok());
    assert_eq!(graph.status()?["state"], json!({"unknown":1}));
    assert_eq!(graph.status()?["budget"]["unconfirmed"], 1);
    drop(graph);
    let mut restarted = Graph::open(&path)?;
    let (recovered, _) = drain_local(&mut restarted, "new", 1, &writers, || Ok(()), compute)?;
    assert_eq!((calls.get(), recovered), (1, 1));
    assert_eq!(restarted.page(0)?[0]["result"], 2);
    assert_eq!(
        restarted.status()?["budget"],
        json!({"available":0,"reserved":0,"settled":1,"unconfirmed":0})
    );
    Ok(())
}

fn local_app(root: &Path) -> Result<AppPaths> {
    let app = AppPaths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        cache_dir: root.join("cache"),
        runtime_dir: root.join("runtime"),
    };
    fs::create_dir(&app.config_dir)?;
    state::atomic(
        &app.config_dir.join("fleet.json"),
        &json!({
            "global":{"collaboration":true,"requests":10,"concurrency":2},
            "models":{},"min_quality":0,"min_reliability":0,"context_tokens":8192
        }),
    )?;
    Ok(app)
}

#[test]
fn failed_runner_launch_retires_the_ticket_without_spending() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = dunce::canonicalize(tmp.path())?;
    let app = local_app(&root)?;
    let path = root.join("plan.json");
    state::atomic(
        &path,
        &json!({
            "version":1,"concurrency":1,"budget":1,
            "tasks":[{"op":"count","id":1,"instruction":"a","input":"a"}]
        }),
    )?;
    let run = |cmd: &str, extra: &[&str]| {
        let args = [cmd, "test"]
            .into_iter()
            .chain(extra.iter().copied())
            .map(str::to_owned)
            .collect::<Vec<_>>();
        command_in(&args, root.clone(), app.clone(), io::empty())
    };
    let before = run("init", &[path.to_str().unwrap()])?;
    // The test executable cannot serve --fleet supervise. Exercise a child
    // exiting before its handshake, not a refusal at the policy check.
    for (generation, action) in [(1, "start"), (2, "resume")] {
        assert!(run(action, &[]).is_err());
        let report = run("status", &[])?;
        assert_eq!(report["runner"]["state"], "failed");
        assert_eq!(report["runner"]["generation"], generation);
        assert_eq!(report["budget"], before["budget"]);
        assert_eq!(report["state"], before["state"]);
    }
    Ok(())
}

#[test]
fn cli_graph_pins_parent_goal_across_billing_and_rejects_stale_receipts() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = dunce::canonicalize(tmp.path())?;
    let app = local_app(&root)?;
    let (_, store) = app.workspace(&root, None)?;
    fs::create_dir(store.join("sessions"))?;
    let session = store.join("sessions/parent.json");
    i_session::session_log::Writer::open(&session, &root)?.commit(
        &[json!({"role":"user","content":"private parent checkpoint"})],
        &Value::Null,
    )?;
    fs::create_dir(store.join("goals"))?;
    let path = store.join("goals/parent.json");
    let budget = Limits::parse("budget 10 10000 5 test")?.0.unwrap();
    let id = budget.id.to_string();
    let mut goal: Goal = serde_json::from_value(
        json!({"objective":"private objective","done":false,"budget":budget}),
    )?;
    documents::initialize(&path, &mut goal, "private requirement")?;
    state::atomic(&path, &json!(goal))?;
    let plan = root.join("plan.json");
    state::atomic(
        &plan,
        &json!({
            "version":1,"parent":"parent","concurrency":2,"budget":7,
            "expansion":{"max_depth":2,"max_nodes":4,"max_fanout":2,"reserve":2,
                "deadline":std::time::UNIX_EPOCH.elapsed()?.as_secs()+600},
            "tasks":[{"op":"agent","id":1,"instruction":"check","expected":"ok"},
                     {"op":"agent","id":2,"instruction":"report","depends_on":[1]}]
        }),
    )?;
    let run = |cmd: &str, rest: &[&str], data: &Value| {
        let args = [cmd, "test"]
            .into_iter()
            .chain(rest.iter().copied())
            .map(str::to_owned)
            .collect::<Vec<_>>();
        command_in(
            &args,
            root.clone(),
            app.clone(),
            data.to_string().as_bytes(),
        )
    };
    let init = run("init", &[plan.to_str().unwrap()], &Value::Null)?;
    let binding = &init["origin"]["goal"];
    assert_eq!(binding["goal_id"], id);
    assert_eq!(binding["goal_revision"], 1);
    let inbox = i_session::steering::session_path(&store, &session)?;
    i_session::steering::begin_turn(&inbox, false, Some((id.clone(), 1)))?;
    let (input, _) = i_session::steering::enqueue_local(&inbox, "pause and review")?;
    assert!(run("pull", &["maker"], &Value::Null).is_err());
    assert_eq!(run("status", &[], &Value::Null)?, init);
    i_session::steering::acknowledge(&inbox, &[input].into_iter().collect())?;
    Meter::open(&session, &id)?
        .reserve()?
        .settle(Some(0.01), Some(10))?;
    // A bound stream releases the Goal guard between receipt and next pull.
    let mut stream = Graph::create(
        &root.join("stream.sqlite"),
        serde_json::from_slice(&fs::read(&plan)?)?,
        &init["origin"],
    )?;
    let access = Access {
        root: &root,
        config: &app.config_dir,
        store: &store,
        from: &init["origin"],
        limits: stream.limits()?,
    };
    let work = stream
        .pull_stream("bound", Duration::ZERO, &access)?
        .unwrap();
    let sent = serde_json::from_value(work["ticket"].clone())?;
    assert!(stream.answer_stream(sent, "ok", &access)?.is_none());
    assert_eq!(stream.status()?["state"], json!({"done":1,"ready":1}));
    let first = run("pull", &["maker"], &Value::Null)?;
    assert_eq!(first["origin"]["goal"], *binding);
    assert!(!first.to_string().contains("private"));
    let ticket = &first["ticket"];
    assert_eq!(run("heartbeat", &[], ticket)?["renewed"], true);
    let held = run("status", &[], &Value::Null)?;
    let mut current: Goal = serde_json::from_slice(&fs::read(&path)?)?;
    documents::append(&path, &current, "amended")?;
    assert!(
        stream
            .pull_stream("bound", Duration::ZERO, &access)
            .is_err()
    );
    assert_eq!(stream.status()?["spent"], 1);
    assert!(run("heartbeat", &[], ticket).is_err());
    assert!(documents::activate(&path, &mut current)?);
    state::atomic(&path, &json!(current))?;
    let split = json!({"ticket":ticket,"tasks":[{"id":3,"op":"agent","instruction":"child"}]});
    assert!(run("expand", &[], &split).is_err());
    assert!(run("pull", &["worker"], &Value::Null).is_err());
    assert!(run("heartbeat", &[], ticket).is_err());
    assert_eq!(run("status", &[], &Value::Null)?, held);
    let answer = json!({"ticket":ticket,"answer":"ok"});
    for _ in 0..2 {
        assert_eq!(run("submit", &[], &answer)?["requires_revalidation"], true);
    }
    let status = run("status", &[], &Value::Null)?;
    assert_eq!(status["state"], json!({"review":1,"waiting":1}));
    assert_eq!(status["budget"]["settled"], 1);
    assert_eq!(run("results", &[], &Value::Null)?[0]["answer"], "ok");
    for action in ["accept", "retry"] {
        assert!(run("review", &["1", "1", action], &Value::Null).is_err());
    }
    assert_eq!(run("status", &[], &Value::Null)?, status);
    assert_eq!(run("cancel", &[], &Value::Null)?["cancelled"], true);
    Ok(())
}

#[test]
fn proposal_requires_its_original_task_and_live_prerequisites_at_handoff() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let path = root.join("goals/parent.json");
    fs::create_dir(root.join("goals"))?;
    let mut goal = json!({"objective":"fix", "done":false,
        "checklist":[{"task":"prepare","status":"done","note":"ready"},
                     {"task":"edit","status":"todo","depends_on":[1]},
                     {"task":"independent","status":"todo"}]});
    state::atomic(&path, &goal)?;
    let bind =
        |tasks: &[usize]| i_services::fleet::coordinator::proposal_binding(root, "parent", tasks);
    assert!(bind(&[]).is_err());
    let proposal = json!({"parent":"parent","delegate":true,"proposal":true,
        "goal_task_ids":[2],"goal":bind(&[2])?.1});
    let current = || check_goal(root, &proposal);
    goal["checklist"][2]["status"] = json!("blocked");
    state::atomic(&path, &goal)?;
    assert!(current()?.is_some());
    goal["checklist"][0]["status"] = json!("blocked");
    state::atomic(&path, &goal)?;
    assert!(
        current().is_err(),
        "stale proposal with a blocked prerequisite"
    );
    goal["checklist"][0]["status"] = json!("done");
    goal["checklist"][1]["task"] = json!("different task");
    state::atomic(&path, &goal)?;
    assert!(current().is_err());
    goal["checklist"] = json!([]);
    state::atomic(&path, &goal)?;
    assert!(current().is_err());
    let general = goal_binding(root, "parent")?.1;
    assert_eq!(bind(&[])?.1, general);
    fs::remove_file(path)?;
    assert!(current().is_err());
    Ok(())
}

#[test]
fn cli_binding_ignores_attempts_but_not_deleted_replaced_or_invalid_goals() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let path = root.join("goals/parent.json");
    fs::create_dir(root.join("goals"))?;
    let mut goal = json!({"objective":"verify", "done":false,
        "verification":{"file":"a","digest":"v1","attempt":"one"}});
    state::atomic(&path, &goal)?;
    let origin = json!({"parent":"parent","goal":goal_binding(root, "parent")?.1});
    let current = || check_goal(root, &origin);
    goal["verification"]["attempt"] = json!("two");
    state::atomic(&path, &goal)?;
    assert!(current()?.is_some());
    goal["instance_id"] = json!("2f4d0cfc-1b91-4811-b1cc-c74c82d963c5");
    state::atomic(&path, &goal)?;
    assert!(current().is_err());
    let another = json!({"parent":"parent","goal":goal_binding(root, "parent")?.1});
    goal["instance_id"] = json!("daba1a9c-10b8-4557-843a-e5337cfa07c0");
    state::atomic(&path, &goal)?;
    assert!(check_goal(root, &another).is_err());
    goal.as_object_mut().unwrap().remove("instance_id");
    goal["verification"]["digest"] = json!("v2");
    state::atomic(&path, &goal)?;
    assert!(current().is_err());
    fs::write(&path, b"broken")?;
    assert!(current().is_err());
    fs::remove_file(&path)?;
    assert!(current().is_err());
    assert!(check_goal(root, &Value::Null)?.is_none());
    assert!(check_goal(root, &json!({"parent":"parent","delegate":true}))?.is_none());
    Ok(())
}
