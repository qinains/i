//! Shared soft compaction policy. Never raises the transport's hard limit.
use serde::Deserialize;
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, Deserialize, serde::Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Strategy {
    Adaptive,
    Hybrid,
    #[serde(rename = "model-managed")]
    ModelManaged,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Policy {
    pub enabled: Option<bool>,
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
    pub enabled: bool,
    pub strategy: Option<Strategy>,
    pub reserve: u64,
    pub recent: u64,
    pub threshold: Option<u64>,
}

impl Policy {
    pub fn resolve(&self, protocol: &str, model: &str) -> Settings {
        let custom = self.model_overrides.get(&format!("{protocol}/{model}"));
        Settings {
            enabled: self.enabled.unwrap_or(false),
            strategy: self.strategy.or(Some(Strategy::ModelManaged)),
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
        // The cut planner independently enforces the retained tail.
        let edge = window.saturating_sub(self.reserve).max(1);
        (window > 0 && used > edge) || (self.enabled && self.threshold.is_some_and(|n| used > n))
    }
}

#[test]
fn strategy_keys_are_canonical() {
    for (key, strategy) in [
        ("model-managed", Strategy::ModelManaged),
        ("hybrid", Strategy::Hybrid),
        ("adaptive", Strategy::Adaptive),
    ] {
        assert_eq!(serde_json::to_value(strategy).unwrap(), key);
        assert_eq!(
            serde_json::from_value::<Strategy>(key.into()).unwrap(),
            strategy
        );
    }
    for key in ["freehand", "model"] {
        assert!(serde_json::from_value::<Strategy>(key.into()).is_err());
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
fn invalid_overrides_are_rejected_even_for_inactive_models() {
    use serde_json::json;
    let parse = |value| serde_json::from_value::<Policy>(value).unwrap();
    for key in ["model", "/model", "responses/"] {
        let policy = parse(json!({"model_overrides":{(key):{}}}));
        assert!(!policy.valid(), "{key}");
    }
    for field in ["reserve_tokens", "keep_recent_tokens", "threshold_tokens"] {
        for n in [0, 1, 1_000_000_000, 1_000_000_001_u64] {
            let value = json!({(field):n});
            let scoped = parse(json!({"model_overrides":{"responses/other":value}}));
            let accepted = matches!(n, 1 | 1_000_000_000);
            assert_eq!(parse(value).valid(), accepted, "{field}={n}");
            assert_eq!(scoped.valid(), accepted, "override {field}={n}");
        }
    }
    for (len, accepted) in [(192, true), (193, false)] {
        assert_eq!(
            parse(json!({"summary_model":"m".repeat(len)})).valid(),
            accepted
        );
    }
}

#[test]
fn unknown_window_uses_only_the_enabled_soft_threshold() {
    let policy: Policy = serde_json::from_value(serde_json::json!({
        "enabled":true, "reserve_tokens":20, "threshold_tokens":90,
        "model_overrides":{"responses/small":{"reserve_tokens":40}}
    }))
    .unwrap();
    let small = policy.resolve("responses", "small");
    assert!(!small.due(0, 90));
    assert!(small.due(0, 91));
    assert!(!small.due(100, 60));
    assert!(small.due(100, 61));
    assert!(!policy.resolve("other", "small").due(100, 61));
    let disabled = Settings {
        enabled: false,
        ..small
    };
    assert!(!disabled.due(0, u64::MAX));
    assert!(disabled.due(100, 61));
}

#[test]
fn overrides_are_scoped_and_do_not_erase_defaults() {
    let defaults = Policy::default().resolve("openai", "model");
    assert_eq!(defaults.strategy, Some(Strategy::ModelManaged));
    assert_eq!(
        (
            defaults.enabled,
            defaults.threshold,
            defaults.reserve,
            defaults.recent
        ),
        (false, None, 16384, 20000)
    );
    assert!(
        !Settings {
            threshold: Some(50),
            ..defaults
        }
        .due(100000, 100)
    );
    let policy: Policy = serde_json::from_value(serde_json::json!({
        "enabled":true,
        "model_overrides":{"responses/small":{"threshold_tokens":5000,"keep_recent_tokens":2000}}
    }))
    .unwrap();
    assert!(policy.valid());
    let custom = policy.resolve("responses", "small");
    assert!(custom.due(12000, 5001));
    assert_eq!(custom.recent, 2000);
    let default = policy.resolve("openai", "small");
    assert!(default.due(12000, 5001));
    assert!(!default.due(12000, 1));
    assert!(!default.due(100000, 83616));
    assert!(default.due(100000, 83617));
    assert_eq!(default.recent, 20000);
}
