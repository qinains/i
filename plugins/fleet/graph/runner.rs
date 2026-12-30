//! A single opt-in local runner, fenced in the same transaction as dispatch.
use super::*;

// Keep paid attempts valid across a takeover. Only issuing fresh work requires
// the current generation, including leases claimed before a stop.
const INSTALL: &str = "
CREATE TABLE IF NOT EXISTS runner(id INTEGER PRIMARY KEY CHECK(id=1),generation INTEGER NOT NULL,
    state TEXT NOT NULL,token TEXT,updated INTEGER NOT NULL) STRICT;
CREATE TRIGGER IF NOT EXISTS runner_fence BEFORE UPDATE OF state ON job
    WHEN NEW.state IN ('leased','sent') BEGIN
    UPDATE runner SET updated=unixepoch() WHERE state='running'
       AND instr(NEW.worker,'runner-'||generation||'-')=1;
    SELECT CASE WHEN changes()!=1 THEN RAISE(ABORT,'runner changed; check status') END;
END;
CREATE TRIGGER IF NOT EXISTS runner_cancel AFTER UPDATE OF cancelled ON run WHEN NEW.cancelled=1 BEGIN
    UPDATE runner SET state='stopped',token=NULL,updated=unixepoch()
      WHERE state IN ('starting','running','sleeping');
END;";

impl Graph {
    pub fn runner_status(&self) -> Result<Value> {
        let db = &self.inner.0;
        if !db.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='runner')",
            [],
            |r| r.get::<_, bool>(0),
        )? {
            return Ok(Value::Null);
        }
        Ok(db.query_row(
            "SELECT generation,state,updated,
                state IN ('starting','running','sleeping') AND unixepoch()-updated>120
                FROM runner WHERE id=1",
            [],
            |r| {
                Ok(json!({
                    "generation":r.get::<_,i64>(0)?, "state":r.get::<_,String>(1)?,
                    "updated":r.get::<_,i64>(2)?, "possibly_stale":r.get::<_,bool>(3)?
                }))
            },
        )?)
    }

    pub fn start_runner(&self, action: &str) -> Result<(i64, String)> {
        let tx = self.inner.write()?;
        ensure!(
            !self.dynamic
                && self.origin()?["delegate"] != true
                && tx.query_row(
                    "SELECT cancelled=0 AND EXISTS(SELECT 1 FROM job WHERE state!='done')
                AND NOT EXISTS(SELECT 1 FROM job WHERE route NOT IN ('count','sum')
                    OR state IN ('cancelled','rejected')) FROM run",
                    [],
                    |r| r.get::<_, bool>(0)
                )?,
            "runner requires an unfinished static count/sum graph"
        );
        let prior = self.runner_status()?;
        ensure!(
            matches!(
                (action, prior["state"].as_str()),
                ("start", None)
                    | ("resume", Some("stopped" | "failed"))
                    | ("takeover", Some("starting" | "running" | "sleeping"))
            ),
            "runner state changed; check status"
        );
        if prior.is_null() {
            tx.execute_batch(INSTALL)?;
        }
        let launch = tx.query_row("INSERT INTO runner VALUES(1,1,'starting',lower(hex(randomblob(16))),unixepoch())
            ON CONFLICT(id) DO UPDATE SET generation=generation+1,state='starting',token=excluded.token,
                updated=excluded.updated RETURNING generation,token", [], |r|Ok((r.get(0)?,r.get(1)?)))?;
        tx.commit()?;
        Ok(launch)
    }

    pub fn attach_runner(&self, token: &str) -> Result<i64> {
        self.inner
            .0
            .query_row(
                "UPDATE runner SET state='running',updated=unixepoch()
            WHERE state='starting' AND token=? RETURNING generation",
                [token],
                |r| r.get(0),
            )
            .context("invalid or retired runner")
    }

    // Every pool connection reopens the path. Do not follow a replacement
    // graph, even if its generation counter happens to match.
    pub fn check_runner(&self, generation: i64, token: &str) -> Result<()> {
        ensure!(self.inner.0.query_row(
            "SELECT EXISTS(SELECT 1 FROM runner WHERE state='running' AND generation=? AND token=?)",
            params![generation,token],|r| r.get::<_,bool>(0))?, "runner graph changed");
        Ok(())
    }

    pub fn runner_state(&self, generation: i64, phase: &str) -> Result<()> {
        ensure!(
            matches!(phase, "running" | "sleeping" | "finished" | "failed"),
            "invalid runner phase"
        );
        ensure!(self.inner.0.execute("UPDATE runner SET state=?1,updated=unixepoch(),
                token=CASE WHEN ?1 IN ('running','sleeping') THEN token END
            WHERE generation=?2 AND (state IN ('running','sleeping') OR (state='starting' AND ?1='failed'))",
            params![phase,generation])? == 1, "runner retired");
        Ok(())
    }

    pub fn stop_runner(&self) -> Result<()> {
        ensure!(
            !self.runner_status()?.is_null()
                && self.inner.0.execute(
                    "UPDATE runner SET state='stopped',token=NULL,updated=unixepoch()
            WHERE state IN ('running','sleeping','starting')",
                    []
                )? == 1,
            "no active runner"
        );
        Ok(())
    }

    pub fn local_availability(&self) -> Result<&'static str> {
        self.probe(true)
    }
}
