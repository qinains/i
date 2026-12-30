//! Content-free observations, never a quality oracle or an authorization signal.
use super::*;
use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Work {
    #[default]
    Unknown,
    Conversation,
    Inspect,
    Extension,
    Execute,
    Edit,
}

impl Work {
    fn classify(name: &str) -> Self {
        match name {
            "edit" | "write" | "apply_patch" => Self::Edit,
            "shell" | "script" => Self::Execute,
            "read" | "list" | "glob" | "search" | "view_image" | "context_history"
            | "read_tool_output" | "runtime_status" | "skill_list" | "skill_load"
            | "skill_read" => Self::Inspect,
            _ => Self::Extension,
        }
    }
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct ProjectionStats {
    changes: u64,
    measured: u64,
    estimated_reduced: Option<u64>,
    estimated_restored: Option<u64>,
    paired_cache_reads: u64,
    observed_read_decrease: Option<u64>,
    observed_read_increase: Option<u64>,
    compared_prefixes: u64,
    changed_prefixes: u64,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct PrefixCounts {
    system: u64,
    tools: u64,
    history: u64,
    images: u64,
    stable: u64,
    unknown: u64,
}

#[derive(Default, Serialize, Deserialize)]
pub(super) struct Activity {
    #[serde(default)]
    pub(super) projection: ProjectionStats,
    #[serde(default)]
    pub(super) prefix: PrefixCounts,
    #[serde(default)]
    pub(super) zero_after_append: u64,
    #[serde(default)]
    pub(super) effort: Option<String>,
    #[serde(default)]
    pub(super) work: Work,
    #[serde(default)]
    pub(super) same_result: u32,
    #[serde(default)]
    pub(super) generation: Option<String>,
    pub(super) at: u64,
    pub(super) finished: bool,
    pub(super) checked: Option<bool>,
    #[serde(default)]
    pub(super) host_verified: bool,
    #[serde(default)]
    pub(super) incident: Option<Incident>,
    #[serde(default)]
    pub(super) turn: Option<uuid::Uuid>,
    #[serde(default)]
    pub(super) feedback: Option<Feedback>,
    #[serde(default)]
    pub(super) tool_error_before_check: bool,
    #[serde(default)]
    pub(super) checks: u32,
    #[serde(default)]
    pub(super) first_check: Option<bool>,
    #[serde(default)]
    pub(super) rechecked_after_failure: bool,
    pub(super) requests: u64,
    pub(super) cost: Option<f64>,
    #[serde(default)]
    pub(super) partial: Option<(u64, f64)>,
    pub(super) cached: u64,
    pub(super) input: u64,
    pub(super) elapsed_ms: u64,
    pub(super) tools: u32,
    pub(super) errors: u32,
    pub(super) bad_json: u32,
    pub(super) repeated: u32,
    pub(super) folds: u32,
}

impl Activity {
    pub(super) fn clear_checks(&mut self) {
        self.checked = None;
        self.host_verified = false;
        self.first_check = None;
        self.checks = 0;
        self.rechecked_after_failure = false;
        self.tool_error_before_check = false;
    }

    fn new(rows: &[Value], usage: &Value, finished: bool, elapsed_ms: u64) -> Self {
        let r = &usage["resources"];
        let requests = r["requests"].as_u64().unwrap_or_default();
        let priced = r["priced_responses"].as_u64().unwrap_or_default();
        let estimate = r["estimated_usd"].as_f64().filter(|v| *v >= 0.0);
        let mut a = Self {
            work: Work::Conversation,
            projection: ProjectionStats::deserialize(&r["fold_stats"]).unwrap_or_default(),
            prefix: PrefixCounts::deserialize(&r["prefix_stats"]).unwrap_or_default(),
            zero_after_append: r["model"]["cache_zero_after_append"]
                .as_u64()
                .unwrap_or_default(),
            at: now(),
            finished,
            requests,
            elapsed_ms,
            cost: estimate.filter(|_| priced == requests && requests > 0),
            partial: estimate
                .filter(|_| priced > 0 && priced < requests)
                .map(|usd| (priced, usd)),
            ..Default::default()
        };
        if let (Some(input), Some(cached)) = (
            usage["cache_hit"]["input_tokens"].as_u64(),
            usage["cache_hit"]["cached_input_tokens"].as_u64(),
        ) && cached <= input
        {
            a.input = input;
            a.cached = cached;
        }
        let mut seen = HashSet::new();
        let mut pending = HashMap::new();
        let mut results = HashSet::new();
        for row in rows {
            match row["role"].as_str() {
                Some("assistant") => {
                    if let Some(result @ ("passed" | "failed")) =
                        row["_i_verification_status"].as_str()
                    {
                        a.tool_error_before_check = a.errors > 0;
                        a.first_check.get_or_insert(result == "passed");
                        a.rechecked_after_failure |= a.checked == Some(false);
                        a.checks = a.checks.saturating_add(1);
                        a.checked = Some(result == "passed");
                    }
                    for call in row["tool_calls"].as_array().into_iter().flatten() {
                        let f = &call["function"];
                        a.work = a
                            .work
                            .max(Work::classify(f["name"].as_str().unwrap_or_default()));
                        let Some(args) = f["arguments"].as_str() else {
                            continue;
                        };
                        let parsed = serde_json::from_str::<Value>(args);
                        match &parsed {
                            Err(_) => a.bad_json += 1,
                            Ok(args) if f["name"] == "context_history" => {
                                let is_fold = |op: &Value| {
                                    op["action"]
                                        .as_str()
                                        .is_some_and(|s| s == "fold" || s.starts_with("fold_"))
                                };
                                if is_fold(args)
                                    || args["action"] == "batch"
                                        && args["operations"]
                                            .as_array()
                                            .is_some_and(|ops| ops.iter().any(is_fold))
                                {
                                    a.folds += 1;
                                }
                            }
                            _ => {}
                        }
                        // Argument hashes are in-memory only, bounded per task.
                        let mut h = DefaultHasher::new();
                        f["name"].as_str().hash(&mut h);
                        match parsed {
                            Ok(value) => value.hash(&mut h),
                            Err(_) => args.hash(&mut h),
                        }
                        let hash = h.finish();
                        if seen.contains(&hash) {
                            a.repeated += 1;
                        } else if seen.len() < 512 {
                            seen.insert(hash);
                        }
                        if let Some(id) = call["id"].as_str()
                            && pending.len() < 512
                        {
                            pending.insert(id, hash);
                        }
                    }
                }
                Some("tool") => {
                    a.tools += 1;
                    let content = row["content"].as_str().unwrap_or_default();
                    // A preview alone cannot prove equality of archived results.
                    if let Some(id) = row["tool_call_id"].as_str()
                        && let Some(call) = pending.remove(id)
                        && !content.is_empty()
                        && !content.starts_with("[Tool output ")
                        && !content.contains("[truncated]")
                    {
                        let mut h = DefaultHasher::new();
                        content.hash(&mut h);
                        let pair = (call, h.finish());
                        if results.contains(&pair) {
                            a.same_result += 1;
                        } else if results.len() < 512 {
                            results.insert(pair);
                        }
                    }
                    let body = if content.starts_with("[Tool output ") {
                        content.split_once('\n').map_or("", |(_, s)| s)
                    } else {
                        content
                    };
                    if ["ERROR:", "SKIPPED:", "INTERRUPTED:"]
                        .iter()
                        .any(|s| body.starts_with(s))
                        || body.starts_with("status: ")
                            && !(["exit status: 0;", "exit code: 0;", "exit code: 0x0;"]
                                .iter()
                                .any(|s| body[8..].starts_with(s))
                                && body.contains("timed_out: false; cancelled: false;"))
                    {
                        a.errors += 1;
                    }
                }
                _ => {}
            }
        }
        a
    }
}

pub(super) fn describe(rows: &[&Activity]) -> String {
    if rows.is_empty() {
        return "Activity: no observed local tasks".into();
    }
    let sum = |f: fn(&Activity) -> u64| rows.iter().copied().map(f).map(u128::from).sum::<u128>();
    let checks = rows.iter().filter(|s| s.checked.is_some()).count();
    let passed = rows.iter().filter(|s| s.checked == Some(true)).count();
    let finished = rows.iter().filter(|s| s.finished).count();
    let denominator = sum(|s| s.input);
    let cache = if denominator > 0 {
        format!(
            "{:.1}%",
            sum(|s| s.cached) as f64 * 100.0 / denominator as f64
        )
    } else {
        "unknown".into()
    };
    let cost: Option<f64> = rows.iter().map(|s| s.cost).sum();
    let cost = cost.map_or_else(
        || {
            let priced = sum(|s| {
                if s.cost.is_some() {
                    s.requests
                } else {
                    s.partial.map_or(0, |p| p.0)
                }
            });
            let requests = sum(|s| s.requests);
            let known: f64 = rows
                .iter()
                .filter_map(|s| s.cost.or_else(|| s.partial.map(|p| p.1)))
                .sum();
            let subtotal = if priced > 0 {
                format!("; subtotal ${known:.6}")
            } else {
                String::new()
            };
            format!("unknown (incomplete pricing: {priced}/{requests} requests{subtotal})")
        },
        |usd| format!("${usd:.6}"),
    );
    let mut report = format!(
        "Activity (last {} local turns): {finished} finished, host checks {passed}/{checks}; {} requests, {:.1}s, paired cache {cache}, reference total {cost}\nTool results: {} · error/skip markers {} · malformed JSON {} · repeated calls {} (same text result {}) · fold requests {}",
        rows.len(),
        sum(|s| s.requests),
        sum(|s| s.elapsed_ms) as f64 / 1000.,
        sum(|s| s.tools.into()),
        sum(|s| s.errors.into()),
        sum(|s| s.bad_json.into()),
        sum(|s| s.repeated.into()),
        sum(|s| s.same_result.into()),
        sum(|s| s.folds.into())
    );
    if rows.iter().any(|a| {
        let p = &a.prefix;
        [p.system, p.tools, p.history, p.images, p.stable, p.unknown]
            .iter()
            .any(|n| *n > 0)
    }) {
        report.push_str(&format!("\nPrefix observations: system {}, tools {}, history {}, images {}, stable {} (zero reads {}), unknown {}",
            sum(|a|a.prefix.system),sum(|a|a.prefix.tools),sum(|a|a.prefix.history),sum(|a|a.prefix.images),sum(|a|a.prefix.stable),sum(|a|a.zero_after_append),sum(|a|a.prefix.unknown)));
    }
    let changes = sum(|a| a.projection.changes);
    if changes > 0 {
        let measured = sum(|a| a.projection.measured);
        let pairs = sum(|a| a.projection.paired_cache_reads);
        report.push_str(&format!(
            "\nFold projections: {changes}, changed prefixes {}/{} compared",
            sum(|a| a.projection.changed_prefixes),
            sum(|a| a.projection.compared_prefixes)
        ));
        if measured > 0 {
            report.push_str(&format!(
                "; estimated tokens reduced {}, restored {} ({measured}/{changes})",
                sum(|a| a.projection.estimated_reduced.unwrap_or_default()),
                sum(|a| a.projection.estimated_restored.unwrap_or_default())
            ));
        }
        if pairs > 0 {
            report.push_str(&format!(
                "; cached tokens down {}, up {} ({pairs} pairs, not causal)",
                sum(|a| a.projection.observed_read_decrease.unwrap_or_default()),
                sum(|a| a.projection.observed_read_increase.unwrap_or_default())
            ));
        }
    }
    report
}

// Report observations, not automatic capability overrides: workload and
// environment can change even for a fixed provider/model revision.
pub(super) fn shifts(rows: &[&Activity]) -> Vec<String> {
    let mut groups = BTreeMap::new();
    for row in rows {
        if let (Some(passed), Some(_)) = (row.checked, row.effort.as_ref()) {
            groups.entry(row.work).or_insert_with(Vec::new).push(passed);
        }
    }
    groups.into_iter().filter_map(|(work,checks)|{
        let last=checks.get(checks.len().checked_sub(10)?..)?;
        let rate=|slice:&[bool]|slice.iter().filter(|&&v|v).count()*20;
        let (before,after)=(rate(&last[..5]),rate(&last[5..]));
        (before.abs_diff(after)>=40).then(||format!("  {work:?}: verified success {before}% -> {after}% (5 vs 5); possible drift, recheck with synthetic probes."))
    }).collect()
}

#[test]
fn drift_uses_only_verified_like_work() {
    let mut data: Vec<_> = (0..10)
        .map(|i| Activity {
            work: Work::Edit,
            checked: Some(i < 5),
            effort: Some("auto".into()),
            ..Default::default()
        })
        .collect();
    assert!(shifts(&data.iter().collect::<Vec<_>>())[0].contains("100% -> 0%"));
    data[0].work = Work::Inspect;
    assert!(shifts(&data.iter().collect::<Vec<_>>()).is_empty());
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Feedback {
    Good,
    Bad,
    Wrong,
    Incomplete,
    Slow,
    Expensive,
}

pub(super) fn feedback(file: &Path, id: &str, label: &str) -> Result<String> {
    let id = uuid::Uuid::parse_str(id).context("use turn ID from /model history")?;
    let rating = if label == "clear" {
        None
    } else {
        Some(
            serde_json::from_value::<Feedback>(json!(label))
                .context("use good|bad|wrong|incomplete|slow|expensive|clear")?,
        )
    };
    update(file, |ledger| {
        let mut found = ledger.activity.iter_mut().filter(|a| a.turn == Some(id));
        let turn = found
            .next()
            .context("unknown or expired turn for this model")?;
        ensure!(found.next().is_none(), "ambiguous turn");
        turn.feedback = rating;
        Ok(format!(
            "Feedback {id}: {label} (local only; host checks unchanged)"
        ))
    })
}

#[derive(Default)]
pub(super) struct Evidence {
    pub passed: u64,
    pub checked: u64,
    first: u64,
    known_sequence: u64,
    initial_passes: u64,
    rechecked: u64,
    recovered: u64,
    tool_results: u64,
    error_turns: u64,
    passes_after_error: u64,
    timed_ms: Option<u64>,
    priced: Option<f64>,
}
impl Evidence {
    pub fn from_rows<'a>(rows: impl Iterator<Item = &'a Activity>) -> Self {
        Self::weighted(rows, |_| 1.).0
    }
    pub(super) fn weighted<'a>(
        rows: impl Iterator<Item = &'a Activity>,
        weight: impl Fn(&Activity) -> f64,
    ) -> (Self, Option<f64>) {
        let (mut wins, mut mass) = (0., 0.);
        let mut out = Self {
            timed_ms: Some(0),
            priced: Some(0.),
            ..Default::default()
        };
        for row in rows {
            let Some(pass) = row.checked else { continue };
            if row.requests == 0 || (!row.finished && row.turn.is_none()) {
                continue;
            }
            let w = weight(row);
            mass += w;
            if pass {
                wins += w;
            }
            out.checked += 1;
            if row.tool_error_before_check {
                out.error_turns += 1;
                out.passes_after_error += u64::from(pass);
            }
            out.tool_results += u64::from(row.tools);
            out.passed += u64::from(pass);
            out.first += u64::from(pass && row.checks == 1);
            // Older ledgers preserve only the final outcome and count.
            if let Some(first) = row
                .first_check
                .or_else(|| (row.checks == 1).then_some(pass))
            {
                out.known_sequence += 1;
                out.initial_passes += u64::from(first);
                out.rechecked += u64::from(row.rechecked_after_failure);
                out.recovered += u64::from(row.rechecked_after_failure && pass);
            }
            out.timed_ms = out
                .timed_ms
                .filter(|_| row.elapsed_ms > 0)
                .and_then(|total| total.checked_add(row.elapsed_ms));
            out.priced = out.priced.zip(row.cost).and_then(|(total, cost)| {
                (cost >= 0. && (total + cost).is_finite()).then_some(total + cost)
            });
        }
        (out, (mass > 0.).then(|| wilson(wins, mass)))
    }
    pub(super) fn ms_per_pass(&self) -> Option<u64> {
        self.timed_ms
            .filter(|_| self.passed > 0)
            .map(|total| total.div_ceil(self.passed))
    }
    pub(super) fn per_pass(&self) -> Option<f64> {
        self.priced
            .filter(|_| self.passed > 0)
            .map(|total| total / self.passed as f64)
    }
    pub(super) fn first_passes(&self) -> Option<u64> {
        (self.checked == self.known_sequence).then_some(self.first)
    }
    fn lower(&self) -> Option<f64> {
        verified_lower(self.passed, self.checked)
    }
}

pub(crate) fn verified_lower(passed: u64, checked: u64) -> Option<f64> {
    if checked == 0 || passed > checked {
        return None;
    }
    Some(wilson(passed as f64, checked as f64))
}
fn wilson(passed: f64, n: f64) -> f64 {
    let p = passed / n;
    let z = 1.96;
    ((p + z * z / (2. * n) - z * ((p * (1. - p) + z * z / (4. * n)) / n).sqrt()) / (1. + z * z / n))
        .max(0.)
}

pub(super) fn breakdown(rows: &[&Activity]) -> Vec<String> {
    fn rate(n: u64, total: u64) -> String {
        if total == 0 {
            return "unknown".into();
        }
        format!("{n}/{total} ({:.1}%)", 100. * n as f64 / total as f64)
    }
    let mut groups = BTreeMap::new();
    for &row in rows {
        groups.entry(row.work).or_insert_with(Vec::new).push(row);
    }
    groups
        .into_iter()
        .map(|(kind, group)| {
            let label = match kind {
                Work::Unknown => "unclassified",
                Work::Conversation => "conversation",
                Work::Inspect => "inspection",
                Work::Extension => "extension",
                Work::Execute => "execution",
                Work::Edit => "editing",
            };
            let e=Evidence::from_rows(group.iter().copied());
            let tools = if e.passed == 0 {
                "unknown".into()
            } else {
                format!("{:.2}", e.tool_results as f64 / e.passed as f64)
            };
            // User labels describe all rated turns, not just verified turns.
            let (mut incomplete, mut rated) = (0, 0);
            for label in group.iter().filter_map(|row| row.feedback) {
                match label {
                    Feedback::Slow | Feedback::Expensive => continue,
                    Feedback::Incomplete => incomplete += 1,
                    Feedback::Good | Feedback::Bad | Feedback::Wrong => {}
                }
                rated += 1;
            }
            let omissions = rate(incomplete, rated);
            let recovery = rate(e.passes_after_error, e.error_turns);
            let cost=e.per_pass().map_or_else(||"unknown".into(),|v|format!("${v:.6}"));
            let time=e.ms_per_pass().map_or_else(||"unknown".into(),|ms|ms.to_string());
            let confidence=e.lower().map_or_else(||"unknown".into(),|v|format!("{:.1}%",100.*v));
            let mut incidents = BTreeMap::new();
            for incident in group.iter().filter_map(|row| row.incident) {
                *incidents.entry(incident.label()).or_insert(0_u64) += 1;
            }
            let mut line = format!("  {label}: {} · verified turns {}/{} · known first-pass {} · Wilson 95% lower {} · reference USD/pass {} · reference ms/pass {time} · first check passed {} · rechecked after failure {} · passed after recheck {} · tool results/pass {tools} · rated incomplete {omissions} · pass after tool error {recovery} · reworked {} · rejected {}",describe(&group).lines().next().unwrap_or_default(),e.passed,e.checked,e.first,confidence,cost,rate(e.initial_passes,e.known_sequence),rate(e.rechecked,e.known_sequence),rate(e.recovered,e.rechecked),e.recovered,e.checked-e.passed);
            for (kind, count) in incidents {
                line.push_str(&format!(" · incident {kind} {count}"));
            }
            line
        })
        .collect()
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Incident {
    RateLimit,
    Service,
    Network,
    Cancelled,
    Budget,
    Policy,
    Tool,
    Acceptance,
    Model,
    Unknown,
}

impl Incident {
    pub fn label(self) -> &'static str {
        match self {
            Self::RateLimit => "rate_limit",
            Self::Service => "service",
            Self::Network => "network",
            Self::Cancelled => "cancelled",
            Self::Budget => "budget",
            Self::Policy => "policy",
            Self::Tool => "tool",
            Self::Acceptance => "acceptance",
            Self::Model => "model",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Clone, Copy)]
pub enum TurnEnd {
    Completed,
    VerificationFailed,
    Interrupted(Incident),
}
impl TurnEnd {
    fn reconcile(self, a: &mut Activity) {
        if !matches!(
            (self, a.checked),
            (Self::Completed, Some(true)) | (Self::VerificationFailed, Some(false))
        ) {
            a.checked = None;
        }
    }
}

/// One ID is minted at turn start, not per delivery to the activity cache.
#[derive(Clone, Copy)]
pub struct TurnId(uuid::Uuid);

impl TurnId {
    pub fn from_host(turn: Option<&str>) -> Option<Self> {
        Some(Self(match turn {
            Some(id) => uuid::Uuid::parse_str(id).ok()?,
            None => uuid::Uuid::new_v4(),
        }))
    }
}

pub struct Outcome<'a> {
    pub turn: TurnId,
    pub end: TurnEnd,
    pub elapsed_ms: u64,
    pub checks: &'a [bool],
}

impl Outcome<'_> {
    fn activity(&self, rows: &[Value], usage: &Value) -> Activity {
        let mut a = Activity::new(
            rows,
            usage,
            matches!(self.end, TurnEnd::Completed),
            self.elapsed_ms,
        );
        a.turn = Some(self.turn.0);
        self.end.reconcile(&mut a);
        // Message metadata can be forged. It may invalidate a host receipt
        // (e.g. superseded or folded history), never create one.
        let markers = rows.iter().filter_map(|r| r.get("_i_verification_status"));
        a.host_verified = a.checked.is_some()
            && self.checks.last().copied() == a.checked
            && a.checks as usize == self.checks.len()
            && markers.eq(self
                .checks
                .iter()
                .map(|&ok| if ok { "passed" } else { "failed" }));
        if !a.host_verified {
            a.clear_checks();
            a.incident = match self.end {
                TurnEnd::Completed => None,
                TurnEnd::VerificationFailed => Some(Incident::Acceptance),
                TurnEnd::Interrupted(kind) => Some(kind),
            };
        }
        a
    }
}

// Parent and child costs, timing and verification are aggregated for a turn.
// Never attribute that combined evidence to the parent profile alone.
fn single_model_turn(usage: &Value) -> bool {
    let resources = &usage["resources"];
    resources["requests"].as_u64().is_some_and(|n| n > 0)
        && ["delegate", "summary", "cache_refresh"].iter().all(|lane| {
            resources
                .get(*lane)
                .is_none_or(|lane| lane["requests"].as_u64() == Some(0))
        })
}

pub fn observe(
    scope: &str,
    model: &str,
    profile: (Option<&str>, &str),
    rows: &[Value],
    usage: &Value,
    outcome: Outcome<'_>,
) -> Result<()> {
    if !single_model_turn(usage) {
        return Ok(());
    }
    let mut a = outcome.activity(rows, usage);
    a.generation = profile.0.map(str::to_owned);
    if model_caps::valid_effort(profile.1) {
        a.effort = Some(profile.1.into());
    }
    let path = path(&AppPaths::desktop()?, scope, model)?;
    record(&path, a)
}

fn record(path: &Path, a: Activity) -> Result<()> {
    update(path, |data| {
        if data.activity.iter().any(|row| row.turn == a.turn) {
            return Ok(());
        }
        data.activity.push(a);
        if data.activity.len() > 32 {
            data.activity.remove(0);
        }
        Ok(())
    })
}

#[test]
fn delegated_turns_never_feed_the_parent_profile() {
    let mut usage = json!({"resources":{"requests":2,"priced_responses":2,"estimated_usd":0.1}});
    assert!(single_model_turn(&usage));
    usage["resources"]["delegate"] = json!({"requests":0});
    assert!(single_model_turn(&usage));
    for lane in [
        json!({"requests":1,"pending":0}),
        json!({"requests":1,"pending":1}),
        json!({}),
    ] {
        usage["resources"]["delegate"] = lane;
        assert!(!single_model_turn(&usage));
    }
    assert!(!single_model_turn(&json!({"resources":{"requests":0}})));
    for lane in ["summary", "cache_refresh"] {
        assert!(!single_model_turn(
            &json!({"resources":{"requests":2,(lane):{"requests":1}}})
        ));
    }
}

#[test]
fn receipt_replay_forged_markers_and_interruptions_cannot_create_checks() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let file = tmp.path().join("activity.json");
    let usage = json!({"resources":{"requests":2,"priced_responses":2,"estimated_usd":0.07}});
    let failed = json!({"role":"assistant","_i_verification_status":"failed"});
    let pass = json!({"role":"assistant","_i_verification_status":"passed"});
    let superseded = json!({"role":"user","_i_verification_status":"superseded"});
    let id = uuid::Uuid::new_v4().simple().to_string();
    assert!(TurnId::from_host(Some("broken")).is_none());
    let outcome = Outcome {
        turn: TurnId::from_host(Some(&id)).unwrap(),
        end: TurnEnd::Completed,
        elapsed_ms: 100,
        checks: &[false, true],
    };
    for rows in [
        vec![pass.clone()],
        vec![pass.clone(), pass.clone()],
        vec![failed.clone(), pass.clone(), superseded],
    ] {
        let a = outcome.activity(&rows, &usage);
        assert_eq!((a.checked, a.checks, a.first_check), (None, 0, None));
    }
    let rows = [failed.clone(), pass.clone()];
    record(&file, outcome.activity(&rows, &usage))?;
    let before = fs::read(&file)?;
    record(&file, outcome.activity(&rows, &usage))?;
    record(&file, outcome.activity(&[pass], &usage))?;
    assert_eq!(fs::read(&file)?, before);
    for incident in [
        Incident::RateLimit,
        Incident::Service,
        Incident::Network,
        Incident::Tool,
        Incident::Cancelled,
        Incident::Policy,
        Incident::Budget,
        Incident::Model,
        Incident::Unknown,
    ] {
        let stopped = Outcome {
            turn: TurnId::from_host(None).unwrap(),
            end: TurnEnd::Interrupted(incident),
            ..outcome
        };
        let a = stopped.activity(&rows, &usage);
        assert_eq!(a.checked, None);
        assert_eq!(json!(a)["incident"], incident.label());
        record(&file, a)?;
    }
    let blocked = Outcome {
        turn: TurnId::from_host(None).unwrap(),
        end: TurnEnd::VerificationFailed,
        checks: &[],
        ..outcome
    };
    record(
        &file,
        blocked.activity(std::slice::from_ref(&failed), &usage),
    )?;
    let denied = Outcome {
        turn: TurnId::from_host(None).unwrap(),
        checks: &[false],
        ..blocked
    };
    record(&file, denied.activity(&[failed], &usage))?;
    let data = load(&file)?;
    let e = Evidence::from_rows(data.activity.iter());
    assert_eq!((e.first_passes(), e.passed, e.checked), (Some(0), 1, 2));
    assert_eq!(e.per_pass(), Some(0.14));
    assert_eq!(e.ms_per_pass(), Some(200));
    let text = &breakdown(&data.activity.iter().collect::<Vec<_>>())[0];
    for detail in [
        "reworked 1",
        "rejected 1",
        "incident network 1",
        "incident acceptance 1",
    ] {
        assert!(text.contains(detail), "{text}");
    }
    let mut legacy = json!(data);
    legacy["activity"][0]
        .as_object_mut()
        .unwrap()
        .remove("host_verified");
    fs::write(&file, legacy.to_string())?;
    let legacy = load(&file)?;
    assert_eq!(legacy.activity[0].checked, None);
    assert_eq!(Evidence::from_rows(legacy.activity.iter()).passed, 0);
    Ok(())
}

#[test]
fn projection_report_counts_only_comparable_samples() {
    let row = Activity::new(
        &[],
        &json!({"resources":{"fold_stats":{"changes":2,"measured":1,"estimated_reduced":820,"estimated_restored":0,"paired_cache_reads":1,"observed_read_decrease":123,"observed_read_increase":0,"note":"PRIVATE"},"prefix_stats":{"history":1,"stable":1},"model":{"cache_zero_after_append":1}}}),
        true,
        0,
    );
    let label = describe(&[&row, &row]);
    assert!(label.contains("reduced 1640, restored 0 (2/4)"));
    assert!(label.contains("down 246, up 0 (2 pairs, not causal)"));
    assert!(label.contains("stable 2 (zero reads 2)"));
    assert!(!json!(row).to_string().contains("PRIVATE"));
    assert!(!describe(&[&Activity::default()]).contains("cached tokens down"));
}

#[test]
fn detects_redundant_reads_without_conflating_changed_or_partial_results() {
    let mut rows = Vec::new();
    for (n, result) in [
        "abc",
        "abc",
        "different",
        "[Tool output 1]",
        "[Tool output 1]",
    ]
    .into_iter()
    .enumerate()
    {
        let args = if n == 0 {
            r#"{ "path":"private" }"#
        } else {
            r#"{"path":"private"}"#
        };
        rows.push(json!({"role":"assistant","tool_calls":[{"id":n.to_string(),"function":{"name":"read","arguments":args}}]}));
        rows.push(json!({"role":"tool","tool_call_id":n.to_string(),"content":result}));
    }
    let read = Activity::new(&rows, &Value::Null, true, 10);
    assert_eq!((read.repeated, read.same_result), (4, 1));
    rows.push(
        json!({"role":"assistant","tool_calls":[{"function":{"name":"edit","arguments":"{}"}}]}),
    );
    let edit = Activity::new(&rows, &Value::Null, true, 10);
    let views = breakdown(&[&read, &edit]);
    assert!(views[0].contains("inspection") && views[1].contains("editing"));
    assert!(!json!(read).to_string().contains("private"));
}

#[test]
fn observes_counts_not_prompts_and_does_not_invent_missing_prices() {
    let rows = vec![
        json!({"role":"user","content":"SECRET"}),
        json!({"role":"assistant","tool_calls":[{"function":{"name":"read","arguments":"SECRET"}},{"function":{"name":"read","arguments":"SECRET"}}]}),
        json!({"role":"tool","content":"[Tool output PRIVATE]\nERROR: failed SECRET"}),
    ];
    let a = Activity::new(
        &rows,
        &json!({"resources":{"requests":2,"priced_responses":1,"estimated_usd":2.1},"cache_hit":{"input_tokens":100,"cached_input_tokens":85}}),
        false,
        12,
    );
    assert_eq!((a.errors, a.bad_json, a.repeated), (1, 2, 1));
    assert!(!json!(a).to_string().contains("SECRET"));
    let label = describe(&[&a]);
    assert!(label.contains("85.0%") && label.contains("incomplete pricing"));
    assert!(label.contains("1/2 requests; subtotal $2.100000"));
    let b = Activity::new(
        &[],
        &json!({"resources":{"requests":1,"priced_responses":1,"estimated_usd":0.4}}),
        true,
        1,
    );
    assert!(describe(&[&a, &b]).contains("2/3 requests; subtotal $2.500000"));
    assert!(describe(&[&b]).contains("reference total $0.400000"));
    assert!(!describe(&[&Activity::default()]).contains("subtotal"));
}

#[test]
fn verified_cost_includes_failures_not_unchecked_or_missing_prices() {
    let turn = |states: &[&str], usd: f64| {
        let rows = states
            .iter()
            .map(|s| json!({"role":"assistant","_i_verification_status":s,"content":"private"}))
            .collect::<Vec<_>>();
        let mut a = Activity::new(
            &rows,
            &json!({"resources":{"requests":1,"priced_responses":1,"estimated_usd":usd}}),
            states.last() == Some(&"passed"),
            10,
        );
        a.turn = Some(uuid::Uuid::new_v4());
        a
    };
    let mut rows = [
        turn(&["passed"], 1.),
        turn(&["failed", "passed"], 3.),
        turn(&["failed"], 2.),
        turn(&["pending"], 50.),
        turn(&[], 50.),
    ];
    let mut interrupted = turn(&["failed", "passed"], 10.);
    TurnEnd::Interrupted(Incident::Cancelled).reconcile(&mut interrupted);
    let mut old = turn(&["failed", "passed"], 1.);
    let mut saved = json!(old);
    saved.as_object_mut().unwrap().remove("first_check");
    saved
        .as_object_mut()
        .unwrap()
        .remove("rechecked_after_failure");
    old = serde_json::from_value(saved).unwrap();
    let mut legacy_single = serde_json::from_value::<Activity>(json!(old)).unwrap();
    legacy_single.checks = 1;
    assert!(breakdown(&[&legacy_single])[0].contains("first check passed 1/1 (100.0%)"));
    let repeated = turn(&["passed", "passed"], 1.);
    let failed = turn(&["failed", "failed"], 1.);
    let mixed = turn(&["passed", "failed", "passed"], 1.);
    let mut group = rows.iter().collect::<Vec<_>>();
    group.extend([&interrupted, &old, &repeated, &failed, &mixed]);
    let report = &breakdown(&group)[0];
    assert!(
        report.contains("first check passed 3/6 (50.0%)"),
        "{report}"
    );
    assert!(report.contains("rechecked after failure 3/6 (50.0%)"));
    assert!(report.contains("passed after recheck 2/3 (66.7%)"));
    assert!(breakdown(&[&old])[0].contains("first check passed unknown"));
    assert!(breakdown(&[&repeated])[0].contains("passed after recheck unknown"));
    let e = Evidence::from_rows(rows.iter());
    assert_eq!((e.passed, e.checked, e.first), (2, 3, 1));
    assert_eq!(e.per_pass(), Some(3.));
    assert!(breakdown(&rows.iter().collect::<Vec<_>>())[0].contains("reference ms/pass 15"));
    assert!((0.20..0.21).contains(&e.lower().unwrap()));
    assert!(Evidence::from_rows(rows[2..].iter()).per_pass().is_none());
    assert!(!json!(rows).to_string().contains("private"));
    rows[2].cost = None;
    assert!(Evidence::from_rows(rows.iter()).per_pass().is_none());
    assert!(breakdown(&rows.iter().collect::<Vec<_>>())[0].contains("USD/pass unknown"));
    assert_eq!(Evidence::from_rows(rows[2..].iter()).ms_per_pass(), None);
    rows[0].elapsed_ms = u64::MAX;
    assert_eq!(Evidence::from_rows(rows.iter()).ms_per_pass(), None);
    assert!(breakdown(&rows.iter().collect::<Vec<_>>())[0].contains("ms/pass unknown"));
}

#[test]
fn interruption_after_failed_check_does_not_count_as_rejection() {
    let mut a = Activity {
        requests: 1,
        checked: Some(false),
        ..Default::default()
    };
    assert_eq!(Evidence::from_rows([&a].into_iter()).checked, 0); // ambiguous legacy failure
    a.turn = Some(uuid::Uuid::new_v4());
    TurnEnd::VerificationFailed.reconcile(&mut a);
    assert_eq!(a.checked, Some(false));
    TurnEnd::Interrupted(Incident::Cancelled).reconcile(&mut a);
    assert_eq!(a.checked, None);
    a.checked = Some(true);
    TurnEnd::Interrupted(Incident::Cancelled).reconcile(&mut a);
    assert_eq!(a.checked, None);
}

#[test]
fn verified_tool_effort_and_user_omissions_use_distinct_denominators() {
    let sample = |checked, tools, feedback| Activity {
        checked,
        tools,
        feedback,
        finished: true,
        requests: 1,
        work: Work::Edit,
        ..Default::default()
    };
    use Feedback::*;
    let mut rows = [
        sample(Some(true), 2, Some(Good)),
        sample(Some(false), 6, Some(Wrong)),
        sample(Some(true), 1, Some(Incomplete)),
        sample(None, 100, Some(Bad)),
        sample(None, 100, Some(Slow)),
        sample(None, 100, Some(Expensive)),
        sample(None, 100, None),
        sample(Some(true), 100, Some(Incomplete)),
    ];
    rows[7].work = Work::Inspect;
    let report = breakdown(&rows.iter().collect::<Vec<_>>());
    assert!(report[0].contains("tool results/pass 100.00"));
    assert!(report[0].contains("rated incomplete 1/1 (100.0%)"));
    assert!(report[1].contains("tool results/pass 4.50"));
    assert!(report[1].contains("rated incomplete 1/4 (25.0%)"));
    let none = breakdown(&[&rows[4], &rows[5], &rows[6]]);
    assert!(none[0].contains("rated incomplete unknown"));
    assert!(breakdown(&[&rows[1]])[0].contains("tool results/pass unknown"));
}

#[test]
fn verified_recovery_requires_tool_error_before_final_check() {
    let error = json!({"role":"tool","content":"ERROR: private"});
    let pass = json!({"role":"assistant","_i_verification_status":"passed"});
    let fail = json!({"role":"assistant","_i_verification_status":"failed"});
    let sample = |rows: &[Value], end: TurnEnd| {
        let mut a = Activity::new(
            rows,
            &json!({"resources":{"requests":1}}),
            matches!(end, TurnEnd::Completed),
            10,
        );
        a.turn = Some(uuid::Uuid::new_v4());
        end.reconcile(&mut a);
        a
    };
    let recovered = sample(
        &[fail.clone(), error.clone(), error.clone(), pass.clone()],
        TurnEnd::Completed,
    );
    let rejected = sample(&[error.clone(), fail.clone()], TurnEnd::VerificationFailed);
    let late = sample(&[pass.clone(), error.clone()], TurnEnd::Completed);
    let stopped = sample(
        &[error.clone(), fail],
        TurnEnd::Interrupted(Incident::Cancelled),
    );
    let unverified = sample(&[error], TurnEnd::Completed);
    let mut legacy = json!(recovered);
    assert!(!legacy.to_string().contains("private"));
    legacy
        .as_object_mut()
        .unwrap()
        .remove("tool_error_before_check");
    let old: Activity = serde_json::from_value(legacy).unwrap();
    let mut rows = vec![&late, &stopped, &unverified, &old];
    assert!(breakdown(&rows)[0].contains("pass after tool error unknown"));
    rows.extend([&recovered, &rejected]);
    let report = &breakdown(&rows)[0];
    assert!(
        report.contains("pass after tool error 1/2 (50.0%)"),
        "{report}"
    );
    assert!(report.contains("verified turns 3/4"));
}
