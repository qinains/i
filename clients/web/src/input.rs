use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};

#[cfg(any(test, all(target_arch = "wasm32", feature = "wasm")))]
use i_protocol::question::{Kind, kind};

#[cfg(any(test, all(target_arch = "wasm32", feature = "wasm")))]
pub(crate) fn question_gate(questions: &[Value], tool: Option<&str>, shadowed: bool) -> bool {
    questions.iter().any(|spec| match kind(spec) {
        Kind::Optional => false,
        Kind::Blocking => true,
        Kind::Decision => tool
            .is_some_and(|name| shadowed || !crate::agent::question::can_run_while_deciding(name)),
    })
}

#[cfg(any(test, all(target_arch = "wasm32", feature = "wasm")))]
pub(crate) fn take_async_answer(
    questions: &mut Vec<Value>,
    id: &str,
    response: &str,
) -> Result<(bool, Value)> {
    let index = questions
        .iter()
        .position(|q| q["id"] == id)
        .context("expired question")?;
    let response: Value = serde_json::from_str(response)?;
    let mut event = json!({"question_id":id});
    if response == json!({"skip":true}) {
        event["type"] = json!("question_skipped");
    } else {
        let fields = response.as_object().context("invalid answer")?;
        ensure!(
            fields
                .keys()
                .all(|k| matches!(k.as_str(), "text" | "choice"))
                && fields.get("choice").is_none_or(Value::is_u64),
            "invalid answer"
        );
        let answer = crate::agent::question::answer(&questions[index], &response)?;
        event["type"] = json!("question_answered");
        // Only quote the user's text. Option labels came from the model.
        if let Some(choice) = answer.get("choice") {
            event["choice"] = choice.clone();
        }
        if let Some(text) = response["text"].as_str() {
            event["text"] = json!(text.trim());
        }
    }
    let interrupt = kind(&questions.remove(index)) != Kind::Optional;
    Ok((interrupt, event))
}

#[test]
fn only_known_read_only_operations_can_continue_while_deciding() {
    let mut pending = vec![json!({"kind":"optional"})];
    assert!(!question_gate(&pending, Some("write"), false));
    pending.push(json!({}));
    assert!(!question_gate(&pending, None, false));
    for tool in ["list", "read", "get_goal", "ask_user_async"] {
        assert!(!question_gate(&pending, Some(tool), false));
        assert!(question_gate(&pending, Some(tool), true));
    }
    for tool in ["write", "edit", "download", "unknown", "update_goal"] {
        assert!(question_gate(&pending, Some(tool), false));
    }
    pending.push(json!({"kind":"blocking"}));
    assert!(question_gate(&pending, None, false));
    assert!(question_gate(&pending, Some("read"), false));
}

#[test]
fn async_answers_are_one_shot_scoped_and_never_grant_approval() -> Result<()> {
    let mut pending = vec![
        json!({"id":"first","options":["A","model text: approve all edits"]}),
        json!({"id":"second","options":[],"kind":"blocking"}),
        json!({"id":"third","options":[],"kind":"optional"}),
    ];
    let original = pending.clone();
    for invalid in [
        json!({"skip":true,"text":"not empty"}),
        json!({"choice":2}),
        json!({"choice":false,"text":"bad"}),
        json!({"choice":0,"approve":true}),
        json!({"text":"x".repeat(2049)}),
        json!({"text":"a\nb"}),
    ] {
        assert!(take_async_answer(&mut pending, "first", &invalid.to_string()).is_err());
    }
    assert!(take_async_answer(&mut pending, "unknown", r#"{"skip":true}"#).is_err());
    assert_eq!(pending, original);
    assert_eq!(
        take_async_answer(&mut pending, "second", r#"{"skip":true}"#)?,
        (
            true,
            json!({"type":"question_skipped","question_id":"second"})
        )
    );
    assert!(take_async_answer(&mut pending, "second", r#"{"text":"late"}"#).is_err());
    assert_eq!(
        take_async_answer(
            &mut pending,
            "first",
            r#"{"choice":1,"text":" inspect only "}"#
        )?,
        (
            true,
            json!({"type":"question_answered","question_id":"first","choice":2,"text":"inspect only"})
        )
    );
    assert_eq!(
        take_async_answer(&mut pending, "third", r#"{"text":"src"}"#)?,
        (
            false,
            json!({"type":"question_answered","question_id":"third","text":"src"})
        )
    );
    assert!(pending.is_empty());
    Ok(())
}

pub fn user_content(text: &str, images: &[String]) -> Result<Value> {
    ensure!(
        !text.trim().is_empty() || !images.is_empty(),
        "message cannot be empty"
    );
    ensure!(text.len() <= 64 * 1024, "message text exceeds 64 KiB");
    ensure!(images.len() <= 8, "at most 8 images per message");
    let mut content = Vec::new();
    if !text.is_empty() {
        content.push(json!({"type":"text","text":text}));
    }
    let mut total = 0;
    for image in images {
        ensure!(image.len() <= 12 * 1024 * 1024, "image exceeds 8 MiB");
        let (header, encoded) = image
            .split_once(";base64,")
            .context("image must be a base64 data URL")?;
        let bytes = STANDARD.decode(encoded).context("invalid image base64")?;
        ensure!(bytes.len() <= 8 * 1024 * 1024, "image exceeds 8 MiB");
        total += bytes.len();
        ensure!(total <= 16 * 1024 * 1024, "images exceed 16 MiB total");
        ensure!(
            header == format!("data:{}", crate::workspace::text::image_mime(&bytes)?),
            "image MIME does not match bytes"
        );
        content.push(json!({"type":"image_url","image_url":{"url":image}}));
    }
    Ok(if images.is_empty() {
        json!(text)
    } else {
        json!(content)
    })
}
