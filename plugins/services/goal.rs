//! Bounded continuation policy, independent of terminal UI and session storage.
use anyhow::{Result, ensure};

#[derive(serde::Serialize, serde::Deserialize)]
pub struct Goal {
    #[serde(default)]
    pub verification: Option<Plan>,
    pub objective: String,
    pub done: bool,
    #[serde(default)]
    pub turns: u8,
    #[serde(default)]
    pub evidence: Vec<String>,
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

    pub fn advance(&mut self, answer: &str, worked: bool) -> Result<Option<String>> {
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
            kind == "GOAL_PROGRESS" && worked,
            "blocked or no verified progress"
        );
        let key = detail.to_ascii_lowercase();
        ensure!(!self.evidence.contains(&key), "repeated progress");
        ensure!(
            self.evidence.len() + 1 < self.turns as usize,
            "goal turn limit reached"
        );
        self.evidence.push(key);
        Ok(Some(self.prompt()))
    }
}

pub fn successful_output(output: &str) -> bool {
    let output = output.trim_start();
    let body = if output.starts_with("[Tool output ") {
        output
            .split_once('\n')
            .map_or("", |(_, body)| body.trim_start())
    } else {
        output
    };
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
    let mut goal = Goal {
        verification: None,
        objective: "inspect".into(),
        done: false,
        turns: 3,
        evidence: vec![],
    };
    assert!(goal.advance("GOAL_BLOCKED: need input", true).is_err());
    assert!(goal.advance("GOAL_PROGRESS: attempted", false).is_err());
    assert!(goal.evidence.is_empty());
}
