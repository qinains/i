//! Shared authorization fences for the worker CLI and the local session console.
use super::{graph::Graph, settings::Settings};
use anyhow::{Context, Result, ensure};
use i_protocol::harness::{Action, Boundary};
use i_session::{state, steering};
use serde_json::{Value, json};
use sha2::Digest;
use std::{
    fs,
    path::{Path, PathBuf},
};

pub fn valid(name: &str) -> Result<()> {
    ensure!(
        (1..=64).contains(&name.len())
            && name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"-_".contains(&c)),
        "invalid thread name"
    );
    Ok(())
}
pub fn parent_session(store: &Path, id: Option<&str>) -> Result<Option<PathBuf>> {
    id.map(|id| {
        valid(id)?;
        state::inside(store, Path::new(&format!("sessions/{id}.json")))
    })
    .transpose()
}

pub fn permit(
    config: &Path,
    workspace: &Path,
    parent: Option<&Path>,
    cap: i64,
    budget: i64,
) -> Result<()> {
    let settings =
        Settings::load(config)?.context("collaboration disabled: configure fleet.json")?;
    let policy = settings.resolve(workspace, parent, &Default::default())?;
    ensure!(
        policy.collaboration
            && cap > 0
            && budget > 0
            && cap as u64 <= policy.concurrency
            && budget as u64 <= policy.requests,
        "collaboration disabled or graph exceeds authorized limits"
    );
    Ok(())
}

// Match the terminal's event identity. Only durable instructions, not progress,
// meter writes or verification attempt IDs, invalidate an admitted graph.
pub fn goal_binding(store: &Path, parent: &str) -> Result<(state::Lock, Value)> {
    binding(store, parent, None)
}

pub fn proposal_binding(
    store: &Path,
    parent: &str,
    tasks: &[usize],
) -> Result<(state::Lock, Value)> {
    binding(store, parent, Some(tasks))
}

fn binding(store: &Path, parent: &str, proposal: Option<&[usize]>) -> Result<(state::Lock, Value)> {
    use crate::goal::{Goal, documents};
    use sha2::Sha256;

    valid(parent)?;
    let path = state::inside(store, Path::new(&format!("goals/{parent}.json")))?;
    ensure!(
        !store.join("goals").is_symlink(),
        "unexpected goal directory link"
    );
    fs::create_dir_all(store.join("goals"))?;
    let lock = state::Lock::acquire(&path.with_extension("lock"))?;
    ensure!(!path.is_symlink(), "unexpected goal link");
    if !path.try_exists()? {
        ensure!(
            proposal.is_none_or(|ids| ids.is_empty()),
            "proposal goal missing"
        );
        return Ok((lock, Value::Null));
    }
    let goal: Goal = serde_json::from_slice(&state::read_bounded(&path, 65536)?)?;
    ensure!(!goal.done, "goal already completed");
    let revision = documents::current(&path, &goal)?.map_or(0, |(_, v)| v);
    ensure!(
        revision == goal.document_version,
        "pending or missing goal revision"
    );
    let (id, _) = goal.event_binding();
    let scope = Sha256::digest(serde_json::to_vec(&(
        &goal.objective,
        &goal.constraints,
        &goal.documents,
        goal.verification.as_ref().map(|v| (&v.file, &v.digest)),
    ))?);
    let mut stamp = json!({"goal_id":id,"goal_revision":revision,"scope":format!("{scope:x}")});
    // Unlike a general branch, a proposal upgrades one specific ready task.
    // Keep progress notes and unrelated checklist edits out of its identity.
    if let Some(tasks) = proposal {
        match tasks {
            [] if goal.checklist.high() == 0 => {}
            [task] if documents::ready_tasks(&path, &goal, &goal.checklist)?.contains(task) => {
                let active = goal.checklist.active();
                let row = active
                    .as_array()
                    .context("missing checklist")?
                    .iter()
                    .find(|row| row["id"] == *task)
                    .context("missing proposal task")?;
                let selected =
                    ["id", "task", "depends_on", "requirement_id", "failure_seq"].map(|k| &row[k]);
                stamp["task"] = json!(format!(
                    "{:x}",
                    Sha256::digest(serde_json::to_vec(&selected)?)
                ));
            }
            _ => anyhow::bail!("proposal task is not ready"),
        }
    }
    Ok((lock, stamp))
}

pub fn check_goal(store: &Path, from: &Value) -> Result<Option<state::Lock>> {
    let Some(parent) = from["parent"].as_str() else {
        return Ok(None);
    };
    if from["delegate"] == true && from["proposal"] != true {
        return Ok(None);
    }
    let (guard, current) = if from["delegate"] == true {
        let ids: Option<Vec<usize>> = serde_json::from_value(from["goal_task_ids"].clone())?;
        proposal_binding(store, parent, ids.as_deref().unwrap_or_default())?
    } else {
        goal_binding(store, parent)?
    };
    ensure!(
        current == from["goal"],
        "parent goal changed; review the branch"
    );
    Ok(Some(guard))
}

pub struct Access<'a> {
    pub root: &'a Path,
    pub config: &'a Path,
    pub store: &'a Path,
    pub from: &'a Value,
    pub limits: (i64, i64),
}

impl Access<'_> {
    pub fn check(&self) -> Result<()> {
        ensure!(
            steering::current_scheduler()?.decide(Boundary::BeforeEffect) == Action::Continue,
            "pending input; refresh before dispatch"
        );
        let from = self.from;
        let source = parent_session(self.store, from["parent"].as_str())?;
        permit(
            self.config,
            self.root,
            source.as_deref(),
            self.limits.0,
            self.limits.1,
        )?;
        if let Some(parent) = source.as_deref() {
            let inbox = steering::session_path(self.store, parent)?;
            ensure!(
                steering::scheduler(&inbox)?.decide(Boundary::BeforeEffect) == Action::Continue,
                "parent input changed; refresh before dispatch"
            );
            let index = i_session::session_log::index::Index::shared(parent, Some(self.root))?;
            let last = from["through"]
                .as_u64()
                .and_then(|v| v.checked_sub(1))
                .context("invalid fork point")?;
            ensure!(
                index
                    .message_id(last as usize)
                    .is_some_and(|id| from["anchor"] == id),
                "parent checkpoint changed; review the branch"
            );
        }
        Ok(())
    }

    pub fn authorize(&self) -> Result<Option<state::Lock>> {
        self.check()?;
        check_goal(self.store, self.from)
    }

    pub fn fork(&self, graph: &Graph, name: &str, id: i64, epoch: i64) -> Result<Value> {
        let Self {
            root, store, from, ..
        } = *self;
        let (thread, mut snapshot) = graph.branch(id, epoch)?;
        let dest = parent_session(store, Some(&thread))?.context("missing thread")?;
        let lock = i_session::session_lock::SessionLock::acquire(&dest)?;
        let mut file = tempfile::NamedTempFile::new_in(lock.path().parent().unwrap())?;
        snapshot["workspace"] = json!(root);
        snapshot["fork_origin"] = json!({"parent":from["parent"].as_str().unwrap_or(name),
              "through":from["through"].as_u64().unwrap_or(0),"anchor":from["anchor"],
              "fleet":name,"agent":id,"epoch":epoch});
        serde_json::to_writer(&mut file, &snapshot)?;
        file.as_file().sync_all()?;
        file.persist_noclobber(lock.path())?;
        Ok(json!({"session":thread,"resume":format!("/resume {thread}")}))
    }
}

/// A terminal action can only address a graph with the current parent identity.
/// No action grants dispatch permission or copies the parent's approval state.
pub fn act(
    root: &Path,
    config: &Path,
    store: &Path,
    session: &Path,
    args: &[&str],
) -> Result<Value> {
    let [
        action @ ("pause" | "resume" | "cancel" | "steer" | "fork"),
        name,
        id,
        epoch,
        rest @ ..,
    ] = args
    else {
        anyhow::bail!("usage: /agents pause|resume|cancel|steer|fork NAME ID EPOCH [TEXT]")
    };
    ensure!(
        (*action == "steer") != rest.is_empty(),
        "expected text only for steer"
    );
    let (id, epoch) = (id.parse()?, epoch.parse()?);
    let session_id = steering::session_id(session)?;
    Graph::session_summary(store, name, &session_id)?;
    let path = state::inside(store, Path::new(&format!("fleets/{name}.sqlite")))?;
    let mut graph = Graph::open(&path)?;
    let from = graph.origin()?;
    ensure!(from["session_id"] == session_id, "invalid parent session");
    let access = Access {
        root,
        config,
        store,
        from: &from,
        limits: graph.limits()?,
    };
    let _guard = access.authorize()?;
    if *action == "fork" {
        return access.fork(&graph, name, id, epoch);
    }
    let text = (!rest.is_empty()).then(|| rest.join(" "));
    graph.control(id, epoch, action, text.as_deref())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proposal_tracks_ready_work_not_progress_and_rejects_late_scope_changes() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let path = root.join("goals/p.json");
        assert!(proposal_binding(root, "p", &[1]).is_err());
        assert!(!path.exists());
        let mut goal = json!({"objective":"check sample","done":false,"checklist":[
            {"task":"inspect","status":"todo"},
            {"task":"report","status":"todo","depends_on":[1]}
        ]});
        state::atomic(&path, &goal)?;
        assert!(proposal_binding(root, "p", &[2]).is_err());
        let stamp = proposal_binding(root, "p", &[1])?.1;
        let from = json!({"parent":"p","delegate":true,"proposal":true,
                          "goal_task_ids":[1],"goal":stamp});
        goal["checklist"][0]["note"] = json!("working");
        goal["checklist"][1]["task"] = json!("summarize");
        goal["elapsed_ms"] = json!(100);
        state::atomic(&path, &goal)?;
        assert!(check_goal(root, &from)?.is_some());
        for field in ["task", "status", "constraints", "done", "document_version"] {
            let mut changed = goal.clone();
            match field {
                "task" => changed["checklist"][0]["task"] = json!("new target"),
                "status" => changed["checklist"][0]["status"] = json!("done"),
                "constraints" => changed[field] = json!(["limit scope"]),
                "done" => changed[field] = json!(true),
                _ => changed[field] = json!(1),
            }
            state::atomic(&path, &changed)?;
            let before = fs::read(&path)?;
            assert!(check_goal(root, &from).is_err(), "{field}");
            assert_eq!(fs::read(&path)?, before);
        }
        Ok(())
    }

    #[test]
    fn control_rechecks_grants_and_parent_before_forking_without_another_charge() -> Result<()> {
        use i_session::session_log::{Writer, index::Index};
        use std::{env, process::Command};
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        // Access::check consults the current worker inbox before inspecting the parent.
        if env::var_os("I_TEST_FLEET_CONTROL").is_none() {
            let mut child = Command::new(env::current_exe()?);
            child
                .env_clear()
                .env("HOME", root)
                .env("I_TEST_FLEET_CONTROL", "1")
                .args(["--exact", std::thread::current().name().unwrap()]);
            if let Some(profile) = env::var_os("LLVM_PROFILE_FILE") {
                child.env("LLVM_PROFILE_FILE", profile);
            }
            assert!(child.status()?.success());
            return Ok(());
        }
        assert!(env::var_os(steering::INBOX_ENV).is_none());
        fs::create_dir(root.join("sessions"))?;
        fs::create_dir(root.join("fleets"))?;
        let parent = parent_session(root, Some("p"))?.unwrap();
        let mut writer = Writer::open(&parent, root)?;
        writer.commit(&[json!({"role":"user","content":"sample"})], &Value::Null)?;
        let anchor = Index::shared(&parent, Some(root))?.message_id(0).unwrap();
        let origin = json!({"parent":"p","session_id":steering::session_id(&parent)?,
                            "through":1,"anchor":anchor,"goal":null});
        let plan = serde_json::from_value(json!({"version":1,"parent":"p","concurrency":1,
            "budget":2,"tasks":[{"id":1,"op":"agent","instruction":"inspect"}]}))?;
        let mut graph = Graph::create(&root.join("fleets/demo.sqlite"), plan, &origin)?;
        let grant = |requests: usize| {
            let config = json!({"global":{"collaboration":true,"requests":requests,"concurrency":1},
                                "models":{},"min_quality":0,"min_reliability":0,"context_tokens":1024});
            state::atomic(&root.join("fleet.json"), &config)
        };
        let run = |args: &[&str]| act(root, root, root, &parent, args);
        let pause = ["pause", "demo", "1", "0"];
        let initial = graph.status()?;
        assert!(run(&pause).is_err());
        grant(1)?;
        assert!(run(&pause).is_err());
        assert_eq!(graph.status()?, initial);
        grant(2)?;
        run(&pause)?;
        assert!(graph.pull("offline")?.is_none());
        run(&["resume", "demo", "1", "0"])?;
        let job = graph.pull("offline")?.unwrap();
        let ticket = serde_json::from_value(job["ticket"].clone())?;
        graph.submit(ticket, "result", true)?;
        let before = graph.status()?;
        assert_eq!(before["spent"], 1);
        let fork = ["fork", "demo", "1", "1"];
        assert!(run(&["fork", "demo", "1", "0"]).is_err());
        let branch = run(&fork)?;
        let path = parent_session(root, branch["session"].as_str())?.unwrap();
        let copy: Value = serde_json::from_slice(&fs::read(path)?)?;
        assert_eq!(copy["fork_origin"]["anchor"], anchor);
        let reply = copy["messages"][1]["content"].as_str().unwrap();
        assert!(reply.contains("result"));
        let count = || fs::read_dir(root.join("sessions")).unwrap().count();
        let files = count();
        grant(1)?;
        assert!(
            run(&fork)
                .unwrap_err()
                .to_string()
                .contains("authorized limits")
        );
        grant(2)?;
        let inbox = steering::session_path(root, &parent)?;
        steering::enqueue_local(&inbox, "replan")?;
        let queued = fs::read(&inbox)?;
        assert!(run(&fork).unwrap_err().to_string().contains("parent input"));
        assert_eq!(fs::read(&inbox)?, queued);
        assert_eq!(count(), files);
        assert_eq!(graph.status()?, before);
        Ok(())
    }
}
