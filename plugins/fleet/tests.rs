use super::*;
use evaluation::*;
use policy::*;
#[test]
fn expired_leases_restart_and_unknown_never_replays() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("db");
    let mut db = Coordinator::open(&path)?;
    db.plan(5, 1, 3, "a", "b")?;
    let stale = db.claim("a", 0, 5, 10)?;
    assert_eq!(stale.len(), 1);
    drop(db);
    let mut db = Coordinator::open(&path)?;
    let live = db.claim("b", 5, 5, 10)?;
    assert_eq!(stale[0].id, live[0].id);
    assert_eq!(live[0].attempt(), 2);
    assert!(db.dispatch(&stale, 5).is_err());
    db.dispatch(&live, 6)?;
    assert!(db.dispatch(&live, 6).is_err());
    drop(db);
    let mut db = Coordinator::open(&path)?;
    let next = db.claim("c", 10, 5, 1)?;
    assert_ne!(live[0].id, next[0].id);
    assert_eq!(db.finish(&[(live[0].clone(), 3)], 10)?, 0);
    db.cancel()?;
    db.cancel()?;
    assert!(db.dispatch(&next, 11).is_err());
    assert!(db.claim("d", 20, 5, 1)?.is_empty());
    let v = db.report()?;
    assert_eq!(v["state"]["unknown"], 1);
    assert_eq!(v["spent"], 1);
    assert_eq!(v["remaining"], 2);
    Ok(())
}
#[test]
fn late_receipt_reconciles_once_without_spending_again() -> Result<()> {
    let mut db = Coordinator::open(Path::new(":memory:"))?;
    db.plan(1, 1, 1, "a", "b")?;
    let lease = db.claim("a", 0, 5, 1)?;
    db.dispatch(&lease, 1)?;
    assert!(db.claim("b", 6, 5, 1)?.is_empty());
    assert!(db.reconcile((lease[0].clone(), 1))?);
    assert!(!db.reconcile((lease[0].clone(), 1))?);
    let v = db.report()?;
    assert_eq!(v["spent"], 1);
    assert_eq!(v["result"], 1);
    Ok(())
}
#[test]
fn budget_conflict_and_independent_acceptance() -> Result<()> {
    let mut db = Coordinator::open(Path::new(":memory:"))?;
    db.plan(3, 2, 2, "a", "b")?;
    db.0.execute("UPDATE job SET resource=1", [])?;
    let a = db.claim("w", 0, 10, 3)?;
    assert_eq!(a.len(), 1);
    assert!(db.claim("other", 1, 10, 1)?.is_empty());
    db.dispatch(&a, 2)?;
    let answer = [(a[0].clone(), a[0].id)];
    assert_eq!(db.finish(&answer, 3)?, 1);
    assert_eq!(db.finish(&answer, 4)?, 0);
    let b = db.claim("w", 4, 10, 3)?;
    db.dispatch(&b, 5)?;
    assert_eq!(db.finish(&[(b[0].clone(), 999)], 6)?, 0);
    let v = db.report()?;
    assert_eq!(v["state"]["rejected"], 1);
    assert_eq!(v["state"]["waiting"], 1);
    assert_eq!(v["remaining"], 0);
    let mut db = Coordinator::open(Path::new(":memory:"))?;
    db.plan(3, 8, 1, "a", "b")?;
    let l = db.claim("w", 0, 10, 10)?;
    assert_eq!(l.len(), 1);
    db.dispatch(&l, 0)?;
    assert!(db.claim("z", 0, 10, 10)?.is_empty());
    Ok(())
}
#[test]
fn policies_never_widen_and_manual_is_sticky() -> Result<()> {
    let mut models = fixtures();
    let host = Policy {
        routing: true,
        collaboration: true,
        allow: models.iter().map(|m| m.key.clone()).collect(),
        requests: 10,
        concurrency: 2,
        micros: 8,
        ..Default::default()
    };
    let empty = Layer::default();
    let off = Policy::resolve(&host, [&empty; 4]);
    assert!(!off.routing && !off.collaboration && !off.evaluation);
    let global = Layer {
        routing: Some(true),
        strategy: Some(Strategy::Economy),
        requests: Some(3),
        local_only: Some(true),
        ..Default::default()
    };
    let task = Layer {
        requests: Some(100),
        local_only: Some(false),
        evaluation: Some(true),
        ..Default::default()
    };
    let p = Policy::resolve(&host, [&global, &empty, &empty, &task]);
    assert!(p.local_only && !p.evaluation);
    assert_eq!(p.requests, 3);
    let mut need = Need::default();
    assert_eq!(choose(&p, &need, &models)?.0.key, "mock-a");
    need.manual = Some("mock-b");
    assert_eq!(choose(&p, &need, &models)?.0.key, "mock-b");
    need.tool_cycle = true;
    need.pinned = Some("mock-a");
    assert!(choose(&p, &need, &models).is_err());
    need.manual = None;
    need.escalate = true;
    models[0].local = false;
    assert!(choose(&p, &need, &models).is_err());
    need.tool_cycle = false;
    assert_eq!(choose(&p, &need, &models)?.0.key, "mock-b");
    need.vision = true;
    assert!(choose(&p, &need, &models).is_err());
    Ok(())
}
fn exam_fixtures() -> [Model; 2] {
    let mut models = fixtures();
    models[1].verified = Some((40, 40));
    models
}

#[test]
fn tightened_total_includes_transport_retries_after_restart() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("exams.db");
    let [s, a] = exam_fixtures();
    let r = Model {
        key: "review".into(),
        model: "review".into(),
        ..a.clone()
    };
    let reserve =
        |db: &mut Exams| db.reserve([&s, &a, &r], Trigger::Manual { request_id: "one" }, 1, 1);
    let mut db = Exams::open(&path, 30, 1)?;
    for _ in 0..2 {
        let t = reserve(&mut db)?.unwrap();
        db.settle(t, Err(Outcome::Transport))?;
    }
    drop(db);
    assert!(reserve(&mut Exams::open(&path, 8, 1)?)?.is_none());
    assert!(reserve(&mut Exams::open(&path, 30, 1)?)?.is_none());
    Ok(())
}
#[test]
fn receipt_from_another_exam_database_is_not_evidence() -> Result<()> {
    let [s, a] = exam_fixtures();
    let r = Model {
        key: "review".into(),
        model: "review".into(),
        ..a.clone()
    };
    let reserve =
        |db: &mut Exams| db.reserve([&s, &a, &r], Trigger::Periodic { period_seconds: 10 }, 1, 1);
    let mut x = Exams::open(Path::new(":memory:"), 3, 1)?;
    let mut y = Exams::open(Path::new(":memory:"), 3, 1)?;
    let tx = reserve(&mut x)?.unwrap();
    let ty = reserve(&mut y)?.unwrap();
    assert!(x.settle(ty, Ok((42, true))).is_err());
    assert_eq!(x.score(&s.key, 1, &[])?["samples"], 0);
    x.settle(tx, Ok((42, true)))?;
    Ok(())
}
#[test]
fn periods_backfill_version_and_exam_budget() -> Result<()> {
    let [s, a] = exam_fixtures();
    let r = Model {
        key: "review".into(),
        model: "review".into(),
        ..a.clone()
    };
    let mut db = Exams::open(Path::new(":memory:"), 12, 1)?;
    let trigger = Trigger::Periodic { period_seconds: 10 };
    assert!(db.reserve([&s, &a, &a], trigger, 1, 1).is_err());
    let t = db.reserve([&s, &a, &r], trigger, 1, 1)?.unwrap();
    assert!(db.reserve([&s, &a, &r], trigger, 1, 2)?.is_none());
    db.settle(t, Err(Outcome::Transport))?;
    assert_eq!(db.score(&s.key, 1, &[])?["samples"], 0);
    let t = db.reserve([&s, &a, &r], trigger, 2, 1)?.unwrap();
    assert!(!t.anonymous(42).to_string().contains("mock"));
    db.settle(t, Ok((42, true)))?;
    assert!(db.reserve([&s, &a, &r], trigger, 3, 1)?.is_none());
    let v = Model {
        key: "new".into(),
        generation: "v2".into(),
        ..s.clone()
    };
    let t = db.reserve([&v, &a, &r], trigger, 3, 1)?.unwrap();
    db.settle(t, Ok((41, true)))?;
    assert_eq!(db.score(&v.key, 1, &[])?["quality"], 33);
    let t = db.reserve([&s, &a, &r], trigger, 11, 1)?.unwrap();
    db.settle(t, Err(Outcome::Uncertain))?;
    assert!(db.reserve([&s, &a, &r], trigger, 21, 1)?.is_none());
    assert_eq!(db.score(&s.key, 1, &[true])?["samples"], 2);
    let direct = db.score(&s.key, 1, &[])?;
    let mixed = db.score(&s.key, 1, &[false, true, false])?;
    assert_eq!(mixed["verified"], direct["verified"]);
    assert_eq!(mixed["verified"]["passed"], 1);
    assert_eq!(mixed["verified"]["samples"], 1);
    assert!((0.20..0.21).contains(&mixed["verified"]["wilson_lower_95"].as_f64().unwrap()));
    assert_eq!(mixed["feedback"], json!({"samples":3,"passed":1}));
    assert_eq!(mixed["samples"], 4);
    assert_eq!(mixed["quality"], 50);
    let empty = db.score(&s.key, 2, &[true; 20])?;
    assert_eq!(
        empty["verified"],
        json!({"samples":0,"passed":0,"wilson_lower_95":null})
    );
    assert_eq!(db.score(&v.key, 1, &[])?["verified"]["passed"], 0);
    assert_eq!(db.score(&s.key, 1, &[])?, direct);
    Ok(())
}
#[test]
fn map_reduce_with_dependencies() -> Result<()> {
    for n in [1, 2, 3, 128, 1001] {
        let v = simulate(n)?;
        assert_eq!(v["state"]["done"], n);
        let leaves = n - n / 2;
        let workers = v["workers"].as_array().unwrap().len() as i64;
        assert!((1..=4.min(leaves)).contains(&workers));
        assert_eq!(v["limit"], leaves.min(workers * 32));
    }
    Ok(())
}

#[test]
fn audit_survives_restart_and_duplicate_receipts() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("fleet");
    let mut db = Coordinator::open(&path)?;
    db.plan(3, 2, 3, "a", "b")?;
    assert!(db.0.execute("UPDATE brief SET nodes=42", []).is_err());
    let batch = db.claim("alpha", 0, 5, 2)?;
    db.dispatch(&batch, 1)?;
    let reply = [(batch[0].clone(), batch[0].id)];
    assert_eq!(db.finish(&reply, 2)?, 1);
    assert_eq!(db.finish(&reply, 2)?, 0);
    drop(db);
    let mut db = Coordinator::open(&path)?;
    db.cancel()?;
    let first = db.history(batch[0].id, 0)?;
    let second = db.history(batch[1].id, 0)?;
    assert_eq!(first["revision"], second["revision"]);
    assert_eq!(first["events"].as_array().unwrap().len(), 3);
    assert_eq!(first["events"][2]["state"], "done");
    assert_eq!(second["events"][2]["state"], "unknown");
    assert!(db.history(4, 0).is_err());
    assert!(db.history(2, -1).is_err());
    assert_eq!(
        db.history(batch[0].id, first["events"][1]["seq"].as_i64().unwrap())?["events"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    Ok(())
}

#[test]
fn typed_round_filters_panel_data_and_never_replays_unknown() -> Result<()> {
    let [s, a] = exam_fixtures();
    let r = Model {
        key: "review".into(),
        model: "review".into(),
        ..a.clone()
    };
    let participants = [&s, &a, &r];
    let mut db = Exams::open(Path::new(":memory:"), 30, 1)?;
    let trigger = Trigger::Periodic { period_seconds: 10 };
    let mut calls = 0;
    for (time, expected) in [
        (0, Outcome::Pass),
        (10, Outcome::Fail),
        (20, Outcome::InvalidPanel),
        (30, Outcome::Uncertain),
        (40, Outcome::InvalidPanel),
    ] {
        let result = db.run_round(participants, trigger, time, 2, |m, v| {
            calls += 1;
            if m.key == a.key {
                return Ok(if time == 20 {
                    json!(["not executable", 2])
                } else {
                    json!([3, 5])
                });
            }
            if m.key == s.key {
                if time == 30 {
                    return Err(Outcome::Uncertain);
                }
                let sum = v["operands"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|n| n.as_i64().unwrap())
                    .sum::<i64>();
                return Ok(json!(sum + i64::from(time == 10)));
            }
            assert_eq!(m.key, r.key);
            assert_eq!(
                v,
                json!({"operation":"sum","operands":v["operands"],"answer":v["answer"]})
            );
            Ok(json!(time != 40))
        })?;
        assert_eq!(result, Some(expected));
        assert!(
            db.run_round(participants, trigger, time, 2, |_, _| panic!("replay"))?
                .is_none()
        );
    }
    assert_eq!(calls, 12);
    let score = db.score(&s.key, 2, &[])?;
    assert_eq!(score["samples"], 2);
    assert_eq!(score["quality"], 50);
    Ok(())
}

#[test]
fn economy_uses_success_rate_only_with_comparable_verified_samples() -> Result<()> {
    use crate::model_evaluation::Work;
    let mut models = fixtures();
    models[0].verified = Some((1, 20));
    models[1].verified = Some((20, 20));
    let mut policy = Policy {
        routing: true,
        work: Some(Work::Edit),
        strategy: Strategy::Economy,
        allow: models.iter().map(|m| m.key.clone()).collect(),
        requests: 1,
        micros: 5,
        concurrency: 1,
        ..Default::default()
    };
    let need = Need::default();
    assert_eq!(choose(&policy, &need, &models)?.0.key, "mock-a");
    policy.evaluation = true;
    let (winner, why) = choose(&policy, &need, &models)?;
    assert_eq!(winner.key, "mock-b");
    assert!(why.contains("success-adjusted quote"));
    assert_eq!(
        choose(
            &policy,
            &Need {
                manual: Some("mock-a"),
                ..Default::default()
            },
            &models
        )?
        .0
        .key,
        "mock-a"
    );
    policy.micros = 4;
    assert_eq!(choose(&policy, &need, &models)?.0.key, "mock-a");
    policy.micros = 5;
    models[1].verified = Some((4, 4));
    assert_eq!(choose(&policy, &need, &models)?.0.key, "mock-a");
    Ok(())
}

#[test]
fn manual_layer_prevents_automatic_reselection_without_weakening_locality() {
    let host = Policy {
        routing: true,
        requests: 1,
        concurrency: 1,
        micros: 5,
        allow: fixtures().iter().map(|m| m.key.clone()).collect(),
        ..Default::default()
    };
    let mut models = fixtures();
    models[1].local = false;
    for manual in 0..4 {
        for local in 0..4 {
            let mut layers: [Layer; 4] = std::array::from_fn(|_| Layer {
                routing: Some(true),
                strategy: Some(Strategy::Economy),
                ..Default::default()
            });
            layers[local].strategy = Some(Strategy::Local);
            layers[manual].strategy = Some(Strategy::Manual);
            let policy = Policy::resolve(&host, layers.each_ref());
            assert_eq!(policy.strategy, Strategy::Manual);
            assert_eq!(policy.local_only, manual != local);
            assert!(choose(&policy, &Need::default(), &models).is_err());
            let manual_pick = Need {
                manual: Some("mock-b"),
                ..Default::default()
            };
            assert_eq!(
                choose(&policy, &manual_pick, &models).is_ok(),
                manual == local
            );
        }
    }
}

#[test]
fn fleet_switches_require_grant_and_no_ancestor_denial() {
    // Each switch can be inherited, denied, or requested at each scope.
    let host = Policy {
        routing: true,
        collaboration: true,
        evaluation: true,
        ..Default::default()
    };
    for bits in 0..3_usize.pow(12) {
        let values = [None, Some(false), Some(true)];
        let mut code = bits;
        let mut take = || {
            let value = values[code % 3];
            code /= 3;
            value
        };
        let layers: [Layer; 4] = std::array::from_fn(|_| Layer {
            routing: take(),
            collaboration: take(),
            evaluation: take(),
            ..Default::default()
        });
        let expected = |v: [Option<bool>; 4]| {
            let mut active = false;
            for choice in v.into_iter().flatten() {
                if !choice {
                    return false;
                }
                active = true;
            }
            active
        };
        let p = Policy::resolve(&host, layers.each_ref());
        assert_eq!(p.routing, expected(layers.each_ref().map(|l| l.routing)));
        assert_eq!(
            p.collaboration,
            expected(layers.each_ref().map(|l| l.collaboration))
        );
        assert_eq!(
            p.evaluation,
            expected(layers.each_ref().map(|l| l.evaluation))
        );
    }
}

#[test]
fn fleet_catalog_identity_and_strategy_never_override_grants() -> Result<()> {
    let report = json!({"fresh":true,"generation":"v1","facts":{"supports_tools":true,"supports_vision":false,"context_window":8192,"usd_per_million":{"input":2}}});
    let entry = Model::catalog("vendor", "scope", "m", "auto", &report);
    assert!(entry.fresh && !entry.authorized && !entry.private_allowed);
    assert_eq!(
        (entry.tools, entry.vision, entry.context),
        (Some(true), Some(false), Some(8192))
    );
    assert_eq!(entry.prices["input"], 2);
    for (vendor, scope, model, effort) in [
        ("other", "scope", "m", "auto"),
        ("vendor", "other", "m", "auto"),
        ("vendor", "scope", "n", "auto"),
        ("vendor", "scope", "m", "high"),
    ] {
        assert_ne!(
            Model::catalog(vendor, scope, model, effort, &report).key,
            entry.key
        );
    }
    let missing = Model::catalog("vendor", "scope", "m", "auto", &json!({"fresh":true}));
    assert!(!missing.fresh && missing.key != entry.key);
    let mut models = fixtures();
    models[1].latency_ms = 80;
    models[1].local = false;
    let mut p = Policy {
        routing: true,
        requests: 1,
        concurrency: 1,
        micros: 5,
        allow: models.iter().map(|m| m.key.clone()).collect(),
        ..Default::default()
    };
    for (strategy, expected) in [
        (Strategy::Speed, "mock-a"),
        (Strategy::Economy, "mock-a"),
        (Strategy::Quality, "mock-b"),
        (Strategy::Balanced, "mock-b"),
        (Strategy::Local, "mock-a"),
    ] {
        p.strategy = strategy;
        assert_eq!(choose(&p, &Need::default(), &models)?.0.key, expected);
    }
    p.strategy = Strategy::Manual;
    assert!(choose(&p, &Need::default(), &models).is_err());
    let need = Need {
        pinned: Some("mock-b"),
        ..Default::default()
    };
    assert!(choose(&p, &need, &models)?.1.starts_with("pinned"));
    let restricted = Layer {
        allow: Some([String::from("mock-a")].into()),
        ..Default::default()
    };
    let task = Layer {
        routing: Some(true),
        allow: Some(p.allow.clone()),
        ..Default::default()
    };
    let effective = Policy::resolve(&p, [&task, &restricted, &task, &task]);
    assert!(choose(&effective, &need, &models).is_err());
    assert_eq!(
        choose(&effective, &Need::default(), &models)?.0.key,
        "mock-a"
    );
    Ok(())
}

#[test]
fn fleet_exam_backfill_keeps_incidents_without_scoring_them() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("exams");
    let [s, a] = exam_fixtures();
    let r = Model {
        key: "review".into(),
        model: "review".into(),
        ..a.clone()
    };
    let participants = [&s, &a, &r];
    let trigger = Trigger::Periodic { period_seconds: 60 };
    let mut db = Exams::open(&path, 9, 1)?;
    let mut calls = 0;
    for _ in 0..2 {
        let result = db.run_round(participants, trigger, 1, 1, |model, _| {
            calls += 1;
            if model.key == a.key {
                Ok(json!([3, 5]))
            } else {
                Err(Outcome::Transport)
            }
        })?;
        assert_eq!(result, Some(Outcome::Transport));
    }
    assert_eq!(calls, 4);
    assert_eq!(db.score(&s.key, 1, &[])?["samples"], 0);
    let t = db.reserve(participants, trigger, 2, 1)?.unwrap();
    db.settle(t, Ok((42, true)))?;
    drop(db);
    let mut db = Exams::open(&path, 100, 2)?;
    let score = db.score(&s.key, 1, &[])?;
    assert_eq!(score["samples"], 1);
    assert_eq!(score["quality"], 66);
    assert_eq!(score["incidents"], json!({"subject":{"transport":2}}));
    assert_eq!(db.score(&s.key, 2, &[])?["incidents"], json!({}));
    assert_eq!(db.score(&a.key, 1, &[])?["incidents"], json!({}));
    assert!(db.reserve(participants, trigger, 62, 1)?.is_none());
    Ok(())
}

#[test]
fn fleet_exam_stage_faults_do_not_replay_unknown_or_count_as_quality() -> Result<()> {
    let [s, a] = exam_fixtures();
    let r = Model {
        key: "review".into(),
        model: "review".into(),
        ..a.clone()
    };
    let participants = [&s, &a, &r];
    let trigger = Trigger::Manual {
        request_id: "isolation",
    };
    let mut db = Exams::open(Path::new(":memory:"), 30, 1)?;
    let mut calls = 0;
    for (stage, expected) in [
        (0, Outcome::RateLimited),
        (1, Outcome::ToolEnvironment),
        (2, Outcome::Uncertain),
    ] {
        let result = db.run_round(participants, trigger, 0, 1, |model, _| {
            calls += 1;
            if model.key == a.key {
                if stage == 0 {
                    return Err(Outcome::RateLimited);
                }
                return Ok(json!([1, 2]));
            }
            if model.key == s.key {
                if stage == 1 {
                    return Err(Outcome::ToolEnvironment);
                }
                return Ok(json!(42));
            }
            Err(Outcome::Uncertain)
        })?;
        assert_eq!(result, Some(expected));
    }
    assert_eq!(calls, 6);
    assert!(
        db.run_round(participants, trigger, 9, 1, |_, _| panic!("replay"))?
            .is_none()
    );
    let score = db.score(&s.key, 1, &[])?;
    assert_eq!(score["samples"], 0);
    assert_eq!(score["quality"], 50);
    assert_eq!(
        score["incidents"],
        json!({"author":{"rate_limited":1},"subject":{"tool_environment":1},"reviewer":{"unknown":1}})
    );
    Ok(())
}

#[test]
fn fleet_exam_incident_failure_keeps_reservation_held() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("exams");
    let [s, a] = exam_fixtures();
    let r = Model {
        key: "review".into(),
        model: "review".into(),
        ..a.clone()
    };
    let participants = [&s, &a, &r];
    let trigger = Trigger::Periodic { period_seconds: 10 };
    let mut db = Exams::open(&path, 30, 1)?;
    let t = db.reserve(participants, trigger, 0, 1)?.unwrap();
    let conn = Connection::open(&path)?;
    conn.execute_batch("CREATE TRIGGER reject BEFORE INSERT ON exam_incident BEGIN SELECT RAISE(ABORT,'fixture'); END;")?;
    assert!(db.settle(t, Err(Outcome::Transport)).is_err());
    drop(db);
    let mut db = Exams::open(&path, 30, 1)?;
    assert!(db.reserve(participants, trigger, 20, 1)?.is_none());
    assert_eq!(db.score(&s.key, 1, &[])?["incidents"], json!({}));
    assert_eq!(
        conn.query_row("SELECT remaining FROM limits", [], |r| r.get::<_, i64>(0))?,
        27
    );
    Ok(())
}

#[test]
fn fleet_same_named_worker_cannot_cross_runs_or_reconcile_foreign_receipts() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("b");
    let mut a = Coordinator::open(&tmp.path().join("a"))?;
    let mut b = Coordinator::open(&path)?;
    for db in [&mut a, &mut b] {
        db.plan(1, 1, 1, "a", "b")?;
    }
    let foreign = a.claim("w", 0, 5, 1)?;
    let local = b.claim("w", 0, 5, 1)?;
    let before = b.report()?;
    assert!(b.dispatch(&foreign, 1).is_err());
    assert_eq!(b.report()?, before);
    b.dispatch(&local, 1)?;
    drop(b);
    let mut b = Coordinator::open(&path)?;
    let forged = (foreign[0].clone(), 1);
    assert_eq!(b.finish(std::slice::from_ref(&forged), 2)?, 0);
    assert!(b.claim("other", 5, 5, 1)?.is_empty());
    assert!(!b.reconcile(forged)?);
    assert_eq!(b.report()?["state"]["unknown"], 1);
    assert!(b.reconcile((local[0].clone(), 1))?);
    assert_eq!(b.report()?["spent"], 1);
    Ok(())
}

#[test]
fn fleet_heartbeat_is_atomic_fenced_and_never_resurrects() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("db");
    let mut db = Coordinator::open(&path)?;
    db.plan(3, 2, 3, "a", "b")?;
    let leases = db.claim("w", 0, 5, 2)?;
    let mut other = Coordinator::open(&path)?;
    let before = other.report()?;
    let mut mixed = leases.clone();
    mixed[1].fence = "foreign".into();
    assert!(other.heartbeat(&mixed, 4).is_err());
    assert!(other.heartbeat(&[], 4).is_err());
    assert!(other.heartbeat(&leases, i64::MAX).is_err());
    assert_eq!(other.report()?, before);
    assert_eq!(
        other
            .0
            .query_row("SELECT max(expiry) FROM job", [], |r| r.get::<_, i64>(0))?,
        5
    );
    other.heartbeat(&leases, 4)?;
    assert!(db.claim("other", 5, 5, 2)?.is_empty());
    db.dispatch(&leases, 6)?;
    other.heartbeat(&leases, 8)?;
    other.heartbeat(&leases, 7)?;
    assert!(db.claim("other", 12, 5, 2)?.is_empty());
    assert_eq!(db.report()?["state"]["sent"], 2);
    assert!(other.heartbeat(&leases, 13).is_err());
    assert!(db.claim("other", 13, 5, 2)?.is_empty());
    assert!(other.heartbeat(&leases, 8).is_err());
    assert_eq!(db.report()?["state"]["unknown"], 2);
    assert_eq!(db.report()?["spent"], 2);
    assert_eq!(db.report()?["remaining"], 1);
    Ok(())
}

#[test]
fn obsolete_layouts_never_rewrite_leases_or_audit_records() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let damaged = tmp.path().join("damaged");
    std::fs::write(&damaged, "invalid database")?;
    assert!(Coordinator::require_schema(&Connection::open(&damaged)?).is_err());
    assert_eq!(std::fs::read(&damaged)?, b"invalid database");
    let path = tmp.path().join("legacy");
    let mut db = Coordinator::open(&path)?;
    db.plan(3, 2, 3, "a", "b")?;
    let old = db.claim("w", 0, 5, 2)?;
    db.dispatch(&old[..1], 1)?;
    drop(db);
    for (i, ddl) in [
        "ALTER TABLE job DROP COLUMN fence; ALTER TABLE job DROP COLUMN units",
        "DROP TRIGGER record_event_v2",
        "DROP TRIGGER freeze_event; DROP TRIGGER retain_event",
    ]
    .iter()
    .enumerate()
    {
        let copy = tmp.path().join(i.to_string());
        std::fs::copy(&path, &copy)?;
        Connection::open(&copy)?.execute_batch(ddl)?;
        let before = std::fs::read(&copy)?;
        assert!(Coordinator::open(&copy).is_err());
        assert_eq!(std::fs::read(&copy)?, before);
    }
    let mut db = Coordinator::open(&path)?;
    assert_eq!(db.report()?["remaining"], 1);
    db.cancel()?;
    assert!(db.heartbeat(&old, 2).is_err());
    assert_eq!(db.report()?["spent"], 1);
    assert_eq!(db.report()?["remaining"], 2);
    Ok(())
}

#[test]
fn fleet_missing_reply_is_unknown_before_ttl_and_does_not_block_sibling() -> Result<()> {
    for truncated in [true, false] {
        let tmp = tempfile::tempdir()?;
        let path = tmp.path().join("db");
        let mut db = Coordinator::open(&path)?;
        db.plan(3, 1, 3, "a", "b")?;
        let leases = db.claim("w", now(), 60, 1)?;
        let mut calls = 0;
        let result = db.execute_batch(&leases, |_, pulse| {
            calls += 1;
            pulse()?;
            if truncated {
                Ok(vec![])
            } else {
                anyhow::bail!("offline")
            }
        });
        assert!(result.is_err());
        assert_eq!(calls, 1);
        drop(db);
        let mut db = Coordinator::open(&path)?;
        assert_eq!(db.report()?["state"]["unknown"], 1);
        let sibling = db.claim("other", now(), 60, 1)?;
        assert_ne!(sibling[0].id, leases[0].id);
        let answers = db.execute_batch(&sibling, |batch, _| Ok(vec![batch[0].id]))?;
        assert_eq!(db.finish(&[(sibling[0].clone(), answers[0])], now())?, 1);
        assert!(db.reconcile((leases[0].clone(), leases[0].id))?);
        assert_eq!(db.report()?["spent"], 2);
    }
    Ok(())
}

#[test]
fn fleet_live_budget_snapshot_distinguishes_unsettled_dispatches() -> Result<()> {
    let mut db = Coordinator::open(Path::new(":memory:"))?;
    db.plan(5, 3, 5, "child", "parent")?;
    let batch = db.claim("a", 0, 5, 3)?;
    db.dispatch(&batch[..2], 1)?;
    db.finish(&[(batch[0].clone(), batch[0].id)], 2)?;
    assert_eq!(
        db.report()?["budget"],
        json!({"available":2,"reserved":1,"unconfirmed":1,"settled":1})
    );
    db.cancel()?;
    assert_eq!(
        db.report()?["budget"],
        json!({"available":3,"reserved":0,"unconfirmed":1,"settled":1})
    );
    Ok(())
}

#[test]
fn fleet_weighted_family_bills_once_and_never_uses_worker_prices() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("priced");
    let mut db = Coordinator::open(&path)?;
    assert!(
        db.plan_priced(3, 2, 11, ("child", 0), ("parent", 7))
            .is_err()
    );
    db.plan_priced(3, 2, 11, ("child", 2), ("parent", 7))?;
    let expired = db.claim("a", 0, 5, 2)?;
    let mut live = db.claim("b", 5, 5, 2)?;
    live[0].route = "free".into();
    let before = db.report()?;
    assert_eq!(before["budget"]["reserved"], 4);
    assert!(
        db.dispatch(&[live[0].clone(), expired[1].clone()], 6)
            .is_err()
    );
    assert_eq!(db.report()?, before);
    db.dispatch(&live, 6)?;
    assert_eq!(db.finish(&[(live[0].clone(), 2)], 7)?, 1);
    drop(db);
    let mut db = Coordinator::open(&path)?;
    assert!(db.claim("c", 10, 5, 1)?.is_empty());
    assert_eq!(
        db.report()?["budget"],
        json!({"available":7,"reserved":0,"unconfirmed":2,"settled":2})
    );
    assert!(db.reconcile((live[1].clone(), 3))?);
    assert!(!db.reconcile((live[1].clone(), 3))?);
    let parent = db.claim("c", 11, 5, 1)?;
    assert_eq!(db.report()?["budget"]["reserved"], 7);
    db.dispatch(&parent, 12)?;
    assert_eq!(db.finish(&[(parent[0].clone(), 6)], 13)?, 1);
    assert_eq!(
        db.report()?["budget"],
        json!({"available":0,"reserved":0,"unconfirmed":0,"settled":11})
    );
    Ok(())
}

#[test]
fn fleet_budget_exhaustion_skips_expensive_ready_parent_and_refunds_only_unsent() -> Result<()> {
    let mut db = Coordinator::open(Path::new(":memory:"))?;
    db.plan_priced(7, 4, 7, ("child", 2), ("parent", 8))?;
    let children = db.claim("w", 0, 5, 4)?;
    assert_eq!(children.len(), 3);
    db.dispatch(&children[..2], 1)?;
    assert_eq!(
        db.finish(&[(children[0].clone(), 4), (children[1].clone(), 5)], 2)?,
        2
    );
    assert!(db.claim("b", 3, 5, 1)?.is_empty());
    let lease = db.claim("b", 5, 5, 1)?;
    assert_eq!(lease[0].id, 6);
    db.cancel()?;
    db.cancel()?;
    assert_eq!(
        db.report()?["budget"],
        json!({"available":3,"reserved":0,"unconfirmed":0,"settled":4})
    );
    Ok(())
}

#[test]
fn fleet_priced_preflight_never_starts_workers_on_overflow_or_shortfall() -> Result<()> {
    for costs in [[10, 2, 7], [i64::MAX, i64::MAX, 1], [0, 0, 1]] {
        type Executor = fn(&[Lease], &mut dyn FnMut() -> Result<()>) -> Result<Vec<i64>>;
        assert!(simulate_priced::<_, Executor>(3, costs, |_| panic!("unexpected worker")).is_err());
    }
    let v = simulate_priced(3, [15, 2, 7], |_| {
        Ok(|batch: &[Lease], _: &mut dyn FnMut() -> Result<()>| {
            Ok(batch.iter().map(|l| l.input.iter().sum()).collect())
        })
    })?;
    assert_eq!(
        v["budget"],
        json!({"available":4,"reserved":0,"unconfirmed":0,"settled":11})
    );
    Ok(())
}

#[test]
fn fleet_capacity_intersects_device_tree_and_explicit_limits() -> Result<()> {
    for (leaves, limits, cpus, expected) in [
        (1, [4, 128], 8, (1, 1)),
        (1000, [4, 128], 0, (1, 32)),
        (1000, [4, 128], 2, (2, 64)),
        (1000, [4, 128], 128, (4, 128)),
        (1000, [2, 7], 8, (2, 7)),
        (5, [4, 1], 4, (1, 1)),
    ] {
        assert_eq!(capacity(leaves, limits, cpus)?, expected);
    }
    for limits in [[0, 1], [5, 1], [1, 0], [1, 129]] {
        type Executor = fn(&[Lease], &mut dyn FnMut() -> Result<()>) -> Result<Vec<i64>>;
        assert!(
            simulate_limited::<_, Executor>(5, [5, 1, 1], limits, |_| panic!("unexpected worker"))
                .is_err()
        );
    }
    let report = simulate_limited(129, [270, 1, 3], [2, 3], |id| {
        assert!(id < 2);
        Ok(|batch: &[Lease], _: &mut dyn FnMut() -> Result<()>| {
            assert!(batch.len() <= 3);
            Ok(batch.iter().map(|l| l.input.iter().sum()).collect())
        })
    })?;
    let c = &report["capacity"];
    assert_eq!(
        c["startup_slots"],
        pressure_slots(
            c["available_parallelism"].as_u64().unwrap() as usize,
            c["darwin_pressure"].as_i64().unwrap_or(1) as i32
        )
    );
    assert_eq!(report["capacity"]["leases_per_live_cpu"], 32);
    assert_eq!(report["limit"], 3);
    for phase in ["planned", "settled"] {
        let disk = &report["disk"][phase];
        let files = disk["files"].as_object().expect("SQLite snapshot missing");
        assert!(files["fleet.sqlite"].as_u64().unwrap() > 0);
        assert!(files["fleet.sqlite-wal"].as_u64().unwrap() > 0);
        assert!(files["fleet.sqlite-shm"].as_u64().unwrap() > 0);
        assert!(!files.contains_key("exams.sqlite"));
        assert_eq!(
            disk["file_bytes"],
            files.values().map(|n| n.as_u64().unwrap()).sum::<u64>()
        );
        #[cfg(unix)]
        assert!(disk["allocated_bytes"].as_u64().unwrap() > 0);
    }
    assert!(report["peak_leases"].as_i64().unwrap() <= 3);
    assert_eq!(
        report["budget"],
        json!({"settled":257,"reserved":0,"available":13,"unconfirmed":0})
    );
    Ok(())
}

#[test]
fn panel_disagreements_never_override_host_checks_or_replay() -> Result<()> {
    let [s, a] = exam_fixtures();
    let r = Model {
        key: "review".into(),
        model: "review".into(),
        ..a.clone()
    };
    let panel = [&s, &a, &r];
    let dir = tempfile::tempdir()?;
    let file = dir.path().join("exams");
    let trigger = Trigger::Periodic { period_seconds: 10 };
    let mut db = Exams::open(&file, 12, 1)?;
    let ticket = db.reserve(panel, trigger, 0, 1)?.unwrap();
    db.settle(ticket, Ok((42, false)))?;
    let score = db.score(&s.key, 1, &[])?;
    assert_eq!(score["samples"], 0);
    assert_eq!(score["incidents"]["reviewer"]["invalid_panel"], 1);
    let ticket = db.reserve(panel, trigger, 10, 1)?.unwrap();
    db.settle(ticket, Ok((41, true)))?;
    assert_eq!(
        db.run_round(panel, trigger, 20, 1, |who, _| Ok(if who.key == a.key {
            json!([2, 4])
        } else if who.key == s.key {
            json!(0)
        } else {
            json!(true)
        }))?,
        Some(Outcome::Fail)
    );
    drop(db);
    let mut db = Exams::open(&file, 120, 1)?;
    for t in [0, 10, 20] {
        assert!(
            db.run_round(panel, trigger, t, 1, |_, _| panic!("replay"))?
                .is_none()
        );
    }
    let score = db.score(&s.key, 1, &[])?;
    assert_eq!(
        score["incidents"]["reviewer"],
        json!({"invalid_panel":1,"false_accept":2})
    );
    assert_eq!(
        (score["samples"].as_u64(), score["quality"].as_u64()),
        (Some(2), Some(25))
    );
    assert_eq!(db.score(&r.key, 1, &[])?["samples"], 0);
    let ticket = db.reserve(panel, trigger, 30, 1)?.unwrap();
    db.settle(ticket, Ok((41, false)))?;
    assert_eq!(db.score(&s.key, 1, &[])?["incidents"], score["incidents"]);
    assert!(db.reserve(panel, trigger, 40, 1)?.is_none());
    Ok(())
}

#[test]
fn panel_fault_logging_failure_rolls_back_without_freeing_requests() -> Result<()> {
    let [s, a] = exam_fixtures();
    let r = Model {
        key: "review".into(),
        model: "review".into(),
        ..a.clone()
    };
    let panel = [&s, &a, &r];
    let dir = tempfile::tempdir()?;
    let file = dir.path().join("exams");
    let trigger = Trigger::Periodic { period_seconds: 10 };
    let mut db = Exams::open(&file, 15, 2)?;
    assert_eq!(
        db.run_round(panel, trigger, 0, 1, |who, _| {
            assert_ne!(who.key, r.key);
            Ok(if who.key == a.key {
                json!([2, 4])
            } else {
                json!("bad")
            })
        })?,
        Some(Outcome::Fail)
    );
    assert_eq!(
        db.run_round(panel, trigger, 10, 1, |_, _| Err(Outcome::Pass))?,
        Some(Outcome::Uncertain)
    );
    let before = db.score(&s.key, 1, &[])?;
    assert_eq!(before["samples"], 1);
    assert_eq!(before["incidents"], json!({"author":{"unknown":1}}));
    let t = db.reserve(panel, trigger, 20, 1)?.unwrap();
    assert!(db.settle(t, Err(Outcome::Fail)).is_err());
    let t = db.reserve(panel, trigger, 30, 1)?.unwrap();
    let sql = rusqlite::Connection::open(&file)?;
    sql.execute_batch("CREATE TRIGGER broken BEFORE INSERT ON exam_incident BEGIN SELECT RAISE(ABORT,'disk fault'); END;")?;
    assert!(db.settle(t, Ok((41, true))).is_err());
    drop(db);
    let mut db = Exams::open(&file, 15, 2)?;
    assert_eq!(db.score(&s.key, 1, &[])?, before);
    assert!(db.reserve(panel, trigger, 40, 1)?.is_none());
    assert_eq!(
        sql.query_row("SELECT remaining FROM limits", [], |row| row
            .get::<_, i64>(0))?,
        3
    );
    Ok(())
}

#[test]
fn replacement_does_not_repeat_unknown_work_or_restart_indefinitely() {
    use std::sync::{Arc, Mutex};
    for (count, expected) in [(7, vec![4, 5]), (1, vec![1])] {
        let dispatched = Arc::new(Mutex::new(Vec::new()));
        let starts = std::cell::Cell::new(0);
        let failure = simulate_limited(count, [count, 1, 1], [1, 1], |_| {
            starts.set(starts.get() + 1);
            let calls = dispatched.clone();
            Ok(move |batch: &[Lease], _: &mut dyn FnMut() -> Result<()>| {
                calls.lock().unwrap().push(batch[0].id);
                Ok(vec![])
            })
        })
        .unwrap_err();
        assert_eq!(*dispatched.lock().unwrap(), expected);
        assert_eq!(starts.get(), expected.len());
        assert!(format!("{failure:#}").contains(&format!("\"unconfirmed\":{}", expected.len())));
    }
}

#[test]
fn lost_authority_or_failed_quarantine_never_authorizes_replacement() -> Result<()> {
    for cancel in [true, false] {
        let tmp = tempfile::tempdir()?;
        let path = tmp.path().join("db");
        let mut db = Coordinator::open(&path)?;
        db.plan(3, 1, 3, "a", "b")?;
        let leases = db.claim("a", now(), 60, 1)?;
        let mut other = Coordinator::open(&path)?;
        let failure=db.execute_batch(&leases, |_,pulse| {
            if cancel {
                other.cancel()?;
                assert!(pulse().is_err());
                return Ok(vec![2]);
            }
            other.0.execute_batch("CREATE TRIGGER broken BEFORE UPDATE OF state ON job BEGIN SELECT RAISE(ABORT,'storage fault'); END;")?;
            anyhow::bail!("disconnect")
        }).unwrap_err();
        assert!(!failure.is::<LostReply>());
        let report = db.report()?;
        assert_eq!(
            report["budget"],
            json!({"available":2,"unconfirmed":1,"reserved":0,"settled":0})
        );
        assert_eq!(report["state"][if cancel { "unknown" } else { "sent" }], 1);
    }
    Ok(())
}

#[test]
fn verified_panel_swaps_actual_assignments_without_spending_task_budget() -> Result<()> {
    for (pattern, leaf, parent) in [(0, "exam-b", "exam-a"), (1, "exam-a", "exam-b")] {
        let report = simulate_evaluated(7, 63, pattern, |_| {
            Ok(move |batch: &[Lease], _: &mut dyn FnMut() -> Result<()>| {
                for job in batch {
                    assert_eq!(job.route, if job.id > 3 { leaf } else { parent });
                }
                Ok(batch.iter().map(|j| j.input.iter().sum()).collect())
            })
        })?;
        assert!(
            report["disk"]["settled"]["files"]["exams.sqlite"]
                .as_u64()
                .unwrap()
                > 0
        );
        let exam = &report["evaluation"];
        assert_eq!(exam["panel_calibration"], "synthetic");
        assert_eq!(exam["panel_min_wilson_95"], 0.90);
        assert_eq!(exam["requests"], 60);
        assert_eq!(exam["rounds"], 20);
        assert_eq!(exam["remaining"], 3);
        assert_eq!(report["budget"]["settled"], 7);
        for (role, winner, other) in [("leaf", leaf, parent), ("parent", parent, leaf)] {
            assert_eq!(exam[role]["selected"], winner);
            assert_eq!(exam[role]["profiles"][winner]["passed"], 5);
            assert_eq!(exam[role]["profiles"][other]["passed"], 1);
            assert!(exam[role]["reason"].as_str().unwrap().contains("Wilson"));
        }
    }
    type Executor = fn(&[Lease], &mut dyn FnMut() -> Result<()>) -> Result<Vec<i64>>;
    for (budget, pattern) in [(59, 0), (60, 2)] {
        assert!(
            simulate_evaluated::<_, Executor>(7, budget, pattern, |_| panic!("unexpected worker"))
                .is_err()
        );
    }
    assert!(simulate(7)?.get("evaluation").is_none());
    Ok(())
}

#[test]
fn window_backfills_only_safe_gaps_after_restart() -> Result<()> {
    let [s, a] = exam_fixtures();
    let r = Model {
        key: "review".into(),
        model: "review".into(),
        ..a.clone()
    };
    let panel = [&s, &a, &r];
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("window");
    let mut db = Exams::open(&path, 24, 2)?;
    for (time, width, count) in [(-1, 10, 1), (0, 0, 1), (0, 1, 0), (0, 1, 33)] {
        assert!(
            db.run_window(panel, time, width, count, 1, |_, _, _| panic!())
                .is_err()
        );
    }
    let held = db
        .reserve(panel, Trigger::Periodic { period_seconds: 10 }, 10, 1)?
        .unwrap();
    let sweep = db.run_window(panel, 49, 10, 4, 1, |cycle, m, _| {
        assert_eq!(m.key, a.key);
        Err(match cycle {
            4 => Outcome::RateLimited,
            3 => Outcome::Uncertain,
            2 => Outcome::Transport,
            _ => panic!(),
        })
    })?;
    assert_eq!(
        sweep,
        [
            (4, Outcome::RateLimited),
            (3, Outcome::Uncertain),
            (2, Outcome::Transport)
        ]
    );
    drop(db);
    let mut db = Exams::open(&path, 100, 8)?;
    let mut calls = Vec::new();
    let filled = db.run_window(panel, 49, 10, 32, 1, |cycle, m, input| {
        calls.push(cycle);
        assert!(input.get("cycle").is_none());
        Ok(if m.key == a.key {
            json!([1, 2])
        } else if m.key == s.key {
            json!(42)
        } else {
            json!(true)
        })
    })?;
    assert_eq!(calls, [4, 4, 4, 2, 2, 2, 0, 0, 0]);
    assert_eq!(
        filled,
        [(4, Outcome::Pass), (2, Outcome::Pass), (0, Outcome::Pass)]
    );
    assert!(
        db.run_window(panel, 49, 10, 5, 1, |_, _, _| panic!())?
            .is_empty()
    );
    db.settle(held, Ok((42, true)))?;
    assert_eq!(db.score(&s.key, 1, &[])?["verified"]["samples"], 4);
    assert_eq!(
        db.run_window(panel, 69, 10, 2, 1, |cycle, _, _| {
            assert_eq!(cycle, 6);
            Err(Outcome::ToolEnvironment)
        })?,
        [(6, Outcome::ToolEnvironment)]
    );
    assert!(
        db.run_window(panel, 69, 10, 2, 1, |_, _, _| panic!())?
            .is_empty()
    );
    Ok(())
}

#[test]
fn rejected_retry_is_atomic_fenced_and_bounded_across_restart() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("db");
    let mut db = Coordinator::open(&path)?;
    db.plan_priced(3, 2, 20, ("leaf", 2), ("parent", 7))?;
    let a = db.claim("a", 0, 10, 2)?;
    db.dispatch(&a, 1)?;
    assert_eq!(db.finish(&[(a[0].clone(), 99)], 2)?, 0);
    assert_eq!(db.retry_rejected(9)?, 0);
    db.claim("b", 10, 10, 1)?;
    assert_eq!(db.retry_rejected(9)?, 0);
    assert!(!db.reconcile((a[1].clone(), 99))?);
    let before = db.report()?;
    assert_eq!(db.retry_rejected(3)?, 0);
    // Shadow one table at a time to inject read faults without damaging the ledger.
    for table in ["job", "run"] {
        db.0.execute_batch(&format!("CREATE TEMP TABLE {table}(broken INTEGER)"))?;
        let error = db.retry_rejected(9).unwrap_err();
        assert!(error.to_string().contains("no such column"), "{error:#}");
        db.0.execute_batch(&format!("DROP TABLE temp.{table}"))?;
        assert_eq!(db.report()?, before);
        assert!(db.0.is_autocommit());
    }
    db.0.execute_batch("CREATE TRIGGER broken BEFORE UPDATE OF state ON job WHEN NEW.id=3 BEGIN SELECT RAISE(ABORT,'storage fault'); END;")?;
    assert!(db.retry_rejected(9).is_err());
    assert_eq!(db.report()?, before);
    db.0.execute_batch("DROP TRIGGER broken")?;
    db.0.execute_batch(
        "CREATE TRIGGER skip BEFORE UPDATE ON job WHEN NEW.id=3 BEGIN SELECT RAISE(IGNORE); END",
    )?;
    assert!(db.retry_rejected(9).is_err());
    assert_eq!(db.report()?, before);
    db.0.execute_batch("DROP TRIGGER skip")?;
    assert_eq!(db.retry_rejected(9)?, 4);
    assert_eq!(db.report()?["budget"], before["budget"]);
    let next = db.claim("b", 11, 10, 2)?;
    db.dispatch(&next, 12)?;
    assert_eq!(db.finish(&[(a[0].clone(), 2)], 13)?, 0);
    assert_eq!(
        db.finish(&[(next[0].clone(), 99), (next[1].clone(), 3)], 14)?,
        1
    );
    drop(db);
    let mut db = Coordinator::open(&path)?;
    assert_eq!(db.retry_rejected(5)?, 0);
    assert_eq!(db.report()?["budget"]["settled"], 8);
    assert_eq!(db.report()?["state"]["waiting"], 1);
    assert_eq!(db.history(2, 0)?["events"][3]["state"], "ready");
    Ok(())
}

#[test]
fn lost_retry_reply_keeps_first_charge_and_pending_cost() {
    let starts = std::cell::Cell::new(0);
    let failure = simulate_limited(1, [6, 2, 7], [1, 1], |_| {
        let first = starts.get() == 0;
        starts.set(starts.get() + 1);
        Ok(move |_: &[Lease], _: &mut dyn FnMut() -> Result<()>| {
            Ok(if first { vec![99] } else { vec![] })
        })
    })
    .unwrap_err();
    let detail = failure.to_string();
    assert_eq!(starts.get(), 2);
    for key in [
        "retry stopped",
        r#""settled":2"#,
        r#""unconfirmed":2"#,
        r#""available":2"#,
    ] {
        assert!(detail.contains(key), "{detail}");
    }
}

#[test]
fn fleet_explains_actual_deciding_metric_without_disclosing_candidates() -> Result<()> {
    let mut models = fixtures();
    let mut p = Policy {
        routing: true,
        requests: 1,
        concurrency: 1,
        micros: 5,
        allow: models.iter().map(|m| m.key.clone()).collect(),
        ..Default::default()
    };
    models[1].latency_ms = 80;
    for (strategy, metric) in [
        (Strategy::Economy, "quote"),
        (Strategy::Quality, "quality"),
        (Strategy::Speed, "latency"),
        (Strategy::Balanced, "combined score"),
        (Strategy::Local, "combined score"),
    ] {
        p.strategy = strategy;
        let (_, why) = choose(&p, &Need::default(), &models)?;
        assert!(
            why.contains(&format!("2 eligible · decided by {metric}")),
            "{why}"
        );
        assert!(!why.contains("mock-"));
    }
    p.strategy = Strategy::Economy;
    let check = |models: &[Model], expected: &str| -> Result<()> {
        let (_, why) = choose(&p, &Need::default(), models)?;
        assert!(why.contains(expected), "{why}");
        Ok(())
    };
    models[1].cost_micros = Some(1);
    check(&models, "tie-break: quality")?;
    models[1].reliability = 98;
    check(&models, "tie-break: reliability")?;
    models[1].reliability = 99;
    models[1].quality = 80;
    check(&models, "tie-break: latency")?;
    models[1].latency_ms = 10;
    check(&models, "tie-break: profile key")?;
    models[1].authorized = false;
    check(&models, "only eligible candidate")?;
    p.strategy = Strategy::Speed;
    models[1].authorized = true;
    models[1].cost_micros = Some(5);
    let (_, why) = choose(&p, &Need::default(), &models)?;
    assert!(why.contains("tie-break: quote"));
    Ok(())
}

#[test]
fn ignored_exam_writes_never_grant_a_call_or_release_a_hold() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("exams");
    let [s, a] = exam_fixtures();
    let r = Model {
        key: "r".into(),
        model: "r".into(),
        ..a.clone()
    };
    let panel = [&s, &a, &r];
    let trigger = Trigger::Periodic { period_seconds: 10 };
    let mut db = Exams::open(&path, 6, 1)?;
    let conn = Connection::open(&path)?;
    let snapshot = || {
        conn.query_row("SELECT remaining,(SELECT reserved FROM exam_usage),(SELECT count(*) FROM sample),(SELECT count(*) FROM exam_receipt) FROM limits WHERE id=1", [], |row| Ok([row.get::<_,i64>(0)?,row.get(1)?,row.get(2)?,row.get(3)?]))
    };
    let skip = |event: &str| {
        conn.execute_batch(&format!(
            "CREATE TRIGGER skip BEFORE {event} BEGIN SELECT RAISE(IGNORE); END"
        ))
    };
    for event in [
        "UPDATE ON limits",
        "INSERT ON exam_receipt",
        "UPDATE ON exam_usage",
    ] {
        skip(event)?;
        let mut calls = 0;
        let result = db.run_round(panel, trigger, 0, 1, |_, _| {
            calls += 1;
            Err(Outcome::Transport)
        });
        assert_eq!(calls, 0, "{event}");
        assert!(result.is_err());
        assert_eq!(snapshot()?, [6, 0, 0, 0]);
        if event == "UPDATE ON limits" {
            assert!(Exams::open(&path, 0, 1).is_err());
        }
        conn.execute_batch("DROP TRIGGER skip")?;
    }
    let ticket = db.reserve(panel, trigger, 0, 1)?.unwrap();
    skip("INSERT ON exam_incident")?;
    assert!(db.settle(ticket, Err(Outcome::Transport)).is_err());
    assert_eq!(snapshot()?, [3, 3, 1, 1]);
    conn.execute_batch("DROP TRIGGER skip")?;
    drop(db);
    let mut db = Exams::open(&path, 6, 1)?;
    assert!(db.reserve(panel, trigger, 0, 1)?.is_none());
    assert!(db.reserve(panel, trigger, 10, 1)?.is_none());
    assert_eq!(db.score(&s.key, 1, &[])?["incidents"], json!({}));
    assert_eq!(snapshot()?, [3, 3, 1, 1]);
    conn.execute_batch("DELETE FROM limits")?;
    assert!(Exams::open(&path, 100, 10).is_err());
    assert_eq!(
        conn.query_row("SELECT count(*) FROM limits", [], |r| r.get::<_, i64>(0))?,
        0
    );
    Ok(())
}

#[test]
fn skipped_fleet_writes_roll_back_budget_events_and_dependencies() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("queue");
    let mut db = Coordinator::open(&path)?;
    db.plan_priced(3, 2, 11, ("child", 2), ("parent", 7))?;
    let sql = Connection::open(&path)?;
    let skip = |event: &str| {
        sql.execute_batch(&format!(
            "CREATE TRIGGER skip BEFORE UPDATE ON {event} BEGIN SELECT RAISE(IGNORE); END"
        ))
    };
    let snapshot = |db: &Coordinator| -> Result<_> {
        Ok((
            db.report()?,
            sql.query_row("SELECT count(*) FROM event", [], |r| r.get::<_, usize>(0))?,
            sql.query_row("SELECT missing FROM job WHERE id=1", [], |r| {
                r.get::<_, usize>(0)
            })?,
        ))
    };
    let reset = || sql.execute_batch("DROP TRIGGER skip");
    let before = snapshot(&db)?;
    for event in ["run", "job WHEN NEW.id=3 AND NEW.state='leased'"] {
        skip(event)?;
        assert!(db.claim("a", 0, 10, 2).is_err(), "{event}");
        assert_eq!(snapshot(&db)?, before);
        reset()?;
    }
    let a = db.claim("a", 0, 10, 2)?;
    let held = snapshot(&db)?;
    for event in ["job WHEN NEW.id=3 AND NEW.state='ready'", "run"] {
        skip(event)?;
        assert!(db.claim("b", 10, 10, 2).is_err());
        assert_eq!(snapshot(&db)?, held);
        reset()?;
    }
    skip("run")?;
    assert!(db.dispatch(&a, 1).is_err());
    assert_eq!(snapshot(&db)?, held);
    reset()?;
    db.dispatch(&a[..1], 1)?;
    let mixed = snapshot(&db)?;
    for event in [
        "run",
        "job WHEN NEW.state='unknown'",
        "job WHEN NEW.id=3 AND NEW.state='cancelled'",
    ] {
        skip(event)?;
        assert!(db.cancel().is_err());
        assert_eq!(snapshot(&db)?, mixed);
        reset()?;
    }
    skip("job WHEN NEW.state='unknown'")?;
    assert!(db.claim("b", 10, 10, 2).is_err());
    assert_eq!(snapshot(&db)?, mixed);
    reset()?;
    db.dispatch(&a[1..], 2)?;
    let sent = snapshot(&db)?;
    let results = [(a[0].clone(), 2), (a[1].clone(), 3)];
    for event in [
        "job WHEN NEW.id=3 AND NEW.state='done'",
        "job WHEN NEW.id=1 AND NEW.state='ready'",
    ] {
        skip(event)?;
        assert!(db.finish(&results, 3).is_err());
        assert_eq!(snapshot(&db)?, sent);
        reset()?;
    }
    sql.execute_batch("CREATE TRIGGER broken BEFORE UPDATE ON job WHEN NEW.id=3 BEGIN SELECT RAISE(ABORT,'disk fault'); END")?;
    assert!(db.finish(&results, 3).is_err());
    assert_eq!(snapshot(&db)?, sent);
    sql.execute_batch("DROP TRIGGER broken")?;
    drop(db);
    let mut db = Coordinator::open(&path)?;
    assert_eq!(snapshot(&db)?, sent);
    assert_eq!(db.finish(&results, 4)?, 2);
    assert_eq!(db.finish(&results, 5)?, 0);
    assert_eq!(db.claim("p", 6, 10, 1)?[0].id, 1);
    db.cancel()?;
    db.cancel()?;
    assert_eq!(
        db.report()?["budget"],
        json!({"available":7,"reserved":0,"unconfirmed":0,"settled":4})
    );
    Ok(())
}

#[test]
fn fleet_disk_measurement_ignores_unrelated_files_and_rejects_nonfiles() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let dir = tmp.path();
    assert!(disk_snapshot(dir).is_err());
    std::fs::write(dir.join("fleet.sqlite"), b"abc")?;
    std::fs::write(dir.join("unrelated"), b"ignored")?;
    let snapshot = disk_snapshot(dir)?;
    assert_eq!(snapshot["files"], json!({"fleet.sqlite":3}));
    std::fs::create_dir(dir.join("exams.sqlite"))?;
    assert!(disk_snapshot(dir).is_err());
    assert_eq!(std::fs::read(dir.join("fleet.sqlite"))?, b"abc");
    Ok(())
}

#[test]
fn live_cpu_pressure_drains_without_revoking_or_regranting_budget() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("db");
    let mut a = Coordinator::open(&path)?;
    a.plan(257, 99, 150, "a", "b")?;
    let mut b = Coordinator::open(&path)?;
    let sent = a.claim_with_cpu("a", 0, 60, 40, || 4)?;
    assert_eq!(sent.len(), 40);
    a.dispatch(&sent, 1)?;
    let before = a.report()?;
    assert!(b.claim_with_cpu("b", 2, 60, 100, || 1)?.is_empty());
    assert_eq!(b.report()?, before);
    let results = sent
        .into_iter()
        .map(|l| {
            let v = l.id;
            (l, v)
        })
        .collect::<Vec<_>>();
    assert_eq!(a.finish(&results, 3)?, 40);
    assert_eq!(b.claim_with_cpu("b", 4, 60, 100, || 0)?.len(), 32);
    assert_eq!(a.claim_with_cpu("a", 5, 60, 100, || 2)?.len(), 32);
    assert_eq!(b.claim_with_cpu("b", 6, 60, 100, || usize::MAX)?.len(), 35);
    assert_eq!(
        a.report()?["budget"],
        json!({"available":11,"reserved":99,"settled":40,"unconfirmed":0})
    );
    assert_eq!(b.claim_with_cpu("b", 67, 60, 100, || 1)?.len(), 32);
    assert_eq!(
        a.report()?["budget"],
        json!({"available":78,"reserved":32,"settled":40,"unconfirmed":0})
    );
    Ok(())
}

#[test]
fn panel_requires_independent_evidence_before_reserving() -> Result<()> {
    let [subject, mut author] = fixtures();
    author.verified = Some((40, 40));
    let reviewer = Model {
        key: "review".into(),
        model: "review".into(),
        ..author.clone()
    };
    let mut db = Exams::open(Path::new(":memory:"), 3, 1)?;
    let trigger = Trigger::Periodic { period_seconds: 10 };
    let calls = std::cell::Cell::new(0);
    let dispatch = |m: &Model, _: Value| {
        calls.set(calls.get() + 1);
        Ok(match m.key.as_str() {
            "review" => json!(true),
            "mock-a" => json!(42),
            _ => json!([20, 22]),
        })
    };
    for (verified, age_cap) in [
        (None, None),
        (Some((1, 1)), None),
        (Some((0, 0)), None),
        (Some((41, 40)), None),
        (Some((39, 40)), None),
        (Some((40, 40)), Some(0.89)),
        (Some((40, 40)), Some(f64::NAN)),
    ] {
        for role in [1, 2] {
            let mut panel = [&subject, &author, &reviewer];
            let invalid = Model {
                verified,
                age_cap,
                ..panel[role].clone()
            };
            panel[role] = &invalid;
            let result = db.run_round(panel, trigger, 0, 1, dispatch);
            assert_eq!(calls.get(), 0, "{role} {verified:?} {age_cap:?}");
            assert!(result.is_err());
        }
    }
    assert_eq!(db.score(&subject.key, 1, &[])?["incidents"], json!({}));
    for quality in [89, 101] {
        let invalid = Model {
            quality,
            ..reviewer.clone()
        };
        assert!(
            db.run_round([&subject, &author, &invalid], trigger, 0, 1, dispatch)
                .is_err()
        );
    }
    assert_eq!(calls.get(), 0);
    author.age_cap = Some(0.90);
    assert_eq!(
        db.run_round([&subject, &author, &reviewer], trigger, 0, 1, dispatch)?,
        Some(Outcome::Pass)
    );
    assert_eq!(calls.get(), 3);
    assert_eq!(db.score(&subject.key, 1, &[])?["verified"]["passed"], 1);
    assert!(
        db.reserve([&subject, &author, &reviewer], trigger, 10, 1)?
            .is_none()
    );
    Ok(())
}

#[test]
fn memory_pressure_tightens_shared_leases_without_refunding_sent_work() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("db");
    let mut a = Coordinator::open(&path)?;
    a.plan(513, 99, 150, "a", "b")?;
    let mut b = Coordinator::open(&path)?;
    let claim = |db: &mut Coordinator, now, level| {
        db.claim_with_cpu("local", now, 60, 128, || pressure_slots(10, level))
    };
    let first = claim(&mut a, 0, 2)?;
    assert_eq!(first.len(), 64);
    a.dispatch(&first, 1)?;
    let before = a.report()?;
    for level in [4, 0, -1, 2] {
        assert!(claim(&mut b, 2, level)?.is_empty());
        assert_eq!(b.report()?, before);
    }
    assert_eq!(claim(&mut b, 3, 1)?.len(), 35);
    assert_eq!(
        a.report()?["budget"],
        json!({"available":51,"reserved":35,"settled":0,"unconfirmed":64})
    );
    // Expiry releases only unsent reservations, not the 64 unknown submissions.
    assert_eq!(claim(&mut b, 64, 4)?.len(), 32);
    assert_eq!(
        a.report()?["budget"],
        json!({"available":54,"reserved":32,"settled":0,"unconfirmed":64})
    );
    assert_eq!(claim(&mut a, 65, 1)?.len(), 54);
    assert_eq!(
        b.report()?["budget"],
        json!({"available":0,"reserved":86,"settled":0,"unconfirmed":64})
    );
    assert_eq!(pressure_slots(1, 2), 1);
    assert_eq!(pressure_slots(10, 0), 1);
    Ok(())
}

#[cfg(target_os = "macos")]
#[test]
fn invalid_pressure_samples_never_relax_concurrency() {
    assert_eq!(checked_pressure(-1, 4, 1), 0);
    assert_eq!(checked_pressure(0, 2, 1), 0);
    assert_eq!(checked_pressure(0, 4, 2), 2);
}

#[test]
fn claim_fills_open_slots_past_conflicts_and_unaffordable_rows_atomically() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("db");
    let mut a = Coordinator::open(&path)?;
    a.plan(15, 4, 9, "leaf", "review")?;
    let mut b = Coordinator::open(&path)?;
    // 8 and 9 conflict; after taking 8, 10 is too expensive. 11 and 12 fit.
    a.0.execute_batch(
        "UPDATE job SET resource=8 WHERE id=9;
        UPDATE job SET units=CASE id WHEN 8 THEN 5 WHEN 10 THEN 6 ELSE 1 END;
        CREATE TRIGGER skip_last BEFORE UPDATE OF state ON job WHEN NEW.id=12
        BEGIN SELECT RAISE(IGNORE); END;",
    )?;
    let before = b.report()?;
    assert!(a.claim("first", 0, 10, 3).is_err());
    assert_eq!(b.report()?, before);
    a.0.execute_batch("DROP TRIGGER skip_last")?;
    let first = a.claim("first", 0, 10, 3)?;
    assert_eq!(first.iter().map(|l| l.id).collect::<Vec<_>>(), [8, 11, 12]);
    assert!(first.iter().all(|l| l.attempt() == 1));
    let second = b.claim("second", 1, 10, 3)?;
    assert_eq!(second.iter().map(|l| l.id).collect::<Vec<_>>(), [13]);
    assert!(a.claim("third", 2, 10, 3)?.is_empty());
    assert_eq!(
        a.report()?["budget"],
        json!({"available":1,"reserved":8,"settled":0,"unconfirmed":0})
    );
    a.dispatch(&first, 3)?;
    let recovered = b.claim("second", 12, 10, 3)?;
    assert_eq!(recovered.iter().map(|l| l.id).collect::<Vec<_>>(), [13, 14]);
    assert_eq!(
        a.report()?["budget"],
        json!({"available":0,"reserved":2,"settled":0,"unconfirmed":7})
    );
    Ok(())
}

#[test]
fn audit_insert_failure_blocks_dispatch_and_dependency_release_after_reopen() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("audit");
    let mut db = Coordinator::open(&path)?;
    db.plan_priced(3, 2, 11, ("child", 2), ("parent", 7))?;
    let batch = db.claim("local", 0, 10, 2)?;
    let held = db.report()?;
    let audit = db.history(2, 0)?;
    drop(db);
    let mut db = Coordinator::open(&path)?;
    let reader = Coordinator::open(&path)?;
    let skip = |state: &str| {
        reader.0.execute_batch(&format!("CREATE TRIGGER skip BEFORE INSERT ON event WHEN NEW.agent=3 AND NEW.state='{state}' BEGIN SELECT RAISE(IGNORE); END;"))
    };
    let reset = || reader.0.execute_batch("DROP TRIGGER skip");
    skip("sent")?;
    assert!(db.dispatch(&batch, 1).is_err());
    assert_eq!(reader.report()?, held);
    assert_eq!(reader.history(2, 0)?, audit);
    reset()?;
    db.dispatch(&batch, 1)?;
    let sent = reader.report()?;
    skip("done")?;
    let results = [(batch[0].clone(), 2), (batch[1].clone(), 3)];
    assert!(db.finish(&results, 2).is_err());
    assert_eq!(reader.report()?, sent);
    assert_eq!(reader.history(2, 0)?["events"].as_array().unwrap().len(), 2);
    reset()?;
    skip("unknown")?;
    assert!(db.claim("other", 11, 5, 2).is_err());
    assert_eq!(reader.report()?, sent);
    reset()?;
    assert!(db.claim("other", 11, 5, 2)?.is_empty());
    assert_eq!(db.report()?["budget"]["unconfirmed"], 4);
    for result in results {
        assert!(db.reconcile(result)?);
    }
    assert_eq!(db.claim("review", 12, 5, 2)?[0].id, 1);
    assert_eq!(reader.history(3, 0)?["events"].as_array().unwrap().len(), 4);
    Ok(())
}

#[test]
fn new_plan_never_grants_a_lease_without_its_history() -> Result<()> {
    let mut db = Coordinator::open(Path::new(":memory:"))?;
    db.plan(3, 2, 3, "a", "b")?;
    let before = db.report()?;
    db.0.execute_batch("CREATE TRIGGER skip BEFORE INSERT ON event WHEN NEW.agent=3 BEGIN SELECT RAISE(IGNORE); END;")?;
    assert!(db.claim("local", 0, 5, 2).is_err());
    assert_eq!(db.report()?, before);
    assert_eq!(db.history(2, 0)?["events"], json!([]));
    db.0.execute_batch("DROP TRIGGER skip")?;
    let batch = db.claim("local", 0, 5, 2)?;
    assert_eq!(batch.len(), 2);
    assert!(batch.iter().all(|l| l.attempt() == 1));
    Ok(())
}

#[test]
fn missing_audit_table_prevents_restart_without_recreating_empty_history() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("broken");
    let mut db = Coordinator::open(&path)?;
    db.plan(1, 1, 1, "a", "b")?;
    let batch = db.claim("a", 0, 10, 1)?;
    db.dispatch(&batch, 1)?;
    db.0.execute_batch("DROP TABLE event")?;
    drop(db);
    assert!(
        Coordinator::open(&path)
            .err()
            .unwrap()
            .to_string()
            .contains("missing fleet audit table")
    );
    let raw = Connection::open(&path)?;
    assert!(raw.prepare("SELECT * FROM event").is_err());
    assert_eq!(
        raw.query_row("SELECT state FROM job", [], |r| r.get::<_, String>(0))?,
        "sent"
    );
    Ok(())
}

#[test]
fn shared_plan_and_worker_events_survive_replace_and_reopen() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("immutable");
    let mut db = Coordinator::open(&path)?;
    db.plan(3, 2, 3, "a", "b")?;
    let batch = db.claim("first", 0, 10, 2)?;
    db.dispatch(&batch, 1)?;
    let held = db.report()?;
    let original = db.history(2, 0)?;
    for reopen in [false, true] {
        if reopen {
            drop(db);
            db = Coordinator::open(&path)?;
        }
        let reader = Coordinator::open(&path)?;
        for sql in [
            "REPLACE INTO brief VALUES(1,'sum-v1',42)",
            "DELETE FROM brief",
            "UPDATE event SET worker='changed'",
            "DELETE FROM event",
            "REPLACE INTO event(seq,agent,epoch,state) VALUES(1,2,99,'done')",
            "REPLACE INTO event(agent,epoch,state) VALUES(2,1,'sent')",
        ] {
            assert!(db.0.execute(sql, []).is_err(), "{sql}");
            assert_eq!(reader.history(2, 0)?, original);
            assert_eq!(reader.report()?, held);
        }
    }
    assert_eq!(
        db.finish(&[(batch[0].clone(), 2), (batch[1].clone(), 3)], 2)?,
        2
    );
    assert_eq!(db.history(2, 0)?["events"][2]["state"], "done");
    assert_eq!(db.claim("parent", 3, 10, 1)?[0].id, 1);
    Ok(())
}

#[test]
fn rejected_limits_never_start_workers_or_mutate_a_lease() -> Result<()> {
    type Executor = fn(&[Lease], Pulse<'_>) -> Result<Vec<i64>>;
    for (count, costs) in [(0, [1, 1, 1]), (1, [1, 1, 0])] {
        assert!(
            simulate_priced::<_, Executor>(count, costs, |_| panic!("unexpected worker")).is_err()
        );
    }
    let mut db = Coordinator::open(Path::new(":memory:"))?;
    for (count, cap, budget) in [(1_000_001, 1, 1), (1, 513, 1), (1, 1, -1)] {
        assert!(db.plan(count, cap, budget, "a", "b").is_err());
    }
    db.plan(1, 1, 1, "a", "b")?;
    let before = db.report()?;
    let worker = "w".repeat(129);
    for (name, now, ttl, limit) in [
        ("", 0, 1, 1),
        (worker.as_str(), 0, 1, 1),
        ("w", -1, 1, 1),
        ("w", 0, 0, 1),
        ("w", 0, 1, 0),
        ("w", i64::MAX, 1, 1),
    ] {
        assert!(db.claim(name, now, ttl, limit).is_err());
        assert_eq!(db.report()?, before);
    }
    let batch = db.claim(&worker[..128], 0, 2, 1)?;
    let held = db.report()?;
    let history = db.history(1, 0)?;
    assert!(db.history(0, 0).is_err());
    assert!(db.history(1, -1).is_err());
    assert!(db.heartbeat(&batch, -1).is_err());
    assert_eq!(db.report()?, held);
    assert_eq!(db.history(1, 0)?, history);
    db.dispatch(&batch, 1)?;
    assert_eq!(db.finish(&[(batch[0].clone(), 1)], 1)?, 1);
    assert_eq!(db.report()?["budget"]["settled"], 1);
    Ok(())
}

#[test]
fn invalid_exam_inputs_preserve_the_only_panel_reservation() -> Result<()> {
    let path = Path::new(":memory:");
    assert!(Exams::open(path, -1, 1).is_err());
    assert!(Exams::open(path, 3, 0).is_err());
    let mut db = Exams::open(path, 3, 1)?;
    let [subject, author] = exam_fixtures();
    let reviewer = Model {
        key: "review".into(),
        model: "review".into(),
        ..author.clone()
    };
    let panel = [&subject, &author, &reviewer];
    let id = "x".repeat(129);
    for (request_id, now, difficulty) in
        [("", 0, 1), (id.as_str(), 0, 1), ("x", -1, 1), ("x", 0, 4)]
    {
        assert!(
            db.reserve(panel, Trigger::Manual { request_id }, now, difficulty)
                .is_err()
        );
    }
    let trigger = Trigger::Manual {
        request_id: &id[..128],
    };
    let mut invalid: [Model; 5] = std::array::from_fn(|_| reviewer.clone());
    invalid[0].fresh = false;
    invalid[1].authorized = false;
    invalid[2].generation.clear();
    invalid[3].key.clear();
    invalid[4].model.clear();
    for judge in invalid {
        assert!(
            db.reserve([&subject, &author, &judge], trigger, 0, 1)
                .is_err()
        );
    }
    let ticket = db.reserve(panel, trigger, 0, 1)?.unwrap();
    assert_eq!(ticket.participants(), ("mock-a", "mock-b", "review"));
    db.settle(ticket, Ok((42, true)))?;
    assert_eq!(db.score(&subject.key, 1, &[])?["verified"]["passed"], 1);
    assert!(
        db.reserve(panel, Trigger::Manual { request_id: "next" }, 1, 1)?
            .is_none()
    );
    Ok(())
}
