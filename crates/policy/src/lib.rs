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
