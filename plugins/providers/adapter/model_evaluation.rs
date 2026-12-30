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
pub(crate) use activity::verified_lower;
pub use activity::{Incident, Outcome, TurnEnd, TurnId, Work, observe};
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
    let mut ledger: Ledger = serde_json::from_slice(&state::read_bounded(file, 128 * 1024)?)?;
    // Older entries inferred checks from provider-controlled message fields.
    // Keep diagnostics, but never trust those checks or anonymous receipts.
    for row in &mut ledger.activity {
        if !row.host_verified || row.turn.is_none() {
            row.clear_checks();
        }
    }
    Ok(ledger)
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

/// Read-only, version-bound evidence. Authorization and prices are supplied by the host.
pub fn fleet_profile(
    paths: &AppPaths,
    scope: &str,
    provider: &str,
    name: &str,
    effort: &str,
) -> Result<crate::fleet::policy::Model> {
    fleet_profile_for(paths, scope, provider, name, effort, None)
}

pub fn fleet_profile_for(
    paths: &AppPaths,
    scope: &str,
    provider: &str,
    name: &str,
    effort: &str,
    work: Option<Work>,
) -> Result<crate::fleet::policy::Model> {
    ensure!(work != Some(Work::Unknown), "unknown fleet work class");
    let report = model_caps::report(paths, scope, name);
    let mut profile = crate::fleet::policy::Model::catalog(provider, scope, name, effort, &report);
    if !profile.fresh {
        return Ok(profile);
    }
    let ledger = load(&path(paths, scope, name)?)?;
    let mut facts = report["facts"].clone();
    facts["generation"] = report["generation"].clone();
    let fingerprint = signature(&facts);
    let time = now();
    let mut successes = 0u64;
    let mut samples = 0u64;
    let mut requests = 0u64;
    let mut errors = 0u64;
    for test in ledger
        .tests
        .iter()
        .filter(|s| s.effort == effort && s.current(&fingerprint, time))
    {
        requests = requests.saturating_add(test.requests);
        errors = errors.saturating_add(test.failures.min(test.requests));
        if test.failures != 0 {
            continue;
        }
        for (skill, outcome) in &test.outcomes {
            if skill != "cache" && matches!(outcome.as_str(), "pass" | "fail") {
                samples += 1;
                successes += u64::from(outcome == "pass");
            }
        }
    }
    let mut latency = Vec::new();
    let turns = ledger.routing_turns(&profile, time, work);
    // Whole-day steps keep scores stable within a day of age. The caller
    // already excluded future and expired rows. Never change raw counts.
    let (observed, age_cap) = activity::Evidence::weighted(turns.clone(), |a| {
        let days = (time - a.at) / DAY;
        (-(days as f64) / (PERIOD / DAY) as f64).exp2()
    });
    samples += observed.checked;
    successes += observed.passed;
    let feedback_cap = work.and_then(|_| Ratings::from_rows(turns.clone()).cap());
    for a in turns {
        if a.finished && a.requests > 0 && a.elapsed_ms > 0 {
            latency.push(a.elapsed_ms.div_ceil(a.requests));
        }
    }
    if work.is_some() {
        profile.feedback_cap = feedback_cap;
        profile.verified = Some((observed.passed, observed.checked));
        profile.first_passes = observed.first_passes();
        profile.age_cap = age_cap;
        profile.reference_ms_per_pass = observed.ms_per_pass();
        profile.reference_per_pass = observed.per_pass();
    }
    latency.sort_unstable();
    profile.latency_missing = latency.is_empty();
    profile.latency_ms = latency.get(latency.len() / 2).copied().unwrap_or(60_000);
    profile.quality = (100 * (successes + 1) / (samples + 2)) as u8;
    profile.reliability = (100 * (u128::from(requests.saturating_sub(errors)) + 1)
        / (u128::from(requests) + 2)) as u8;
    if ledger.hide_image_tool(&facts, time, effort) {
        profile.vision = Some(false);
    }
    Ok(profile)
}

#[derive(Default)]
struct Ratings {
    negative: u64,
    total: u64,
}
impl Ratings {
    const MIN: u64 = 5;
    fn from_rows<'a>(rows: impl Iterator<Item = &'a activity::Activity>) -> Self {
        use activity::Feedback::*;
        let mut out = Self::default();
        for a in rows {
            if a.turn.is_some() && a.finished && a.requests > 0 && a.checked.is_some() {
                match a.feedback {
                    Some(Good) => out.total += 1,
                    Some(Bad | Wrong | Incomplete) => {
                        out.negative += 1;
                        out.total += 1;
                    }
                    _ => {}
                }
            }
        }
        out
    }
    fn cap(&self) -> Option<f64> {
        // A lower bound on dissatisfaction is an upper bound on satisfaction.
        if self.total < Self::MIN {
            return None;
        }
        verified_lower(self.negative, self.total).map(|bound| 1. - bound)
    }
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
    // Exclude every copy of ambiguous IDs, even across versions and work classes.
    // Legacy rows without an ID never count as host-accepted work.
    fn routing_turns<'a>(
        &'a self,
        profile: &'a crate::fleet::policy::Model,
        time: u64,
        work: Option<Work>,
    ) -> impl Iterator<Item = &'a activity::Activity> + Clone {
        let mut counts = BTreeMap::new();
        for id in self.activity.iter().filter_map(|row| row.turn) {
            *counts.entry(id).or_insert(0usize) += 1;
        }
        self.activity.iter().filter(move |a| {
            profile.fresh
                && a.generation.as_deref() == Some(&profile.generation)
                && a.effort.as_deref() == Some(&profile.effort)
                && time.checked_sub(a.at).is_some_and(|age| age < 2 * PERIOD)
                && work.is_none_or(|kind| a.work == kind)
                && a.turn.is_none_or(|id| counts.get(&id) == Some(&1))
        })
    }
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
