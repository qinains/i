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
    pub fn observations(&self) -> &BTreeSet<String> {
        &self.observations
    }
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
            let diff = &message["_i_tool_diff"];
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

pub fn prompt(objective: &str, turn: usize, turns: u8) -> String {
    let mut prompt = format!(
        "Session goal: {objective}\nCheck progress first. Continue until verified or blocked. Report evidence and any remaining work."
    );
    if turns > 0 {
        prompt.push_str(&format!(
            "\nBounded goal turn {turn}/{turns}. End with exactly one line: GOAL_VERIFIED: evidence for all acceptance criteria, GOAL_BLOCKED: question or obstacle, or GOAL_PROGRESS: new concrete evidence after successful tool work. Never repeat side effects."
        ));
    }
    prompt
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
    pub fn assess(&mut self, answer: &str, work: Work) -> Outcome {
        // Never let a trailing progress claim override a blocker earlier in the response.
        let markers = ["GOAL_VERIFIED:", "GOAL_BLOCKED:", "GOAL_PROGRESS:"];
        if markers
            .iter()
            .map(|m| answer.matches(m).count())
            .sum::<usize>()
            > 1
        {
            return Outcome::new("blocked", "multiple goal markers; review before resuming");
        }
        let line = answer.trim().lines().last().unwrap_or_default();
        let Some((kind, detail)) = line.split_once(':') else {
            return Outcome::new("stopped", "no progress marker");
        };
        let detail = detail.split_whitespace().collect::<Vec<_>>().join(" ");
        if detail.is_empty() || detail.len() > 384 {
            return Outcome::new("stopped", "missing or excessive goal evidence");
        }
        match kind {
            "GOAL_VERIFIED" => return Outcome::new("review", &detail),
            "GOAL_BLOCKED" => return Outcome::new("blocked", &detail),
            "GOAL_PROGRESS" if !work.observations.is_empty() => (),
            _ => return Outcome::new("stopped", "blocked or no verified progress"),
        }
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
        Outcome::new("progress", &detail)
    }

    /// Check only a committed suffix. A different user input is a hard boundary.
    pub fn review(&mut self, expected: &str, history: &[Value]) -> Outcome {
        let Some((answer, rows)) = history
            .split_last()
            .filter(|(m, _)| m["role"] == "assistant" && m["tool_calls"].is_null())
        else {
            return Outcome::new("stopped", "no final response");
        };
        let mut work = Work::default();
        for row in rows.iter().rev().take(512) {
            if user_boundary(row) {
                if row["content"] != expected {
                    return Outcome::new("stopped", "goal changed or interrupted");
                }
                return self.assess(answer["content"].as_str().unwrap_or_default(), work);
            }
            if let Err(error) = work.observe(row) {
                return Outcome::new("blocked", &error.to_string());
            }
        }
        Outcome::new("stopped", "goal checkpoint unavailable")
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
fn ambiguous_markers_neither_continue_nor_consume_evidence() {
    let mut progress = Progress::default();
    let work = || Work {
        observations: BTreeSet::from(["new result".into()]),
        ..Default::default()
    };
    for answer in [
        "GOAL_BLOCKED: need approval\nGOAL_PROGRESS: inspected",
        "GOAL_VERIFIED: done\r\nGOAL_PROGRESS: inspected",
        "GOAL_PROGRESS: inspected\nGOAL_PROGRESS: inspected again",
        "GOAL_PROGRESS: inspected; GOAL_BLOCKED: need approval",
        "GOAL_BLOCKED: need approval\nGOAL_VERIFIED: done",
    ] {
        assert_eq!(
            progress.assess(answer, work()).status,
            "blocked",
            "{answer}"
        );
        assert!(progress.evidence.is_empty() && progress.observations.is_empty());
    }
    let valid = "Reviewed the file.\nGOAL_PROGRESS: inspected\n";
    assert_eq!(progress.assess(valid, work()).status, "progress");
}
