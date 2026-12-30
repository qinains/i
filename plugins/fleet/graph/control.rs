//! Parent-only branch controls. The paid attempt keeps its fence and resource
//! until an actual receipt, even when its answer is no longer wanted.
use super::*;
use rusqlite::Transaction;

pub(super) const SCHEMA: &str = "
ALTER TABLE job ADD COLUMN paused INTEGER NOT NULL DEFAULT 0;
ALTER TABLE job ADD COLUMN superseded INTEGER NOT NULL DEFAULT 0;
CREATE INDEX interventions ON job(paused,superseded) WHERE paused OR superseded;
CREATE TABLE control(seq INTEGER PRIMARY KEY,agent INTEGER NOT NULL,epoch INTEGER NOT NULL,action TEXT NOT NULL,text TEXT);
CREATE INDEX directives ON control(agent,seq) WHERE action='steer';
CREATE TRIGGER freeze_control BEFORE UPDATE ON control BEGIN SELECT RAISE(ABORT,'immutable'); END;
CREATE TRIGGER keep_control BEFORE DELETE ON control BEGIN SELECT RAISE(ABORT,'immutable'); END;
CREATE TRIGGER record_control AFTER INSERT ON control BEGIN
 INSERT INTO event(agent,epoch,state) VALUES(NEW.agent,NEW.epoch,NEW.action||':'||NEW.seq);
 SELECT CASE WHEN changes()<>1 THEN RAISE(ABORT,'missing control event') END;
END;
CREATE TRIGGER stop_controls AFTER UPDATE OF cancelled ON run WHEN NEW.cancelled=1 BEGIN
 UPDATE job SET paused=0,superseded=0 WHERE paused OR superseded;
END;
CREATE INDEX agents ON job(state,priority DESC,id) WHERE state='ready' AND route='agent' AND head=1 AND paused=0;
CREATE INDEX resource_queue ON job(resource,(route='agent'),priority DESC,id) WHERE state='ready' AND resource>0 AND paused=0;
CREATE TRIGGER advance_head AFTER UPDATE OF state,paused ON job
 WHEN NEW.resource>0 AND (OLD.state!=NEW.state OR OLD.paused!=NEW.paused)
 AND (OLD.state='ready' OR NEW.state='ready') BEGIN
 UPDATE job SET head=0 WHERE head=1 AND resource>0 AND resource=NEW.resource AND (route='agent')=(NEW.route='agent');
 UPDATE job SET head=1 WHERE id=(SELECT id FROM job WHERE resource>0 AND resource=NEW.resource
 AND (route='agent')=(NEW.route='agent') AND state='ready' AND paused=0 ORDER BY priority DESC,id LIMIT 1);
END;
CREATE TRIGGER unlock AFTER UPDATE OF state ON job WHEN NEW.state='done' AND OLD.state!='done' BEGIN
 UPDATE job SET missing=missing-1, state=CASE WHEN missing=1 THEN 'ready' ELSE 'waiting' END
 WHERE id IN (SELECT task FROM dependency WHERE required=NEW.id) AND state='waiting' AND missing>0;
 SELECT CASE WHEN changes()<>(SELECT count(*) FROM dependency d WHERE d.required=NEW.id
   AND NOT EXISTS(SELECT 1 FROM job j WHERE j.id=d.task AND j.state='cancelled'))
 THEN RAISE(ABORT,'dependency not released') END;
END;";

pub(super) fn reserve_retry(tx: &Transaction<'_>, dynamic: bool, inflight: bool) -> Result<()> {
    if !dynamic {
        ensure!(
            tx.query_row(
                "SELECT remaining>(SELECT count(*) FROM job WHERE state IN ('ready','waiting'))
            +(SELECT coalesce(sum(superseded),0) FROM job WHERE paused OR superseded) FROM run",
                [],
                |r| r.get::<_, bool>(0)
            )?,
            "retry would spend another task's reservation"
        );
    } else if inflight {
        // review -> ready is already charged by the expansion_retry trigger.
        ensure!(
            tx.execute(
                "UPDATE expansion SET spare=spare-1 WHERE spare>0 AND deadline>unixepoch()",
                []
            )? == 1,
            "replacement beyond deadline or reserve"
        );
    }
    Ok(())
}

fn cancel_branch(tx: &Transaction<'_>, id: i64) -> Result<()> {
    // Descendants of an unfinished node cannot have started. UNION handles
    // shared joins once, without walking upstream into independent work.
    const AFFECTED: &str = "WITH RECURSIVE blocked(id) AS (
        SELECT ?1 UNION SELECT d.task FROM blocked b JOIN dependency d ON d.required=b.id)";
    let expected: usize = tx.query_row(
        &format!("{AFFECTED} SELECT count(*) FROM blocked"),
        [id],
        |r| r.get(0),
    )?;
    let n = tx.execute(&format!("{AFFECTED} UPDATE job SET
        state=CASE WHEN state IN ('sent','unknown') THEN 'unknown' ELSE 'cancelled' END,
        fence=NULL,paused=0,superseded=0 WHERE id IN blocked AND (id=?1 OR state IN ('waiting','cancelled'))"), [id])?;
    ensure!(n == expected, "incomplete branch cancellation");
    Ok(())
}

impl Graph {
    /// Host scheduler only. Never retire an outbound request as unsent.
    pub fn retire_delegate(&mut self, id: i64, epoch: i64) -> Result<()> {
        ensure!(self.origin()?["delegate"] == true, "not a delegated graph");
        let tx = self.inner.write()?;
        ensure!(tx.execute("UPDATE job SET state='cancelled', fence=NULL WHERE id=? AND epoch=? AND route='agent' AND state IN ('ready','review')", [id,epoch])? == 1, "stale delegate");
        tx.execute(
            "INSERT INTO control(agent,epoch,action) VALUES(?,?,'goal_changed')",
            [id, epoch],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub(super) fn control_status(&self, report: &mut Value) -> Result<()> {
        let (paused, awaiting): (i64, i64) = if report["cancelled"] == true {
            (0, 0)
        } else {
            self.inner.0.query_row(
                "SELECT coalesce(sum(paused),0),coalesce(sum(superseded),0) FROM job WHERE paused OR superseded",
                [], |r| Ok((r.get(0)?, r.get(1)?)),
            )?
        };
        report["paused"] = json!(paused);
        report["awaiting_receipt"] = json!(awaiting);
        Ok(())
    }

    pub fn control(
        &mut self,
        id: i64,
        epoch: i64,
        action: &str,
        text: Option<&str>,
    ) -> Result<Value> {
        ensure!(
            self.origin()?["delegate"] != true,
            "delegated graph cannot be controlled"
        );
        ensure!(
            match (action, text) {
                ("pause" | "resume" | "cancel", None) => true,
                ("steer", Some(s)) => !s.trim().is_empty() && s.len() <= MAX_ANSWER,
                _ => false,
            },
            "invalid branch control"
        );
        let tx = self
            .inner
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (state, paused, superseded): (String, bool, bool) = tx
            .query_row(
                "SELECT state,paused,superseded FROM job WHERE id=? AND epoch=? AND route='agent'
             AND (SELECT cancelled FROM run)=0 AND (state IN ('ready','waiting','leased','review')
             OR (state IN ('sent','unknown') AND fence IS NOT NULL))",
                [id, epoch],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .context("stale or inactive branch")?;
        ensure!(
            action != if paused { "pause" } else { "resume" },
            "branch already in requested state"
        );
        let inflight = matches!(state.as_str(), "sent" | "unknown");
        if let Some(instruction) = text {
            if !superseded && (inflight || state == "review") {
                reserve_retry(&tx, self.dynamic, inflight)?;
            }
            let size: usize = tx.query_row("SELECT length(CAST(instruction AS BLOB))+
                coalesce((SELECT sum(1+length(CAST(text AS BLOB))) FROM control WHERE agent=?1 AND action='steer'),0)
                FROM task WHERE id=?1", [id], |r| r.get(0))?;
            ensure!(
                size + 1 + instruction.len() <= MAX_ANSWER,
                "combined instruction too large"
            );
        }
        ensure!(
            tx.execute(
                "INSERT INTO control(agent,epoch,action,text) VALUES(?,?,?,?)",
                params![id, epoch, action, text]
            )? == 1,
            "control not stored"
        );
        if state == "leased" {
            ensure!(
                tx.execute(
                    "UPDATE run SET remaining=remaining+(SELECT units FROM job WHERE id=?)",
                    [id]
                )? == 1,
                "reservation not released"
            );
        }
        if action == "cancel" {
            cancel_branch(&tx, id)?;
        } else {
            let pause = action == "pause" || (paused && action != "resume");
            let replace = superseded || (action == "steer" && inflight);
            let requeue = state == "leased" || (action == "steer" && state == "review");
            ensure!(
                tx.execute(
                    "UPDATE job SET paused=?,superseded=? WHERE id=?",
                    params![pause, replace, id]
                )? == 1,
                "branch not updated"
            );
            if requeue {
                ensure!(tx.execute("UPDATE job SET state='ready',worker=NULL,fence=NULL,expiry=NULL WHERE id=?",
                    [id])? == 1, "attempt not fenced");
            }
        }
        let result = tx.query_row(
            "SELECT state,paused,superseded,spent FROM job j CROSS JOIN run WHERE j.id=?",
            [id], |r| Ok(json!({"id":id,"epoch":epoch,"action":action,"state":r.get::<_,String>(0)?,
                "paused":r.get::<_,bool>(1)?,"awaiting_receipt":r.get::<_,bool>(2)?,"spent":r.get::<_,i64>(3)?})),
        )?;
        tx.commit()?;
        Ok(result)
    }
}
