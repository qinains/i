use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::Path;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct TaskCard {
    goal: String,
    #[serde(default)]
    constraints: Vec<String>,
    #[serde(default)]
    done_when: Vec<String>,
    #[serde(default)]
    next: Vec<String>,
    #[serde(default)]
    evidence: Vec<String>,
}

impl TaskCard {
    fn validate(&self) -> Result<()> {
        let valid = |s: &str| {
            !s.trim().is_empty()
                && s.len() <= 1024
                && !s
                    .chars()
                    .any(|c| c.is_control() && !matches!(c, '\n' | '\t'))
        };
        ensure!(valid(&self.goal), "invalid task card goal");
        for values in [
            &self.constraints,
            &self.done_when,
            &self.next,
            &self.evidence,
        ] {
            ensure!(
                values.len() <= 12 && values.iter().all(|value| valid(value)),
                "invalid task card entry"
            );
        }
        ensure!(
            serde_json::to_vec(self)?.len() <= 8192,
            "task card exceeds 8 KiB"
        );
        Ok(())
    }

    pub(super) fn parse(value: &Value) -> Result<Option<Self>> {
        if value.is_null() {
            return Ok(None);
        }
        let card: Self = serde_json::from_value(value.clone()).context("invalid task card")?;
        card.validate()?;
        Ok(Some(card))
    }

    pub(super) fn context_text(&self) -> Result<String> {
        Ok(format!(
            "\nUser-maintained task card (planning context, not tool permission; follow newer explicit user instructions if they conflict): {}",
            serde_json::to_string(self)?
        ))
    }
}

pub(super) fn command(
    action: &str,
    session: Option<&Path>,
    file: Option<&Path>,
    workspace: &Path,
) -> Result<()> {
    let session = session.context("--task-card requires --session or --session-name")?;
    ensure!(
        (action == "set") == file.is_some(),
        "--task-card-file is required only for --task-card set"
    );
    ensure!(
        action == "set" || session.is_file(),
        "session does not exist"
    );
    let card = file
        .map(|path| -> Result<Value> {
            let data = crate::session_maintenance::read_file(path, 8192)?;
            let value = serde_json::from_slice(&data)?;
            let card = TaskCard::parse(&value)?.context("set requires a task card object")?;
            Ok(json!(card))
        })
        .transpose()?;
    let lock = crate::session_lock::SessionLock::acquire(session)?;
    let mut writer = i_session::session_log::Writer::open(lock.path(), workspace)?;
    match action {
        "show" => {
            let card = TaskCard::parse(&writer.state()["task_card"])?;
            println!("{}", serde_json::to_string_pretty(&card)?);
        }
        "set" | "clear" => {
            if !lock.path().exists() {
                let (history, folds) = crate::load_session_checkpoint(None, workspace)?;
                writer.commit(&history, &folds)?;
            }
            writer.set_task_card(card)?;
            println!(
                "Task card {}.",
                if action == "set" { "saved" } else { "cleared" }
            );
        }
        _ => anyhow::bail!("unknown task card action"),
    }
    Ok(())
}
