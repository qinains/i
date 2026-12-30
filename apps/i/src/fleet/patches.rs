//! Host-only conversion of an untrusted, unaccepted fleet reply to a reviewable patch.
//! No operation applies a change to the user's checkout.
use super::*;
use i_services::fleet::graph::Graph;
use i_session::state;
use sha2::Sha256;
use std::collections::{BTreeMap, BTreeSet};

mod brief;
mod reference;
mod template;
#[cfg(test)]
mod tests;
mod trees;
mod verification;
pub(super) use brief::{compact, review_files};
pub(super) use reference::Reference;
pub(super) use template::replacement;
pub(super) use trees::safe_path;
use trees::{Tree, git, path_string, regular};

const POLICY: &str = "fleet-patches.json";
const APPROVAL: &str = "fleet-patch-approval.json";
const MAX: usize = 2 * 1024 * 1024;
pub(super) const MAX_FILE: usize = 8192;

pub(super) fn revision(root: &Path) -> Result<String> {
    let head = String::from_utf8(git(root, &["rev-parse", "--verify", "HEAD"])?)?;
    let head = head.trim();
    ensure!(
        matches!(head.len(), 40 | 64) && head.bytes().all(|b| b.is_ascii_hexdigit()),
        "missing project revision"
    );
    Ok(head.to_owned())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Grant {
    write: bool,
    workspace: PathBuf,
    fleet: String,
    owner: String,
    base: String,
    expires: u64,
    paths: BTreeSet<String>,
    checks: Vec<Check>,
    verify_sha256: Option<String>,
    delegate_reply_sha256: Option<String>,
    #[serde(default)]
    retire_worktrees: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Check {
    path: String,
    contains: String,
    #[serde(default)]
    absent: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Proposal {
    files: BTreeMap<String, String>,
}

pub(super) fn proposal_paths(answer: &str) -> Result<Vec<String>> {
    let proposal: Proposal = serde_json::from_str(answer)?;
    ensure!((1..=16).contains(&proposal.files.len()), "invalid proposal");
    for (path, text) in &proposal.files {
        safe_path(path)?;
        ensure!(!text.contains('\0'), "invalid replacement");
    }
    Ok(proposal.files.into_keys().collect())
}

fn approved_source(
    root: &Path,
    origin: &Value,
    grant: &Grant,
    answer: &str,
) -> Result<Option<super::evidence::Excerpt>> {
    if origin["delegate"] != true {
        ensure!(
            grant.delegate_reply_sha256.is_none(),
            "unexpected delegate approval"
        );
        return Ok(None);
    }
    ensure!(
        origin["proposal"] == true
            && origin["parent"].is_string()
            && grant.delegate_reply_sha256.as_deref() == Some(sha(answer.as_bytes()).as_str()),
        "requires an independent grant for this exact delegate proposal"
    );
    let sources: Vec<super::evidence::Excerpt> = serde_json::from_value(origin["sources"].clone())?;
    super::evidence::validate(&sources)?;
    if let [source] = sources.as_slice()
        && !source.also.is_empty()
    {
        ensure!(
            source.paths().count() == grant.paths.len()
                && source.paths().all(|p| grant.paths.contains(p)),
            "template grant must match the exact target set"
        );
        return Ok(Some(source.clone()));
    }
    ensure!(
        !sources.is_empty()
            && super::evidence::current(root, &sources, &origin["evidence_proof"])
            && proposal_paths(answer)?
                .iter()
                .all(|path| sources.iter().any(|source| source.path == *path)),
        "proposal evidence changed or out of scope"
    );
    Ok(None)
}

#[derive(Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Approval {
    reviewer: String,
    patch: String,
    evidence: String,
    expires: u64,
}

fn sha(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn now() -> Result<u64> {
    Ok(std::time::UNIX_EPOCH.elapsed()?.as_secs())
}

fn read(path: &Path) -> Result<Value> {
    Ok(serde_json::from_slice(&regular(path, 65536)?)?)
}

struct Job<'a> {
    root: &'a Path,
    config: &'a Path,
    store: &'a Path,
    graph: &'a Graph,
    name: &'a str,
    id: i64,
    epoch: i64,
}

impl Job<'_> {
    fn write_policy(&self, origin: &Value) -> Result<i::agent::policy::ToolPolicy> {
        let config = self.config.join("config.json");
        ensure!(!config.is_symlink(), "invalid user config");
        let session = origin["parent"]
            .as_str()
            .map(|name| state::inside(self.store, Path::new(&format!("sessions/{name}.json"))))
            .transpose()?;
        let config = load_config_with(config.try_exists()?.then_some(config.as_path()), |value| {
            i_services::model_settings::scoped::Layers::load(
                self.root,
                Some(self.config),
                session.as_deref(),
                value,
                &[],
            )?
            .apply(value, &[], false)
        })?;
        config.tool_policy.validate()?;
        Ok(config.tool_policy)
    }

    fn owner(&self) -> Result<String> {
        let mut after = 0;
        loop {
            let history = self.graph.history(self.id, after)?;
            let events = history["events"].as_array().context("missing history")?;
            for event in events {
                if event["epoch"] == self.epoch && event["state"] == "review" {
                    return Ok(field(event, "worker")?.to_owned());
                }
            }
            after = events.last().context("missing proposal")?["seq"]
                .as_i64()
                .context("invalid cursor")?;
        }
    }

    // One digest binds the local grant, persisted owner, exact answer, and parent revision.
    fn authorized(&self, allowed: &impl Fn() -> Result<()>) -> Result<(Grant, Proposal, Value)> {
        allowed()?;
        ensure!(
            !self.config.is_symlink(),
            "invalid patch configuration directory"
        );
        let bytes = regular(&self.config.join(POLICY), 65536)
            .context("writing is off without a local patch grant")?;
        let grant: Grant = serde_json::from_slice(&bytes)?;
        ensure!(
            grant.write
                && grant.workspace == self.root
                && grant.fleet == self.name
                && grant.expires > now()?
                && !grant.owner.trim().is_empty()
                && (1..=16).contains(&grant.checks.len()),
            "invalid or expired patch grant"
        );
        let rows = self.graph.page(self.id - 1)?;
        let row = rows.first().context("missing proposal")?;
        let origin = self.graph.origin()?;
        threads::check_goal(self.store, &origin)?;
        ensure!(
            row["id"] == self.id
                && row["epoch"] == self.epoch
                && row["state"] == "review"
                && self.owner()? == grant.owner,
            "not a current worker proposal"
        );
        let answer = field(row, "answer")?;
        let template = approved_source(self.root, &origin, &grant, answer)?;
        if origin["delegate"] == true {
            let session = i_services::fleet::coordinator::parent_session(
                self.store,
                origin["parent"].as_str(),
            )?;
            let current = i_services::fleet::settings::Settings::load(self.config)?
                .context("delegation revoked")?
                .resolve(self.root, session.as_deref(), &Default::default())?;
            ensure!(
                current.delegate && current.collaboration && !current.local_only,
                "delegation revoked"
            );
        }
        let proposal: Proposal = if let Some(source) = &template {
            template::expand(self.root, source, &origin["evidence_proof"], answer)?
        } else {
            serde_json::from_str(answer)?
        };
        let policy = self.write_policy(&origin)?;
        verification::load(self.config, &grant, &policy)?;
        ensure!(
            (1..=16).contains(&proposal.files.len()),
            "expected 1-16 replacements"
        );
        for (path, text) in &proposal.files {
            safe_path(path)?;
            let args = json!({"path":path,"content":text});
            for name in ["read", "write", "edit"] {
                ensure!(
                    !policy.denies(name, &args)
                        && !policy.requires_confirmation(name, &args)
                        && !policy.file_aliases(
                            name,
                            &args,
                            &[Path::new(path), &self.root.join(path)]
                        )?,
                    "file policy blocks unattended staging"
                );
            }
            ensure!(
                grant.paths.contains(path)
                    && !text.contains('\0')
                    && grant.checks.iter().any(|c| c.path == *path),
                "unapproved write or missing check"
            );
        }
        for check in &grant.checks {
            ensure!(
                proposal.files.contains_key(&check.path)
                    && !check.contains.trim().is_empty()
                    && check.contains.len() <= 1024
                    && !check.contains.contains(['\n', '\r', '\0']),
                "invalid check"
            );
        }
        trees::baseline(self.root, &grant.base)?;
        let mut identity = json!({"name":self.name,"id":self.id,"epoch":self.epoch,"owner":grant.owner,
            "base":grant.base,"grant":sha(&bytes),"origin":origin,
            "paths":proposal.files.keys().collect::<Vec<_>>(),"answer":sha(answer.as_bytes())});
        if template.is_some() {
            identity["template"] = json!(sha(&serde_json::to_vec(&proposal.files)?));
        }
        Ok((grant, proposal, identity))
    }

    fn run(&self, action: &str, allowed: impl Fn() -> Result<()>) -> Result<Value> {
        ensure!(
            self.id > 0
                && self.epoch > 0
                && matches!(action, "stage" | "check" | "brief" | "approve" | "clean"),
            "usage: --fleet patch NAME stage|check|brief|approve|clean ID EPOCH"
        );
        let home = state::inside(self.store, Path::new("patches"))?;
        ensure!(
            !home.is_symlink() && !home.starts_with(self.root),
            "patch store must be outside workspace"
        );
        let dir = home.join(format!("{}-{}-{}", self.name, self.id, self.epoch));
        ensure!(!dir.is_symlink(), "unexpected patch link");
        if action == "clean" {
            let _guard = state::Lock::acquire(&home.join("lock"))?;
            let stamp = read(&dir.join("owner.json"))?;
            ensure!(
                stamp["name"] == self.name
                    && stamp["id"] == self.id
                    && stamp["epoch"] == self.epoch,
                "wrong owner"
            );
            let base = field(&stamp, "base")?;
            for role in ["verify", "edit"] {
                Tree::new(self.root, &dir, role, base).clean()?;
            }
            return Ok(json!({"cleaned":true}));
        }
        // A brief only reads an existing store. Bind its first snapshot under
        // the lock and still reauthorize before verifying the sealed patch.
        let lock = home.join("lock");
        let read_guard = if action == "brief" {
            allowed()?;
            ensure!(lock.is_file(), "missing patch store");
            Some(state::Lock::acquire(&lock)?)
        } else {
            None
        };
        let (grant, proposal, identity) = self.authorized(&allowed)?;
        let recheck = || -> Result<()> {
            ensure!(
                identity == self.authorized(&allowed)?.2,
                "authorization or goal changed"
            );
            Ok(())
        };
        let _guard = match read_guard {
            Some(guard) => guard,
            None => {
                fs::create_dir_all(&home)?;
                let guard = state::Lock::acquire(&lock)?;
                recheck()?;
                guard
            }
        };
        let edit = Tree::new(self.root, &dir, "edit", &grant.base);
        let audit = Tree::new(self.root, &dir, "verify", &grant.base);
        let patch = dir.join("change.patch");
        let proof = dir.join("evidence.json");
        if action == "stage" {
            for path in proposal.files.keys() {
                trees::target(self.root, path)?;
            }
            if identity.get("template").is_some() {
                template::check_base(self.root, &grant.base, &identity["origin"])?;
            }
            fs::create_dir(&dir)?;
            state::atomic(&dir.join("owner.json"), &identity)?;
            edit.create()?;
            for (file, text) in &proposal.files {
                recheck()?;
                edit.replace(file, text)?;
            }
            let bytes = edit.proposal(&proposal)?;
            ensure!(
                !bytes.is_empty() && bytes.len() <= MAX,
                "empty or oversized patch"
            );
            recheck()?;
            let mut out = tempfile::NamedTempFile::new_in(&dir)?;
            out.write_all(&bytes)?;
            out.as_file().sync_all()?;
            let _guard = threads::check_goal(self.store, &identity["origin"])?;
            out.persist_noclobber(&patch)?;
            state::atomic(&dir.join("seal.json"), &json!({"patch":sha(&bytes)}))?;
            return Ok(json!({"patch":sha(&bytes),"file":patch,"identity":identity}));
        }
        ensure!(
            read(&dir.join("owner.json"))? == identity,
            "stale worker, policy or goal"
        );
        let bytes = regular(&patch, MAX)?;
        let digest = sha(&bytes);
        ensure!(
            read(&dir.join("seal.json"))?["patch"] == digest,
            "staged patch digest changed"
        );
        let verify_patch = || -> Result<()> {
            recheck()?;
            ensure!(
                !bytes.is_empty()
                    && regular(&patch, MAX)? == bytes
                    && edit.proposal(&proposal)? == bytes
                    && audit.proposal(&proposal)? == bytes,
                "patch changed"
            );
            Ok(())
        };
        let check = || -> Result<(bool, Vec<Value>)> {
            let (mut passed, mut checks) = audit.checks(&grant.checks)?;
            if passed
                && let Some(suite) = verification::load(
                    self.config,
                    &grant,
                    &self.write_policy(&identity["origin"])?,
                )?
            {
                passed = suite.run(&proposal, &mut checks, recheck)?;
            }
            verify_patch()?;
            Ok((passed, checks))
        };
        if action == "check" {
            ensure!(edit.proposal(&proposal)? == bytes, "patch changed");
            audit.create()?;
            audit.apply(&patch)?;
            verify_patch()?;
            let (passed, checks) = check()?;
            let evidence = json!({"identity":identity,"patch":digest,"checks":checks,"passed":passed,
                "verify_sha256":grant.verify_sha256,"checked_at":now()?});
            let _guard = threads::check_goal(self.store, &identity["origin"])?;
            state::atomic(&proof, &evidence)?;
            ensure!(
                passed,
                "independent checks failed; inspect {}",
                proof.display()
            );
            return Ok(
                json!({"patch":digest,"evidence":sha(&regular(&proof,65536)?),"file":proof}),
            );
        }

        verify_patch()?;
        let evidence = regular(&proof, 65536)?;
        let receipt: Value = serde_json::from_slice(&evidence)?;
        ensure!(
            receipt["identity"] == identity
                && receipt["patch"] == digest
                && receipt["verify_sha256"] == json!(grant.verify_sha256)
                && receipt["passed"] == true
                && receipt["checked_at"].is_u64(),
            "missing or failed evidence"
        );
        if action == "brief" {
            ensure!(
                receipt["checks"]
                    .as_array()
                    .is_some_and(|checks| !checks.is_empty()
                        && checks.iter().all(|row| row["passed"] == true)),
                "missing or failed review checks"
            );
            let raw = std::str::from_utf8(&bytes)?;
            let brief = compact(raw);
            let context = brief.as_deref().unwrap_or(raw);
            ensure!(
                context.len() <= 8192,
                "review exceeds 8192 bytes; inspect the patch locally"
            );
            let _guard = threads::check_goal(self.store, &identity["origin"])?;
            return Ok(
                json!({"patch":digest,"evidence":sha(&evidence),"compact":brief.is_some(),
                "context":context}),
            );
        }
        let approval: Approval = serde_json::from_value(read(&self.config.join(APPROVAL))?)?;
        ensure!(
            !approval.reviewer.trim().is_empty()
                && approval.reviewer.trim().to_lowercase() != grant.owner.trim().to_lowercase()
                && approval.patch == digest
                && approval.evidence == sha(&evidence)
                && approval.expires > now()?
                && approval.expires <= grant.expires,
            "missing or stale human approval"
        );
        let (passed, checks) = check()?;
        ensure!(
            passed && receipt["checks"].as_array() == Some(&checks),
            "checks changed"
        );
        // Claim the reviewed base/path pairs once, even before a human applies the patch.
        let ledger = home.join("approved.json");
        let mut claims = if ledger.try_exists()? {
            serde_json::from_slice(&regular(&ledger, MAX)?)?
        } else {
            json!({})
        };
        for file in proposal.files.keys() {
            trees::target(self.root, file)?;
            ensure!(
                git(self.root, &["diff", "--name-only", "HEAD", "--", file])?.is_empty()
                    && git(
                        self.root,
                        &["diff", "--cached", "--name-only", "HEAD", "--", file]
                    )?
                    .is_empty(),
                "target differs from baseline"
            );
            let key = format!("{}:{file}", grant.base);
            ensure!(
                claims.get(&key).is_none(),
                "already approved or conflicting path"
            );
            claims[key] =
                json!({"patch":digest,"reviewer":approval.reviewer,"evidence":approval.evidence});
        }
        git(self.root, &["apply", "--check", "--", path_string(&patch)?])?;
        ensure!(
            serde_json::to_vec_pretty(&claims)?.len() <= MAX,
            "approval ledger full"
        );
        verify_patch()?;
        let _guard = threads::check_goal(self.store, &identity["origin"])?;
        ensure!(
            approval.expires > now()?
                && regular(&proof, 65536)? == evidence
                && serde_json::from_value::<Approval>(read(&self.config.join(APPROVAL))?)?
                    == approval,
            "approval or evidence changed"
        );
        state::atomic(&ledger, &claims)?;
        // Approval is already durable. A cleanup failure must not make it
        // look retryable. Keep the sealed patch, evidence and ownership record.
        let mut outcome =
            json!({"approved":true,"applied":false,"file":patch,"patch":digest,"base":grant.base});
        if grant.retire_worktrees {
            outcome["cleaned"] = json!(
                read(&dir.join("owner.json")).is_ok_and(|v| v == identity)
                    && audit.clean().is_ok()
                    && edit.clean().is_ok()
            );
        }
        Ok(outcome)
    }
}

pub(super) fn command(
    root: &Path,
    store: &Path,
    name: &str,
    graph: &Graph,
    params: &[&str],
    allowed: impl Fn() -> Result<()>,
) -> Result<Value> {
    let [action, id, epoch] = params else {
        bail!("expected patch action, ID and epoch")
    };
    let config = i_services::paths::AppPaths::desktop()?.config_dir;
    Job {
        root,
        store,
        config: &config,
        graph,
        name,
        id: id.parse()?,
        epoch: epoch.parse()?,
    }
    .run(action, allowed)
}
