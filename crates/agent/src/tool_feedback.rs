use serde_json::{Value, json};

// Diagnostic only: never rewrite, dispatch or retry a call here.
pub fn tool_failure<'a>(
    error: &anyhow::Error,
    name: &str,
    raw: &str,
    schemas: impl Iterator<Item = &'a Value>,
) -> Value {
    classified_tool_failure(error, name, raw, schemas).0
}

pub fn classified_tool_failure<'a>(
    error: &anyhow::Error,
    name: &str,
    raw: &str,
    schemas: impl Iterator<Item = &'a Value>,
) -> (Value, bool) {
    let mut invalid_arguments = false;
    let mut output = format!("ERROR: {error:#}");
    if error.downcast_ref::<crate::blockers::Kind>().is_none()
        && error.downcast_ref::<std::io::Error>().is_none()
        && let Some(tool) = schemas.map(|s| &s["function"]).find(|f| f["name"] == name)
    {
        let args = serde_json::from_str::<Value>(raw).unwrap_or_default();
        let schema = &tool["parameters"];
        let issue = problem(schema, &args);
        let hint = match name {
            "shell" if issue.is_some() => {
                r#"Example: {"command":"pwd"}. Pass the intended command as one string."#
            }
            "context_history" => history_hint(&args),
            "read_tool_output" => {
                r#"Use a returned output id: {"id":"<id>","offset":0,"limit":1024} or {"ranges":[{"id":"<id>","tail":true}]}."#
            }
            "runtime_status" => r#"Use {} or {"meter":true}."#,
            _ => "",
        };
        if let Some(issue) = issue {
            invalid_arguments = true;
            if !output.contains(&issue) {
                output.push_str(&format!("\n{name}: {issue}."));
            }
            if (hint.is_empty() || name == "shell")
                && let Some(props) = schema["properties"].as_object()
            {
                let signature = props
                    .iter()
                    .take(12)
                    .map(|(key, s)| {
                        let optional = if required(schema, key) { "" } else { "?" };
                        format!("{key}{optional}:{}", s["type"].as_str().unwrap_or("value"))
                    })
                    .collect::<Vec<_>>()
                    .join(", ");
                output.push_str(&format!(
                    " Fields (? optional): {}",
                    i_protocol::clip(&signature, 220)
                ));
            }
        }
        if !hint.is_empty() && !matches!(error.to_string().as_str(), "cancelled" | "interrupted") {
            output.push('\n');
            output.push_str(hint);
        }
    }
    (json!({"output":output}), invalid_arguments)
}

fn required(schema: &Value, key: &str) -> bool {
    schema["required"]
        .as_array()
        .is_some_and(|a| a.iter().any(|k| k == key))
}

fn problem(schema: &Value, args: &Value) -> Option<String> {
    if !args.is_object() {
        return Some("expected one JSON object, not a string or array".into());
    }
    check(schema, args, "$", 0)
}

fn check(s: &Value, v: &Value, path: &str, depth: usize) -> Option<String> {
    if depth > 32 {
        return Some("argument nesting exceeds 32 levels".into());
    }
    let kind = s["type"].as_str().unwrap_or("");
    let valid = match kind {
        "string" => v.is_string(),
        "integer" => v.is_i64() || v.is_u64(),
        "number" => v.is_number(),
        "object" => v.is_object(),
        "array" => v.is_array(),
        "boolean" => v.is_boolean(),
        _ => true,
    };
    if !valid {
        return Some(format!("{path} must be {kind}"));
    }
    if let Some(values) = s["enum"].as_array()
        && !values.contains(v)
    {
        return Some(format!(
            "{path} must be one of {}",
            i_protocol::clip(&s["enum"].to_string(), 180)
        ));
    }
    let bounds = |n: f64, min: &str, max: &str| {
        if s[min].as_f64().is_some_and(|m| n < m) {
            Some(format!("{path} minimum is {} ({min})", s[min]))
        } else if s[max].as_f64().is_some_and(|m| n > m) {
            Some(format!("{path} maximum is {} ({max})", s[max]))
        } else {
            None
        }
    };
    if let Some(n) = v.as_f64() {
        return bounds(n, "minimum", "maximum");
    }
    if let Some(text) = v.as_str() {
        return bounds(text.chars().count() as f64, "minLength", "maxLength");
    }
    if let Some(items) = v.as_array() {
        if let Some(issue) = bounds(items.len() as f64, "minItems", "maxItems") {
            return Some(issue);
        }
        if s["items"].is_object() {
            return items.iter().enumerate().find_map(|(i, item)| {
                check(&s["items"], item, &format!("{path}[{i}]"), depth + 1)
            });
        }
    }
    if let Some(fields) = v.as_object()
        && let Some(props) = s["properties"].as_object()
    {
        for (key, child) in props {
            if let Some(value) = fields.get(key) {
                if let Some(issue) = check(child, value, &format!("{path}.{key}"), depth + 1) {
                    return Some(issue);
                }
            } else if required(s, key) {
                return Some(format!("missing required field {path}.{key}"));
            }
        }
        if s["additionalProperties"] == false && fields.keys().any(|k| !props.contains_key(k)) {
            return Some(format!(
                "{path}: remove unsupported fields; allowed: {}",
                i_protocol::clip(&props.keys().cloned().collect::<Vec<_>>().join(", "), 180)
            ));
        }
    }
    None
}

#[cfg(any(not(target_arch = "wasm32"), feature = "wasm"))]
impl crate::harness::Run {
    pub fn preflight<'a>(
        &mut self,
        name: &str,
        args: &Value,
        schemas: impl Iterator<Item = &'a Value>,
    ) -> anyhow::Result<()> {
        use std::hash::{Hash, Hasher};
        let Some(tool) = schemas.map(|s| &s["function"]).find(|f| f["name"] == name) else {
            return Ok(());
        };
        let issue = problem(&tool["parameters"], args).or_else(|| match name {
            "runtime_status" if args["meter"] == true && args["file_tools"] == true => {
                Some("meter and file_tools are mutually exclusive".into())
            }
            "read_tool_output" if args.get("ranges").is_some() && args.as_object()?.len() != 1 => {
                Some("ranges must be the only field".into())
            }
            "read_tool_output"
                if args["ranges"].as_array().map_or_else(
                    || conflicting_offset(args),
                    |rows| rows.iter().any(conflicting_offset),
                ) =>
            {
                Some("tail:true replaces offset".into())
            }
            "context_history"
                if args["action"] == "fold"
                    && (args.get("start").is_some() || args.get("end").is_some()) =>
            {
                Some(
                    "fold accepts a batch, not a range; use list_attempts before fold_attempt"
                        .into(),
                )
            }
            _ => None,
        });
        if let Some(issue) = issue {
            let mut hash = std::collections::hash_map::DefaultHasher::new();
            (name, &issue).hash(&mut hash);
            let id = hash.finish();
            let repeated = self.last_invalid.replace(id) == Some(id);
            anyhow::bail!(
                "{}: {issue}",
                if repeated {
                    "Same invalid call pattern again; not executed. Fix the indicated field or type, not just its value. Rebuild from required fields only before adding optional ones"
                } else {
                    "Invalid arguments; tool not executed"
                }
            );
        }
        self.last_invalid = None;
        Ok(())
    }
}
fn conflicting_offset(v: &Value) -> bool {
    v["tail"] == true && v.get("offset").is_some()
}

fn history_hint(args: &Value) -> &'static str {
    match args["action"].as_str().unwrap_or("") {
        "edit" => {
            r#"Use read to verify original indexes. Example: {"action":"edit","end":3,"items":[{"index":1},{"text":"summary"}]}. Replace example values; preserve the latest user request and whole tool pairs. Omit format for indexes."#
        }
        "reset_edit" => r#"Use {"action":"reset_edit"} without additional fields."#,
        "fold" | "unfold" => {
            r#"Use {"action":"list","limit":4} first. Example: {"action":"fold","batch":2,"note":"Tests passed"}. Replace 2 with a listed batch and use real findings. For unfold omit note."#
        }
        "fold_attempt" | "unfold_attempt" | "list_attempts" => {
            r#"Use {"action":"list_attempts"} first. fold_attempt needs the listed start, exclusive end, note and evidence indexes; unfold_attempt needs only action and start."#
        }
        "batch" => {
            r#"Preview first: {"action":"batch","preview":true,"operations":[{"action":"fold","batch":2,"note":"summary"}]}. Substitute actual batch and findings."#
        }
        "fold_image" | "unfold_image" | "list_images" => {
            r#"Use {"action":"list_images"} then the returned id, e.g. {"action":"unfold_image","id":"<id>"}."#
        }
        "read" | "fold_reply" | "unfold_reply" => {
            r#"Use the original message index, e.g. {"action":"read","index":3}. Reply folds take only action and index."#
        }
        "search" => r#"Example: {"action":"search","query":"build","role":"tool","start":0}."#,
        "outputs" | "search_outputs" => {
            r#"Use {"action":"outputs"} then {"action":"search_outputs","id":"<id>","query":"build"}."#
        }
        "sizes" => r#"Use {"action":"sizes","start":0}."#,
        _ => r#"Example: {"action":"list","start":0,"limit":4}. Continue with start=next_start."#,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn preflight_rejects_nested_and_conflicting_inputs_and_detects_repeats() {
        let mut run = crate::harness::Run::default();
        let schemas = crate::harness::schemas();
        let mut test = |v: &Value| run.preflight("read_tool_output", v, schemas.iter());
        let bad = json!({"ranges":[{"id":"a","limit":1}]});
        let other = json!({"ranges":[{"id":"another","limit":2}]});
        assert!(
            test(&bad)
                .unwrap_err()
                .to_string()
                .contains("$.ranges[0].limit")
        );
        assert!(test(&bad).unwrap_err().to_string().contains("Same invalid"));
        assert!(
            test(&other)
                .unwrap_err()
                .to_string()
                .contains("required fields only")
        );
        assert!(test(&json!({"id":"a","tail":true,"offset":1})).is_err());
        assert!(test(&json!({"ranges":[{"id":"a","tail":true}]})).is_ok());
        assert!(!test(&bad).unwrap_err().to_string().contains("Same invalid"));
    }
    #[test]
    fn feedback_uses_disclosed_schema_without_echoing_values() {
        let schema = json!({"function":{"name":"shell","parameters":{"required":["command"],"properties":{"command":{"type":"string"}}}}});
        let error = anyhow::anyhow!("invalid arguments");
        for raw in [r#"{"cmd":"SECRET"}"#, r#"{"command":["SECRET"]}"#, "{"] {
            let (result, invalid) =
                classified_tool_failure(&error, "shell", raw, std::iter::once(&schema));
            assert!(invalid);
            let text = result["output"].as_str().unwrap();
            assert!(
                text.starts_with("ERROR: invalid arguments")
                    && text.contains("command:string")
                    && !text.contains("SECRET")
            );
        }
        let denied = anyhow::Error::new(crate::blockers::Kind::PolicyDenied);
        assert_eq!(
            tool_failure(&denied, "shell", "{}", std::iter::once(&schema))["output"],
            format!("ERROR: {denied}")
        );
    }
    #[test]
    fn history_explains_bound_and_example() {
        let result = tool_failure(
            &anyhow::anyhow!("invalid limit"),
            "context_history",
            r#"{"action":"list","limit":99}"#,
            crate::harness::schemas().iter(),
        );
        let text = result["output"].as_str().unwrap();
        assert!(text.contains("maximum is 8") && text.contains(r#""limit":4"#));
    }
}
