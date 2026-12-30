use super::*;

#[test]
fn invalid_plan_and_report_inputs_leave_review_and_change_logs_unmodified() -> Result<()> {
    let (_tmp, path, mut goal) = planning_fixture("one\ntwo\nthree")?;
    plan(&path, &goal, "1 0 0 baseline")?;
    let before = review(&path, &goal, 0)?;
    let dependencies = (1..=33)
        .map(|id| id.to_string())
        .collect::<Vec<_>>()
        .join(",");
    for input in [
        "priority 0 0 1",
        "priority 1 -1 0",
        "priority 1 4 0",
        "priority 1 0 -1",
        "0 1 0 invalid",
        "2 4 1 invalid",
        "chain 0 1 0 0",
        "parallel 3 2 0 0",
        &format!("2 1 1 {}", "x".repeat(2049)),
        &format!("34 1 {dependencies} invalid"),
    ] {
        assert!(plan(&path, &goal, input).is_err(), "{input}");
    }
    let report =
        json!({"location":"src/lib.rs","test":"integration","result":"pass","note":"checked"});
    for field in ["location", "test"] {
        for invalid in ["", " padded", "control\0char", &"界".repeat(129)] {
            let mut bad = report.clone();
            bad[field] = json!(invalid);
            let error = record(&path, &goal, &format!("report 1 done {bad}")).unwrap_err();
            assert!(error.to_string().contains("invalid location or test ID"));
        }
    }
    goal.continuous.test_checkpoint = Some("current".into());
    for key in ["short", &"g".repeat(64)] {
        assert!(record_observed(&path, &goal, 1, key, true, "current").is_err());
    }
    assert_eq!(review(&path, &goal, 0)?, before);
    for command in ["changes 0", "dependencies 0"] {
        let history: Value = serde_json::from_str(&plan(&path, &goal, command)?)?;
        assert_eq!(history["changes"], json!([]));
    }
    plan(&path, &goal, &format!("2 3 1 {}", "x".repeat(2048)))?;
    record(&path, &goal, &format!("report 1 done {report}"))?;
    assert_ne!(review(&path, &goal, 0)?, before);
    Ok(())
}

#[test]
fn offline_import_checks_both_snapshots_and_does_not_activate_the_inbox() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let dir = tmp.path().join("goals");
    fs::create_dir(&dir)?;
    let path = dir.join("local.json");
    let source = tmp.path().join("requirements.txt");
    let mut goal: Goal = serde_json::from_value(json!({"objective":"build","done":false}))?;
    let raw = serde_json::to_vec(&goal)?;
    fs::write(&path, &raw)?;
    let expected = digest(&raw);
    let body = "1. 编译\n2. Test";
    let hash = digest(body.as_bytes());
    fs::write(&source, body)?;
    for wrong in [
        dir.join("local"),
        dir.join("local.txt"),
        tmp.path().join("local.json"),
    ] {
        fs::write(&wrong, &raw)?;
        assert!(enqueue(&wrong, &expected, &source, &hash).is_err());
        assert_eq!(fs::read(wrong)?, raw);
    }
    assert!(enqueue(&path, &expected, &dir, &hash).is_err());
    assert!(enqueue(&path, "old goal", &source, &hash).is_err());
    assert!(enqueue(&path, &expected, &source, "old requirements").is_err());
    for bytes in [vec![0xff], b"bad\x07".to_vec(), vec![b'a'; 1024 * 1024 + 1]] {
        fs::write(&source, &bytes)?;
        assert!(enqueue(&path, &expected, &source, &digest(&bytes)).is_err());
    }
    assert!(check(&"界".repeat(349526)).is_err());
    assert_eq!(page_with_total(&path, &goal, 0, true, 1)?.1, 0);
    assert_eq!(review(&path, &goal, 0)?["entries"], json!([]));
    assert!(!activate(&path, &mut goal)?);
    assert!(
        !path
            .with_extension(format!("requirements-{expected}.sqlite"))
            .exists()
    );
    fs::write(&source, body)?;
    enqueue(&path, &expected, &source, &hash)?;
    enqueue(&path, &expected, &source, &hash)?;
    let follow = "Publish after approval";
    fs::write(&source, follow)?;
    enqueue(&path, &expected, &source, &digest(follow.as_bytes()))?;
    let (history, count) = page_with_total(&path, &goal, 0, true, 1)?;
    assert_eq!(count, 2);
    assert_eq!(history["active_version"], 0);
    assert_eq!(history["next"], 1);
    assert_eq!(history["entries"][0][2], hash);
    let last = page(&path, &goal, 1, true)?;
    assert!(last["next"].is_null());
    assert_eq!(last["entries"][0][2], digest(follow.as_bytes()));
    let (docs, entries) = page_with_total(&path, &goal, 0, false, 2)?;
    assert_eq!(entries, 3);
    assert_eq!(docs["next"], 2);
    assert_eq!(
        page(&path, &goal, 2, false)?["entries"],
        json!([[3, 2, follow]])
    );
    assert!(activate(&path, &mut goal)?);
    assert_eq!(goal.document_version, 2);
    assert!(!activate(&path, &mut goal)?);
    assert_eq!(fs::read(path)?, raw);
    Ok(())
}

#[test]
fn legacy_reviews_use_temporary_tables_and_leave_the_database_unchanged() -> Result<()> {
    let (_tmp, path, goal) = planning_fixture("keep\nold")?;
    let id = binding(&path, &goal)?;
    let file = path.with_extension(format!("requirements-{id}.sqlite"));
    store(&path, &id, true)?.execute_batch(
        "DROP TABLE expected_observations; DROP TABLE host_observations;
         DROP TABLE host_results; DROP TABLE test_reports; DROP TABLE evidence;
         DROP TABLE plans; DROP TABLE extra_dependencies;",
    )?;
    let old = fs::read(&file)?;
    let rows = review(&path, &goal, 0)?;
    assert_eq!(rows["entries"].as_array().unwrap().len(), 2);
    assert!(!reviewed(&path, &goal)?);
    assert_eq!(fs::read(&file)?, old);
    plan(&path, &goal, "2 1 1 verify")?;
    assert_eq!(review(&path, &goal, 0)?["entries"][1]["ready"], false);
    assert_eq!(
        page(&path, &goal, 0, false)?["entries"],
        json!([[1, 1, "keep\n"], [2, 1, "old"]])
    );
    Ok(())
}

#[test]
fn invalid_entries_do_not_publish_even_a_valid_prefix_of_an_amendment() -> Result<()> {
    for sql in [
        "DELETE FROM requirements WHERE version=2",
        "DELETE FROM requirements WHERE id=3",
        "UPDATE requirements SET id=0 WHERE id=2",
        "UPDATE requirements SET body='' WHERE id=2",
    ] {
        let (_tmp, path, mut goal) = planning_fixture("initial")?;
        append(&path, &goal, "alpha\nbeta")?;
        append(&path, &goal, "last")?;
        store(&path, &binding(&path, &goal)?, true)?.execute_batch(sql)?;
        let before = serde_json::to_value(&goal)?;
        assert!(activate(&path, &mut goal).is_err(), "{sql}");
        assert_eq!(serde_json::to_value(&goal)?, before);
        assert!(append(&path, &goal, "alpha\nbeta").is_err());
    }
    Ok(())
}

#[test]
fn closed_or_unbound_goals_cannot_reopen_planning_or_reassign_requirements() -> Result<()> {
    let (_tmp, path, mut goal) = planning_fixture("initial")?;
    let id = binding(&path, &goal)?;
    let file = path.with_extension(format!("requirements-{id}.sqlite"));
    let before = fs::read(&file)?;
    goal.done = true;
    assert!(initialize(&path, &mut goal, "replace").is_err());
    assert!(append(&path, &goal, "text").is_err());
    assert!(plan(&path, &goal, "1 0 0 build").is_err());
    assert!(split_plan(&path, &mut goal, 0, None, None).is_err());
    goal.done = false;
    goal.verification = Some(super::super::Plan {
        file: "check.json".into(),
        digest: "fixture".into(),
        attempt: "first".into(),
    });
    assert!(append(&path, &goal, "text").is_err());
    goal.documents = None;
    for version in [1, 2] {
        goal.document_version = version;
        assert!(initialize(&path, &mut goal, "other").is_err());
        assert!(plan(&path, &goal, "1 0 0 build").is_err());
        assert!(split_plan(&path, &mut goal, 0, None, None).is_err());
    }
    assert_eq!(fs::read(&file)?, before);
    goal.documents = Some(id);
    goal.document_version = 1;
    plan(&path, &goal, "1 0 0 build")?;
    let preview = split_plan(&path, &mut goal, 0, None, None)?;
    assert_eq!(preview["requirements"], json!([1]));
    assert_eq!(preview["tasks"][1]["depends_on"], json!([1]));
    assert_eq!(goal.checklist.high(), 0);
    assert!(!preview.to_string().contains("initial"));
    Ok(())
}

#[test]
fn split_retries_at_the_same_priority_and_cursor_without_half_pairs() -> Result<()> {
    let (_tmp, path, mut goal) = planning_fixture("earlier\nbuild\ncheck\npackage")?;
    for id in 2..=4 {
        plan(&path, &goal, &format!("{id} 2 0 accept"))?;
    }
    let pending: Vec<_> = (1..=46)
        .map(|id| json!({"task":format!("other {id}"),"status":"todo"}))
        .collect();
    goal.checklist = serde_json::from_value(json!(pending))?;
    let priority = Some(2);
    let before = serde_json::to_value(&goal)?;
    let preview = seek_plan(&path, &mut goal, 1, priority)?;
    assert_eq!(preview["requirements"], json!([2]));
    assert_eq!(preview["tasks"].as_array().unwrap().len(), 2);
    assert_eq!(preview["tasks"][1]["depends_on"], json!([47]));
    assert_eq!(preview["deferred"], json!([3, 4]));
    assert_eq!(preview["retry_after"], 1);
    assert_eq!(serde_json::to_value(&goal)?, before);
    let token = preview["confirm"].as_str().unwrap();
    let added = split_plan(&path, &mut goal, 1, priority, Some(token))?;
    assert_eq!(added["added"], 2);
    assert_eq!(goal.checklist.high(), 48);
    let cursor = added["retry_after"].as_i64().unwrap();
    let saved = serde_json::to_value(&goal)?;
    let compact = plan_candidates(
        &path,
        serde_json::from_value(saved.clone())?,
        cursor,
        priority,
    )?;
    assert_eq!(compact["priority"], 2);
    assert_eq!(compact["requirements"], json!([]));
    assert_eq!(compact["deferred"], json!([3, 4]));
    assert_eq!(compact["retry_after"], cursor);
    assert!(compact.get("confirm").is_none());
    assert!(split_plan(&path, &mut goal, cursor, priority, Some(token)).is_err());
    assert_eq!(serde_json::to_value(&goal)?, saved);
    assert!(!can_replan(&path, &mut goal)?);
    assert!(goal.continuous.replan_deferred);

    // Four finished tasks can make room for the remaining two pairs. Even
    // then a preview must not publish the archive before local confirmation.
    let finished: Vec<_> = (1..=4)
        .map(|id| json!({"id":id,"task":format!("other {id}"),"status":"done","note":"checked"}))
        .collect();
    let update: super::super::Update =
        serde_json::from_value(json!({"status":"active","evidence":"checked","tasks":finished}))?;
    goal.checklist = update.merge(&goal.checklist, 0)?;
    assert!(can_replan(&path, &mut goal)?);
    assert!(!goal.continuous.replan_deferred);
    let retry = seek_plan(&path, &mut goal, cursor, priority)?;
    assert_eq!(retry["requirements"], json!([3, 4]));
    assert_eq!(retry["skipped"]["2"], "linked");
    assert!(retry.get("deferred").is_none());
    assert_eq!(retry["tasks"][1]["depends_on"], json!([49]));
    assert_eq!(retry["tasks"][3]["depends_on"], json!([51]));
    assert_eq!(goal.checklist.archived(), 0);
    assert!(!fs::read_dir(path.parent().unwrap())?.any(|entry| {
        entry
            .unwrap()
            .path()
            .extension()
            .is_some_and(|ext| ext == "page")
    }));
    let token = retry["confirm"].as_str();
    assert_eq!(
        split_plan(&path, &mut goal, cursor, priority, token)?["added"],
        4
    );
    let archive = super::super::archive::page(&path, &goal.checklist, "")?;
    assert_eq!(archive["archived"], 4);
    assert_eq!(archive["items"], json!(finished));
    assert!(archive["next"].is_null());
    assert!(split_plan(&path, &mut goal, cursor, priority, token).is_err());
    assert_eq!(goal.checklist.high(), 52);
    Ok(())
}

#[test]
fn seek_skips_only_fully_examined_windows_and_stops_before_page_nine() -> Result<()> {
    let text = (1..=65)
        .map(|id| format!("item {id}"))
        .collect::<Vec<_>>()
        .join("\n");
    let (_tmp, path, mut goal) = planning_fixture(&text)?;
    plan(&path, &goal, "65 0 0 last")?;
    let before = serde_json::to_value(&goal)?;
    let page = seek_plan(&path, &mut goal, 0, None)?;
    assert_eq!(page["scanned_pages"], 8);
    assert_eq!(page["split_after"], 56);
    assert_eq!(page["next"], 64);
    assert!(page.get("confirm").is_none());
    let last = seek_plan(&path, &mut goal, page["next"].as_i64().unwrap(), None)?;
    assert_eq!(last["requirements"], json!([65]));
    assert_eq!(last["scanned_pages"], 1);
    assert!(last["next"].is_null());
    let token = last["confirm"].as_str();
    assert!(split_plan(&path, &mut goal, 56, None, token).is_err());
    assert_eq!(serde_json::to_value(&goal)?, before);
    assert_eq!(split_plan(&path, &mut goal, 64, None, token)?["added"], 2);
    Ok(())
}
