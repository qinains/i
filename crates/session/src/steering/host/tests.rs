use super::*;
use crate::steering::*;
use i_protocol::harness::{Action, Boundary};
use std::fs;

#[test]
fn untrusted_frames_and_local_binding_drift_are_rejected() -> Result<()> {
    let mut f = Fixture::new()?;
    let grant = f.config.clone();
    for (field, val) in [
        ("actor", json!("")),
        ("origin_id", json!("x/y")),
        ("inbox", json!("s1.json")),
        ("session_id", json!("s2")),
        ("inbox", json!(f.path.with_extension("other"))),
    ] {
        f.config = grant.clone();
        f.config[field] = val;
        f.save()?;
        assert!(Connection::open(&f.grant).is_err());
    }
    assert!(Connection::open(Path::new("grant.json")).is_err());
    f.config = grant.clone();
    f.config["expires_at"] = json!(0);
    f.save()?;
    assert_eq!(
        f.wire(format!("{}\n", hello()).as_bytes())?[0]["code"],
        "revoked"
    );
    f.config = grant.clone();
    f.config["capabilities"] = json!(["state.read"]);
    f.save()?;
    assert_eq!(
        f.wire(format!("{}\n{}\n", hello(), hello()).as_bytes())?[1]["code"],
        "unsupported_version"
    );
    f.config = grant;
    f.save()?;
    let live_conn = Connection::open(&f.grant)?;
    let cmd = f.command("work.cancel", "cancel", json!({}));
    let before = fs::read(&f.path)?;
    fs::remove_file(&f.grant)?;
    let revoked = live_conn.mutate(
        "cancel",
        "work.cancel",
        cmd["scope"].clone(),
        json!({}),
        Job::inspect,
    )?;
    assert_eq!(revoked["code"], "revoked");
    assert_eq!(fs::read(&f.path)?, before);
    f.save()?;
    change(&f.path, |b| {
        b.host.guest = true;
        Ok(((), true))
    })?;
    assert_eq!(f.send(&cmd)?["code"], "stale_epoch");
    change(&f.path, |b| {
        b.host.guest = false;
        b.worker_epoch = None;
        Ok(((), true))
    })?;
    assert_eq!(f.send(&cmd)?["code"], "stale_epoch");
    change(&f.path, |b| {
        b.worker_epoch = Some(1);
        b.sealed = true;
        Ok(((), true))
    })?;
    assert_eq!(f.send(&cmd)?["code"], "stale_revision");
    assert_eq!(
        f.send(&f.command("state.read", "s", Value::Null))?["state"],
        "finishing"
    );
    change(&f.path, |b| {
        b.sealed = false;
        for i in 0..256 {
            b.host.receipts.insert(
                format!("r{i}"),
                Receipt {
                    actor: "fixture".into(),
                    method: "question.answer".into(),
                    state: "accepted".into(),
                    question: None,
                    digest: i.to_string(),
                    evidence: None,
                },
            );
        }
        Ok(((), true))
    })?;
    assert_eq!(f.send(&cmd)?["code"], "capacity_exhausted");
    assert!(!scheduler(&f.path)?.cancelled);
    Ok(())
}

#[test]
fn work_limits_are_not_decided_by_the_remote_caller() -> Result<()> {
    let mut f = Fixture::new()?;
    let start = f.worker()?;
    let original = f.config.clone();
    assert_eq!(
        f.send(&f.command("state.read", "s", Value::Null))?["state"],
        "idle"
    );
    for (field, val) in [
        ("task_id", json!("a/b")),
        ("binding_rev", json!(0)),
        ("coordinator_epoch", json!(0)),
        ("plan_rev", json!(0)),
        ("input", json!("relative")),
        ("max_bytes", json!(65537)),
        ("expected_lines", json!(0)),
        ("sha256", json!("abc")),
        ("sha256", json!("x".repeat(64))),
    ] {
        f.config = original.clone();
        f.config["job"][field] = val;
        f.save()?;
        assert_eq!(f.send(&start)?["code"], "invalid_scope");
    }
    f.config = original;
    f.save()?;
    for field in ["held", "items", "followups", "admission", "turn"] {
        change(&f.path, |b| {
            match field {
                "held" => b.held.push(json!({})),
                "items" => b.items.push(json!({"id":"x"})),
                "followups" => b.followups.push(json!({})),
                "admission" => b.admission = Some(json!({})),
                _ => b.turn = Some(Uuid::new_v4()),
            }
            Ok(((), true))
        })?;
        let mut cmd = start.clone();
        let scope = Connection::open(&f.grant)?.scope(&live(&f.path)?);
        f.config["fence"] = scope.clone();
        cmd["scope"] = scope;
        f.save()?;
        assert_eq!(f.send(&cmd)?["code"], "already_resolved");
        change(&f.path, |b| {
            b.held.clear();
            b.items.clear();
            b.followups.clear();
            b.admission = None;
            b.turn = None;
            Ok(((), true))
        })?;
    }
    assert!(live(&f.path)?.host.receipts.is_empty());
    let job = Connection::open(&f.grant)?.grant.job.unwrap();
    fs::write(&job.input, "more than ten bytes")?;
    assert_eq!(job.inspect()["matched"], false);
    fs::remove_file(&job.input)?;
    assert_eq!(job.inspect()["matched"], false);
    Ok(())
}

#[test]
fn snapshot_after_pruning_and_late_question_selection() -> Result<()> {
    let f = Fixture::new()?;
    let q = Uuid::new_v4().simple().to_string();
    let turn = f.config["fence"]["turn_id"].as_str().unwrap();
    events::async_question(&f.path, turn, "call", &q, &json!({"options":["A","B"]}))?;
    let mut cmd = f.command(
        "question.answer",
        "answer",
        json!({"question_id":q,"action_rev":3,"option_id":1,"text":"not allowed"}),
    );
    assert_eq!(f.send(&cmd)?["code"], "invalid_frame");
    cmd["params"].as_object_mut().unwrap().remove("text");
    mark_goal_revision(&f.path, "goal".into(), 3)?;
    assert_eq!(f.send(&cmd)?["code"], "stale_revision");
    assert!(pending(&f.path)?.is_empty());
    let mut b = live(&f.path)?;
    b.events.rows.clear();
    let conn = Connection::open(&f.grant)?;
    assert_eq!(
        conn.read(
            &b,
            "events.read",
            Value::Null,
            json!({"origin_id":"machine","stream_id":b.host.stream,"after":0})
        )["code"],
        "snapshot_required"
    );
    Ok(())
}

struct Fixture {
    _dir: tempfile::TempDir,
    grant: PathBuf,
    path: PathBuf,
    config: Value,
}

impl Fixture {
    fn new() -> Result<Self> {
        let dir = tempfile::tempdir()?;
        let grant = dir.path().join("grant.json");
        let path = dir.path().join("s1.json");
        begin_worker(&path, false, Some(("goal".into(), 2)), None, None, &[])?;
        let b = live(&path)?;
        let mut f = Self {
            grant,
            path: path.clone(),
            config: json!({"origin_id":"machine","actor":"tester","grant_id":"one","workspace_id":"w1",
            "stream_id":b.host.stream,"inbox":path,"session_id":"s1","capabilities":METHODS,"expires_at":4102444800u64}),
            _dir: dir,
        };
        f.save()?;
        f.config["fence"] = Connection::open(&f.grant)?.scope(&b);
        f.save()?;
        Ok(f)
    }
    fn save(&self) -> Result<()> {
        Ok(fs::write(&self.grant, self.config.to_string())?)
    }
    fn command(&self, method: &str, key: &str, params: Value) -> Value {
        json!({"type":"command","method":method,"request_id":key,"scope":self.config["fence"],"params":params})
    }
    fn wire(&self, bytes: &[u8]) -> Result<Vec<Value>> {
        let mut out = vec![];
        serve(&self.grant, bytes, &mut out)?;
        Ok(serde_json::Deserializer::from_slice(&out)
            .into_iter()
            .collect::<serde_json::Result<_>>()?)
    }
    fn send(&self, command: &Value) -> Result<Value> {
        let rows = self.wire(format!("{}\n{}\n", hello(), command).as_bytes())?;
        assert_eq!(rows.len(), 2, "{rows:?}");
        Ok(rows[1].clone())
    }
    fn worker(&mut self) -> Result<Value> {
        settle(&self.path, &self.path.with_extension("session"), false)?;
        self.config["fence"] = Connection::open(&self.grant)?.scope(&live(&self.path)?);
        let input = self.path.with_extension("txt");
        fs::write(&input, b"alpha\nbeta")?;
        let mut job = json!({"attempt_id":"a","task_id":"t","run_id":"r","coordinator_id":"c","coordinator_epoch":2,
            "binding_rev":4,"plan_rev":2,"input":input,"sha256":digest(b"alpha\nbeta"),"max_bytes":10,"expected_lines":2});
        self.config["job"] = job.clone();
        self.save()?;
        job.as_object_mut().unwrap().remove("input");
        job["action"] = json!("count_lines");
        job["max_model_requests"] = json!(0);
        Ok(self.command("work.start", "intent", job))
    }
}
fn hello() -> Value {
    json!({"type":"hello","versions":["0.1"],"want_role":"worker","capabilities":METHODS,"max_frame_bytes":MAX})
}

#[test]
fn handshake_and_bounded_reads_do_not_consume_or_publish() -> Result<()> {
    let mut f = Fixture::new()?;
    enqueue_local(&f.path, "private text")?;
    let before = fs::read(&f.path)?;
    let snapshot = f.command("state.read", "s", json!({}));
    for raw in [
        vec![255, 10],
        b"{\n".to_vec(),
        hello().to_string().into_bytes(),
        vec![32; MAX + 1],
    ] {
        assert_eq!(f.wire(&raw)?[0]["type"], "error");
    }
    for (field, val) in [
        ("versions", json!(["1.0"])),
        ("required", json!(["other"])),
        ("want_role", json!("admin")),
        ("capabilities", json!(["approval.decide"])),
        ("max_frame_bytes", json!(42)),
    ] {
        let mut h = hello();
        h[field] = val;
        let rows = f.wire(format!("{h}\n{snapshot}\n").as_bytes())?;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["type"], "error");
    }
    let mut h = hello();
    h["max_frame_bytes"] = json!(1024);
    h["capabilities"] = json!(["state.read"]);
    let cancel = f.command("work.cancel", "cancel", json!({}));
    let rows = f.wire(
        format!(
            "{h}\n{cancel}\n{snapshot}\n{}\n{snapshot}\n",
            " ".repeat(1024)
        )
        .as_bytes(),
    )?;
    assert_eq!(rows.len(), 4);
    assert_eq!(rows[1]["code"], "unsupported_capability");
    assert_eq!(rows[2]["pending_input"], true);
    assert_eq!(rows[3]["code"], "too_large");
    assert!(!format!("{rows:?}").contains("private text"));
    assert_eq!(
        f.wire(format!("{}\n{cancel}", hello()).as_bytes())?[1]["code"],
        "invalid_frame"
    );
    assert_eq!(
        f.send(&f.command("state.read", "bad id", json!({})))?["code"],
        "invalid_frame"
    );
    assert_eq!(
        f.send(&f.command("state.read", "bad", json!({"leak":1})))?["code"],
        "invalid_frame"
    );
    let mut foreign = snapshot.clone();
    foreign["scope"]["session_id"] = json!("s2");
    assert_eq!(f.send(&foreign)?["code"], "invalid_scope");
    let mut conn = Connection::open(&f.grant)?;
    f.config["grant_id"] = json!("rotated");
    f.save()?;
    assert_eq!(
        conn.handle(serde_json::from_value(hello())?)?["code"],
        "revoked"
    );
    f.config["stream_id"] = json!(Uuid::new_v4());
    f.save()?;
    assert_eq!(f.send(&snapshot)?["code"], "revoked");
    assert_eq!(fs::read(&f.path)?, before);
    Ok(())
}

#[test]
fn cursors_fail_closed_after_a_gap_and_never_advance_the_inbox() -> Result<()> {
    let f = Fixture::new()?;
    let pull = |after, origin| {
        f.send(&f.command(
            "events.read",
            "events",
            json!({"origin_id":origin,"stream_id":f.config["stream_id"],"after":after}),
        ))
    };
    let first = pull(0, "machine")?;
    assert_eq!(first, pull(0, "machine")?);
    assert_eq!(first["events"][0]["seq"], 1);
    assert_eq!(first["next"], 2);
    assert_eq!(pull(2, "machine")?["events"], json!([]));
    assert_eq!(pull(1, "elsewhere")?["code"], "snapshot_required");
    assert_eq!(pull(3, "machine")?["code"], "snapshot_required");
    assert_eq!(
        f.send(&f.command("events.read", "events", json!({})))?["code"],
        "invalid_frame"
    );
    change(&f.path, |b| {
        for _ in 0..200 {
            b.publish(E::NetworkRestored, None, None, None)?
        }
        Ok(((), true))
    })?;
    assert_eq!(pull(0, "machine")?["code"], "snapshot_required");
    assert_eq!(pull(10, "machine")?["next"], 74);
    assert_eq!(pull(202, "machine")?["events"], json!([]));
    Ok(())
}
#[test]
fn racing_answers_are_one_input_never_an_approval() -> Result<()> {
    let f = Fixture::new()?;
    let q = Uuid::new_v4();
    let key = q.simple().to_string();
    events::async_question(
        &f.path,
        f.config["fence"]["turn_id"].as_str().unwrap(),
        "call",
        &key,
        &json!({"question":"private","options":["alpha","beta"]}),
    )?;
    let snapshot = f.send(&f.command("state.read", "s", json!({})))?;
    assert_eq!(snapshot["pending_questions"][0]["options"], 2);
    assert!(!snapshot.to_string().contains("alpha"));
    let answer = |k, n| {
        f.command(
            "question.answer",
            k,
            json!({"question_id":key,"action_rev":3,"option_id":n}),
        )
    };
    assert_eq!(f.send(&answer("test", 3))?["code"], "invalid_scope");
    let mut stale = answer("old", 1);
    stale["scope"]["goal_revision"] = json!(1);
    assert_eq!(f.send(&stale)?["code"], "invalid_scope");
    let a = answer("a", 1);
    let b = answer("b", 2);
    let (a1, b1) = std::thread::scope(|s| {
        let second = s.spawn(|| f.send(&b));
        (f.send(&a), second.join().unwrap())
    });
    let (winner, loser) = if a1?["state"] == "accepted" {
        (a, b)
    } else {
        assert_eq!(b1?["state"], "accepted");
        (b, a)
    };
    assert_eq!(f.send(&loser)?["code"], "already_resolved");
    assert_eq!(f.send(&winner)?["state"], "accepted");
    let mut conflict = winner.clone();
    conflict["params"] = loser["params"].clone();
    assert_eq!(f.send(&conflict)?["code"], "duplicate_conflict");
    let rows = pending(&f.path)?;
    assert_eq!(rows.len(), 1);
    assert_eq!(
        serde_json::from_str::<Value>(rows[0]["text"].as_str().unwrap())?["choice"],
        winner["params"]["option_id"]
    );
    assert_eq!(
        scheduler(&f.path)?.decide(Boundary::BeforeEffect),
        Action::Refresh
    );
    acknowledge(&f.path, &[key.clone()].into_iter().collect())?;
    assert!(
        crate::steering::answer(
            &f.path,
            q,
            &json!({"type":"question_answered","question_id":key,"choice":1}),
            false
        )
        .is_err()
    );
    assert_eq!(f.send(&winner)?["state"], "accepted");
    assert!(pending(&f.path)?.is_empty());
    assert!(
        !timeline(&f.path)?
            .iter()
            .any(|e| e.kind == E::ApprovalGranted)
    );
    let cancel = f.command("work.cancel", "stop", json!({}));
    assert_eq!(f.send(&cancel)?["state"], "accepted");
    assert_eq!(f.send(&cancel)?["state"], "accepted");
    assert_eq!(
        f.send(&f.command("state.read", "r", json!({})))?["state"],
        "cancellation_requested"
    );
    assert_eq!(
        f.send(&f.command("work.cancel", "other", json!({})))?["code"],
        "already_resolved"
    );
    assert_eq!(
        scheduler(&f.path)?.decide(Boundary::BeforeRetry),
        Action::Cancel
    );
    assert!(commit_goal(&f.path, ("goal".into(), 2), || panic!("unreachable")).is_err());
    Ok(())
}

#[test]
fn stale_and_malformed_controls_cannot_retire_a_replacement() -> Result<()> {
    let f = Fixture::new()?;
    for method in ["work.cancel", "question.answer"] {
        assert_eq!(
            f.send(&f.command(method, "a", json!({"arbitrary":"text"})))?["code"],
            "invalid_frame"
        );
    }
    let cancel = f.command("work.cancel", "cancel", json!({}));
    begin_worker(&f.path, true, Some(("goal".into(), 2)), None, None, &[])?;
    assert_eq!(f.send(&cancel)?["code"], "stale_revision");
    assert!(!scheduler(&f.path)?.cancelled);
    Ok(())
}

#[test]
fn one_bounded_read_survives_lost_reply_and_cannot_restart() -> Result<()> {
    let mut f = Fixture::new()?;
    let work = f.worker()?;
    let lookup = |method| f.command(method, "read", json!({"request_id":"intent"}));
    assert_eq!(f.send(&lookup("request.lookup"))?["code"], "unknown_effect");
    for key in [
        "attempt_id",
        "coordinator_epoch",
        "binding_rev",
        "max_model_requests",
        "action",
        "input",
    ] {
        let mut bad = work.clone();
        bad["params"][key] = json!("changed");
        assert_eq!(f.send(&bad)?["code"], "invalid_scope");
    }
    let owner = claim(&f.path)?;
    assert_eq!(f.send(&work)?["code"], "store_unavailable");
    drop(owner);
    assert_eq!(f.send(&work)?["state"], "verified");
    fs::remove_file(f.path.with_extension("txt"))?;
    assert_eq!(f.send(&work)?["state"], "verified");
    let mut duplicate = work.clone();
    duplicate["request_id"] = json!("another");
    assert_eq!(f.send(&duplicate)?["code"], "already_resolved");
    let result = f.send(&lookup("artifact.read"))?;
    assert_eq!(result["evidence"]["lines"], 2);
    assert_eq!(result["evidence"]["model_requests"], 0);
    assert!(!result.to_string().contains("alpha"));
    assert_eq!(f.send(&lookup("request.lookup"))?["state"], "verified");
    assert_eq!(live(&f.path)?.host.receipts.len(), 1);
    let get = lookup("artifact.read");
    f.config["actor"] = json!("unrelated");
    f.save()?;
    assert_eq!(f.send(&get)?["code"], "unknown_effect");
    Ok(())
}

#[test]
fn changed_input_is_not_success_and_unconfirmed_never_reexecutes() -> Result<()> {
    let mut f = Fixture::new()?;
    let work = f.worker()?;
    fs::write(f.path.with_extension("txt"), "changed")?;
    assert_eq!(f.send(&work)?["state"], "verification_failed");
    let mut f = Fixture::new()?;
    let work = f.worker()?;
    let conn = Connection::open(&f.grant)?;
    let mut starts = 0;
    let result = conn.mutate(
        "intent",
        "work.start",
        work["scope"].clone(),
        work["params"].clone(),
        |job| {
            starts += 1;
            let evidence = job.inspect();
            fs::remove_file(&f.grant).unwrap();
            evidence
        },
    )?;
    assert_eq!(starts, 1);
    assert_eq!(result["code"], "revoked");
    f.save()?;
    assert_eq!(
        conn.mutate(
            "intent",
            "work.start",
            work["scope"].clone(),
            work["params"].clone(),
            |_| panic!("replay")
        )?["state"],
        "unknown_effect"
    );
    assert_eq!(f.send(&work)?["state"], "unknown_effect");
    assert_eq!(
        f.send(&f.command("artifact.read", "e", json!({"request_id":"intent"})))?["code"],
        "evidence_missing"
    );
    assert_eq!(
        f.send(&f.command("request.lookup", "e", json!({})))?["code"],
        "invalid_frame"
    );
    assert_eq!(
        f.send(&f.command(
            "request.lookup",
            "e",
            json!({"request_id":"intent","extra":0})
        ))?["code"],
        "invalid_frame"
    );
    Ok(())
}
