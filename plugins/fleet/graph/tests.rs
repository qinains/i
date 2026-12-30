use super::*;

mod branch_control;
mod maintenance;
mod scheduling;

fn make(path: &Path, tasks: Value, spare: usize) -> Result<Graph> {
    let budget = tasks.as_array().unwrap().len() + spare;
    let plan = serde_json::from_value(
        json!({"version":1,"context":"Shared note","tasks":tasks,"concurrency":4,"budget":budget}),
    )?;
    Graph::create(path, plan, &Value::Null)
}
fn ticket(job: &Value) -> Ticket {
    serde_json::from_value(job["ticket"].clone()).unwrap()
}
fn run(graph: &mut Graph) -> Result<usize> {
    graph.drain(
        "local",
        32,
        || Ok(()),
        |batch, pulse| {
            pulse()?;
            batch.iter().map(LocalTask::compute).collect()
        },
    )
}

#[test]
fn shared_dependencies_unlock_only_after_explicit_review_and_preserve_deltas() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("fleets/graph.sqlite");
    std::fs::create_dir(dir.path().join("fleets"))?;
    let tasks = json!([
        {"id":5,"op":"agent","instruction":"explain both","depends_on":[1,4]},
        {"id":1,"op":"agent","instruction":"check","depends_on":[3]},
        {"id":4,"op":"sum","depends_on":[2,3]},
        {"id":2,"op":"count","instruction":"na","input":"banana"},
        {"id":3,"op":"count","instruction":"AA","input":"AAA"}
    ]);
    let mut g = make(&path, tasks.clone(), 1)?;
    let summary = Graph::summary(dir.path(), "graph")?;
    assert!(summary.contains("0/5 done") && !summary.contains("Shared note"));
    for name in ["", "../graph", &"a".repeat(65)] {
        let err = Graph::summary(dir.path(), name).unwrap_err();
        assert!(err.to_string().contains("usage: /fleet NAME"));
    }
    let first: String =
        g.inner
            .0
            .query_row(&format!("EXPLAIN QUERY PLAN {DEPENDENCIES}"), [5], |r| {
                r.get(3)
            })?;
    assert!(first.starts_with("SEARCH d "), "{first}");
    assert!(g.pull("a")?.is_none());
    assert_eq!(g.limits()?, (4, 6));
    assert!(make(&path, tasks, 1).is_err());
    assert_eq!(run(&mut g)?, 3);
    assert_eq!(g.page(3)?[0]["result"], 3);
    let work = g.pull("a")?.unwrap();
    assert_eq!(work["dependencies"], json!([[3, "1"]]));
    assert_eq!(work["context"], "Shared note");
    g.renew(ticket(&work))?;
    assert_eq!(g.status()?["budget"]["unconfirmed"], 1);
    drop(g);
    let mut g = Graph::open(&path)?;
    assert!(g.submit(ticket(&work), "  ", true).is_err());
    g.submit(ticket(&work), "first", true)?;
    g.submit(ticket(&work), "first", true)?;
    assert!(g.submit(ticket(&work), "different", true).is_err());
    assert!(g.pull("b")?.is_none());
    assert!(g.review(1, 2, true).is_err());
    g.review(1, 1, false)?;
    assert!(g.submit(ticket(&work), "first", true).is_err());
    let again = g.pull("b")?.unwrap();
    assert_eq!(again["previous_answer"], "first");
    assert_eq!(again["ticket"]["epoch"], 2);
    g.submit(ticket(&again), "new", true)?;
    assert!(g.review(1, 2, false).is_err());
    g.review(1, 2, true)?;
    let parent = g.pull("c")?.unwrap();
    assert_eq!(parent["dependencies"], json!([[1, "new"], [4, "3"]]));
    assert_eq!(g.status()?["complete"], false);
    g.submit(ticket(&parent), "report", true)?;
    g.review(5, 1, true)?;
    assert_eq!(g.status()?["complete"], true);
    assert_eq!(g.status()?["budget"]["settled"], 6);
    assert_eq!(g.history(1, 0)?["operation"], "graph-v1");
    assert_eq!(g.page(4)?[0]["answer"], "report");
    Ok(())
}

#[test]
fn stale_and_cancelled_workers_are_fenced_even_after_restart() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("graph");
    let mut a = make(
        &path,
        json!([
            {"id":1,"op":"agent","resource":7,"instruction":"second"},
            {"id":2,"op":"agent","resource":7,"instruction":"first","priority":1}
        ]),
        0,
    )?;
    let first = a.pull("w")?.unwrap();
    assert_eq!(first["ticket"]["id"], 2);
    let mut b = Graph::open(&path)?;
    assert!(b.pull("other")?.is_none());
    assert!(
        a.claim("other", now() + TTL + 1, Queue::Agent, 1)?
            .is_empty()
    );
    assert_eq!(a.status()?["state"]["unknown"], 1);
    assert_eq!(a.status()?["budget"]["unconfirmed"], 1);
    assert!(b.renew(ticket(&first)).is_err());
    let mut bad = ticket(&first);
    bad.fence.push('x');
    assert!(a.submit(bad, "no", true).is_err());
    b.submit(ticket(&first), "late", true)?;
    b.review(2, 1, true)?;
    let next = a.pull("w")?.unwrap();
    b.cancel()?;
    assert!(a.submit(ticket(&next), "cancelled", true).is_err());
    assert!(b.pull("w")?.is_none());
    assert_eq!(b.status()?["budget"]["unconfirmed"], 1);
    assert!(b.inner.claim("simulation", 1, 1, 1).is_err());
    assert!(b.inner.finish(&[], 1).is_err());
    Ok(())
}

#[test]
fn plan_and_task_limits_are_enforced_before_publication() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("invalid");
    for (field, invalid) in [
        ("version", json!(2)),
        ("concurrency", json!(0)),
        ("concurrency", json!(129)),
        ("budget", json!(0)),
        ("context", json!("x".repeat(MAX_INPUT + 1))),
    ] {
        let mut plan = json!({"version":1,"concurrency":1,"budget":1,
            "tasks":[{"id":1,"op":"agent","instruction":"check"}]});
        plan[field] = invalid;
        let err = Graph::create(&path, serde_json::from_value(plan)?, &Value::Null)
            .err()
            .expect("invalid plan accepted");
        assert_eq!(
            err.to_string(),
            "invalid graph or insufficient budget",
            "{field}"
        );
        assert!(!path.exists());
    }
    for task in [
        json!({"id":0,"op":"agent","instruction":"check"}),
        json!({"id":2,"op":"agent","instruction":"check","input":"x".repeat(MAX_INPUT + 1)}),
        json!({"id":2,"op":"agent","instruction":"x".repeat(MAX_ANSWER + 1)}),
        json!({"id":2,"op":"agent","instruction":"check","resource":0}),
        json!({"id":2,"op":"agent","instruction":"check","expected":"  "}),
        json!({"id":2,"op":"agent","instruction":"check","expected":"x".repeat(MAX_ANSWER + 1)}),
        json!({"id":2,"op":"count","instruction":"x","expected":"0"}),
        json!({"id":2,"op":"count","instruction":""}),
        json!({"id":2,"op":"count","instruction":"x","depends_on":[1]}),
        json!({"id":2,"op":"sum"}),
        json!({"id":2,"op":"sum","depends_on":[1],"input":"x"}),
        json!({"id":2,"op":"sum","depends_on":[1],"instruction":"x"}),
    ] {
        let tasks = json!([{"id":1,"op":"count","instruction":"x"},task]);
        assert!(make(&path, tasks, 0).is_err());
        assert!(!path.exists());
    }
    Ok(())
}

#[test]
fn completed_receipt_replays_cannot_duplicate_events_or_acknowledge_without_scope() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("delivery.sqlite");
    let scope = json!({"session_id":"s","turn_id":"t","fleet":"delivery"});
    let plan = serde_json::from_value(json!({"version":1,"concurrency":1,"budget":1,
        "tasks":[{"id":1,"op":"agent","instruction":"check","expected":"ok"}]}))?;
    let mut g = Graph::create(&path, plan, &json!({"delegate":true,"delivery":scope}))?;
    let job = g.pull("worker")?.unwrap();
    g.submit(ticket(&job), "ok", true)?;
    drop(g);
    let mut g = Graph::open(&path)?;
    let before = g.status()?;
    assert_eq!(before["state"], json!({"done":1}));
    assert_eq!(before["budget"]["settled"], 1);
    assert_eq!(before["delivery"]["events"][0]["acknowledged"], false);
    g.submit(ticket(&job), "ok", true)?;
    assert!(g.submit(ticket(&job), "changed", true).is_err());
    assert!(g.confirm_delivery(&Value::Null).is_err());
    assert_eq!(g.status()?, before);
    g.confirm_delivery(&scope)?;
    assert_eq!(g.delivery()?["events"][0]["acknowledged"], true);
    Ok(())
}

#[test]
fn invalid_graphs_cannot_publish_or_unlock_work() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("bad");
    for tasks in [
        json!([]),
        json!([{"id":1,"op":"shell"}]),
        json!([{"id":1,"op":"sum","depends_on":[1]}]),
        json!([{"id":1,"op":"sum","depends_on":[2]}]),
        json!([{"id":1,"op":"sum","depends_on":[2,2]}]),
        json!([{"id":1,"op":"agent","instruction":"ok"},{"id":1,"op":"agent","instruction":"duplicate"}]),
        json!([{"id":1,"op":"agent","instruction":"ok","unknown":true}]),
    ] {
        assert!(make(&path, tasks, 0).is_err());
        assert!(!path.exists());
    }
    let tasks = json!([{"id":1,"op":"count","instruction":"x","input":"xxx"},{"id":2,"op":"sum","depends_on":[1]}]);
    for wrong in [-1, 0] {
        let mut graph = make(&dir.path().join(format!("bad-{wrong}")), tasks.clone(), 0)?;
        assert!(
            graph
                .drain("bad", 32, || Ok(()), |_, _| Ok(vec![wrong]))
                .is_err()
        );
        assert_eq!(graph.status()?["state"], json!({"rejected":1,"waiting":1}));
        assert_eq!(run(&mut graph)?, 0);
    }
    let mut graph = make(&dir.path().join("lost"), tasks, 0)?;
    assert!(
        graph
            .drain("lost", 32, || Ok(()), |_, _| Ok(vec![]))
            .is_err()
    );
    assert_eq!(graph.status()?["state"], json!({"unknown":1,"waiting":1}));
    assert_eq!(graph.status()?["budget"]["unconfirmed"], 1);
    drop(graph);
    let mut graph = Graph::open(&dir.path().join("lost"))?;
    assert_eq!(run(&mut graph)?, 2);
    assert_eq!(graph.page(1)?[0]["result"], 3);
    assert_eq!(graph.status()?["budget"]["settled"], 2);
    Ok(())
}

#[test]
fn expired_local_attempts_settle_in_place_without_replaying_agents() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("graph");
    let mut g = make(
        &path,
        json!([
            {"id":1,"op":"count","instruction":"a","input":"banana"},
            {"id":2,"op":"sum","depends_on":[1]},
            {"id":3,"op":"agent","instruction":"external"},
            {"id":4,"op":"agent","instruction":"review","depends_on":[2]}
        ]),
        0,
    )?;
    let agent = g.pull("remote")?.unwrap();
    let db = Connection::open(&path)?;
    let stale = g
        .drain(
            "lost",
            1,
            || Ok(()),
            |tasks, _| {
                if matches!(tasks, [LocalTask::Sum { .. }]) {
                    db.execute("UPDATE job SET expiry=0 WHERE state='sent'", [])?;
                    return Ok(vec![-1]);
                }
                tasks.iter().map(LocalTask::compute).collect()
            },
        )
        .unwrap_err();
    assert_eq!(stale.to_string(), "stale worker result");
    assert_eq!(g.status()?["state"]["sent"], 2);
    drop(db);
    drop(g);
    let mut g = Graph::open(&path)?;
    let recover = |g: &mut Graph| g.drain("new", 1, || Ok(()), |_, _| panic!("second dispatch"));
    assert_eq!(recover(&mut g)?, 1);
    let status = g.status()?;
    assert_eq!(status["state"], json!({"unknown":1,"done":2,"ready":1}));
    assert_eq!(
        status["budget"],
        json!({"available":1,"reserved":0,"settled":2,"unconfirmed":1})
    );
    let events = g.history(2, 0)?["events"].clone();
    let last = events.as_array().unwrap().last().unwrap();
    assert_eq!(last["epoch"], 1);
    assert_eq!(last["worker"], "lost");
    assert_eq!(recover(&mut g)?, 0);
    assert_eq!(g.history(2, 0)?["events"], events);
    assert_eq!(g.status()?, status);
    let review = g.pull("judge")?.unwrap();
    assert_eq!(review["dependencies"], json!([[2, "3"]]));
    g.submit(ticket(&agent), "late", false)?;
    assert_eq!(g.status()?["budget"]["settled"], 3);
    Ok(())
}

#[test]
fn revoked_during_local_execution_or_recovery_does_not_unlock_dependents() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("graph");
    let mut g = make(
        &path,
        json!([
            {"id":1,"op":"count","instruction":"x","input":"xx"},
            {"id":2,"op":"count","instruction":"y","input":"y"},
            {"id":3,"op":"sum","depends_on":[1,2]}
        ]),
        0,
    )?;
    let revoked = std::cell::RefCell::new(false);
    let allowed = || {
        let guard = revoked.borrow();
        ensure!(!*guard, "revoked");
        Ok(guard)
    };
    let err = g
        .drain("local", 2, allowed, |_, _| {
            *revoked.borrow_mut() = true;
            Ok(vec![2, 1])
        })
        .unwrap_err();
    assert_eq!(err.to_string(), "revoked");
    let blocked = g.status()?;
    assert_eq!(blocked["state"], json!({"unknown":2,"waiting":1}));
    assert_eq!(blocked["budget"]["unconfirmed"], 2);
    assert!(g.page(0)?.iter().all(|row| row["result"].is_null()));
    assert!(
        g.drain("local", 2, allowed, |_, _| panic!("revoked"))
            .is_err()
    );
    assert_eq!(g.status()?, blocked);
    // The second row cannot commit. The first result and its audit must roll back too.
    g.inner.0.execute_batch(
        "CREATE TEMP TRIGGER fail BEFORE UPDATE OF state ON job
      WHEN NEW.id=2 AND NEW.state='done' BEGIN SELECT RAISE(IGNORE); END;",
    )?;
    assert!(run(&mut g).is_err());
    assert_eq!(g.status()?, blocked);
    drop(g);
    let mut g = Graph::open(&path)?;
    assert_eq!(run(&mut g)?, 3);
    assert_eq!(g.page(2)?[0]["result"], 3);
    assert_eq!(g.status()?["budget"]["settled"], 3);
    Ok(())
}

#[test]
fn cancelled_local_lease_never_recovers() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("graph");
    let mut g = make(
        &path,
        json!([{"id":1,"op":"count","instruction":"a","input":"abc"}]),
        0,
    )?;
    let mut other = Graph::open(&path)?;
    assert!(
        g.drain(
            "w",
            1,
            || Ok(()),
            |_, _| {
                other.cancel()?;
                Ok(vec![1])
            }
        )
        .is_err()
    );
    let status = other.status()?;
    assert_eq!(status["state"], json!({"unknown":1}));
    assert_eq!(run(&mut g)?, 0);
    assert_eq!(g.status()?, status);
    Ok(())
}

#[test]
fn shared_resources_use_one_head_per_queue_and_recheck_authorization() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("graph");
    let mut g = make(
        &path,
        json!([
            {"id":1,"op":"agent","instruction":"go","resource":7,"expected":"pass"},
            {"id":2,"op":"count","instruction":"x","input":"xx","resource":7},
            {"id":3,"op":"agent","instruction":"other","resource":7,"priority":3,"expected":"pass"},
            {"id":4,"op":"count","instruction":"y","input":"yy","resource":7,"priority":4},
            {"id":5,"op":"sum","depends_on":[2,4]},
        ]),
        1,
    )?;
    let first = g.pull("a")?.unwrap();
    assert_eq!(first["ticket"]["id"], 3);
    assert!(first.get("expected").is_none());
    assert_eq!(run(&mut g)?, 0);
    g.submit(ticket(&first), "pass", false)?;
    assert_eq!(g.page(2)?[0]["state"], "review");
    g.review(3, 1, true)?;
    let next = g.pull("a")?.unwrap();
    assert_eq!(next["ticket"]["id"], 1);
    g.submit(ticket(&next), "wrong", true)?;
    let (_, branch) = g.branch(1, 1)?;
    assert!(!branch.to_string().contains("pass"));
    assert!(
        branch["messages"][1]["content"]
            .as_str()
            .unwrap()
            .ends_with("wrong")
    );
    assert!(g.branch(1, 2).is_err());
    assert!(g.review(1, 1, true).is_err());
    g.review(1, 1, false)?;
    let again = g.pull("a")?.unwrap();
    g.submit(ticket(&again), "pass", true)?;
    assert_eq!(run(&mut g)?, 3);
    assert_eq!(g.page(4)?[0]["result"], 4);
    assert_eq!(g.status()?["complete"], true);
    Ok(())
}
#[test]
fn exponential_sum_cannot_consume_any_budget() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("overflow");
    let jobs = (1..=93)
        .map(|id| {
            if id < 3 {
                json!({"id":id,"op":"count","instruction":"x","input":"x"})
            } else {
                json!({"id":id,"op":"sum","depends_on":[id-2,id-1]})
            }
        })
        .collect();
    let err = make(&path, Value::Array(jobs), 0).err().unwrap();
    assert!(err.to_string().contains("overflow"));
    assert!(!path.exists());
    Ok(())
}
