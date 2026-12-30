//! Resolve one operator-authorized receipt. The model never chooses a path or a graph.
use super::*;
use i_services::fleet::coordinator::{Access, valid};

const CONSENT: &str = "fleet-patch-review.json";

#[derive(Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Consent {
    review: bool,
    workspace: PathBuf,
    fleet: String,
    patch: String,
    evidence: String,
    expires: u64,
    base_url: String,
    model: String,
}

fn consent(root: &Path, config: &Path) -> Result<Consent> {
    ensure!(
        !config.is_symlink() && !dunce::canonicalize(config)?.starts_with(root),
        "review consent must live outside the workspace"
    );
    Ok(serde_json::from_slice(&regular(
        &config.join(CONSENT),
        8192,
    )?)?)
}

pub(in crate::fleet) struct Reference {
    consent: Consent,
    session_id: String,
    store: PathBuf,
    config: PathBuf,
}

impl Consent {
    fn check_seal(&self, store: &Path, identity: &Value) -> Result<()> {
        let dir = state::inside(store, Path::new(&format!("patches/{}-1-1", self.fleet)))?;
        ensure!(
            !store.join("patches").is_symlink() && !dir.is_symlink(),
            "unexpected patch link"
        );
        let receipt = regular(&dir.join("evidence.json"), 65536)?;
        ensure!(
            sha(&receipt) == self.evidence
                && serde_json::from_slice::<Value>(&receipt)?["identity"] == *identity
                && read(&dir.join("owner.json"))? == *identity
                && read(&dir.join("seal.json"))?["patch"] == self.patch
                && dir.join("verify").is_dir()
                && dir.join("edit").is_dir()
                && sha(&regular(&dir.join("change.patch"), MAX)?) == self.patch,
            "stale review reference"
        );
        Ok(())
    }
}

enum Lookup<'a> {
    Open(&'a [usize]),
    Recheck(&'a str),
}

impl Reference {
    pub(in crate::fleet) fn resolve(
        root: &Path,
        store: &Path,
        session: &Path,
        url: &str,
        evidence: &str,
        goal_tasks: &[usize],
    ) -> Result<(Self, String)> {
        let config = i_services::paths::AppPaths::desktop()?.config_dir;
        let consent = consent(root, &config)?;
        ensure!(
            consent.review
                && consent.workspace == root
                && consent.base_url == url
                && consent.evidence == evidence
                && consent.expires > now()?,
            "missing patch review consent"
        );
        valid(&consent.fleet)?;
        let reference = Self {
            consent,
            session_id: i_session::steering::session_id(session)?,
            store: store.to_owned(),
            config,
        };
        let context = reference.load(root, Lookup::Open(goal_tasks))?;
        Ok((reference, context))
    }

    pub(in crate::fleet) fn permits(&self, model: &str) -> bool {
        self.consent.model == model
    }

    pub(in crate::fleet) fn check(&self, root: &Path, revision: &str) -> Result<()> {
        self.load(root, Lookup::Recheck(revision)).map(|_| ())
    }

    fn load(&self, root: &Path, lookup: Lookup<'_>) -> Result<String> {
        let grant = &self.consent;
        let name = &grant.fleet;
        let store = &self.store;
        let config = &self.config;
        let path = state::inside(store, Path::new(&format!("fleets/{name}.sqlite")))?;
        ensure!(
            !store.join("fleets").is_symlink() && path.symlink_metadata()?.is_file(),
            "missing proposal"
        );
        let graph = Graph::open(&path)?;
        let origin = graph.origin()?;
        ensure!(
            origin["delegate"] == true
                && origin["proposal"] == true
                && origin["session_id"] == self.session_id
                && origin["parent"].is_string(),
            "not a proposal from this session"
        );
        let access = Access {
            root,
            config,
            store,
            from: &origin,
            limits: graph.limits()?,
        };
        // Native proposals are always one foreground task, never retried.
        let job = Job {
            root,
            store,
            config,
            graph: &graph,
            name,
            id: 1,
            epoch: 1,
        };
        let context = match lookup {
            Lookup::Open(tasks) => {
                ensure!(
                    origin
                        .get("goal_task_ids")
                        .map_or(tasks.is_empty(), |ids| ids == &json!(tasks)),
                    "proposal belongs to a different goal task"
                );
                let brief = job.run("brief", || access.check())?;
                ensure!(
                    brief["evidence"] == grant.evidence && brief["patch"] == grant.patch,
                    "review receipt changed"
                );
                field(&brief, "context")?.to_owned()
            }
            Lookup::Recheck(revision) => {
                // The context is immutable. Recheck live authority and sealed bytes,
                // not two Git worktrees, at every subsequent dispatch boundary.
                // authorized() already checked live HEAD against this grant.
                let (write, _, identity) = job.authorized(&|| access.check())?;
                ensure!(write.base == revision, "review base changed");
                grant.check_seal(store, &identity)?;
                String::new()
            }
        };
        ensure!(
            consent(root, config)? == *grant && grant.expires > now()?,
            "review consent expired or revoked"
        );
        Ok(context)
    }
}

#[test]
fn patch_reference_ignores_workspace_supplied_consent() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let root = dunce::canonicalize(temp.path())?;
    let config = root.join("config");
    fs::create_dir(&config)?;
    let payload = json!({"review":true,"workspace":root,"fleet":"demo","patch":"p","evidence":"e",
        "expires":4102444800u64,"base_url":"fixture","model":"test-model"});
    fs::write(config.join(CONSENT), payload.to_string())?;
    assert!(consent(&root, &config).is_err());
    let mut grant = consent(&root.join("other"), &config)?;
    let dir = root.join("patches/demo-1-1");
    fs::create_dir_all(dir.join("edit"))?;
    fs::create_dir(dir.join("verify"))?;
    let id = json!({"name":"demo"});
    let evidence = json!({"identity":id}).to_string();
    grant.evidence = sha(evidence.as_bytes());
    grant.patch = sha(b"sealed");
    fs::write(dir.join("evidence.json"), evidence)?;
    fs::write(dir.join("change.patch"), "sealed")?;
    fs::write(dir.join("owner.json"), id.to_string())?;
    fs::write(
        dir.join("seal.json"),
        json!({"patch":grant.patch}).to_string(),
    )?;
    grant.check_seal(&root, &id)?;
    assert!(grant.check_seal(&root, &Value::Null).is_err());
    for file in ["change.patch", "seal.json", "owner.json"] {
        let path = dir.join(file);
        let before = fs::read(&path)?;
        fs::write(&path, "{}")?;
        assert!(grant.check_seal(&root, &id).is_err());
        fs::write(path, before)?;
    }
    for role in ["edit", "verify"] {
        let path = dir.join(role);
        fs::remove_dir(&path)?;
        assert!(grant.check_seal(&root, &id).is_err());
        fs::create_dir(path)?;
    }
    #[cfg(unix)]
    {
        let link = root.join("link");
        std::os::unix::fs::symlink(&config, &link)?;
        assert!(consent(&root.join("other"), &link).is_err());
        std::os::unix::fs::symlink(&dir, root.join("patches/linked-1-1"))?;
        grant.fleet = "linked".into();
        assert!(grant.check_seal(&root, &id).is_err());
        grant.fleet = "demo".into();
        let moved = root.join("original");
        fs::rename(root.join("patches"), &moved)?;
        std::os::unix::fs::symlink(&moved, root.join("patches"))?;
        assert_eq!(
            grant.check_seal(&root, &id).unwrap_err().to_string(),
            "unexpected patch link"
        );
    }
    Ok(())
}
