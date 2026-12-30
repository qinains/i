//! Per-attempt inbox. The SQLite trigger and reply share one commit. Acknowledging
//! a checkpoint is separate and idempotent; it never creates another assignment.
use super::*;

pub(super) fn install(tx: &rusqlite::Transaction<'_>, origin: &Value) -> Result<()> {
    if origin["rounds"].as_u64().unwrap_or(1) > 1 {
        tx.execute_batch("CREATE TABLE inquiry(agent INTEGER, epoch INTEGER, round INTEGER, action TEXT, digest TEXT, PRIMARY KEY(agent,epoch,round)) STRICT;")?;
    }
    if origin["routes"].is_array() {
        tx.execute_batch("CREATE TABLE failure(agent INTEGER, epoch INTEGER, kind TEXT NOT NULL, PRIMARY KEY(agent,epoch));")?;
    }
    if origin["delivery"].is_object() {
        ensure!(
            origin["delegate"] == true,
            "only delegated graphs can deliver"
        );
        tx.execute_batch(
            "CREATE TABLE delivery(
            sequence INTEGER PRIMARY KEY, agent INTEGER NOT NULL, epoch INTEGER NOT NULL,
            acknowledged INTEGER NOT NULL DEFAULT 0, UNIQUE(agent,epoch));
            CREATE TRIGGER notify_receipt AFTER INSERT ON reply BEGIN
                INSERT INTO delivery(agent,epoch) VALUES(NEW.agent,NEW.epoch);
            END;",
        )?;
    }
    Ok(())
}

impl Graph {
    /// Foreground native analysis already has its inputs. Commit ready replies
    /// and the next contiguous tickets together, before polling any provider.
    /// On error the owner must still submit valid replies separately, never resend.
    pub fn handoff_delegates(
        &mut self,
        receipts: &[(Ticket, String)],
        first: usize,
        width: usize,
        check: &dyn Fn() -> Result<()>,
    ) -> Result<Vec<Ticket>> {
        ensure!(width <= 4 && receipts.len() <= 4, "invalid native window");
        let tx = self.inner.write()?;
        let origin = self.origin()?;
        ensure!(
            origin["delegate"] == true
                && origin["delivery"].is_null()
                && origin["goal_task_ids"].is_null()
                && origin["rounds"] == 1,
            "expected plain foreground delegation"
        );
        for (ticket, answer) in receipts {
            Self::store_receipt(&tx, ticket, answer, false)?;
        }
        let mut tickets = Vec::with_capacity(width);
        if width != 0 {
            let leases = Coordinator::claim_in(
                &tx,
                "native",
                now(),
                TTL,
                width as i64,
                Self::slots,
                Queue::Agent,
            )?;
            ensure!(leases.len() == width, "incomplete native assignment");
            for lease in &leases {
                ensure!(
                    first.checked_add(tickets.len()) == Some(lease.id as usize) && lease.epoch == 1,
                    "unexpected native assignment"
                );
                tickets.push(Ticket {
                    id: lease.id,
                    epoch: lease.epoch,
                    worker: lease.worker.clone(),
                    fence: lease.fence.clone(),
                });
            }
            Coordinator::dispatch_in(&tx, &leases, now())?;
            check()?;
        }
        tx.commit()?;
        Ok(tickets)
    }

    /// One metadata-only checkpoint per metered response. The digest is
    /// diagnostic, never a capability to repeat or resume a paid request.
    pub fn checkpoint_inquiry(
        &self,
        ticket: &Ticket,
        round: usize,
        action: &str,
        digest: &str,
    ) -> Result<()> {
        ensure!(
            matches!(action, "read" | "search" | "correct" | "question" | "final")
                && digest.len() == 64
                && digest.bytes().all(|b| b.is_ascii_hexdigit())
                && (1..=4).contains(&round)
                && self.origin()?["rounds"].as_u64().unwrap_or(0) >= round as u64,
            "invalid inquiry step"
        );
        ensure!(
            self.inner.0.execute(
                "INSERT INTO inquiry SELECT id,epoch,?1,?2,?3 FROM job
            WHERE id=?4 AND epoch=?5 AND worker=?6 AND fence=?7 AND state='sent'
            AND (SELECT count(*) FROM inquiry WHERE agent=?4 AND epoch=?5)=?1-1",
                params![
                    round,
                    action,
                    digest,
                    ticket.id,
                    ticket.epoch,
                    ticket.worker,
                    ticket.fence
                ]
            )? == 1,
            "stale inquiry"
        );
        Ok(())
    }

    pub(super) fn inquiry_steps(&self) -> Result<Value> {
        let rows=self.inner.0.prepare("SELECT agent,epoch,round,action,digest FROM inquiry ORDER BY round LIMIT 4")?
            .query_map([],|r|Ok(json!({"id":r.get::<_,usize>(0)?,"epoch":r.get::<_,usize>(1)?,"round":r.get::<_,usize>(2)?,"action":r.get::<_,String>(3)?,"sha256":r.get::<_,String>(4)?})))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(json!(rows))
    }

    /// Keep a category only, never provider diagnostics, prompts or credentials.
    pub fn record_failure(&self, ticket: &Ticket, kind: &str) -> Result<()> {
        ensure!(
            matches!(
                kind,
                "network"
                    | "service"
                    | "rate_limit"
                    | "tool"
                    | "acceptance"
                    | "model"
                    | "policy"
                    | "budget"
                    | "cancelled"
                    | "unknown"
            ),
            "invalid failure category"
        );
        ensure!(
            self.inner.0.execute(
                "INSERT INTO failure SELECT id,epoch,? FROM job
            WHERE id=? AND epoch=? AND worker=? AND fence=? AND state IN ('sent','unknown')",
                params![kind, ticket.id, ticket.epoch, ticket.worker, ticket.fence]
            )? == 1,
            "stale failure receipt"
        );
        Ok(())
    }

    pub(super) fn failures(&self) -> Result<Value> {
        let mut counts = json!({});
        let mut stmt = self
            .inner
            .0
            .prepare("SELECT kind,count(*) FROM failure GROUP BY kind")?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            counts[row.get::<_, String>(0)?] = json!(row.get::<_, i64>(1)?);
        }
        Ok(counts)
    }
    pub fn delivery(&self) -> Result<Value> {
        let scope = self.origin()?["delivery"].take();
        ensure!(scope.is_object(), "not a background fleet");
        let mut stmt = self
            .inner
            .0
            .prepare("SELECT sequence,agent,epoch,acknowledged FROM delivery ORDER BY sequence")?;
        let events = stmt.query_map([], |r| Ok(json!({
            "event_id":format!("{}:{}:{}",scope["fleet"].as_str().unwrap_or_default(), r.get::<_,i64>(1)?, r.get::<_,i64>(2)?),
            "sequence":r.get::<_,i64>(0)?, "id":r.get::<_,i64>(1)?,
            "epoch":r.get::<_,i64>(2)?, "acknowledged":r.get::<_,bool>(3)?
        })))?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(json!({"scope":scope, "events":events}))
    }

    pub fn confirm_delivery(&mut self, scope: &Value) -> Result<()> {
        ensure!(
            scope.is_object() && self.origin()?["delivery"] == *scope,
            "delivery belongs to a different turn or goal"
        );
        let tx = self
            .inner
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let complete: bool = tx.query_row(
            "SELECT cancelled=0 AND
            (SELECT count(*) FROM delivery d JOIN job j ON j.id=d.agent AND j.epoch=d.epoch
             WHERE j.state IN ('review','done'))=(SELECT nodes FROM brief) FROM run",
            [],
            |r| r.get(0),
        )?;
        ensure!(complete, "incomplete delivery");
        tx.execute(
            "UPDATE delivery SET acknowledged=1 WHERE acknowledged=0",
            [],
        )?;
        tx.commit()?;
        Ok(())
    }
}

#[test]
fn receipt_and_event_commit_together_and_retry_only_confirms_the_same_revision() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("a.sqlite");
    let scope = json!({"session_id":"s","turn_id":"t","goal_id":"g","goal_revision":1,"fleet":"a"});
    let plan = || {
        serde_json::from_value(json!({"version":1,"concurrency":2,"budget":2,"tasks":[
        {"id":1,"op":"agent","instruction":"a"},{"id":2,"op":"agent","instruction":"b"}]}))
        .unwrap()
    };
    let mut g = Graph::create(&path, plan(), &json!({"delegate":true,"delivery":scope}))?;
    let one = g.pull("a")?.unwrap();
    let two = g.pull("b")?.unwrap();
    let send = |graph: &mut Graph, job: &Value| {
        graph.submit(
            serde_json::from_value(job["ticket"].clone())?,
            "reply",
            false,
        )
    };
    g.inner.0.execute_batch("CREATE TEMP TRIGGER fail BEFORE INSERT ON delivery BEGIN SELECT RAISE(ABORT,'disk error'); END;")?;
    assert!(send(&mut g, &two).is_err());
    assert_eq!(g.delivery()?["events"], json!([]));
    assert_eq!(g.status()?["budget"]["unconfirmed"], 2);
    drop(g);
    let mut g = Graph::open(&path)?;
    send(&mut g, &two)?;
    assert!(g.confirm_delivery(&scope).is_err());
    send(&mut g, &one)?;
    send(&mut g, &two)?;
    drop(g);
    let mut g = Graph::open(&path)?;
    let first = g.delivery()?;
    assert_eq!(
        first["events"],
        json!([
            {"event_id":"a:2:1","sequence":1,"id":2,"epoch":1,"acknowledged":false},
            {"event_id":"a:1:1","sequence":2,"id":1,"epoch":1,"acknowledged":false}
        ])
    );
    for key in ["session_id", "turn_id", "fleet", "goal_id", "goal_revision"] {
        let mut stale = scope.clone();
        stale[key] = json!("changed");
        assert!(g.confirm_delivery(&stale).is_err());
        assert_eq!(g.delivery()?, first);
    }
    g.confirm_delivery(&scope)?;
    g.confirm_delivery(&scope)?;
    assert!(
        g.delivery()?["events"]
            .as_array()
            .unwrap()
            .iter()
            .all(|e| e["acknowledged"] == true)
    );
    assert_eq!(g.status()?["budget"]["settled"], 2);
    let mut plain = Graph::create(&dir.path().join("b"), plan(), &Value::Null)?;
    assert!(plain.delivery().is_err());
    assert!(plain.confirm_delivery(&scope).is_err());
    Ok(())
}
