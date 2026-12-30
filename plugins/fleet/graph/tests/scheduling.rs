use super::*;
use std::sync::mpsc;

struct Guard(mpsc::Sender<()>);
impl Drop for Guard {
    fn drop(&mut self) {
        let _ = self.0.send(());
    }
}

#[test]
fn failed_stream_dispatch_does_not_strand_a_lease_or_charge() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("graph");
    let mut graph = make(
        &path,
        json!([{"id":1,"op":"agent","instruction":"check","expected":"ok"}]),
        0,
    )?;
    let observer = Graph::open(&path)?;
    for (pragma, expected) in [("page_size", 2048), ("synchronous", 2)] {
        let value: i64 = observer
            .inner
            .0
            .pragma_query_value(None, pragma, |r| r.get(0))?;
        assert_eq!(value, expected, "{pragma}");
    }
    let initial = observer.status()?;
    graph.inner.0.execute_batch(
        "CREATE TEMP TRIGGER skip_send BEFORE INSERT ON event WHEN NEW.state='sent'
         BEGIN SELECT RAISE(IGNORE); END;",
    )?;
    assert!(graph.pull_wait("a", Duration::ZERO, || Ok(())).is_err());
    assert_eq!(observer.status()?, initial);
    assert_eq!(observer.history(1, 0)?["events"], json!([]));
    graph.inner.0.execute_batch("DROP TRIGGER skip_send")?;
    let work = graph.pull_wait("b", Duration::ZERO, || Ok(()))?.unwrap();
    assert_eq!(work["ticket"]["epoch"], 1);
    let events = observer.history(1, 0)?["events"].clone();
    assert_eq!(events[0]["state"], "leased");
    assert_eq!(events[1]["state"], "sent");
    assert_eq!(events.as_array().unwrap().len(), 2);
    assert_eq!(
        observer.status()?["budget"],
        json!({"available":0,"reserved":0,"unconfirmed":1,"settled":0})
    );
    drop(graph);
    let mut restart = Graph::open_stream(&path)?;
    assert_eq!(
        restart
            .inner
            .0
            .pragma_query_value(None, "synchronous", |r| r.get::<_, i64>(0))?,
        2
    );
    assert!(restart.pull_wait("c", Duration::ZERO, || Ok(()))?.is_none());
    restart.submit(ticket(&work), "ok", true)?;
    assert_eq!(observer.status()?["complete"], true);
    Ok(())
}

fn grant<'a>(root: &'a Path, graph: &Graph) -> Result<coordinator::Access<'a>> {
    std::fs::write(
        root.join("fleet.json"),
        json!({
            "global":{"collaboration":true,"requests":4,"concurrency":4},
            "models":{},"min_quality":0,"min_reliability":0,"context_tokens":8192
        })
        .to_string(),
    )?;
    Ok(coordinator::Access {
        root,
        config: root,
        store: root,
        from: &Value::Null,
        limits: graph.limits()?,
    })
}

#[test]
fn failed_handoff_preserves_the_receipt_and_revocation_does_not_dispatch() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let path = root.join("graph");
    let mut graph = make(
        &path,
        json!([
            {"id":1,"op":"agent","instruction":"first","expected":"ok"},
            {"id":2,"op":"agent","instruction":"second","expected":"ok","depends_on":[1]},
            {"id":3,"op":"agent","instruction":"third","expected":"ok","depends_on":[2]},
            {"id":4,"op":"agent","instruction":"last","depends_on":[3]}
        ]),
        0,
    )?;
    let access = grant(root, &graph)?;
    let observer = Graph::open(&path)?;
    let first = graph.pull_stream("a", Duration::ZERO, &access)?.unwrap();
    let before = observer.status()?;
    let mut forged = ticket(&first);
    forged.fence.push('x');
    assert!(graph.answer_stream(forged, "ok", &access).is_err());
    assert_eq!(observer.status()?, before);
    graph.inner.0.execute_batch(
        "CREATE TEMP TRIGGER fail_second BEFORE UPDATE OF spent ON run
         BEGIN SELECT RAISE(IGNORE); END;",
    )?;
    let err = graph
        .answer_stream(ticket(&first), "ok", &access)
        .unwrap_err();
    assert_eq!(err.to_string(), "charge not recorded");
    assert_eq!(observer.page(0)?[0]["answer"], "ok");
    assert_eq!(
        observer.history(2, 0)?["events"].as_array().unwrap().len(),
        1
    );
    assert_eq!(observer.page(1)?[0]["state"], "ready");
    assert_eq!(observer.page(1)?[0]["epoch"], 0);
    assert_eq!(
        observer.status()?["budget"],
        json!({"available":3,"reserved":0,"unconfirmed":0,"settled":1})
    );
    graph.inner.0.execute_batch("DROP TRIGGER fail_second")?;
    let second = graph.pull_stream("a", Duration::ZERO, &access)?.unwrap();
    assert_eq!(second["dependencies"], json!([[1, "ok"]]));
    let third = graph
        .answer_stream(ticket(&second), "ok", &access)?
        .unwrap();
    assert_eq!(third["dependencies"], json!([[2, "ok"]]));
    assert!(graph.answer_stream(ticket(&second), "ok", &access).is_err());
    assert_eq!(observer.status()?["budget"]["unconfirmed"], 1);
    std::fs::remove_file(root.join("fleet.json"))?;
    assert!(graph.answer_stream(ticket(&third), "ok", &access).is_err());
    assert_eq!(
        observer.status()?["state"],
        json!({"done":2,"review":1,"waiting":1})
    );
    assert_eq!(observer.status()?["spent"], 3);
    assert_eq!(observer.page(2)?[0]["answer"], "ok");
    assert_eq!(observer.history(4, 0)?["events"], json!([]));
    Ok(())
}

#[test]
fn revocation_during_writer_wait_prevents_unlock_and_dispatch() -> Result<()> {
    thread_local! {
        static ON_WAIT: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };
    }
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let path = root.join("graph");
    let mut graph = make(
        &path,
        json!([
            {"id":1,"op":"agent","instruction":"first","expected":"ok"},
            {"id":2,"op":"agent","instruction":"second","depends_on":[1]}
        ]),
        0,
    )?;
    let block = || -> Result<()> {
        let config = root.join("fleet.json");
        let blocker = Connection::open(&path)?;
        blocker.execute_batch("BEGIN IMMEDIATE")?;
        ON_WAIT.set(Some(Box::new(move || {
            std::fs::remove_file(config).unwrap();
            drop(blocker);
        })));
        Ok(())
    };
    graph.inner.0.busy_handler(Some(|_| {
        ON_WAIT.take().is_some_and(|release| {
            release();
            true
        })
    }))?;
    let access = grant(root, &graph)?;
    let before = graph.status()?;
    block()?;
    assert!(graph.pull_stream("a", Duration::ZERO, &access).is_err());
    assert_eq!(graph.status()?, before);
    let access = grant(root, &graph)?;
    block()?;
    assert!(graph.wave("a", 4, &access).is_err());
    assert_eq!(graph.status()?, before);
    assert_eq!(graph.history(1, 0)?["events"], json!([]));
    let access = grant(root, &graph)?;
    let first = graph.pull_stream("a", Duration::ZERO, &access)?.unwrap();
    block()?;
    let err = graph
        .answer_stream(ticket(&first), "ok", &access)
        .unwrap_err();
    assert!(err.to_string().contains("collaboration disabled"));
    let observer = Graph::open(&path)?;
    assert_eq!(observer.status()?["state"], json!({"review":1,"waiting":1}));
    assert_eq!(observer.status()?["spent"], 1);
    assert_eq!(observer.page(0)?[0]["answer"], "ok");
    assert_eq!(observer.history(2, 0)?["events"], json!([]));
    Ok(())
}

#[test]
fn shared_evidence_is_scoped_and_invalid_receipts_never_partially_unlock() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("graph");
    let tasks = json!([
        {"id":1,"op":"agent","instruction":"source","expected":"ok"},
        {"id":2,"op":"agent","instruction":"left","depends_on":[1],"expected":"ok"},
        {"id":3,"op":"agent","instruction":"right","depends_on":[1],"expected":"ok"},
        {"id":4,"op":"agent","instruction":"reduce","depends_on":[2,3],"expected":"ok"}
    ]);
    let mut g = make(&path, tasks, 0)?;
    let access = grant(dir.path(), &g)?;
    for width in [0, MAX_WAVE + 1] {
        assert!(g.wave("bench", width, &access).is_err());
    }
    let other = coordinator::Access {
        from: &json!({"different":true}),
        ..access
    };
    assert!(g.wave("bench", 4, &other).is_err());
    assert_eq!(g.status()?["spent"], 0);
    let first = g.wave("bench", 4, &access)?.unwrap();
    assert_eq!(first.frame()["jobs"].as_array().unwrap().len(), 1);
    assert_eq!(first.frame()["evidence"], json!({}));
    let source = ticket(&first.frame()["jobs"][0]);
    first.settle(vec![(source, "ok".into())])?;
    let fork = g.wave("bench", 4, &access)?.unwrap();
    assert_eq!(fork.frame()["context"], "Shared note");
    assert_eq!(fork.frame()["evidence"], json!({"1":"ok"}));
    let jobs = fork.frame()["jobs"].clone();
    for job in jobs.as_array().unwrap() {
        assert_eq!(job["dependencies"], json!([1]));
        assert!(job.get("context").is_none());
    }
    let receipt = || {
        vec![
            (ticket(&jobs[0]), "ok".to_owned()),
            (ticket(&jobs[1]), "ok".to_owned()),
        ]
    };
    let mut bad = receipt();
    bad[1].0.epoch += 1;
    assert!(fork.settle(bad).is_err());
    drop(g);
    let mut g = Graph::open(&path)?;
    assert_eq!(g.status()?["state"], json!({"done":1,"sent":2,"waiting":1}));
    assert!(g.wave("new", 4, &access)?.is_none());
    for (ticket, answer) in receipt().into_iter().chain(receipt()) {
        g.submit(ticket, &answer, true)?;
    }
    let last = g.wave("new", 4, &access)?.unwrap();
    assert_eq!(last.frame()["evidence"], json!({"2":"ok","3":"ok"}));
    assert_eq!(last.frame()["jobs"][0]["dependencies"], json!([2, 3]));
    std::fs::remove_file(dir.path().join("fleet.json"))?;
    let answer = ticket(&last.frame()["jobs"][0]);
    assert!(last.settle(vec![(answer, "ok".into())]).is_err());
    assert_eq!(g.status()?["state"], json!({"done":3,"review":1}));
    assert_eq!(g.status()?["spent"], 4);
    Ok(())
}

#[test]
fn wave_steering_invalidates_only_the_paid_attempt_not_its_peer() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("graph");
    let mut g = make(
        &path,
        json!([
            {"id":1,"op":"agent","instruction":"first","expected":"ok"},
            {"id":2,"op":"agent","instruction":"peer","expected":"peer"},
            {"id":3,"op":"agent","instruction":"merge","depends_on":[1,2],"expected":"ok"}
        ]),
        1,
    )?;
    let access = grant(dir.path(), &g)?;
    let mut controller = Graph::open(&path)?;
    let mut wrong = grant(dir.path(), &g)?;
    wrong.limits.1 -= 1;
    assert!(g.wave("w", 2, &wrong).is_err());
    let wave = g.wave("w", 2, &access)?.unwrap();
    let jobs = wave.frame()["jobs"].clone();
    controller.control(1, 1, "steer", Some("new direction"))?;
    wave.settle(vec![
        (ticket(&jobs[0]), "ok".into()),
        (ticket(&jobs[1]), "peer".into()),
    ])?;
    assert_eq!(
        g.status()?["state"],
        json!({"ready":1,"done":1,"waiting":1})
    );
    assert!(g.page(0)?[0]["answer"].is_null());
    let next = g.wave("w", 2, &access)?.unwrap();
    let task = &next.frame()["jobs"][0];
    assert_eq!(task["ticket"]["epoch"], 2);
    assert!(
        task["instruction"]
            .as_str()
            .unwrap()
            .ends_with("new direction")
    );
    let new_ticket = ticket(task);
    assert!(controller.submit(ticket(&jobs[0]), "ok", true).is_err());
    next.settle(vec![(new_ticket, "ok".into())])?;
    let merge = g.wave("w", 2, &access)?.unwrap();
    assert_eq!(merge.frame()["evidence"], json!({"1":"ok","2":"peer"}));
    let final_ticket = ticket(&merge.frame()["jobs"][0]);
    assert!(merge.settle(vec![]).is_err());
    assert_eq!(g.status()?["budget"]["unconfirmed"], 1);
    g.submit(final_ticket, "ok", true)?;
    assert_eq!(g.status()?["complete"], true);
    assert_eq!(g.status()?["spent"], 4);
    Ok(())
}

#[test]
fn full_disk_cannot_publish_half_a_wave_or_acknowledge_partial_results() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("graph");
    let mut graph = make(
        &path,
        json!([
            {"id":1,"op":"agent","instruction":"one","expected":"ok"},
            {"id":2,"op":"agent","instruction":"two","expected":"ok"}
        ]),
        0,
    )?;
    let access = grant(dir.path(), &graph)?;
    let full = |g: &Graph, state: &str| -> Result<()> {
        let db = &g.inner.0;
        db.execute_batch("CREATE TABLE IF NOT EXISTS pressure(blob BLOB)")?;
        let count: i64 = db.pragma_query_value(None, "page_count", |r| r.get(0))?;
        db.pragma_update(None, "max_page_count", count)?;
        db.execute_batch(&format!("CREATE TEMP TRIGGER fill BEFORE UPDATE OF state ON job
            WHEN NEW.id=2 AND NEW.state='{state}' BEGIN INSERT INTO pressure VALUES(zeroblob(1048576)); END;"))?;
        Ok(())
    };
    let check = |error: anyhow::Error| {
        assert!(
            error.chain().any(|e| e
                .downcast_ref::<rusqlite::Error>()
                .and_then(rusqlite::Error::sqlite_error_code)
                == Some(rusqlite::ErrorCode::DiskFull)),
            "{error:#}"
        )
    };
    let initial = graph.status()?;
    full(&graph, "sent")?;
    check(graph.wave("w", 2, &access).err().unwrap());
    drop(graph);
    let mut graph = Graph::open(&path)?;
    assert_eq!(graph.status()?, initial);
    full(&graph, "done")?;
    let observer = Graph::open(&path)?;
    let wave = graph.wave("w", 2, &access)?.unwrap();
    let jobs = wave.frame()["jobs"].clone();
    let replies = || -> Vec<_> {
        jobs.as_array()
            .unwrap()
            .iter()
            .map(|j| (ticket(j), "ok".into()))
            .collect()
    };
    let sent = observer.status()?;
    check(wave.settle(replies()).unwrap_err());
    drop(graph);
    let mut graph = Graph::open(&path)?;
    assert_eq!(graph.status()?, sent);
    assert!(graph.wave("w", 2, &access)?.is_none());
    for (ticket, answer) in replies() {
        graph.submit(ticket, &answer, true)?;
    }
    assert_eq!(
        graph.status()?["budget"],
        json!({"available":0,"reserved":0,"settled":2,"unconfirmed":0})
    );
    Ok(())
}

#[test]
fn writer_contention_is_measured_separately_and_cannot_create_a_lease() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("graph");
    let mut g = make(
        &path,
        json!([{"id":1,"op":"agent","instruction":"task"}]),
        0,
    )?;
    g.inner.0.busy_timeout(Duration::from_millis(20))?;
    let other = Graph::open(&path)?;
    let held = other.inner.write()?;
    assert!(g.pull_wait("w", Duration::ZERO, || Ok(())).is_err());
    let m = g.metrics();
    assert!(m["lock_wait_us"].as_u64().unwrap() > 1000);
    assert_eq!(m["queue_wait_us"], 0);
    assert_eq!(m["busy_us"], 0);
    assert_eq!(g.status()?["state"], json!({"ready":1}));
    assert_eq!(g.status()?["spent"], 0);
    held.commit()?;
    assert!(g.pull_wait("w", Duration::ZERO, || Ok(()))?.is_some());
    Ok(())
}

#[test]
fn each_local_claim_shares_the_live_cap_without_reclaiming_active_work() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let tasks = (1..=128)
        .map(|id| json!({"id":id,"op":"count","instruction":"a","input":"a"}))
        .collect::<Vec<_>>();
    let plan =
        serde_json::from_value(json!({"version":1,"budget":128,"concurrency":128,"tasks":tasks}))?;
    let mut g = Graph::create(&dir.path().join("graph"), plan, &Value::Null)?;
    let queue = Queue::Local { workers: 4 };
    let claim = |g: &mut Graph, id, at, slots| {
        g.inner
            .claim_queue(&format!("w{id}"), at, 10, 32, || slots, queue)
    };
    assert_eq!(claim(&mut g, 0, 0, 4)?.len(), 32);
    assert!(claim(&mut g, 1, 1, 1)?.is_empty());
    assert_eq!(g.status()?["budget"]["reserved"], 32);
    for (at, slots, count) in [(10, 1, 8), (20, 2, 16), (30, 4, 32)] {
        let mut ids = HashSet::new();
        for id in 0..4 {
            let batch = claim(&mut g, id, at, slots)?;
            assert_eq!(batch.len(), count);
            assert!(batch.iter().all(|lease| ids.insert(lease.id)));
        }
        assert!(claim(&mut g, 4, at, slots)?.is_empty());
        assert_eq!(
            g.status()?["budget"],
            json!({"available":128-ids.len(),"reserved":ids.len(),"settled":0,"unconfirmed":0})
        );
    }
    let snapshot = g.status()?;
    for workers in [0, 129] {
        assert!(
            g.drain_shared("invalid", 32, workers, || Ok(()), |_, _| unreachable!())
                .is_err()
        );
    }
    assert_eq!(g.status()?, snapshot);
    Ok(())
}

#[test]
fn idle_local_worker_rejoins_a_dependency_wave_without_holding_authorization() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("graph");
    let mut producer = make(
        &path,
        json!([
            {"id":1,"op":"count","instruction":"x","input":"xx"},
            {"id":2,"op":"sum","depends_on":[1]}
        ]),
        0,
    )?;
    let mut g = Graph::open(&path)?;
    let (ready, start) = mpsc::channel();
    let (send, recv) = mpsc::channel();
    let peer = std::thread::spawn(move || {
        let calls = std::cell::Cell::new(0);
        producer.drain(
            "first",
            1,
            || {
                calls.set(calls.get() + 1);
                ensure!(calls.get() <= 3, "end after first batch");
                Ok(())
            },
            |tasks, _| {
                ready.send(())?;
                recv.recv_timeout(Duration::from_secs(2))?;
                tasks.iter().map(LocalTask::compute).collect()
            },
        )
    });
    start.recv_timeout(Duration::from_secs(2))?;
    let completed = g.drain(
        "second",
        1,
        || Ok(Guard(send.clone())),
        |tasks, _| {
            assert!(matches!(tasks, [LocalTask::Sum { .. }]));
            std::thread::sleep(Duration::from_millis(2));
            tasks.iter().map(LocalTask::compute).collect()
        },
    )?;
    assert_eq!(
        peer.join().unwrap().unwrap_err().to_string(),
        "end after first batch"
    );
    assert_eq!(completed, 1);
    assert_eq!(g.metrics()["wakeups"], 1);
    assert!(g.metrics()["busy_us"].as_u64().unwrap() > 0);
    assert_eq!(g.status()?["complete"], true);
    assert_eq!(g.status()?["spent"], 2);
    Ok(())
}

#[test]
fn queue_distinguishes_occupied_human_and_terminal_states_without_replaying() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("graph");
    let mut g = make(&path, json!([{"id":1,"op":"agent","instruction":"go"}]), 0)?;
    let mut other = Graph::open(&path)?;
    assert_eq!(other.availability()?, "ready");
    g.control(1, 0, "pause", None)?;
    assert_eq!(other.availability()?, "human");
    g.control(1, 0, "resume", None)?;
    let first = g.pull_wait("a", Duration::ZERO, || Ok(()))?.unwrap();
    let mut forged = ticket(&first);
    forged.fence.push('x');
    assert!(g.submit(forged, "forged", true).is_err());
    assert!(g.pull_wait("a", Duration::ZERO, || Ok(())).is_err());
    assert_eq!(other.availability()?, "temporary");
    let start = Instant::now();
    assert!(
        other
            .pull_wait("b", Duration::from_millis(100), || Ok(()))?
            .is_none()
    );
    assert!(start.elapsed() < Duration::from_secs(2));
    assert!(other.metrics()["queue_wait_us"].as_u64().unwrap() > 0);
    assert_eq!(other.metrics()["wakeups"], 0);
    assert_eq!(other.status()?["spent"], 1);
    other.claim("expired", now() + TTL + 1, Queue::Agent, 1)?;
    assert_eq!(other.availability()?, "human");
    g.submit(ticket(&first), "late", true)?;
    assert_eq!(other.availability()?, "human");
    let busy = g.metrics()["busy_ratio"].as_f64().unwrap();
    assert!(busy > 0.0 && busy <= 1.0);
    assert!(g.metrics()["busy_us"].as_u64().unwrap() > 0);
    g.review(1, 1, true)?;
    assert_eq!(other.availability()?, "finished");
    assert!(other.pull_wait("b", Duration::MAX, || Ok(()))?.is_none());
    Ok(())
}

#[test]
fn a_wakeup_drops_the_old_permission_and_rechecks_before_dispatch() -> Result<()> {
    let dir = tempfile::tempdir()?;
    for deny in [false, true] {
        let path = dir.path().join(deny.to_string());
        let mut producer = make(
            &path,
            json!([
                {"id":1,"op":"agent","instruction":"source","expected":"ok"},
                {"id":2,"op":"agent","instruction":"next","depends_on":[1]}
            ]),
            0,
        )?;
        let first = producer.pull("first")?.unwrap();
        let mut g = Graph::open(&path)?;
        let (send, recv) = mpsc::channel();
        let peer = std::thread::spawn(move || -> Result<()> {
            recv.recv_timeout(Duration::from_secs(2))?;
            producer.submit(ticket(&first), "ok", true)
        });
        let mut calls = 0;
        let attempt = g.pull_wait("restarted", Duration::from_secs(2), || {
            calls += 1;
            ensure!(!deny || calls == 1, "revoked while waiting");
            Ok(Guard(send.clone()))
        });
        peer.join().unwrap()?;
        assert_eq!(calls, 2);
        assert_eq!(g.metrics()["wakeups"], 1);
        if deny {
            assert_eq!(attempt.unwrap_err().to_string(), "revoked while waiting");
            assert_eq!(g.status()?["spent"], 1);
            assert_eq!(g.availability()?, "ready");
        } else {
            let next = attempt?.unwrap();
            assert_eq!(next["dependencies"], json!([[1, "ok"]]));
            g.submit(ticket(&next), "new", true)?;
            g.submit(ticket(&next), "new", true)?;
            assert_eq!(g.status()?["spent"], 2);
            assert_eq!(g.availability()?, "human");
        }
        g.cancel()?;
        assert_eq!(g.availability()?, "finished");
    }
    Ok(())
}

#[test]
fn duplicate_arrival_does_not_finish_the_next_ticket_and_expired_local_work_wakes() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut g = make(
        &dir.path().join("stream"),
        json!([
            {"id":1,"op":"agent","instruction":"first"},
            {"id":2,"op":"agent","instruction":"second"}
        ]),
        0,
    )?;
    let first = g.pull_wait("a", Duration::ZERO, || Ok(()))?.unwrap();
    g.submit(ticket(&first), "one", true)?;
    let second = g.pull_wait("a", Duration::ZERO, || Ok(()))?.unwrap();
    g.submit(ticket(&first), "one", true)?;
    assert!(g.pull_wait("a", Duration::ZERO, || Ok(())).is_err());
    g.submit(ticket(&second), "two", true)?;
    assert_eq!(g.metrics()["wakeups"], 0);
    let mut local = make(
        &dir.path().join("local"),
        json!([
            {"id":1,"op":"count","instruction":"x","input":"xx"}
        ]),
        0,
    )?;
    let then = now() - TTL - 1;
    let batch = local.claim("lost", then, Queue::Local { workers: 1 }, 1)?;
    local.inner.dispatch(&batch, then)?;
    assert!(local.wait(true, Instant::now(), Duration::from_secs(1))?);
    assert_eq!(local.metrics()["wakeups"], 1);
    assert_eq!(local.status()?["spent"], 1);
    Ok(())
}
