#![cfg(feature = "native")]

mod support;

#[cfg(all(unix, feature = "bundled"))]
mod fleet_maintenance {
    use super::*;
    mod host;
}

use anyhow::{Result, ensure};
use i_services::fleet::{graph::Graph, ledger};
use serde_json::{Value, json};
use std::{fs, path::Path, process::Command};

fn cli(root: &Path, args: &[&str]) -> Result<Value> {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_i"));
    support::isolate(&mut cmd, root);
    let result = cmd.current_dir(root).arg("--fleet").args(args).output()?;
    ensure!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    Ok(serde_json::from_slice(&result.stdout)?)
}

fn init(root: &Path, tasks: Value) -> Result<()> {
    let dir = root.join(".app/config");
    fs::create_dir_all(&dir)?;
    fs::write(
        dir.join("fleet.json"),
        json!({
            "global":{"collaboration":true,"requests":1000,"concurrency":2},
            "models":{},"min_quality":0,"min_reliability":0,"context_tokens":8192
        })
        .to_string(),
    )?;
    fs::write(
        root.join("plan.json"),
        json!({
            "version":1,"budget":tasks.as_array().unwrap().len(),"concurrency":2,"tasks":tasks
        })
        .to_string(),
    )?;
    cli(root, &["init", "sample", "plan.json"])?;
    Ok(())
}

#[test]
fn reconcile_inspects_without_writes_and_repairs_only_authorized_local_unknowns() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    init(
        root,
        json!([
            {"op":"agent","id":1,"instruction":"private"},
            {"op":"count","id":2,"instruction":"a","input":"aa"},
            {"op":"sum","id":3,"depends_on":[2]}
        ]),
    )?;
    let store = support::store(root);
    let path = store.join("fleets/sample.sqlite");
    let mut graph = Graph::open(&path)?;
    let ticket = graph.pull("manual")?.unwrap()["ticket"].clone();
    let revoked = std::cell::Cell::new(false);
    assert!(
        graph
            .drain(
                "lost",
                1,
                || {
                    ensure!(!revoked.get(), "revoked");
                    Ok(())
                },
                |_, _| {
                    revoked.set(true);
                    Ok(vec![2])
                }
            )
            .is_err()
    );
    let before = graph.status()?;
    assert_eq!(before["state"], json!({"unknown":1,"waiting":1,"sent":1}));
    drop(graph);
    let limits = ledger::Limits {
        requests: 10,
        micros: 100,
        tokens: 100,
        concurrency: 2,
    };
    let _hold = ledger::reserve(
        &store,
        &ledger::Config {
            workspace: limits,
            turn: limits,
            goal: limits,
            graph: limits,
            reserve_requests: 1,
            reserve_micros: 1,
            reserve_tokens: 1,
            expires_at: u64::MAX,
        },
        ledger::Scope {
            goal: None,
            turn: "one",
            graph: "sample",
        },
        "private-id",
        8,
        10,
    )?;
    let file = fs::read(&path)?;
    let report = cli(root, &["reconcile", "sample"])?;
    assert_eq!(file, fs::read(&path)?);
    assert_eq!(report["receipts"]["in_flight"], 1);
    assert_eq!(report["receipts"]["recoverable"], 1);
    assert_eq!(report["ledger"]["pending_micros"], 8);
    assert!(!report.to_string().contains("private"));
    assert!(
        !report
            .to_string()
            .contains(ticket["fence"].as_str().unwrap())
    );
    assert_eq!(cli(root, &["status", "sample"])?, before);
    let policy = root.join(".app/config/fleet.json");
    let config = fs::read(&policy)?;
    fs::remove_file(&policy)?;
    assert!(cli(root, &["reconcile", "sample", "apply"]).is_err());
    assert_eq!(cli(root, &["reconcile", "sample"])?, report);
    fs::write(policy, config)?;
    for recovered in [1, 0] {
        let report = cli(root, &["reconcile", "sample", "apply"])?;
        assert_eq!(report["recovered"], recovered);
        assert_eq!(report["ledger"]["pending_micros"], 8);
        assert_eq!(report["state"], json!({"done":1,"ready":1,"sent":1}));
        assert_eq!(report["spent"], before["spent"]);
        assert_eq!(report["remaining"], before["remaining"]);
    }
    let mut graph = Graph::open(&path)?;
    assert_eq!(graph.page(1)?[0]["result"], 2);
    graph.submit(serde_json::from_value(ticket)?, "late", true)?;
    assert_eq!(graph.status()?["state"]["review"], 1);
    Ok(())
}

#[test]
fn detached_runner_stops_takes_over_and_wakes_without_reissuing_a_sent_attempt() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    init(
        root,
        json!([
            {"op":"count","id":1,"instruction":"a","input":"aa"},
            {"op":"sum","id":2,"depends_on":[1]}
        ]),
    )?;
    let path = support::store(root).join("fleets/sample.sqlite");
    let mut graph = Graph::open(&path)?;
    let wait = |phase: &str| -> Result<Value> {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
        loop {
            let report = Graph::open(&path)?.status()?;
            if report["runner"]["state"] == phase {
                return Ok(report);
            }
            ensure!(
                std::time::Instant::now() < deadline,
                "waiting for {phase}: {report}"
            );
            std::thread::sleep(std::time::Duration::from_millis(30));
        }
    };
    let run = |action| cli(root, &[action, "sample"]);
    assert!(run("resume").is_err());
    let mut first = true;
    let result = graph.drain(
        "original",
        1,
        || Ok(()),
        |_, _| {
            assert!(first);
            first = false;
            run("start")?;
            assert_eq!(wait("sleeping")?["runner"]["generation"], 1);
            assert!(run("start").is_err());
            assert!(run("run").is_err());
            run("takeover")?;
            assert_eq!(wait("sleeping")?["runner"]["generation"], 2);
            let policy = root.join(".app/config/fleet.json");
            let config = fs::read(&policy)?;
            fs::remove_file(&policy)?;
            assert_eq!(run("stop")?["runner"]["state"], "stopped");
            assert!(run("resume").is_err());
            fs::write(policy, config)?;
            run("resume")?;
            assert_eq!(wait("sleeping")?["runner"]["generation"], 3);
            Ok(vec![2])
        },
    );
    // The original owner can settle its paid attempt but cannot dispatch the sum.
    if let Err(err) = result {
        ensure!(format!("{err:#}").contains("runner"), "{err:#}");
    }
    let report = wait("finished")?;
    assert_eq!(report["spent"], 2);
    assert_eq!(report["complete"], true);
    assert_eq!(graph.page(1)?[0]["result"], 2);
    assert_eq!(graph.page(0)?[0]["epoch"], 1);
    assert!(run("takeover").is_err());
    assert!(run("start").is_err());
    assert!(run("stop").is_err());
    assert_eq!(run("status")?["runner"], report["runner"]);
    assert_eq!(run("status")?["budget"], report["budget"]);
    Ok(())
}
