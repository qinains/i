//! Content-free observations, never a quality oracle or an authorization signal.
use super::*;
use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Work {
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

pub(super) fn breakdown(rows: &[&Activity]) -> Vec<String> {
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
            format!(
                "  {label}: {}",
                describe(&group).lines().next().unwrap_or_default()
            )
        })
        .collect()
}

pub fn observe(
    scope: &str,
    model: &str,
    profile: (Option<&str>, &str),
    rows: &[Value],
    usage: &Value,
    finished: bool,
    elapsed_ms: u64,
) -> Result<()> {
    let mut a = Activity::new(rows, usage, finished, elapsed_ms);
    a.generation = profile.0.map(str::to_owned);
    if matches!(
        profile.1,
        "none" | "auto" | "minimal" | "low" | "medium" | "high" | "xhigh" | "max" | "ultra"
    ) {
        a.effort = Some(profile.1.into());
    }
    if a.requests == 0 {
        return Ok(());
    }
    let path = path(&AppPaths::desktop()?, scope, model)?;
    update(&path, |data| {
        data.activity.push(a);
        if data.activity.len() > 32 {
            data.activity.remove(0);
        }
        Ok(())
    })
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
