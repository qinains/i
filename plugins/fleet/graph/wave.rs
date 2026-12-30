//! A trusted local multiplexer receives one bounded wave at a time.
//! Each job still owns its own immutable ticket and independent charge.
use super::*;

pub const MAX_WAVE: usize = 16;

/// One reply opportunity, bound to the issuing graph and authorization.
/// No transaction or lock survives the handoff to the caller.
pub struct Wave<'a> {
    graph: &'a mut Graph,
    access: &'a coordinator::Access<'a>,
    frame: Value,
}

impl Graph {
    pub fn pool_origin(&self) -> Result<Value> {
        let origin = self.origin()?;
        ensure!(
            !self.dynamic && origin["delegate"] != true && self.runner_status()?.is_null(),
            "expected unmanaged static graph"
        );
        Ok(origin)
    }

    pub fn wave<'a>(
        &'a mut self,
        worker: &str,
        width: usize,
        access: &'a coordinator::Access<'a>,
    ) -> Result<Option<Wave<'a>>> {
        ensure!(
            (1..=MAX_WAVE).contains(&width) && !self.dynamic,
            "expected a bounded static wave"
        );
        let _guard = access.authorize()?;
        let tx = self.inner.write()?;
        let origin = self.pool_origin()?;
        ensure!(
            origin == *access.from && self.limits()? == access.limits,
            "unexpected wave scope"
        );
        let leases = Coordinator::claim_in(
            &tx,
            worker,
            now(),
            TTL,
            width as i64,
            Self::slots,
            Queue::Agent,
        )?;
        if leases.is_empty() {
            tx.commit()?;
            return Ok(None);
        }
        let mut jobs = Vec::with_capacity(leases.len());
        let mut evidence = std::collections::BTreeMap::new();
        for lease in &leases {
            let mut item = self.assignment(lease)?;
            let dependencies = item["dependencies"]
                .as_array_mut()
                .context("missing dependencies")?;
            for dependency in dependencies {
                let id = dependency[0].as_i64().context("missing evidence id")?;
                evidence.entry(id).or_insert_with(|| dependency[1].take());
                *dependency = json!(id);
            }
            jobs.push(item);
        }
        let frame = json!({"jobs":jobs,"context":self.shared_context()?,"origin":origin,"evidence":evidence});
        Coordinator::dispatch_in(&tx, &leases, now())?;
        access.check()?;
        tx.commit()?;
        Ok(Some(Wave {
            graph: self,
            access,
            frame,
        }))
    }
}

impl Wave<'_> {
    pub fn frame(&self) -> &Value {
        &self.frame
    }

    /// Validate the complete, ordered ticket set before entering SQLite.
    /// Revocation can retain evidence, never unlock children.
    pub fn settle(self, results: Vec<(Ticket, String)>) -> Result<()> {
        let Self {
            graph,
            access,
            frame,
        } = self;
        let jobs = frame["jobs"].as_array().context("missing wave jobs")?;
        ensure!(
            jobs.len() == results.len()
                && jobs
                    .iter()
                    .zip(&results)
                    .all(|(job, (ticket, _))| job["ticket"] == json!(ticket)),
            "unexpected pool receipts"
        );
        let guard = access.authorize();
        let tx = graph.inner.write()?;
        let checked = guard.and_then(|guard| access.check().map(|_| guard));
        for (ticket, answer) in results {
            Graph::store_receipt(&tx, &ticket, &answer, checked.is_ok())?;
        }
        tx.commit()?;
        checked?;
        Ok(())
    }
}
