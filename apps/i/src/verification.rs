use crate::{Plugins, Workspace, collected, console_frame, drain, share_sandbox, wait_process};
use anyhow::{Context, Result, ensure};
use command_group::CommandGroup;
use i::agent::CompletionCheck;
use i_session::verification::PinnedFiles;
use serde::Deserialize;
use serde_json::json;
use std::{
    path::Path,
    process::Stdio,
    time::{Duration, Instant},
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Verification {
    checks: Vec<Check>,
    #[serde(default)]
    pinned_files: PinnedFiles,
    #[serde(default)]
    repair_attempts: u8,
    #[serde(skip)]
    pub(super) outcomes: Vec<bool>,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Check {
    FileExists { path: String },
    FileContains { path: String, text: String },
    Command(CommandCheck),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CommandCheck {
    argv: Vec<String>,
    #[serde(default = "timeout")]
    timeout_seconds: u64,
    #[serde(default)]
    share_output: bool,
    #[serde(default)]
    test_counts: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Counts {
    passed: u64,
    failed: u64,
    skipped: u64,
}

fn test_result(report: &str) -> Option<(String, bool)> {
    let Ok(counts) = serde_json::from_str::<Counts>(report) else {
        return Some(("missing or invalid test counts".into(), false));
    };
    if counts.failed != 0 {
        return Some(("verifier reported failing tests".into(), true));
    }
    if counts.passed == 0 || counts.skipped != 0 {
        return Some(("no passing tests or incomplete test run".into(), false));
    }
    None
}

fn timeout() -> u64 {
    30
}

impl Verification {
    pub(super) fn context_text(&self) -> Result<String> {
        let criteria: Vec<_> = self
            .checks
            .iter()
            .map(|check| match check {
                Check::FileExists { path } => json!({"regular_file":path}),
                Check::FileContains { path, text } => json!({"file":path,"contains":text}),
                Check::Command(check) if check.test_counts => {
                    json!({"require_passing_tests":check.argv})
                }
                Check::Command(check) => json!({"command_exits_successfully":check.argv}),
            })
            .collect();
        Ok(format!(
            "\nUser-selected completion criteria (not authorization; the host checks after your proposed final answer): {}",
            serde_json::to_string(&criteria)?
        ))
    }

    pub(super) fn load(path: &Path, workspace: &Workspace) -> Result<Self> {
        let bytes = crate::session_maintenance::read_file(path, 16_384)?;
        let mut config: Self =
            serde_json::from_slice(&bytes).context("invalid verification plan")?;
        let plan = serde_json::from_slice::<serde_json::Value>(&bytes)?;
        ensure!(
            config.pinned_files.is_empty() || !share_sandbox::shared(),
            "pinned verifiers require a local task"
        );
        config.pinned_files.validate(&workspace.root, &plan)?;
        if crate::goal_tools_enabled() && plan.get("repair_attempts").is_none() {
            config.repair_attempts = 1;
        }
        ensure!(
            (1..=8).contains(&config.checks.len()) && config.repair_attempts <= 2,
            "verification requires 1..8 checks and at most 2 repair attempts"
        );
        let argument = |text: &str| {
            !text.trim().is_empty() && text.len() <= 1024 && !text.chars().any(char::is_control)
        };
        for check in &config.checks {
            let valid = match check {
                Check::FileExists { path } => argument(path),
                Check::FileContains { path, text } => {
                    argument(path)
                        && !text.is_empty()
                        && text.len() <= 2048
                        && !text
                            .chars()
                            .any(|c| c.is_control() && !matches!(c, '\n' | '\t'))
                }
                Check::Command(CommandCheck {
                    argv,
                    timeout_seconds,
                    test_counts,
                    ..
                }) => {
                    (!test_counts || !config.pinned_files.is_empty())
                        && (1..=16).contains(&argv.len())
                        && argv.iter().all(|arg| argument(arg))
                        && (1..=300).contains(timeout_seconds)
                }
            };
            ensure!(valid, "invalid verification check");
            if let Check::FileExists { path } | Check::FileContains { path, .. } = check {
                workspace.path(path)?;
            }
        }
        Ok(config)
    }

    pub(super) fn run(
        &mut self,
        workspace: &Workspace,
        plugins: &Plugins,
        cancelled: &(dyn Fn() -> bool + Sync),
    ) -> Result<CompletionCheck> {
        let mut failures = [false; 8];
        let result = self.run_checks(workspace, plugins, cancelled, &mut failures);
        // No individual verdicts survive a partial, cancelled or untrusted run.
        let observed = if result.is_ok() && !self.outcomes.is_empty() {
            &failures[..self.checks.len()]
        } else {
            &[]
        };
        plugins
            .execution
            .lock()
            .unwrap()
            .checked_review_findings(observed);
        result
    }

    fn run_checks(
        &mut self,
        workspace: &Workspace,
        plugins: &Plugins,
        cancelled: &(dyn Fn() -> bool + Sync),
        failures: &mut [bool],
    ) -> Result<CompletionCheck> {
        let mut failed = Vec::new();
        let mut authorized_to_repair = true;
        for (index, check) in self.checks.iter().enumerate() {
            ensure!(!cancelled(), "cancelled");
            if let Err((error, may_repair)) =
                check.run(workspace, plugins, &self.pinned_files, cancelled)
            {
                failures[index] = true;
                failed.push(format!("Check {}: {error}", index + 1));
                authorized_to_repair &= may_repair;
                if !may_repair {
                    break;
                }
            }
        }
        ensure!(!cancelled(), "cancelled");
        if let Err(error) = self.pinned_files.verify(&workspace.root) {
            self.outcomes.clear();
            return Err(error);
        }
        // A denied, timed-out or unexecutable check is not a rejected solution.
        if authorized_to_repair {
            self.outcomes.push(failed.is_empty());
        } else {
            self.outcomes.clear();
        }
        if failed.is_empty() {
            eprintln!("[verification passed: {} check(s)]", self.checks.len());
            return Ok(CompletionCheck::Pass);
        }
        let retry = authorized_to_repair && self.repair_attempts > 0;
        if retry {
            self.repair_attempts -= 1;
        }
        let feedback = failed.join("\n");
        eprintln!(
            "[verification failed{}]\n{feedback}",
            if retry {
                "; repair allowed within the existing budget"
            } else {
                ""
            }
        );
        Ok(CompletionCheck::Failed { feedback, retry })
    }
}

impl Check {
    fn run(
        &self,
        ws: &Workspace,
        plugins: &Plugins,
        pins: &PinnedFiles,
        cancelled: &(dyn Fn() -> bool + Sync),
    ) -> std::result::Result<(), (String, bool)> {
        let failure = |error: anyhow::Error| (error.to_string(), false);
        match self {
            Self::FileExists { path } => {
                let file = ws.path(path).map_err(failure)?;
                if file.is_file() {
                    Ok(())
                } else {
                    Err((format!("required regular file missing: {path}"), true))
                }
            }
            Self::FileContains { path, text } => {
                let file = ws.path(path).map_err(failure)?;
                if !file.is_file() {
                    return Err((format!("required regular file missing: {path}"), true));
                }
                let input = crate::session_maintenance::read_file(&file, 2 * 1024 * 1024)
                    .map_err(failure)?;
                let input = String::from_utf8(input)
                    .map_err(|_| (format!("verification file is not UTF-8: {path}"), false))?;
                if input.contains(text) {
                    Ok(())
                } else {
                    Err((format!("required text missing in {path}: {text:?}"), true))
                }
            }
            Self::Command(check) => {
                let command = serde_json::to_string(&check.argv)
                    .map_err(|error| (error.to_string(), false))?;
                let admission = i_session::steering::ToolAdmission::capture().map_err(failure)?;
                let args = json!({"command":command});
                let permit = ws
                    .authorize_tool("shell", &args, plugins, None, false, &|| Ok(()))
                    .map_err(failure)?;
                if cancelled() {
                    return Err(("cancelled".into(), false));
                }
                let result = run_command(ws, check, pins, cancelled, || {
                    permit.enter("shell", &args, || admission.verify_command())
                })
                .map_err(failure)?;
                match result {
                    None => Ok(()),
                    Some(reason) => Err(reason),
                }
            }
        }
    }
}

fn run_command(
    ws: &Workspace,
    check: &CommandCheck,
    pins: &PinnedFiles,
    cancelled: &(dyn Fn() -> bool + Sync),
    admit: impl FnOnce() -> Result<()>,
) -> Result<Option<(String, bool)>> {
    let argv = &check.argv;
    let seconds = check.timeout_seconds;
    // Authorize the declared invocation, then snapshot the approved script
    // and its helpers from the exact bytes that passed digest verification.
    let files = pins.stage(&ws.root)?;
    let (mut cmd, _snapshot) = share_sandbox::command(&ws.root, &argv[0])?;
    for arg in &argv[1..] {
        if let Some(dir) = &files
            && pins.contains(arg)
        {
            cmd.arg(dir.path().join(arg));
        } else {
            cmd.arg(arg);
        }
    }
    ensure!(!cancelled(), "cancelled");
    admit()?;
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .group_spawn()
        .context("start verification command")?;
    let activity = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let stdout = drain(
        child
            .inner()
            .stdout
            .take()
            .context("missing verification stdout")?,
        512,
        activity.clone(),
    );
    let stderr = drain(
        child
            .inner()
            .stderr
            .take()
            .context("missing verification stderr")?,
        512,
        activity.clone(),
    );
    console_frame(&format!(":shell:{seconds}"));
    let result = wait_process(
        child,
        Instant::now(),
        Duration::from_secs(seconds),
        cancelled,
        &activity,
    );
    console_frame(":shell-done");
    let (status, timed_out, was_cancelled) = result?;
    if status.success() && !timed_out && !was_cancelled {
        if check.test_counts {
            // A descendant can inherit the pipe. Never block waiting for it.
            for _ in 0..10 {
                if stdout.is_finished() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            return Ok(test_result(&collected(stdout, 512)));
        }
        return Ok(None);
    }
    let summary =
        format!("command exited with {status}; timed out: {timed_out}; cancelled: {was_cancelled}");
    if !check.share_output {
        return Ok(Some((summary, !timed_out && !was_cancelled)));
    }
    // Pipes can still be held by detached children; do not join them indefinitely.
    for _ in 0..10 {
        if stdout.is_finished() && stderr.is_finished() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let diagnostics = [collected(stdout, 512), collected(stderr, 512)].join("\n");
    let diagnostics: String = diagnostics
        .chars()
        .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
        .collect();
    Ok(Some((
        format!("{summary}\n{diagnostics}"),
        !timed_out && !was_cancelled,
    )))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};
    use std::fs;

    fn predict(plugins: &Plugins, risks: &[&str]) {
        let output = json!({"results":[{"review":{"risks":risks}}]});
        plugins
            .execution
            .lock()
            .unwrap()
            .review_findings(&output.to_string());
    }

    fn findings(plugins: &Plugins) -> serde_json::Value {
        plugins.execution.lock().unwrap().report()["review_findings"].clone()
    }

    #[test]
    fn test_counts_never_accept_empty_partial_or_malformed_runs() {
        for invalid in [
            "",
            "PASS",
            "{}",
            r#"{"passed":1,"failed":0,"skipped":0,"more":1}"#,
            r#"{"passed":0,"failed":0,"skipped":0}"#,
            r#"{"passed":2,"failed":0,"skipped":1}"#,
        ] {
            assert!(!test_result(invalid).unwrap().1);
        }
        assert!(
            test_result(r#"{"passed":1,"failed":1,"skipped":0}"#)
                .unwrap()
                .1
        );
        assert!(test_result(r#"{"passed":1,"failed":0,"skipped":0}"#).is_none());
    }

    #[test]
    fn findings_score_check_ordinals_and_do_not_repeat_after_repair() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let ws = Workspace {
            root: dunce::canonicalize(dir.path())?,
            yes: true,
            recovering_effects: false,
            interrupted: Default::default(),
            timeout: None,
            io_limit: 24000,
            meter: Default::default(),
            read_versions: Default::default(),
        };
        let plan = json!({"repair_attempts":1, "checks":[
            {"kind":"file_exists","path":"input"},
            {"kind":"file_contains","path":"output","text":"expected"}
        ]});
        let path = ws.root.join("checks.json");
        fs::write(&path, plan.to_string())?;
        fs::write(ws.root.join("input"), "unchanged")?;
        let plugins = crate::load_plugins(None)?;
        let mut check = Verification::load(&path, &ws)?;
        predict(&plugins, &["check:1", "check:2", "check:2", "check:3"]);
        assert!(matches!(
            check.run(&ws, &plugins, &|| false)?,
            CompletionCheck::Failed { retry: true, .. }
        ));
        assert!(!ws.root.join("output").exists());
        assert_eq!(
            findings(&plugins),
            json!({
                "corroborated":1,"not_observed":1,"duplicate":1,"unverified":1
            })
        );
        predict(&plugins, &["check:2"]);
        assert!(check.run(&ws, &plugins, &|| true).is_err());
        fs::write(ws.root.join("output"), "expected")?;
        assert!(matches!(
            check.run(&ws, &plugins, &|| false)?,
            CompletionCheck::Pass
        ));
        assert_eq!(
            findings(&plugins),
            json!({
                "corroborated":1,"not_observed":1,"duplicate":1,"unverified":2
            })
        );
        assert_eq!(check.outcomes, [false, true]);
        Ok(())
    }

    #[test]
    fn pinned_verification_checks_approval_snapshots_and_final_integrity() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let ws = Workspace {
            root: dunce::canonicalize(dir.path())?,
            yes: true,
            recovering_effects: false,
            interrupted: Default::default(),
            timeout: None,
            io_limit: 24000,
            meter: Default::default(),
            read_versions: Default::default(),
        };
        let script = r#"set -eu
test "$0" != "tools/test.sh"
test "$1" != "tools/fixture"
test "$2" = "live"
test "$(cat "$1")" = "ok"
test "$(cat "$2")" = "updated"
printf 'ran' > result
if test -f mutate; then printf 'replaced' > tools/fixture; fi
"#;
        let hash = |s: &str| format!("{:x}", Sha256::digest(s));
        let plan = json!({
            "pinned_files":{"tools/test.sh":hash(script),"tools/fixture":hash("ok")},
            "checks":[{"kind":"command","argv":["sh","tools/test.sh","tools/fixture","live"]}]
        });
        fs::create_dir(ws.root.join("tools"))?;
        let path = ws.root.join("checks.json");
        let source = ws.root.join("tools/test.sh");
        let result = ws.root.join("result");
        fs::write(&path, plan.to_string())?;
        fs::write(&source, script)?;
        fs::write(ws.root.join("tools/fixture"), "ok")?;
        let mut plugins = crate::load_plugins(None)?;
        plugins.allow_all = true;
        let mut check = Verification::load(&path, &ws)?;
        predict(&plugins, &["check:1"]);
        fs::write(ws.root.join("live"), "updated")?;
        plugins.tool_policy = serde_json::from_value(json!({"deny":[{"tool":"shell"}]}))?;
        assert!(matches!(
            check.run(&ws, &plugins, &|| false)?,
            CompletionCheck::Failed { retry: false, .. }
        ));
        assert!(!result.exists());
        assert_eq!(findings(&plugins)["unverified"], 1);
        plugins.tool_policy = Default::default();
        let Check::Command(command) = &check.checks[0] else {
            unreachable!()
        };
        assert!(
            run_command(
                &ws,
                command,
                &check.pinned_files,
                &|| false,
                || anyhow::bail!("superseded")
            )
            .is_err()
        );
        assert!(!result.exists());
        fs::write(&source, "echo replaced > result")?;
        assert!(Verification::load(&path, &ws).is_err());
        assert!(check.run(&ws, &plugins, &|| false).is_err());
        assert!(!result.exists());
        fs::write(&source, script)?;
        assert!(matches!(
            check.run(&ws, &plugins, &|| false)?,
            CompletionCheck::Pass
        ));
        assert_eq!(fs::read_to_string(&result)?, "ran");
        fs::remove_file(&result)?;
        fs::write(ws.root.join("mutate"), "")?;
        predict(&plugins, &["check:1"]);
        assert!(check.run(&ws, &plugins, &|| false).is_err());
        assert_eq!(fs::read_to_string(result)?, "ran");
        assert!(check.outcomes.is_empty());
        assert_eq!(
            findings(&plugins),
            json!({
                "corroborated":0,"not_observed":0,"duplicate":0,"unverified":2
            })
        );
        Ok(())
    }
}
