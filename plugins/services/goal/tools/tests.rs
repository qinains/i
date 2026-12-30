use super::*;
use crate::goal::{Plan, documents};
use crate::goal_budget::Limits;
use i_protocol::goal_progress::{ShellReceipt, ToolReceipt};
use std::{fs, path::PathBuf};

fn fixture() -> Result<(tempfile::TempDir, PathBuf, PathBuf, Goal)> {
    let dir = tempfile::tempdir()?;
    fs::create_dir(dir.path().join("goals"))?;
    fs::create_dir(dir.path().join("sessions"))?;
    let session = dir.path().join("sessions/sample.json");
    let path = dir.path().join("goals/sample.json");
    let mut goal: Goal = serde_json::from_value(json!({"objective":"review", "done":false}))?;
    goal.budget = Limits::parse("budget 3 - - review")?.0;
    Ok((dir, session, path, goal))
}

fn query(session: &Path, args: Value, limit: usize) -> Result<Value> {
    let result = tool_call_bounded(session, "get_goal", &args, limit)?;
    Ok(serde_json::from_str(result["output"].as_str().unwrap())?)
}

#[test]
fn compact_pages_keep_blockers_instructions_and_budget_without_committing_a_proposal() -> Result<()>
{
    let (_dir, session, path, mut goal) = fixture()?;
    goal.constraints = (1..=12).map(|i| format!("instruction {i}")).collect();
    goal.continuous.document_instructions = true;
    goal.checklist = serde_json::from_value(json!([
        {"task":"build","status":"done","note":"output ".repeat(18)},
        {"task":"review","status":"blocked","note":"waiting for user"},
        {"task":"read","status":"todo"}
    ]))?;
    let before = serde_json::to_vec(&goal)?;
    fs::write(&path, &before)?;
    let full = query(&session, json!({}), 0)?;
    assert_eq!(full, query(&session, json!({"compact":false}), 1)?);
    assert_eq!(full["constraints"], json!(goal.constraints));
    assert_eq!(full["ready_ids"], json!([3]));
    let short = query(&session, json!({"compact":true}), 64)?;
    assert_eq!(short["budget"], "requests 0/3");
    assert_eq!(short["omitted_done_notes"], json!([1]));
    assert!(short.get("objective").is_none());
    assert!(short["tasks"][0].get("note").is_none());
    assert_eq!(short["tasks"][1], full["tasks"][1]);
    let first = query(&session, json!({"instruction_after":0}), 1)?;
    assert_eq!(first["entries"], json!(["instruction 1"]));
    assert_eq!(first["also_review_documents"], true);
    let second = query(&session, json!({"instruction_after":first["next"]}), 4096)?;
    assert_eq!(second["entries"], json!(&goal.constraints[1..11]));
    let end = query(&session, json!({"instruction_after":11}), 4096)?;
    assert_eq!(end["entries"], json!(["instruction 12"]));
    assert!(end["next"].is_null());
    assert_eq!(
        query(&session, json!({"archive_cursor":""}), 0)?["archived"],
        0
    );
    for bad in [
        json!({"instruction_after":-1}),
        json!({"instruction_after":13}),
        json!({"instruction_after":1,"compact":true}),
        json!({"archive_cursor":"missing"}),
        json!({"compact":1}),
        json!({"plan_priority":1}),
        json!({"review_priority":0}),
    ] {
        assert!(query(&session, bad.clone(), 4096).is_err(), "{bad}");
    }
    let update = json!({"status":"active","evidence":"ready","tasks":[{"id":3,"task":"read","status":"in_progress"}]});
    assert_eq!(
        tool_call(&session, "update_goal", &update)?["output"],
        STAGED
    );
    assert!(tool_call(&session, "unknown", &update).is_err());
    assert_eq!(fs::read(&path)?, before);
    assert!(!session.exists());
    goal.done = true;
    fs::write(&path, serde_json::to_vec(&goal)?)?;
    assert!(tool_call(&session, "update_goal", &update).is_err());
    assert!(query(&session, json!({}), 4096).is_err());
    Ok(())
}

#[test]
fn document_queries_refuse_mixed_cursors_and_unpublished_requirements() -> Result<()> {
    let (_dir, session, path, mut goal) = fixture()?;
    documents::initialize(&path, &mut goal, "build\nverify\nindependent")?;
    for args in ["1 0 0 build", "2 1 1 verify", "3 1 0 report"] {
        documents::plan(&path, &goal, args)?;
    }
    let before = serde_json::to_vec(&goal)?;
    fs::write(&path, &before)?;
    let get = |args| query(&session, args, 4096);
    let planned = get(json!({"plan_after":0}))?;
    assert_eq!(planned["requirements"], json!([1, 3]));
    assert!(planned.get("confirm").is_none());
    assert!(planned.get("tasks").is_none());
    documents::record(&path, &goal, "1 in_progress local check")?;
    assert_eq!(get(json!({"plan_after":0}))?["requirements"], json!([3]));
    let filtered = get(json!({"plan_after":0,"plan_priority":1}))?;
    assert_eq!(filtered["requirements"], json!([3]));
    assert_eq!(filtered["priority"], 1);
    assert_eq!(
        get(json!({"review_after":0,"review_priority":0}))?["entries"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        get(json!({"review_after":0}))?["entries"][1]["plan"]["depends_on"],
        json!([1])
    );
    assert_eq!(
        get(json!({"requirement_after":0}))?["entries"]
            .as_array()
            .unwrap()
            .len(),
        3
    );
    assert_eq!(
        get(json!({"evidence_entry":1,"evidence_after":0}))?["events"][0]["note"],
        "local check"
    );
    let changes = get(json!({"change_after":0}))?;
    assert_eq!(
        changes["events"].as_array().unwrap().last().unwrap()["kind"],
        "evidence"
    );
    for bad in [
        json!({"change_after":0,"archive_cursor":""}),
        json!({"plan_after":-1}),
        json!({"plan_after":0,"plan_priority":4}),
        json!({"plan_after":0,"compact":true}),
        json!({"review_after":0,"review_priority":256}),
        json!({"review_after":0,"compact":true,"review_priority":1}),
        json!({"evidence_entry":1}),
        json!({"evidence_entry":1,"evidence_after":0,"review_after":0}),
        json!({"evidence_entry":9,"evidence_after":0}),
        json!({"requirement_after":0,"review_after":0}),
        json!({"review_after":0,"appended_since":1}),
        json!({"review_after":0,"compact":true,"appended_since":0}),
    ] {
        assert!(get(bad.clone()).is_err(), "{bad}");
    }
    let complete = json!({"status":"complete","evidence":"claim","tasks":[],"review":["claimed"]});
    let error = tool_call(&session, "update_goal", &complete).unwrap_err();
    assert!(error.to_string().contains("review evidence"), "{error:#}");
    assert_eq!(changes, get(json!({"change_after":0}))?);
    documents::append(&path, &goal, "fourth")?;
    for stale in [
        json!({"plan_after":0}),
        json!({"review_after":0}),
        json!({"requirement_after":0}),
        json!({"change_after":0}),
        json!({"evidence_entry":1,"evidence_after":0}),
    ] {
        assert!(get(stale.clone()).is_err(), "{stale}");
    }
    assert_eq!(fs::read(&path)?, before);
    assert!(documents::activate(&path, &mut goal)?);
    fs::write(&path, serde_json::to_vec(&goal)?)?;
    let page = get(json!({"review_after":0,"compact":true,"appended_since":1}))?;
    assert_eq!(page["version"], 2);
    assert_eq!(page["entries"].as_array().unwrap().len(), 1);
    assert!(page.to_string().contains("fourth"));
    assert_eq!(goal.turn(), 1);
    assert!(!goal.done);
    assert_eq!(goal.budget.unwrap().summary(), "requests 0/3");
    Ok(())
}

fn shell(command: &str, code: i32) -> Result<Work> {
    let mut work = Work::default();
    let receipt = ToolReceipt::Shell(ShellReceipt::new(command, Some(code), false, false));
    work.observe(&json!({"role":"tool","tool_call_id":"s","content":"claimed success","_i_goal_receipt":receipt}))?;
    work.observe(&json!({"role":"assistant","tool_calls":[{"id":"s","function":{"name":"shell","arguments":{"command":command}}}]}))?;
    Ok(work)
}

#[test]
fn only_current_matching_test_receipts_advance_a_bound_goal() -> Result<()> {
    let (_dir, _session, path, mut goal) = fixture()?;
    goal.checklist = serde_json::from_value(json!([{"task":"build","status":"todo"}]))?;
    goal.continuous
        .task_tests
        .insert(1, "cargo test".to_string());
    let update = || {
        serde_json::from_value::<Update>(json!({"status":"complete","review":["observed test"],
        "evidence":"passed", "tasks":[{"id":1,"task":"build","status":"done","note":"verified"}]}))
    };
    let original = goal.checklist.active();
    assert!(goal.prompt().contains("cargo test"));
    for work in [
        Work::default(),
        shell("cargo test other", 0)?,
        shell("cargo test", 1)?,
    ] {
        assert!(goal.apply_checkpoint(&path, update()?, work)?.is_none());
        assert_eq!(goal.latest.as_ref().unwrap().status, "blocked");
        assert_eq!(goal.checklist.active(), original);
        assert!(goal.continuous.review.is_empty());
        assert!(goal.progress.evidence.is_empty());
        assert!(!goal.done);
    }
    let failing = shell("cargo test other", 1)?;
    failing.reconcile_tests(&mut goal.continuous.pending_tests);
    let passed = shell("cargo test", 0)?;
    passed.reconcile_tests(&mut goal.continuous.pending_tests);
    assert!(goal.apply_checkpoint(&path, update()?, passed)?.is_none());
    assert_eq!(goal.checklist.active(), original);
    assert!(!goal.done);
    shell("cargo test other", 0)?.reconcile_tests(&mut goal.continuous.pending_tests);
    let checkpoint = serde_json::to_vec(&goal)?;
    let mut checked: Goal = serde_json::from_slice(&checkpoint)?;
    checked.verification = Some(Plan {
        file: "check.json".into(),
        digest: "fixture".into(),
        attempt: "first".into(),
    });
    for (state, expected) in [(&mut checked, "checking"), (&mut goal, "complete")] {
        assert!(
            state
                .apply_checkpoint(&path, update()?, shell("cargo test", 0)?)?
                .is_none()
        );
        assert_eq!(state.latest.as_ref().unwrap().status, expected);
        assert_eq!(state.done, expected == "complete");
        assert_eq!(state.continuous.review, ["observed test"]);
        assert_eq!(state.checklist.active()[0]["status"], "done");
        assert_eq!(state.budget.as_ref().unwrap().summary(), "requests 0/3");
    }
    Ok(())
}
