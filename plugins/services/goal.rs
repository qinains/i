//! Bounded continuation policy, independent of terminal UI and session storage.
use anyhow::{Result, ensure};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{BTreeSet, HashMap};

/// Read committed messages newest first. Pair results with calls within a batch;
/// neither call IDs nor volatile archive pointers are evidence of new work.
#[derive(Default)]
pub struct Work {
    pending: HashMap<String, [u8; 32]>,
    observations: BTreeSet<String>,
}

impl Work {
    pub fn observe(&mut self, message: &Value) -> Result<()> {
        if message["role"] == "tool" {
            let Some(id) = message["tool_call_id"].as_str() else {
                return Ok(());
            };
            let body = preview(message["content"].as_str().unwrap_or_default());
            ensure!(
                !body.starts_with("SKIPPED:")
                    && !body.starts_with("INTERRUPTED:")
                    && !(body.starts_with("ERROR:")
                        && body.to_ascii_lowercase().contains("denied")),
                "interrupted or denied tool; review before resuming"
            );
            let diff = &message[i_context_budget::SAVED_TOOL_DIFF];
            if !successful_output(body)
                || (diff["rows"].as_array().is_some_and(Vec::is_empty)
                    && diff["new_file"] != true
                    && diff["omitted"] != true)
            {
                return Ok(());
            }
            let stable = if body.starts_with("status: ") {
                body.split_once('\n').map_or("", |(_, text)| text)
            } else {
                body
            };
            let mut hash = Sha256::new();
            hash.update(Sha256::digest(stable));
            hash.update(serde_json::to_vec(diff)?);
            self.pending.insert(id.into(), hash.finalize().into());
        } else if message["role"] == "assistant" {
            for call in message["tool_calls"].as_array().into_iter().flatten() {
                let f = &call["function"];
                ensure!(
                    f["name"] != "ask_user",
                    "user decision; explicitly resume to continue"
                );
                ensure!(
                    f["name"] != "report_blocker",
                    "model reported a blocker; review before resuming"
                );
                let Some(id) = call["id"].as_str() else {
                    continue;
                };
                let Some(result) = self.pending.remove(id) else {
                    continue;
                };
                if matches!(
                    f["name"].as_str(),
                    Some("runtime_status" | "background_terminal")
                ) {
                    continue;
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
            self.pending.clear();
        }
        Ok(())
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
pub struct Goal {
    #[serde(default)]
    pub budget: Option<super::goal_budget::Limits>,
    #[serde(default)]
    pub verification: Option<Plan>,
    pub objective: String,
    pub done: bool,
    #[serde(default)]
    pub turns: u8,
    #[serde(default)]
    pub evidence: Vec<String>,
    #[serde(default)]
    pub observations: BTreeSet<String>,
}

#[derive(serde::Serialize, serde::Deserialize)]
pub struct Plan {
    pub file: String,
    pub digest: String,
    pub attempt: String,
}

impl Goal {
    pub fn prompt(&self) -> String {
        let mut prompt = format!(
            "Session goal: {}\nCheck progress first. Continue until verified or blocked. Report evidence and any remaining work.",
            self.objective
        );
        if let Some(plan) = &self.verification {
            prompt.push_str(&format!("\nHost verification attempt: {}", plan.attempt));
        }
        if self.turns > 0 {
            prompt.push_str(&format!(
                "\nBounded goal turn {}/{}. End with exactly one line: GOAL_VERIFIED: evidence for all acceptance criteria, GOAL_BLOCKED: question or obstacle, or GOAL_PROGRESS: new concrete evidence after successful tool work. Never repeat side effects.",
                self.evidence.len() + 1, self.turns
            ));
        }
        prompt
    }

    pub fn advance(&mut self, answer: &str, work: Work) -> Result<Option<String>> {
        let line = answer.trim().lines().last().unwrap_or_default();
        let Some((kind, detail)) = line.split_once(':') else {
            return Ok(None);
        };
        let detail = detail.split_whitespace().collect::<Vec<_>>().join(" ");
        ensure!(
            !detail.is_empty() && detail.len() <= 384,
            "missing or excessive goal evidence"
        );
        if kind == "GOAL_VERIFIED" {
            return Ok(None);
        }
        ensure!(
            kind == "GOAL_PROGRESS" && !work.observations.is_empty(),
            "blocked or no verified progress"
        );
        let key = detail.to_ascii_lowercase();
        ensure!(!self.evidence.contains(&key), "repeated progress");
        ensure!(
            self.evidence.len() + 1 < self.turns as usize,
            "goal turn limit reached"
        );
        ensure!(
            !work.observations.is_subset(&self.observations),
            "repeated tool work"
        );
        self.observations.extend(work.observations);
        ensure!(
            self.observations.len() <= 512,
            "goal evidence limit reached"
        );
        self.evidence.push(key);
        Ok(Some(self.prompt()))
    }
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
fn committed_work_ignores_call_ids_and_timing_but_tracks_changes() -> Result<()> {
    use serde_json::json;
    let observe = |id: &str, name: &str, arg: &str, text: &str, diff: Value| -> Result<Work> {
        let mut work = Work::default();
        work.observe(&json!({"role":"tool","tool_call_id":id,"content":text,"_i_tool_diff":diff}))?;
        work.observe(&json!({"role":"assistant","tool_calls":[{"id":id,"function":{"name":name,"arguments":arg}}]}))?;
        Ok(work)
    };
    let shell = |id: &str, cmd: &str, out: &str| {
        observe(
            id,
            "shell",
            cmd,
            &format!(
                "[Tool output {id}]\nstatus: exit status: 0; timed_out: false; cancelled: false; elapsed: {id}s\nstdout:\n{out}"
            ),
            Value::Null,
        )
    };
    let mut goal = Goal {
        budget: None,
        verification: None,
        objective: "test".into(),
        done: false,
        turns: 5,
        evidence: vec![],
        observations: Default::default(),
    };
    goal.advance("GOAL_PROGRESS: started", shell("1", "pwd", "root")?)?;
    assert!(
        goal.advance("GOAL_PROGRESS: different words", shell("2", "pwd", "root")?)
            .is_err()
    );
    goal.advance("GOAL_PROGRESS: new output", shell("3", "pwd", "sub")?)?;
    goal.advance("GOAL_PROGRESS: new command", shell("4", "ls", "sub")?)?;
    let edit = |rows| observe("5", "edit", "{}", "ok", json!({"rows":rows}));
    assert!(edit(json!([]))?.observations.is_empty());
    assert_ne!(
        edit(json!(["a"]))?.observations,
        edit(json!(["b"]))?.observations
    );
    assert!(observe("6", "ask_user", "{}", "yes", Value::Null).is_err());
    assert!(
        observe(
            "8",
            "report_blocker",
            r#"{"kind":"missing_input"}"#,
            "ok",
            Value::Null
        )
        .is_err()
    );
    assert!(observe("7", "shell", "{}", "ERROR: user denied action", Value::Null).is_err());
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
    let mut goal = Goal {
        budget: None,
        verification: None,
        objective: "inspect".into(),
        done: false,
        turns: 3,
        evidence: vec![],
        observations: Default::default(),
    };
    assert!(
        goal.advance("GOAL_BLOCKED: need input", Work::default())
            .is_err()
    );
    assert!(
        goal.advance("GOAL_PROGRESS: attempted", Work::default())
            .is_err()
    );
    assert!(goal.evidence.is_empty());
}
