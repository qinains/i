//! Admission of new WAL writes. Replay still accepts previously committed
//! records; it never grants permission to run a tool.
use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;

macro_rules! phases {
    ($($p:ident),+) => {
        #[derive(Clone, Copy, PartialEq, Eq, Debug)]
        enum Phase { $($p),+ }
        const ALL: &[Phase] = &[$(Phase::$p),+];
    };
}
phases!(
    Pending, Approval, Question, Executing, Receipt, Preview, Complete
);

use Phase::*;

fn phase(status: &str, result: Option<&Value>) -> Result<Phase> {
    Ok(match (status, result) {
        ("pending", None) => Pending,
        ("waiting_approval", None) => Approval,
        ("waiting_user", None) => Question,
        ("executing", None) => Executing,
        ("finished", Some(value)) if !value.is_null() => {
            match (
                value["_i_output_pending"] == true,
                value["_i_archive_pending"] == true,
            ) {
                (true, false) => Receipt,
                (false, true) => Preview,
                (false, false) => Complete,
                _ => bail!("ambiguous session tool receipt"),
            }
        }
        _ => bail!("invalid session tool transition"),
    })
}

// A receipt may gain a rendered preview and then its archived payload, never
// a different verdict. No path from a durable outcome back to execution.
const fn admits(from: Phase, to: Phase, archive: bool, same_verdict: bool) -> bool {
    if archive {
        return matches!((from, to), (Preview, Complete)) && same_verdict;
    }
    match from {
        Pending | Approval => !matches!(to, Pending),
        Question | Executing => matches!(to, Receipt | Preview | Complete),
        Receipt => matches!(to, Preview | Complete) && same_verdict,
        Preview | Complete => false,
    }
}

// Induction over arbitrary successful writes, for one initially pending call.
// Each cut is irreversible. Only approval may stutter. A rejected write is
// the identity (validation precedes append). Check the production predicate
// for every pair and both flags at compile time, not just in a test build.
const _: () = prove_transitions();
const fn prove_transitions() {
    const fn rank(p: Phase) -> u8 {
        match p {
            Pending => 0,
            Approval => 1,
            Question | Executing => 2,
            Receipt => 3,
            Preview => 4,
            Complete => 5,
        }
    }
    let mut case = 0;
    while case < ALL.len() * ALL.len() * 4 {
        let from = ALL[case / 4 / ALL.len()];
        let to = ALL[case / 4 % ALL.len()];
        let archive = case & 1 != 0;
        let same = case & 2 != 0;
        if admits(from, to, archive, same) {
            assert!(rank(from) < rank(to) || matches!((from, to), (Approval, Approval)));
            assert!(rank(from) < 3 || same);
            assert!(archive == matches!(from, Preview));
            assert!(!matches!(from, Complete));
        }
        case += 1;
    }
}

pub(super) fn validate(
    state: &Value,
    id: &str,
    status: &str,
    result: Option<&Value>,
    archive: bool,
) -> Result<()> {
    let item = state["journal"]["calls"]
        .as_array()
        .context("missing session tool batch")?
        .iter()
        .find(|call| call["id"] == id)
        .context("unknown session tool call")?;
    let previous = item.get("result");
    let from = phase(i_protocol::field(item, "status")?, previous)?;
    let to = phase(status, result)?;
    let same = previous.zip(result).is_some_and(|(a, b)| {
        a["_i_harness_outcome"] == b["_i_harness_outcome"]
            && a["_i_goal_receipt"] == b["_i_goal_receipt"]
    });
    ensure!(
        admits(from, to, archive, same),
        "invalid session tool transition"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn resumed_question_rejects_redispatch_and_invalid_answers_without_appending() -> Result<()> {
        use crate::session_log::{Writer, inspect};
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("session.json");
        let mut writer = Writer::open_for_turn(&path, dir.path())?;
        writer.begin(&json!({"calls":[{"id":"ask","status":"pending"}]}))?;
        for phase in ["waiting_approval", "waiting_approval", "waiting_user"] {
            writer.tool("ask", phase, None)?;
        }
        drop(writer);
        let mut writer = Writer::open_for_turn(&path, dir.path())?;
        let log = writer.loaded.log.clone().context("journal")?;
        let before = std::fs::read(&log)?;
        let waiting = inspect(&path)?;
        assert_eq!(waiting["journal"]["calls"][0]["status"], "waiting_user");
        for status in ["waiting_approval", "waiting_user", "executing"] {
            assert!(writer.tool("ask", status, None).is_err());
        }
        assert!(writer.tool("ask", "finished", Some(&Value::Null)).is_err());
        assert!(
            writer
                .tool("other", "finished", Some(&json!({"answer":"no"})))
                .is_err()
        );
        assert_eq!(writer.state(), &waiting);
        assert_eq!(std::fs::read(&log)?, before);
        assert!(!writer.requires_reopen());
        let answer = json!({"answer":"yes","_i_harness_outcome":"tool_finished"});
        writer.tool("ask", "finished", Some(&answer))?;
        drop(writer);
        let mut reopened = Writer::open_for_turn(&path, dir.path())?;
        let accepted = std::fs::read(&log)?;
        assert!(reopened.tool("ask", "finished", Some(&answer)).is_err());
        assert_eq!(std::fs::read(&log)?, accepted);
        assert_eq!(inspect(&path)?["journal"]["calls"][0]["result"], answer);
        Ok(())
    }

    #[test]
    fn model_check_writes_and_rejections_to_a_fixed_point() {
        prove_transitions();
        // Ghost counters are independent of phase: at most one dispatch,
        // first durable verdict, and archive publication in every trace.
        let mut states = vec![(Pending, 0, 0, 0)];
        let mut index = 0;
        while index < states.len() {
            let (from, started, verdicts, archives) = states[index];
            for &to in ALL {
                for (archive, same) in [(true, true), (false, true), (true, false), (false, false)]
                {
                    if !admits(from, to, archive, same) {
                        continue;
                    }
                    let start = matches!(to, Executing | Question);
                    let rendered = matches!(to, Receipt | Preview | Complete);
                    let first = rendered && !matches!(from, Receipt | Preview | Complete);
                    let next = (
                        to,
                        started + u8::from(start),
                        verdicts + u8::from(first),
                        archives + u8::from(archive),
                    );
                    assert!(next.1 <= 1 && next.2 <= 1 && next.3 <= 1);
                    assert!(verdicts == 0 || (same && rendered));
                    if !states.contains(&next) {
                        states.push(next);
                    }
                }
            }
            index += 1;
        }
        assert!(ALL.iter().all(|p| states.iter().any(|s| s.0 == *p)));
    }

    #[test]
    fn only_a_matching_receipt_can_be_enriched() -> Result<()> {
        let state = |status: &str, result: Option<Value>| {
            let mut item = json!({"id":"a","status":status});
            if let Some(result) = result {
                item["result"] = result;
            }
            json!({"journal":{"calls":[item]}})
        };
        let initial = state("pending", None);
        for name in ["waiting_approval", "executing", "waiting_user"] {
            validate(&initial, "a", name, None, false)?;
            let row = state(name, None);
            assert!(validate(&row, "a", "pending", None, false).is_err());
        }
        let done =
            json!({"output":"ok","_i_harness_outcome":"tool_finished","_i_goal_receipt":"done"});
        let mut receipt = done.clone();
        receipt["_i_output_pending"] = json!(true);
        let mut preview = done.clone();
        preview["_i_archive_pending"] = json!(true);
        let seen = state("finished", Some(receipt));
        let staged = state("finished", Some(preview.clone()));
        validate(&seen, "a", "finished", Some(&done), false)?;
        validate(&seen, "a", "finished", Some(&preview), false)?;
        validate(&staged, "a", "finished", Some(&done), true)?;
        for key in ["_i_goal_receipt", "_i_harness_outcome"] {
            let mut other = done.clone();
            other[key] = json!("changed");
            assert!(validate(&seen, "a", "finished", Some(&other), false).is_err());
            assert!(validate(&staged, "a", "finished", Some(&other), true).is_err());
        }
        preview["_i_output_pending"] = json!(true);
        assert!(validate(&seen, "a", "finished", Some(&preview), false).is_err());
        assert!(validate(&seen, "a", "finished", None, false).is_err());
        assert!(validate(&seen, "a", "executing", None, false).is_err());
        assert!(validate(&seen, "a", "waiting_approval", Some(&done), false).is_err());
        Ok(())
    }
}
