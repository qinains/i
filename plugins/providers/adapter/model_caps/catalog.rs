//! Only typed, non-secret facts survive a catalogue refresh.
use super::facts;
use crate::{paths::AppPaths, state};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{fs, path::PathBuf, time::SystemTime};

const TTL: u64 = 24 * 60 * 60;
const SIZE: usize = 2 * 1024 * 1024;
const HISTORY: usize = 4;

fn now() -> u64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn path(paths: &AppPaths, scope: &str) -> Option<PathBuf> {
    (scope.len() == 64 && scope.bytes().all(|c| c.is_ascii_hexdigit()))
        .then(|| paths.cache_dir.join(format!("model-facts-{scope}.json")))
}

fn load(paths: &AppPaths, scope: &str) -> Option<Value> {
    let file = path(paths, scope)?;
    if !fs::symlink_metadata(&file).ok()?.is_file() {
        return None;
    }
    serde_json::from_slice(&state::read_bounded(&file, SIZE).ok()?).ok()
}

fn fresh(record: &Value, time: u64) -> bool {
    record["checked_at"]
        .as_u64()
        .and_then(|at| time.checked_sub(at))
        .is_some_and(|age| age < TTL)
}

fn generation(value: &Value) -> Option<&str> {
    value
        .as_str()
        .filter(|s| s.len() == 32 && s.bytes().all(|c| c.is_ascii_hexdigit()))
}

pub(super) fn cached(scope: Option<&str>) -> Value {
    let record = scope.and_then(|scope| load(&AppPaths::desktop().ok()?, scope));
    let Some(mut record) = record.filter(|row| fresh(row, now())) else {
        return Value::Null;
    };
    let mut models = record["models"].take();
    if let Some(rows) = models.as_object_mut() {
        for (model, row) in rows {
            *row = facts(row);
            row["generation"] = json!(generation(&record["generations"][model]));
        }
    }
    models
}

pub(crate) fn visible_models(paths: &AppPaths, scope: &str) -> Option<Vec<String>> {
    let row = load(paths, scope)?;
    if !fresh(&row, now()) {
        return None;
    }
    let ids: Vec<String> = serde_json::from_value(row["visible"].clone()).ok()?;
    (!ids.is_empty()
        && ids.len() <= 1024
        && ids.iter().all(|id| {
            !id.trim().is_empty()
                && id.len() <= 256
                && !id.chars().any(char::is_control)
                && row["models"][id].is_object()
        }))
    .then_some(ids)
}

pub(crate) fn remember(paths: &AppPaths, scope: &str, data: &Value) -> Result<()> {
    let file = path(paths, scope).context("invalid model cache scope")?;
    ensure!(
        data["error"].is_null(),
        "provider rejected the model catalog request"
    );
    let mut models = json!({});
    for row in data["models"]
        .as_array()
        .or_else(|| data["data"].as_array())
        .context("invalid model catalog")?
        .iter()
        .take(1024)
    {
        if let Some(model) = row["id"]
            .as_str()
            .or_else(|| row["slug"].as_str())
            .filter(|s| !s.trim().is_empty() && s.len() <= 256 && !s.chars().any(char::is_control))
        {
            models[model] = facts(row);
        }
    }
    ensure!(models != json!({}), "empty model catalog");
    fs::create_dir_all(&paths.cache_dir)?;
    let _guard = state::Lock::acquire(&file.with_extension("lock"))?;
    let prior = load(paths, scope).unwrap_or_default();
    let mut history = json!({});
    let mut generations = json!({});
    let mut changed = Vec::new();
    for (model, value) in models.as_object().unwrap() {
        let mut rows = Vec::new();
        // A -> B -> A must not reactivate old evidence, even within a second.
        let last = generation(&prior["generations"][model]);
        generations[model] = match last.filter(|_| prior["models"][model] == *value) {
            Some(id) => json!(id),
            None => json!(uuid::Uuid::new_v4().simple().to_string()),
        };
        if let Some(previous) = prior["models"].get(model).filter(|v| *v != value) {
            rows.push(json!({"checked_at":prior["checked_at"].as_u64(),"facts":facts(previous),"generation":last}));
            changed.push(model);
        }
        if let Some(older) = prior["history"][model].as_array() {
            for row in older.iter().take(HISTORY - 1 - rows.len()) {
                rows.push(
                    json!({"checked_at":row["checked_at"].as_u64(),"facts":facts(&row["facts"]),"generation":generation(&row["generation"])}),
                );
            }
        }
        if !rows.is_empty() {
            history[model] = json!(rows);
        }
    }
    let visible = crate::connections::model_ids(data);
    let record = json!({"checked_at":now(),"visible":visible,"models":models,"history":history,"changed":changed,"generations":generations});
    ensure!(
        serde_json::to_vec_pretty(&record)?.len() <= SIZE,
        "model catalog too large"
    );
    state::atomic(&file, &record)
}

pub fn report(paths: &AppPaths, scope: &str, model: &str) -> Value {
    let record = load(paths, scope).unwrap_or_default();
    let checked = record["checked_at"].as_u64();
    let current = facts(&record["models"][model]);
    let id = generation(&record["generations"][model]);
    let mut report = json!({
        "model":model, "fresh":fresh(&record,now()),"checked_at":checked,
        "facts":current, "changed":record["changed"].as_array().is_some_and(|rows|rows.iter().any(|id|id==model)),
        "generation":id,"history":[]
    });
    if record["models"].get(model).is_some() {
        let mut history = vec![json!({"checked_at":checked,"facts":current,"generation":id})];
        if let Some(rows) = record["history"][model].as_array() {
            for row in rows.iter().take(HISTORY - 1) {
                history.push(
                    json!({"checked_at":row["checked_at"].as_u64(),"facts":facts(&row["facts"]),"generation":generation(&row["generation"])}),
                );
            }
        }
        if let Some(previous) = history.get(1) {
            report["previous"] = previous["facts"].clone();
        }
        report["history"] = json!(history);
    }
    report
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn catalog_is_scoped_bounded_fresh_and_metadata_only() -> Result<()> {
        let root = tempfile::tempdir()?;
        let paths = AppPaths {
            config_dir: root.path().join("config"),
            data_dir: root.path().join("data"),
            cache_dir: root.path().join("cache"),
            runtime_dir: root.path().join("runtime"),
        };
        let scope = &"a".repeat(64);
        assert!(path(&paths, "../outside").is_none());
        let update = |size| {
            remember(
                &paths,
                scope,
                &json!({"data":[{"id":"model","context_window":size,"secret":"never-store","api_capabilities":{"unsupported":"never-store"}}]}),
            )
        };
        for n in 1..=6 {
            update(n)?;
        }
        let status = report(&paths, scope, "model");
        assert_eq!(status["fresh"], true);
        assert_eq!(status["changed"], true);
        assert_eq!(status["history"].as_array().unwrap().len(), HISTORY);
        assert_eq!(status["facts"]["context_window"], 6);
        assert_eq!(status["previous"]["context_window"], 5);
        assert!(
            !load(&paths, scope)
                .unwrap()
                .to_string()
                .contains("never-store")
        );
        assert_eq!(report(&paths, &"b".repeat(64), "model")["fresh"], false);
        assert_eq!(visible_models(&paths, scope).unwrap(), ["model"]);
        assert!(visible_models(&paths, &"b".repeat(64)).is_none());
        update(6)?;
        let same = report(&paths, scope, "model");
        assert_eq!(same["changed"], false);
        assert!(same["generation"].is_string());
        assert_eq!(same["generation"], status["generation"]);
        assert_eq!(same["history"][1]["facts"]["context_window"], 5);
        assert!(remember(&paths, scope, &json!({"error":"not found"})).is_err());
        assert_eq!(report(&paths, scope, "model"), same);
        let at = same["checked_at"].as_u64().unwrap();
        assert!(!fresh(&same, at + TTL));
        assert!(!fresh(&same, at - 1));
        remember(&paths, scope, &json!({"data":[{"id":"model"}]}))?;
        assert_eq!(report(&paths, scope, "model")["facts"], json!({}));
        update(6)?;
        let reverted = report(&paths, scope, "model");
        assert_eq!(same["facts"], reverted["facts"]);
        assert_ne!(same["generation"], reverted["generation"]);
        assert_eq!(same["generation"], reverted["history"][2]["generation"]);
        Ok(())
    }
}
