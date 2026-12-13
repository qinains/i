use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

pub const TOOL: &str = "ask_user";

pub fn schema() -> Value {
    json!({"type":"function","function":{"name":TOOL,
        "description":"When a decision or missing information requires the user, call this instead of ending with a question. Give 2-6 alternatives (recommended first), or omit options for free text. Wait for the reply before dependent actions. Never request secrets or tool authorization.",
        "parameters":{"type":"object","properties":{"question":{"type":"string","maxLength":240},
            "options":{"type":"array","maxItems":6,"items":{"type":"string","maxLength":120}}},
            "required":["question"],"additionalProperties":false}}})
}

pub fn validate(args: &Value) -> Result<Value> {
    fn label(value: &Value, limit: usize) -> Result<&str> {
        let text = value.as_str().context("expected question text")?.trim();
        ensure!(
            !text.is_empty()
                && text.chars().count() <= limit
                && !text.chars().any(char::is_control),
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

pub fn answer(spec: &Value, response: &Value) -> Result<Value> {
    if let Some(index) = response["choice"]
        .as_u64()
        .and_then(|n| usize::try_from(n).ok())
    {
        let option = spec["options"]
            .get(index)
            .and_then(Value::as_str)
            .context("invalid choice")?;
        if response.get("text").is_none() {
            return Ok(json!({"choice":index+1,"answer":option}));
        }
        let text = answer(spec, &json!({"text":response["text"]}))?;
        return Ok(json!({"choice":index+1,"answer":option,"supplement":text["answer"]}));
    }
    let text = response["text"].as_str().context("missing answer")?.trim();
    ensure!(
        !text.is_empty() && text.len() <= 2048 && !text.chars().any(char::is_control),
        "invalid custom answer"
    );
    Ok(json!({"answer":text}))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn checks_choices_and_preserves_custom_text() {
        let open = validate(&json!({"question":"Which folder?"})).unwrap();
        assert_eq!(
            answer(&open, &json!({"text":"src"})).unwrap()["answer"],
            "src"
        );
        assert!(answer(&open, &json!({"choice":0})).is_err());
        let spec = validate(&json!({"question":"选哪个？","options":["甲","乙"]})).unwrap();
        assert_eq!(
            answer(&spec, &json!({"choice":1,"text":"原因"})).unwrap()["supplement"],
            "原因"
        );
        assert_eq!(answer(&spec, &json!({"choice":1})).unwrap()["answer"], "乙");
        assert_eq!(
            answer(&spec, &json!({"text":"其他"})).unwrap()["answer"],
            "其他"
        );
        assert!(answer(&spec, &json!({"choice":2})).is_err());
        assert!(validate(&json!({"question":"bad\u{1b}","options":["a","b"]})).is_err());
    }
}
