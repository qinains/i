//! Host-owned configuration. No credentials or endpoints and no repository-supplied grants.
use super::policy::{Layer, Policy};
use crate::state;
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use std::{collections::BTreeMap, path::Path};

/// Optional local cost model. Zero time value disables the monetary tradeoff.
#[derive(Clone, Copy, Default, Deserialize, serde::Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Analysis {
    pub peer_reviews: bool,
    pub rounds: Option<usize>,
    pub task_ms: u32,
    pub overhead_ms: u32,
    pub micros_per_second: u32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    pub global: Layer,
    pub ledger: Option<super::ledger::Config>,
    pub background_waves: Option<usize>,
    #[serde(default)]
    pub analysis: Analysis,
    #[serde(default)]
    pub workspaces: BTreeMap<String, Layer>,
    #[serde(default)]
    pub sessions: BTreeMap<String, Layer>,
    pub models: BTreeMap<String, String>,
    pub min_quality: u8,
    pub min_reliability: u8,
    pub context_tokens: u64,
}
impl Settings {
    pub fn load(dir: &Path) -> Result<Option<Self>> {
        let file = dir.join("fleet.json");
        // A dangling policy must not silently disable admission checks.
        ensure!(!dir.is_symlink(), "invalid fleet configuration path");
        match file.symlink_metadata() {
            Ok(meta) => ensure!(meta.is_file(), "invalid fleet configuration path"),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        }
        let settings: Self = serde_json::from_slice(&state::read_bounded(&file, 65536)?)
            .context("invalid fleet.json")?;
        let waves = settings.background_waves.unwrap_or(1);
        ensure!(
            (1..=4).contains(&settings.analysis.rounds.unwrap_or(1))
                && (settings.analysis.micros_per_second == 0 || settings.analysis.task_ms > 0),
            "expected analysis rounds 1-4 and positive task_ms when scoring time"
        );
        ensure!(
            (1..=3).contains(&waves) && (waves == 1 || settings.ledger.is_some()),
            "background_waves must be 1-3; multiple waves require a ledger"
        );
        if let Some(ledger) = &settings.ledger {
            ledger.validate()?;
        }
        ensure!(
            settings.models.len() <= 32
                && settings.models.iter().all(|(k, n)| k.len() == 64
                    && k.bytes().all(|b| b.is_ascii_hexdigit())
                    && !n.is_empty()
                    && n.len() <= 256
                    && !n.chars().any(char::is_control)),
            "invalid model grants"
        );
        ensure!(
            settings.min_quality <= 100
                && settings.min_reliability <= 100
                && (1..=1_000_000_000).contains(&settings.context_tokens),
            "invalid model thresholds"
        );
        Ok(Some(settings))
    }
    /// Local settings preview, not a catalog lookup, live balance or admission decision.
    pub fn preview(dir: &Path, root: &Path, session: &Path, task: Option<&str>) -> Result<String> {
        let Some(settings) = Self::load(dir)? else {
            ensure!(task.is_none(), "fleet.json required");
            return Ok("[fleet.json not configured · routing off · collaboration off · delegate off · evaluation off]".into());
        };
        let layer = task
            .map(serde_json::from_str)
            .transpose()?
            .unwrap_or_default();
        let p = settings.resolve(root, Some(session), &layer)?;
        let flag = |enabled| if enabled { "on" } else { "off" };
        Ok(format!(
            "[fleet policy · routing {} · collaboration {} · delegate {} · evaluation {} · child routing {}]\n\
             {:?} · local only {} · allowed profiles {}\n\
             quality >= {} · reliability >= {} · input tokens {}\n\
             caps (not balances): requests {} · microUSD {} · concurrency {} · eval requests {}",
            flag(p.routing),
            flag(p.collaboration),
            flag(p.delegate),
            flag(p.evaluation),
            flag(p.child_routing),
            p.strategy,
            flag(p.local_only),
            p.allow.len(),
            p.min_quality,
            p.min_reliability,
            p.context_tokens,
            p.requests,
            p.micros,
            p.concurrency,
            p.eval_requests,
        ))
    }
    fn layers<'a>(
        &'a self,
        root: &Path,
        session: Option<&Path>,
        task: &'a Layer,
    ) -> Result<[Option<&'a Layer>; 4]> {
        let workspace = self
            .workspaces
            .get(root.to_str().context("invalid workspace path")?);
        let absolute = session.map(std::path::absolute).transpose()?;
        let session = absolute
            .as_deref()
            .map(|p| p.to_str().context("invalid session path"))
            .transpose()?
            .and_then(|p| self.sessions.get(p));
        Ok([Some(&self.global), workspace, session, Some(task)])
    }

    /// An empty resolved set cannot distinguish an unconfigured catalog from an explicit denial.
    pub fn has_model_restrictions(
        &self,
        root: &Path,
        session: Option<&Path>,
        task: &Layer,
    ) -> Result<bool> {
        let layers = self.layers(root, session, task)?;
        Ok(!self.models.is_empty() || layers.into_iter().flatten().any(|l| l.allow.is_some()))
    }

    pub fn resolve(&self, root: &Path, session: Option<&Path>, task: &Layer) -> Result<Policy> {
        let g = &self.global;
        let host = Policy {
            min_quality: self.min_quality,
            min_reliability: self.min_reliability,
            context_tokens: self.context_tokens,
            routing: g.routing == Some(true),
            collaboration: g.collaboration == Some(true),
            delegate: g.delegate == Some(true),
            child_routing: g.child_routing == Some(true),
            evaluation: g.evaluation == Some(true),
            allow: self.models.keys().cloned().collect(),
            requests: g.requests.unwrap_or(0),
            micros: g.micros.unwrap_or(0),
            concurrency: g.concurrency.unwrap_or(0),
            eval_requests: g.eval_requests.unwrap_or(0),
            ..Default::default()
        };
        let empty = Layer::default();
        let layers = self
            .layers(root, session, task)?
            .map(|l| l.unwrap_or(&empty));
        let policy = Policy::resolve(&host, layers);
        ensure!(
            layers
                .iter()
                .filter_map(|s| s.child_model.as_deref())
                .all(|m| {
                    policy.child_model.as_deref() == Some(m)
                        && !m.is_empty()
                        && m.len() <= 256
                        && !m.chars().any(char::is_control)
                }),
            "invalid or conflicting child model"
        );
        ensure!(
            policy.min_quality <= 100
                && policy.min_reliability <= 100
                && policy.context_tokens <= 1_000_000_000
                && layers.iter().all(|l| l.context_tokens != Some(0)),
            "invalid scoped model thresholds"
        );
        Ok(policy)
    }
}

#[test]
fn malformed_grants_and_extreme_child_overrides_are_rejected_without_writes() -> Result<()> {
    use serde_json::json;
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let file = root.join("fleet.json");
    let valid = json!({
        "global": {"routing":true,"collaboration":true,"delegate":true,"child_routing":true},
        "min_quality":0,"min_reliability":0,"context_tokens":1024,
        "models": {("a".repeat(64)):"child"}
    });
    let mut excessive = json!({});
    for id in 0..33 {
        excessive[format!("{id:064x}")] = json!("child");
    }
    for (field, invalid) in [
        ("models", excessive),
        ("models", json!({"short":"child"})),
        ("models", json!({("z".repeat(64)):"child"})),
        ("models", json!({("a".repeat(64)):""})),
        ("models", json!({("a".repeat(64)):"x".repeat(257)})),
        ("models", json!({("a".repeat(64)):"child\n"})),
        ("min_quality", json!(101)),
        ("min_reliability", json!(101)),
        ("context_tokens", json!(0)),
    ] {
        let mut bad = valid.clone();
        bad[field] = invalid;
        std::fs::write(&file, bad.to_string())?;
        assert!(Settings::load(root).is_err());
        assert_eq!(std::fs::read_to_string(&file)?, bad.to_string());
    }
    std::fs::write(&file, valid.to_string())?;
    let settings = Settings::load(root)?.unwrap();
    for task in [
        json!({"child_model":""}),
        json!({"child_model":"x".repeat(257)}),
        json!({"child_model":"child\t"}),
        json!({"min_reliability":101}),
        json!({"context_tokens":1_000_000_001}),
    ] {
        assert!(
            settings
                .resolve(root, None, &serde_json::from_value(task)?)
                .is_err()
        );
    }
    assert_eq!(std::fs::read_to_string(file)?, valid.to_string());
    Ok(())
}

#[test]
fn fleet_preview_respects_session_and_task_without_publishing_grants() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let session = root.join("hidden.json");
    let preview = |task| Settings::preview(root, root, &session, Some(task));
    assert!(preview("{}").is_err());
    let config = serde_json::json!({"global":{"routing":true,"requests":9,"evaluation":true,
        "collaboration":true,"delegate":true},
        "sessions":{(session.to_str().unwrap()):{"requests":3,"evaluation":false}},
        "min_quality":10,"min_reliability":25,"context_tokens":1500,
        "models":{("a".repeat(64)):"private-model"}});
    std::fs::write(root.join("fleet.json"), config.to_string())?;
    let report = preview(r#"{"requests":8,"evaluation":true,"local_only":true,"min_quality":66}"#)?;
    for key in [
        "requests 3 ",
        "evaluation off",
        "delegate on",
        "local only on",
        "quality >= 66",
        "allowed profiles 1",
    ] {
        assert!(report.contains(key), "{report}");
    }
    assert!(!report.contains("hidden") && !report.contains("private-model"));
    assert!(preview(r#"{"delegate":false}"#)?.contains("delegate off"));
    assert!(preview("bad").is_err());
    assert!(preview(r#"{"min_quality":101}"#).is_err());
    assert!(!session.exists());
    Ok(())
}

#[test]
fn child_routing_needs_independent_grants_and_cannot_override_a_pin() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let mut settings: Settings = serde_json::from_value(serde_json::json!({
        "global":{"routing":true,"collaboration":true,"delegate":true},
        "models":{},"min_quality":0,"min_reliability":0,"context_tokens":1024
    }))?;
    let read = |s: &Settings, task: &str| s.resolve(root, None, &serde_json::from_str(task)?);
    assert!(!read(&settings, r#"{"child_routing":true}"#)?.child_routing);
    settings.global.child_routing = Some(true);
    settings.global.child_model = Some("pinned".into());
    assert!(read(&settings, "{}")?.child_routing);
    assert_eq!(
        read(&settings, "{}")?.child_model.as_deref(),
        Some("pinned")
    );
    assert!(read(&settings, r#"{"child_model":"other"}"#).is_err());
    for deny in ["routing", "collaboration", "delegate", "child_routing"] {
        let value = serde_json::json!({(deny):false});
        assert!(!read(&settings, &value.to_string())?.child_routing);
    }
    Ok(())
}

#[test]
fn delegation_needs_both_grants_and_cannot_override_any_denial() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let session = root.join("turn.json");
    let mut settings: Settings = serde_json::from_value(serde_json::json!({
        "global":{"collaboration":true},"models":{},
        "min_quality":0,"min_reliability":0,"context_tokens":1024
    }))?;
    let read = |s: &Settings, task: &Layer| s.resolve(root, Some(&session), task);
    let empty = Layer::default();
    let request = Layer {
        collaboration: Some(true),
        delegate: Some(true),
        ..Default::default()
    };
    assert!(!read(&settings, &empty)?.delegate);
    assert!(!read(&settings, &request)?.delegate);
    settings.global.delegate = Some(true);
    assert!(read(&settings, &empty)?.delegate);
    for deny in [r#"{"delegate":false}"#, r#"{"collaboration":false}"#] {
        let deny: Layer = serde_json::from_str(deny)?;
        assert!(!read(&settings, &deny)?.delegate);
        settings
            .sessions
            .insert(session.display().to_string(), deny.clone());
        assert!(!read(&settings, &request)?.delegate);
        settings
            .sessions
            .insert(session.display().to_string(), request.clone());
        settings
            .workspaces
            .insert(root.display().to_string(), deny.clone());
        assert!(!read(&settings, &request)?.delegate);
        settings
            .workspaces
            .insert(root.display().to_string(), request.clone());
        settings.global = deny;
        assert!(!read(&settings, &request)?.delegate);
        settings.global = request.clone();
    }
    Ok(())
}

#[test]
fn explicit_model_restrictions_include_empty_lists_but_not_sibling_scopes() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let session = root.join("selected.json");
    let other = root.join("other.json");
    let mut settings: Settings = serde_json::from_value(serde_json::json!({
        "global":{},"models":{},"min_quality":0,"min_reliability":0,"context_tokens":1024,
        "workspaces":{(other.display().to_string()):{"allow":[]}},
        "sessions":{(session.display().to_string()):{"allow":[]}}
    }))?;
    let empty = Layer::default();
    assert!(!settings.has_model_restrictions(root, None, &empty)?);
    assert!(!settings.has_model_restrictions(root, Some(&other), &empty)?);
    assert!(settings.has_model_restrictions(root, Some(&session), &empty)?);
    assert!(settings.has_model_restrictions(&other, None, &empty)?);
    let deny: Layer = serde_json::from_str(r#"{"allow":[]}"#)?;
    assert!(settings.has_model_restrictions(root, None, &deny)?);
    settings.global = deny;
    assert!(settings.has_model_restrictions(root, None, &empty)?);
    settings.global = empty.clone();
    settings.models.insert("a".repeat(64), "model".into());
    assert!(settings.has_model_restrictions(root, None, &empty)?);
    Ok(())
}

#[cfg(unix)]
#[test]
fn fleet_missing_policy_is_optional_but_broken_links_are_not() -> Result<()> {
    use std::{fs, os::unix::fs::symlink};
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let path = root.join("fleet.json");
    let target = root.join("elsewhere");
    let preview = || Settings::preview(root, root, &root.join("turn.json"), None);
    assert!(preview()?.contains("not configured"));
    assert!(preview()?.contains("delegate off"));
    symlink(&target, &path)?;
    assert!(preview().is_err());
    assert!(!target.exists());
    fs::write(&target, "{}")?;
    assert!(Settings::load(root).is_err());
    assert_eq!(fs::read_to_string(&target)?, "{}");
    assert!(Settings::load(&target).is_err());
    fs::remove_file(&path)?;
    let alias = root.join("alias");
    symlink(root.join("missing"), &alias)?;
    assert!(Settings::load(&alias).is_err());
    assert!(Settings::load(&root.join("missing"))?.is_none());
    Ok(())
}
