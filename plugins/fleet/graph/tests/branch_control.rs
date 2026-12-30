use super::*;

#[test]
fn rejected_or_torn_controls_leave_no_directives_or_budget_changes() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("graph");
    let mut g = make(
        &path,
        json!([
            {"id":1,"op":"agent","instruction":"one","expected":"ok"},
            {"id":2,"op":"count","instruction":"c"}
        ]),
        0,
    )?;
    let before = g.status()?;
    for (id, epoch, action, text) in [
        (1, 0, "steer", None),
        (1, 0, "steer", Some(" ")),
        (1, 0, "resume", None),
        (1, 0, "pause", Some("!")),
        (1, 0, "wrong", None),
        (1, 1, "pause", None),
        (2, 0, "steer", Some("go")),
        (3, 0, "cancel", None),
    ] {
        assert!(g.control(id, epoch, action, text).is_err());
    }
    for n in [MAX_ANSWER, MAX_ANSWER + 1] {
        assert!(g.control(1, 0, "steer", Some(&"x".repeat(n))).is_err());
    }
    g.inner.0.execute_batch(
        "CREATE TEMP TRIGGER fail BEFORE INSERT ON event
      WHEN NEW.state LIKE 'steer:%' BEGIN SELECT RAISE(IGNORE); END;",
    )?;
    assert!(g.control(1, 0, "steer", Some("private")).is_err());
    assert_eq!(g.status()?, before);
    assert_eq!(g.history(1, 0)?["events"], json!([]));
    let first = g.pull("first")?.unwrap();
    assert_eq!(first["instruction"], "one");
    g.control(1, 1, "pause", None)?;
    assert!(g.control(1, 1, "pause", None).is_err());
    g.control(1, 1, "resume", None)?;
    g.submit(ticket(&first), "ok", true)?;
    assert!(g.control(1, 1, "cancel", None).is_err());
    assert_eq!(g.status()?["spent"], 1);
    g.cancel()?;
    assert!(g.control(1, 1, "pause", None).is_err());
    assert_eq!(g.status()?["paused"], 0);
    Ok(())
}

#[test]
fn global_cancellation_keeps_read_only_advice_but_not_steered_answers() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut g = make(
        &dir.path().join("graph"),
        json!([
            {"id":1,"op":"agent","instruction":"one"},
            {"id":2,"op":"agent","instruction":"two"}
        ]),
        1,
    )?;
    let first = g.pull("one")?.unwrap();
    let second = g.pull("two")?.unwrap();
    g.submit(ticket(&first), "archived", true)?;
    g.submit(ticket(&second), "old", true)?;
    g.control(2, 1, "steer", Some("replace"))?;
    g.cancel()?;
    let page = g.page(0)?;
    assert_eq!(page[0]["answer"], "archived");
    assert!(page[1]["answer"].is_null());
    assert!(g.review(1, 1, true).is_err());
    assert!(g.submit(ticket(&first), "archived", true).is_err());
    Ok(())
}

#[test]
fn delegation_rejects_controls_and_fails_closed_before_dispatch() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("graph");
    let plan = serde_json::from_value(json!({"version":1,"concurrency":1,"budget":1,
        "tasks":[{"id":1,"op":"agent","instruction":"task"}]}))?;
    let mut g = Graph::create(&path, plan, &json!({"delegate":true}))?;
    assert!(g.control(1, 0, "cancel", None).is_err());
    let denied = g
        .pull_with("a", |id, epoch| {
            assert_eq!((id, epoch), (1, 1));
            anyhow::bail!("no root budget")
        })
        .unwrap_err();
    assert_eq!(denied.to_string(), "no root budget");
    assert_eq!(g.status()?["budget"]["reserved"], 1);
    g.interrupt_delegation()?;
    assert_eq!(
        g.status()?["budget"],
        json!({"reserved":0,"available":1,"settled":0,"unconfirmed":0})
    );
    assert!(g.pull("b")?.is_none());
    Ok(())
}

#[test]
fn session_task_projects_only_selected_public_fields_and_never_opens_links() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let fleet = dir.path().join("fleets");
    std::fs::create_dir(&fleet)?;
    let path = fleet.join("graph.sqlite");
    let plan = serde_json::from_value(json!({
    "version":1,"parent":"p","concurrency":2,"budget":2,"context":"private-context",
    "tasks":[
        {"id":1,"op":"agent","instruction":"private-other"},
        {"id":2,"op":"agent","instruction":"visible","input":"private-input","expected":"private-check"}
    ]}))?;
    let mut g = Graph::create(
        &path,
        plan,
        &json!({
            "parent":"p","anchor":"checkpoint","through":3,"session_id":"private-session","delegate":true,
            "routes":[{"model":"private-sibling"},{"model":"model-2","quote_micros":42,"work":"analysis",
                "input_estimate":10,"profile":"private-profile","reason":"private-reason","key":"private-key"}],
            "goal":{"id":"private-id"},"call_hash":"private-hash"
        }),
    )?;
    let _first = g.pull("private-worker")?.unwrap();
    let second = g.pull("private-worker")?.unwrap();
    g.submit(ticket(&second), "visible answer", true)?;
    let inspect = |name, id| Graph::session_task(dir.path(), name, "private-session", id);
    let row = inspect("graph", 2)?;
    assert_eq!(
        row,
        json!({
            "id":2,"instruction":"visible","state":"review","epoch":1,"answer":"visible answer",
            "paused":false,"awaiting_receipt":false,"cancelled":false,
            "parent":"p","anchor":"checkpoint","through":3,
            "route":{"model":"model-2","quote_micros":42,"work":"analysis","input_estimate":10}
        })
    );
    assert!(Graph::session_task(dir.path(), "graph", "wrong", 2).is_err());
    assert!(inspect("graph", 0).is_err());
    assert!(inspect("graph", 3).is_err());
    assert!(inspect("../graph", 2).is_err());
    assert!(inspect("missing", 2).is_err());
    assert!(!fleet.join("missing.sqlite").exists());
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&path, fleet.join("link.sqlite"))?;
        assert!(inspect("link", 2).is_err());
        assert!(Graph::summary(dir.path(), "link").is_err());
    }
    Ok(())
}

#[test]
fn session_summary_requires_scope_and_reopen_preserves_prior_attempts() -> Result<()> {
    let dir = tempfile::tempdir()?;
    std::fs::create_dir(dir.path().join("fleets"))?;
    let path = dir.path().join("fleets/graph.sqlite");
    let plan = serde_json::from_value(json!({"version":1,"parent":"p","concurrency":1,"budget":2,
        "tasks":[{"id":1,"op":"agent","instruction":"private"}]}))?;
    let mut g = Graph::create(&path, plan, &json!({"parent":"p","session_id":"scope"}))?;
    let first = g.pull("a")?.unwrap();
    drop(g);
    let stale = dir.path().join("fleets/obsolete.sqlite");
    std::fs::copy(&path, &stale)?;
    Connection::open(&stale)?.execute_batch(
        "DROP TABLE control; DROP TRIGGER advance_head;
        DROP INDEX agents; DROP TRIGGER stop_controls; DROP INDEX resource_queue; DROP INDEX interventions;
        ALTER TABLE job DROP COLUMN paused; ALTER TABLE job DROP COLUMN superseded",
    )?;
    let before = std::fs::read(&stale)?;
    assert!(Graph::session_summary(dir.path(), "obsolete", "scope").is_err());
    assert!(Graph::open(&stale).is_err());
    assert_eq!(std::fs::read(&stale)?, before);
    assert!(Graph::session_summary(dir.path(), "graph", "scope")?.contains("1 running"));
    let mut g = Graph::open(&path)?;
    g.control(1, 1, "pause", None)?;
    g.control(1, 1, "steer", Some("private update"))?;
    let node = Graph::session_task(dir.path(), "graph", "scope", 1)?;
    assert_eq!(node["paused"], true);
    assert_eq!(node["awaiting_receipt"], true);
    assert!(node["route"].is_null());
    let summary = Graph::session_summary(dir.path(), "graph", "scope")?;
    assert!(summary.contains("1 paused") && summary.contains("1 awaiting replacement receipt"));
    assert!(!summary.contains("private"));
    assert!(Graph::session_summary(dir.path(), "graph", "other").is_err());
    assert!(Graph::session_summary(dir.path(), "graph", "").is_err());
    g.submit(ticket(&first), "old", true)?;
    g.control(1, 1, "resume", None)?;
    let new = g.pull("new")?.unwrap();
    assert_eq!(new["instruction"], "private\nprivate update");
    assert_eq!(g.status()?["spent"], 2);
    Ok(())
}

#[test]
fn pause_survives_restart_and_gates_paid_receipts_and_unlocked_work() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("graph");
    let mut g = make(
        &path,
        json!([
            {"id":1,"op":"agent","instruction":"one","expected":"ok","resource":7,"priority":5},
            {"id":2,"op":"agent","instruction":"two","expected":"ok","resource":7},
            {"id":3,"op":"agent","instruction":"both","depends_on":[1,2]},
            {"id":4,"op":"agent","instruction":"independent","expected":"ok","depends_on":[2]}
        ]),
        1,
    )?;
    assert_eq!(g.control(1, 0, "pause", None)?["paused"], true);
    g.control(3, 0, "pause", None)?;
    let independent = g.pull("second")?.unwrap();
    assert_eq!(ticket(&independent).id, 2);
    g.submit(ticket(&independent), "ok", true)?;
    g.control(1, 0, "resume", None)?;
    let paid = g.pull("first")?.unwrap();
    g.control(1, 1, "pause", None)?;
    drop(g);
    let mut g = Graph::open(&path)?;
    assert_eq!(g.status()?["paused"], 2);
    let other = g.pull("fourth")?.unwrap();
    assert_eq!(ticket(&other).id, 4);
    g.submit(ticket(&other), "ok", true)?;
    g.submit(ticket(&paid), "ok", true)?;
    g.submit(ticket(&paid), "ok", true)?;
    assert!(g.submit(ticket(&paid), "conflict", true).is_err());
    assert_eq!(g.page(0)?[0]["state"], "review");
    assert_eq!(g.page(0)?[0]["paused"], true);
    assert!(g.page(0)?[0]["answer"].is_null());
    assert!(g.branch(1, 1).is_err());
    assert!(g.review(1, 1, true).is_err());
    assert!(g.review(1, 1, false).is_err());
    assert_eq!(g.status()?["budget"]["settled"], 3);
    assert_eq!(g.page(2)?[0]["state"], "waiting");
    g.control(1, 1, "resume", None)?;
    g.review(1, 1, true)?;
    assert_eq!(g.page(2)?[0]["state"], "ready");
    assert!(g.pull("still-paused")?.is_none());
    g.control(3, 0, "resume", None)?;
    let merge = g.pull("third")?.unwrap();
    assert_eq!(merge["dependencies"], json!([[1, "ok"], [2, "ok"]]));
    g.submit(ticket(&merge), "combined", true)?;
    g.review(3, 1, true)?;
    assert_eq!(g.status()?["complete"], true);
    Ok(())
}

#[test]
fn steering_keeps_the_paid_fence_until_receipt_and_reserves_exactly_one_replacement() -> Result<()>
{
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("graph");
    let mut g = make(
        &path,
        json!([
            {"id":1,"op":"agent","instruction":"one","resource":8,"expected":"pass"},
            {"id":2,"op":"agent","instruction":"two"},
            {"id":3,"op":"agent","instruction":"three","depends_on":[1]},
            {"id":4,"op":"agent","instruction":"four","resource":8}
        ]),
        1,
    )?;
    let original = g.pull("old")?.unwrap();
    g.control(1, 1, "steer", Some("change"))?;
    g.control(1, 1, "steer", Some("and verify"))?;
    let other = g.pull("other")?.unwrap();
    g.submit(ticket(&other), "separate", true)?;
    assert!(g.review(2, 1, false).is_err());
    assert!(g.control(2, 1, "steer", Some("steal")).is_err());
    g.review(2, 1, true)?;
    assert!(
        g.claim("expired", now() + TTL + 1, Queue::Agent, 1)?
            .is_empty()
    );
    drop(g);
    let mut g = Graph::open(&path)?;
    assert!(g.pull("not-replayed")?.is_none());
    assert_eq!(g.status()?["awaiting_receipt"], 1);
    assert_eq!(g.page(0)?[0]["awaiting_receipt"], true);
    assert_eq!(
        g.status()?["budget"],
        json!({"available":3,"reserved":0,"settled":1,"unconfirmed":1})
    );
    g.control(1, 1, "pause", None)?;
    let mut stale = ticket(&original);
    stale.fence.push('x');
    assert!(g.submit(stale, "pass", true).is_err());
    g.submit(ticket(&original), "pass", true)?;
    assert!(g.submit(ticket(&original), "pass", true).is_err());
    assert_eq!(g.status()?["awaiting_receipt"], 0);
    assert_eq!(g.page(2)?[0]["state"], "waiting");
    assert!(g.page(0)?[0]["answer"].is_null());
    let shared = g.pull("other")?.unwrap();
    assert_eq!(ticket(&shared).id, 4);
    g.submit(ticket(&shared), "ok", true)?;
    g.review(4, 1, true)?;
    g.control(1, 1, "resume", None)?;
    let revised = g.pull("new")?.unwrap();
    assert_eq!(ticket(&revised).epoch, 2);
    assert_eq!(revised["instruction"], "one\nchange\nand verify");
    assert!(revised["previous_answer"].is_null());
    assert!(g.control(1, 1, "cancel", None).is_err());
    assert!(g.control(1, 2, "steer", Some("again")).is_err());
    g.submit(ticket(&revised), "pass", true)?;
    assert!(g.submit(ticket(&original), "pass", true).is_err());
    let child = g.pull("last")?.unwrap();
    assert_eq!(child["dependencies"], json!([[1, "pass"]]));
    g.submit(ticket(&child), "ok", true)?;
    g.review(3, 1, true)?;
    assert_eq!(g.status()?["complete"], true);
    assert_eq!(g.status()?["spent"], 5);
    assert!(!g.history(1, 0)?.to_string().contains("change"));
    Ok(())
}

#[test]
fn controls_fence_undispatched_leases_and_superseded_reviews() -> Result<()> {
    let dir = tempfile::tempdir()?;
    for action in ["pause", "steer", "cancel"] {
        let path = dir.path().join(action);
        let mut g = make(
            &path,
            json!([{"id":1,"op":"agent","instruction":"task"}]),
            1,
        )?;
        let mut parent = Graph::open(&path)?;
        assert!(
            g.pull_with("a", |id, epoch| {
                assert_eq!((id, epoch), (1, 1));
                parent.control(id, epoch, action, (action == "steer").then_some("edit"))?;
                Ok(())
            })
            .is_err()
        );
        assert_eq!(
            g.status()?["budget"],
            json!({"available":2,"reserved":0,"settled":0,"unconfirmed":0})
        );
        if action == "cancel" {
            assert!(g.pull("b")?.is_none());
            continue;
        }
        if action == "pause" {
            g.control(1, 1, "resume", None)?;
        }
        let old = g.pull("b")?.unwrap();
        assert_eq!(ticket(&old).epoch, 2);
        g.submit(ticket(&old), "outdated", true)?;
        g.control(1, 2, "steer", Some("final"))?;
        assert!(g.review(1, 2, true).is_err());
        assert!(g.branch(1, 2).is_err());
        assert!(g.page(0)?[0]["answer"].is_null());
        let new = g.pull("c")?.unwrap();
        assert!(new["previous_answer"].is_null());
        assert_eq!(
            new["instruction"],
            if action == "steer" {
                "task\nedit\nfinal"
            } else {
                "task\nfinal"
            }
        );
        g.submit(ticket(&new), "current", true)?;
        g.review(1, 3, true)?;
        assert_eq!(g.status()?["spent"], 2);
    }
    Ok(())
}

#[test]
fn cancel_diamond_does_not_block_independent_parent_or_unlock_successors() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("graph");
    let mut g = make(
        &path,
        json!([
            {"id":1,"op":"agent","instruction":"one","expected":"ok"},
            {"id":2,"op":"agent","instruction":"two","expected":"ok"},
            {"id":3,"op":"agent","instruction":"left","depends_on":[1,2]},
            {"id":4,"op":"agent","instruction":"right","depends_on":[1]},
            {"id":5,"op":"agent","instruction":"join","depends_on":[3,4]},
            {"id":6,"op":"agent","instruction":"independent","depends_on":[2]}
        ]),
        1,
    )?;
    let paid = g.pull("first")?.unwrap();
    let independent = g.pull("second")?.unwrap();
    g.control(1, 1, "steer", Some("stop later"))?;
    g.control(4, 0, "pause", None)?;
    g.control(5, 0, "cancel", None)?;
    let before = g.status()?;
    g.inner.0.execute_batch(
        "CREATE TEMP TRIGGER fail BEFORE UPDATE OF state ON job
        WHEN NEW.id=4 AND NEW.state='cancelled' BEGIN SELECT RAISE(IGNORE); END",
    )?;
    assert!(g.control(1, 1, "cancel", None).is_err());
    assert_eq!(g.status()?, before);
    drop(g);
    let mut g = Graph::open(&path)?;
    assert_eq!(g.control(1, 1, "cancel", None)?["state"], "unknown");
    assert_eq!(g.page(0)?[0]["cancelled"], true);
    assert!(g.control(1, 1, "steer", Some("restart")).is_err());
    assert!(g.renew(ticket(&paid)).is_err());
    assert!(g.submit(ticket(&paid), "ok", true).is_err());
    g.submit(ticket(&independent), "ok", true)?;
    let other = g.pull("other")?.unwrap();
    assert_eq!(ticket(&other).id, 6);
    g.submit(ticket(&other), "ok", true)?;
    g.review(6, 1, true)?;
    assert!(g.pull("none")?.is_none());
    let status = g.status()?;
    assert_eq!(status["state"], json!({"done":2,"cancelled":3,"unknown":1}));
    assert_eq!(status["awaiting_receipt"], 0);
    assert_eq!(status["paused"], 0);
    assert_eq!(status["budget"]["unconfirmed"], 1);
    assert_eq!(status["complete"], false);
    Ok(())
}
