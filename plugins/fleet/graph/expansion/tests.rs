use super::*;
use std::sync::Barrier;

fn plan(nodes: Value, budget: i64) -> Value {
    json!({"version":1,"concurrency":2,"budget":budget,"tasks":nodes,
        "expansion":{"max_depth":2,"max_nodes":20,"max_fanout":4,
                     "deadline":now()+3600,"reserve":2,"expected":"verified"}})
}
fn create(path: &Path, plan: Value) -> Result<Graph> {
    Graph::create(path, serde_json::from_value(plan)?, &Value::Null)
}
fn worker(id: i64) -> Value {
    json!({"id":id,"op":"agent","instruction":format!("inspect #{id}")})
}
fn count(id: i64) -> Value {
    json!({"id":id,"op":"count","instruction":"a","input":format!("aa-{id}")})
}
fn split(graph: &mut Graph, job: &Value, tasks: Value) -> Result<Value> {
    graph.expand(
        serde_json::from_value(job["ticket"].clone())?,
        serde_json::from_value(tasks)?,
    )
}
fn submit(graph: &mut Graph, job: &Value, reply: &str) -> Result<()> {
    graph.submit(serde_json::from_value(job["ticket"].clone())?, reply, true)
}
fn run(graph: &mut Graph) -> Result<usize> {
    graph.drain(
        "local",
        4,
        || Ok(()),
        |batch, _| batch.iter().map(LocalTask::compute).collect(),
    )
}

#[test]
fn paused_and_superseded_tickets_cannot_expand_or_consume_the_root_reserve() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let mut g = create(&tmp.path().join("graph"), plan(json!([worker(1)]), 5))?;
    let first = g.pull("old")?.unwrap();
    g.control(1, 1, "pause", None)?;
    assert!(split(&mut g, &first, json!([worker(2)])).is_err());
    g.control(1, 1, "resume", None)?;
    assert_eq!(g.status()?["expansion"]["spare"], 2);
    g.control(1, 1, "steer", Some("change"))?;
    assert!(split(&mut g, &first, json!([worker(2)])).is_err());
    assert_eq!(g.status()?["expansion"]["spare"], 1);
    submit(&mut g, &first, "old")?;
    let revised = g.pull("revised")?.unwrap();
    submit(&mut g, &revised, "almost")?;
    g.control(1, 2, "steer", Some("again"))?;
    assert_eq!(g.status()?["expansion"]["spare"], 0);
    let last = g.pull("new")?.unwrap();
    assert!(g.control(1, 3, "steer", Some("denied")).is_err());
    submit(&mut g, &last, "ok")?;
    assert!(g.control(1, 3, "steer", Some("also denied")).is_err());
    g.review(1, 3, true)?;
    assert_eq!(g.status()?["remaining"], 2);
    assert_eq!(g.status()?["complete"], true);
    Ok(())
}

#[test]
fn nested_splits_survive_restart_and_only_unlock_verified_edges() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("nested");
    let nodes = json!([
        {"id":1,"op":"agent","instruction":"root","depends_on":[2],"expected":"root accepted"},
        count(2), {"id":3,"op":"agent","instruction":"review","depends_on":[1]}
    ]);
    let mut g = create(&path, plan(nodes, 13))?;
    assert_eq!(run(&mut g)?, 1);
    let root = g.pull("first")?.unwrap();
    assert_eq!(root["depth"], 0);
    assert_eq!(root["expanded"], false);
    assert_eq!(root["dependencies"], json!([[2, "2"]]));
    assert!(!root.to_string().contains("verified"));
    let split_result = split(
        &mut g,
        &root,
        json!([
            worker(10),count(11),{"id":12,"op":"sum","depends_on":[11]},
            {"id":13,"op":"agent","instruction":"join","depends_on":[10,12]}
        ]),
    )?;
    assert_eq!(
        split_result,
        json!({"expanded":true,"id":1,"epoch":1,"added":4,"nodes":7})
    );
    let branch = g.pull("sub")?.unwrap();
    assert_eq!(branch["parent"], 1);
    assert_eq!(branch["depth"], 1);
    split(&mut g, &branch, json!([count(21), count(22)]))?;
    assert!(g.pull("blocked")?.is_none());
    assert_eq!(g.status()?["expansion"]["spare"], 0);
    assert_eq!(g.limits()?, (2, 13));
    drop(g);

    let mut g = Graph::open(&path)?;
    assert_eq!(run(&mut g)?, 4);
    let again = g.pull("join")?.unwrap();
    assert_eq!(again["expanded"], true);
    assert_eq!(again["ticket"]["id"], 10);
    assert_eq!(again["ticket"]["epoch"], 2);
    assert_eq!(again["dependencies"], json!([[21, "2"], [22, "2"]]));
    assert!(submit(&mut g, &branch, "verified").is_err());
    g.submit(
        serde_json::from_value(again["ticket"].clone())?,
        "verified",
        false,
    )?;
    assert!(g.pull("not yet")?.is_none());
    g.review(10, 2, true)?;
    let join = g.pull("join")?.unwrap();
    assert_eq!(join["dependencies"], json!([[10, "verified"], [12, "2"]]));
    submit(&mut g, &join, "verified")?;
    let root_again = g.pull("synthesis")?.unwrap();
    assert_eq!(
        root_again["dependencies"],
        json!([
            [2, "2"],
            [10, "verified"],
            [11, "2"],
            [12, "2"],
            [13, "verified"]
        ])
    );
    submit(&mut g, &root_again, "root accepted")?;
    assert!(submit(&mut g, &root, "stale").is_err());
    let last = g.pull("final")?.unwrap();
    assert_eq!(last["dependencies"], json!([[1, "root accepted"]]));
    submit(&mut g, &last, "checked")?;
    assert_eq!(g.status()?["complete"], false);
    g.review(3, 1, true)?;
    assert_eq!(g.status()?["complete"], true);
    assert_eq!(
        g.status()?["budget"],
        json!({"available":2,"settled":11,"reserved":0,"unconfirmed":0})
    );
    let history = g.history(21, 0)?;
    assert_eq!(history["nodes"], 9);
    assert_eq!(history["parent"], 10);
    assert_eq!(history["depth"], 2);
    assert!(
        g.history(10, 0)?["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["state"] == "waiting" && e["epoch"] == 1)
    );
    Ok(())
}

#[test]
fn invalid_limits_are_rejected_before_publication() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("graph");
    let manifest = plan(json!([worker(1)]), 9);
    for (field, bad) in [
        ("max_depth", json!(33)),
        ("max_fanout", json!(65)),
        ("max_nodes", json!(0)),
        ("max_nodes", json!(100001)),
        ("deadline", json!(now())),
        ("reserve", json!(1)),
        ("reserve", json!(9)),
        ("expected", json!("  ")),
        ("unrecognized", json!(1)),
    ] {
        let mut bad_plan = manifest.clone();
        bad_plan["expansion"][field] = bad;
        assert!(create(&path, bad_plan).is_err());
        assert!(!path.exists());
    }
    assert!(
        Graph::create(
            &path,
            serde_json::from_value(manifest.clone())?,
            &json!({"delegate":true})
        )
        .is_err()
    );
    assert!(!path.exists());
    let mut fixed = manifest;
    fixed.as_object_mut().unwrap().remove("expansion");
    let mut g = create(&path, fixed)?;
    let active = g.pull("test")?.unwrap();
    assert!(split(&mut g, &active, json!([worker(2)])).is_err());
    Ok(())
}

#[test]
fn invalid_or_partial_proposals_rollback_all_nodes_events_and_budget() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let mut root = worker(1);
    root["resource"] = json!(7);
    let mut g = create(&tmp.path().join("graph"), plan(json!([root]), 12))?;
    let active = g.pull("test")?.unwrap();
    let before = g.status()?;
    for invalid in [
        json!([]),
        json!([worker(2), worker(3), worker(4), worker(5), worker(6)]),
        json!([worker(2), worker(1)]),
        json!([worker(2), worker(2)]),
        json!([worker(2),{"id":3,"op":"agent","instruction":" inspect #2 "}]),
        json!([{"id":2,"op":"agent","instruction":"loop","depends_on":[1]}]),
        json!([{"id":2,"op":"agent","instruction":"x","depends_on":[3]},
               {"id":3,"op":"agent","instruction":"y","depends_on":[2]}]),
        json!([{"id":2,"op":"agent","instruction":"x","expected":"self approval"}]),
        json!([{"id":2,"op":"agent","instruction":"x","resource":8}]),
    ] {
        assert!(split(&mut g, &active, invalid).is_err());
        assert_eq!(g.status()?, before);
        assert!(g.page(1)?.is_empty());
        assert!(g.pull("other")?.is_none());
    }
    let mut bad = active.clone();
    bad["ticket"]["fence"] = json!("wrong");
    assert!(split(&mut g, &bad, json!([worker(2)])).is_err());
    for (key, clause) in [
        ("job", "BEFORE INSERT ON job"),
        ("edge", "BEFORE INSERT ON dependency WHEN NEW.task!=1"),
        ("parent", "BEFORE INSERT ON dependency WHEN NEW.task=1"),
        ("queue", "BEFORE UPDATE ON job WHEN NEW.state='ready'"),
        (
            "finish",
            "BEFORE UPDATE ON job WHEN NEW.id=1 AND NEW.state='waiting'",
        ),
    ] {
        g.inner.0.execute_batch(&format!(
            "CREATE TRIGGER skip_{key} {clause} BEGIN SELECT RAISE(IGNORE); END;"
        ))?;
        assert!(
            split(
                &mut g,
                &active,
                json!([count(2),{"id":3,"op":"sum","depends_on":[2]}])
            )
            .is_err()
        );
        assert_eq!(g.status()?, before);
        assert_eq!(g.history(1, 0)?["events"].as_array().unwrap().len(), 2);
        assert!(g.page(1)?.is_empty());
        g.inner
            .0
            .execute_batch(&format!("DROP TRIGGER skip_{key}"))?;
    }
    split(&mut g, &active, json!([worker(2), worker(3)]))?;
    let first = g.pull("one")?.unwrap();
    assert!(g.pull("two")?.is_none()); // Parent's exclusive resource is inherited.
    submit(&mut g, &first, "verified")?;
    assert!(g.pull("two")?.is_some());
    Ok(())
}

#[test]
fn ancestors_retries_and_reviews_hold_their_own_slots() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let mut p = plan(json!([worker(1)]), 6);
    p["expansion"]["max_depth"] = json!(1);
    let mut g = create(&tmp.path().join("graph"), p)?;
    assert_eq!(g.availability()?, "ready");
    let root = g.pull_wait("test", Duration::ZERO, || Ok(()))?.unwrap();
    split(&mut g, &root, json!([worker(2)]))?;
    assert!(split(&mut g, &root, json!([worker(3)])).is_err());
    let child = g.pull_wait("test", Duration::ZERO, || Ok(()))?.unwrap();
    assert!(split(&mut g, &child, json!([worker(3)])).is_err());
    submit(&mut g, &child, "incorrect")?;
    assert!(g.review(2, 1, true).is_err());
    g.review(2, 1, false)?;
    let retry = g.pull("other")?.unwrap();
    assert_eq!(retry["previous_answer"], "incorrect");
    assert_eq!(g.status()?["expansion"]["spare"], 0);
    submit(&mut g, &retry, "verified")?;
    let again = g.pull("synthesis")?.unwrap();
    submit(&mut g, &again, "ok")?;
    let before = g.status()?;
    assert!(g.review(1, 2, false).is_err());
    assert_eq!(g.status()?, before);
    g.review(1, 2, true)?;
    assert_eq!(g.status()?["complete"], true);
    assert_eq!(g.status()?["budget"]["available"], 2);
    Ok(())
}

#[test]
fn parallel_proposals_compete_for_one_root_balance_and_peak_cap() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    for same in [false, true] {
        let path = tmp.path().join(format!("fleet-{same}"));
        let mut g = create(&path, plan(json!([worker(1), worker(2), worker(3)]), 7))?;
        let a = g.pull("first")?.unwrap();
        let b = g.pull("second")?.unwrap();
        assert!(g.pull("no slot")?.is_none());
        let mut other = Graph::open(&path)?;
        let gate = Barrier::new(2);
        let (one, two) = std::thread::scope(|scope| {
            let one = scope.spawn(|| {
                gate.wait();
                split(&mut g, &a, json!([worker(4)]))
            });
            gate.wait();
            let two = split(&mut other, if same { &a } else { &b }, json!([worker(5)]));
            (one.join().unwrap(), two)
        });
        assert_ne!(one.is_ok(), two.is_ok());
        let summary = g.status()?;
        assert_eq!(summary["nodes"], 4);
        assert_eq!(summary["spent"], 2);
        assert_eq!(summary["budget"]["unconfirmed"], 1);
        assert_eq!(summary["expansion"]["spare"], 0);
        assert_eq!(summary["peak_leases"], 2);
        assert!(other.pull("fill")?.is_some());
        assert!(g.pull("over cap")?.is_none());
        g.cancel()?;
        let cancelled = Graph::open(&path)?.status()?;
        assert_eq!(cancelled["state"], json!({"cancelled":2,"unknown":2}));
        assert_eq!(
            cancelled["budget"],
            json!({"available":4,"reserved":0,"settled":1,"unconfirmed":2})
        );
        for stale in [&a, &b] {
            assert!(split(&mut other, stale, json!([worker(6)])).is_err());
            assert!(submit(&mut other, stale, "late").is_err());
        }
        assert_eq!(other.status()?, cancelled);
    }
    Ok(())
}

#[test]
fn limits_fence_growth_and_reentry_even_with_spare_budget() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let mut p = plan(json!([worker(1)]), 20);
    p["expansion"]["max_nodes"] = json!(2);
    let mut g = create(&tmp.path().join("limits"), p)?;
    let root = g.pull("root")?.unwrap();
    assert!(split(&mut g, &root, json!([worker(2), worker(3)])).is_err());
    split(&mut g, &root, json!([count(2)]))?;
    run(&mut g)?;
    let again = g.pull("join")?.unwrap();
    assert!(split(&mut g, &again, json!([worker(3)])).is_err());
    assert!(split(&mut g, &root, json!([worker(3)])).is_err());
    submit(&mut g, &again, "ok")?;
    g.review(1, 2, true)?;
    assert_eq!(g.status()?["complete"], true);

    let mut g = create(
        &tmp.path().join("time"),
        plan(json!([worker(1), worker(2)]), 20),
    )?;
    let active = g.pull("test")?.unwrap();
    g.inner
        .0
        .execute("UPDATE job SET expiry=0 WHERE id=1", [])?;
    assert!(split(&mut g, &active, json!([worker(3)])).is_err());
    let live = g.pull("live")?.unwrap();
    assert_eq!(g.status()?["state"]["unknown"], 1);
    g.inner.0.execute("UPDATE expansion SET deadline=0", [])?;
    let expired = g.status()?;
    assert_eq!(expired["expansion"]["expired"], true);
    assert!(split(&mut g, &live, json!([worker(3)])).is_err());
    assert!(
        g.renew(serde_json::from_value(live["ticket"].clone())?)
            .is_err()
    );
    assert_eq!(g.status()?, expired);
    let mut g = create(&tmp.path().join("closed"), plan(json!([worker(1)]), 20))?;
    g.inner.0.execute("UPDATE expansion SET deadline=0", [])?;
    assert!(g.pull("too late").is_err());
    assert_eq!(g.status()?["budget"]["available"], 20);
    Ok(())
}
