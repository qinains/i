//! Local coordinator. Only trusted host code owns the database and verifies results.
//! No provider credentials, prompts, arbitrary programs or network endpoints here.
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, TransactionBehavior, params};
use serde_json::{Value, json};
use std::{
    path::Path,
    time::{Duration, Instant},
};

pub mod coordinator;
pub mod evaluation;
pub mod graph;
pub mod ledger;
pub mod mode;
pub mod policy;
pub mod settings;
#[cfg(test)]
mod tests;

// State transitions are serialized by BEGIN IMMEDIATE. One row per logical
// agent, not per thread. Inputs/results are immutable; unique resource names
// prevent concurrent writers. Parents consume only verified child outputs.
const SCHEMA: &str = r#"
CREATE TABLE run(id INTEGER PRIMARY KEY CHECK(id=1),cap INTEGER NOT NULL,remaining INTEGER NOT NULL,spent INTEGER NOT NULL DEFAULT 0,cancelled INTEGER NOT NULL DEFAULT 0,peak INTEGER NOT NULL DEFAULT 0);
CREATE TABLE job(id INTEGER PRIMARY KEY, parent INTEGER, lo INTEGER NOT NULL, hi INTEGER NOT NULL, missing INTEGER NOT NULL, state TEXT NOT NULL, resource INTEGER NOT NULL, epoch INTEGER NOT NULL DEFAULT 0, worker TEXT, expiry INTEGER, fence TEXT, result INTEGER, route TEXT NOT NULL, units INTEGER NOT NULL DEFAULT 1 CHECK(units>0));
CREATE TABLE brief(revision INTEGER PRIMARY KEY CHECK(revision=1),operation TEXT NOT NULL CHECK(operation IN ('sum-v1','graph-v1')),nodes INTEGER NOT NULL);
CREATE TRIGGER freeze_brief BEFORE UPDATE ON brief BEGIN SELECT RAISE(ABORT,'immutable plan'); END;
CREATE TRIGGER retain_brief BEFORE DELETE ON brief BEGIN SELECT RAISE(ABORT,'immutable plan'); END;
CREATE TABLE event(seq INTEGER PRIMARY KEY,agent INTEGER NOT NULL,epoch INTEGER NOT NULL,state TEXT NOT NULL,worker TEXT,result INTEGER,UNIQUE(agent,epoch,state));
CREATE INDEX history ON event(agent,seq);
CREATE INDEX queue ON job(state,id);
CREATE INDEX children ON job(parent);
CREATE INDEX expired ON job(state,expiry) WHERE state='leased' OR state='sent';
CREATE UNIQUE INDEX exclusive_write ON job(resource) WHERE state IN ('leased','sent','unknown');
CREATE TRIGGER freeze_event BEFORE UPDATE ON event BEGIN SELECT RAISE(ABORT,'immutable event'); END;
CREATE TRIGGER retain_event BEFORE DELETE ON event BEGIN SELECT RAISE(ABORT,'immutable event'); END;
-- changes() catches a zero-row RAISE(IGNORE) before a partial audit can commit.
CREATE TRIGGER record_event_v2 AFTER UPDATE OF state ON job WHEN OLD.state<>NEW.state BEGIN
 INSERT INTO event(agent,epoch,state,worker,result) VALUES(NEW.id,NEW.epoch,NEW.state,coalesce(NEW.worker,OLD.worker),NEW.result);
 SELECT CASE WHEN changes()<>1 THEN RAISE(ABORT,'missing fleet event') END;
END;
"#;
#[derive(Clone)]
pub struct Lease {
    pub id: i64,
    epoch: i64,
    fence: String,
    ttl: i64,
    worker: String,
    pub input: Vec<i64>,
    pub route: String,
}
impl Lease {
    pub fn attempt(&self) -> i64 {
        self.epoch
    }
}

/// Renew the current batch's leases while waiting for the worker.
pub type Pulse<'a> = &'a mut dyn FnMut() -> Result<()>;

#[derive(Debug)]
struct LostReply;
impl std::fmt::Display for LostReply {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("worker reply lost; do not replay")
    }
}

pub struct Coordinator(Connection, std::cell::Cell<Duration>);
#[derive(Clone, Copy)]
enum Queue {
    Simulation,
    Local { workers: i64 },
    Agent,
}
impl Coordinator {
    fn lease_cap(limit: i64, cpus: usize) -> i64 {
        limit.min(cpus.clamp(1, 16) as i64 * LEASES_PER_CPU)
    }

    // Measure lock acquisition only, never the transaction body or commit.
    fn write(&self) -> Result<rusqlite::Transaction<'_>> {
        let start = Instant::now();
        let tx = rusqlite::Transaction::new_unchecked(&self.0, TransactionBehavior::Immediate);
        self.1.set(self.1.get() + start.elapsed());
        Ok(tx?)
    }

    pub fn open(path: &Path) -> Result<Self> {
        Self::configure(Connection::open(path)?)
    }

    fn configure(db: Connection) -> Result<Self> {
        // Reuse trigger-heavy statements under the single writer lock. Cache
        // only bytecode: each ticket still gets its own fresh authorization.
        db.set_prepared_statement_cache_capacity(48);
        db.busy_timeout(Duration::from_secs(10))?;
        db.pragma_update(None, "synchronous", "FULL")?;
        // REPLACE implicitly deletes conflicting rows. SQLite only runs the
        // plan and audit DELETE guards for those deletes in recursive mode.
        db.pragma_update(None, "recursive_triggers", true)?;
        Self::require_schema(&db)?;
        Ok(Self(db, Default::default()))
    }

    // Only an empty file may be initialized. Opening a coordinator must never
    // repair an audit log or reinterpret an outstanding lease.
    fn require_schema(db: &Connection) -> Result<()> {
        let (empty, audited) = db.query_row(
            "SELECT count(*)=0, count(*) FILTER (WHERE
                (type='table' AND name='event') OR
                (type='trigger' AND name IN ('freeze_event','retain_event','record_event_v2')))=4
             FROM sqlite_schema",
            [],
            |r| Ok((r.get::<_, bool>(0)?, r.get::<_, bool>(1)?)),
        )?;
        if !empty {
            ensure!(audited, "missing fleet audit table or triggers");
            db.prepare("SELECT fence,units FROM job LIMIT 0")
                .context("unsupported fleet schema")?;
        }
        Ok(())
    }
    // A deterministic map/reduce tree with exactly count logical agents.
    // IDs are a heap: node i depends on 2i and 2i+1, each node also contributes i.
    pub fn plan(
        &mut self,
        count: i64,
        cap: i64,
        budget: i64,
        leaf: &str,
        review: &str,
    ) -> Result<()> {
        self.plan_priced(count, cap, budget, (leaf, 1), (review, 1))
    }
    /// Fixed host-approved synthetic charges, not estimates of provider billing.
    pub fn plan_priced(
        &mut self,
        count: i64,
        cap: i64,
        budget: i64,
        leaf: (&str, i64),
        review: (&str, i64),
    ) -> Result<()> {
        ensure!(leaf.1 > 0 && review.1 > 0, "invalid route charge");
        ensure!(
            (1..=1_000_000).contains(&count) && (1..=512).contains(&cap) && budget >= 0,
            "invalid plan"
        );
        self.0.pragma_update(None, "journal_mode", "WAL")?;
        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute_batch(SCHEMA)?;
        tx.execute("INSERT INTO brief VALUES(1,'sum-v1',?)", [count])?;
        tx.execute(
            "INSERT INTO run(id,cap,remaining) VALUES(1,?,?)",
            params![cap, budget],
        )?;
        {
            let mut insert=tx.prepare("INSERT INTO job(id,parent,lo,hi,missing,state,resource,route,units) VALUES(?,?,?,?,?,?,?,?,?)")?;
            for id in 1..=count {
                let children = (count - 2 * id + 1).clamp(0, 2);
                insert.execute(params![
                    id,
                    (id > 1).then_some(id / 2),
                    id,
                    count,
                    children,
                    if children == 0 { "ready" } else { "waiting" },
                    id,
                    if children == 0 { leaf.0 } else { review.0 },
                    if children == 0 { leaf.1 } else { review.1 }
                ])?;
            }
        }
        tx.commit()?;
        Ok(())
    }
    pub fn claim(&mut self, worker: &str, now: i64, ttl: i64, limit: i64) -> Result<Vec<Lease>> {
        self.claim_with_cpu(worker, now, ttl, limit, || {
            pressure_slots(
                std::thread::available_parallelism().map_or(1, usize::from),
                memory_pressure(),
            )
        })
    }
    fn claim_with_cpu(
        &mut self,
        worker: &str,
        now: i64,
        ttl: i64,
        limit: i64,
        cpu: impl FnOnce() -> usize,
    ) -> Result<Vec<Lease>> {
        self.claim_queue(worker, now, ttl, limit, cpu, Queue::Simulation)
    }

    fn claim_queue(
        &mut self,
        worker: &str,
        now: i64,
        ttl: i64,
        limit: i64,
        cpu: impl FnOnce() -> usize,
        queue: Queue,
    ) -> Result<Vec<Lease>> {
        let tx = self.write()?;
        let batch = Self::claim_in(&tx, worker, now, ttl, limit, cpu, queue)?;
        tx.commit()?;
        Ok(batch)
    }

    fn claim_in(
        tx: &rusqlite::Transaction<'_>,
        worker: &str,
        now: i64,
        ttl: i64,
        limit: i64,
        cpu: impl FnOnce() -> usize,
        queue: Queue,
    ) -> Result<Vec<Lease>> {
        ensure!(
            !worker.is_empty() && worker.len() <= 128 && now >= 0 && ttl > 0 && limit > 0,
            "invalid lease"
        );
        let until = now.checked_add(ttl).context("invalid expiry")?;
        let graph: bool = tx
            .prepare_cached("SELECT operation='graph-v1' FROM brief")?
            .query_row([], |r| r.get(0))?;
        ensure!(
            graph != matches!(queue, Queue::Simulation),
            "wrong fleet protocol"
        );
        let returned = Self::expire(tx, now)?;
        let (cap, left, cancelled): (i64, i64, bool) = tx
            .prepare_cached("SELECT cap,remaining,cancelled FROM run")?
            .query_row([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        let active: i64 = tx
            .prepare_cached("SELECT COUNT(*) FROM job WHERE state IN ('leased','sent')")?
            .query_row([], |r| r.get(0))?;
        // Re-sample under the claim lock. In-flight work drains normally;
        // even a recovered device cannot exceed the persisted run cap.
        let cap = Self::lease_cap(cap, cpu());
        // A reduced device cap must not be consumed by the first one or two
        // batches. Limit each local claim, not the total number of live leases.
        let limit = match queue {
            Queue::Local { workers } => limit.min((cap / workers).max(1)),
            _ => limit,
        };
        let mut available = left.checked_add(returned).context("invalid budget")?;
        let take = if cancelled {
            0
        } else {
            (cap - active).min(available).min(limit).max(0)
        };
        let mut batch = Vec::new();
        if take > 0 {
            // Limit selected leases, not candidates. Stream in queue order and
            // close the cursor before mutating job (SQLite cursor stability).
            let selected = {
                let (filter, order) = match queue {
                    Queue::Simulation => ("", "id"),
                    Queue::Local { .. } => ("AND route!='agent' AND head=1", "priority DESC,id"),
                    Queue::Agent => (
                        "AND route='agent' AND head=1 AND paused=0",
                        "priority DESC,id",
                    ),
                };
                let mut ready = tx.prepare_cached(&format!(
                    "SELECT id,epoch,route,resource,units FROM job j
                     WHERE state='ready' {filter} AND units<=?1 AND NOT EXISTS (
                       SELECT 1 FROM job x WHERE x.resource=j.resource
                       AND x.state IN ('leased','sent','unknown')) ORDER BY {order}"
                ))?;
                let mut rows = ready.query([available])?;
                let mut seen = std::collections::HashSet::new();
                let mut selected = Vec::new();
                while let Some(row) = rows.next()? {
                    let units = row.get::<_, i64>(4)?;
                    if units > available || !seen.insert(row.get::<_, i64>(3)?) {
                        continue;
                    }
                    selected.push((
                        row.get::<_, i64>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, String>(2)?,
                    ));
                    available -= units;
                    if selected.len() as i64 == take || available == 0 {
                        break;
                    }
                }
                selected
            };
            let mut lease = tx.prepare_cached(
                "UPDATE job SET state='leased',epoch=epoch+1,worker=?,expiry=?,fence=? WHERE id=?",
            )?;
            let mut inputs =
                tx.prepare_cached("SELECT result FROM job WHERE parent=? ORDER BY id")?;
            for (id, epoch, route) in selected {
                let fence = uuid::Uuid::new_v4().to_string();
                ensure!(
                    lease.execute(params![worker, until, fence, id])? == 1,
                    "lease not recorded"
                );
                let mut input = vec![id];
                if !graph {
                    input.extend(
                        inputs
                            .query_map([id], |r| r.get::<_, i64>(0))?
                            .collect::<rusqlite::Result<Vec<_>>>()?,
                    );
                }
                batch.push(Lease {
                    id,
                    epoch: epoch + 1,
                    fence,
                    ttl,
                    worker: worker.into(),
                    input,
                    route,
                });
            }
        }
        let n = batch.len() as i64;
        if n > 0 || returned > 0 {
            ensure!(
                tx.prepare_cached("UPDATE run SET remaining=?,peak=max(peak,?)")?
                    .execute(params![available, active + n])?
                    == 1,
                "reservation not recorded"
            );
        }
        Ok(batch)
    }

    fn expire(tx: &rusqlite::Transaction<'_>, now: i64) -> Result<i64> {
        let mut due = tx.prepare_cached(
            "SELECT EXISTS(SELECT 1 FROM job WHERE state='leased' AND expiry<=?1)
                 OR EXISTS(SELECT 1 FROM job WHERE state='sent' AND expiry<=?1)",
        )?;
        if !due.query_row([now], |r| r.get::<_, bool>(0))? {
            return Ok(0);
        }
        // Only pre-dispatch leases are safe to recycle. Missing replies keep the charge.
        let returned = tx
            .prepare_cached(
                "SELECT coalesce(sum(units),0) FROM job WHERE state='leased' AND expiry<=?",
            )?
            .query_row([now], |r| r.get(0))?;
        tx.prepare_cached(
            "UPDATE job SET state='ready', worker=NULL WHERE state='leased' AND expiry<=?",
        )?
        .execute([now])?;
        tx.prepare_cached("UPDATE job SET state='unknown' WHERE state='sent' AND expiry<=?")?
            .execute([now])?;
        ensure!(
            !due.query_row([now], |r| r.get::<_, bool>(0))?,
            "incomplete lease expiry"
        );
        Ok(returned)
    }
    /// The coordinator supplies time. Renew a whole live batch or none of it;
    /// the original TTL cannot be increased by the worker.
    pub fn heartbeat(&mut self, leases: &[Lease], now: i64) -> Result<()> {
        ensure!(
            now >= 0 && (1..=512).contains(&leases.len()),
            "invalid heartbeat"
        );
        let tx = self.write()?;
        {
            let mut renew = tx.prepare(
                "UPDATE job SET expiry=max(expiry,?)
                WHERE id=? AND epoch=? AND worker=? AND fence=? AND expiry>?
                AND state IN ('leased','sent') AND (SELECT cancelled FROM run)=0",
            )?;
            for l in leases {
                let until = now.checked_add(l.ttl).context("invalid expiry")?;
                ensure!(
                    renew.execute(params![until, l.id, l.epoch, l.worker, l.fence, now])? == 1,
                    "stale heartbeat"
                );
            }
        }
        tx.commit()?;
        Ok(())
    }
    // Persist the dispatch fence BEFORE invoking anything with external effects.
    pub fn dispatch(&mut self, leases: &[Lease], now: i64) -> Result<()> {
        let tx = self.write()?;
        Self::dispatch_in(&tx, leases, now)?;
        tx.commit()?;
        Ok(())
    }

    fn dispatch_in(tx: &rusqlite::Transaction<'_>, leases: &[Lease], now: i64) -> Result<()> {
        let mut charged = 0i64;
        let mut send = tx.prepare_cached(
            "UPDATE job SET state='sent' WHERE id=? AND epoch=? AND worker=? AND fence=?
             AND expiry>? AND state='leased' AND (SELECT cancelled FROM run)=0 RETURNING units",
        )?;
        for l in leases {
            let units: i64 = send
                .query_row(params![l.id, l.epoch, l.worker, l.fence, now], |r| r.get(0))
                .context("stale or duplicate dispatch")?;
            charged = charged.checked_add(units).context("invalid charge")?;
        }
        ensure!(
            tx.prepare_cached("UPDATE run SET spent=spent+?")?
                .execute([charged])?
                == 1,
            "charge not recorded"
        );
        Ok(())
    }
    fn execute_batch(
        &mut self,
        leases: &[Lease],
        mut execute: impl FnMut(&[Lease], Pulse<'_>) -> Result<Vec<i64>>,
    ) -> Result<Vec<i64>> {
        self.dispatch(leases, now())?;
        let mut revoked = false;
        let reply = execute(leases, &mut || {
            let pulse = self.heartbeat(leases, now());
            revoked |= pulse.is_err();
            pulse
        })
        .and_then(|values| {
            ensure!(!revoked, "worker heartbeat failed; do not replay");
            ensure!(values.len() == leases.len(), "incomplete worker frame");
            Ok(values)
        });
        if reply.is_err() {
            // Lost after dispatch: keep the charge and exclusive resource. A
            // concurrent cancellation or expiry may already have fenced it.
            let tx = self.write()?;
            {
                let mut lost=tx.prepare("UPDATE job SET state='unknown' WHERE id=? AND epoch=? AND worker=? AND fence=? AND state='sent'")?;
                for l in leases {
                    revoked |= lost.execute(params![l.id, l.epoch, l.worker, l.fence])? != 1;
                }
            }
            tx.commit()?;
            if !revoked {
                return reply.context(LostReply);
            }
        }
        reply
    }
    pub fn finish(&mut self, results: &[(Lease, i64)], now: i64) -> Result<usize> {
        self.accept(results, Some(now))
    }
    /// A late result must match the original fenced lease. Never spend a second slot.
    pub fn reconcile(&mut self, receipt: (Lease, i64)) -> Result<bool> {
        Ok(self.accept(&[receipt], None)? == 1)
    }
    fn accept(&mut self, results: &[(Lease, i64)], now: Option<i64>) -> Result<usize> {
        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        ensure!(
            tx.query_row("SELECT operation='sum-v1' FROM brief", [], |r| r
                .get::<_, bool>(0))?,
            "wrong fleet protocol"
        );
        let mut accepted = 0;
        {
            let mut load=tx.prepare("SELECT lo,hi,parent FROM job WHERE id=? AND epoch=? AND worker=? AND fence=?5 AND ((state='sent' AND expiry>?4) OR (state='unknown' AND ?4 IS NULL AND (SELECT cancelled FROM run)=0))")?;
            let mut done = tx.prepare("UPDATE job SET state=?,result=? WHERE id=?")?;
            let mut release=tx.prepare("UPDATE job SET missing=missing-1,state=CASE WHEN missing=1 THEN 'ready' ELSE 'waiting' END WHERE id=? AND state='waiting'")?;
            for (l, value) in results {
                let mut rows = load.query(params![l.id, l.epoch, l.worker, now, l.fence])?;
                let Some(row) = rows.next()? else { continue };
                let parent: Option<i64> = row.get(2)?;
                // Independent closed-form oracle; never trust the worker's input or self-assessment.
                let valid = expected(row.get(0)?, row.get(1)?) == *value;
                ensure!(
                    done.execute(params![
                        if valid { "done" } else { "rejected" },
                        valid.then_some(*value),
                        l.id
                    ])? == 1,
                    "result not recorded"
                );
                if valid {
                    accepted += 1;
                    if let Some(p) = parent {
                        ensure!(release.execute([p])? == 1, "dependency not released");
                    }
                }
            }
        }
        tx.commit()?;
        Ok(accepted)
    }
    // Only the isolated sum-v1 runner calls this after joining all workers.
    // Reserve room for every original node, including waiting ancestors.
    fn retry_rejected(&mut self, spare: i64) -> Result<i64> {
        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let charge: i64 = tx.query_row(
            "SELECT coalesce(sum(units),0) FROM job WHERE state='rejected'",
            [],
            |r| r.get(0),
        )?;
        if charge == 0 || charge > spare {
            return Ok(0);
        }
        let safe: bool = tx.query_row(
            "SELECT cancelled=0 AND remaining>=? AND NOT EXISTS
            (SELECT 1 FROM job WHERE state IN ('leased','sent','unknown'))
            AND NOT EXISTS (SELECT 1 FROM event WHERE state='ready' AND epoch>0) FROM run",
            [charge],
            |r| r.get(0),
        )?;
        if !safe {
            return Ok(0);
        }
        tx.execute(
            "UPDATE job SET state='ready',fence=NULL WHERE state='rejected'",
            [],
        )?;
        ensure!(
            !tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM job WHERE state='rejected')",
                [],
                |r| r.get::<_, bool>(0)
            )?,
            "incomplete retry batch"
        );
        tx.commit()?;
        Ok(charge)
    }
    pub fn cancel(&mut self) -> Result<()> {
        self.stop_dispatch(false)
    }

    fn stop_dispatch(&mut self, keep_reviews: bool) -> Result<()> {
        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        ensure!(tx.execute("UPDATE run SET cancelled=cancelled OR NOT ?1,remaining=remaining+(SELECT coalesce(sum(units),0) FROM job WHERE state='leased')",[keep_reviews])? == 1,"cancellation not recorded");
        tx.execute("UPDATE job SET state='unknown' WHERE state='sent'", [])?;
        tx.execute(
            "UPDATE job SET state='cancelled' WHERE state IN ('leased','ready','waiting') OR (state='review' AND NOT ?1)",
            [keep_reviews],
        )?;
        ensure!(!tx.query_row("SELECT EXISTS(SELECT 1 FROM job WHERE state IN ('leased','sent','ready','waiting') OR (state='review' AND NOT ?1))",[keep_reviews],|r|r.get::<_,bool>(0))?,"incomplete cancellation");
        tx.commit()?;
        Ok(())
    }
    /// Only the trusted coordinator reads audit data. No worker-supplied path or SQL.
    pub fn history(&self, agent: i64, after: i64) -> Result<Value> {
        ensure!(agent > 0 && after >= 0, "invalid agent cursor");
        let mut info=self.0.query_row("SELECT j.parent,j.route,b.revision,b.operation,b.nodes FROM job j JOIN brief b ON b.revision=1 AND b.nodes=j.hi WHERE j.id=?",[agent],|r|Ok(json!({"agent":agent,"parent":r.get::<_,Option<i64>>(0)?,"route":r.get::<_,String>(1)?,"revision":r.get::<_,i64>(2)?,"operation":r.get::<_,String>(3)?,"nodes":r.get::<_,i64>(4)?})))?;
        let mut q=self.0.prepare("SELECT seq,epoch,state,worker,result FROM event WHERE agent=? AND seq>? ORDER BY seq LIMIT 64")?;
        info["events"]=Value::Array(q.query_map(params![agent,after],|r|Ok(json!({"seq":r.get::<_,i64>(0)?,"epoch":r.get::<_,i64>(1)?,"state":r.get::<_,String>(2)?,"worker":r.get::<_,Option<String>>(3)?,"result":r.get::<_,Option<i64>>(4)?})))?.collect::<rusqlite::Result<Vec<_>>>()?);
        Ok(info)
    }
    pub fn report(&self) -> Result<Value> {
        self.report_with(|_| Ok(()))
    }

    // Graph metadata and inbox receipts must come from the same snapshot as the counts.
    fn report_with(&self, include: impl FnOnce(&mut Value) -> Result<()>) -> Result<Value> {
        let tx = self.0.unchecked_transaction()?;
        let mut v=tx.query_row("SELECT cap,remaining,spent,peak,cancelled,(SELECT result FROM job WHERE id=1) FROM run",[],|r|Ok(json!({"limit":r.get::<_,i64>(0)?,"remaining":r.get::<_,i64>(1)?,"spent":r.get::<_,i64>(2)?,"peak_leases":r.get::<_,i64>(3)?,"cancelled":r.get::<_,bool>(4)?,"result":r.get::<_,Option<i64>>(5)?})))?;
        v["budget"]=tx.query_row("SELECT remaining,held,pending,spent-pending FROM run CROSS JOIN (SELECT coalesce(sum(units) FILTER(WHERE state='leased'),0) held,coalesce(sum(units) FILTER(WHERE state IN ('sent','unknown')),0) pending FROM job)",[],|r|Ok(json!({"available":r.get::<_,i64>(0)?,"reserved":r.get::<_,i64>(1)?,"unconfirmed":r.get::<_,i64>(2)?,"settled":r.get::<_,i64>(3)?})))?;
        for key in ["state", "route"] {
            let mut query =
                tx.prepare(&format!("SELECT {key},COUNT(*) FROM job GROUP BY {key}"))?;
            let mut rows = query.query([])?;
            while let Some(row) = rows.next()? {
                v[key][row.get::<_, String>(0)?] = json!(row.get::<_, i64>(1)?);
            }
        }
        include(&mut v)?;
        tx.commit()?;
        Ok(v)
    }
}
fn expected(mut start: i64, n: i64) -> i64 {
    let mut width = 1;
    let mut total = 0;
    while start <= n {
        let end = (start + width - 1).min(n);
        total += (start + end) * (end - start + 1) / 2;
        start *= 2;
        width *= 2;
    }
    total
}
fn now() -> i64 {
    std::time::UNIX_EPOCH
        .elapsed()
        .unwrap_or_default()
        .as_secs() as i64
}

/// Offline only. Each worker uses a separate database connection, no shared queue lock in memory.
pub fn simulate(count: i64) -> Result<Value> {
    simulate_with(count, |_| {
        Ok(|batch: &[Lease]| Ok(batch.iter().map(|l| l.input.iter().sum()).collect()))
    })
}

/// The coordinator owns all authority; remote executors only see the bounded work payload.
pub fn simulate_with<F, W>(count: i64, factory: F) -> Result<Value>
where
    F: Fn(usize) -> Result<W>,
    W: FnMut(&[Lease]) -> Result<Vec<i64>> + Send + 'static,
{
    simulate_supervised(count, |id| {
        let mut execute = factory(id)?;
        Ok(move |batch: &[Lease], _: Pulse<'_>| execute(batch))
    })
}

pub fn simulate_supervised<F, W>(count: i64, factory: F) -> Result<Value>
where
    F: Fn(usize) -> Result<W>,
    W: FnMut(&[Lease], Pulse<'_>) -> Result<Vec<i64>> + Send + 'static,
{
    simulate_priced(count, [count, 1, 1], factory)
}

/// For a fixed, known tree, reject an underfunded run before spawning processes.
pub fn simulate_priced<F, W>(count: i64, prices: [i64; 3], factory: F) -> Result<Value>
where
    F: Fn(usize) -> Result<W>,
    W: FnMut(&[Lease], Pulse<'_>) -> Result<Vec<i64>> + Send + 'static,
{
    simulate_limited(count, prices, [4, 128], factory)
}

const LEASES_PER_CPU: i64 = 32;

pub fn live_lanes(cap: usize) -> usize {
    pressure_slots(cap, memory_pressure())
}

// Darwin reports normal=1, warning=2, critical=4. Unknown readings on
// supported hosts fall back to a single lane, not the unrestricted cap.
fn pressure_slots(cpus: usize, level: i32) -> usize {
    match level {
        1 => cpus,
        2 => cpus.min(2),
        _ => 1,
    }
}

#[cfg(target_os = "macos")]
fn memory_pressure() -> i32 {
    use std::ffi::{c_char, c_void};
    unsafe extern "C" {
        fn sysctlbyname(
            name: *const c_char,
            out: *mut c_void,
            len: *mut usize,
            input: *mut c_void,
            size: usize,
        ) -> i32;
    }
    let mut level = 0i32;
    let mut len = size_of_val(&level);
    // SAFETY: NUL-terminated static key, writable i32 and length, no input.
    let status = unsafe {
        sysctlbyname(
            c"kern.memorystatus_vm_pressure_level".as_ptr(),
            std::ptr::addr_of_mut!(level).cast(),
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    checked_pressure(status, len, level)
}

#[cfg(target_os = "macos")]
fn checked_pressure(status: i32, len: usize, level: i32) -> i32 {
    if status == 0 && len == size_of_val(&level) {
        level
    } else {
        0
    }
}

#[cfg(not(target_os = "macos"))]
fn memory_pressure() -> i32 {
    1 // No Darwin signal: retain the existing CPU-based policy.
}

// A frozen tree has at most ceil(count/2) independent leaves. Neither a
// requested limit nor the device estimate grants additional parallelism.
fn capacity(leaves: i64, [processes, leases]: [i64; 2], cpus: usize) -> Result<(usize, i64)> {
    ensure!(
        (1..=4).contains(&processes) && (1..=128).contains(&leases),
        "expected 1..4 workers and 1..128 leases"
    );
    let workers = processes
        .min(leaves)
        .min(leases)
        .min(cpus.clamp(1, 4) as i64);
    Ok((
        workers as usize,
        leases.min(leaves).min(workers * LEASES_PER_CPU),
    ))
}

// Sample only the known SQLite files in this run's private directory.
// Never checkpoint the WAL or walk arbitrary paths for telemetry.
fn disk_snapshot(dir: &Path) -> Result<Value> {
    let mut files = serde_json::Map::new();
    let mut total = 0u64;
    #[cfg(unix)]
    let mut allocated = 0u64;
    for base in ["fleet.sqlite", "exams.sqlite"] {
        for suffix in ["", "-wal", "-shm", "-journal"] {
            let name = format!("{base}{suffix}");
            let meta = match dir.join(&name).symlink_metadata() {
                Ok(meta) => meta,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound && name != "fleet.sqlite" => {
                    continue;
                }
                Err(e) => return Err(e.into()),
            };
            ensure!(meta.is_file(), "unexpected SQLite file type");
            total += meta.len();
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                allocated += meta.blocks() * 512;
            }
            files.insert(name, json!(meta.len()));
        }
    }
    #[cfg(not(unix))]
    let allocated = Value::Null;
    Ok(json!({"files":files,"file_bytes":total,"allocated_bytes":allocated}))
}

fn drain<W>(path: &Path, slot: usize, batch: i64, mut execute: W) -> Result<usize>
where
    W: FnMut(&[Lease], Pulse<'_>) -> Result<Vec<i64>>,
{
    let mut worker = Coordinator::open(path)?;
    let mut completed = 0;
    let name = format!("local-{slot}");
    loop {
        let leases = worker.claim(&name, now(), 60, batch)?;
        if leases.is_empty() {
            return Ok(completed);
        }
        let replies = worker.execute_batch(&leases, &mut execute)?;
        let answers = leases.into_iter().zip(replies).collect::<Vec<_>>();
        completed += worker.finish(&answers, now())?;
    }
}

pub fn simulate_limited<F, W>(
    count: i64,
    pricing: [i64; 3],
    limits: [i64; 2],
    factory: F,
) -> Result<Value>
where
    F: Fn(usize) -> Result<W>,
    W: FnMut(&[Lease], Pulse<'_>) -> Result<Vec<i64>> + Send + 'static,
{
    simulate_routed(count, pricing, limits, None, factory)
}

pub fn simulate_evaluated<F, W>(
    count: i64,
    exam_budget: i64,
    pattern: i64,
    factory: F,
) -> Result<Value>
where
    F: Fn(usize) -> Result<W>,
    W: FnMut(&[Lease], Pulse<'_>) -> Result<Vec<i64>> + Send + 'static,
{
    simulate_routed(
        count,
        [count, 1, 1],
        [4, 128],
        Some((exam_budget, pattern)),
        factory,
    )
}

fn simulate_routed<F, W>(
    count: i64,
    [budget, child, review]: [i64; 3],
    limits: [i64; 2],
    evaluation: Option<(i64, i64)>,
    factory: F,
) -> Result<Value>
where
    F: Fn(usize) -> Result<W>,
    W: FnMut(&[Lease], Pulse<'_>) -> Result<Vec<i64>> + Send + 'static,
{
    ensure!(
        (1..=1_000_000).contains(&count) && child > 0 && review > 0,
        "invalid plan or charge"
    );
    let parents = count / 2;
    let required =
        i128::from(count - parents) * i128::from(child) + i128::from(parents) * i128::from(review);
    ensure!(
        required <= i128::from(budget),
        "insufficient synthetic budget: need {required}, available {budget}; no workers started"
    );
    let required = required as i64;
    let cpus = std::thread::available_parallelism().map_or(1, usize::from);
    let pressure = memory_pressure();
    let slots = pressure_slots(cpus, pressure);
    let (processes, cap) = capacity(count - parents, limits, slots)?;
    let batch = (cap + processes as i64 - 1) / processes as i64;
    let start = Instant::now();
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("fleet.sqlite");
    let mut db = Coordinator::open(&path)?;
    let mut assessment = None;
    let (leaf, parent) = if let Some((limit, pattern)) = evaluation {
        let (leaf, parent, report) =
            evaluation::evaluate_routes(&dir.path().join("exams.sqlite"), limit, pattern)?;
        assessment = Some(report);
        (leaf, parent)
    } else {
        policy::synthetic_routes()?
    };
    db.plan_priced(count, cap, budget, (&leaf, child), (&parent, review))?;
    let planned_disk = disk_snapshot(dir.path())?;
    let executors = (0..processes).map(&factory).collect::<Result<Vec<_>>>()?;
    let mut workers = Vec::new();
    for (id, execute) in executors.into_iter().enumerate() {
        let path = path.clone();
        workers.push(std::thread::spawn(move || drain(&path, id, batch, execute)));
    }
    // Join every slot before recovery: no old process or in-flight claims may
    // overlap a replacement. Storage, fencing and panic failures stop here.
    let joined = workers
        .into_iter()
        .map(|w| {
            w.join()
                .map_err(|_| anyhow::anyhow!("worker panic"))
                .and_then(|r| r)
        })
        .collect::<Vec<_>>();
    let mut totals = Vec::new();
    let mut lost = Vec::new();
    for (slot, result) in joined.into_iter().enumerate() {
        match result {
            Ok(n) => totals.push(n),
            Err(e) if e.is::<LostReply>() => lost.push((slot, e)),
            Err(e) => return Err(e),
        }
    }
    if let Some((slot, cause)) = lost.first() {
        // One rescue pass across the whole run, never retry a dispatched batch.
        let ready: bool = db.0.query_row(
            "SELECT EXISTS(SELECT 1 FROM job WHERE state='ready')",
            [],
            |r| r.get(0),
        )?;
        let rescue = if ready {
            factory(*slot)
                .and_then(|exec| drain(&path, *slot, batch, exec))
                .map_err(|e| format!("{e:#}"))
        } else {
            Ok(0)
        };
        anyhow::bail!(
            "incomplete fleet: {}; lost workers={}; first={cause:#}; rescue={rescue:?}",
            db.report()?,
            lost.len()
        );
    }
    let retry_units = if budget > required {
        db.retry_rejected(budget - required)?
    } else {
        0
    };
    if retry_units > 0 {
        // Reuse a process slot, but not the old executor or lease identity.
        match factory(0).and_then(|exec| drain(&path, processes, batch, exec)) {
            Ok(n) => totals.push(n),
            Err(cause) => anyhow::bail!("retry stopped: {}; {cause:#}", db.report()?),
        }
    }
    let required = required + retry_units;
    let mut v = db.report()?;
    v["retry_units"] = json!(retry_units);
    ensure!(v["state"]["done"] == count, "incomplete fleet: {v}");
    v["history"]=db.0.query_row("SELECT (SELECT count(*) FROM brief),count(*),count(DISTINCT agent) FROM event",[],|r|Ok(json!({"shared_plans":r.get::<_,i64>(0)?,"events":r.get::<_,i64>(1)?,"agents":r.get::<_,i64>(2)?})))?;
    v["history"]["database_bytes"] = json!(db.0.query_row(
        "SELECT page_count*page_size FROM pragma_page_count,pragma_page_size",
        [],
        |r| r.get::<_, i64>(0)
    )?);
    ensure!(
        v["history"]["agents"] == count
            && v["history"]["shared_plans"] == 1
            && db.history(1, 0)?["events"]
                .as_array()
                .and_then(|a| a.last())
                .is_some_and(|e| e["result"] == v["result"]),
        "invalid fleet audit trail"
    );
    ensure!(
        v["result"] == count * (count + 1) / 2
            && v["spent"] == required
            && v["budget"]["settled"] == required
            && v["remaining"] == budget - required,
        "incomplete fleet: {v}"
    );
    v["capacity"] = json!({"available_parallelism":cpus,"startup_slots":slots,"darwin_pressure":cfg!(target_os="macos").then_some(pressure),"leases_per_live_cpu":LEASES_PER_CPU,"worker_ceiling":limits[0],"lease_ceiling":limits[1],"batch_limit":batch});
    v["disk"] = json!({"planned":planned_disk,"settled":disk_snapshot(dir.path())?});
    v["workers"] = json!(totals);
    v["elapsed_ms"] = json!(start.elapsed().as_millis());
    v["mode"] = json!("offline-map-reduce");
    if let Some(report) = assessment {
        v["evaluation"] = report;
    }
    Ok(v)
}
