use super::*;

struct Fixture {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    store: PathBuf,
    config: PathBuf,
    graph: Graph,
    policy: Value,
}

impl Fixture {
    fn new(replies: &[(&str, &str)]) -> Result<Self> {
        Self::with_goal(replies, None)
    }

    fn with_goal(replies: &[(&str, &str)], goal: Option<&Value>) -> Result<Self> {
        let tmp = tempfile::tempdir()?;
        let home = dunce::canonicalize(tmp.path())?;
        let root = home.join("repo");
        let store = home.join("state");
        let config = home.join("config");
        fs::create_dir(&root)?;
        fs::create_dir(&store)?;
        fs::create_dir(&config)?;
        git(&root, &["init", "--quiet"])?;
        fs::write(root.join("note"), "original\n")?;
        fs::write(root.join("sibling"), "unmodified\n")?;
        fs::write(root.join(".gitignore"), "ignored\n")?;
        git(&root, &["add", "."])?;
        git(
            &root,
            &[
                "-c",
                "user.name=fixture",
                "-c",
                "user.email=fixture@example.test",
                "commit",
                "-qm",
                "fixture",
            ],
        )?;
        let base = String::from_utf8(git(&root, &["rev-parse", "HEAD"])?)?;
        let policy = json!({"workspace":root,"write":true,"fleet":"demo","owner":"maker","base":base.trim(),"expires":now()?+600,
            "paths":["note"],"checks":[{"path":"note","contains":"approved"},{"path":"note","contains":"forbidden","absent":true}]});
        let tasks = (1..=replies.len())
            .map(|id| json!({"id":id,"op":"agent","instruction":"edit note"}))
            .collect::<Vec<_>>();
        let mut origin = json!({"parent":"demo"});
        if let Some(goal) = goal {
            fs::create_dir(store.join("goals"))?;
            state::atomic(&store.join("goals/demo.json"), goal)?;
            origin["goal"] = threads::goal_binding(&store, "demo")?.1;
        }
        let mut graph = Graph::create(
            &store.join("demo.sqlite"),
            serde_json::from_value(
                json!({"version":1,"parent":"demo","budget":tasks.len()+1,"concurrency":2,"tasks":tasks}),
            )?,
            &origin,
        )?;
        for (path, text) in replies {
            let item = graph.pull("maker")?.unwrap();
            graph.submit(
                serde_json::from_value(item["ticket"].clone())?,
                &json!({"files":{(*path):text}}).to_string(),
                true,
            )?;
        }
        Ok(Self {
            _tmp: tmp,
            root,
            config,
            store,
            graph,
            policy,
        })
    }
    fn job(&self, id: i64) -> Job<'_> {
        Job {
            root: &self.root,
            store: &self.store,
            config: &self.config,
            graph: &self.graph,
            name: "demo",
            id,
            epoch: 1,
        }
    }
    fn path(&self, id: i64) -> PathBuf {
        // Match Job::run byte for byte: worktree markers retain native separators.
        self.store.join("patches").join(format!("demo-{id}-1"))
    }
    fn run(&self, id: i64, action: &str) -> Result<Value> {
        self.job(id).run(action, || Ok(()))
    }
    fn grant(&self) -> Result<()> {
        state::atomic(&self.config.join(POLICY), &self.policy)
    }
    fn approve(&self, result: &Value, reviewer: &str, expires: u64) -> Result<()> {
        state::atomic(
            &self.config.join(APPROVAL),
            &json!({"reviewer":reviewer,"patch":result["patch"],"evidence":result["evidence"],"expires":expires}),
        )
    }
}

#[test]
fn shared_replacement_stages_six_variants_without_writing_the_checkout() -> Result<()> {
    let mut f = Fixture::new(&[("note", "unused")])?;
    let paths = (0..6)
        .map(|id| format!("adapter{id}.rs"))
        .collect::<Vec<_>>();
    let originals = paths
        .iter()
        .map(|name| format!("// {name}\nold()\nkeep();\n"))
        .collect::<Vec<_>>();
    for (path, text) in paths.iter().zip(&originals) {
        fs::write(f.root.join(path), text)?;
    }
    git(&f.root, &["add", "."])?;
    git(
        &f.root,
        &[
            "-c",
            "user.name=fixture",
            "-c",
            "user.email=fixture@example.test",
            "commit",
            "-qm",
            "adapters",
        ],
    )?;
    let base = revision(&f.root)?;
    let answer = json!({"replacement":"new();\nverify();"}).to_string();
    let mut hash = Sha256::new();
    for text in &originals {
        hash.update(Sha256::digest(text.as_bytes()));
    }
    let origin = json!({"parent":"demo","delegate":true,"proposal":true,
        "sources":[{"path":paths[0],"start_line":2,"end_line":2,"also":paths[1..]}],
        "evidence_proof":format!("{:x}",hash.finalize())});
    let mut graph = Graph::create(
        &f.store.join("migration.sqlite"),
        serde_json::from_value(json!({
            "version":1,"parent":"demo","budget":1,"concurrency":1,
            "tasks":[{"id":1,"op":"agent","instruction":"migrate"}]
        }))?,
        &origin,
    )?;
    let ticket = graph.pull("native")?.unwrap()["ticket"].clone();
    graph.submit(serde_json::from_value(ticket)?, &answer, false)?;
    f.graph = graph;
    state::atomic(
        &f.config.join("fleet.json"),
        &json!({"global":{"collaboration":true,
        "delegate":true,"concurrency":2,"requests":8,"micros":100000},
        "models":{},"min_quality":0,"min_reliability":0,"context_tokens":8192}),
    )?;
    f.policy["owner"] = json!("native");
    f.policy["base"] = json!(base);
    f.policy["delegate_reply_sha256"] = json!(sha(answer.as_bytes()));
    f.policy["checks"] = json!(
        paths
            .iter()
            .map(|p| json!({"path":p,"contains":"verify();"}))
            .collect::<Vec<_>>()
    );
    f.policy["paths"] = json!(paths[..5]);
    f.grant()?;
    assert!(f.run(1, "stage").is_err());
    f.policy["paths"] = json!(paths);
    f.grant()?;
    fs::write(f.root.join(&paths[5]), "// other\nold()\nkeep();\n")?;
    assert!(f.run(1, "stage").is_err());
    fs::write(f.root.join(&paths[5]), &originals[5])?;
    fs::write(f.root.join(&paths[4]), "// other\ndifferent()\nkeep();\n")?;
    assert!(f.run(1, "stage").is_err());
    fs::write(f.root.join(&paths[4]), &originals[4])?;
    let mut wrong_base = origin.clone();
    wrong_base["evidence_proof"] = json!("wrong");
    assert!(template::check_base(&f.root, &base, &wrong_base).is_err());
    assert!(!f.path(1).exists());
    let staged = f.run(1, "stage")?;
    assert_eq!(staged["identity"]["paths"], json!(paths));
    for (path, text) in paths.iter().zip(&originals) {
        assert_eq!(
            fs::read_to_string(f.path(1).join("edit").join(path))?,
            text.replace("old()", "new();\nverify();")
        );
    }
    assert!(f.run(1, "brief").is_err());
    let checked = f.run(1, "check")?;
    let before = trees::GIT_CALLS.get();
    let brief = f.run(1, "brief")?;
    let calls = trees::GIT_CALLS.get() - before;
    assert!(calls <= 18, "six-file brief used {calls} Git processes");
    assert_eq!(brief["patch"], checked["patch"]);
    assert_eq!(brief["evidence"], checked["evidence"]);
    assert_eq!(brief["compact"], true);
    let context = brief["context"].as_str().unwrap();
    assert_eq!(context.matches("+verify();").count(), 1);
    assert_eq!(context.matches("file adapter").count(), 6);
    assert_eq!(
        brief::tests::restore(context),
        fs::read_to_string(f.path(1).join("change.patch"))?
    );
    assert!(!f.store.join("patches/approved.json").exists());
    f.approve(&checked, "reviewer", now()? + 60)?;
    fs::write(f.root.join(&paths[1]), "// changed\nold()\nkeep();\n")?;
    assert!(f.run(1, "brief").is_err());
    assert!(f.run(1, "approve").is_err());
    assert!(!f.store.join("patches/approved.json").exists());
    fs::write(f.root.join(&paths[1]), &originals[1])?;
    let release = f.run(1, "approve")?;
    assert_eq!(release["applied"], false);
    assert_eq!(release["patch"], staged["patch"]);
    assert_eq!(
        read(&f.store.join("patches/approved.json"))?
            .as_object()
            .unwrap()
            .len(),
        6
    );
    f.run(1, "clean")?;
    for (path, text) in paths.iter().zip(&originals) {
        assert_eq!(fs::read_to_string(f.root.join(path))?, *text);
    }
    Ok(())
}

#[test]
fn delegate_proposals_need_separate_exact_grants_and_current_sources() -> Result<()> {
    let mut f = Fixture::new(&[("note", "unused")])?;
    let proof = sha(&Sha256::digest(fs::read(f.root.join("note"))?));
    let answer = json!({"files":{"note":"approved change\n"}}).to_string();
    let origin = json!({"parent":"demo","delegate":true,"proposal":true,
        "sources":[{"path":"note","start_line":1,"end_line":1}],"evidence_proof":proof});
    let mut graph = Graph::create(
        &f.store.join("proposed.sqlite"),
        serde_json::from_value(
            json!({"version":1,"parent":"demo","budget":1,"concurrency":1,
            "tasks":[{"id":1,"op":"agent","instruction":"edit note"}]}),
        )?,
        &origin,
    )?;
    let item = graph.pull("native")?.unwrap();
    graph.submit(
        serde_json::from_value(item["ticket"].clone())?,
        &answer,
        false,
    )?;
    f.graph = graph;
    f.policy["owner"] = json!("native");
    f.policy["retire_worktrees"] = json!(true);
    for approval in [Value::Null, json!(sha(b"not the recorded answer"))] {
        f.policy["delegate_reply_sha256"] = approval;
        f.grant()?;
        assert!(f.run(1, "stage").is_err());
        assert!(!f.path(1).exists());
    }
    f.policy["delegate_reply_sha256"] = json!(sha(answer.as_bytes()));
    f.grant()?;
    assert!(f.run(1, "stage").is_err());
    let policy = f.config.join("fleet.json");
    let mut access = json!({"global":{"collaboration":true,"delegate":true,"concurrency":2,"requests":8,
        "micros":100000},"models":{},"min_quality":0,"min_reliability":0,"context_tokens":8192});
    state::atomic(&policy, &access)?;
    let grant: Grant = serde_json::from_value(f.policy.clone())?;
    assert!(approved_source(&f.root, &json!({}), &grant, &answer).is_err());
    for (key, value) in [
        ("proposal", json!(false)),
        ("parent", Value::Null),
        ("sources", json!([])),
    ] {
        let mut invalid = origin.clone();
        invalid[key] = value;
        assert!(approved_source(&f.root, &invalid, &grant, &answer).is_err());
    }
    let mut bad = origin.clone();
    bad["sources"][0]["path"] = json!("sibling");
    bad["evidence_proof"] = json!(sha(&Sha256::digest(fs::read(f.root.join("sibling"))?)));
    assert!(approved_source(&f.root, &bad, &grant, &answer).is_err());
    for text in [
        json!({"files":{}}),
        json!({"files":{"a":"\0"}}),
        json!({"files":{"../a":"x"}}),
    ] {
        assert!(proposal_paths(&text.to_string()).is_err());
    }
    f.run(1, "stage")?;
    fs::write(f.root.join("note"), "changed outside the worktree")?;
    assert!(f.run(1, "check").is_err());
    fs::write(f.root.join("note"), "original\n")?;
    let receipt = f.run(1, "check")?;
    f.approve(&receipt, "reviewer", now()? + 60)?;
    access["global"]["delegate"] = json!(false);
    state::atomic(&policy, &access)?;
    assert!(f.run(1, "approve").is_err());
    assert!(f.path(1).join("edit").exists());
    access["global"]["delegate"] = json!(true);
    state::atomic(&policy, &access)?;
    let outcome = f.run(1, "approve")?;
    assert_eq!(outcome["applied"], false);
    assert_eq!(outcome["cleaned"], true);
    for role in ["edit", "verify"] {
        assert!(!f.path(1).join(role).exists());
    }
    assert!(f.path(1).join("change.patch").is_file());
    assert!(f.path(1).join("evidence.json").is_file());
    f.run(1, "clean")?;
    assert_eq!(fs::read_to_string(f.root.join("note"))?, "original\n");
    Ok(())
}

#[test]
fn separate_edits_and_audits_preserve_dirty_tree_and_release_only_once() -> Result<()> {
    let f = Fixture::new(&[("note", "approved a\n"), ("note", "approved b\n")])?;
    fs::write(f.root.join("sibling"), "my unrelated change")?;
    f.grant()?;
    for id in [1, 2] {
        let staged = f.run(id, "stage")?;
        assert_eq!(staged["identity"]["owner"], "maker");
        assert_eq!(staged["identity"]["base"], f.policy["base"]);
        assert!(f.run(id, "stage").is_err());
    }
    let a = f.run(1, "check")?;
    let b = f.run(2, "check")?;
    let brief = f.run(1, "brief")?;
    assert_eq!(brief["compact"], false);
    assert_eq!(
        brief["context"],
        fs::read_to_string(f.path(1).join("change.patch"))?
    );
    assert_ne!(a["patch"], b["patch"]);
    assert_eq!(
        fs::read_to_string(f.path(1).join("verify/note"))?,
        "approved a\n"
    );
    assert_eq!(
        fs::read_to_string(f.path(2).join("edit/note"))?,
        "approved b\n"
    );
    let proof = read(&f.path(1).join("evidence.json"))?;
    assert_eq!(proof["checks"][2]["exit"], 1);
    assert_eq!(proof["checks"][2]["passed"], true);
    assert!(f.run(1, "approve").is_err());
    f.approve(&a, " ", now()? + 300)?;
    assert!(f.run(1, "approve").is_err());
    for key in ["patch", "evidence"] {
        let mut other = a.clone();
        other[key] = b[key].clone();
        f.approve(&other, "reviewer", now()? + 300)?;
        assert_eq!(
            f.run(1, "approve").unwrap_err().to_string(),
            "missing or stale human approval"
        );
    }
    assert!(!f.store.join("patches/approved.json").exists());
    for author in ["maker", " maker ", "MaKer"] {
        f.approve(&a, author, now()? + 300)?;
        assert!(f.run(1, "approve").is_err(), "{author:?} self-approved");
        assert!(!f.store.join("patches/approved.json").exists());
    }
    f.approve(&a, "reviewer", now()? - 1)?;
    assert!(f.run(1, "approve").is_err());
    f.approve(&a, "reviewer", now()? + 300)?;
    fs::write(f.root.join("note"), "my work")?;
    assert!(f.run(1, "approve").is_err());
    assert_eq!(fs::read_to_string(f.root.join("note"))?, "my work");
    fs::write(f.root.join("note"), "original\n")?;
    let result = f.run(1, "approve")?;
    assert_eq!(result["applied"], false);
    assert!(f.run(1, "approve").is_err());
    f.approve(&b, "reviewer", now()? + 300)?;
    assert!(f.run(2, "approve").is_err());
    assert_eq!(fs::read_to_string(f.root.join("note"))?, "original\n");
    // Simulate the human step only in this throwaway repository.
    let patch = field(&result, "file")?;
    git(&f.root, &["apply", "--", patch])?;
    assert!(git(&f.root, &["apply", "--", patch]).is_err());
    assert_eq!(fs::read_to_string(f.root.join("note"))?, "approved a\n");
    assert_eq!(
        fs::read_to_string(f.root.join("sibling"))?,
        "my unrelated change"
    );
    assert_eq!(f.graph.status()?["state"], json!({"review":2}));
    for id in [1, 2] {
        f.run(id, "clean")?;
        assert!(f.path(id).join("change.patch").is_file());
        assert!(!f.path(id).join("edit").exists());
    }
    Ok(())
}

#[test]
fn invalid_authority_targets_and_revisions_do_not_create_worktrees() -> Result<()> {
    let mut f = Fixture::new(&[
        ("note", "approved\n"),
        ("sibling", "bad"),
        ("../outside", "bad"),
    ])?;
    assert!(f.run(1, "stage").is_err());
    f.policy["owner"] = json!("other");
    f.grant()?;
    assert!(f.run(1, "stage").is_err());
    f.policy["owner"] = json!("maker");
    f.grant()?;
    let settings = f.config.join("config.json");
    state::atomic(
        &settings,
        &json!({"tool_policy":{"deny":[{"tool":"write","when":{"path":f.root.join("note")}}]}}),
    )?;
    assert!(
        f.run(1, "stage")
            .unwrap_err()
            .to_string()
            .contains("denied")
    );
    state::atomic(
        &settings,
        &json!({"tool_policy":{"deny":[{"tool":"write"}]}}),
    )?;
    assert_eq!(
        f.run(1, "stage").unwrap_err().to_string(),
        "file policy blocks unattended staging"
    );
    fs::remove_file(settings)?;
    fs::create_dir(f.root.join(".i"))?;
    let project = f.root.join(".i/settings.json");
    state::atomic(&project, &json!({"edit":"ask"}))?;
    assert!(
        f.run(1, "stage")
            .unwrap_err()
            .to_string()
            .contains("file policy")
    );
    fs::remove_file(project)?;
    assert!(f.run(2, "stage").is_err());
    assert!(f.run(3, "stage").is_err());
    assert!(f.job(1).run("stage", || bail!("disabled")).is_err());
    assert!(!f.store.join("patches").exists());
    assert!(safe_path(&"a".repeat(257)).is_err());
    for path in [
        "../other",
        "/tmp/test",
        "foo/../bar",
        ".git/config",
        "note.",
        "x//y",
        "x\\y",
    ] {
        assert!(safe_path(path).is_err());
    }
    #[cfg(unix)]
    {
        fs::remove_file(f.root.join("note"))?;
        std::os::unix::fs::symlink(f.root.join("sibling"), f.root.join("note"))?;
        assert!(f.run(1, "stage").is_err());
        assert!(!f.path(1).exists());
        assert_eq!(fs::read_to_string(f.root.join("sibling"))?, "unmodified\n");
    }
    assert!(command(&f.root, &f.store, "demo", &f.graph, &[], || Ok(())).is_err());
    Ok(())
}

#[test]
fn malformed_grants_checks_and_binary_replies_fail_before_allocation() -> Result<()> {
    let mut f = Fixture::new(&[("note", "approved"), ("note", "approved\0bad")])?;
    let valid = f.policy.clone();
    for (field, value) in [
        ("workspace", json!(f.store)),
        ("fleet", json!("other")),
        ("expires", json!(0)),
        ("owner", json!(" ")),
        ("checks", json!([])),
    ] {
        f.policy = valid.clone();
        f.policy[field] = value;
        f.grant()?;
        assert_eq!(
            f.run(1, "stage").unwrap_err().to_string(),
            "invalid or expired patch grant"
        );
    }
    for (field, value) in [
        ("path", "sibling".to_owned()),
        ("contains", " ".to_owned()),
        ("contains", "x".repeat(1025)),
        ("contains", "a\nb".to_owned()),
    ] {
        f.policy = valid.clone();
        f.policy["checks"][1][field] = json!(value);
        f.grant()?;
        assert_eq!(f.run(1, "stage").unwrap_err().to_string(), "invalid check");
    }
    f.policy = valid;
    f.grant()?;
    assert_eq!(
        f.run(2, "stage").unwrap_err().to_string(),
        "unapproved write or missing check"
    );
    assert!(!f.store.join("patches").exists());
    Ok(())
}

#[test]
fn only_a_current_review_with_matching_task_and_attempt_can_be_staged() -> Result<()> {
    let mut f = Fixture::new(&[("note", "obsolete")])?;
    f.grant()?;
    for (name, delegate) in [("delegate", true), ("gap", false)] {
        let graph = Graph::create(
            &f.store.join(format!("{name}.sqlite")),
            serde_json::from_value(json!({"version":1,"budget":1,"concurrency":1,
                "tasks":[{"id":2,"op":"agent","instruction":"edit note"}]}))?,
            &json!({"delegate":delegate}),
        )?;
        let mut job = f.job(if delegate { 2 } else { 1 });
        job.graph = &graph;
        assert_eq!(
            job.run("stage", || Ok(())).unwrap_err().to_string(),
            "not a current worker proposal"
        );
    }
    f.graph.review(1, 1, false)?;
    assert!(f.run(1, "stage").is_err());
    let item = f.graph.pull("maker")?.unwrap();
    f.graph.submit(
        serde_json::from_value(item["ticket"].clone())?,
        &json!({"files":{"note":"approved"}}).to_string(),
        true,
    )?;
    assert!(f.run(1, "stage").is_err());
    let mut retry = f.job(1);
    retry.epoch = 2;
    let (_, proposal, identity) = retry.authorized(&|| Ok(()))?;
    assert_eq!(proposal.files["note"], "approved");
    assert_eq!(identity["epoch"], 2);
    assert!(!f.store.join("patches").exists());
    Ok(())
}

#[test]
fn cleanup_never_adopts_an_existing_directory_or_link() -> Result<()> {
    let f = Fixture::new(&[("note", "approved")])?;
    assert!(f.run(0, "clean").is_err());
    let mut old = f.job(1);
    old.epoch = 0;
    assert!(old.run("clean", || Ok(())).is_err());
    #[cfg(unix)]
    {
        let link = f.store.join("patches");
        std::os::unix::fs::symlink(&f.store, &link)?;
        assert_eq!(
            f.run(1, "clean").unwrap_err().to_string(),
            "patch store must be outside workspace"
        );
        fs::remove_file(link)?;
    }
    let path = f.path(1);
    fs::create_dir_all(&path)?;
    for (name, id) in [("other", 1), ("demo", 2)] {
        state::atomic(
            &path.join("owner.json"),
            &json!({"name":name,"id":id,"epoch":1}),
        )?;
        assert_eq!(f.run(1, "clean").unwrap_err().to_string(), "wrong owner");
    }
    let tree = Tree::new(&f.root, &path, "edit", field(&f.policy, "base")?);
    let edit = path.join("edit");
    fs::create_dir(&edit)?;
    assert!(tree.create().is_err());
    assert!(!path.join("edit.json").exists());
    #[cfg(unix)]
    {
        fs::remove_dir(&edit)?;
        std::os::unix::fs::symlink(&f.root, &edit)?;
        assert!(tree.create().is_err());
        state::atomic(&path.join("edit.json"), &json!({}))?;
        assert_eq!(
            tree.clean().unwrap_err().to_string(),
            "unexpected worktree directory"
        );
        assert!(edit.is_symlink());
    }
    assert_eq!(fs::read_to_string(f.root.join("note"))?, "original\n");
    Ok(())
}

#[test]
fn brief_checks_revocation_under_lock_without_allocating_a_store() -> Result<()> {
    let f = Fixture::new(&[("note", "approved")])?;
    f.grant()?;
    assert!(f.run(1, "brief").is_err());
    assert!(!f.store.join("patches").exists());
    f.run(1, "stage")?;
    f.run(1, "check")?;
    let before = fs::read(f.path(1).join("change.patch"))?;
    for boundary in [2, 3] {
        f.grant()?;
        let calls = std::cell::Cell::new(0);
        let result = f.job(1).run("brief", || {
            calls.set(calls.get() + 1);
            if calls.get() == boundary {
                fs::remove_file(f.config.join(POLICY))?;
            }
            Ok(())
        });
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("local patch grant")
        );
        assert_eq!(calls.get(), boundary);
        assert_eq!(fs::read(f.path(1).join("change.patch"))?, before);
        assert!(!f.store.join("patches/approved.json").exists());
    }
    f.grant()?;
    assert_eq!(f.run(1, "brief")?["patch"], sha(&before));
    Ok(())
}

#[test]
fn raw_proposal_matches_patch_bytes_and_rejects_path_or_content_drift() -> Result<()> {
    let f = Fixture::new(&[("note", "approved")])?;
    let base = revision(&f.root)?;
    let tree = Tree::new(&f.root, &f.store, "edit", &base);
    tree.create()?;
    let dir = f.store.join("edit");
    let mut proposal = Proposal {
        files: BTreeMap::from([("note".to_owned(), "approved".to_owned())]),
    };
    assert!(tree.proposal(&proposal).is_err());
    fs::write(dir.join("note"), "stale")?;
    assert!(tree.proposal(&proposal).is_err());
    fs::write(dir.join("note"), "approved")?;
    let patch = git(
        &dir,
        &[
            "diff",
            "--binary",
            "--full-index",
            "--no-ext-diff",
            "--no-textconv",
            "--src-prefix=a/",
            "--dst-prefix=b/",
            "HEAD",
            "--",
        ],
    )?;
    assert_eq!(tree.proposal(&proposal)?, patch);
    fs::write(dir.join("sibling"), "approved")?;
    assert!(tree.proposal(&proposal).is_err());
    fs::write(dir.join("note"), "original\n")?;
    assert!(tree.proposal(&proposal).is_err());
    fs::write(dir.join("note"), "approved")?;
    proposal.files.insert("sibling".into(), "approved".into());
    assert!(tree.proposal(&proposal).is_ok());
    fs::write(dir.join("sibling"), "unmodified\n")?;
    assert!(tree.proposal(&proposal).is_err());
    fs::remove_file(dir.join("note"))?;
    assert!(tree.proposal(&proposal).is_err());
    assert_eq!(fs::read(f.root.join("note"))?, b"original\n");
    Ok(())
}

#[test]
#[cfg(unix)]
fn raw_proposal_rejects_replacing_a_tracked_symlink_with_matching_bytes() -> Result<()> {
    let f = Fixture::new(&[("note", "approved")])?;
    std::os::unix::fs::symlink("note", f.root.join("alias"))?;
    git(&f.root, &["add", "alias"])?;
    git(
        &f.root,
        &[
            "-c",
            "user.name=fixture",
            "-c",
            "user.email=fixture@example.test",
            "commit",
            "-qm",
            "tracked link",
        ],
    )?;
    let base = revision(&f.root)?;
    let tree = Tree::new(&f.root, &f.store, "edit", &base);
    tree.create()?;
    let path = f.store.join("edit/alias");
    fs::remove_file(&path)?;
    fs::write(&path, "approved")?;
    let proposal: Proposal = serde_json::from_value(json!({"files":{"alias":"approved"}}))?;
    assert_eq!(
        tree.proposal(&proposal).unwrap_err().to_string(),
        "proposal paths or file types changed"
    );
    assert!(f.root.join("alias").is_symlink());
    assert_eq!(fs::read(f.root.join("note"))?, b"original\n");
    Ok(())
}

#[test]
fn tracked_executables_are_valid_targets_but_untracked_files_and_stale_bases_are_not() -> Result<()>
{
    let f = Fixture::new(&[("note", "approved")])?;
    f.grant()?;
    fs::write(f.root.join("local"), "untracked")?;
    assert!(trees::target(&f.root, "local").is_err());
    git(&f.root, &["update-index", "--chmod=+x", "note"])?;
    git(
        &f.root,
        &[
            "-c",
            "user.name=fixture",
            "-c",
            "user.email=fixture@example.test",
            "commit",
            "-qm",
            "fixture executable",
        ],
    )?;
    assert_eq!(trees::target(&f.root, "note")?, f.root.join("note"));
    let base = revision(&f.root)?;
    let tree = Tree::new(&f.root, &f.store, "edit", &base);
    tree.create()?;
    tree.replace("note", "approved")?;
    let proposal: Proposal = serde_json::from_value(json!({"files":{"note":"approved"}}))?;
    assert!(!tree.proposal(&proposal)?.is_empty());
    let nested = f.root.join("nested");
    fs::create_dir(&nested)?;
    assert!(trees::baseline(&nested, &base).is_err());
    git(&f.root, &["config", "filter.fixture.clean", "cat"])?;
    assert!(trees::baseline(&f.root, &base).is_err());
    git(&f.root, &["config", "--unset", "filter.fixture.clean"])?;
    assert_eq!(
        f.run(1, "stage").unwrap_err().to_string(),
        "base commit changed"
    );
    assert!(!f.store.join("patches").exists());
    Ok(())
}

#[test]
fn newly_created_goal_cannot_adopt_an_old_proposal() -> Result<()> {
    let f = Fixture::new(&[("note", "approved\n")])?;
    f.grant()?;
    fs::create_dir(f.store.join("goals"))?;
    state::atomic(
        &f.store.join("goals/demo.json"),
        &json!({"objective":"new task","done":false}),
    )?;
    assert!(f.run(1, "stage").is_err());
    assert!(!f.path(1).exists());
    assert_eq!(fs::read_to_string(f.root.join("note"))?, "original\n");
    Ok(())
}

#[test]
fn stale_goal_revocation_missing_or_substituted_evidence_blocks_release() -> Result<()> {
    let mut state = json!({"objective":"fix","done":false});
    let mut f = Fixture::with_goal(&[("note", "approved\n")], Some(&state))?;
    f.grant()?;
    let goal = f.store.join("goals/demo.json");
    f.run(1, "stage")?;
    assert!(f.run(1, "approve").is_err());
    state["constraints"] = json!(["no edit"]);
    state::atomic(&goal, &state)?;
    assert!(f.run(1, "check").is_err());
    assert!(!f.path(1).join("verify").exists());
    state["constraints"] = json!([]);
    state["elapsed_ms"] = json!(123);
    state::atomic(&goal, &state)?;
    let receipt = f.run(1, "check")?;
    f.approve(&receipt, "reviewer", now()? + 30)?;
    state["objective"] = json!("stop");
    state::atomic(&goal, &state)?;
    assert!(f.run(1, "approve").is_err());
    assert!(!f.store.join("patches/approved.json").exists());
    state["objective"] = json!("fix");
    state::atomic(&goal, &state)?;
    f.policy["write"] = json!(false);
    f.grant()?;
    assert!(f.run(1, "approve").is_err());
    f.policy["write"] = json!(true);
    f.grant()?;
    let patch = f.path(1).join("change.patch");
    let before = fs::read(&patch)?;
    fs::write(&patch, "tampered")?;
    assert!(f.run(1, "brief").is_err());
    assert!(f.run(1, "approve").is_err());
    let seal = f.path(1).join("seal.json");
    for substitute in ["", "tampered"] {
        fs::write(&patch, substitute)?;
        state::atomic(&seal, &json!({"patch":sha(substitute.as_bytes())}))?;
        assert_eq!(
            f.run(1, "approve").unwrap_err().to_string(),
            "patch changed"
        );
    }
    fs::write(&patch, before)?;
    state::atomic(&seal, &json!({"patch":receipt["patch"]}))?;
    let proof = f.path(1).join("evidence.json");
    let original = read(&proof)?;
    for key in ["identity", "patch", "checks"] {
        let mut altered = original.clone();
        altered[key] = Value::Null;
        state::atomic(&proof, &altered)?;
        let mut forged = receipt.clone();
        forged["evidence"] = json!(sha(&fs::read(&proof)?));
        f.approve(&forged, "reviewer", now()? + 300)?;
        let error = f.run(1, "approve").unwrap_err().to_string();
        assert_eq!(
            error,
            if key == "checks" {
                "checks changed"
            } else {
                "missing or failed evidence"
            }
        );
    }
    fs::remove_file(proof)?;
    assert!(f.run(1, "approve").is_err());
    assert!(!f.store.join("patches/approved.json").exists());
    state["done"] = json!(true);
    state::atomic(&goal, &state)?;
    assert!(f.run(1, "stage").is_err());
    f.run(1, "clean")?;
    assert!(!f.path(1).join("verify").exists());
    assert!(!f.path(1).join("edit").exists());
    Ok(())
}

#[test]
fn patch_review_never_truncates_an_oversized_diff() -> Result<()> {
    let text = format!("approved {}\n", "x".repeat(8040));
    let f = Fixture::new(&[("note", &text)])?;
    f.grant()?;
    f.run(1, "stage")?;
    let checked = f.run(1, "check")?;
    let patch = f.path(1).join("change.patch");
    assert!(f.run(1, "brief").unwrap_err().to_string().contains("8192"));
    assert_eq!(sha(&fs::read(patch)?), checked["patch"]);
    assert!(!f.store.join("patches/approved.json").exists());
    Ok(())
}

#[test]
fn failing_command_and_unknown_edits_cannot_be_approved_or_removed() -> Result<()> {
    let f = Fixture::new(&[("note", "approved but forbidden\n")])?;
    f.grant()?;
    let staged = f.run(1, "stage")?;
    assert!(f.run(1, "check").is_err());
    let file = f.path(1).join("evidence.json");
    let record = read(&file)?;
    assert_eq!(record["passed"], false);
    assert!(f.run(1, "brief").is_err());
    assert_eq!(record["checks"][2]["exit"], 0);
    f.approve(
        &json!({"patch":staged["patch"],"evidence":sha(&fs::read(&file)?)}),
        "human",
        now()? + 30,
    )?;
    assert!(f.run(1, "approve").is_err());
    let mut forged = record;
    forged["passed"] = json!(true);
    state::atomic(&file, &forged)?;
    assert_eq!(
        f.run(1, "brief").unwrap_err().to_string(),
        "missing or failed review checks"
    );
    f.approve(
        &json!({"patch":staged["patch"],"evidence":sha(&fs::read(&file)?)}),
        "human",
        now()? + 300,
    )?;
    assert_eq!(
        f.run(1, "approve").unwrap_err().to_string(),
        "checks changed"
    );
    assert!(!f.store.join("patches/approved.json").exists());
    let tree = f.path(1).join("edit");
    fs::write(tree.join("ignored"), "keep")?;
    assert!(f.run(1, "clean").is_err());
    assert!(tree.join("ignored").is_file());
    fs::remove_file(tree.join("ignored"))?;
    fs::write(tree.join("sibling"), "keep")?;
    assert!(f.run(1, "clean").is_err());
    assert_eq!(fs::read_to_string(tree.join("sibling"))?, "keep");
    fs::write(tree.join("sibling"), "unmodified\n")?;
    fs::remove_file(f.path(1).join("edit.json"))?;
    assert!(f.run(1, "clean").is_err());
    assert!(tree.is_dir());
    Ok(())
}

#[test]
fn reopened_ledger_cleans_a_registered_interrupted_tree_only() -> Result<()> {
    let f = Fixture::new(&[("note", "approved\n")])?;
    f.grant()?;
    f.run(1, "stage")?;
    let path = f.path(1);
    let base = field(&f.policy, "base")?;
    // Simulate a crash just after registering the independent verifier.
    Tree::new(&f.root, &path, "verify", base).create()?;
    let reopened = Graph::open(&f.store.join("demo.sqlite"))?;
    let mut job = f.job(1);
    job.graph = &reopened;
    fs::remove_file(f.config.join(POLICY))?;

    // Even an equivalent spelling must not authorize deletion of either tree.
    let marker = path.join("verify.json");
    let identity = read(&marker)?;
    let mut alias = identity.clone();
    alias["path"] = json!(path.join("./verify"));
    state::atomic(&marker, &alias)?;
    assert_eq!(
        job.run("clean", || Ok(())).unwrap_err().to_string(),
        "unowned worktree"
    );
    assert_eq!(fs::read(path.join("verify/note"))?, b"original\n");
    assert_eq!(fs::read(path.join("edit/note"))?, b"approved\n");

    state::atomic(&marker, &identity)?;
    job.run("clean", || Ok(()))?;
    job.run("clean", || Ok(()))?;
    assert!(!path.join("verify").exists());
    assert!(!path.join("edit").exists());
    Ok(())
}
