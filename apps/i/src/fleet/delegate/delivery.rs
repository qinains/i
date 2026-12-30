use super::*;
use crate::fleet::evidence;

/// Running receipts identify candidate batches without scanning workspace
/// graphs. All delivery keys stay off the wire.
pub(super) struct Delivery {
    pub(super) scope: Value,
    pub(super) evidence: Vec<evidence::Excerpt>,
    path: PathBuf,
    session: Option<PathBuf>,
}

impl Delivery {
    pub(super) fn new(grant: &Grant, name: &str, path: &Path) -> Result<Self> {
        let session = grant
            .session
            .as_deref()
            .map(steering::session_id)
            .transpose()?;
        let mut scope = json!({
            "session_id":session.as_deref().unwrap_or(&grant.turn),
            "turn_id":grant.turn,"fleet":name,
            "goal_id":null,"goal_revision":null,
            "policy":format!("{:x}",sha2::Sha256::digest(serde_json::to_vec(&grant.stamp)?))
        });
        if let Some(inbox) = env::var_os(steering::INBOX_ENV) {
            let events = steering::timeline(Path::new(&inbox))?;
            let active = events
                .iter()
                .rev()
                .find(|e| e.turn_id == grant.turn)
                .context("missing active fleet turn")?;
            ensure!(
                session.as_ref() == Some(&active.session_id),
                "fleet inbox belongs to another session"
            );
            scope["goal_id"] = json!(active.goal_id);
            scope["goal_revision"] = json!(active.goal_revision);
            // Do not feed stale advice into a revised task, even after the
            // supervisor has already consumed the steering event.
            scope["steering"] = json!(
                events
                    .iter()
                    .rev()
                    .find(|e| e.turn_id == grant.turn && e.interrupts)
                    .map(|e| e.sequence)
            );
        }
        Ok(Self {
            scope,
            evidence: Vec::new(),
            path: path.to_owned(),
            session: grant.session.clone(),
        })
    }

    // The durable reply may already be visible while the worker is still
    // flushing timing data and publishing its FleetReady event.
    pub(super) fn pending(&self) -> Result<bool> {
        let status = Graph::open(&self.path)?.status()?;
        Ok(status["cancelled"] == false && status["state"]["review"] != status["nodes"])
    }

    pub(super) fn current(&self, grant: &Grant, api: &Api, ready: bool) -> Result<bool> {
        if self.scope != Self::new(grant, field(&self.scope, "fleet")?, &self.path)?.scope {
            return Ok(false);
        }
        if !ready {
            return Ok(true);
        }
        // A local cancellation can follow FleetReady while the parent is
        // still working. Do not write its old answer into the checkpoint.
        let mut graph = Graph::open(&self.path)?;
        let status = graph.status()?;
        if status["cancelled"] != false || status["origin"]["delivery"] != self.scope {
            return Ok(false);
        }
        let ids: Vec<usize> = status["origin"]
            .get("goal_task_ids")
            .cloned()
            .map(serde_json::from_value)
            .transpose()?
            .unwrap_or_default();
        let window = api
            .plugins
            .execution
            .lock()
            .unwrap()
            .check_window(grant.session.as_deref(), &ids);
        if !window.is_ok_and(|stamp| stamp == status["origin"]["goal_window"])
            || !evidence::current(
                &api.plugins.root,
                &self.evidence,
                &status["origin"]["evidence_proof"],
            )
        {
            graph.cancel()?;
            return Ok(false);
        }
        Ok(status["state"]["review"] == status["nodes"])
    }

    pub(super) fn receipt(&self, call: &str, body: &str, preview: &str, archive: &str) -> Value {
        let hash = |s: &str| format!("{:x}", sha2::Sha256::digest(s.as_bytes()));
        json!({"fleet":self.scope["fleet"],"call_id":call,"output_id":archive,
               "result_sha256":hash(body),"preview_sha256":hash(preview)})
    }

    fn paired_args(before: &[Value], id: &str, tool: &str) -> Option<Value> {
        let assistant = before.iter().rev().find(|r| r["role"] != "tool")?;
        if assistant["role"] != "assistant" {
            return None;
        }
        let call = assistant["tool_calls"]
            .as_array()?
            .iter()
            .find(|c| c["id"] == id && c["function"]["name"] == tool)?;
        serde_json::from_str(call["function"]["arguments"].as_str()?).ok()
    }

    fn collected(&self, rows: &[Value], body: &str) -> Result<bool> {
        let name = &self.scope["fleet"];
        for (i, row) in rows.iter().enumerate().rev() {
            let receipt = &row["_i_fleet_collection"];
            if row["role"] != "tool" || (row["content"] != body && receipt["fleet"] != *name) {
                continue;
            }
            let id = field(row, "tool_call_id")?;
            if Self::paired_args(&rows[..i], id, COLLECT) != Some(json!({"fleet":name})) {
                continue;
            }
            if row["content"] == body {
                return Ok(true);
            }
            // The archive is committed before the checkpoint. A preview, an
            // in-memory output id or a truncated pack alone is not delivery.
            let archive = field(receipt, "output_id")?;
            let session = self
                .session
                .as_deref()
                .context("missing collection session")?;
            if *receipt == self.receipt(id, body, field(row, "content")?, archive)
                && i_session::output_archive::complete(session, archive, body.len())?.as_deref()
                    == Some(body)
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    pub(super) fn saved(&self, rows: &[Value]) -> Result<bool> {
        let mut graph = Graph::open(&self.path)?;
        let name = field(&self.scope, "fleet")?;
        let body = analysis::output(&graph, name)?;
        let notice = Background::notice(name, &body);
        let found = rows.contains(&notice) || self.collected(rows, &body)?;
        if found {
            graph.confirm_delivery(&self.scope)?;
            super::fleet_event(name, i_protocol::harness::HarnessEvent::FleetDelivered);
        }
        Ok(found)
    }

    pub(super) fn recover(api: &Api, rows: &[Value]) -> Result<Vec<(Self, String)>> {
        let mut recovered = Vec::new();
        let Some(grant) = api.plugins.delegate.as_ref() else {
            return Ok(recovered);
        };
        if grant.session.is_none() || env::var_os(steering::INBOX_ENV).is_none() {
            return Ok(recovered);
        }
        let mut receipts = Self::candidates(rows, &grant.turn).peekable();
        let root = &api.plugins.root;
        if receipts.peek().is_none() || grant.check(root).is_err() {
            return Ok(recovered);
        }
        let (_, store) = i_services::paths::AppPaths::desktop()?.workspace(root, None)?;
        let mut error = None;
        for (id, name, evidence) in receipts {
            let path = state::inside(&store, Path::new(&format!("fleets/{name}.sqlite")))?;
            if !path.try_exists()? {
                continue;
            }
            // Reconcile all in-flight siblings before failing closed. One
            // unknown charge must not leave the rest indefinitely "sent".
            let mut delivery = Self::new(grant, &name, &path)?;
            delivery.evidence = evidence;
            match delivery.reconcile(id, rows) {
                Ok(Some(item)) => {
                    if item.0.current(grant, api, true)? {
                        recovered.push(item);
                    } else {
                        api.plugins.execution.lock().unwrap().take_over()?;
                    }
                }
                Ok(None) => {}
                Err(e) => {
                    error.get_or_insert(e);
                }
            }
        }
        if let Some(error) = error {
            return Err(error);
        }
        Ok(recovered)
    }

    // The fingerprint includes the turn. Do not open (or migrate) old
    // graphs just because their receipts remain in this session's history.
    fn candidates<'a>(
        rows: &'a [Value],
        turn: &'a str,
    ) -> impl Iterator<Item = (&'a str, String, Vec<evidence::Excerpt>)> {
        let mut seen = std::collections::HashSet::new();
        rows.iter().enumerate().filter_map(move |(i, row)| {
            let (id, name) = Self::running(row)?;
            let args = Self::paired_args(&rows[..i], id, TOOL)?;
            let batch = Batch::parse(&args).ok()?;
            (batch.background && batch.name(turn).ok()? == name && seen.insert((id, name.clone())))
                .then_some((id, name, batch.evidence))
        })
    }

    fn running(r: &Value) -> Option<(&str, String)> {
        if r["role"] != "tool" {
            return None;
        }
        let body = r["content"].as_str()?;
        if !body.contains("auto-") || !body.contains("running") {
            return None;
        }
        let started = serde_json::from_str::<Value>(body).ok()?;
        let name = started["fleet"].as_str()?;
        (started["status"] == "running"
            && name.len() == 37
            && name.starts_with("auto-")
            && name[5..].bytes().all(|c| c.is_ascii_hexdigit()))
        .then_some((r["tool_call_id"].as_str()?, name.to_owned()))
    }

    fn reconcile(self, id: &str, rows: &[Value]) -> Result<Option<(Self, String)>> {
        let mut graph = Graph::open(&self.path)?;
        let origin = graph.origin()?;
        let name = field(&self.scope, "fleet")?;
        if origin["delivery"] != self.scope
            || origin["call_hash"] != format!("{:x}", sha2::Sha256::digest(id.as_bytes()))
        {
            return Ok(None);
        }
        let status = graph.status()?;
        if status["cancelled"] == true || status["state"]["done"].as_u64().unwrap_or_default() > 0 {
            return Ok(None);
        }
        if status["state"]["review"] != status["nodes"] {
            graph.interrupt_delegation()?;
            bail!(
                "Fleet {name} has unconfirmed work. Inspect results before continuing; do not replay."
            )
        }
        if status["delivery"]["events"]
            .as_array()
            .context("missing events")?
            .iter()
            .all(|e| e["acknowledged"] == true)
            || self.saved(rows)?
        {
            return Ok(None);
        }
        let output = analysis::output(&graph, name)?;
        Ok(Some((self, output)))
    }
}

#[test]
fn malformed_or_unrelated_tool_results_are_not_delivery_handles() {
    let name = format!("auto-{}", "1".repeat(32));
    let receipt = |fleet: &str, status: &str| json!({"role":"tool","tool_call_id":"call","content":json!({"status":status,"fleet":fleet}).to_string()});
    assert_eq!(
        Delivery::running(&receipt(&name, "running")),
        Some(("call", name.clone()))
    );
    for row in [
        receipt(&name, "not-running"),
        receipt("auto-x", "running"),
        receipt(&format!("auto-{}", ".".repeat(32)), "running"),
        receipt(&format!("xxauto-{}", "a".repeat(30)), "running"),
        json!({"role":"tool","content":"auto-"}),
        json!({"role":"tool","content":"running auto-"}),
    ] {
        assert!(Delivery::running(&row).is_none());
    }
}

#[test]
fn recovery_identifies_only_current_batches_with_paired_calls() -> Result<()> {
    let args = json!({"tasks":["review"],"background":true});
    let name = Batch::parse(&args)?.name("active")?;
    let mut rows = vec![
        json!({"role":"assistant","tool_calls":[{"id":"call","function":{"name":TOOL,"arguments":args.to_string()}}]}),
        json!({"role":"tool","tool_call_id":"call","content":json!({"status":"running","fleet":name}).to_string()}),
    ];
    rows.push(rows[1].clone());
    assert_eq!(
        Delivery::candidates(&rows, "active").collect::<Vec<_>>(),
        [("call", name, Vec::new())]
    );
    assert_eq!(Delivery::candidates(&rows, "prior").count(), 0);
    assert_eq!(Delivery::candidates(&rows[1..], "active").count(), 0);
    for (field, replacement) in [
        ("name", json!("read")),
        ("arguments", json!("bad")),
        ("arguments", json!(json!({"tasks":["review"]}).to_string())),
        (
            "arguments",
            json!(json!({"tasks":["other"],"background":true}).to_string()),
        ),
    ] {
        let mut altered = rows.clone();
        altered[0]["tool_calls"][0]["function"][field] = replacement;
        assert_eq!(Delivery::candidates(&altered, "active").count(), 0);
    }
    rows[0]["tool_calls"][0]["id"] = json!("other");
    assert_eq!(Delivery::candidates(&rows, "active").count(), 0);
    Ok(())
}

#[test]
fn only_the_exact_call_and_the_full_notice_can_acknowledge() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("test.sqlite");
    let scope = json!({"fleet":"fixture","session_id":"session","turn_id":"turn"});
    let delivery = || Delivery {
        scope: scope.clone(),
        evidence: Vec::new(),
        path: path.clone(),
        session: Some(dir.path().join("session.json")),
    };
    let mut graph = Graph::create(
        &path,
        serde_json::from_value(json!({"version":1,"concurrency":1,"budget":1,
        "tasks":[{"op":"agent","id":1,"instruction":"check"}]}))?,
        &json!({"delegate":true,"delivery":scope,
        "call_hash":format!("{:x}",sha2::Sha256::digest(b"call"))}),
    )?;
    let work = graph.pull("native")?.unwrap();
    graph.submit(serde_json::from_value(work["ticket"].clone())?, "ok", false)?;
    assert!(delivery().reconcile("other", &[])?.is_none());
    let (_, text) = delivery().reconcile("call", &[])?.unwrap();
    let mut forged = Background::notice("fixture", &text);
    forged["content"] = json!(format!("altered {text}"));
    assert!(!delivery().saved(&[forged])?);
    let mut batch = i_session::output_archive::Batch::new();
    let (id, _) = batch.push(COLLECT, &text).unwrap();
    let (other, _) = batch.push(COLLECT, "wrong").unwrap();
    let rows = |archive: &str| {
        let preview = format!("[Tool output {archive}: use read_tool_output]");
        [
            json!({"role":"assistant","tool_calls":[{"id":"collect","function":{
                "name":COLLECT,"arguments":json!({"fleet":"fixture"}).to_string()}}]}),
            json!({"role":"tool","tool_call_id":"collect","content":preview,
                "_i_fleet_collection":delivery().receipt("collect",&text,&preview,archive)}),
        ]
    };
    assert!(!delivery().saved(&rows(&id))?);
    batch.commit(&dir.path().join("session.json"))?;
    assert!(!delivery().saved(&rows(&other))?);
    for key in [
        "call_id",
        "result_sha256",
        "preview_sha256",
        "output_id",
        "fleet",
    ] {
        let mut forged = rows(&id);
        forged[1]["_i_fleet_collection"][key] = json!("incorrect");
        assert!(!delivery().saved(&forged)?);
    }
    let mut forged = rows(&id);
    forged[1]["content"] = json!("altered");
    assert!(!delivery().saved(&forged)?);
    let mut forged = rows(&id);
    forged[0]["tool_calls"][0]["function"]["name"] = json!("read");
    assert!(!delivery().saved(&forged)?);
    forged[1]["content"] = json!(text);
    assert!(!delivery().saved(&forged)?);
    assert_eq!(graph.delivery()?["events"][0]["acknowledged"], false);
    assert!(
        delivery()
            .reconcile("call", &[Background::notice("fixture", &text)])?
            .is_none()
    );
    assert_eq!(graph.delivery()?["events"][0]["acknowledged"], true);
    graph.review(1, 1, true)?;
    assert!(delivery().reconcile("call", &[])?.is_none());
    Ok(())
}
