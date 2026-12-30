use super::*;
use anyhow::Result;

fn call(name: &str) -> Value {
    let spec = json!({"question":"Route?", "options":["Short","Scenic"]});
    json!({"id":"q","function":{"name":name,"arguments":spec.to_string()}})
}

fn ack(id: &str) -> String {
    json!({"accepted":true,"status":"pending","question_id":id}).to_string()
}

#[test]
fn choices_supplements_literal_text_and_skips_show_the_actual_answer() {
    let spec = json!({"question":"Route?", "options":["Short","Scenic"]});
    assert_eq!(
        question_prompt(&spec).unwrap(),
        "? Route?\n  A. Short\n  B. Scenic"
    );
    for (event, expected) in [
        (
            json!({"answer":"Scenic","supplement":"quiet"}),
            "Scenic · quiet",
        ),
        (
            json!({"type":"question_answered","choice":2,"text":"quiet"}),
            "Scenic · quiet",
        ),
        (
            json!({"type":"question_answered","text":"neither"}),
            "neither",
        ),
        (json!({"type":"question_skipped"}), "[Skipped]"),
    ] {
        assert_eq!(
            question_reply(&spec, &event).unwrap(),
            format!("↪ Re: Route?\n  {expected}")
        );
    }
    for event in [
        json!({"type":"question_answered","choice":0}),
        json!({"type":"question_answered","choice":3}),
        json!({"type":"question_answered","text":"a\u{001b}[2J"}),
        json!({"type":"question_answered","text":"a\u{202e}b"}),
        json!({"type":"question_pending"}),
        json!({"accepted":true}),
    ] {
        assert_eq!(question_reply(&spec, &event), None);
    }
    assert_eq!(
        question_response(&spec, "b: quiet"),
        Some(json!({"choice":1,"text":"quiet"}))
    );
    assert_eq!(question_response(&spec, "1"), Some(json!({"choice":0})));
    assert_eq!(
        question_response(&spec, "/answer 1"),
        Some(json!({"text":"1"}))
    );
    assert_eq!(question_response(&spec, "?"), Some(json!({"text":"?"})));
    assert!(question_response(&spec, "/approve").is_none());
}

#[test]
fn multimodal_context_and_the_question_remain_separate_from_the_reply() {
    let mut results = HashMap::from([("q".to_owned(), json!({"content":r#"{"answer":"Short"}"#}))]);
    let rows = dialogue_entries(
        json!({
            "role":"assistant",
            "content":[{"type":"text","text":"First"},{"type":"reasoning","text":"hidden"},
                {"type":"input_image"},{"type":"output_text","text":"Second"}],
            "tool_calls":[call("ask_user")]
        }),
        &mut results,
    );
    let labels = rows
        .into_iter()
        .rev()
        .map(|row| match row {
            DialogueEntry::Message(m) => (m.is_user, m.text),
            DialogueEntry::Tool { .. } => panic!("a valid question must not collapse into tools"),
        })
        .collect::<Vec<_>>();
    assert_eq!(
        labels,
        [
            (false, "First\nSecond\n[1 saved image(s)]".into()),
            (false, "? Route?\n  A. Short\n  B. Scenic".into()),
            (true, "↪ Re: Route?\n  Short".into()),
        ]
    );
    for row in [
        json!({"role":"user","_i_tool_images":true,"content":"image description"}),
        json!({"role":"user","content":"Continue with the queued steering instructions."}),
        json!({"role":"assistant","content":" "}),
        json!({"role":"system","content":"hidden"}),
    ] {
        assert!(dialogue_entries(row, &mut results).is_empty());
    }
    assert!(question_entries(&call("ask_user"), &"x".repeat(16385)).is_none());
}

#[test]
fn journal_requires_matching_finished_calls_and_never_renders_untrusted_commands() {
    let id = question_id();
    let ask = call("ask_user_async");
    let mut journal = json!({
        "assistant":{"tool_calls":[ask,{"id":"s","function":{"name":"bad\nname","arguments":"not public"}}]},
        "calls":[{"id":"q","status":"finished","result":{"output":ack(&id)}},
            {"id":"s","status":"finished","result":{"output":"SKIPPED: private"}}]
    });
    let details = recovery_details(&journal);
    assert_eq!(details[0]["question"]["id"], id);
    assert_eq!(details[1], json!({"skipped":true}));
    journal["calls"][1]["result"]["_i_harness_outcome"] = json!("tool_finished");
    assert_eq!(recovery_details(&journal)[1], json!({}));
    journal["calls"][1]["result"]["_i_output_pending"] = json!(true);
    assert_eq!(
        recovery_details(&journal)[1],
        json!({"receipt_only":"tool_finished"})
    );
    journal["calls"][0]["id"] = json!("wrong");
    assert_eq!(recovery_details(&journal)[0], json!({}));
    for invalid in [
        ack("not-an-id"),
        ack(&id).replace("pending", "denied"),
        "ERROR".into(),
    ] {
        assert!(saved_async_question(&ask, &invalid).is_none());
    }
    assert!(interrupted_question(&journal).is_none());
    let pending = json!({"assistant":{"tool_calls":[call("ask_user")]},
        "calls":[{"id":"q","status":"waiting_user"}]});
    let prompt = interrupted_question(&pending).unwrap();
    assert!(
        prompt["content"]
            .as_str()
            .unwrap()
            .contains("No answer saved")
    );
    for (name, output, count) in [
        ("ask_user", "INTERRUPTED: waiting for the user", 1),
        ("ask_user", r#"{"answer":"Short"}"#, 2),
        ("ask_user_async", &ack(&id), 1),
    ] {
        let mut results = HashMap::from([("q".to_owned(), json!({"content":output}))]);
        let rows = dialogue_entries(
            json!({"role":"assistant","tool_calls":[call(name)]}),
            &mut results,
        );
        assert_eq!(rows.len(), count);
        assert!(
            matches!(rows.last(), Some(DialogueEntry::Message(m)) if m.text.contains("B. Scenic"))
        );
        assert!(results.is_empty());
    }
}

#[test]
fn restored_answers_are_displayed_in_submission_order_without_hiding_edits() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("session.json");
    let (a, b) = (question_id(), question_id());
    let mut other = call("ask_user_async");
    other["id"] = json!("other");
    other["function"]["arguments"] = json!(r#"{"question":"When?"}"#);
    let snapshot = json!({"workspace":tmp.path(),"version":1,"messages":[
        {"role":"assistant","tool_calls":[call("ask_user_async"),other]},
        {"role":"tool","tool_call_id":"q","content":ack(&a)},
        {"role":"tool","tool_call_id":"other","content":ack(&b)}
    ]});
    std::fs::write(&path, snapshot.to_string())?;
    let index = Index::shared(&path, Some(tmp.path()))?;
    let first = json!({"type":"question_skipped","question_id":b});
    let last = json!({"type":"question_answered","choice":1,"question_id":a});
    let draft = format!("{first}\n\n{last}");
    let ids = [a.clone(), b.clone()];
    assert!(reviewed_reply(&index, 3, &draft, &[])?.is_none());
    assert!(reviewed_reply(&index, 3, &draft, &ids[..1])?.is_none());
    assert_eq!(
        reviewed_reply(&index, 3, &draft, &ids)?.unwrap(),
        "↪ Re: When?\n  [Skipped]\n\n↪ Re: Route?\n  Short"
    );
    assert!(reviewed_reply(&index, 3, &format!("{draft}\n\nextra"), &ids)?.is_none());
    assert!(reviewed_reply(&index, 3, &format!("{last}\n\n{last}"), &ids)?.is_none());
    assert!(matched_reply(&index, 3, &draft, Some(&b), &[])?.is_none());
    Ok(())
}

#[test]
fn partial_replies_and_discarded_drafts_preserve_unrelated_historical_questions() -> Result<()> {
    use crate::steering;
    let dir = tempfile::tempdir()?;
    let session = dir.path().join("task.json");
    let inbox = dir.path().join("inbox.json");
    let first = uuid::Uuid::new_v4();
    let first_id = first.simple().to_string();
    let second_id = question_id();
    let mut snapshot = json!({"workspace":dir.path(),"version":1,"messages":[
        {"role":"user","content":"start"},
        {"role":"assistant","tool_calls":[call("ask_user_async")]},
        {"role":"tool","tool_call_id":"q","content":ack(&first_id)},
        {"role":"assistant","tool_calls":[call("ask_user_async")]},
        {"role":"tool","tool_call_id":"q","content":ack(&second_id)},
        {"role":"user","content":"new task"}
    ]});
    crate::state::atomic(&session, &snapshot)?;
    let index = Index::shared(&session, Some(dir.path()))?;
    assert!(turn_questions(&index, index.len())?.questions.is_empty());
    assert_eq!(review_questions(&index, index.len())?.questions.len(), 2);
    let answer = json!({"type":"question_answered","question_id":first_id,"choice":2});
    let skipped = json!({"type":"question_skipped","question_id":first_id});
    assert!(steering::hold_answer(&inbox, first, &json!({"question_id":first_id})).is_err());
    assert!(steering::hold_answer(&inbox, uuid::Uuid::new_v4(), &answer).is_err());
    steering::hold_answer(&inbox, first, &skipped)?;
    assert!(steering::hold_answer(&inbox, first, &answer).is_err());
    steering::reviewing(&inbox, std::slice::from_ref(&first_id))?;
    assert_eq!(steering::discard_reviewed(&inbox)?, 1);
    steering::hold_answer(&inbox, first, &answer)?;
    steering::reviewing(&inbox, std::slice::from_ref(&first_id))?;
    assert_eq!(steering::settle(&inbox, &session, false)?.len(), 1);
    assert!(!steering::has_pending(&inbox)?);
    let edited = json!({"type":"question_answered","question_id":first_id,"choice":1});
    assert_eq!(
        reviewed_reply(
            &index,
            index.len(),
            &edited.to_string(),
            std::slice::from_ref(&first_id)
        )?
        .unwrap(),
        "↪ Re: Route?\n  Short"
    );
    let (_, admission) = steering::begin_console_task(
        &inbox,
        false,
        None,
        Some((&session, &edited.to_string())),
        None,
        std::slice::from_ref(&first_id),
    )?;
    snapshot["messages"].as_array_mut().unwrap().extend([
        json!({"role":"user","_i_local_input":true,"_i_admission_id":admission,"_i_reviewed_inputs":[first_id],"content":edited.to_string()}),
        json!({"role":"user","_i_local_input":true,"content":json!({"type":"question_skipped","question_id":second_id}).to_string()}),
        json!({"role":"assistant","content":"done"}),
    ]);
    crate::state::atomic(&session, &snapshot)?;
    assert!(steering::settle(&inbox, &session, false)?.is_empty());
    let index = Index::shared(&session, Some(dir.path()))?;
    let pending = review_questions(&index, index.len())?;
    assert_eq!(pending.questions.len(), 1);
    assert_eq!(pending.questions[0]["id"], second_id);
    steering::start_turn(&inbox, false)?;
    assert!(steering::hold_answer(&inbox, first, &answer).is_err());
    steering::answer(&inbox, first, &answer, false)?;
    assert!(steering::has_interrupting(&inbox)?);
    Ok(())
}

#[test]
fn history_joins_the_ack_not_a_numeric_choice_or_another_turn() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("session.json");
    let id = question_id();
    let text = json!({"type":"question_answered","question_id":id,"choice":2}).to_string();
    let snapshot = json!({"workspace":tmp.path(),"version":1,"messages":[
        {"role":"user","content":"start"},
        {"role":"assistant","tool_calls":[call("ask_user_async")]},
        {"role":"tool","tool_call_id":"q","content":ack(&id)},
        {"role":"assistant","tool_calls":[{"id":"r","function":{"name":"read"}},{"function":{"name":"ask_user_async"}}]},
        {"role":"tool","tool_call_id":"r","content":"unrelated".repeat(120000)},
        {"role":"user","_i_local_input":true,"_steering_id":id,"content":text},
        {"role":"user","content":"next"},
        {"role":"assistant","content":"x".repeat(Index::DIALOGUE_PAGE_BYTES)}
    ]});
    std::fs::write(&path, snapshot.to_string())?;
    let index = Index::shared(&path, Some(tmp.path()))?;
    let pending = turn_questions(&index, 5)?;
    assert!(!pending.partial && pending.results == 2 && pending.questions.len() == 1);
    let ids = std::slice::from_ref(&id);
    assert_eq!(
        reviewed_reply(&index, 5, &text, ids)?.unwrap(),
        "↪ Re: Route?\n  Scenic"
    );
    assert_eq!(index.dialogue_row(5)?["content"], "↪ Re: Route?\n  Scenic");
    assert_eq!(index.read(5)?["content"], text);
    for bad in [
        "literal".into(),
        r#"{"question_id": "#.into(),
        text.replace("choice", "secret"),
        text.replace("question_answered", "question_skipped"),
        text.replace(&id, &question_id()),
    ] {
        assert!(reviewed_reply(&index, 5, &bad, ids)?.is_none());
    }
    assert!(
        matched_reply(&index, 5, &text, Some("wrong"), &[])
            .unwrap()
            .is_none()
    );
    assert!(turn_questions(&index, 6)?.questions.is_empty());
    assert!(reviewed_reply(&index, 7, &text, ids)?.is_none());
    assert!(turn_questions(&index, 8)?.partial);
    Ok(())
}
