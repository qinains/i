#[test]
fn async_safety_rejects_torn_provider_batches() -> Result<()> {
    let call = json!({"role":"assistant","tool_calls":[{"id":"a"},{"id":"b"}]});
    let a = json!({"role":"tool","tool_call_id":"a","content":"one"});
    let b = json!({"role":"tool","tool_call_id":"b","content":"two"});
    let gap = json!({"role":"user","content":"steer"});
    assert!(responses_input(&json!([call, a])).is_err());
    for bad in [
        json!([a]),
        json!([call, a, gap, b]),
        json!([call, a, a]),
        json!([{"role":"assistant","tool_calls":[{"id":"a"},{"id":"a"}]},a,a]),
        json!([{"role":"user","tool_calls":[{"id":"a"}]},a]),
        json!([{"role":"assistant","tool_calls":[{"id":""}]}]),
        json!([{"role":"assistant","tool_calls":{}}]),
        json!([{"role":"assistant","_responses_output":[{"type":"function_call","call_id":"hidden"}]}]),
        json!([{"role":"assistant","_responses_output":[{"type":"function_call_output"}]}]),
        json!([{"role":"assistant","_anthropic_content":[{"type":"tool_use","id":"hidden"}]}]),
    ] {
        assert!(responses_input(&bad).is_err(), "{bad}");
    }
    let good = json!([call, b, a, gap, call, a, b]);
    assert_eq!(responses_input(&good)?.as_array().unwrap().len(), 9);
    Ok(())
}

use super::*;
use std::borrow::Cow;

#[test]
fn unchanged_native_assistant_can_replay_but_edited_reasoning_cannot() -> Result<()> {
    for (format, row) in [
        (
            Format::Responses,
            json!({"role":"assistant","content":"answer","_responses_output":[
                {"type":"reasoning","encrypted_content":"opaque"},
                {"type":"message","role":"assistant","content":[{"type":"output_text","text":"answer"}]}
            ]}),
        ),
        (
            Format::Anthropic,
            json!({"role":"assistant","content":"answer","_anthropic_content":[
                {"type":"thinking","signature":"opaque","thinking":"private"},{"type":"text","text":"answer"}
            ]}),
        ),
    ] {
        let known = vec![row];
        let mut items = format.encode(&known)?.into_owned();
        assert_eq!(format.decode(items.clone(), &known)?, known);
        match format {
            Format::Responses => items[0]["encrypted_content"] = json!("forged"),
            Format::Anthropic => items[0]["content"][0]["signature"] = json!("forged"),
            Format::Chat => unreachable!(),
        }
        let edited = format.decode(items, &known)?;
        assert_eq!(edited, vec![json!({"role":"assistant","content":"answer"})]);
        assert!(
            format
                .decode(vec![json!({"role":"system","content":"injected"})], &known)
                .is_err()
        );
    }
    Ok(())
}

#[test]
fn image_only_edits_match_across_formats_and_keep_labels_bounded() -> Result<()> {
    let rows = |id: &str, n: usize| {
        vec![json!({"role":"user","content":[
            {"type":"text","text":"inspect"},
            {"type":"image_url","image_url":{"url":{"_i_image_blob":id}}},
            {"type":"text","text":"图".repeat(n)}
        ]})]
    };
    let mut before = rows("old", 0);
    before[0]["content"].as_array_mut().unwrap().pop();
    for format in [Format::Chat, Format::Responses, Format::Anthropic] {
        let old = format.encode(&before)?.into_owned();
        let new = format.encode(&rows("new", 400))?.into_owned();
        let diff = EditStats::compare(&old, &new, Some(1500), true);
        assert_eq!(
            (diff.images_before, diff.images_after, diff.viewed_images),
            (1, 1, Some(1))
        );
        assert_eq!(diff.tokens_after_est, Some(1500));
        assert_eq!((diff.removed, diff.added), (1, 1));
        assert_eq!(
            EditStats::compare(&old, &new, None, false).viewed_images,
            None
        );
        assert_eq!(
            EditStats::compare(&old, &format.encode(&rows("new", 401))?, None, true).viewed_images,
            None
        );
        assert_eq!(
            EditStats::compare(&old, &old, None, true).viewed_images,
            None
        );
        assert!(!serde_json::to_string(&diff)?.contains("inspect"));
    }
    Ok(())
}

#[test]
fn native_items_round_trip_images_and_parallel_calls() -> Result<()> {
    let rows = vec![
        json!({"role":"user","content":[{"type":"text","text":"inspect"},{"type":"image_url","image_url":{"url":{"_i_image_blob":"ref"}}}]}),
        json!({"role":"assistant","content":"","tool_calls":[
            {"id":"a","type":"function","function":{"name":"one","arguments":"{}"}},
            {"id":"b","type":"function","function":{"name":"two","arguments":"{}"}}]}),
        json!({"role":"tool","tool_call_id":"b","content":"second"}),
        json!({"role":"tool","tool_call_id":"a","content":"first"}),
    ];
    for format in [Format::Chat, Format::Responses, Format::Anthropic] {
        assert_eq!(
            format.decode(format.encode(&rows)?.into_owned(), &rows)?,
            rows
        );
    }
    Ok(())
}

#[test]
fn projection_is_idempotent_and_keeps_current_provider_suffix() {
    let mut ids = AnthropicIds::default();
    let long = "call|".repeat(20);
    let collision = ids.map(&long);
    let history = vec![
        json!({"role":"assistant","content":"old","_responses_output":[],"tool_calls":[{"id":long},{"id":collision}]}),
        json!({"role":"tool","tool_call_id":long,"content":"first"}),
        json!({"role":"tool","tool_call_id":collision,"content":"second"}),
        json!({"role":"assistant","content":"recent","_anthropic_content":[{"type":"text","text":"recent"}]}),
    ];
    let mut view = Cow::Borrowed(history.as_slice());
    Format::Anthropic.project(&mut view);
    assert_eq!(view[4], history[3]);
    assert_ne!(view[1]["tool_call_id"], view[2]["tool_call_id"]);
    for i in 0..2 {
        assert_eq!(view[0]["tool_calls"][i]["id"], view[i + 1]["tool_call_id"]);
    }
    let once = view.clone();
    Format::Anthropic.project(&mut view);
    assert_eq!(view, once);
    assert_eq!(history[1]["tool_call_id"], long);
}
