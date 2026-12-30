//! A local, opt-in JSONL view. A grant is supplied by the launching host, never by a frame.
use super::{E, Inbox, change, events, live, state};
use anyhow::{Context, Result, ensure};
use i_protocol::harness::Event;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    io::{BufRead, Read, Write},
    path::{Path, PathBuf},
    time::SystemTime,
};
use uuid::Uuid;

const MAX: usize = 256 * 1024;
const METHODS: &[&str] = &[
    "state.read",
    "events.read",
    "request.lookup",
    "question.answer",
    "work.cancel",
    "work.start",
    "artifact.read",
];

#[derive(Serialize, Deserialize)]
pub(super) struct Ledger {
    stream: Uuid,
    #[serde(default)]
    pub(super) guest: bool,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(super) choices: BTreeMap<String, usize>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    receipts: BTreeMap<String, Receipt>,
}

impl Default for Ledger {
    fn default() -> Self {
        Self {
            stream: Uuid::new_v4(),
            guest: false,
            choices: BTreeMap::new(),
            receipts: BTreeMap::new(),
        }
    }
}

impl Ledger {
    pub(super) fn answered(&self, id: &str) -> bool {
        self.receipts
            .values()
            .any(|r| r.question.as_deref() == Some(id))
    }
    pub(super) fn retain_questions(&mut self, rows: &[Event]) {
        self.choices.retain(|id, _| {
            rows.iter().any(|e| {
                e.kind == E::QuestionCreated && !e.consumed && e.question_id.as_ref() == Some(id)
            })
        });
    }
}

#[derive(Serialize, Deserialize)]
struct Receipt {
    actor: String,
    method: String,
    digest: String,
    state: String,
    question: Option<String>,
    evidence: Option<Value>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Grant {
    origin_id: String,
    stream_id: Uuid,
    workspace_id: String,
    session_id: String,
    actor: String,
    grant_id: String,
    expires_at: u64,
    inbox: PathBuf,
    capabilities: Vec<String>,
    fence: Option<Value>,
    job: Option<Job>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Job {
    run_id: String,
    task_id: String,
    attempt_id: String,
    coordinator_id: String,
    coordinator_epoch: u64,
    binding_rev: u64,
    plan_rev: u64,
    input: PathBuf,
    sha256: String,
    max_bytes: usize,
    expected_lines: usize,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
enum Frame {
    Hello {
        versions: Vec<String>,
        want_role: String,
        capabilities: Vec<String>,
        max_frame_bytes: usize,
    },
    Command {
        request_id: String,
        method: String,
        #[serde(default)]
        scope: Value,
        #[serde(default)]
        params: Value,
    },
}

fn id(s: &str) -> bool {
    (1..=96).contains(&s.len())
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_-.:".contains(&c))
}

fn err(code: &str) -> Value {
    json!({"type":"error","code":code})
}
fn digest(data: &[u8]) -> String {
    format!("{:x}", Sha256::digest(data))
}
fn current(path: &Path) -> Result<Vec<u8>> {
    ensure!(
        path.is_absolute() && !path.is_symlink() && path.is_file(),
        "invalid local file"
    );
    state::read_bounded(path, 64 * 1024)
}

struct Connection<'a> {
    path: &'a Path,
    source: Vec<u8>,
    grant: Grant,
    methods: Vec<String>,
    limit: usize,
}

impl<'a> Connection<'a> {
    fn open(path: &'a Path) -> Result<Self> {
        let source = current(path)?;
        let grant: Grant = serde_json::from_slice(&source)?;
        ensure!(
            [
                &grant.origin_id,
                &grant.workspace_id,
                &grant.session_id,
                &grant.actor,
                &grant.grant_id
            ]
            .iter()
            .all(|s| id(s))
                && grant.inbox.is_absolute()
                && grant.inbox.file_stem().and_then(|v| v.to_str()) == Some(&grant.session_id)
                && grant.inbox.extension().is_some_and(|s| s == "json"),
            "invalid grant"
        );
        Ok(Self {
            path,
            source,
            grant,
            methods: vec![],
            limit: MAX,
        })
    }
    fn valid(&self) -> bool {
        let g = &self.grant;
        !g.inbox.is_symlink()
            && g.inbox.is_file()
            && current(self.path).is_ok_and(|bytes| bytes == self.source)
            && SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .is_ok_and(|now| now.as_secs() < g.expires_at)
    }

    fn scope(&self, b: &Inbox) -> Value {
        let g = &self.grant;
        let mut v = json!({"workspace_id":g.workspace_id,"session_id":g.session_id,"stream_id":b.host.stream,
            "turn_id":b.turn,"worker_epoch":b.worker_epoch});
        if let Some((goal, rev)) = &b.events.goal {
            v["goal_id"] = json!(goal);
            v["goal_revision"] = json!(rev);
        }
        v
    }

    fn handle(&mut self, frame: Frame) -> Result<Value> {
        if !self.valid() {
            return Ok(err("revoked"));
        }
        let g = &self.grant;
        match frame {
            Frame::Hello {
                versions,
                want_role,
                capabilities,
                max_frame_bytes,
            } => {
                if !self.methods.is_empty()
                    || !versions.iter().any(|v| v == "0.1")
                    || want_role != "worker"
                    || max_frame_bytes < 1024
                {
                    return Ok(err("unsupported_version"));
                }
                self.limit = MAX.min(max_frame_bytes);
                self.methods = METHODS
                    .iter()
                    .filter(|&&m| {
                        capabilities.iter().any(|s| s == m)
                            && g.capabilities.iter().any(|s| s == m)
                            && match m {
                                "work.start" => g.job.is_some() && g.fence.is_some(),
                                "work.cancel" | "question.answer" => g.fence.is_some(),
                                _ => true,
                            }
                    })
                    .map(|&s| s.into())
                    .collect();
                if self.methods.is_empty() {
                    return Ok(err("unsupported_capability"));
                }
                Ok(
                    json!({"type":"welcome","version":"0.1","runtime_instance":Uuid::new_v4(),"role":"worker",
                    "capabilities":self.methods,"max_frame_bytes":self.limit}),
                )
            }
            Frame::Command {
                request_id,
                method,
                scope,
                params,
            } => {
                if !id(&request_id) {
                    return Ok(err("invalid_frame"));
                }
                if !self.methods.contains(&method) {
                    return Ok(err("unsupported_capability"));
                }
                let mut out = if matches!(
                    method.as_str(),
                    "question.answer" | "work.cancel" | "work.start"
                ) {
                    self.mutate(&request_id, &method, scope, params, Job::inspect)?
                } else {
                    let b = live(&g.inbox)?;
                    if !self.valid() || b.host.stream != g.stream_id {
                        return Ok(err("revoked"));
                    }
                    self.read(&b, &method, scope, params)
                };
                out["request_id"] = json!(request_id);
                Ok(out)
            }
        }
    }

    fn read(&self, b: &Inbox, method: &str, scope: Value, params: Value) -> Value {
        let g = &self.grant;
        let bound = self.scope(b);
        if !scope.is_null() && scope != bound {
            return err("invalid_scope");
        }
        let high = b.events.sequence;
        let stream = b.host.stream;
        let rows = &b.events.rows;
        match method {
            "state.read" => {
                if !params.is_null() && params != json!({}) {
                    return err("invalid_frame");
                }
                let pending: Vec<_> = rows
                    .iter()
                    .filter(|e| !e.consumed && e.kind == E::QuestionCreated)
                    .map(|e| {
                        json!({"question_id":e.question_id,"action_rev":e.sequence,
                        "options":e.question_id.as_ref().and_then(|id|b.host.choices.get(id))})
                    })
                    .collect();
                let scheduler = events::project(b);
                let state = if scheduler.cancelled {
                    "cancellation_requested"
                } else if b.turn.is_none() {
                    "idle"
                } else if b.sealed {
                    "finishing"
                } else {
                    "turn_recorded"
                };
                json!({"type":"snapshot","scope":bound,"origin_id":g.origin_id,"stream_id":stream,
                    "high_water":high,"state":state,"pending_questions":pending,"pending_input":scheduler.pending_input,
                    "goal_changed":scheduler.goal_changed,"last_kind":rows.last().map(|e|e.kind)})
            }
            "events.read" => {
                let Some(after) = params["after"].as_u64() else {
                    return err("invalid_frame");
                };
                if params != json!({"origin_id":g.origin_id,"stream_id":stream,"after":after})
                    || after > high
                {
                    return err("snapshot_required");
                }
                let mut next = after;
                let mut page = Vec::new();
                // Only immutable event metadata is streamed; consumed flags belong to snapshots.
                for e in rows
                    .iter()
                    .filter(|e| e.sequence > after)
                    .take((self.limit / 1024).min(64))
                {
                    if next.checked_add(1) != Some(e.sequence) {
                        return err("snapshot_required");
                    }
                    next = e.sequence;
                    page.push(json!({"seq":next,"kind":e.kind,"turn_id":e.turn_id,
                        "goal_id":e.goal_id,"goal_revision":e.goal_revision,"question_id":e.question_id}));
                }
                if next < high && page.is_empty() {
                    return err("snapshot_required");
                }
                json!({"type":"events","origin_id":g.origin_id,"stream_id":stream,"events":page,"next":next,"high_water":high})
            }
            _ => {
                let Some(key) = params["request_id"].as_str() else {
                    return err("invalid_frame");
                };
                if params != json!({"request_id":key}) {
                    return err("invalid_frame");
                }
                let Some(row) = b.host.receipts.get(key).filter(|r| r.actor == g.actor) else {
                    return err("unknown_effect");
                };
                if method == "artifact.read" {
                    return row.evidence.as_ref().map_or_else(
                        || err("evidence_missing"),
                        |e| json!({"type":"artifact","result_ref":key,"evidence":e}),
                    );
                }
                receipt(key, row)
            }
        }
    }

    fn mutate(
        &self,
        key: &str,
        method: &str,
        scope: Value,
        params: Value,
        inspect: impl FnOnce(&Job) -> Value,
    ) -> Result<Value> {
        let g = &self.grant;
        let work = method == "work.start";
        if g.fence.as_ref() != Some(&scope) {
            return Ok(err("invalid_scope"));
        }
        let hash = digest(&serde_json::to_vec(&(
            &g.grant_id,
            &g.actor,
            method,
            &scope,
            &params,
            &g.job,
        ))?);
        let _owner = if work {
            Some(super::claim(&g.inbox)?)
        } else {
            None
        };
        let (reply, start) = change(&g.inbox, |b| {
            let deny = |code: &str| Ok(((err(code), false), false));
            if !self.valid() || b.host.stream != g.stream_id {
                return deny("revoked");
            }
            if let Some(row) = b.host.receipts.get(key) {
                if row.digest != hash {
                    return deny("duplicate_conflict");
                }
                return Ok(((receipt(key, row), false), false));
            }
            if !work && (b.turn.is_none() || b.worker_epoch.is_none() || b.host.guest) {
                return deny("stale_epoch");
            }
            if scope != self.scope(b) || b.sealed || b.revision.is_some() {
                return deny("stale_revision");
            }
            b.check_turn()?;
            if b.host.receipts.len() >= 256 {
                return deny("capacity_exhausted");
            }
            if work {
                let job = g.job.as_ref().unwrap();
                if !job.matches(&params) {
                    return deny("invalid_scope");
                }
                if b.turn.is_some()
                    || b.admission.is_some()
                    || !b.held.is_empty()
                    || !b.items.is_empty()
                    || !b.followups.is_empty()
                    || b.host.receipts.values().any(|r| r.method == "work.start")
                {
                    return deny("already_resolved");
                }
            } else {
                if events::project(b).cancelled {
                    return deny("already_resolved");
                }
                if method == "work.cancel" {
                    if params != json!({}) {
                        return deny("invalid_frame");
                    }
                    b.publish(E::CancellationRequested, None, None, None)?;
                } else {
                    let (Some(q), Some(rev), Some(choice)) = (
                        params["question_id"].as_str(),
                        params["action_rev"].as_u64(),
                        params["option_id"].as_u64(),
                    ) else {
                        return deny("invalid_frame");
                    };
                    if params != json!({"question_id":q,"action_rev":rev,"option_id":choice}) {
                        return deny("invalid_frame");
                    }
                    let Some(event) = b.events.rows.iter().find(|e| {
                        e.sequence == rev
                            && !e.consumed
                            && e.kind == E::QuestionCreated
                            && e.question_id.as_deref() == Some(q)
                    }) else {
                        return deny("already_resolved");
                    };
                    if event.goal_id.as_ref().zip(event.goal_revision)
                        != b.events.goal.as_ref().map(|(id, rev)| (id, *rev))
                    {
                        return deny("stale_revision");
                    }
                    if choice == 0
                        || choice > b.host.choices.get(q).copied().unwrap_or_default() as u64
                    {
                        return deny("invalid_scope");
                    }
                    let optional =
                        event.question_kind == Some(i_protocol::question::Kind::Optional);
                    let answer =
                        json!({"question_id":q,"type":"question_answered","choice":choice});
                    b.push_local(q, &answer.to_string(), E::QuestionAnswered, optional)?;
                }
            }
            let row = Receipt {
                actor: g.actor.clone(),
                method: method.into(),
                digest: hash.clone(),
                question: params["question_id"].as_str().map(str::to_owned),
                state: if work { "unknown_effect" } else { "accepted" }.into(),
                evidence: None,
            };
            let reply = receipt(key, &row);
            b.host.receipts.insert(key.into(), row);
            Ok(((reply, work), true))
        })?;
        if !start {
            return Ok(reply);
        }
        // An interrupted reservation stays unknown; never run it from a retry or a read.
        if !self.valid() {
            return Ok(err("revoked"));
        }
        let evidence = inspect(g.job.as_ref().unwrap());
        change(&g.inbox, |b| {
            if !self.valid() || self.scope(b) != scope {
                return Ok((err("revoked"), false));
            }
            let row = b.host.receipts.get_mut(key).context("missing intent")?;
            ensure!(
                row.state == "unknown_effect"
                    && row.actor == g.actor
                    && row.method == method
                    && row.digest == hash,
                "reservation changed"
            );
            row.state = if evidence["matched"] == true {
                "verified"
            } else {
                "verification_failed"
            }
            .into();
            row.evidence = Some(evidence);
            Ok((receipt(key, row), true))
        })
    }
}

fn receipt(key: &str, row: &Receipt) -> Value {
    json!({"type":"receipt","state":row.state,"method":row.method,"result_ref":key})
}

impl Job {
    fn matches(&self, p: &Value) -> bool {
        [
            &self.run_id,
            &self.task_id,
            &self.attempt_id,
            &self.coordinator_id,
        ]
        .iter()
        .all(|s| id(s))
            && self.binding_rev > 0
            && self.coordinator_epoch > 0
            && self.plan_rev > 0
            && self.input.is_absolute()
            && (1..=65536).contains(&self.max_bytes)
            && self.expected_lines > 0
            && self.sha256.len() == 64
            && self.sha256.bytes().all(|c| c.is_ascii_hexdigit())
            && p == &json!({"run_id":self.run_id,"task_id":self.task_id,"attempt_id":self.attempt_id,
                "coordinator_id":self.coordinator_id,"coordinator_epoch":self.coordinator_epoch,"binding_rev":self.binding_rev,
                "plan_rev":self.plan_rev,"action":"count_lines","sha256":self.sha256,"max_bytes":self.max_bytes,
                "expected_lines":self.expected_lines,"max_model_requests":0})
    }

    fn inspect(&self) -> Value {
        let lines = (!self.input.is_symlink() && self.input.is_file())
            .then(|| state::read_bounded(&self.input, self.max_bytes).ok())
            .flatten()
            .filter(|v| digest(v) == self.sha256)
            .and_then(|v| std::str::from_utf8(&v).ok().map(|s| s.lines().count()));
        json!({"attempt_id":self.attempt_id,"sha256":self.sha256,"lines":lines,
            "matched":lines==Some(self.expected_lines),"model_requests":0})
    }
}

/// One bounded pull per command; no subscriptions, speculative reads or writer locks across output.
pub fn serve(path: &Path, mut input: impl BufRead, mut output: impl Write) -> Result<()> {
    let mut conn = Connection::open(path)?;
    loop {
        let mut bytes = Vec::new();
        let size = input
            .by_ref()
            .take(conn.limit as u64 + 1)
            .read_until(b'\n', &mut bytes)?;
        if size == 0 {
            return Ok(());
        }
        let first = conn.methods.is_empty();
        let result = if size > conn.limit {
            err("too_large")
        } else if !bytes.ends_with(b"\n") {
            err("invalid_frame")
        } else if let Ok(frame) = serde_json::from_slice::<Frame>(&bytes) {
            conn.handle(frame)
                .unwrap_or_else(|_| err("store_unavailable"))
        } else {
            err("invalid_frame")
        };
        let mut wire = serde_json::to_vec(&result)?;
        if wire.len() >= conn.limit {
            wire = serde_json::to_vec(&err("too_large"))?
        }
        wire.push(b'\n');
        output.write_all(&wire)?;
        output.flush()?;
        if first && conn.methods.is_empty()
            || size > conn.limit
            || !bytes.ends_with(b"\n")
            || result["code"] == "revoked"
        {
            return Ok(());
        }
    }
}

#[cfg(test)]
mod tests;
