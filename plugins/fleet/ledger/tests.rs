use super::*;
use std::{env, fs, process::Command, time::Instant};

const SCOPE: Scope<'_> = Scope {
    goal: Some("goal"),
    turn: "turn",
    graph: "graph",
};

fn grant() -> Config {
    let limits = Limits {
        requests: 9,
        micros: 100,
        tokens: 200,
        concurrency: 2,
    };
    Config {
        workspace: limits,
        goal: limits,
        turn: limits,
        graph: limits,
        reserve_requests: 1,
        reserve_micros: 10,
        reserve_tokens: 20,
        expires_at: std::time::UNIX_EPOCH.elapsed().unwrap().as_secs() + 600,
    }
}

fn balances(store: &Path) -> Result<Vec<[u64; 4]>> {
    let db = open(&ledger_path(store)?, false)?;
    let mut stmt =
        db.prepare("SELECT requests,micros,tokens,active FROM balance ORDER BY level,id")?;
    let rows = stmt.query_map([], |r| Ok([r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?]))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

#[cfg(unix)]
#[test]
fn ledger_does_not_follow_even_an_in_store_symlink() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let dir = tmp.path();
    let other = dir.join("other");
    fs::write(&other, [])?;
    std::os::unix::fs::symlink(&other, ledger_path(dir)?)?;
    assert!(reserve(dir, &grant(), SCOPE, "id", 1, 1).is_err());
    assert_eq!(fs::metadata(other)?.len(), 0);
    Ok(())
}

#[test]
fn each_scope_can_reject_without_spending_an_ancestor_or_burning_the_id() -> Result<()> {
    for level in ["workspace", "goal", "turn", "graph"] {
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path();
        let mut c = grant();
        let cap = match level {
            "workspace" => &mut c.workspace,
            "goal" => &mut c.goal,
            "turn" => &mut c.turn,
            _ => &mut c.graph,
        };
        cap.requests = 2;
        reserve(dir, &c, SCOPE, "first", 10, 20)?.settle(5, 6)?;
        let err = reserve(dir, &c, SCOPE, "retry", 10, 20).unwrap_err();
        assert_eq!(err.to_string(), format!("fleet {level} budget exhausted"));
        assert_eq!(balances(dir)?, [[1, 5, 6, 0]; 4]);
        let other = Scope {
            goal: None,
            turn: "turn2",
            graph: "graph2",
        };
        if level == "workspace" {
            assert!(reserve(dir, &c, other, "retry", 10, 20).is_err());
            assert_eq!(balances(dir)?, [[1, 5, 6, 0]; 4]);
        } else {
            reserve(dir, &c, other, "retry", 10, 20)?.settle(4, 5)?;
            let rows = balances(dir)?;
            assert_eq!(rows.len(), 6);
            assert_eq!(rows.last(), Some(&[2, 9, 11, 0]));
        }
    }
    Ok(())
}

#[test]
fn reconciliation_refuses_unreadable_or_contended_storage() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let dir = tmp.path();
    let path = ledger_path(dir)?;
    fs::create_dir(&path)?;
    assert!(reconcile_usage(dir, "graph", true).is_err());
    fs::remove_dir(&path)?;
    fs::write(&path, "not a ledger")?;
    assert!(reconcile_usage(dir, "graph", false).is_err());
    assert_eq!(fs::read(&path)?, b"not a ledger");
    fs::remove_file(&path)?;
    let t = reserve(dir, &grant(), SCOPE, "recorded", 10, 20)?;
    t.settle(5, 6)?;
    let db = open(&path, false)?;
    db.execute_batch("BEGIN IMMEDIATE")?;
    assert!(reconcile_usage(dir, "graph", true).is_err());
    db.execute_batch("ROLLBACK")?;
    assert_eq!(balances(dir)?, [[1, 5, 6, 0]; 4]);
    Ok(())
}

#[test]
fn interrupted_post_requires_an_exact_original_receipt() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let dir = tmp.path();
    assert_eq!(reconcile_usage(dir, "graph", false)?, 0);
    let t = reserve(dir, &grant(), SCOPE, "recorded", 10, 20)?;
    let home = dir.join("fleets");
    std::fs::create_dir(&home)?;
    use crate::fleet::graph::Graph;
    Graph::create(
        &home.join("graph.sqlite"),
        serde_json::from_value(serde_json::json!({"version":1,"concurrency":1,"budget":1,
        "tasks":[{"id":1,"op":"agent","instruction":"inspect"}]}))?,
        &serde_json::json!({"delegate":true}),
    )?;
    let _missing = reserve(dir, &grant(), SCOPE, "unknown", 12, 20)?;
    assert_eq!(reconcile_usage(dir, "graph", true)?, 0);
    let path = ledger_path(dir)?;
    let db = open(&path, false)?;
    db.execute_batch("CREATE TRIGGER broken BEFORE UPDATE ON balance WHEN OLD.level='turn' BEGIN SELECT RAISE(ABORT,'disk full'); END;")?;
    assert!(t.settle(5, 6).is_err());
    assert!(t.settle(1, 1).is_err());
    assert!(reconcile_usage(dir, "graph", true).is_err());
    assert_eq!(balances(dir)?, [[2, 22, 40, 2]; 4]);
    db.execute_batch("DROP TRIGGER broken")?;
    let before = fs::read(&path)?;
    assert_eq!(reconcile_usage(dir, "graph", false)?, 1);
    let report = Graph::reconciliation(dir, "graph")?;
    assert_eq!(report["ledger"]["recoverable"], 1);
    assert!(
        report["next"]
            .to_string()
            .contains("reconcile graph receipts")
    );
    assert_eq!(fs::read(&path)?, before);
    assert_eq!(reconcile_usage(dir, "other", true)?, 0);
    assert_eq!(reconcile_usage(dir, "graph", true)?, 1);
    assert_eq!(reconcile_usage(dir, "graph", true)?, 0);
    t.settle(5, 6)?;
    assert!(t.settle(9, 8).is_err());
    assert_eq!(balances(dir)?, [[2, 17, 26, 1]; 4]);
    Ok(())
}

#[test]
fn receipts_are_idempotent_out_of_order_and_charge_overruns() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let dir = tmp.path();
    let c = grant();
    let first = reserve(dir, &c, SCOPE, "first", 10, 10)?;
    let second = reserve(dir, &c, SCOPE, "second", 70, 160)?;
    assert!(reserve(dir, &c, SCOPE, "third", 1, 1).is_err());
    assert_eq!(balances(dir)?, [[2, 80, 170, 2]; 4]);
    second.settle(5, 9)?;
    second.settle(5, 9)?;
    assert!(second.settle(5, 8).is_err());
    assert!(reserve(dir, &c, SCOPE, "second", 1, 1).is_err());
    assert_eq!(balances(dir)?, [[2, 15, 19, 1]; 4]);
    assert!(reserve(dir, &c, SCOPE, "third", 76, 161).is_err());
    assert!(reserve(dir, &c, SCOPE, "third", 75, 162).is_err());
    let third = reserve(dir, &c, SCOPE, "third", 75, 161)?;
    first.settle(11, 12)?;
    drop(third); // A lost response must still count in every scope.
    assert_eq!(balances(dir)?, [[3, 91, 182, 1]; 4]);
    assert!(reserve(dir, &c, SCOPE, "fourth", 1, 1).is_err());
    Ok(())
}

#[test]
fn read_only_totals_exclude_other_graphs_and_do_not_create_state() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let dir = tmp.path();
    assert_eq!(totals(dir, "graph")?, None);
    assert_eq!(fs::read_dir(dir)?.count(), 0);
    fs::write(ledger_path(dir)?, [])?;
    assert_eq!(totals(dir, "graph")?, None);
    let c = grant();
    reserve(
        dir,
        &c,
        Scope {
            graph: "private",
            ..SCOPE
        },
        "x",
        20,
        20,
    )?
    .settle(16, 20)?;
    assert_eq!(totals(dir, "graph")?, None);
    reserve(dir, &c, SCOPE, "first", 30, 40)?.settle(19, 39)?;
    let pending = reserve(dir, &c, SCOPE, "second", 25, 50)?;
    let before = fs::read(ledger_path(dir)?)?;
    assert_eq!(
        totals(dir, "graph")?,
        Some(Totals {
            requests: 2,
            confirmed_micros: 19,
            pending: 1,
            pending_micros: 25,
        })
    );
    assert_eq!(fs::read(ledger_path(dir)?)?, before);
    pending.settle(0, 0)?;
    assert_eq!(
        totals(dir, "graph")?,
        Some(Totals {
            requests: 2,
            confirmed_micros: 19,
            pending: 0,
            pending_micros: 0,
        })
    );
    Ok(())
}

#[test]
fn invalid_limits_expiry_and_integer_overflow_fail_closed() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let dir = tmp.path();
    let mut c = grant();
    c.expires_at = 0;
    assert!(c.validate().is_err());
    c = grant();
    c.reserve_requests = 0;
    assert!(c.validate().is_err());
    c = grant();
    c.reserve_micros = 0;
    assert!(c.validate().is_err());
    c = grant();
    c.goal.requests = c.reserve_requests;
    assert!(c.validate().is_err());
    c = grant();
    c.graph.micros = c.reserve_micros;
    assert!(c.validate().is_err());
    c = grant();
    c.reserve_tokens = 0;
    assert!(c.validate().is_err());
    c = grant();
    c.workspace.concurrency = 0;
    assert!(c.validate().is_err());
    c = grant();
    c.turn.tokens = c.reserve_tokens;
    assert!(c.validate().is_err());
    c = grant();
    c.graph.micros = u64::MAX;
    assert!(c.validate().is_err());
    c = grant();
    for (id, cost, tokens) in [("", 1, 1), ("id", 0, 1), ("id", 1, 0)] {
        assert!(reserve(dir, &c, SCOPE, id, cost, tokens).is_err());
    }
    assert_eq!(fs::read_dir(dir)?.count(), 0);
    let ticket = reserve(dir, &c, SCOPE, "open", 2, 2)?;
    c.expires_at = 1;
    assert!(
        reserve(dir, &c, SCOPE, "late", 1, 1)
            .unwrap_err()
            .to_string()
            .contains("expired")
    );
    ticket.settle(1, 1)?;
    c = grant();
    assert!(reserve(dir, &c, SCOPE, "big", u64::MAX, 1).is_err());
    assert!(reserve(dir, &c, SCOPE, "big", i64::MAX as u64, 1).is_err());
    assert_eq!(balances(dir)?, [[1, 1, 1, 0]; 4]);
    Ok(())
}

#[test]
fn failed_final_balance_write_rolls_back_receipt_and_all_earlier_writes() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let dir = tmp.path();
    let ticket = reserve(dir, &grant(), SCOPE, "open", 10, 20)?;
    let db = open(&ticket.path, false)?;
    db.execute_batch(
        "CREATE TRIGGER blocked BEFORE UPDATE ON balance
        WHEN OLD.level='graph' BEGIN SELECT RAISE(IGNORE); END;",
    )?;
    assert!(ticket.settle(1, 2).is_err());
    assert_eq!(balances(dir)?, [[1, 10, 20, 1]; 4]);
    db.execute_batch("DROP TRIGGER blocked")?;
    assert!(ticket.settle(3, 4).is_err());
    assert_eq!(balances(dir)?, [[1, 10, 20, 1]; 4]);
    ticket.settle(1, 2)?;
    assert_eq!(balances(dir)?, [[1, 1, 2, 0]; 4]);
    Ok(())
}

fn wait_for(marker: &Path) -> Result<()> {
    let start = Instant::now();
    while !marker.exists() {
        ensure!(
            start.elapsed() < Duration::from_secs(15),
            "ledger barrier timeout"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    Ok(())
}

#[test]
fn two_processes_one_dispatch_and_no_replay_after_abrupt_exit() -> Result<()> {
    const STORE: &str = "I_TEST_FLEET_LEDGER_STORE";
    const ID: &str = "I_TEST_FLEET_LEDGER_ID";
    let mut c = grant();
    c.workspace.requests = 2;
    if let Some(dir) = env::var_os(STORE) {
        let dir = Path::new(&dir);
        let id = env::var(ID)?;
        fs::write(dir.join(&id), "ready")?;
        wait_for(&dir.join("go"))?;
        let scope = Scope {
            graph: &id,
            ..SCOPE
        };
        match reserve(dir, &c, scope, &id, 10, 20) {
            Ok(_ticket) => {
                fs::write(dir.join("sent"), id)?;
                std::process::exit(42);
            }
            Err(error) => assert_eq!(error.to_string(), "fleet workspace budget exhausted"),
        }
        return Ok(());
    }
    let tmp = tempfile::tempdir()?;
    let dir = tmp.path();
    let spawn = |id| {
        Command::new(env::current_exe()?)
            .arg("two_processes_one_dispatch_and_no_replay_after_abrupt_exit")
            .env(STORE, dir)
            .env(ID, id)
            .spawn()
    };
    let mut a = spawn("a")?;
    let mut b = spawn("b")?;
    wait_for(&dir.join("a"))?;
    wait_for(&dir.join("b"))?;
    fs::write(dir.join("go"), "go")?;
    let mut codes = [a.wait()?.code(), b.wait()?.code()];
    codes.sort();
    assert_eq!(codes, [Some(0), Some(42)]);
    let sent = fs::read_to_string(dir.join("sent"))?;
    assert!(reserve(dir, &c, SCOPE, "another", 1, 1).is_err());
    let err = reserve(dir, &grant(), SCOPE, &sent, 1, 1).unwrap_err();
    assert_eq!(err.to_string(), "duplicate fleet budget request");
    assert_eq!(balances(dir)?, [[1, 10, 20, 1]; 4]);
    Ok(())
}
