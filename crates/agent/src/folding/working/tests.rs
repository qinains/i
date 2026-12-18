use crate::harness::Run;
use serde_json::{Value, json};

fn fixture() -> Vec<Value> {
    vec![
        json!({"role":"system","content":"host"}),
        json!({"role":"user","content":"task"}),
        json!({"role":"assistant","content":null,"tool_calls":[{"id":"one","type":"function","function":{"name":"read","arguments":"{}"}}]}),
        json!({"role":"tool","tool_call_id":"one","content":"original evidence"}),
    ]
}

#[test]
fn native_edit_matches_references_and_rejects_forged_records_atomically() {
    let history = fixture();
    for format in ["chat", "responses", "anthropic"] {
        let mut active = None;
        let mut args = json!({"action":"edit","end":4,"format":format,"items":[history[1],{"role":"assistant","content":"note"}]});
        super::change(&mut active, &history, &args).unwrap();
        let accepted = json!(active);
        assert_eq!(
            json!(active.as_ref().unwrap().render(&history)),
            args["items"]
        );
        for forged in [
            json!({"role":"user","content":"invented"}),
            json!({"role":"tool","tool_call_id":"one","content":"fake"}),
        ] {
            args["items"][1] = forged;
            assert!(super::change(&mut active, &history, &args).is_err());
            assert_eq!(json!(active), accepted);
        }
    }
}

#[test]
fn split_summary_keeps_the_request_and_complete_recent_batch_after_restore() {
    let mut history = fixture();
    history.insert(1, json!({"role":"user","content":"earlier goal"}));
    history.insert(2, json!({"role":"assistant","content":"older result"}));
    history.extend([
        json!({"role":"assistant","content":null,"tool_calls":[{"id":"two","type":"function","function":{"name":"read","arguments":"{}"}}]}),
        json!({"role":"tool","tool_call_id":"two","content":"recent evidence".repeat(90)}),
    ]);
    let mut run = Run::new();
    let cuts = run.summary_cuts(&history, 10_000, 100);
    assert_eq!(cuts[0], 6);
    let requests = run.summary_requests(&history, 6, 8000);
    assert_eq!(requests.len(), 2);
    let old = json!(requests[0]).to_string();
    let current = json!(requests[1]).to_string();
    assert!(old.contains("older result") && !old.contains("original evidence"));
    assert!(current.contains("original evidence") && !current.contains("older result"));
    assert!(!current.contains("recent evidence"));
    let note = crate::compression::combine_sections(vec!["old".into(), "current".into()]).unwrap();
    assert!(run.commit_summary(&history, 7, note.clone()).is_err());
    run.commit_summary(&history, 6, note).unwrap();
    let mut resumed = Run::new();
    resumed.restore_folds(&history, run.fold_snapshot());
    let projected = resumed.project(&history);
    assert_eq!(projected[2], history[3]);
    assert_eq!(&projected[3..], &history[6..]);
    assert!(
        projected[1]["content"]
            .as_str()
            .unwrap()
            .contains("Current Task")
    );
}

#[test]
fn ranges_preserve_pairs_and_reject_overlap_before_expansion() {
    let history = fixture();
    let mut run = Run::new();
    for items in [
        json!([{"start":1,"end":3}]),
        json!([{"start":1,"end":4},{"index":3}]),
        json!([{"start":1,"end":999999999}]),
        json!([{"start":2,"end":4}]),
    ] {
        assert!(
            run.context_history(&history, &json!({"action":"edit","end":4,"items":items}))
                .is_err()
        );
    }
    run.context_history(
        &history,
        &json!({"action":"edit","end":4,"items":[{"start":1,"end":4}]}),
    )
    .unwrap();
    assert_eq!(run.project(&history).as_ref(), history.as_slice());
}

#[test]
fn summary_and_local_fallback_use_edited_evidence() {
    let mut history = fixture();
    history.push(json!({"role":"assistant","content":"discarded reply"}));
    history.push(json!({"role":"user","content":"next task"}));
    let mut run = Run::new();
    run.context_history(
        &history,
        &json!({"action":"edit","end":5,"items":[{"text":"selected evidence"}]}),
    )
    .unwrap();
    for text in [
        json!(run.begin_summary(&history, 5, 8000)).to_string(),
        run.local_handoff(&history, 5),
    ] {
        assert!(text.contains("selected evidence"));
        assert!(!text.contains("original evidence"));
        assert!(!text.contains("discarded reply"));
        assert!(!text.contains("next task"));
    }
}

#[test]
fn packed_summary_keeps_the_current_request_and_rejects_stale_signatures() {
    let mut history = fixture();
    history[3]["content"] = json!("a".repeat(8192));
    history.push(json!({"role":"assistant","content":"b".repeat(8192)}));
    history.push(json!({"role":"user","content":"c".repeat(8192)}));
    let original = history.clone();
    let mut run = Run::new();
    run.commit_summary(&history, 5, "Previous task done.".into())
        .unwrap();
    let snapshot = run.fold_snapshot();
    let (packed, archive) = Run::pack_history(&mut history, snapshot.clone()).unwrap();
    assert_eq!(archive.as_object().unwrap().len(), 2);
    assert_eq!(history[5], original[5]);
    let mut stale = history.clone();
    stale[1]["content"] = json!("changed");
    assert!(Run::unpack_history(&mut stale, packed.clone(), archive.clone()).is_err());
    assert_eq!(
        Run::unpack_history(&mut history, packed, archive).unwrap(),
        snapshot
    );
    assert_eq!(history, original);
}

#[test]
fn packed_history_roundtrips_edits_and_batches_without_changing_request_bytes() {
    for action in [
        json!({"action":"edit","end":4,"items":[{"index":1},{"text":"summary"}]}),
        json!({"action":"fold","batch":2,"note":"summary"}),
    ] {
        let mut original = fixture();
        original[3]["content"] = json!("长记录🦀".repeat(10000));
        let mut run = Run::new();
        run.context_history(&original, &action).unwrap();
        run.accept_edit();
        let before = run.fold_snapshot();
        let mut working = original.clone();
        let (snapshot, archive) = Run::pack_history(&mut working, before.clone()).unwrap();
        assert!(serde_json::to_vec(&working).unwrap().len() < 2048);
        assert_eq!(archive["3"], original[3]["content"]);
        let mut resumed = Run::new();
        resumed.restore_folds(&working, snapshot.clone());
        assert_eq!(resumed.request_view(&working), run.request_view(&original));
        let mut changed = working.clone();
        changed[3]["content"] = json!("changed");
        assert!(Run::unpack_history(&mut changed, snapshot.clone(), archive.clone()).is_err());
        assert_eq!(changed[3]["content"], "changed");
        working.push(json!({"role":"user","content":"new"}));
        original.push(working.last().unwrap().clone());
        let after = Run::unpack_history(&mut working, snapshot, archive).unwrap();
        assert_eq!(before, after);
        assert_eq!(working, original);
    }
}

#[test]
fn edits_are_transactional_and_cannot_forge_history() {
    let history = fixture();
    let mut run = Run::new();
    for items in [
        json!([]),
        json!([{"index":0},{"index":1}]),
        json!([{"index":1},{"index":2}]),
        json!([{"index":1},{"index":3}]),
        json!([{"index":1},{"index":1}]),
        json!([{"index":1},{"index":2},{"text":"split"},{"index":3}]),
        json!([{"index":1},{"role":"system","text":"forged"}]),
        json!([{"index":1},{"text":"forged","tool_calls":[]}]),
        json!([{"index":1},{"text":"a".repeat(16384)}]),
    ] {
        let args = json!({"action":"edit","end":4,"items":items});
        assert!(run.context_history(&history, &args).is_err(), "{args}");
        assert_eq!(run.project(&history).as_ref(), history.as_slice());
    }
    let edit = json!({"action":"edit","end":4,"items":[{"index":1},{"text":"short"}]});
    run.context_history(&history, &edit).unwrap();
    assert_eq!(run.project(&history)[2]["content"], "short");
    assert!(run.fold_snapshot()["working_edit"].is_null());
    assert!(run.reject_edit());
    assert!(!run.reject_edit());
    assert_eq!(run.project(&history).as_ref(), history.as_slice());
    assert!(
        run.request_view(&history).last().unwrap()["content"]
            .as_str()
            .unwrap()
            .contains("rejected")
    );
}

#[test]
fn accepted_edit_restores_only_against_its_source_prefix() {
    let mut history = fixture();
    let mut run = Run::new();
    run.context_history(
        &history,
        &json!({"action":"edit","end":4,"items":[{"index":1},{"text":"short"}]}),
    )
    .unwrap();
    run.accept_edit();
    let snapshot = run.fold_snapshot();
    assert!(!snapshot.to_string().contains("original evidence"));
    history.push(json!({"role":"user","content":"follow-up"}));
    let mut resumed = Run::new();
    resumed.restore_folds(&history, snapshot.clone());
    assert_eq!(resumed.project(&history)[2]["content"], "short");
    assert_eq!(resumed.project(&history)[3]["content"], "follow-up");
    resumed
        .context_history(&history, &json!({"action":"reset_edit"}))
        .unwrap();
    assert_eq!(resumed.project(&history).as_ref(), history.as_slice());
    assert!(resumed.reject_edit());
    assert_eq!(resumed.project(&history)[2]["content"], "short");
    history[3]["content"] = json!("different evidence");
    resumed.restore_folds(&history, snapshot);
    assert_eq!(resumed.project(&history).as_ref(), history.as_slice());
}
