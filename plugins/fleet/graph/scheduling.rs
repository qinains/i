//! A worker with no current ticket observes WAL commits without holding a
//! lease, a writer transaction or the caller's authorization guard.
use super::*;

pub(super) struct Activity {
    started: Instant,
    pub(super) busy: Duration,
    outstanding: Option<(i64, i64, Instant)>,
    queued: Duration,
    wakeups: u64,
}

impl Default for Activity {
    fn default() -> Self {
        Self {
            started: Instant::now(),
            busy: Duration::ZERO,
            outstanding: None,
            queued: Duration::ZERO,
            wakeups: 0,
        }
    }
}

impl Activity {
    fn issued(&mut self, (id, epoch, work): (i64, i64, Value)) -> Value {
        self.outstanding = Some((id, epoch, Instant::now()));
        work
    }

    pub(super) fn received(&mut self, agent: i64, attempt: i64, arrival: Instant) {
        if let Some((id, epoch, start)) = self.outstanding
            && (agent, attempt) == (id, epoch)
        {
            self.busy += arrival.duration_since(start);
            self.outstanding = None;
        }
    }
}

impl Graph {
    /// Only a dedicated stream connection keeps temporary savepoint pages
    /// in memory. The database, WAL and FULL commit fence stay on disk.
    pub fn open_stream(path: &Path) -> Result<Self> {
        let graph = Self::open(path)?;
        graph.inner.0.pragma_update(None, "temp_store", "MEMORY")?;
        Ok(graph)
    }

    /// One worker per handle. Busy is the observed worker round trip, not CPU
    /// utilization. Queue wait excludes the worker and write-lock acquisition.
    pub fn metrics(&self) -> Value {
        let elapsed = self.activity.started.elapsed();
        let busy = self.activity.busy;
        json!({
            "elapsed_us":elapsed.as_micros(), "busy_us":busy.as_micros(),
            "busy_ratio":busy.as_secs_f64()/elapsed.as_secs_f64().max(f64::EPSILON),
            "queue_wait_us":self.activity.queued.as_micros(),
            "lock_wait_us":self.inner.1.get().as_micros(), "wakeups":self.activity.wakeups
        })
    }

    /// Single-ticket streaming only. A wakeup is a hint, never a dispatch.
    pub fn pull_wait<Guard>(
        &mut self,
        worker: &str,
        budget: Duration,
        allowed: impl FnMut() -> Result<Guard>,
    ) -> Result<Option<Value>> {
        self.pull_checked(worker, budget, allowed, || Ok(()))
    }

    pub fn pull_stream(
        &mut self,
        worker: &str,
        budget: Duration,
        access: &coordinator::Access<'_>,
    ) -> Result<Option<Value>> {
        self.pull_checked(worker, budget, || access.authorize(), || access.check())
    }

    fn pull_checked<Guard>(
        &mut self,
        worker: &str,
        budget: Duration,
        mut allowed: impl FnMut() -> Result<Guard>,
        recheck: impl Fn() -> Result<()>,
    ) -> Result<Option<Value>> {
        ensure!(
            self.activity.outstanding.is_none(),
            "outstanding stream ticket"
        );
        let idle = Instant::now();
        loop {
            let work = {
                let _guard = allowed()?;
                let tx = self.inner.write()?;
                let work = self.dispatch_stream(&tx, worker)?;
                recheck()?;
                tx.commit()?;
                work
            };
            if let Some(work) = work {
                return Ok(Some(self.activity.issued(work)));
            }
            if !self.wait(false, idle, budget.min(Duration::from_secs(5)))? {
                return Ok(None);
            }
        }
    }

    /// Accept exactly the outstanding answer. If another ticket is immediately
    /// available, hand it off only after both changes have committed.
    pub fn answer_stream(
        &mut self,
        ticket: Ticket,
        answer: &str,
        access: &coordinator::Access<'_>,
    ) -> Result<Option<Value>> {
        ensure!(
            matches!(self.activity.outstanding, Some((id, epoch, _))
                if (id, epoch) == (ticket.id, ticket.epoch)),
            "unexpected stream ticket"
        );
        let arrival = Instant::now();
        let authorization = access.authorize();
        let tx = self.inner.write()?;
        // Take the Goal lock before SQLite and release it before the next pull.
        // Only read-only checks may run with the writer held.
        if !access.from.is_null() || authorization.is_err() {
            let authorization = authorization.and_then(|guard| access.check().map(|_| guard));
            Self::store_receipt(&tx, &ticket, answer, authorization.is_ok())?;
            tx.commit()?;
            self.activity.received(ticket.id, ticket.epoch, arrival);
            authorization?;
            return Ok(None);
        }
        // Nothing is published until commit. On denial undo even a tentative
        // dependency unlock; on dispatch failure keep only the original reply.
        tx.execute_batch("SAVEPOINT handoff")?;
        Self::store_receipt(&tx, &ticket, answer, true)?;
        let next = self.dispatch_stream(&tx, &ticket.worker);
        let checked = access.check();
        if next.is_err() || checked.is_err() {
            tx.execute_batch("ROLLBACK TO handoff")?;
            Self::store_receipt(&tx, &ticket, answer, checked.is_ok())?;
        }
        tx.commit()?;
        self.activity.received(ticket.id, ticket.epoch, arrival);
        checked?;
        Ok(next?.map(|work| self.activity.issued(work)))
    }

    // Unlike pull_with, a stream has no external authorization/ledger callback
    // between lease and send. Keep both audit events, but commit only once.
    pub(super) fn dispatch_stream(
        &self,
        tx: &rusqlite::Transaction<'_>,
        worker: &str,
    ) -> Result<Option<(i64, i64, Value)>> {
        let Some(lease) =
            Coordinator::claim_in(tx, worker, now(), TTL, 1, Self::slots, Queue::Agent)?.pop()
        else {
            return Ok(None);
        };
        let payload = self.payload(&lease)?;
        Coordinator::dispatch_in(tx, std::slice::from_ref(&lease), now())?;
        Ok(Some((lease.id, lease.epoch, payload)))
    }

    /// Describes this worker queue, not whether the entire graph succeeded.
    pub fn availability(&self) -> Result<&'static str> {
        self.probe(false)
    }

    pub(super) fn probe(&self, local: bool) -> Result<&'static str> {
        let tx = self.inner.0.unchecked_transaction()?;
        let route = if local {
            "route!='agent'"
        } else {
            "route='agent'"
        };
        let (cancelled, cap, remaining, active): (bool, i64, i64, i64) = tx.query_row(
            "SELECT cancelled,cap,remaining,
                (SELECT count(*) FROM job WHERE state IN ('leased','sent') AND expiry>unixepoch())
             FROM run",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )?;
        if cancelled
            || !tx.query_row(
                &format!(
                    "SELECT EXISTS(SELECT 1 FROM job WHERE {route} AND state IN
             ('ready','waiting','review','leased','sent','unknown','rejected')
             AND (state!='unknown' OR fence IS NOT NULL))"
                ),
                [],
                |r| r.get::<_, bool>(0),
            )?
        {
            return Ok("finished");
        }
        if local
            && tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM job WHERE route!='agent' AND
             (state='unknown' OR (state='sent' AND expiry<=unixepoch())))",
                [],
                |r| r.get::<_, bool>(0),
            )?
        {
            return Ok("ready");
        }
        let expired = self.dynamic
            && tx.query_row("SELECT deadline<=unixepoch() FROM expansion", [], |r| {
                r.get::<_, bool>(0)
            })?;
        if !expired && active < cap && tx.query_row(&format!(
            "SELECT EXISTS(SELECT 1 FROM job j WHERE {route} AND head=1 AND paused=0
             AND state='ready' AND units<=? AND NOT EXISTS (
              SELECT 1 FROM job x WHERE x.resource=j.resource AND x.state IN ('leased','sent','unknown')))
             OR EXISTS(SELECT 1 FROM job WHERE {route} AND state='leased' AND expiry<=unixepoch())"),
            [remaining], |r| r.get::<_,bool>(0))? && active < Coordinator::lease_cap(cap,Self::slots()) {
            return Ok("ready");
        }
        Ok(if active > 0 { "temporary" } else { "human" })
    }

    pub(super) fn wait(&mut self, local: bool, idle: Instant, budget: Duration) -> Result<bool> {
        let mut last = None;
        let mut delay = Duration::from_millis(2);
        while idle.elapsed() < budget {
            let version: i64 = self
                .inner
                .0
                .query_row("PRAGMA data_version", [], |r| r.get(0))?;
            let key = (version, now());
            if last != Some(key) {
                match self.probe(local)? {
                    "ready" => {
                        self.activity.wakeups += 1;
                        return Ok(true);
                    }
                    "temporary" => last = Some(key),
                    _ => return Ok(false),
                }
            }
            let start = Instant::now();
            std::thread::sleep(delay.min(budget.saturating_sub(idle.elapsed())));
            self.activity.queued += start.elapsed();
            delay = (delay * 2).min(Duration::from_millis(32));
        }
        Ok(false)
    }
}
