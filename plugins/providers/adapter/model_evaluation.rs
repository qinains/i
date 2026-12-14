//! Native model diagnostics. Model metadata and synthetic answers are different
//! evidence; neither is an input to authorization or to task request limits.
use super::{model_caps, model_settings};
use crate::{paths::AppPaths, state};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::SystemTime,
};

mod activity;
mod commands;
mod managed;
mod probe;
#[cfg(test)]
mod tests;
pub use activity::observe;
pub(super) use commands::{Job, command, maintain};

const DAY: u64 = 86_400;
const PERIOD: u64 = 30 * DAY;

fn now() -> u64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn path(paths: &AppPaths, scope: &str, model: &str) -> Result<PathBuf> {
    ensure!(
        !scope.is_empty() && !model.is_empty(),
        "no selected model profile"
    );
    let id = crate::context::digest(&json!(["model-evaluation-v1", scope, model]));
    Ok(paths.cache_dir.join(format!("model-evaluation-{id}.json")))
}

fn load(file: &Path) -> Result<Ledger> {
    if !file.try_exists()? {
        return Ok(Ledger::default());
    }
    ensure!(
        fs::symlink_metadata(file)?.is_file(),
        "invalid model evaluation cache"
    );
    Ok(serde_json::from_slice(&state::read_bounded(
        file,
        128 * 1024,
    )?)?)
}

fn update<T>(file: &Path, change: impl FnOnce(&mut Ledger) -> Result<T>) -> Result<T> {
    fs::create_dir_all(file.parent().context("missing model cache parent")?)?;
    let _guard = state::Lock::acquire(&file.with_extension("lock"))?;
    let mut data = load(file)?;
    let result = change(&mut data)?;
    state::atomic(file, &json!(data))?;
    Ok(result)
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Ledger {
    automatic: bool,
    automatic_effort: Option<String>,
    next_check: u64,
    next_test: u64,
    tests: Vec<Sample>,
    activity: Vec<activity::Activity>,
}

#[derive(Serialize, Deserialize)]
struct Sample {
    at: u64,
    #[serde(default = "off")]
    effort: String,
    fingerprint: String,
    requests: u64,
    outcomes: BTreeMap<String, String>,
    input: Option<u64>,
    output: Option<u64>,
    cached: Option<u64>,
    failures: u64,
}

fn off() -> String {
    "none".into()
}

fn signature(facts: &Value) -> String {
    crate::context::digest(&json!(["deepseek-probe-v1", facts]))
}

impl Sample {
    fn current(&self, fingerprint: &str, time: u64) -> bool {
        self.fingerprint == fingerprint
            && time
                .checked_sub(self.at)
                .is_some_and(|age| age < 2 * PERIOD)
    }

    fn parse(value: &Value, model: &str, images: bool, facts: &Value) -> Result<Self> {
        let attempts = value["attempts"].as_array().context("no probe report")?;
        let roundtrip = value["capabilities"].get("roundtrip").is_some();
        let limit = if roundtrip {
            2
        } else if images {
            4
        } else {
            3
        };
        ensure!(
            value["version"] == 1
                && value["provider"] == "deepseek"
                && value["model"] == model
                && value["dry_run"] == false
                && value["max_requests"] == limit
                && (1..=limit).contains(&attempts.len())
                && value["requests"] == attempts.len(),
            "invalid model test report"
        );
        let mut outcomes = BTreeMap::new();
        for field in [
            "tools",
            "parallel_tools",
            "json",
            "calculation",
            "images",
            "cache",
        ] {
            let answer = value["capabilities"][field]
                .as_str()
                .context("missing test evidence")?;
            ensure!(
                matches!(
                    answer,
                    "pass" | "fail" | "unsupported" | "unknown" | "skipped"
                ),
                "invalid model evidence"
            );
            outcomes.insert(field.to_owned(), answer.to_owned());
        }
        if roundtrip {
            let answer = value["capabilities"]["roundtrip"]
                .as_str()
                .context("missing roundtrip result")?;
            ensure!(
                !images
                    && outcomes["images"] == "skipped"
                    && matches!(answer, "pass" | "fail" | "unknown"),
                "invalid roundtrip evidence"
            );
            outcomes.insert("roundtrip".into(), answer.into());
        }
        let total = |name: &str| {
            attempts
                .iter()
                .try_fold(0_u64, |sum, row| sum.checked_add(row[name].as_u64()?))
        };
        Ok(Self {
            at: now(),
            effort: off(),
            fingerprint: signature(facts),
            requests: attempts.len() as u64,
            outcomes,
            input: total("input_tokens"),
            output: total("output_tokens"),
            cached: total("cached_tokens"),
            failures: attempts.iter().filter(|row| row["status"] != "ok").count() as u64,
        })
    }
}

impl Ledger {
    fn enabled(&self, effort: &str) -> bool {
        self.automatic && self.automatic_effort.as_deref().unwrap_or("none") == effort
    }
    // Reserve BEFORE I/O across processes. A crash or uncertain submission
    // consumes this interval, never triggers automatic replay.
    fn reserve(&mut self, time: u64, paid: bool) -> bool {
        if paid {
            if !self.automatic || time < self.next_test {
                return false;
            }
            self.next_test = time.saturating_add(PERIOD);
        } else {
            if time < self.next_check {
                return false;
            }
            self.next_check = time.saturating_add(3600);
        }
        true
    }

    fn hide_image_tool(&self, facts: &Value, time: u64, effort: &str) -> bool {
        if facts["supports_vision"] != true || self.tests.len() < 2 {
            return false;
        }
        let fingerprint = signature(facts);
        let mut rejections = 0;
        for sample in self.tests.iter().rev() {
            if sample.effort != effort || !sample.current(&fingerprint, time) {
                continue;
            }
            match sample.outcomes.get("images").map(String::as_str) {
                Some("pass") => return false,
                Some("unsupported") => {
                    rejections += 1;
                    if rejections == 2 {
                        return true;
                    }
                }
                _ => {}
            }
        }
        false
    }

    // Compare repeated, decisive outcomes within one catalog generation.
    // A one-off wrong answer and cache misses are not upgrade signals.
    fn drift(&self, facts: &Value, time: u64, effort: &str) -> Vec<String> {
        let fingerprint = signature(facts);
        [
            "tools",
            "parallel_tools",
            "roundtrip",
            "json",
            "calculation",
            "images",
        ]
        .into_iter()
        .filter_map(|field| {
            let values: Vec<_> = self
                .tests
                .iter()
                .rev()
                .filter(|s| s.effort == effort && s.current(&fingerprint, time))
                .filter_map(|s| s.outcomes.get(field).map(String::as_str))
                .filter(|v| matches!(*v, "pass" | "fail" | "unsupported"))
                .take(4)
                .collect();
            match values.as_slice() {
                [a, b, c, d] if a == b && c == d && a != c => Some(format!("{field}: {c} -> {a}")),
                _ => None,
            }
        })
        .collect()
    }
}

/// Apply only to the optional tool. Do not silently drop requested attachments.
pub(super) fn hide_image_tool(scope: &str, model: &str, facts: &Value, effort: &str) -> bool {
    if facts["supports_vision"] != true {
        return false;
    }
    AppPaths::desktop()
        .and_then(|p| load(&path(&p, scope, model)?))
        .is_ok_and(|data| data.hide_image_tool(facts, now(), effort))
}
