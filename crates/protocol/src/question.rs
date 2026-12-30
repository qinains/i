use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Optional,
    Decision,
    Blocking,
}

/// Existing asynchronous questions require an answer before side effects.
pub fn kind(spec: &Value) -> Kind {
    match spec["kind"].as_str() {
        Some("optional") => Kind::Optional,
        Some("blocking") => Kind::Blocking,
        _ => Kind::Decision,
    }
}

pub fn validate_async(args: &Value) -> Result<Value> {
    let mut args = args.clone();
    let kind = args
        .as_object_mut()
        .context("invalid question")?
        .remove("kind");
    let mut spec = validate(&args)?;
    if let Some(kind) = kind {
        ensure!(
            matches!(kind.as_str(), Some("optional" | "decision" | "blocking")),
            "invalid question kind"
        );
        spec["kind"] = kind;
    }
    Ok(spec)
}

#[test]
fn async_kinds_are_explicit_and_never_relax_sync_validation() -> Result<()> {
    let legacy = json!({"question":"Now?"});
    assert_eq!(kind(&validate_async(&legacy)?), Kind::Decision);
    for (name, expected) in [
        ("optional", Kind::Optional),
        ("decision", Kind::Decision),
        ("blocking", Kind::Blocking),
    ] {
        let args = json!({"question":"Now?", "kind":name});
        assert_eq!(kind(&validate_async(&args)?), expected);
        assert!(validate(&args).is_err());
    }
    for invalid in [
        json!(false),
        json!({"question":"Now?", "kind":null}),
        json!({"question":"Now?", "kind":"required"}),
        json!({"kind":"optional","unexpected":true}),
    ] {
        assert!(validate_async(&invalid).is_err());
    }
    Ok(())
}

pub fn display_safe(text: &str) -> bool {
    !text.chars().any(|c| {
        c.is_control() || matches!(c, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
    })
}

pub fn validate(args: &Value) -> Result<Value> {
    fn label(value: &Value, limit: usize) -> Result<&str> {
        let text = value.as_str().context("expected question text")?.trim();
        ensure!(
            !text.is_empty() && text.chars().count() <= limit && display_safe(text),
            "invalid question text"
        );
        Ok(text)
    }
    ensure!(
        args.as_object().is_some_and(|x| x
            .keys()
            .all(|k| matches!(k.as_str(), "question" | "options"))),
        "invalid question"
    );
    let question = label(&args["question"], 240)?;
    let options = match args.get("options") {
        None => &[][..],
        Some(value) => value.as_array().context("invalid options")?.as_slice(),
    };
    ensure!(
        options.is_empty() || (2..=6).contains(&options.len()),
        "expected free text or 2 to 6 choices"
    );
    let mut normalized = Vec::new();
    for option in options {
        let option = label(option, 120)?;
        ensure!(!normalized.contains(&option), "duplicate choices");
        normalized.push(option);
    }
    Ok(json!({"question":question,"options":normalized}))
}

#[test]
fn live_and_recovered_questions_share_the_same_text_and_choice_limits() -> Result<()> {
    let question = "a".repeat(240);
    let option = "b".repeat(120);
    assert_eq!(
        validate(&json!({"question": " details? "}))?,
        json!({"question":"details?","options":[]})
    );
    assert_eq!(
        validate(&json!({"question":question,"options":[" one ",option,"3","4","5","6"]}))?,
        json!({"question":question,"options":["one",option,"3","4","5","6"]})
    );
    for args in [
        json!(null),
        json!({}),
        json!({"question":"x","answer":"1"}),
        json!({"question":" "}),
        json!({"question":"a\nb"}),
        json!({"question":"x","options":["1","abc\u{202e}def"]}),
        json!({"question":"a".repeat(241)}),
        json!({"question":"x","options":false}),
        json!({"question":"x","options":["1"]}),
        json!({"question":"x","options":["1","2","3","4","5","6","7"]}),
        json!({"question":"x","options":["1"," 1"]}),
        json!({"question":"x","options":["1",null]}),
        json!({"question":"x","options":["1","b".repeat(121)]}),
    ] {
        assert!(validate(&args).is_err(), "{args}");
    }
    Ok(())
}
