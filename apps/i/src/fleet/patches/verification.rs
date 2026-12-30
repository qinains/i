//! Host-pinned checks run against the exact replacement bytes, not a checkout,
//! generated command line, or worker-provided environment.
use super::*;
use std::sync::atomic::AtomicBool;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Suite {
    authorize_execution: bool,
    timeout_seconds: u64,
    compile: Phase,
    lint: Phase,
    regression: Phase,
    coverage: Phase,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Phase {
    runtime: Runtime,
    source: String,
    expected_stdout: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Runtime {
    Ruby,
    Python3,
}

impl Runtime {
    fn interpreter(&self) -> (&'static str, &'static [&'static str]) {
        match self {
            Self::Ruby => ("/usr/bin/ruby", &["--disable-gems", "-e"]),
            Self::Python3 => ("/usr/bin/python3", &["-I", "-S", "-B", "-c"]),
        }
    }
}

pub(super) fn load(
    config: &Path,
    grant: &Grant,
    policy: &i::agent::policy::ToolPolicy,
) -> Result<Option<Suite>> {
    let Some(hash) = &grant.verify_sha256 else {
        return Ok(None);
    };
    let bytes = regular(&config.join("fleet-verification.json"), 65536)?;
    ensure!(sha(&bytes) == *hash, "verification plan changed");
    let suite: Suite = serde_json::from_slice(&bytes)?;
    ensure!(
        suite.authorize_execution && (1..=30).contains(&suite.timeout_seconds),
        "verification execution not authorized"
    );
    ensure!(
        !policy.restricts_shell(),
        "verification blocked by tool policy"
    );
    for (_, phase) in suite.phases() {
        ensure!(
            !phase.source.trim().is_empty()
                && !phase.source.contains('\0')
                && (1..=4096).contains(&phase.expected_stdout.len()),
            "invalid verification command"
        );
    }
    Ok(Some(suite))
}

impl Suite {
    fn phases(&self) -> [(&'static str, &Phase); 4] {
        [
            ("compile", &self.compile),
            ("lint", &self.lint),
            ("regression", &self.regression),
            ("coverage", &self.coverage),
        ]
    }

    pub(super) fn run(
        &self,
        proposal: &Proposal,
        evidence: &mut Vec<Value>,
        recheck: impl Fn() -> Result<()>,
    ) -> Result<bool> {
        let snapshot = tempfile::tempdir()?;
        for (name, content) in &proposal.files {
            safe_path(name)?;
            let path = snapshot.path().join(name);
            fs::create_dir_all(path.parent().context("missing snapshot directory")?)?;
            fs::File::create_new(path)?.write_all(content.as_bytes())?;
        }
        for (name, phase) in self.phases() {
            recheck()?;
            let (program, flags) = phase.runtime.interpreter();
            let mut child = share_sandbox::isolated(snapshot.path(), program)?
                .args(flags)
                .arg(&phase.source)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .group_spawn()
                .context("isolated verification unavailable")?;
            let active = Arc::new(AtomicBool::new(false));
            let out = drain(
                child
                    .inner()
                    .stdout
                    .take()
                    .context("missing verification pipe")?,
                4096,
                active.clone(),
            );
            let (status, timeout, _) = wait_process(
                child,
                Instant::now(),
                Duration::from_secs(self.timeout_seconds),
                &|| false,
                &active,
            )?;
            for _ in 0..10 {
                if out.is_finished() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            ensure!(out.is_finished(), "verification output unavailable");
            let bytes = out
                .join()
                .map_err(|_| anyhow::anyhow!("verification reader failed"))??;
            let passed = !timeout && status.success() && bytes == phase.expected_stdout.as_bytes();
            evidence.push(json!({"phase":name,"exit":status.code(),"timeout":timeout,
                "stdout_sha256":sha(&bytes),"passed":passed}));
            if !passed {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

#[test]
fn python_entrypoint_never_imports_the_local_directory() {
    assert_eq!(
        Runtime::Python3.interpreter(),
        ("/usr/bin/python3", &["-I", "-S", "-B", "-c"][..])
    );
}

#[cfg(all(test, target_os = "macos"))]
#[test]
fn isolated_executor_does_not_trust_output_alone_or_run_later_checks_after_failure() -> Result<()> {
    let proposal = Proposal {
        files: BTreeMap::from([("data".into(), "not executable".into())]),
    };
    for (script, timed_out) in [
        ("puts 'ok'; exit 2", false),
        ("File.write('data','overwrite')", false),
        ("sleep 10", true),
    ] {
        let stage = || Phase {
            runtime: Runtime::Ruby,
            source: script.into(),
            expected_stdout: "ok\n".into(),
        };
        let suite = Suite {
            authorize_execution: true,
            timeout_seconds: 1,
            compile: stage(),
            lint: stage(),
            regression: stage(),
            coverage: stage(),
        };
        let mut receipts = vec![];
        assert!(
            suite
                .run(&proposal, &mut receipts, || anyhow::bail!("revoked"))
                .is_err()
        );
        assert!(receipts.is_empty());
        assert!(!suite.run(&proposal, &mut receipts, || Ok(()))?);
        assert_eq!(receipts.len(), 1);
        assert_eq!(receipts[0]["timeout"], timed_out);
        assert_eq!(receipts[0]["passed"], false);
    }
    Ok(())
}
