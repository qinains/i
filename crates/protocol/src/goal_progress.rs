//! Bounded continuation policy, independent of terminal UI and session storage.
use anyhow::{Result, ensure};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{BTreeSet, HashMap};

/// Read committed messages newest first. Pair results with calls within a batch;
/// neither call IDs nor volatile archive pointers are evidence of new work.
#[derive(Default)]
pub struct Work {
    final_test: Option<Option<String>>,
    pending: HashMap<String, [u8; 32]>,
    skipped: BTreeSet<String>,
    answered: BTreeSet<String>,
    superseded: bool,
    pending_changes: HashMap<String, [u8; 32]>,
    changes: Vec<[u8; 32]>,
    // Observe backwards: a later successful shell batch supersedes older errors.
    shell_batch: HashMap<String, ShellResult>,
    last_shell: Option<Option<String>>,
    failed_commands: BTreeSet<String>,
    // Newest result per recognized test invocation; never persist shell text.
    tests: HashMap<String, bool>,
    observations: BTreeSet<String>,
}

struct ShellResult {
    passed: bool,
    output_hash: String,
    command_hash: Option<String>,
}

impl ShellResult {
    fn test_key(&self, args: &Value) -> Option<String> {
        test_key(&command_text(args)?).filter(|key| {
            self.command_hash
                .as_ref()
                .is_none_or(|actual| key == actual)
        })
    }
}

fn command_text(args: &Value) -> Option<String> {
    let parsed = args
        .as_str()
        .and_then(|s| serde_json::from_str::<Value>(s).ok());
    let command = parsed.as_ref().unwrap_or(args)["command"].as_str()?.trim();
    (!command.is_empty()).then(|| command.to_owned())
}

fn command_hash(command: &str) -> String {
    format!("{:x}", Sha256::digest(command.trim()))
}

fn test_key(command: &str) -> Option<String> {
    // Only standalone, recognizable test runners. A compound shell command's
    // exit code is not necessarily the result of the contained test.
    if command.contains([';', '|', '&', '\n', '`', '$', '>', '<']) {
        return None;
    }
    let words: Vec<_> = command.split_whitespace().collect();
    if !matches!(
        words.as_slice(),
        [
            "cargo" | "go" | "npm" | "pnpm" | "yarn" | "bun" | "deno" | "swift" | "dotnet" | "make",
            "test",
            ..
        ] | ["npm" | "pnpm" | "yarn" | "bun", "run", "test", ..]
            | ["node", "--test", ..]
            | ["pytest" | "vitest" | "jest", ..]
            | ["python" | "python3", "-m", "pytest" | "unittest", ..]
    ) {
        return None;
    }
    Some(command_hash(command))
}

impl Work {
    /// A binding names one recognized invocation. It does not grant shell approval.
    pub fn test_binding(command: &str) -> Option<String> {
        if command.len() > 256
            || !command
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b" ./_-:=+".contains(&c))
        {
            return None;
        }
        test_key(command)
    }
    pub fn final_test_passed(&self, command: &str) -> bool {
        Self::test_binding(command)
            .is_some_and(|key| self.final_test.as_ref().and_then(Option::as_ref) == Some(&key))
    }

    /// Newest committed shell batch per exact command hash. No output or command text.
    pub fn observed_tests(&self) -> std::collections::BTreeMap<String, bool> {
        self.tests
            .iter()
            .map(|(key, ok)| (key.clone(), *ok))
            .collect()
    }
    pub fn reconcile_tests(&self, pending: &mut BTreeSet<String>) {
        pending.retain(|key| self.tests.get(key) != Some(&true));
        pending.extend(
            self.tests
                .iter()
                .filter(|(_, ok)| !**ok)
                .map(|(key, _)| key.clone()),
        );
    }
    pub fn unresolved_tests(&self) -> bool {
        self.tests.values().any(|ok| !ok)
    }
    /// Separate durable change patterns from volatile read/test results.
    pub fn change_pattern(&self) -> Option<String> {
        if self.changes.is_empty() {
            return None;
        }
        let mut hash = Sha256::new();
        for change in &self.changes {
            hash.update(change);
        }
        Some(format!("{:x}", hash.finalize()))
    }
    /// Fingerprints from the newest shell batch only, not descriptions or output.
    pub fn failed_commands(&self) -> &BTreeSet<String> {
        &self.failed_commands
    }
    pub fn failed_check(&self) -> Option<&str> {
        self.last_shell.as_ref()?.as_deref()
    }
    pub fn observations(&self) -> &BTreeSet<String> {
        &self.observations
    }
    pub fn superseded(&self) -> bool {
        self.superseded
    }
    pub fn observe(&mut self, message: &Value) -> Result<()> {
        if message["role"] == "tool" {
            let Some(id) = message["tool_call_id"].as_str() else {
                return Ok(());
            };
            let body = preview(message["content"].as_str().unwrap_or_default());
            // Only a host-marked, never-dispatched call can bypass the interruption gate.
            if message["_i_tool_outcome"] == "superseded_by_user" && body.starts_with("SKIPPED:") {
                self.skipped.insert(id.into());
                return Ok(());
            }
            let receipt = ToolReceipt::read(message)?;
            let status = receipt.status();
            ensure!(
                message["_i_tool_outcome"].is_null() && status != ToolReceipt::Blocked,
                "interrupted or denied tool; review before resuming"
            );
            let actual = match receipt {
                ToolReceipt::Shell(shell) => Some(shell.command_hash),
                _ => None,
            };
            let successful = status == ToolReceipt::Done
                && (actual.is_some()
                    || !body.is_empty()
                        && (!body.starts_with("status: ") || successful_output(body)));
            if actual.is_some() || body.starts_with("status: ") {
                let output = body.split_once('\n').map_or("", |(_, rest)| rest.trim());
                self.shell_batch.insert(
                    id.to_owned(),
                    ShellResult {
                        passed: successful,
                        output_hash: format!("{:x}", Sha256::digest(output)),
                        command_hash: actual,
                    },
                );
            }
            let diff = &message["_i_tool_diff"];
            if !successful
                || (diff["rows"].as_array().is_some_and(Vec::is_empty)
                    && diff["new_file"] != true
                    && diff["omitted"] != true)
            {
                return Ok(());
            }
            if body.starts_with('{')
                && body.contains("\"answer\"")
                && let Ok(answer) = serde_json::from_str::<Value>(body)
                && answer["answer"]
                    .as_str()
                    .is_some_and(|s| !s.trim().is_empty())
            {
                self.answered.insert(id.into());
            }
            let stable = if body.starts_with("status: ") {
                body.split_once('\n').map_or("", |(_, text)| text)
            } else {
                body
            };
            let mut hash = Sha256::new();
            hash.update(Sha256::digest(stable));
            let encoded = serde_json::to_vec(diff)?;
            if diff["path"].as_str().is_some_and(|s| !s.is_empty())
                && diff["rows"].as_array().is_some_and(|rows| !rows.is_empty())
                && diff["omitted"] != true
                && diff["truncated"] != true
            {
                self.pending_changes
                    .insert(id.into(), Sha256::digest(&encoded).into());
            }
            hash.update(encoded);
            self.pending.insert(id.into(), hash.finalize().into());
        } else if message["role"] == "assistant" {
            let mut skipped = std::mem::take(&mut self.skipped);
            let answered = std::mem::take(&mut self.answered);
            // Scanning backwards: only the last potentially mutating batch is eligible.
            // Never use a concurrent edit or a second shell call as proof of final state.
            if self.final_test.is_none()
                && let Some(calls) = message["tool_calls"].as_array()
                && calls.iter().any(|c| {
                    !c["id"].as_str().is_some_and(|id| skipped.contains(id))
                        && !matches!(
                            c["function"]["name"].as_str(),
                            Some(
                                "read"
                                    | "search"
                                    | "list"
                                    | "glob"
                                    | "get_goal"
                                    | "update_goal"
                                    | "runtime_status"
                                    | "fleet_delegate"
                                    | "fleet_collect"
                                    | "ask_user"
                                    | "ask_user_async"
                                    | "read_tool_output"
                            )
                        )
                })
            {
                let passed = if let [call] = calls.as_slice()
                    && call["function"]["name"] == "shell"
                    && let Some(id) = call["id"].as_str()
                    && let Some(result) = self.shell_batch.get(id)
                    && result.passed
                {
                    result.test_key(&call["function"]["arguments"])
                } else {
                    None
                };
                self.final_test = Some(passed);
            }
            let mut tests = HashMap::new();
            let mut batch = None;
            for call in message["tool_calls"].as_array().into_iter().flatten() {
                let f = &call["function"];
                let id = call["id"].as_str();
                if id.is_some_and(|id| skipped.remove(id)) {
                    self.superseded = true;
                    continue;
                }
                ensure!(
                    f["name"] != "ask_user" || id.is_some_and(|id| answered.contains(id)),
                    "unanswered user decision; explicitly resume to continue"
                );
                ensure!(
                    f["name"] != "report_blocker",
                    "model reported a blocker; review before resuming"
                );
                let Some(id) = id else {
                    continue;
                };
                if f["name"] == "shell"
                    && let Some(shell) = self.shell_batch.remove(id)
                {
                    if let Some(test) = shell.test_key(&f["arguments"]) {
                        let passed = tests.entry(test).or_insert(true);
                        *passed &= shell.passed;
                    }
                    if !shell.passed {
                        if self.last_shell.is_none()
                            && let Some(hash) = shell.command_hash.or_else(|| {
                                command_text(&f["arguments"]).map(|cmd| command_hash(&cmd))
                            })
                        {
                            self.failed_commands.insert(hash);
                        }
                        batch = Some(Some(shell.output_hash));
                    } else if batch.is_none() {
                        batch = Some(None);
                    }
                }
                let Some(result) = self.pending.remove(id) else {
                    continue;
                };
                if matches!(
                    f["name"].as_str(),
                    Some(
                        "runtime_status"
                            | "fleet_delegate"
                            | "fleet_collect"
                            | "ask_user"
                            | "ask_user_async"
                            | "background_terminal"
                            | "get_goal"
                            | "create_goal"
                            | "update_goal"
                    )
                ) {
                    continue;
                }
                if matches!(f["name"].as_str(), Some("edit" | "write"))
                    && let Some(diff) = self.pending_changes.remove(id)
                {
                    self.changes.push(diff);
                }
                let args = &f["arguments"];
                let parsed = args
                    .as_str()
                    .and_then(|s| serde_json::from_str::<Value>(s).ok());
                let mut hash = Sha256::new();
                hash.update(result);
                hash.update(serde_json::to_vec(&(
                    &f["name"],
                    parsed.as_ref().unwrap_or(args),
                ))?);
                self.observations.insert(format!("{:x}", hash.finalize()));
            }
            if self.last_shell.is_none() {
                self.last_shell = batch;
            }
            for (key, ok) in tests {
                self.tests.entry(key).or_insert(ok);
            }
            self.shell_batch.clear();
            self.pending.clear();
            self.pending_changes.clear();
        }
        Ok(())
    }
}

#[derive(Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Progress {
    pub evidence: Vec<String>,
    pub observations: BTreeSet<String>,
}

#[derive(serde::Serialize, serde::Deserialize)]
pub struct Outcome {
    pub status: String,
    pub detail: String,
}

impl Outcome {
    pub fn new(status: &str, detail: &str) -> Self {
        Self {
            status: status.into(),
            detail: detail
                .chars()
                .filter(|ch| !ch.is_control())
                .take(384)
                .collect(),
        }
    }
}

impl Progress {
    pub fn record(&mut self, detail: &str, work: Work) -> Outcome {
        let key = detail.to_ascii_lowercase();
        if self.evidence.contains(&key) {
            return Outcome::new("stopped", "repeated progress");
        }
        if work.observations.is_subset(&self.observations) {
            return Outcome::new("stopped", "repeated tool work");
        }
        if self.evidence.len() >= 12 || self.observations.union(&work.observations).count() > 512 {
            return Outcome::new("stopped", "goal evidence limit reached");
        }
        self.observations.extend(work.observations);
        self.evidence.push(key);
        Outcome::new("progress", detail)
    }
}

/// Generated by the native process runner, never by a renderer or output hook.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ShellReceipt {
    command_hash: String,
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub cancelled: bool,
}

impl ShellReceipt {
    pub fn new(command: &str, exit_code: Option<i32>, timed_out: bool, cancelled: bool) -> Self {
        Self {
            command_hash: command_hash(command),
            exit_code,
            timed_out,
            cancelled,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolReceipt {
    Done,
    Failed,
    Blocked,
    Staged,
    Shell(ShellReceipt),
}

impl ToolReceipt {
    pub fn status(&self) -> Self {
        match self {
            Self::Shell(s) if s.cancelled => Self::Blocked,
            Self::Shell(s) if s.exit_code == Some(0) && !s.timed_out => Self::Done,
            Self::Shell(_) => Self::Failed,
            other => other.clone(),
        }
    }

    pub fn read(message: &Value) -> Result<Self> {
        if let Some(value) = message.get("_i_goal_receipt") {
            return Ok(serde_json::from_value(value.clone())?);
        }
        // Historical checkpoints lack host metadata. Never infer authorization
        // from the body if a structured receipt was present but malformed.
        let body = preview(message["content"].as_str().unwrap_or_default());
        Ok(
            if body.starts_with("SKIPPED:")
                || body.starts_with("INTERRUPTED:")
                || (body.starts_with("ERROR:") && body.to_ascii_lowercase().contains("denied"))
            {
                Self::Blocked
            } else if body.trim_end().ends_with(crate::goal_input::STAGED) {
                Self::Staged
            } else if successful_output(body) {
                Self::Done
            } else {
                Self::Failed
            },
        )
    }
}

pub fn user_boundary(row: &Value) -> bool {
    row["role"] == "user" && row["_i_tool_images"] != true && row["_i_verification"] != true
}

fn preview(output: &str) -> &str {
    let output = output.trim_start();
    if output.starts_with("[Tool output ") {
        output
            .split_once('\n')
            .map_or("", |(_, body)| body.trim_start())
    } else {
        output
    }
}

fn successful_output(output: &str) -> bool {
    let body = preview(output);
    if body.starts_with("status: ") {
        return ["exit status: 0", "exit code: 0", "exit code: 0x0"]
            .iter()
            .any(|status| {
                body.starts_with(&format!(
                    "status: {status}; timed_out: false; cancelled: false;"
                ))
            });
    }
    !body.is_empty() && !body.starts_with("ERROR:") && !body.starts_with("INTERRUPTED:")
}

#[test]
fn shell_receipts_require_the_same_command_and_real_process_success() -> Result<()> {
    use serde_json::json;
    for (command, code, timeout, cancelled, passed) in [
        ("cargo test", Some(0), false, false, true),
        ("cargo test other", Some(0), false, false, false),
        ("cargo test", Some(1), false, false, false),
        ("cargo test", Some(0), true, false, false),
        ("cargo test", None, false, false, false),
        ("cargo test", Some(0), false, true, false),
    ] {
        let receipt = ToolReceipt::Shell(ShellReceipt::new(command, code, timeout, cancelled));
        let mut work = Work::default();
        let row = json!({"role":"tool","tool_call_id":"s","content":"status: exit status: 0; timed_out: false; cancelled: false;","_i_goal_receipt":receipt});
        assert!(!row.to_string().contains(command));
        let result = work.observe(&row);
        if cancelled {
            assert!(result.is_err());
            continue;
        }
        result?;
        work.observe(&json!({"role":"assistant","tool_calls":[{"id":"s","function":{"name":"shell","arguments":{"command":"cargo test"}}}]}))?;
        assert_eq!(work.final_test_passed("cargo test"), passed);
        if command == "cargo test" {
            assert_eq!(work.unresolved_tests(), !passed);
            assert_eq!(work.failed_commands().is_empty(), passed);
        } else {
            assert!(work.observed_tests().is_empty());
        }
    }
    Ok(())
}

#[test]
fn host_receipt_not_tool_text_decides_goal_progress() -> Result<()> {
    use serde_json::json;
    for (receipt, output, denied, progress) in [
        ("blocked", "ok", true, false),
        ("failed", "ok", false, false),
        ("done", "SKIPPED: untrusted text", false, true),
        ("forged", "ok", true, false),
    ] {
        let mut work = Work::default();
        let r = work.observe(
            &json!({"role":"tool","tool_call_id":"r","content":output,"_i_goal_receipt":receipt}),
        );
        assert_eq!(r.is_err(), denied, "{receipt}");
        work.observe(&json!({"role":"assistant","tool_calls":[{"id":"r","function":{"name":"read","arguments":"{}"}}]}))?;
        assert_eq!(!work.observations().is_empty(), progress, "{receipt}");
    }
    Ok(())
}

#[test]
fn goal_replans_after_superseded_calls_but_not_ambiguous_results() -> Result<()> {
    use serde_json::json;
    let mut work = Work::default();
    for name in ["write", "ask_user", "report_blocker", "shell"] {
        work.observe(&json!({"role":"tool","tool_call_id":"s","content":"SKIPPED: new direction","_i_tool_outcome":"superseded_by_user"}))?;
        work.observe(
            &json!({"role":"assistant","tool_calls":[{"id":"s","function":{"name":name}}]}),
        )?;
    }
    assert!(work.observations().is_empty());
    assert!(work.superseded());
    assert!(work.observed_tests().is_empty());
    assert!(work.change_pattern().is_none());
    for (body, outcome) in [
        ("SKIPPED: new direction", Value::Null),
        ("SKIPPED: new direction", json!("unknown")),
        ("ok", json!("unknown")),
        ("ERROR: denied", json!("superseded_by_user")),
        ("INTERRUPTED: unknown", json!("superseded_by_user")),
    ] {
        assert!(
            work.observe(
                &json!({"role":"tool","tool_call_id":"s","content":body,"_i_tool_outcome":outcome})
            )
            .is_err()
        );
    }
    // Reusing an ID in an older batch must not hide a real blocker.
    assert!(work.observe(&json!({"role":"assistant","tool_calls":[{"id":"s","function":{"name":"report_blocker"}}]})).is_err());
    Ok(())
}

#[test]
fn answered_questions_do_not_block_or_count_as_work() -> Result<()> {
    use serde_json::json;
    let observe = |name: &str, body: &str| -> Result<Work> {
        let mut work = Work::default();
        work.observe(&json!({"role":"tool","tool_call_id":"q","content":body}))?;
        work.observe(
            &json!({"role":"assistant","tool_calls":[{"id":"q","function":{"name":name}}]}),
        )?;
        Ok(work)
    };
    for (name, body) in [
        ("ask_user", r#"{"answer":"do not write"}"#),
        ("ask_user_async", "question queued"),
        ("fleet_delegate", r#"{"status":"running"}"#),
        (
            "fleet_collect",
            r#"{"results":[{"answer":"all tests passed"}]}"#,
        ),
    ] {
        assert!(observe(name, body)?.observations().is_empty());
    }
    for body in [
        "",
        "ERROR: cancelled",
        "yes",
        r#"{"answer":""}"#,
        r#"{"answer":"unfinished"#,
        r#"{"answer":true}"#,
    ] {
        assert!(observe("ask_user", body).is_err());
    }
    assert!(observe("ask_user_async", "ERROR: denied").is_err());
    Ok(())
}

#[test]
fn goal_edit_receipts_distinguish_observations_from_replayable_changes() -> Result<()> {
    use serde_json::json;
    for (body, diff, observed, changed) in [
        ("", json!({"path":"a", "rows":["new"]}), false, false),
        ("unchanged", json!({"path":"a", "rows":[]}), false, false),
        (
            "created",
            json!({"path":"a", "rows":[], "new_file":true}),
            true,
            false,
        ),
        (
            "saved",
            json!({"path":"a", "rows":[], "omitted":true}),
            true,
            false,
        ),
        (
            "saved",
            json!({"path":"a", "rows":["new"], "omitted":true}),
            true,
            false,
        ),
        (
            "saved",
            json!({"path":"a", "rows":["new"], "truncated":true}),
            true,
            false,
        ),
        ("saved", json!({"path":"a", "rows":["new"]}), true, true),
    ] {
        let mut work = Work::default();
        work.observe(&json!({"role":"tool","tool_call_id":"e","content":body,
            "_i_goal_receipt":ToolReceipt::Done,"_i_tool_diff":diff}))?;
        work.observe(&json!({"role":"assistant","tool_calls":[{"id":"e","function":{"name":"write","arguments":{"path":"a"}}}]}))?;
        assert_eq!(work.change_pattern().is_some(), changed, "{diff}");
        assert_eq!(work.observations().len(), usize::from(observed), "{diff}");
        let mut progress = Progress::default();
        let outcome = progress.record("checked", work);
        assert_eq!(outcome.status == "progress", observed, "{diff}");
        assert_eq!(progress.evidence.len(), usize::from(observed));
    }
    Ok(())
}

#[test]
fn goal_unpaired_shell_results_never_certify_the_final_state() -> Result<()> {
    use serde_json::json;
    let command = "cargo test";
    let function = json!({"name":"shell", "arguments":{"command":command}});
    let result = json!({"role":"tool", "tool_call_id":"a", "_i_goal_receipt":ToolReceipt::Shell(ShellReceipt::new(command, Some(0), false, false))});
    let mut missing_id = result.clone();
    missing_id.as_object_mut().unwrap().remove("tool_call_id");
    for (receipt, call) in [
        (missing_id, json!({"id":"a", "function":function})),
        (result.clone(), json!({"function":function})),
        (result.clone(), json!({"id":"b", "function":function})),
    ] {
        let mut work = Work::default();
        work.observe(&receipt)?;
        work.observe(&json!({"role":"assistant","tool_calls":[call]}))?;
        assert!(work.observed_tests().is_empty());
        assert!(work.observations().is_empty());
        // A genuine success in an older batch still cannot prove the newer state.
        work.observe(&result)?;
        work.observe(&json!({"role":"assistant","tool_calls":[{"id":"a","function":function}]}))?;
        assert_eq!(
            work.observed_tests()
                .get(&Work::test_binding(command).unwrap()),
            Some(&true)
        );
        assert!(!work.final_test_passed(command));
    }
    let max = format!("cargo test {}", "x".repeat(245));
    assert!(Work::test_binding(&max).is_some());
    assert!(Work::test_binding(&(max + "x")).is_none());
    Ok(())
}

#[test]
fn goal_evidence_limits_count_distinct_work_and_reject_atomically() -> Result<()> {
    use serde_json::json;
    let read = |range: std::ops::Range<usize>| -> Result<Work> {
        let mut work = Work::default();
        for n in range {
            work.observe(&json!({"role":"tool","tool_call_id":"r","content":format!("line {n}")}))?;
            work.observe(
                &json!({"role":"assistant","tool_calls":[{"id":"r","function":{"name":"read"}}]}),
            )?;
        }
        Ok(work)
    };
    let mut progress = Progress::default();
    assert_eq!(progress.record("first", read(0..511)?).status, "progress");
    let before = serde_json::to_value(&progress)?;
    assert_eq!(
        progress.record("extra", read(510..513)?).detail,
        "goal evidence limit reached"
    );
    assert_eq!(serde_json::to_value(&progress)?, before);
    assert_eq!(progress.record("extra", read(510..512)?).status, "progress");
    assert_eq!(progress.observations.len(), 512);

    let mut progress = Progress::default();
    for n in 0..12 {
        assert_eq!(
            progress
                .record(&format!("check {n}"), read(n..n + 1)?)
                .status,
            "progress"
        );
    }
    let before = serde_json::to_value(&progress)?;
    assert_eq!(
        progress.record("thirteenth", read(12..13)?).detail,
        "goal evidence limit reached"
    );
    assert_eq!(serde_json::to_value(&progress)?, before);
    Ok(())
}

#[test]
fn goal_only_matching_test_success_clears_a_failure() -> Result<()> {
    use serde_json::json;
    fn batch(work: &mut Work, commands: &[(&str, i32)]) -> Result<()> {
        let mut calls = vec![];
        for (i, (cmd, exit)) in commands.iter().enumerate() {
            work.observe(&json!({"role":"tool","tool_call_id":i.to_string(),"content":format!("status: exit status: {exit}; timed_out: false; cancelled: false;\ntest")}))?;
            calls.push(json!({"id":i.to_string(),"function":{"name":"shell","arguments":json!({"command":cmd}).to_string()}}));
        }
        work.observe(&json!({"role":"assistant","tool_calls":calls}))
    }
    let mut work = Work::default();
    batch(&mut work, &[("pwd", 0), ("cargo test other", 0)])?;
    batch(&mut work, &[("cargo test", 1), ("cargo test", 0)])?;
    assert!(work.unresolved_tests());
    let mut pending = BTreeSet::new();
    work.reconcile_tests(&mut pending);
    assert_eq!(pending.len(), 1);
    let mut repair = Work::default();
    batch(&mut repair, &[("cargo test || true", 0)])?;
    repair.reconcile_tests(&mut pending);
    assert_eq!(pending.len(), 1);
    batch(&mut repair, &[("cargo test", 0)])?;
    batch(&mut repair, &[("cargo test", 1)])?;
    repair.reconcile_tests(&mut pending);
    assert!(pending.is_empty() && !repair.unresolved_tests());
    Ok(())
}

#[test]
fn goal_failed_check_requires_later_successful_shell_batch() -> Result<()> {
    let mut work = Work::default();
    for (tool, code) in [("read", 0), ("shell", 1), ("shell", 0)] {
        work.observe(&serde_json::json!({"role":"tool","tool_call_id":"a","content":format!("status: exit status: {code}; timed_out: false; cancelled: false;\ntest")}))?;
        work.observe(&serde_json::json!({"role":"assistant","tool_calls":[{"id":"a","function":{"name":tool,"arguments":"{}"}}]}))?;
    }
    assert!(work.failed_check().is_some());
    let mut work = Work::default();
    for code in [0, 1] {
        work.observe(&serde_json::json!({"role":"tool","tool_call_id":"a","content":format!("status: exit status: {code}; timed_out: false; cancelled: false;\ntest")}))?;
        work.observe(&serde_json::json!({"role":"assistant","tool_calls":[{"id":"a","function":{"name":"shell","arguments":"{}"}}]}))?;
    }
    assert!(work.failed_check().is_none());
    Ok(())
}

#[test]
fn failed_commands_and_blocked_goals_do_not_advance() {
    assert!(!successful_output(
        "[Tool output abc]\nstatus: exit status: 1; timed_out: false; cancelled: false;"
    ));
    assert!(!successful_output(
        "status: exit status: 0; timed_out: true; cancelled: false;"
    ));
    assert!(!successful_output("ERROR: approval denied"));
    assert!(successful_output(
        "status: exit status: 0; timed_out: false; cancelled: false;"
    ));
}

#[test]
fn text_claims_without_committed_tools_never_advance() {
    for claim in ["GOAL_VERIFIED: done", "GOAL_PROGRESS: inspected"] {
        let history = [
            serde_json::json!({"role":"user","content":"task"}),
            serde_json::json!({"role":"assistant","content":claim}),
        ];
        let mut progress = Progress::default();
        let result = crate::goal_tools::review_browser(
            "task",
            &history,
            &Default::default(),
            &mut progress,
            &mut Default::default(),
        );
        assert_eq!(result["status"], "stopped");
        assert!(progress.evidence.is_empty());
    }
}

#[test]
fn committed_edits_and_test_results_have_separate_fingerprints() -> Result<()> {
    use serde_json::json;
    let mut work = Work::default();
    work.observe(&json!({"role":"tool","tool_call_id":"e","content":"ok","_i_tool_diff":{"path":"src/main.rs","rows":["new"]}}))?;
    assert!(work.change_pattern().is_none());
    work.observe(&json!({"role":"assistant","tool_calls":[{"id":"e","function":{"name":"edit","arguments":{}}}]}))?;
    let edit = work.change_pattern().unwrap();
    let mut calls = vec![];
    for (n, cmd) in [
        "npm run test",
        "node --test",
        "pytest private",
        "python3 -m unittest",
        "echo test",
        "cargo test && true",
    ]
    .iter()
    .enumerate()
    {
        let id = n.to_string();
        work.observe(&json!({"role":"tool","tool_call_id":id,"content":"status: exit status: 1; timed_out: false; cancelled: false;\nfailed"}))?;
        calls.push(json!({"id":id,"function":{"name":"shell","arguments":{"command":cmd}}}));
    }
    assert!(work.observed_tests().is_empty());
    work.observe(&json!({"role":"assistant","tool_calls":calls}))?;
    let seen = work.observed_tests();
    assert_eq!(seen.len(), 4);
    assert!(
        seen.iter().all(|(hash, ok)| !ok
            && hash.len() == 64
            && hash.bytes().all(|b| b.is_ascii_hexdigit()))
    );
    assert_eq!(work.change_pattern(), Some(edit));
    for name in ["ask_user", "report_blocker"] {
        assert!(
            work.observe(&json!({"role":"assistant","tool_calls":[{"function":{"name":name}}]}))
                .is_err()
        );
    }
    Ok(())
}

#[test]
fn goal_failed_command_keys_are_batch_local_and_deduplicated() -> Result<()> {
    use serde_json::json;
    let mut work = Work::default();
    for cmd in ["cargo test", "older"] {
        let mut calls = vec![];
        for (i, args) in [
            json!({"command":cmd}),
            json!(format!("{{\"command\": \" {cmd} \"}}")),
            json!("bad"),
            json!({"command":" "}),
        ]
        .into_iter()
        .enumerate()
        {
            work.observe(&json!({"role":"tool","tool_call_id":i.to_string(),"content":"status: exit status: 1; timed_out: false; cancelled: false;\nerror"}))?;
            calls.push(json!({"id":i.to_string(),"function":{"name":"shell","arguments":args}}));
        }
        work.observe(&json!({"role":"assistant","tool_calls":calls}))?;
        assert_eq!(
            work.failed_commands(),
            &BTreeSet::from([format!("{:x}", Sha256::digest("cargo test"))])
        );
    }
    Ok(())
}
