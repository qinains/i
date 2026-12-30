use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

pub const TOOL: &str = "ask_user";
pub const ASYNC_TOOL: &str = "ask_user_async";

pub fn async_schema() -> Value {
    let mut tool = schema();
    tool["function"]["name"] = json!(ASYNC_TOOL);
    tool["function"]["description"] = json!(
        "Ask while doing independent work. Returns a pending ID, NOT an answer or approval. kind=decision (default): continue independent reads only; wait before any dependent work, changes or completion. blocking: wait before any more work. optional: a nonessential preference only, never blocks completion. Replies arrive as user messages. Never assume a default or request secrets or authorization. When independent work runs out stop calling tools; the host handles waiting."
    );
    tool["function"]["parameters"]["properties"]["kind"] =
        json!({"type":"string","enum":["optional","decision","blocking"]});
    tool
}

pub fn schema() -> Value {
    json!({"type":"function","function":{"name":TOOL,
        "description":"When a decision or missing information requires the user, call this instead of ending with a question. Give 2-6 alternatives (recommended first), or omit options for free text. Wait for the reply before dependent actions. Never request secrets or tool authorization.",
        "parameters":{"type":"object","properties":{"question":{"type":"string","maxLength":240},
            "options":{"type":"array","maxItems":6,"items":{"type":"string","maxLength":120}}},
            "required":["question"],"additionalProperties":false}}})
}

pub use i_protocol::question::{Kind, kind, validate, validate_async};

/// Only trusted built-ins; hosts must also reject plugin overrides and rewrites.
pub fn can_run_while_deciding(name: &str) -> bool {
    matches!(
        name,
        "read" | "view_image" | "list" | "search" | "glob" | "get_goal" | ASYNC_TOOL
    )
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
