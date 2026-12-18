//! Shared soft compaction policy. Never raises the transport's hard limit.
use serde::Deserialize;
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, Deserialize, serde::Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Strategy {
    Adaptive,
    Freehand,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Policy {
    pub strategy: Option<Strategy>,
    pub summary_model: Option<String>,
    pub reserve_tokens: Option<u64>,
    pub keep_recent_tokens: Option<u64>,
    pub threshold_tokens: Option<u64>,
    #[serde(default)]
    pub model_overrides: BTreeMap<String, Override>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Override {
    reserve_tokens: Option<u64>,
    keep_recent_tokens: Option<u64>,
    threshold_tokens: Option<u64>,
}

#[derive(Clone, Copy, Debug)]
pub struct Settings {
    pub strategy: Option<Strategy>,
    pub reserve: u64,
    pub recent: u64,
    pub threshold: Option<u64>,
}

impl Policy {
    pub fn resolve(&self, protocol: &str, model: &str) -> Settings {
        let custom = self.model_overrides.get(&format!("{protocol}/{model}"));
        Settings {
            strategy: self.strategy,
            reserve: custom
                .and_then(|m| m.reserve_tokens)
                .or(self.reserve_tokens)
                .unwrap_or(16_384),
            recent: custom
                .and_then(|m| m.keep_recent_tokens)
                .or(self.keep_recent_tokens)
                .unwrap_or(20_000),
            threshold: custom
                .and_then(|m| m.threshold_tokens)
                .or(self.threshold_tokens),
        }
    }

    pub fn valid(&self) -> bool {
        let valid = |v: Option<u64>| v.is_none_or(|n| (1..=1_000_000_000).contains(&n));
        self.summary_model.as_deref().is_none_or(|name| {
            !name.is_empty()
                && name.len() <= 192
                && name.split('/').all(|segment| {
                    !matches!(segment, "" | "." | "..")
                        && segment
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b"-_.:".contains(&b))
                })
        }) && valid(self.reserve_tokens)
            && valid(self.keep_recent_tokens)
            && valid(self.threshold_tokens)
            && self.model_overrides.iter().all(|(k, m)| {
                k.split_once('/')
                    .is_some_and(|(p, n)| !p.is_empty() && !n.is_empty())
                    && valid(m.reserve_tokens)
                    && valid(m.keep_recent_tokens)
                    && valid(m.threshold_tokens)
            })
    }
}

impl Settings {
    pub fn due(self, window: u64, used: u64) -> bool {
        // Small windows cannot hold both the default reserve and the recent tail.
        // Fall back to the existing hard budget unless explicitly configured.
        let edge = window.saturating_sub(self.reserve);
        (edge >= self.recent && used > edge) || self.threshold.is_some_and(|n| used > n)
    }
}

#[test]
fn summary_identifier_is_not_an_endpoint() {
    for model in [
        "",
        "https://example.com",
        "../escape",
        "model?x",
        "key value",
    ] {
        assert!(
            !Policy {
                summary_model: Some(model.to_owned()),
                ..Default::default()
            }
            .valid()
        );
    }
}

#[test]
fn overrides_are_scoped_and_do_not_erase_defaults() {
    let policy: Policy = serde_json::from_value(serde_json::json!({
        "model_overrides":{"responses/small":{"threshold_tokens":5000,"keep_recent_tokens":2000}}
    }))
    .unwrap();
    assert!(policy.valid());
    let custom = policy.resolve("responses", "small");
    assert!(custom.due(12000, 5001));
    assert_eq!(custom.recent, 2000);
    let default = policy.resolve("openai", "small");
    assert!(!default.due(12000, 5001));
    assert!(!default.due(100000, 83616));
    assert!(default.due(100000, 83617));
    assert_eq!(default.recent, 20000);
}
