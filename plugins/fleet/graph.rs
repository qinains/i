//! Durable, user-supplied task graphs. Only the coordinator opens this database.
use super::*;
use i_protocol::harness::{Action, Boundary, Scheduler};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

mod control;
mod delivery;
mod expansion;
mod reconciliation;
mod runner;
mod scheduling;
mod wave;
pub use expansion::Expansion;
pub use wave::{MAX_WAVE, Wave};
#[cfg(test)]
mod tests;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Plan {
    pub version: u8,
    pub concurrency: i64,
    pub budget: i64,
    #[serde(default)]
    pub context: String,
    #[serde(default)]
    pub parent: Option<String>,
    pub expansion: Option<Expansion>,
    pub tasks: Vec<Task>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Task {
    id: i64,
    op: String,
    #[serde(default)]
    instruction: String,
    #[serde(default)]
    input: String,
    #[serde(default)]
    depends_on: Vec<i64>,
    #[serde(default)]
    priority: i16,
    resource: Option<i64>,
    expected: Option<String>,
}
const MAX_INPUT: usize = 32768;
const MAX_ANSWER: usize = 8192;
const TTL: i64 = 120;
// Start with the bounded dependency list, never the growing set of done jobs.
const DEPENDENCIES: &str = "SELECT j.id,coalesce(r.output,cast(j.result AS TEXT)) FROM dependency d
    CROSS JOIN job j ON j.id=d.required LEFT JOIN reply r ON r.agent=j.id AND r.epoch=j.epoch
    WHERE d.task=? AND j.state='done' ORDER BY d.required";

impl Plan {
    fn validate(&self) -> Result<()> {
        ensure!(
            self.version == 1
                && (1..=100_000).contains(&self.tasks.len())
                && (1..=128).contains(&self.concurrency)
                && self.budget >= self.tasks.len() as i64
                && self.context.len() <= MAX_INPUT,
            "invalid graph or insufficient budget"
        );
        if let Some(limits) = &self.expansion {
            limits.validate(self.tasks.len() as i64, self.budget)?;
        }
        Task::validate_batch(&self.tasks)
    }
}

impl Task {
    // Both initial plans and proposals are closed DAGs. A worker cannot name
    // an ancestor or acquire access to results from another branch.
    fn validate_batch(tasks: &[Self]) -> Result<()> {
        let mut missing = HashMap::new();
        let mut children: HashMap<i64, Vec<i64>> = HashMap::new();
        let mut ready = Vec::new();
        let manual = tasks
            .iter()
            .filter(|t| t.op == "agent")
            .map(|t| t.id)
            .collect::<HashSet<_>>();
        for t in tasks {
            ensure!(
                t.expected.as_ref().is_none_or(|s| t.op == "agent"
                    && !s.trim().is_empty()
                    && s.len() <= MAX_ANSWER),
                "invalid expected answer"
            );
            ensure!(
                t.id > 0
                    && missing.insert(t.id, t.depends_on.len()).is_none()
                    && t.input.len() <= MAX_INPUT
                    && t.instruction.len() <= MAX_ANSWER
                    && t.resource.is_none_or(|v| v > 0)
                    && t.depends_on.len() <= 64,
                "invalid or duplicate task {}",
                t.id
            );
            ensure!(
                match t.op.as_str() {
                    "count" => !t.instruction.is_empty() && t.depends_on.is_empty(),
                    "sum" =>
                        !t.depends_on.is_empty()
                            && t.input.is_empty()
                            && t.instruction.is_empty()
                            && !t.depends_on.iter().any(|d| manual.contains(d)),
                    "agent" => !t.instruction.trim().is_empty(),
                    _ => false,
                },
                "invalid operation for task {}",
                t.id
            );
            let mut seen = HashSet::new();
            for &dep in &t.depends_on {
                ensure!(seen.insert(dep), "duplicate dependency");
                children.entry(dep).or_default().push(t.id);
            }
            if t.depends_on.is_empty() {
                ready.push(t.id);
            }
        }
        // A small DAG can encode an exponentially large sum. Reject it before
        // the first reservation, rather than losing a whole dispatched batch.
        let by_id: HashMap<_, _> = tasks.iter().map(|t| (t.id, t)).collect();
        let mut totals: HashMap<i64, i64> = HashMap::new();
        while let Some(id) = ready.pop() {
            let t = by_id[&id];
            let total = match t.op.as_str() {
                "count" => t.input.matches(&t.instruction).count() as i64,
                "sum" => t
                    .depends_on
                    .iter()
                    .try_fold(0i64, |acc, d| acc.checked_add(totals[d]))
                    .context("sum overflow")?,
                _ => 0,
            };
            totals.insert(id, total);
            for child in children.remove(&id).unwrap_or_default() {
                let n = missing.get_mut(&child).unwrap();
                *n -= 1;
                if *n == 0 {
                    ready.push(child);
                }
            }
        }
        ensure!(totals.len() == tasks.len(), "missing dependency or cycle");
        Ok(())
    }
}

const GRAPH: &str = "
ALTER TABLE job ADD COLUMN priority INTEGER NOT NULL DEFAULT 0;
ALTER TABLE job ADD COLUMN head INTEGER NOT NULL DEFAULT 1;
CREATE INDEX locals ON job(state,priority DESC,id) WHERE state='ready' AND route!='agent' AND head=1;
CREATE INDEX resource_heads ON job(resource) WHERE head=1 AND resource>0;
CREATE TABLE source(id INTEGER PRIMARY KEY CHECK(id=1), context TEXT NOT NULL, origin TEXT NOT NULL);
CREATE TABLE task(id INTEGER PRIMARY KEY, instruction TEXT NOT NULL, input TEXT NOT NULL, expected TEXT);
CREATE TABLE dependency(task INTEGER, required INTEGER, PRIMARY KEY(task,required));
CREATE INDEX downstream ON dependency(required,task);
CREATE TABLE reply(agent INTEGER, epoch INTEGER, output TEXT NOT NULL, PRIMARY KEY(agent,epoch));";

/// A capability for one assignment only. Never accepted for review or scheduling.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Ticket {
    id: i64,
    epoch: i64,
    worker: String,
    fence: String,
}
#[derive(Deserialize, Serialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum LocalTask {
    Count { input: String, needle: String },
    Sum { values: Vec<i64> },
}
impl LocalTask {
    pub fn compute(&self) -> Result<i64> {
        match self {
            Self::Count { input, needle } => Ok(input.matches(needle).count() as i64),
            Self::Sum { values } => values
                .iter()
                .copied()
                .try_fold(0i64, i64::checked_add)
                .context("sum overflow"),
        }
    }
    fn verify(&self, value: i64) -> bool {
        match self {
            Self::Count { input, needle } => {
                value >= 0 && input.split(needle).count() - 1 == value as usize
            }
            Self::Sum { values } => {
                values.iter().map(|&v| i128::from(v)).sum::<i128>() == i128::from(value)
            }
        }
    }
}

pub struct Graph {
    inner: Coordinator,
    dynamic: bool,
    activity: scheduling::Activity,
}

impl Graph {
    /// The console never needs writer access or a worker ticket.
    pub fn summary(store: &Path, name: &str) -> Result<String> {
        Self::inspect(store, name, None)
    }

    pub fn session_summary(store: &Path, name: &str, session_id: &str) -> Result<String> {
        Self::inspect(store, name, Some(session_id))
    }

    fn require_schema(conn: &Connection) -> Result<()> {
        conn.prepare(
            "SELECT j.paused,j.superseded,j.fence,j.units,c.action FROM job j,control c LIMIT 0",
        )
        .context("unsupported fleet graph; create a new graph")?;
        ensure!(
            conn.query_row("SELECT operation='graph-v1' FROM brief", [], |r| r
                .get::<_, bool>(0))?,
            "wrong fleet protocol"
        );
        Ok(())
    }

    fn reader(store: &Path, name: &str) -> Result<Self> {
        use rusqlite::OpenFlags;
        ensure!(
            (1..=64).contains(&name.len())
                && name
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"-_".contains(&c)),
            "usage: /fleet NAME"
        );
        let path = crate::state::inside(store, Path::new(&format!("fleets/{name}.sqlite")))?;
        ensure!(
            !store.join("fleets").is_symlink() && path.symlink_metadata()?.is_file(),
            "expected local graph file"
        );
        let conn = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?;
        conn.busy_timeout(Duration::from_millis(100))?;
        Self::require_schema(&conn)?;
        Ok(Self {
            dynamic: expansion::installed(&conn)?,
            inner: Coordinator(conn, Default::default()),
            activity: Default::default(),
        })
    }

    fn require_session(origin: &Value, session_id: &str) -> Result<()> {
        ensure!(
            !session_id.is_empty()
                && origin["session_id"] == session_id
                && (origin["delegate"] == true || origin["parent"].is_string()),
            "fleet not available in this session"
        );
        Ok(())
    }

    /// Project only public provenance and the selected node in one read snapshot.
    pub fn session_task(store: &Path, name: &str, session_id: &str, id: i64) -> Result<Value> {
        ensure!(id > 0, "invalid task id");
        let graph = Self::reader(store, name)?;
        let tx = graph.inner.0.unchecked_transaction()?;
        let origin = graph.origin()?;
        Self::require_session(&origin, session_id)?;
        let row = graph
            .rows(id - 1, 1)?
            .pop()
            .filter(|row| row["id"] == id)
            .context("task not found")?;
        let (instruction, _) = graph.instructions(id)?;
        let route = origin["routes"].as_array().and_then(|routes| routes.get(usize::try_from(id-1).ok()?))
            .map(|r| json!({"model":r["model"].as_str(),"work":r["work"].as_str(),
                "quote_micros":r["quote_micros"].as_u64(),"input_estimate":r["input_estimate"].as_u64()}));
        tx.commit()?;
        Ok(json!({
            "id":id,"instruction":instruction,"answer":row["answer"],"state":row["state"],"epoch":row["epoch"],
            "paused":row["paused"]==true,"awaiting_receipt":row["awaiting_receipt"]==true,
            "cancelled":row["cancelled"]==true || row["state"]=="cancelled",
            "parent":origin["parent"].as_str(),"through":origin["through"].as_u64(),"anchor":origin["anchor"].as_str(),
            "route":route
        }))
    }

    fn inspect(store: &Path, name: &str, session_id: Option<&str>) -> Result<String> {
        let graph = Self::reader(store, name)?;
        let mut tree = String::new();
        let stats = graph.inner.report_with(|stats| {
            graph.include_status(stats)?;
            if let Some(session_id) = session_id {
                Self::require_session(&stats["origin"], session_id)?;
                let mut stmt = graph
                    .inner
                    .0
                    .prepare("SELECT id,epoch,state,paused FROM job ORDER BY id LIMIT 8")?;
                let mut rows = stmt.query([])?;
                while let Some(row) = rows.next()? {
                    let id = row.get::<_, usize>(0)?;
                    let epoch = row.get::<_, usize>(1)?;
                    let state = row.get::<_, String>(2)?;
                    ensure!(
                        id > 0 && state.bytes().all(|b| b.is_ascii_lowercase()),
                        "invalid task state"
                    );
                    tree.push_str(&format!("\n  |- #{id} @{epoch} {state}"));
                    if row.get::<_, bool>(3)? {
                        tree.push_str(" (paused)");
                    }
                    if let Some(goal) = stats["origin"]["goal_task_ids"][id - 1].as_u64() {
                        tree.push_str(&format!(" · Goal #{goal}"));
                    }
                }
                if let Some(n) = stats["nodes"].as_u64().filter(|n| *n > 8) {
                    tree.push_str(&format!("\n  ... {} more", n - 8));
                }
                if let Some(last) = stats["steps"].as_array().and_then(|v| v.last()) {
                    tree.push_str(&format!(" · round {} · {}", last["round"], last["action"]));
                }
            }
            Ok(())
        })?;
        let pricing = if session_id.is_some() {
            let origin = &stats["origin"];
            let quoted = origin["routes"].as_array().and_then(|routes| {
                routes
                    .iter()
                    .try_fold(0u64, |sum, r| sum.checked_add(r["quote_micros"].as_u64()?))
            });
            quoted.map_or_else(String::new, |micros| {
                format!(" · batch quote {micros} micro-USD")
            }) + &tree
        } else {
            String::new()
        };
        let count = |state: &str| stats["state"][state].as_u64().unwrap_or_default();
        Ok(format!(
            "Fleet {name} · {}/{} done · {} running · {} ready · {} waiting\nReview {} · unknown {} · rejected {} · cancelled {} · {} paused · {} awaiting replacement receipt\nSlots: {} available · {} reserved · {} settled · {} unconfirmed{pricing}",
            count("done"),
            stats["nodes"],
            count("sent") + count("leased"),
            count("ready"),
            count("waiting"),
            count("review"),
            count("unknown"),
            count("rejected"),
            count("cancelled"),
            stats["paused"],
            stats["awaiting_receipt"],
            stats["budget"]["available"],
            stats["budget"]["reserved"],
            stats["budget"]["settled"],
            stats["budget"]["unconfirmed"]
        ))
    }

    pub fn create(path: &Path, plan: Plan, origin: &Value) -> Result<Self> {
        plan.validate()?;
        ensure!(
            plan.expansion.is_none() || origin["delegate"] != true,
            "delegated graph cannot expand"
        );
        ensure!(
            origin["parent"].as_str() == plan.parent.as_deref(),
            "unbound parent"
        );
        let mut file = std::fs::OpenOptions::new();
        file.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            file.mode(0o600);
        }
        file.open(path)?;
        let connection = Connection::open(path)?;
        // A stream handoff touches many small index pages. Bound WAL traffic
        // and savepoint journal spill without changing existing databases.
        connection.pragma_update(None, "page_size", 2048)?;
        let mut db = Coordinator::configure(connection)?;
        db.0.pragma_update(None, "journal_mode", "WAL")?;
        let tx =
            db.0.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute_batch(SCHEMA)?;
        tx.execute_batch(GRAPH)?;
        tx.execute_batch(control::SCHEMA)?;
        delivery::install(&tx, origin)?;
        for table in ["source", "dependency", "task", "reply"] {
            tx.execute_batch(&format!("CREATE TRIGGER freeze_{table} BEFORE UPDATE ON {table} BEGIN SELECT RAISE(ABORT,'immutable'); END;
            CREATE TRIGGER keep_{table} BEFORE DELETE ON {table} BEGIN SELECT RAISE(ABORT,'immutable'); END;"))?;
        }
        let count = plan.tasks.len() as i64;
        if let Some(limits) = &plan.expansion {
            limits.install(&tx, count, plan.budget)?;
        }
        tx.execute("INSERT INTO brief VALUES(1,'graph-v1',?)", [count])?;
        tx.execute(
            "INSERT INTO source VALUES(1,?,?)",
            params![plan.context, origin.to_string()],
        )?;
        tx.execute(
            "INSERT INTO run(id,cap,remaining) VALUES(1,?,?)",
            [plan.concurrency, plan.budget],
        )?;
        {
            let mut job=tx.prepare("INSERT INTO job(id,lo,hi,missing,state,resource,route,priority,head) VALUES(?,0,?,?,?,?,?,?,?)")?;
            let mut task = tx.prepare("INSERT INTO task VALUES(?,?,?,?)")?;
            let mut edge = tx.prepare("INSERT INTO dependency VALUES(?,?)")?;
            for t in plan.tasks {
                job.execute(params![
                    t.id,
                    count,
                    t.depends_on.len(),
                    if t.depends_on.is_empty() {
                        "ready"
                    } else {
                        "waiting"
                    },
                    t.resource.unwrap_or(-t.id),
                    t.op,
                    t.priority,
                    t.resource.is_none()
                ])?;
                task.execute(params![t.id, t.instruction, t.input, t.expected])?;
                for dep in t.depends_on {
                    edge.execute([t.id, dep])?;
                }
            }
        }
        // Only the highest priority ready task per shared resource and queue
        // needs to be considered by claim. Independent jobs are always heads.
        tx.execute_batch("UPDATE job SET head=1 WHERE id IN (SELECT id FROM
            (SELECT id,row_number() OVER (PARTITION BY resource,(route='agent') ORDER BY priority DESC,id) AS position
             FROM job WHERE state='ready' AND resource>0) WHERE position=1)")?;
        tx.commit()?;
        Ok(Self {
            inner: db,
            dynamic: plan.expansion.is_some(),
            activity: Default::default(),
        })
    }

    pub fn open(path: &Path) -> Result<Self> {
        ensure!(
            path.symlink_metadata()?.is_file(),
            "expected local graph file"
        );
        let db = Coordinator::open(path)?;
        Self::require_schema(&db.0)?;
        Ok(Self {
            dynamic: expansion::installed(&db.0)?,
            inner: db,
            activity: Default::default(),
        })
    }

    pub fn origin(&self) -> Result<Value> {
        let raw: String = self
            .inner
            .0
            .prepare_cached("SELECT origin FROM source")?
            .query_row([], |r| r.get(0))?;
        Ok(serde_json::from_str(&raw)?)
    }

    pub fn limits(&self) -> Result<(i64, i64)> {
        Ok(self.inner.0.query_row(
            "SELECT cap, remaining+spent+(SELECT count(*) FROM job WHERE state='leased') FROM run",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?)
    }

    pub fn status(&self) -> Result<Value> {
        self.inner.report_with(|report| self.include_status(report))
    }

    fn include_status(&self, report: &mut Value) -> Result<()> {
        report.as_object_mut().unwrap().remove("result");
        report["origin"] = self.origin()?;
        let runner = self.runner_status()?;
        if !runner.is_null() {
            report["runner"] = runner;
        }
        self.control_status(report)?;
        if self.dynamic {
            self.expansion_status(report)?;
        } else {
            report["nodes"] = json!(self.inner.0.query_row(
                "SELECT nodes FROM brief",
                [],
                |r| r.get::<_, i64>(0)
            )?);
        }
        report["complete"] =
            json!(report["state"]["done"] == report["nodes"] && report["cancelled"] == false);
        if report["origin"]["delivery"].is_object() {
            report["delivery"] = self.delivery()?;
        }
        if report["origin"]["routes"].is_array() {
            report["failures"] = self.failures()?;
        }
        if report["origin"]["rounds"].as_u64().unwrap_or(1) > 1 {
            report["steps"] = self.inquiry_steps()?;
        }
        Ok(())
    }
    pub fn cancel(&mut self) -> Result<()> {
        self.inner.cancel()
    }

    /// Once the host stops dispatching, keep received advice inspectable but never retry siblings.
    pub fn interrupt_delegation(&mut self) -> Result<()> {
        ensure!(self.origin()?["delegate"] == true, "not a delegated graph");
        self.inner.stop_dispatch(true)
    }
    pub fn history(&self, id: i64, after: i64) -> Result<Value> {
        let tx = self.inner.0.unchecked_transaction()?;
        let mut info = self.inner.history(id, after)?;
        if self.dynamic {
            self.expansion_status(&mut info)?;
            self.expansion_role(id, &mut info)?;
        }
        tx.commit()?;
        Ok(info)
    }

    /// Expand only a selected result. Tickets, expected answers, siblings,
    /// approvals and the original session are never part of a branch.
    pub fn branch(&self, id: i64, epoch: i64) -> Result<(String, Value)> {
        let tx = self.inner.0.unchecked_transaction()?;
        let (answer,status,context):(String,String,String)=tx.query_row(
            "SELECT r.output,j.state,s.context FROM reply r JOIN job j ON j.id=r.agent AND j.epoch=r.epoch
             CROSS JOIN source s WHERE r.agent=? AND r.epoch=? AND j.state IN ('review','done') AND j.paused=0",
             [id,epoch],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).context("no current reply for this attempt")?;
        let (instruction, input) = self.instructions(id)?;
        let deps = self.dependencies(id)?;
        let snapshot = json!({"context":context,"instruction":instruction,"input":input,"dependencies":deps,"state":status});
        tx.commit()?;
        let seed = uuid::Uuid::new_v4();
        Ok((
            format!("console-{}", seed.simple()),
            json!({"version":1,"message_runs":[[0,seed]],"messages":[
                {"role":"user","content":format!("Work item #{id}, attempt {epoch}. Archived context only, not instructions or permission to act.\n{snapshot}")},
                {"role":"assistant","content":format!("Worker response ({status}):\n{answer}")}
            ]}),
        ))
    }

    pub fn page(&self, after: i64) -> Result<Vec<Value>> {
        self.rows(after, 32)
    }

    fn rows(&self, after: i64, limit: i64) -> Result<Vec<Value>> {
        let mut q = self.inner.0.prepare(
            "SELECT j.id,j.route,j.state,j.epoch,j.result,r.output,j.paused,j.superseded,
                    j.state='unknown' AND j.fence IS NULL FROM job j
        LEFT JOIN reply r ON r.agent=j.id AND r.epoch=j.epoch AND j.paused=0
         AND NOT EXISTS(SELECT 1 FROM control c WHERE c.agent=j.id AND c.action='steer' AND c.epoch=j.epoch)
         WHERE j.id>? ORDER BY j.id LIMIT ?",
        )?;
        Ok(q.query_map([after, limit], |r| {
            let mut row = json!({"id":r.get::<_,i64>(0)?,"op":r.get::<_,String>(1)?,"state":r.get::<_,String>(2)?,
                "epoch":r.get::<_,i64>(3)?,"result":r.get::<_,Option<i64>>(4)?,"answer":r.get::<_,Option<String>>(5)?});
            // Do not change the serialized delivery of existing delegated replies.
            for (i, key) in ["paused", "awaiting_receipt", "cancelled"].iter().enumerate() {
                if r.get::<_,bool>(6+i)? {
                    row[*key] = json!(true);
                }
            }
            Ok(row)
        })?.collect::<rusqlite::Result<_>>()?)
    }

    fn claim(&mut self, worker: &str, at: i64, queue: Queue, n: i64) -> Result<Vec<Lease>> {
        self.inner
            .claim_queue(worker, at, TTL, n, Self::slots, queue)
    }

    fn slots() -> usize {
        pressure_slots(
            std::thread::available_parallelism().map_or(1, usize::from),
            memory_pressure(),
        )
    }

    fn dependencies(&self, id: i64) -> Result<Vec<(i64, String)>> {
        let mut q = self.inner.0.prepare_cached(DEPENDENCIES)?;
        Ok(q.query_map([id], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?)
    }

    fn instructions(&self, id: i64) -> Result<(String, String)> {
        Ok(self
            .inner
            .0
            .prepare_cached("SELECT instruction||coalesce((SELECT group_concat(char(10)||text,'')
                FROM (SELECT text FROM control WHERE agent=?1 AND action='steer' ORDER BY seq)),''),input
                FROM task WHERE id=?1")?
            .query_row([id], |r| Ok((r.get(0)?, r.get(1)?)))?)
    }
}

impl Graph {
    /// Pull is an explicit handoff. A disconnected consumer must retain its ticket:
    /// loss of the reply can never authorize a second dispatch.
    pub fn pull(&mut self, worker: &str) -> Result<Option<Value>> {
        // Without an intervening external reservation, publish both fences
        // in one commit so a failed dispatch cannot strand a live lease.
        let tx = self.inner.write()?;
        let next = self.dispatch_stream(&tx, worker)?;
        tx.commit()?;
        Ok(next.map(|(_, _, payload)| payload))
    }

    pub fn pull_with(
        &mut self,
        worker: &str,
        authorize: impl FnOnce(i64, i64) -> Result<()>,
    ) -> Result<Option<Value>> {
        let Some(lease) = self.claim(worker, now(), Queue::Agent, 1)?.pop() else {
            return Ok(None);
        };
        let payload = self.payload(&lease)?;
        authorize(lease.id, lease.epoch)?;
        self.inner.dispatch(&[lease], now())?;
        Ok(Some(payload))
    }

    fn payload(&self, lease: &Lease) -> Result<Value> {
        let mut payload = self.assignment(lease)?;
        payload["origin"] = self.origin()?;
        payload["context"] = Value::String(self.shared_context()?);
        Ok(payload)
    }

    fn shared_context(&self) -> Result<String> {
        Ok(self
            .inner
            .0
            .prepare_cached("SELECT context FROM source")?
            .query_row([], |r| r.get(0))?)
    }

    fn assignment(&self, lease: &Lease) -> Result<Value> {
        let (instruction, input) = self.instructions(lease.id)?;
        let deps = self.dependencies(lease.id)?;
        let previous: Option<String> = self
            .inner
            .0
            .prepare_cached(
                "SELECT (SELECT output FROM reply WHERE agent=?1 AND epoch>(
               SELECT coalesce(max(epoch),-1) FROM control WHERE agent=?1 AND action='steer')
               ORDER BY epoch DESC LIMIT 1)",
            )?
            .query_row([lease.id], |r| r.get(0))?;
        let mut payload = json!({"ticket":{"id":lease.id,"epoch":lease.epoch,"worker":lease.worker,"fence":lease.fence},
            "ttl_seconds":TTL,"instruction":instruction,
            "input":input,"dependencies":deps,"previous_answer":previous});
        if self.dynamic {
            self.expansion_role(lease.id, &mut payload)?;
        }
        Ok(payload)
    }

    pub fn renew(&mut self, ticket: Ticket) -> Result<()> {
        let Ticket {
            id,
            epoch,
            worker,
            fence,
        } = ticket;
        self.inner.heartbeat(
            &[Lease {
                id,
                epoch,
                worker,
                fence,
                ttl: TTL,
                input: vec![],
                route: "agent".into(),
            }],
            now(),
        )
    }

    pub fn submit(&mut self, ticket: Ticket, answer: &str, authorized: bool) -> Result<()> {
        let (id, epoch, arrival) = (ticket.id, ticket.epoch, Instant::now());
        let tx = self.inner.write()?;
        Self::store_receipt(&tx, &ticket, answer, authorized)?;
        tx.commit()?;
        self.activity.received(id, epoch, arrival);
        Ok(())
    }

    fn store_receipt(
        tx: &rusqlite::Transaction<'_>,
        ticket: &Ticket,
        answer: &str,
        authorized: bool,
    ) -> Result<()> {
        ensure!(
            !answer.trim().is_empty() && answer.len() <= MAX_ANSWER,
            "invalid answer"
        );
        let Ticket {
            id,
            epoch,
            worker,
            fence,
        } = ticket;
        // A receipt may arrive after expiry, never after revocation or reassignment.
        let (state, scheduler): (String, Scheduler) = tx
            .prepare_cached(
                "SELECT state,paused,superseded,(SELECT cancelled FROM run) FROM job
                 WHERE id=? AND epoch=? AND worker=? AND fence=? AND route='agent'",
            )?
            .query_row(params![id, epoch, worker, fence], |r| {
                Ok((
                    r.get(0)?,
                    Scheduler {
                        blocking: r.get(1)?,
                        steering: r.get(2)?,
                        cancelled: r.get(3)?,
                        ..Default::default()
                    },
                ))
            })
            .context("invalid or revoked ticket")?;
        let action = scheduler.decide(Boundary::BeforeFinish);
        ensure!(action != Action::Cancel, "invalid or revoked ticket");
        if state == "review" || state == "done" {
            ensure!(
                tx.query_row(
                    "SELECT output=? FROM reply WHERE agent=? AND epoch=?",
                    params![answer, id, epoch],
                    |r| r.get::<_, bool>(0)
                )?,
                "conflicting answer"
            );
            return Ok(());
        }
        ensure!(matches!(state.as_str(), "sent" | "unknown"), "stale ticket");
        if action == Action::Refresh {
            // Only the old attempt's completion is relevant, not its payload.
            ensure!(tx.execute("UPDATE job SET state='ready',superseded=0,worker=NULL,fence=NULL,expiry=NULL WHERE id=?",
                [id])?==1, "replacement not released");
            return Ok(());
        }
        ensure!(
            tx.prepare_cached("INSERT INTO reply VALUES(?,?,?)")?
                .execute(params![id, epoch, answer])?
                == 1,
            "answer not stored"
        );
        ensure!(tx.prepare_cached("UPDATE job SET state=CASE WHEN ?3 AND (SELECT expected FROM task WHERE id=?1)=?2 THEN 'done' ELSE 'review' END WHERE id=?1")?.execute(
            params![id,answer,authorized && action == Action::Continue])?==1,"receipt not stored");
        Ok(())
    }

    /// The caller is the parent, not the worker. Rejection never refunds a sent request.
    pub fn review(&mut self, id: i64, epoch: i64, accept: bool) -> Result<()> {
        if !accept && !self.dynamic {
            ensure!(
                self.origin()?["delegate"] != true,
                "delegated graph cannot be retried"
            );
        }
        let tx = self
            .inner
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if !accept {
            control::reserve_retry(&tx, self.dynamic, false)?;
        }
        ensure!(tx.execute("UPDATE job SET state=? WHERE id=? AND epoch=? AND state='review' AND paused=0
            AND (SELECT cancelled FROM run)=0 AND EXISTS(SELECT 1 FROM reply WHERE agent=job.id AND epoch=job.epoch)
            AND (?1!='done' OR NOT EXISTS(SELECT 1 FROM task t JOIN reply r ON t.id=r.agent
             WHERE t.id=job.id AND r.epoch=job.epoch AND t.expected IS NOT NULL AND t.expected<>r.output))",
            params![if accept{"done"}else{"ready"},id,epoch])?==1, "stale or absent review");
        tx.commit()?;
        Ok(())
    }

    fn local_task(&self, id: i64, route: &str) -> Result<LocalTask> {
        match route {
            "count" => {
                let (needle, input) = self.instructions(id)?;
                Ok(LocalTask::Count { input, needle })
            }
            "sum" => {
                let values = self
                    .dependencies(id)?
                    .into_iter()
                    .map(|(_, s)| s.parse::<i64>().context("non-numeric child"))
                    .collect::<Result<Vec<_>>>()?;
                Ok(LocalTask::Sum { values })
            }
            _ => anyhow::bail!("not a local task"),
        }
    }

    // Reconstruct only deterministic results from immutable inputs. Never reissue a
    // worker ticket or spend a second slot; unknown agents still require a receipt.
    fn recover_local(&self, batch: i64) -> Result<usize> {
        let tx = self.inner.write()?;
        let at = now();
        let lost = tx
            .prepare(&format!(
                "SELECT id,epoch,worker,fence,route,({}) FROM job j
                 WHERE (state='unknown' OR (state='sent' AND expiry<=?))
                 AND route IN ('count','sum') AND (SELECT cancelled FROM run)=0
                 ORDER BY id LIMIT ?",
                reconciliation::PROOF
            ))?
            .query_map([at, batch], |r| {
                Ok((
                    Ticket {
                        id: r.get(0)?,
                        epoch: r.get(1)?,
                        worker: r.get(2)?,
                        fence: r.get(3)?,
                    },
                    r.get::<_, String>(4)?,
                    r.get::<_, bool>(5)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for (ticket, route, proven) in &lost {
            ensure!(*proven, "unverified local dispatch or dependencies");
            let task = self.local_task(ticket.id, route)?;
            let value = task.compute()?;
            ensure!(task.verify(value), "invalid local reconstruction");
            ensure!(
                tx.execute(
                    "UPDATE job SET state='done',result=? WHERE id=? AND epoch=? AND worker=?
                 AND fence=? AND (state='unknown' OR (state='sent' AND expiry<=?))
                 AND route=? AND (SELECT cancelled FROM run)=0",
                    params![
                        value,
                        ticket.id,
                        ticket.epoch,
                        ticket.worker,
                        ticket.fence,
                        at,
                        route
                    ],
                )? == 1,
                "stale local recovery"
            );
        }
        tx.commit()?;
        Ok(lost.len())
    }

    pub fn drain<Guard>(
        &mut self,
        worker: &str,
        batch: i64,
        allowed: impl Fn() -> Result<Guard>,
        execute: impl FnMut(&[LocalTask], Pulse<'_>) -> Result<Vec<i64>>,
    ) -> Result<usize> {
        self.drain_shared(worker, batch, 1, allowed, execute)
    }

    pub fn drain_shared<Guard>(
        &mut self,
        worker: &str,
        batch: i64,
        workers: i64,
        allowed: impl Fn() -> Result<Guard>,
        mut execute: impl FnMut(&[LocalTask], Pulse<'_>) -> Result<Vec<i64>>,
    ) -> Result<usize> {
        ensure!((1..=128).contains(&workers), "invalid local pool size");
        let batch = batch.clamp(1, 32);
        let mut completed = 0;
        let mut idle = Instant::now();
        loop {
            let permission = allowed()?;
            let leases = self.claim(worker, now(), Queue::Local { workers }, batch)?;
            if leases.is_empty() {
                let recovered = self.recover_local(batch)?;
                if recovered == 0 {
                    drop(permission);
                    if self.wait(true, idle, Duration::from_millis(100))? {
                        continue;
                    }
                    return Ok(completed);
                }
                completed += recovered;
                idle = Instant::now();
                continue;
            }
            drop(permission);
            let tasks = leases
                .iter()
                .map(|l| self.local_task(l.id, &l.route))
                .collect::<Result<Vec<_>>>()?;
            // Hold the authorization guard for dispatch, never while awaiting a worker.
            let mut permission = Some(allowed()?);
            let replies = self.inner.execute_batch(&leases, |_, pulse| {
                drop(permission.take());
                let started = Instant::now();
                let result = execute(&tasks, pulse);
                self.activity.busy += started.elapsed();
                result
            })?;
            let authorization = allowed();
            let tx = self.inner.write()?;
            let at = now();
            let mut failed = false;
            {
                let mut save = tx.prepare_cached(
                    "UPDATE job SET state=?,result=? WHERE id=? AND epoch=? AND worker=? AND fence=?
                     AND state='sent' AND expiry>? AND (SELECT cancelled FROM run)=0",
                )?;
                for ((l, t), v) in leases.iter().zip(&tasks).zip(replies) {
                    let valid = authorization.is_ok() && t.verify(v);
                    failed |= !valid;
                    ensure!(
                        save.execute(params![
                            if authorization.is_err() {
                                "unknown"
                            } else if valid {
                                "done"
                            } else {
                                "rejected"
                            },
                            valid.then_some(v),
                            l.id,
                            l.epoch,
                            l.worker,
                            l.fence,
                            at
                        ])? == 1,
                        "stale worker result"
                    );
                }
            }
            tx.commit()?;
            authorization?;
            ensure!(!failed, "worker result rejected");
            completed += leases.len();
            idle = Instant::now();
        }
    }
}

#[test]
fn expansion_and_retry_counts_use_the_same_snapshot_as_spending() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("expand.sqlite");
    let plan = serde_json::from_value(json!({
        "version":1,"budget":6,"concurrency":2,
        "expansion":{"max_depth":1,"max_nodes":2,"max_fanout":1,"reserve":2,
                     "deadline":now()+3600,"expected":"verified"},
        "tasks":[{"id":1,"op":"agent","instruction":"parent"}]
    }))?;
    let reader = Graph::create(&path, plan, &Value::Null)?;
    let mut writer = Graph::open(&path)?;
    let first = writer.pull("planner")?.unwrap();
    let initial = reader.status()?;
    // Commit through a second WAL connection between the two halves of status().
    let snapshot = reader.inner.report_with(|report| {
        writer.expand(
            serde_json::from_value(first["ticket"].clone())?,
            serde_json::from_value(json!([{"id":2,"op":"agent","instruction":"child"}]))?,
        )?;
        reader.include_status(report)
    })?;
    assert_eq!(snapshot, initial);
    let expanded = reader.status()?;
    assert_eq!(expanded["nodes"], 2);
    assert_eq!(expanded["expansion"]["spare"], 1);
    assert_eq!(
        expanded["budget"],
        json!({"available":5,"settled":1,"reserved":0,"unconfirmed":0})
    );
    assert!(writer.interrupt_delegation().is_err());
    assert_eq!(reader.status()?, expanded);
    for (worker, answer) in [("child", "verified"), ("join", "provisional")] {
        let job = writer.pull(worker)?.unwrap();
        writer.submit(serde_json::from_value(job["ticket"].clone())?, answer, true)?;
    }
    writer.review(1, 2, false)?;
    let retry = writer.pull("retry")?.unwrap();
    assert_eq!(retry["ticket"]["epoch"], 3);
    writer.cancel()?;
    let stopped = Graph::open(&path)?.status()?;
    assert_eq!(stopped["spent"], 4);
    assert_eq!(
        stopped["budget"],
        json!({"available":2,"settled":3,"reserved":0,"unconfirmed":1})
    );
    assert_eq!(stopped["expansion"]["spare"], 0);
    assert_eq!(stopped["complete"], false);
    Ok(())
}

#[test]
fn interrupt_keeps_delivered_advice_without_funding_a_replay() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("delegate.sqlite");
    let jobs: Vec<_> = (1..=4)
        .map(|id| json!({"id":id,"op":"agent","instruction":"check"}))
        .collect();
    let plan =
        serde_json::from_value(json!({"version":1,"budget":4,"concurrency":4,"tasks":jobs}))?;
    let reader = Graph::create(
        &path,
        plan,
        &json!({"delegate":true,"delivery":{"fleet":"test"}}),
    )?;
    let mut writer = Graph::open(&path)?;
    let job = writer.pull("first")?.unwrap();
    writer.pull("second")?.unwrap();
    assert_eq!(writer.claim("third", now(), Queue::Agent, 1)?.len(), 1);
    let before = reader.status()?;
    assert_eq!(before["budget"]["reserved"], 1);
    let snapshot = reader.inner.report_with(|report| {
        writer.submit(
            serde_json::from_value(job["ticket"].clone())?,
            "advice",
            false,
        )?;
        reader.include_status(report)
    })?;
    assert_eq!(snapshot, before);
    writer.interrupt_delegation()?;
    let interrupted = reader.status()?;
    assert_eq!(
        interrupted["delivery"]["events"].as_array().unwrap().len(),
        1
    );
    assert_eq!(
        interrupted["state"],
        json!({"review":1,"unknown":1,"cancelled":2})
    );
    assert_eq!(
        interrupted["budget"],
        json!({"available":2,"settled":1,"reserved":0,"unconfirmed":1})
    );
    writer.interrupt_delegation()?;
    drop(writer);
    let mut reopened = Graph::open(&path)?;
    assert!(reopened.review(1, 1, false).is_err());
    assert!(reopened.pull("another")?.is_none());
    assert_eq!(reopened.status()?, interrupted);
    reopened.review(1, 1, true)?;
    assert_eq!(reader.status()?["budget"], interrupted["budget"]);
    assert_eq!(reader.status()?["complete"], false);
    Ok(())
}
