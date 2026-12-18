use serde_json::Value;

/// Observers may suggest a transient request note, never alter a tool result.
pub trait Advisor: Send + Sync {
    fn observe(&mut self, name: &str, args: &str, result: &Value) -> Option<&'static str>;
}

#[derive(Default)]
pub struct RepeatedRead {
    recent_read: Option<(u64, u8)>,
    last_error: Option<u64>,
}
impl Advisor for RepeatedRead {
    fn observe(&mut self, name: &str, args: &str, result: &Value) -> Option<&'static str> {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let output = result["output"].as_str().unwrap_or_default();
        let failed_ranges = name == "read"
            && output.len() <= 64_000
            && output.contains("\"error\"")
            && serde_json::from_str::<Value>(output).is_ok_and(|page| {
                page["results"]
                    .as_array()
                    .is_some_and(|rows| rows.iter().any(|row| row["error"].is_string()))
            });
        if failed_ranges || output.starts_with("ERROR:") {
            self.recent_read = None;
            let mut signature = DefaultHasher::new();
            (name, output).hash(&mut signature);
            if args.len() <= 64_000
                && let Ok(parsed) = serde_json::from_str::<Value>(args)
            {
                parsed.hash(&mut signature);
            } else {
                args.hash(&mut signature);
            }
            let id = signature.finish();
            if failed_ranges {
                return (self.last_error.replace(id) == Some(id)).then_some(
                    " Repeated read errors. Keep successful ranges; check each error and correct only the failed ranges before retrying."
                );
            }
            return (self.last_error.replace(id) == Some(id)).then_some(
                " Identical tool call failed again. Check the error and schema, change the input or use a different approach; do not retry unchanged."
            );
        }
        self.last_error = None;
        if !matches!(
            name,
            "read" | "list" | "search" | "glob" | "read_tool_output"
        ) || output.is_empty()
        {
            self.recent_read = None;
            return None;
        }
        let mut hash = DefaultHasher::new();
        (name, args, output).hash(&mut hash);
        let id = hash.finish();
        let count = self
            .recent_read
            .filter(|(prior, _)| *prior == id)
            .map_or(1, |(_, n)| n.saturating_add(1));
        self.recent_read = Some((id, count));

        if count != 3 {
            return None;
        }
        if name == "read" {
            return Some(
                " Same range returned the same content three times. Reuse it. If tracking changes, use since:\"track\" on the range and pass its returned version as since on later reads.",
            );
        }
        Some(" Same read and result three times in a row.")
    }
}

#[test]
fn repeated_partial_read_errors_do_not_recommend_reusing_missing_content() {
    let mut observer = RepeatedRead::default();
    let result =
        serde_json::json!({"output":r#"{"results":[{"content":"ok"},{"error":"missing"}]}"#});
    assert!(
        observer
            .observe("read", r#"{"files":[],"max_bytes":1024}"#, &result)
            .is_none()
    );
    let args = r#"{ "max_bytes":1024, "files":[] }"#;
    assert!(
        observer
            .observe("read", args, &result)
            .unwrap()
            .contains("failed ranges")
    );
    assert!(
        !observer
            .observe("read", args, &result)
            .unwrap_or("")
            .contains("Same range")
    );
    let ok = serde_json::json!({"output":r#"{"results":[{"content":"error"}]}"#});
    assert!(observer.observe("read", args, &ok).is_none());
    assert!(observer.observe("read", args, &result).is_none());
}

#[test]
fn repeated_error_requires_identical_inputs_and_output() {
    let mut observer = RepeatedRead::default();
    let error = serde_json::json!({"output":"ERROR: invalid"});
    assert!(observer.observe("edit", "a", &error).is_none());
    assert!(observer.observe("edit", "b", &error).is_none());
    assert!(
        observer
            .observe("edit", "b", &error)
            .unwrap()
            .contains("change the input")
    );
    assert!(
        observer
            .observe("edit", "b", &serde_json::json!({"output":"ok"}))
            .is_none()
    );
    assert!(observer.observe("edit", "b", &error).is_none());
}
