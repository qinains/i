//! Host-owned policy for structured tool arguments; not a shell or SQL parser.
use anyhow::{Result, ensure};
use serde::Deserialize;
use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ToolPolicy {
    require_confirmation: Vec<Rule>,
    deny: Vec<Rule>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Rule {
    tool: String,
    #[serde(default)]
    when: BTreeMap<String, Value>,
}

impl Rule {
    fn matches(&self, tool: &str, args: &Value) -> bool {
        self.tool == tool
            && self
                .when
                .iter()
                .all(|(key, value)| args.get(key) == Some(value))
    }

    fn valid(&self) -> bool {
        (1..=128).contains(&self.tool.len())
            && self
                .tool
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
            && self.when.len() <= 16
            && self.when.iter().all(|(key, value)| {
                !key.is_empty()
                    && key.len() <= 128
                    && !key.chars().any(char::is_control)
                    && (value.is_number()
                        || value.is_boolean()
                        || value.as_str().is_some_and(|text| text.len() <= 256))
            })
    }
}

impl ToolPolicy {
    /// Also compare structured file rules against resolved targets. A caller
    /// can supply another spelling of the same workspace path under allow-all.
    pub fn file_aliases(
        &self,
        tool: &str,
        args: &Value,
        paths: &[&std::path::Path],
    ) -> Result<bool> {
        let matches = |rule: &Rule| {
            rule.tool == tool
                && rule
                    .when
                    .get("path")
                    .and_then(Value::as_str)
                    .is_some_and(|p| paths.contains(&std::path::Path::new(p)))
                && rule
                    .when
                    .iter()
                    .all(|(k, v)| k == "path" || args.get(k) == Some(v))
        };
        ensure!(
            !self.deny.iter().any(matches),
            "file target denied by host policy"
        );
        Ok(self.require_confirmation.iter().any(matches))
    }

    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.require_confirmation.len() + self.deny.len() <= 128,
            "too many tool policy rules"
        );
        ensure!(
            self.require_confirmation
                .iter()
                .chain(self.deny.iter())
                .all(Rule::valid),
            "invalid tool policy rule"
        );
        Ok(())
    }

    pub fn requires_confirmation(&self, tool: &str, args: &Value) -> bool {
        tool == "shell" || self.explicitly_requires_confirmation(tool, args)
    }

    pub fn explicitly_requires_confirmation(&self, tool: &str, args: &Value) -> bool {
        self.require_confirmation
            .iter()
            .any(|rule| rule.matches(tool, args))
    }

    pub fn denies(&self, tool: &str, args: &Value) -> bool {
        self.deny.iter().any(|rule| rule.matches(tool, args))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn file_aliases_check_only_matching_rules() {
        let policy: ToolPolicy = serde_json::from_value(json!({
            "require_confirmation":[{"tool":"edit","when":{"path":"note"}}],
            "deny":[{"tool":"write","when":{"path":"note","content":"bad"}}]
        }))
        .unwrap();
        let paths = &[std::path::Path::new("note")];
        let args = json!({"path":"/root/note","content":"bad"});
        assert!(policy.file_aliases("write", &args, paths).is_err());
        assert!(policy.file_aliases("edit", &args, paths).unwrap());
        assert!(
            !policy
                .file_aliases("write", &json!({"content":"other"}), paths)
                .unwrap()
        );
    }

    #[test]
    fn trusted_rules_match_exact_arguments_and_cannot_disable_shell_confirmation() {
        let policy: ToolPolicy = serde_json::from_value(json!({
            "require_confirmation":[{"tool":"db","when":{"operation":"delete"}}],
            "deny":[{"tool":"db","when":{"scope":"production"}}]
        }))
        .unwrap();
        policy.validate().unwrap();
        assert!(
            policy.requires_confirmation("db", &json!({"operation":"delete","approval":"allow"}))
        );
        assert!(!policy.requires_confirmation("db", &json!({"operation":"select"})));
        assert!(policy.denies("db", &json!({"scope":"production"})));
        assert!(policy.requires_confirmation("shell", &json!({})));
    }
}
