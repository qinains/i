use super::*;

// Neither a job row by itself nor the absence of a reply proves dispatch.
// Only the audited attempt and already-verified dependencies are usable.
pub(super) const PROOF: &str = "
    j.fence IS NOT NULL AND j.missing=0 AND j.route IN ('count','sum')
    AND (SELECT cancelled FROM run)=0
    AND EXISTS(SELECT 1 FROM event e WHERE e.agent=j.id AND e.epoch=j.epoch
               AND e.worker=j.worker AND e.state='sent')
    AND NOT EXISTS(SELECT 1 FROM dependency d LEFT JOIN job p ON p.id=d.required
                   WHERE d.task=j.id AND (p.result IS NULL OR p.state!='done'))";

impl Graph {
    /// No migrations, expiry, authorization grants, or worker capabilities.
    pub fn reconciliation(store: &Path, name: &str) -> Result<Value> {
        let graph = Self::reader(store, name)?;
        let mut report = graph.inner.report_with(|report| {
            report.as_object_mut().unwrap().remove("result");
            report["delegated"] = json!(graph.origin()?["delegate"] == true);
            report["receipts"] = graph.inner.0.query_row(
                &format!(
                    "SELECT count(*) FILTER(WHERE state='sent' AND expiry>?1),
                    count(*) FILTER(WHERE state='sent' AND expiry<=?1),
                    count(*) FILTER(WHERE state='unknown'),
                    count(*) FILTER(WHERE (state='unknown' OR expiry<=?1) AND {PROOF}),
                    count(*) FILTER(WHERE route='agent' AND fence IS NOT NULL)
                    FROM job j WHERE state IN ('sent','unknown')"
                ),
                [now()],
                |r| {
                    Ok(json!({
                        "in_flight":r.get::<_,usize>(0)?, "expired":r.get::<_,usize>(1)?,
                        "unknown":r.get::<_,usize>(2)?, "recoverable":r.get::<_,usize>(3)?,
                        "awaiting_agent":r.get::<_,usize>(4)?
                    }))
                },
            )?;
            Ok(())
        })?;
        report["ledger"] = json!(ledger::totals(store, name)?);
        let mut steps = Vec::new();
        if report["receipts"]["in_flight"] != 0 {
            steps.push("Wait for active workers; never replay a sent request.".to_owned());
        }
        if report["receipts"]["recoverable"] != 0 {
            steps.push(format!("i --fleet reconcile {name} apply"));
        }
        if report["receipts"]["awaiting_agent"] != 0
            && report["cancelled"] == false
            && report["delegated"] == false
        {
            steps.push(format!(
                "i --fleet submit {name} (original ticket and actual receipt only)"
            ));
        }
        if report["budget"]["unconfirmed"] != 0 {
            steps.push(format!(
                "i --fleet results {name} (unverified attempts stay charged)"
            ));
        }
        if report["ledger"]["pending"].as_u64().unwrap_or_default() > 0 {
            let count = ledger::reconcile_usage(store, name, false)?;
            report["ledger"]["recoverable"] = json!(count);
            if count > 0 {
                steps.push(format!("i --fleet reconcile {name} receipts"));
            }
            steps.push("Missing provider usage stays reserved. Do not retry or refund.".to_owned());
        }
        report["next"] = json!(steps);
        Ok(report)
    }

    pub fn reconcile_local(&self) -> Result<usize> {
        ensure!(
            self.origin()?["delegate"] != true,
            "delegated receipts require provider evidence"
        );
        self.recover_local(32)
    }
}
