use serde_json::Value;

/// Observers may suggest a transient request note, never alter a tool result.
pub trait Advisor: Send + Sync {
    fn observe(&mut self, name: &str, args: &str, result: &Value) -> Option<&'static str>;
}

#[derive(Default)]
pub struct RepeatedRead {
    recent_read: Option<(u64, u8)>,
}
impl Advisor for RepeatedRead {
    fn observe(&mut self, name: &str, args: &str, result: &Value) -> Option<&'static str> {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let output = result["output"].as_str().unwrap_or_default();
        if !matches!(
            name,
            "read" | "list" | "search" | "glob" | "read_tool_output"
        ) || output.is_empty()
            || output.starts_with("ERROR:")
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

        (count == 3).then_some(" Same read and result three times in a row.")
    }
}
