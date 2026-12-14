//! Persisted native Goal state. Continuation evidence is shared with the browser.
use anyhow::{Result, ensure};
pub use i_protocol::goal_progress::{Outcome, Progress, Work, user_boundary};
#[cfg(test)]
use serde_json::Value;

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
    #[serde(flatten)]
    pub progress: Progress,
    #[serde(default)]
    pub latest: Option<Outcome>,
    #[serde(default)]
    pub constraints: Vec<String>,
}

#[derive(serde::Serialize, serde::Deserialize)]
pub struct Plan {
    pub file: String,
    pub digest: String,
    pub attempt: String,
}

impl Goal {
    pub fn turn(&self) -> usize {
        (self.progress.evidence.len() + 1).min(usize::from(self.turns.max(1)))
    }

    pub fn prompt(&self) -> String {
        let mut prompt =
            i_protocol::goal_progress::prompt(&self.objective, self.turn(), self.turns);
        if let Some(plan) = &self.verification {
            prompt.push_str(&format!("\nHost verification attempt: {}", plan.attempt));
        }
        if !self.constraints.is_empty() {
            prompt.push_str("\nAdditional user instructions (in order):\n");
            prompt.push_str(&self.constraints.join("\n"));
        }
        prompt
    }

    pub fn advance(&mut self, answer: &str, work: Work) -> Result<Option<String>> {
        let last = self.turn() == self.turns as usize;
        let result = self.latest.insert(self.progress.assess(answer, work));
        if result.status == "review" || self.turns == 0 {
            return Ok(None);
        }
        if last && result.status != "blocked" {
            result.status = "stopped".into();
            result.detail = format!("goal turn limit reached: {}", result.detail);
        }
        ensure!(result.status == "progress", "{}", result.detail);
        Ok(Some(self.prompt()))
    }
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
        progress: Progress::default(),
        constraints: vec![],
        latest: None,
    };
    goal.advance("GOAL_PROGRESS: started", shell("1", "pwd", "root")?)?;
    assert!(
        goal.advance("GOAL_PROGRESS: different words", shell("2", "pwd", "root")?)
            .is_err()
    );
    goal.advance("GOAL_PROGRESS: new output", shell("3", "pwd", "sub")?)?;
    goal.advance("GOAL_PROGRESS: new command", shell("4", "ls", "sub")?)?;
    let edit = |rows| observe("5", "edit", "{}", "ok", json!({"rows":rows}));
    assert!(edit(json!([]))?.observations().is_empty());
    assert_ne!(
        edit(json!(["a"]))?.observations(),
        edit(json!(["b"]))?.observations()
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
    let mut goal = Goal {
        budget: None,
        verification: None,
        objective: "inspect".into(),
        done: false,
        turns: 3,
        progress: Progress::default(),
        constraints: vec![],
        latest: None,
    };
    assert!(
        goal.advance("GOAL_BLOCKED: need input", Work::default())
            .is_err()
    );
    assert!(
        goal.advance("GOAL_PROGRESS: attempted", Work::default())
            .is_err()
    );
    assert!(goal.progress.evidence.is_empty());
}
