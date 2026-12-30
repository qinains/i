//! Workers can propose a closed subgraph, never change the root's spending policy.
use super::*;
use rusqlite::Transaction;

#[cfg(test)]
mod tests;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Expansion {
    max_depth: i64,
    max_fanout: i64,
    max_nodes: i64,
    deadline: i64,
    reserve: i64,
    expected: Option<String>,
}

// Each ready or waiting node has one outstanding dispatch included in the
// original budget. Growth consumes one more for the returning parent, retries
// consume one each. Track this balance without recounting a 100k-node queue.
const SCHEMA: &str = "
CREATE TABLE expansion(
    id INTEGER PRIMARY KEY CHECK(id=1), max_depth INTEGER NOT NULL, max_fanout INTEGER NOT NULL,
    max_nodes INTEGER NOT NULL, deadline INTEGER NOT NULL, reserve INTEGER NOT NULL,
    expected TEXT, nodes INTEGER NOT NULL CHECK(nodes<=max_nodes),
    spare INTEGER NOT NULL CHECK(spare>=0));
CREATE TRIGGER expansion_deadline BEFORE UPDATE OF state,expiry ON job
 WHEN NEW.state IN ('leased','sent') AND unixepoch()>=(SELECT deadline FROM expansion)
 BEGIN SELECT RAISE(ABORT,'fleet deadline elapsed'); END;
CREATE TRIGGER expansion_retry BEFORE UPDATE OF state ON job
 WHEN OLD.state='review' AND NEW.state='ready' BEGIN
 UPDATE expansion SET spare=spare-1 WHERE spare>0 AND deadline>unixepoch();
 SELECT CASE WHEN changes()<>1 THEN RAISE(ABORT,'retry beyond deadline or reserve') END;
END;";

impl Expansion {
    pub(super) fn validate(&self, nodes: i64, budget: i64) -> Result<()> {
        ensure!(
            (1..=32).contains(&self.max_depth)
                && (1..=64).contains(&self.max_fanout)
                && (nodes..=100_000).contains(&self.max_nodes)
                && self.deadline > now()
                && (2..=budget - nodes).contains(&self.reserve)
                && self
                    .expected
                    .as_ref()
                    .is_none_or(|s| !s.trim().is_empty() && s.len() <= MAX_ANSWER),
            "invalid expansion limits, deadline or reserve"
        );
        Ok(())
    }

    pub(super) fn install(&self, tx: &Transaction<'_>, nodes: i64, budget: i64) -> Result<()> {
        tx.execute_batch(SCHEMA)?;
        tx.execute(
            "INSERT INTO expansion VALUES(1,?,?,?,?,?,?,?,?)",
            params![
                self.max_depth,
                self.max_fanout,
                self.max_nodes,
                self.deadline,
                self.reserve,
                self.expected,
                nodes,
                budget - nodes - self.reserve
            ],
        )?;
        Ok(())
    }
}

pub(super) fn installed(conn: &Connection) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='expansion')",
        [],
        |r| r.get(0),
    )?)
}

impl Graph {
    pub(super) fn expansion_role(&self, id: i64, value: &mut Value) -> Result<()> {
        self.inner.0.query_row(
            "SELECT parent,lo,EXISTS(SELECT 1 FROM job WHERE parent=?1) FROM job WHERE id=?1",
            [id],
            |r| {
                value["parent"] = json!(r.get::<_, Option<i64>>(0)?);
                value["depth"] = json!(r.get::<_, i64>(1)?);
                value["expanded"] = json!(r.get::<_, bool>(2)?);
                Ok(())
            },
        )?;
        Ok(())
    }

    pub(super) fn expansion_status(&self, report: &mut Value) -> Result<()> {
        self.inner.0.query_row(
            "SELECT nodes,max_depth,max_fanout,max_nodes,deadline,reserve,spare FROM expansion",
            [],
            |r| {
                let deadline: i64 = r.get(4)?;
                report["nodes"] = json!(r.get::<_, i64>(0)?);
                report["expansion"] = json!({
                    "max_depth":r.get::<_,i64>(1)?, "max_fanout":r.get::<_,i64>(2)?,
                    "max_nodes":r.get::<_,i64>(3)?, "deadline":deadline, "expired":deadline<=now(),
                    "reserve":r.get::<_,i64>(5)?, "spare":r.get::<_,i64>(6)?
                });
                Ok(())
            },
        )?;
        Ok(())
    }

    /// One split per node, bound to its live attempt. The original, already
    /// charged request returns a proposal, not a result or a success vote.
    pub fn expand(&mut self, ticket: Ticket, mut tasks: Vec<Task>) -> Result<Value> {
        let arrival = Instant::now();
        ensure!(self.dynamic, "expansion disabled");
        ensure!((1..=64).contains(&tasks.len()), "invalid expansion size");
        let n = tasks.len() as i64;
        Task::validate_batch(&tasks)?;
        let mut distinct = HashSet::new();
        let mut ready = 0;
        for task in &mut tasks {
            task.depends_on.sort_unstable();
            ready += usize::from(task.depends_on.is_empty());
            ensure!(
                task.expected.is_none()
                    && distinct.insert((
                        &task.op,
                        task.instruction.trim(),
                        &task.input,
                        &task.depends_on
                    )),
                "duplicate task or worker-supplied acceptance criteria"
            );
        }
        let Ticket {
            id,
            epoch,
            worker,
            fence,
        } = ticket;
        let tx = self.inner.write()?;
        let (depth, initial, resource, priority, expected): (i64,i64,i64,i16,Option<String>) = tx.query_row(
            "SELECT j.lo+1,j.hi,j.resource,j.priority,e.expected FROM job j CROSS JOIN expansion e
             WHERE j.id=?1 AND j.epoch=?2 AND j.worker=?3 AND j.fence=?4 AND j.route='agent'
             AND j.state='sent' AND j.expiry>unixepoch() AND (SELECT cancelled FROM run)=0
             AND j.paused=0 AND j.superseded=0
             AND NOT EXISTS(SELECT 1 FROM job WHERE parent=?1)
             AND j.lo<e.max_depth AND ?5<=e.max_fanout
             AND ?5+(SELECT count(*) FROM dependency WHERE task=?1)<=64",
            params![id,epoch,worker,fence,n],
            |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?)),
        ).context("expired, stale, repeated or excessive expansion")?;
        let nodes: i64 = tx
            .query_row(
                "UPDATE expansion SET nodes=nodes+?1,spare=spare-?1-1
             WHERE nodes+?1<=max_nodes AND spare>?1 AND deadline>unixepoch() RETURNING nodes",
                [n],
                |r| r.get(0),
            )
            .context("expansion exceeds node limit, deadline or root budget")?;
        {
            let mut job = tx.prepare(
                "INSERT INTO job(id,parent,lo,hi,missing,state,resource,route,priority,head)
                 VALUES(?,?,?,?,?,'waiting',?,?,?,?)",
            )?;
            let mut task = tx.prepare("INSERT INTO task VALUES(?,?,?,?)")?;
            let mut edge = tx.prepare("INSERT INTO dependency VALUES(?,?)")?;
            for t in tasks {
                ensure!(
                    resource < 0 || t.resource.is_none_or(|v| v == resource),
                    "child cannot replace inherited resource"
                );
                let inherited = (resource > 0).then_some(resource).or(t.resource);
                let check = if t.op == "agent" {
                    expected.as_deref()
                } else {
                    None
                };
                ensure!(
                    job.execute(params![
                        t.id,
                        id,
                        depth,
                        initial,
                        t.depends_on.len(),
                        inherited.unwrap_or(-t.id),
                        t.op,
                        t.priority.min(priority),
                        inherited.is_none()
                    ])? == 1
                        && task.execute(params![t.id, t.instruction, t.input, check])? == 1,
                    "child not created"
                );
                for dep in t.depends_on {
                    ensure!(edge.execute([t.id, dep])? == 1, "dependency not created");
                }
                ensure!(edge.execute([id, t.id])? == 1, "parent edge not created");
            }
        }
        // Transition through waiting to reuse the existing priority/resource
        // triggers, including competition against heads in unrelated branches.
        ensure!(
            tx.execute(
                "UPDATE job SET state='ready' WHERE parent=? AND missing=0",
                [id]
            )? == ready,
            "child not ready"
        );
        ensure!(
            tx.execute(
                "UPDATE job SET state='waiting',missing=?,worker=NULL,fence=NULL,expiry=NULL
             WHERE id=? AND expiry>unixepoch() AND (SELECT deadline FROM expansion)>unixepoch()",
                [n, id],
            )? == 1,
            "expansion expired"
        );
        tx.commit()?;
        self.activity.received(id, epoch, arrival);
        Ok(json!({"expanded":true,"id":id,"epoch":epoch,"added":n,"nodes":nodes}))
    }
}
