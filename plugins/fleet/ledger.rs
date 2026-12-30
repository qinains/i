//! One child-request ledger per host workspace, shared by every graph and process.
use anyhow::{Result, ensure};
use rusqlite::{Connection, OpenFlags, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

#[cfg(test)]
mod tests;

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Limits {
    pub requests: u64,
    pub micros: u64,
    pub tokens: u64,
    pub concurrency: u64,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub workspace: Limits,
    pub goal: Limits,
    pub turn: Limits,
    pub graph: Limits,
    pub reserve_requests: u64,
    pub reserve_micros: u64,
    pub reserve_tokens: u64,
    /// Absolute Unix seconds. Reopening or changing scopes never renews the grant.
    pub expires_at: u64,
}

impl Config {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.expires_at > 0
                && self.reserve_requests > 0
                && self.reserve_micros > 0
                && self.reserve_tokens > 0,
            "fleet budget requires expiry and parent reserves"
        );
        for limit in [self.workspace, self.goal, self.turn, self.graph] {
            ensure!(
                limit.requests > self.reserve_requests
                    && limit.micros > self.reserve_micros
                    && limit.tokens > self.reserve_tokens
                    && limit.concurrency > 0
                    && [
                        limit.requests,
                        limit.micros,
                        limit.tokens,
                        limit.concurrency
                    ]
                    .into_iter()
                    .all(|n| i64::try_from(n).is_ok()),
                "invalid fleet budget limits"
            );
        }
        Ok(())
    }
}

#[derive(Clone, Copy)]
pub struct Scope<'a> {
    pub goal: Option<&'a str>,
    pub turn: &'a str,
    pub graph: &'a str,
}

impl<'a> Scope<'a> {
    fn levels(self) -> [(&'static str, Option<&'a str>); 4] {
        [
            ("workspace", Some("*")),
            ("goal", self.goal),
            ("turn", Some(self.turn)),
            ("graph", Some(self.graph)),
        ]
    }
}

/// Dropping a ticket, including on timeout or a missing usage receipt, refunds nothing.
#[derive(Debug)]
pub struct Ticket {
    path: PathBuf,
    request: String,
}

const SCHEMA: &str = "
CREATE TABLE balance(
  level TEXT NOT NULL, id TEXT NOT NULL, requests INTEGER NOT NULL,
  micros INTEGER NOT NULL, tokens INTEGER NOT NULL, active INTEGER NOT NULL,
  PRIMARY KEY(level,id)
) STRICT;
CREATE TABLE receipt(
  request TEXT PRIMARY KEY, goal TEXT, turn TEXT NOT NULL, graph TEXT NOT NULL,
  micros INTEGER NOT NULL, tokens INTEGER NOT NULL,
  actual_micros INTEGER, actual_tokens INTEGER
) STRICT;
CREATE INDEX graph_receipts ON receipt(graph);";

fn ledger_path(store: &Path) -> Result<PathBuf> {
    crate::state::inside(store, Path::new("fleet-budget.sqlite3"))
}

fn open(path: &Path, create: bool) -> Result<Connection> {
    let mut flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW;
    if create {
        flags |= OpenFlags::SQLITE_OPEN_CREATE;
    }
    let db = Connection::open_with_flags(path, flags)?;
    db.busy_timeout(Duration::from_secs(10))?;
    db.pragma_update(None, "synchronous", "FULL")?;
    Ok(db)
}

fn initialized(db: &Connection) -> Result<bool> {
    Ok(
        db.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_schema)", [], |r| {
            r.get(0)
        })?,
    )
}

#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct Totals {
    pub requests: u64,
    pub confirmed_micros: u64,
    pub pending: u64,
    pub pending_micros: u64,
}

/// Read only one host-authorized graph, never the workspace's other receipts.
pub fn totals(store: &Path, graph: &str) -> Result<Option<Totals>> {
    let path = ledger_path(store)?;
    if !path.try_exists()? {
        return Ok(None);
    }
    let db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    if !initialized(&db)? {
        return Ok(None);
    }
    let totals = db.query_row(
        "SELECT count(*), coalesce(sum(actual_micros),0),
           count(*) FILTER(WHERE actual_micros IS NULL),
           coalesce(sum(micros) FILTER(WHERE actual_micros IS NULL),0)
         FROM receipt WHERE graph=?",
        [graph],
        |r| {
            Ok(Totals {
                requests: r.get(0)?,
                confirmed_micros: r.get(1)?,
                pending: r.get(2)?,
                pending_micros: r.get(3)?,
            })
        },
    )?;
    Ok((totals.requests != 0).then_some(totals))
}

/// Call exactly once per outbound attempt, with a durable, workspace-unique identity.
pub fn reserve(
    store: &Path,
    config: &Config,
    scope: Scope<'_>,
    request_id: &str,
    micros: u64,
    tokens: u64,
) -> Result<Ticket> {
    config.validate()?;
    ensure!(
        micros > 0
            && tokens > 0
            && [
                Some(request_id),
                scope.goal,
                Some(scope.turn),
                Some(scope.graph)
            ]
            .into_iter()
            .flatten()
            .all(|s| !s.trim().is_empty() && s.len() <= 1024),
        "invalid fleet budget reservation"
    );
    let path = ledger_path(store)?;
    let mut db = open(&path, true)?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let now = std::time::UNIX_EPOCH.elapsed()?.as_secs();
    ensure!(now < config.expires_at, "fleet budget expired");
    if !initialized(&tx)? {
        tx.execute_batch(SCHEMA)?;
    }
    ensure!(
        tx.execute(
            "INSERT INTO receipt(request,goal,turn,graph,micros,tokens)
             VALUES(?,?,?,?,?,?) ON CONFLICT(request) DO NOTHING",
            params![
                request_id,
                scope.goal,
                scope.turn,
                scope.graph,
                micros,
                tokens
            ],
        )? == 1,
        "duplicate fleet budget request"
    );
    let limits = [config.workspace, config.goal, config.turn, config.graph];
    for ((level, id), cap) in scope.levels().into_iter().zip(limits) {
        let Some(id) = id else { continue };
        tx.execute(
            "INSERT INTO balance VALUES(?,?,0,0,0,0) ON CONFLICT(level,id) DO NOTHING",
            (level, id),
        )?;
        // Compare by subtraction so a request near i64::MAX cannot promote a sum to REAL.
        ensure!(
            tx.execute(
                "UPDATE balance SET requests=requests+1, micros=micros+?1, tokens=tokens+?2,
                   active=active+1 WHERE level=?3 AND id=?4 AND requests<?5
                   AND micros<=?6-?1 AND tokens<=?7-?2 AND active<?8",
                params![
                    micros,
                    tokens,
                    level,
                    id,
                    cap.requests - config.reserve_requests,
                    cap.micros - config.reserve_micros,
                    cap.tokens - config.reserve_tokens,
                    cap.concurrency
                ],
            )? == 1,
            "fleet {level} budget exhausted"
        );
    }
    tx.commit()?;
    Ok(Ticket {
        path,
        request: request_id.to_owned(),
    })
}

// The usage journal is written only by the original metered request. A
// maintenance command can finish accounting, never supply new usage values.
pub fn reconcile_usage(store: &Path, graph: &str, apply: bool) -> Result<usize> {
    let path = ledger_path(store)?;
    if !path.try_exists()? {
        return Ok(0);
    }
    let mut db = Connection::open_with_flags(
        &path,
        OpenFlags::SQLITE_OPEN_NOFOLLOW
            | if apply {
                OpenFlags::SQLITE_OPEN_READ_WRITE
            } else {
                OpenFlags::SQLITE_OPEN_READ_ONLY
            },
    )?;
    if !db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='metered')",
        [],
        |r| r.get::<_, bool>(0),
    )? {
        return Ok(0);
    }
    let tx = db.transaction_with_behavior(if apply {
        TransactionBehavior::Immediate
    } else {
        TransactionBehavior::Deferred
    })?;
    let rows=tx.prepare("SELECT r.request,m.cost,m.used FROM receipt r JOIN metered m USING(request)
        WHERE r.graph=? AND r.actual_micros IS NULL AND r.actual_tokens IS NULL ORDER BY r.request LIMIT 32")?
        .query_map([graph],|r|Ok((r.get::<_,String>(0)?,r.get::<_,u64>(1)?,r.get::<_,u64>(2)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
    if apply {
        for (request, cost, used) in &rows {
            Ticket::post(&tx, request, *cost, *used)?;
        }
    }
    tx.commit()?;
    Ok(rows.len())
}

impl Ticket {
    /// Only known provider usage may replace a quote. Late receipts remain valid after expiry.
    pub fn settle(&self, micros: u64, tokens: u64) -> Result<()> {
        let mut db = open(&self.path, false)?;
        {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            tx.execute_batch("CREATE TABLE IF NOT EXISTS metered(request TEXT PRIMARY KEY, cost INTEGER NOT NULL, used INTEGER NOT NULL) STRICT;")?;
            tx.execute("INSERT OR IGNORE INTO metered SELECT request,?2,?3 FROM receipt WHERE request=?1
                AND ((actual_micros IS NULL AND actual_tokens IS NULL) OR (actual_micros=?2 AND actual_tokens=?3))",
                params![self.request,micros,tokens])?;
            ensure!(
                tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM metered WHERE request=? AND cost=? AND used=?)",
                    params![self.request, micros, tokens],
                    |r| r.get::<_, bool>(0)
                )?,
                "conflicting fleet receipt"
            );
            tx.commit()?;
        }
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        Self::post(&tx, &self.request, micros, tokens)?;
        tx.commit()?;
        Ok(())
    }

    fn post(tx: &rusqlite::Transaction<'_>, request: &str, micros: u64, tokens: u64) -> Result<()> {
        let (goal, turn, graph, quote, held, cost, used) = tx.query_row(
            "SELECT goal,turn,graph,micros,tokens,actual_micros,actual_tokens
             FROM receipt WHERE request=?",
            [request],
            |r| {
                Ok((
                    r.get::<_, Option<String>>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, u64>(3)?,
                    r.get::<_, u64>(4)?,
                    r.get::<_, Option<u64>>(5)?,
                    r.get::<_, Option<u64>>(6)?,
                ))
            },
        )?;
        if cost.is_some() || used.is_some() {
            ensure!(
                (cost, used) == (Some(micros), Some(tokens)),
                "conflicting fleet receipt"
            );
            return Ok(());
        }
        ensure!(
            tx.execute(
                "UPDATE receipt SET actual_micros=?,actual_tokens=? WHERE request=?",
                params![micros, tokens, request]
            )? == 1,
            "missing fleet receipt"
        );
        let scope = Scope {
            goal: goal.as_deref(),
            turn: &turn,
            graph: &graph,
        };
        for (level, id) in scope.levels() {
            let Some(id) = id else { continue };
            ensure!(
                tx.execute(
                    "UPDATE balance SET active=active-1, micros=micros-?1+?2, tokens=tokens-?3+?4
                     WHERE level=?5 AND id=?6 AND active>0 AND micros>=?1 AND tokens>=?3",
                    params![quote, micros, held, tokens, level, id],
                )? == 1,
                "inconsistent fleet budget"
            );
        }
        Ok(())
    }
}
