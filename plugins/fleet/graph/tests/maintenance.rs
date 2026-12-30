use super::*;

#[test]
fn native_handoff_never_leaves_a_partially_sent_wave() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("native.sqlite");
    let tasks = (1..=4)
        .map(|id| json!({"id":id,"op":"agent","instruction":"analyze"}))
        .collect::<Vec<_>>();
    let plan = json!({"version":1,"concurrency":2,"budget":4,"tasks":tasks});
    let mut graph = Graph::create(
        &path,
        serde_json::from_value(plan)?,
        &json!({"delegate":true,"rounds":1}),
    )?;
    let before = graph.status()?;
    graph.inner.0.execute_batch(
        "CREATE TEMP TRIGGER fail_second BEFORE UPDATE OF state ON job
        WHEN NEW.id=2 AND NEW.state='sent' BEGIN SELECT RAISE(ABORT,'interrupted'); END;",
    )?;
    assert!(graph.handoff_delegates(&[], 1, 2, &|| Ok(())).is_err());
    assert_eq!(Graph::open(&path)?.status()?, before);
    graph.inner.0.execute_batch("DROP TRIGGER fail_second")?;
    for (first, width) in [(1, 5), (1, 3), (2, 2)] {
        assert!(
            graph
                .handoff_delegates(&[], first, width, &|| Ok(()))
                .is_err()
        );
        assert_eq!(graph.status()?, before);
    }
    let first = graph.handoff_delegates(&[], 1, 2, &|| Ok(()))?;
    let opened = Graph::open(&path)?.status()?;
    assert_eq!(opened["budget"]["unconfirmed"], 2);
    assert_ne!(first[0].fence, first[1].fence);
    let mut replies = first
        .into_iter()
        .map(|t| (t, "ok".into()))
        .collect::<Vec<_>>();
    replies.reverse();
    assert!(
        graph
            .handoff_delegates(&replies, 3, 2, &|| anyhow::bail!("revoked"))
            .is_err()
    );
    assert_eq!(graph.status()?, opened);
    let next = graph.handoff_delegates(&replies, 3, 2, &|| Ok(()))?;
    assert_eq!(graph.status()?["budget"]["settled"], 2);
    assert!(graph.handoff_delegates(&replies, 3, 2, &|| Ok(())).is_err());
    let mut last = next
        .into_iter()
        .map(|t| (t, "done".into()))
        .collect::<Vec<_>>();
    last[1].0.epoch += 1;
    assert!(graph.handoff_delegates(&last, 5, 0, &|| Ok(())).is_err());
    assert_eq!(graph.status()?["budget"]["settled"], 2);
    last[1].0.epoch -= 1;
    graph.handoff_delegates(&last, 5, 0, &|| panic!("unexpected dispatch"))?;
    graph.handoff_delegates(&last, 5, 0, &|| Ok(()))?;
    let after = Graph::open(&path)?.status()?;
    assert_eq!(after["budget"]["settled"], 4);
    assert_eq!(after["spent"], 4);
    assert_eq!(after["state"]["review"], 4);
    assert_eq!(after["complete"], false);
    Ok(())
}

#[test]
fn native_handoff_rejects_other_workflows() -> Result<()> {
    let dir = tempfile::tempdir()?;
    for (i, origin) in [
        json!({}),
        json!({"delegate":true,"delivery":{},"rounds":1}),
        json!({"delegate":true,"goal_task_ids":[1],"rounds":1}),
        json!({"delegate":true,"rounds":2}),
    ]
    .into_iter()
    .enumerate()
    {
        let plan = json!({"version":1,"concurrency":1,"budget":1,
            "tasks":[{"id":1,"op":"agent","instruction":"check"}]});
        let mut graph = Graph::create(
            &dir.path().join(format!("{i}.sqlite")),
            serde_json::from_value(plan)?,
            &origin,
        )?;
        let before = graph.status()?;
        assert!(graph.handoff_delegates(&[], 1, 1, &|| Ok(())).is_err());
        assert_eq!(graph.status()?, before);
    }
    Ok(())
}

#[test]
fn session_tree_is_bounded_even_for_large_graphs() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let home = dir.path().join("fleets");
    std::fs::create_dir(&home)?;
    let tasks = (1..=12)
        .map(|id| json!({"id":id,"op":"agent","instruction":"not public"}))
        .collect::<Vec<_>>();
    let mut graph = Graph::create(
        &home.join("test.sqlite"),
        serde_json::from_value(
            json!({"version":1,"parent":"demo","concurrency":1,"budget":12,"tasks":tasks}),
        )?,
        &json!({"parent":"demo","session_id":"fixture"}),
    )?;
    graph.control(1, 0, "pause", None)?;
    let tree = Graph::session_summary(dir.path(), "test", "fixture")?;
    assert!(
        tree.contains("4 more")
            && tree.contains("(paused)")
            && !tree.contains("#9")
            && !tree.contains("not public")
    );
    Ok(())
}

#[test]
fn inquiry_steps_are_ticket_fenced_ordered_and_bounded() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let home = dir.path().join("fleets");
    std::fs::create_dir(&home)?;
    let path = home.join("test.sqlite");
    let plan = json!({"version":1,"concurrency":1,"budget":1,
        "tasks":[{"id":1,"op":"agent","instruction":"private"}]});
    let mut graph = Graph::create(
        &path,
        serde_json::from_value(plan)?,
        &json!({"delegate":true,"session_id":"fixture","rounds":2,"goal_task_ids":[8]}),
    )?;
    let item = graph.pull("native")?.unwrap();
    let t = ticket(&item);
    let digest = "a".repeat(64);
    for (n, kind, value) in [
        (0, "read", digest.as_str()),
        (1, "shell", &digest),
        (1, "read", "invalid"),
        (2, "read", &digest),
        (3, "read", &digest),
    ] {
        assert!(graph.checkpoint_inquiry(&t, n, kind, value).is_err());
    }
    assert!(graph.retire_delegate(1, 1).is_err());
    graph.checkpoint_inquiry(&t, 1, "search", &digest)?;
    assert!(graph.checkpoint_inquiry(&t, 1, "read", &digest).is_err());
    let summary = Graph::session_summary(dir.path(), "test", "fixture")?;
    assert!(
        summary.contains("Goal #8") && summary.contains("round 1") && !summary.contains("private")
    );
    graph.submit(ticket(&item), "reply", false)?;
    assert!(graph.checkpoint_inquiry(&t, 2, "final", &digest).is_err());
    assert_eq!(
        Graph::open(&path)?.status()?["steps"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    Ok(())
}

#[test]
fn a_failed_plain_dispatch_leaves_neither_a_lease_nor_a_charge() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("graph.sqlite");
    let mut graph = make(
        &path,
        json!([{"id":1,"op":"agent","instruction":"check"}]),
        0,
    )?;
    let before = graph.status()?;
    graph.inner.0.execute_batch(
        "CREATE TEMP TRIGGER fail_dispatch BEFORE UPDATE OF state ON job
        WHEN NEW.state='sent' BEGIN SELECT RAISE(ABORT,'interrupted'); END;",
    )?;
    assert!(graph.pull("native").is_err());
    drop(graph);
    let mut reopened = Graph::open(&path)?;
    assert_eq!(reopened.status()?, before);
    let item = reopened.pull("native")?.unwrap();
    assert_eq!(item["ticket"]["epoch"], 1);
    assert!(reopened.pull("native")?.is_none());
    reopened.submit(ticket(&item), "ok", false)?;
    assert_eq!(reopened.status()?["budget"]["settled"], 1);
    Ok(())
}

#[test]
fn maintenance_does_not_turn_delegations_or_dynamic_work_into_local_jobs() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let home = dir.path().join("fleets");
    std::fs::create_dir(&home)?;
    for delegated in [false, true] {
        let name = if delegated { "delegated" } else { "dynamic" };
        let mut plan = json!({"version":1,"concurrency":1,"budget":4,
            "tasks":[{"id":1,"op":"agent","instruction":"inspect"}]});
        if !delegated {
            plan["expansion"] = json!({"max_depth":2,"max_nodes":4,"max_fanout":2,
                "deadline":now()+600,"reserve":2});
        }
        let mut graph = Graph::create(
            &home.join(format!("{name}.sqlite")),
            serde_json::from_value(plan)?,
            &json!({"delegate":delegated}),
        )?;
        let report = || Graph::reconciliation(dir.path(), name);
        assert_eq!(report()?["next"], json!([]));
        assert!(graph.start_runner("start").is_err());
        assert!(graph.stop_runner().is_err());
        assert!(graph.runner_status()?.is_null());
        assert!(graph.pull("original")?.is_some());
        let sent = report()?;
        assert_eq!(sent["receipts"]["awaiting_agent"], 1);
        assert_eq!(
            sent["next"].to_string().contains("--fleet submit"),
            !delegated
        );
        if delegated {
            assert!(graph.reconcile_local().is_err());
            assert_eq!(report()?, sent);
        }
        graph.cancel()?;
        let cancelled = report()?;
        assert!(!cancelled["next"].to_string().contains("--fleet submit"));
        assert_eq!(cancelled["budget"]["unconfirmed"], 1);
        assert_eq!(cancelled["spent"], 1);
    }
    Ok(())
}

#[test]
fn expired_remote_attempt_is_not_replayed_or_forgiven_by_local_repair() -> Result<()> {
    let dir = tempfile::tempdir()?;
    std::fs::create_dir(dir.path().join("fleets"))?;
    let path = dir.path().join("fleets/demo.sqlite");
    let mut g = make(
        &path,
        json!([
            {"id":1,"op":"count","instruction":"a","input":"a"},
            {"id":2,"op":"agent","instruction":"human only"}
        ]),
        0,
    )?;
    assert!(g.start_runner("start").is_err());
    assert!(g.runner_status()?.is_null());
    let local = g.claim("lost", 10, Queue::Local { workers: 1 }, 1)?;
    g.inner.dispatch(&local, 10)?;
    let remote = g.claim("late", 10, Queue::Agent, 1)?;
    g.inner.dispatch(&remote, 10)?;
    let sent = g.status()?;
    let check = Graph::reconciliation(dir.path(), "demo")?;
    assert_eq!(
        check["receipts"],
        json!({
            "expired":2,"in_flight":0,"unknown":0,"recoverable":1,"awaiting_agent":1
        })
    );
    assert_eq!(g.status()?, sent);
    assert_eq!(g.reconcile_local()?, 1);
    assert_eq!(g.reconcile_local()?, 0);
    assert_eq!(g.status()?["budget"]["unconfirmed"], 1);
    assert!(g.pull("duplicate")?.is_none());
    assert_eq!(g.status()?["state"]["unknown"], 1);
    let l = &remote[0];
    g.submit(
        Ticket {
            id: l.id,
            epoch: l.epoch,
            worker: l.worker.clone(),
            fence: l.fence.clone(),
        },
        "real",
        true,
    )?;
    assert_eq!(g.status()?["spent"], 2);
    assert_eq!(g.page(1)?[0]["state"], "review");
    Ok(())
}

#[test]
fn unproven_dispatch_rolls_back_recovery_without_releasing_dependents() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut g = make(
        &dir.path().join("demo.sqlite"),
        json!([
            {"id":1,"op":"count","instruction":"a","input":"a"},
            {"id":2,"op":"count","instruction":"a","input":"aa"},
            {"id":3,"op":"sum","depends_on":[1]}
        ]),
        0,
    )?;
    let leases = g.claim("lost", 10, Queue::Local { workers: 1 }, 2)?;
    g.inner.dispatch(&leases, 10)?;
    g.inner
        .0
        .execute("UPDATE job SET worker='other' WHERE id=2", [])?;
    let before = g.status()?;
    assert!(g.reconcile_local().is_err());
    assert_eq!(g.status()?, before);
    assert!(g.page(0)?[0]["result"].is_null());
    g.cancel()?;
    assert_eq!(g.reconcile_local()?, 0);
    assert_eq!(g.status()?["budget"]["unconfirmed"], 2);
    Ok(())
}

#[test]
fn runner_token_is_single_use_and_a_stale_lease_cannot_cross_the_dispatch_fence() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("demo.sqlite");
    let mut g = make(
        &path,
        json!([{"id":1,"op":"count","instruction":"a","input":"a"}]),
        0,
    )?;
    let (one, key) = g.start_runner("start")?;
    assert!(!g.status()?.to_string().contains(&key));
    assert!(g.attach_runner("forged").is_err());
    assert_eq!(g.attach_runner(&key)?, one);
    assert!(g.attach_runner(&key).is_err());
    g.check_runner(one, &key)?;
    assert!(g.check_runner(one, "other graph").is_err());
    let leases = g.claim("runner-1-old", 10, Queue::Local { workers: 1 }, 1)?;
    let next = Graph::open(&path)?;
    let (two, key2) = next.start_runner("takeover")?;
    assert!(g.runner_state(one, "finished").is_err());
    assert!(g.inner.dispatch(&leases, 10).is_err());
    assert_eq!(g.status()?["spent"], 0);
    next.runner_state(two, "failed")?;
    assert!(next.attach_runner(&key2).is_err());
    let (three, key3) = next.start_runner("resume")?;
    assert_eq!(next.attach_runner(&key3)?, three);
    assert!(g.inner.dispatch(&leases, 10).is_err());
    g.cancel()?;
    assert_eq!(next.runner_status()?["state"], "stopped");
    assert!(next.runner_state(three, "running").is_err());
    assert!(next.start_runner("resume").is_err());
    assert_eq!(next.status()?["spent"], 0);
    Ok(())
}
