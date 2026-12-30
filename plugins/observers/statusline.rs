//! Renders a single line from host-provided, non-secret console state.
pub use super::settings::{Bottom, Layout, Notifications, ScreenMode, Top};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct ContextMeter {
    changes: Option<u64>,
    display_estimate: Option<u64>,
    used: u64,
    capacity: u64,
    state: Option<ContextState>,
    source: Option<ContextSource>,
    image_count: Option<u64>,
    image_tokens_per_part: Option<u64>,
    image_count_estimated: Option<u64>,
    usage_prefix_messages: Option<u64>,
    measured_image_tokens: Option<u64>,
    pub text_sizes: Option<TextSizes>,
}
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub struct TextSizes {
    pub system: u64,
    pub user: u64,
    pub assistant: u64,
    pub tool_arguments: u64,
    pub tool: u64,
}
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum ContextState {
    WithinBudget,
    FoldThreshold,
    HardLimit,
}
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
enum ContextSource {
    #[serde(rename = "usage+estimate")]
    Usage,
    #[serde(rename = "estimate")]
    Bytes,
    #[serde(other)]
    Other,
}

impl ContextMeter {
    pub fn parse(bytes: &[u8]) -> Option<Self> {
        let meter = serde_json::from_slice::<Self>(bytes).ok()?;
        (meter.capacity > 0 || meter.used == 0).then_some(meter)
    }

    fn display(self) -> String {
        if self.capacity == 0 {
            return "Ctx --".into();
        }
        let suffix = match self.state {
            Some(ContextState::FoldThreshold) => " (fold threshold)",
            Some(ContextState::HardLimit) => " (hard limit)",
            _ => "",
        };
        let folded = self
            .changes
            .filter(|n| *n > 0)
            .map(|n| format!(" ↓{n}"))
            .unwrap_or_default();
        format!(
            "Ctx {:.0}%{suffix}{folded}",
            self.display_estimate.unwrap_or(self.used) as f64 / self.capacity as f64 * 100.0
        )
    }

    fn details(self) -> String {
        if self.capacity == 0 {
            return self.display();
        }
        let source = match self.source {
            Some(ContextSource::Usage) => "provider usage + estimated new content",
            Some(ContextSource::Bytes) => "conservative UTF-8 byte estimate",
            _ => "estimated",
        };
        let mut line = format!(
            "Latest context estimate: {} / {} ({source})",
            self.used, self.capacity
        );
        if let Some(display) = self.display_estimate {
            line.push_str(&format!(
                "\nCtx ≈ {display} / {} · UTF-8 ≤ {}",
                self.capacity, self.used
            ));
        }
        if let Some(count) = self.image_count {
            line.push_str(&format!("\nImages in request history: {count}"));
            if count > 0
                && let Some(per_image) = self.image_tokens_per_part
            {
                line.push_str(&format!(
                    "; uncalibrated budget {per_image} each (not billed usage)"
                ));
            }
        }
        if let (Some(prefix), Some(estimated)) =
            (self.usage_prefix_messages, self.image_count_estimated)
        {
            line.push_str(&format!("\nMeasured prefix: {prefix} messages; {estimated} image(s) use the per-image estimate"));
        }
        if let Some(tokens) = self.measured_image_tokens {
            line.push_str(&format!(
                "\nMeasured single-image sample: {tokens} tokens; reused only for that exact image"
            ));
        }
        line
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq)]
pub struct Resources {
    requests: u64,
    cache_read_discount_usd: Option<f64>,
    request_limit: Option<u64>,
    estimated_usd: Option<f64>,
    priced_responses: u64,
    price_limit_usd: Option<f64>,
    last_usage: Option<LastUsage>,
    last_main_usage: Option<LastUsage>,
    model: Option<Lane>,
    cache_refresh: Option<Lane>,
    summary: Option<Lane>,
    delegate: Option<Lane>,
    fold_stats: Option<FoldStats>,
    prefix: Option<Prefix>,
    prefix_stats: Option<PrefixStats>,
    reported_image_input: Option<ImageUsage>,
}
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq)]
struct FoldStats {
    provider_input_pair: Option<(u64, u64)>,
    changes: u64,
    estimated_reduced: Option<u64>,
    estimated_restored: Option<u64>,
}
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq)]
struct PrefixStats {
    http_body_samples: Option<u64>,
    stable: u64,
    system: u64,
    tools: u64,
    history: u64,
    images: u64,
    unknown: u64,
    paired: u64,
    basis_points: Option<u16>,
}
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq)]
struct ImageUsage {
    tokens: Option<u64>,
    reported_responses: u64,
}
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq)]
struct Lane {
    input: Option<ImageUsage>,
    output: Option<ImageUsage>,
    paired_input: Option<u64>,
    paired_cached: Option<u64>,
    requests: u64,
    responses: u64,
    cache_basis_points: Option<u16>,
    cache_paired_responses: u64,
    #[serde(default)]
    cache_zero_reads: u64,
    #[serde(default)]
    cache_zero_after_append: u64,
    priced_responses: Option<u64>,
    estimated_usd: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pending: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reserved_micros: Option<u64>,
}
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq)]
struct Prefix {
    body_bytes: Option<u64>,
    body_bytes_delta: Option<i64>,
    system_unchanged: Option<bool>,
    tool_schema_unchanged: Option<bool>,
    compared_prefix_items: Option<u64>,
    input_items: u64,
    prefix_scan_capped: bool,
    first_change: Option<PrefixChange>,
    first_changed_item: Option<u64>,
    first_changed_tool: Option<ToolChange>,
    image_changed: Option<bool>,
}
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq)]
struct ToolChange {
    index: u64,
    kind: ToolChangeKind,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "snake_case")]
enum ToolChangeKind {
    Schema,
    NameOrOrder,
    Added,
    Removed,
}
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "snake_case")]
enum PrefixChange {
    System,
    Tools,
    History,
    HistoryShortened,
    ScanCapped,
    AppendOnly,
}
#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq)]
struct LastUsage {
    input: Option<u64>,
    cached: Option<u64>,
    output: Option<u64>,
}
impl Resources {
    pub fn provider_input_pair(self) -> Option<(u64, u64)> {
        self.fold_stats?.provider_input_pair
    }
    pub fn fold_totals(self) -> Option<(u64, Option<u64>, Option<u64>)> {
        self.fold_stats
            .map(|s| (s.changes, s.estimated_reduced, s.estimated_restored))
    }
    #[cfg(unix)]
    pub fn share_meter(self, elapsed: std::time::Duration, slots: &[Slot]) -> Value {
        serde_json::json!({
            "elapsed_seconds":elapsed.as_secs(),
            "requests": self.requests,
            "estimated_usd": self.estimated_usd,
            "priced_responses":self.priced_responses,
            "slots":slots,
            "last_usage":self.last_usage
        })
    }
    pub fn parse(bytes: &[u8]) -> Option<Self> {
        serde_json::from_slice(bytes).ok().filter(Self::valid)
    }

    fn valid(&self) -> bool {
        self.requests > 0
            && self.priced_responses <= self.requests
            && self
                .request_limit
                .is_none_or(|limit| limit >= self.requests)
            && self
                .estimated_usd
                .is_none_or(|value| value.is_finite() && value >= 0.0)
            && self
                .price_limit_usd
                .is_none_or(|value| value.is_finite() && value > 0.0)
    }

    fn display(self) -> String {
        let count = self.request_limit.map_or_else(
            || self.requests.to_string(),
            |max| format!("{}/{max}", self.requests),
        );
        let mut label = format!("Req {count}");
        if let Some(cost) = self.estimated_usd {
            label.push_str(&format!(" \u{b7} Est. ${cost:.4}"));
        }
        if self.priced_responses < self.requests {
            label.push_str(&format!(
                " \u{b7} Priced {}/{}",
                self.priced_responses, self.requests
            ));
        }
        if let Some(limit) = self.price_limit_usd {
            label.push_str(&format!(" \u{b7} Soft cap ${limit:.4}"));
        }
        if let Some(summary) = self.summary.filter(|lane| lane.requests > 0) {
            label.push_str(&format!(" · Summary {}", summary.requests));
        }
        if let Some(delegate) = self.delegate.filter(|lane| lane.requests > 0) {
            label.push_str(&format!(" · Delegated {}", delegate.requests));
        }
        label
    }
}

pub fn detail(context: Option<ContextMeter>, resources: Option<Resources>) -> String {
    let tokens = |v: Option<u64>| v.map_or_else(|| "not reported".into(), |n| n.to_string());
    let mut lines =
        vec![context.map_or_else(|| "Context estimate: unknown".into(), ContextMeter::details)];
    if let Some(resources) = resources {
        if let Some(LastUsage {
            input: Some(input),
            cached: Some(cached),
            ..
        }) = resources.last_main_usage.or(resources.last_usage)
            && input > 0
            && cached <= input
        {
            lines.push(format!(
                "Last request: provider cache {:.1}% ({cached}/{input} input tokens){}",
                cached as f64 * 100.0 / input as f64,
                if resources.last_main_usage.is_some() {
                    " · main model"
                } else {
                    ""
                }
            ));
        }
        if let Some(image) = resources.reported_image_input.and_then(|value| {
            value
                .tokens
                .map(|tokens| (tokens, value.reported_responses))
        }) {
            lines.push(format!(
                "Provider-reported image input: {} tokens ({} responses)",
                image.0, image.1
            ));
        }
        for (label, lane) in [
            ("Task", resources.model),
            ("Summary", resources.summary),
            ("Delegated", resources.delegate),
        ] {
            if let Some(lane) = lane.filter(|lane| lane.requests > 0) {
                let cache = lane.cache_basis_points.map_or_else(
                    || "not reported".into(),
                    |bps| {
                        format!(
                            "{:.1}% ({}/{} responses)",
                            f64::from(bps) / 100.0,
                            lane.cache_paired_responses,
                            lane.responses
                        )
                    },
                );
                let coverage = lane
                    .priced_responses
                    .filter(|n| *n < lane.requests)
                    .map(|n| format!(" (priced {n}/{})", lane.requests))
                    .unwrap_or_default();
                let cost = lane.estimated_usd.map_or_else(String::new, |usd| {
                    format!("; reference cost ${usd:.6}{coverage}")
                });
                lines.push(format!(
                    "{label}: {} requests; provider cache {cache}{cost}",
                    lane.requests
                ));
                if let Some(pending) = lane.pending.filter(|n| *n > 0 && *n <= lane.requests) {
                    lines.push(format!("{label}: {pending} awaiting confirmation"));
                }
                if let (Some(input), Some(cached)) = (lane.paired_input, lane.paired_cached)
                    && input > 0
                    && cached <= input
                    && lane.cache_paired_responses > 0
                {
                    lines.push(format!("{label} paired tokens: {cached} cached / {input} input; {} not read from cache", input - cached));
                }
                if lane.cache_zero_reads > 0 {
                    let mut line = format!(
                        "{label}: {} responses with zero cached tokens",
                        lane.cache_zero_reads
                    );
                    if lane.cache_zero_after_append > 0 {
                        line.push_str(&format!(
                            "; {} after append-only changes",
                            lane.cache_zero_after_append
                        ));
                    }
                    lines.push(line);
                }
            }
        }
        if let Some(delta) = resources
            .cache_read_discount_usd
            .filter(|_| resources.priced_responses > 0)
        {
            lines.push(format!(
                "Cache read discount: ${delta:.8} (already included; priced {}/{})",
                resources.priced_responses, resources.requests
            ));
        }
        if let Some(model) = resources.model.filter(|m| m.responses > 0) {
            let coverage = match resources.prefix_stats.and_then(|s| s.http_body_samples) {
                Some(n) if n <= model.responses => {
                    format!("{n}/{} model responses sampled", model.responses)
                }
                _ => "not reported".into(),
            };
            lines.push(format!("HTTP body audit: {coverage}"));
        }
        if let Some(prefix) = resources.prefix
            && let Some(size) = prefix.body_bytes
        {
            let delta = prefix.body_bytes_delta.map_or_else(
                || "delta unavailable".to_string(),
                |d| format!("delta {d:+} B"),
            );
            lines.push(format!("Last model JSON body: {size} B ({delta})"));
        } else if resources.model.is_some_and(|m| m.responses > 0) {
            lines.push("Last model JSON body: unavailable".into());
        }
        if let Some(s) = resources.prefix_stats {
            let compared = [s.stable, s.system, s.tools, s.history, s.images]
                .into_iter()
                .fold(0u64, u64::saturating_add);
            if compared > 0 {
                lines.push(format!("Turn prefix: {}/{} stable; first changes: system {}, tools {}, history {}, images {}; unknown {}",
                    s.stable,compared,s.system,s.tools,s.history,s.images,s.unknown));
                if let Some(bps) = s.basis_points {
                    lines.push(format!(
                        "Provider cache on stable prefixes: {:.1}% ({}/{} responses)",
                        f64::from(bps) / 100.,
                        s.paired,
                        s.stable
                    ));
                } else if s.stable > 0 {
                    lines.push("Provider cache on stable prefixes: not reported".into());
                }
            } else if s.unknown > 0 {
                lines.push(format!("Turn prefix: {} unknown comparisons", s.unknown));
            }
        }
        if let Some(prefix) = resources.prefix
            && let Some(shared) = prefix.compared_prefix_items
        {
            let change = |flag| match flag {
                Some(true) => "unchanged",
                Some(false) => "changed",
                None => "unknown",
            };
            lines.push(format!(
                "Local comparison (not a cache hit): system {}; tools {}",
                change(prefix.system_unchanged),
                change(prefix.tool_schema_unchanged)
            ));
            if let Some(tool) = prefix.first_changed_tool {
                let kind = match tool.kind {
                    ToolChangeKind::Schema => "schema changed",
                    ToolChangeKind::NameOrOrder => "name or order changed",
                    ToolChangeKind::Added => "added",
                    ToolChangeKind::Removed => "removed",
                };
                lines.push(format!("First differing tool index {}: {kind}", tool.index));
            }
            let reason = match prefix.first_change {
                Some(PrefixChange::System) => "system instructions changed",
                Some(PrefixChange::Tools) => "tool schemas changed",
                Some(PrefixChange::History) => "history changed",
                Some(PrefixChange::HistoryShortened) => "history shortened",
                Some(PrefixChange::ScanCapped) => "scan limit reached",
                Some(PrefixChange::AppendOnly) => "append only",
                None => "no change in compared input",
            };
            lines.push(format!(
                "Wire prefix: {shared}/{} items ({reason}{}{}{})",
                prefix.input_items,
                prefix
                    .first_changed_item
                    .map(|index| format!("; first differing index {index}"))
                    .unwrap_or_default(),
                if prefix.image_changed == Some(true) {
                    "; image changed"
                } else {
                    ""
                },
                if prefix.prefix_scan_capped {
                    "; scan capped"
                } else {
                    ""
                }
            ));
        }
        if let Some(last) = resources.last_usage {
            lines.push(format!(
                "Last provider response: input {}; cached input {}; output {}",
                tokens(last.input),
                tokens(last.cached),
                tokens(last.output)
            ));
        } else {
            lines.push("Last provider response: usage not available".into());
        }
        lines.push(resources.display());
    } else {
        lines.push("No usage reported for the current task".into());
    }
    lines.join("\n")
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Slot {
    label: String,
    bps: Option<u16>,
    paired: u64,
    responses: u64,
}
impl Slot {
    fn valid(&self) -> bool {
        !self.label.trim().is_empty()
            && self.label.len() <= 20
            && self
                .label
                .bytes()
                .all(|c| c.is_ascii_graphic() || c == b' ')
            && self.responses > 0
            && self.paired <= self.responses
            && self.bps.is_none_or(|n| n <= 10_000)
            && (self.paired == 0) == self.bps.is_none()
    }
    fn display(&self) -> String {
        if let Some(bps) = self.bps {
            let mut text = if self.label.eq_ignore_ascii_case("cache") && bps % 100 != 0 {
                if bps >= 9995 {
                    format!("{} <100%", self.label)
                } else if bps < 5 {
                    format!("{} <0.1%", self.label)
                } else {
                    format!("{} {:.1}%", self.label, f64::from(bps) / 100.0)
                }
            } else {
                format!("{} {}%", self.label, (u32::from(bps) + 50) / 100)
            };
            if self.paired < self.responses {
                text.push_str(&format!(" ({}/{})", self.paired, self.responses));
            }
            text
        } else {
            format!("{}:n/a", self.label)
        }
    }
}
pub fn parse(bytes: &[u8]) -> Option<Vec<Slot>> {
    let slots: Vec<Slot> = serde_json::from_slice(bytes).ok()?;
    (!slots.is_empty() && slots.len() <= 4 && slots.iter().all(Slot::valid)).then_some(slots)
}

fn field(data: &Value, key: &str) -> String {
    data[key]
        .as_str()
        .unwrap_or_default()
        .chars()
        .filter(|c| !c.is_control())
        .take(100)
        .collect::<String>()
        .trim()
        .to_owned()
}

pub fn render(data: &Value) -> String {
    let mut line = String::new();
    let mut previous = None;
    for (kind, label) in items(data, &Layout::default().bottom) {
        line.push_str(separator(previous, kind));
        line.push_str(&label);
        previous = Some(kind);
    }
    line
}

pub fn separator(previous: Option<Bottom>, kind: Bottom) -> &'static str {
    match (previous, kind) {
        (None, _) => "",
        (Some(Bottom::Session), Bottom::Approval) => " ",
        (Some(Bottom::Project), Bottom::Git) => "/",
        _ => " · ",
    }
}

pub fn parts(data: &Value, fields: &[Bottom]) -> Vec<String> {
    items(data, fields)
        .into_iter()
        .map(|(_, label)| label)
        .collect()
}

pub fn items(data: &Value, fields: &[Bottom]) -> Vec<(Bottom, String)> {
    let model = field(data, "model");
    let effort = field(data, "effort");
    let session = field(data, "session");
    let mut name = unicode_segmentation::UnicodeSegmentation::graphemes(session.as_str(), true);
    let mut title = name.by_ref().take(11).collect::<String>();
    if let Some(last) = name.next() {
        title.push_str(if name.next().is_some() { "…" } else { last });
    }
    let approval = field(data, "approval");
    let project = field(data, "project");
    let meter = serde_json::from_value::<ContextMeter>(data["context"].clone())
        .ok()
        .filter(|meter| meter.capacity > 0 || meter.used == 0);
    let resources = serde_json::from_value::<Resources>(data["resources"].clone())
        .ok()
        .filter(Resources::valid);
    let mut parts = Vec::new();
    use Bottom::*;
    for selected in fields {
        let part = match selected {
            Quota => serde_json::from_value::<Vec<super::codex_usage::Window>>(
                data["codex_usage"].clone(),
            )
            .ok()
            .and_then(|windows| super::codex_usage::footer(&windows)),
            Cache => {
                let before = parts.len();
                for value in data["slots"].as_array().into_iter().flatten().take(4) {
                    if let Ok(slot) = serde_json::from_value::<Slot>(value.clone())
                        && slot.valid()
                    {
                        // The wire slot remains the latest response. Use the model lane's
                        // token-weighted totals, never an average of per-response rates.
                        let mut shown = slot;
                        if data["cache_last_request"] != true
                            && shown.label.eq_ignore_ascii_case("cache")
                            && let Some(lane) = resources.and_then(|r| r.model)
                            && lane.responses > 0
                        {
                            shown.bps = lane.cache_basis_points;
                            shown.paired = lane.cache_paired_responses;
                            shown.responses = lane.responses;
                            if !shown.valid() {
                                shown.bps = None;
                                shown.paired = 0;
                            }
                        }
                        parts.push((*selected, shown.display()));
                    }
                }
                (parts.len() == before && data["show_provider_stats"] == true)
                    .then(|| "Stats:--".into())
            }
            Context => meter.map(ContextMeter::display),
            Images => meter
                .and_then(|m| m.image_count)
                .filter(|n| *n > 0)
                .map(|n| format!("Img:{n}")),
            Requests => resources.map(|r| {
                r.request_limit.map_or_else(
                    || format!("Req:{}", r.requests),
                    |limit| format!("Req:{}/{limit}", r.requests),
                )
            }),
            Cost => resources
                .and_then(|r| r.estimated_usd)
                .map(|cost| match cost {
                    x if x > 0. && x < 0.0001 => "<$0.0001".into(),
                    x if x < 0.01 => format!("~${x:.4}"),
                    x if x < 1. => format!("~${x:.3}"),
                    x => format!("~${x:.2}"),
                }),
            Pricing => resources
                .filter(|r| r.priced_responses < r.requests)
                .map(|r| format!("Priced:{}/{}", r.priced_responses, r.requests)),
            Budget => resources
                .and_then(|r| r.price_limit_usd)
                .map(|limit| format!("SoftCap:${limit:.4}")),
            Compression => resources.and_then(|r| r.fold_stats).map(|stats| {
                match (stats.estimated_reduced, stats.estimated_restored) {
                    (Some(a), Some(b)) => format!("Fold ~{:+}t", i128::from(b) - i128::from(a)),
                    _ => format!("Fold ×{}", stats.changes),
                }
            }),
            Summary => resources
                .and_then(|r| r.summary)
                .filter(|lane| lane.requests > 0)
                .map(|lane| format!("Summary:{}", lane.requests)),
            Model => (!model.is_empty()).then(|| {
                let mut label = model.clone();
                if let Some(id) = model.strip_prefix("gpt-")
                    && id.starts_with(|c: char| c.is_ascii_digit())
                {
                    label.replace_range(..3, "GPT");
                    if let Some((version, variant)) = id.split_once('-')
                        && matches!(variant, "astra" | "sol" | "luna")
                    {
                        let start = 5 + version.len();
                        label[start..start + 1].make_ascii_uppercase();
                    }
                }
                if !effort.is_empty() {
                    label.push(' ');
                    label.push_str(&effort);
                }
                label
            }),
            Project => (!project.is_empty()).then(|| project.clone()),
            Git => {
                let branch = field(data, "git");
                (!branch.is_empty()).then_some(branch)
            }
            Session => (!title.is_empty()).then(|| title.clone()),
            Approval => {
                matches!(approval.as_str(), "ask" | "auto").then(|| format!("[{approval}]"))
            }
        };
        if let Some(part) = part {
            parts.push((*selected, part));
        }
    }
    parts
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn config_toggle_persists_selection_order_and_icon_preference() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path();
        let empty = Layout::toggle(path, "clear").unwrap();
        assert!(empty.notifications.done);
        Layout::toggle(path, "notify:done").unwrap();
        let alerts = Layout::load(path).unwrap().notifications;
        assert!(!alerts.done && alerts.question && alerts.approval && alerts.failed);
        assert!(Layout::toggle(path, "notify:unknown").is_err());
        assert!(empty.top.is_empty() && empty.bottom.is_empty());
        Layout::toggle(path, "top:tool").unwrap();
        Layout::toggle(path, "top:session").unwrap();
        Layout::toggle(path, "bottom:model").unwrap();
        Layout::toggle(path, "emoji").unwrap();
        let saved = Layout::load(path).unwrap();
        assert!(
            saved
                .options()
                .iter()
                .any(|(label, value)| value == "top:tool" && label.contains("tool / model"))
        );
        assert_eq!(
            saved.timings(["S".into(), "T".into(), "X".into()]).unwrap(),
            ["X", "S"]
        );
        assert!(!saved.emoji);
        for expected in [ScreenMode::Fullscreen, ScreenMode::Inline, ScreenMode::Auto] {
            Layout::toggle(path, "screen").unwrap();
            let current = Layout::load(path).unwrap();
            assert_eq!(current.screen, expected);
            assert!(!current.emoji);
        }
        assert!(Layout::toggle(path, "top:unknown").is_err());
        assert!(!Layout::load(path).unwrap().emoji);
    }

    #[test]
    fn cache_mode_uses_weighted_main_totals_and_preserves_last_slot() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path();
        std::fs::write(path.join("statusline.json"), r#"{"bottom":["cache"]}"#).unwrap();
        let mut data = json!({
            "slots":[{"label":"Cache","bps":0,"paired":1,"responses":1},
                     {"label":"Other","bps":5000,"paired":1,"responses":1}],
            "resources":{"requests":4,"priced_responses":0,
                "model":{"requests":3,"responses":3,"cache_paired_responses":2,
                         "cache_basis_points":9880,"paired_input":10000,"paired_cached":9880},
                "summary":{"requests":1,"responses":1,"cache_paired_responses":1,"cache_basis_points":10000}}
        });
        let render = |data: &Value| parts(data, &[Bottom::Cache]);
        assert!(!Layout::load(path).unwrap().cache_last_request);
        assert_eq!(render(&data), ["Cache 98.8% (2/3)", "Other 50%"]);
        Layout::toggle(path, "cache_last_request").unwrap();
        data["cache_last_request"] = json!(Layout::load(path).unwrap().cache_last_request);
        assert_eq!(render(&data), ["Cache 0%", "Other 50%"]);
        data["slots"][0]["bps"] = Value::Null;
        data["slots"][0]["paired"] = json!(0);
        assert_eq!(render(&data)[0], "Cache:n/a");
        data["cache_last_request"] = json!(
            Layout::toggle(path, "reset_bottom")
                .unwrap()
                .cache_last_request
        );
        assert_eq!(render(&data)[0], "Cache 98.8% (2/3)");
        data["resources"]["model"]["cache_paired_responses"] = json!(0);
        data["resources"]["model"]["cache_basis_points"] = Value::Null;
        assert_eq!(render(&data)[0], "Cache:n/a");
    }

    #[test]
    fn custom_fields_keep_order_and_hide_unselected_values() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path();
        Layout::save_command(path, &["top", "tool", "session"]).unwrap();
        Layout::save_command(path, &["bottom", "project", "model", "cost"]).unwrap();
        let layout = Layout::load(path).unwrap();
        assert_eq!(
            layout
                .timings(["S".into(), "T".into(), "X".into()])
                .unwrap(),
            ["X", "S"]
        );
        let data = json!({"project":"repo","model":"fixture","approval":"ask","context":{"used":0,"capacity":0},
            "resources":{"requests":1,"estimated_usd":0.0123,"priced_responses":1}});
        assert_eq!(parts(&data, &layout.bottom), ["repo", "fixture", "~$0.012"]);
        assert!(Layout::save_command(path, &["bottom", "model", "model"]).is_err());
        assert_eq!(
            parts(&data, &Layout::load(path).unwrap().bottom),
            parts(&data, &layout.bottom)
        );
        assert!(
            Layout::save_command(path, &["top", "off"])
                .unwrap()
                .timings(["S".into(), "T".into(), "X".into()])
                .is_none()
        );
    }

    #[test]
    fn category_resets_leave_other_preferences_intact() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path();
        for key in [
            "clear",
            "screen",
            "emoji",
            "title_status",
            "title_animation",
            "notify:done",
            "background_bell",
        ] {
            Layout::toggle(path, key).unwrap();
        }
        let appearance = Layout::toggle(path, "reset_appearance").unwrap();
        assert!(appearance.emoji && appearance.title_status && appearance.title_animation);
        assert!(!appearance.background_bell && !appearance.notifications.done);
        Layout::toggle(path, "emoji").unwrap();
        let alerts = Layout::toggle(path, "reset_notifications").unwrap();
        assert!(alerts.background_bell && alerts.notifications.done && !alerts.emoji);
        assert!(alerts.top.is_empty() && alerts.bottom.is_empty());
        let restored = Layout::toggle(path, "reset_bottom").unwrap();
        assert_eq!(
            serde_json::json!(restored.bottom),
            json!([
                "model", "quota", "project", "git", "context", "cache", "cost", "session",
                "approval"
            ])
        );
    }

    #[test]
    fn restoring_one_line_preserves_the_other_and_appearance() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path();
        Layout::toggle(path, "clear").unwrap();
        Layout::toggle(path, "emoji").unwrap();
        Layout::toggle(path, "top:turn").unwrap();
        let bottom = Layout::toggle(path, "reset_bottom").unwrap();
        assert!(bottom.bottom == Layout::default().bottom && bottom.top == [Top::Turn]);
        assert!(!bottom.emoji);
        Layout::toggle(path, "bottom:git").unwrap();
        let top = Layout::toggle(path, "reset_top").unwrap();
        assert!(top.top == Layout::default().top && !top.bottom.contains(&Bottom::Git));
        assert!(!Layout::load(path).unwrap().emoji);
    }

    #[test]
    fn only_known_display_fields_are_rendered() {
        assert_eq!(
            render(&json!({
                "model":"gpt-6.3-astra","effort":"medium","git":"main",
                "project":"repo",
                "slots":[{"label":"Cache","bps":8400,"paired":1,"responses":1}],
                "resources":{"requests":1,"estimated_usd":0.0123,"priced_responses":1},
                "context":{"used":93000,"capacity":100000},
                "codex_usage":[{"usedPercent":38,"windowDurationMins":10080},{"usedPercent":8,"windowDurationMins":300}],
                "session":"Main","approval":"auto"
            })),
            "GPT-6.3-Astra medium · 7d 62% left · repo/main · Ctx 93% · Cache 84% · ~$0.012 · Main [auto]"
        );
        assert_eq!(
            render(
                &json!({"model":"gpt-local\u{1b}\n","effort":"high","session":"build","approval":"auto","token":"ignored"})
            ),
            "gpt-local high · build [auto]"
        );
        assert_eq!(render(&json!({"approval":"unknown"})), "");
        assert_eq!(
            render(&json!({"model":"m","git":"topic/one","session":"build"})),
            "m · topic/one · build"
        );
        assert_eq!(
            render(&json!({"session":"1234567890👩‍💻中"})),
            "1234567890👩‍💻中"
        );
        assert_eq!(
            render(&json!({"session":"1234567890👩‍💻中文"})),
            "1234567890👩‍💻…"
        );
    }

    #[test]
    fn generic_slot_display_exposes_partial_coverage_and_never_invents_zero() {
        let slot = |label, bps, paired, responses| {
            parts(
                &json!({"slots":[{"label":label,"bps":bps,"paired":paired,"responses":responses}]}),
                &[Bottom::Cache],
            )
            .join(" ")
        };
        assert_eq!(slot("Cache", Some(2575), 1, 2), "Cache 25.8% (1/2)");
        assert_eq!(slot("Cache", Some(9999), 1, 1), "Cache <100%");
        assert_eq!(slot("Cache", None, 0, 2), "Cache:n/a");
        assert_eq!(slot("Other", Some(0), 2, 2), "Other 0%");
        assert_eq!(slot("Cache", Some(13000), 1, 1), "");
        assert_eq!(
            parts(
                &json!({"model":"fixture","show_provider_stats":true}),
                &[Bottom::Cache]
            ),
            ["Stats:--"]
        );
    }

    #[test]
    fn delegated_receipts_survive_the_console_round_trip() {
        let frame = json!({"requests":3,"priced_responses":2,"estimated_usd":0.5,
            "delegate":{"requests":2,"responses":1,"cache_paired_responses":0,
                "pending":1,"reserved_micros":425,"estimated_usd":0.25,"priced_responses":1,
                "input":{"tokens":4,"reported_responses":1},"output":{"tokens":3,"reported_responses":1}}});
        let meter = Resources::parse(frame.to_string().as_bytes()).unwrap();
        let saved = json!(meter);
        for (key, value) in frame["delegate"].as_object().unwrap() {
            assert_eq!(saved["delegate"][key], *value, "{key}");
        }
        let text = detail(None, Some(meter));
        assert!(text.contains("Delegated: 2 requests; provider cache not reported; reference cost $0.250000 (priced 1/2)"));
        assert!(text.contains("Delegated: 1 awaiting confirmation"));
        assert!(text.contains(" · Delegated 2"));
    }

    #[test]
    fn resource_meter_distinguishes_unknown_window_and_reference_cost_soft_cap() {
        let data = json!({"context":{"used":0,"capacity":0},"resources":{
            "requests":2,"request_limit":8,"estimated_usd":0.014,"priced_responses":1,"price_limit_usd":0.05
        }});
        assert_eq!(render(&data), "Ctx -- · ~$0.014");
        let mut folded = data.clone();
        folded["resources"]["fold_stats"] =
            json!({"changes":2,"estimated_reduced":900,"estimated_restored":200});
        assert_eq!(parts(&folded, &[Bottom::Compression]), ["Fold ~-700t"]);
        assert_eq!(render(&folded), render(&data));
        let output = parts(
            &data,
            &[
                Bottom::Context,
                Bottom::Requests,
                Bottom::Cost,
                Bottom::Pricing,
                Bottom::Budget,
            ],
        )
        .join(" ");
        assert_eq!(output, "Ctx -- Req:2/8 ~$0.014 Priced:1/2 SoftCap:$0.0500");
    }

    #[test]
    fn cache_diagnostics_separate_partial_usage_and_structural_match() {
        let report = json!({"requests":2,"priced_responses":1,"cache_read_discount_usd":-0.01,
            "model":{"requests":2,"responses":2,"cache_paired_responses":1,"cache_basis_points":2500,"paired_cached":10,"paired_input":40},
            "prefix":{"compared_prefix_items":4,"input_items":6,"prefix_scan_capped":false,"system_unchanged":true,"tool_schema_unchanged":false,"first_change":"tools","first_changed_tool":{"index":2,"kind":"schema"}}});
        let text = detail(None, Resources::parse(report.to_string().as_bytes()));
        assert!(text.contains("25.0% (1/2 responses)"));
        assert!(text.contains("10 cached / 40 input; 30 not read"));
        assert!(text.contains("$-0.01000000 (already included; priced 1/2)"));
        assert!(text.contains("system unchanged; tools changed"));
        assert!(text.contains("First differing tool index 2: schema changed"));
    }

    #[test]
    fn http_body_delta_distinguishes_unavailable_and_zero() {
        let mut report = json!({"requests":2,"priced_responses":0,
            "model":{"requests":2,"responses":2,"cache_paired_responses":0},
            "prefix_stats":{"http_body_samples":0,"stable":0,"system":0,"tools":0,"history":0,"images":0,"unknown":0,"paired":0}});
        let render =
            |data: &serde_json::Value| detail(None, Resources::parse(data.to_string().as_bytes()));
        let missing = render(&report);
        assert!(missing.contains("0/2 model responses sampled"));
        assert!(missing.contains("JSON body: unavailable"));
        assert!(!missing.contains("0/0 stable"));
        report["prefix"] = json!({"body_bytes":2048,"input_items":2,"prefix_scan_capped":false});
        report["prefix_stats"]["http_body_samples"] = json!(1);
        assert!(render(&report).contains("2048 B (delta unavailable)"));
        report["prefix"]["body_bytes_delta"] = json!(0);
        assert!(render(&report).contains("2048 B (delta +0 B)"));
    }

    #[test]
    fn meter_separates_reported_zero_from_unknown_and_tags_image_budget() {
        let context: ContextMeter = serde_json::from_value(json!({"used":370000,"capacity":424464,
            "source":"usage+estimate","image_count":2,"image_tokens_per_part":8192}))
        .unwrap();
        assert_eq!(context.display(), "Ctx 87%");
        let resources: Resources =
            serde_json::from_value(json!({"requests":1,"priced_responses":0,
            "prefix_stats":{"stable":3,"system":0,"tools":1,"history":1,"images":1,"unknown":1,"paired":2,"basis_points":7500},
            "last_usage":{"input":1520,"cached":0,"output":null}}))
            .unwrap();
        let text = detail(Some(context), Some(resources));
        assert!(text.contains("Latest context estimate: 370000 / 424464"));
        assert!(text.contains("provider usage + estimated new content"));
        assert!(text.contains("Images in request history: 2; uncalibrated budget 8192 each"));
        assert!(text.contains("input 1520; cached input 0; output not reported"));
        assert!(text.contains("provider cache 0.0%"));
        assert!(text.contains("3/6 stable"));
        assert!(text.contains("stable prefixes: 75.0% (2/3 responses)"));
    }

    #[test]
    fn compact_context_keeps_warnings_and_detailed_source() {
        let meter: ContextMeter = serde_json::from_value(json!({
            "used":118000,"capacity":424000,"source":"usage+estimate","state":"hard_limit"
        }))
        .unwrap();
        assert_eq!(meter.display(), "Ctx 28% (hard limit)");
        assert!(
            meter
                .details()
                .contains("provider usage + estimated new content")
        );
        let unknown: ContextMeter = serde_json::from_value(json!({"used":0,"capacity":0})).unwrap();
        assert_eq!(unknown.display(), "Ctx --");
    }

    #[test]
    fn statusline_cannot_render_rejected_resource_frames() {
        let mut data = json!({"model":"local","resources":{
            "requests":1,"priced_responses":1,"estimated_usd":0.01,"price_limit_usd":0.05}});
        let fields = [
            Bottom::Model,
            Bottom::Requests,
            Bottom::Cost,
            Bottom::Budget,
        ];
        assert_eq!(
            parts(&data, &fields),
            ["local", "Req:1", "~$0.010", "SoftCap:$0.0500"]
        );
        data["resources"]["estimated_usd"] = json!(-1);
        assert!(Resources::parse(data["resources"].to_string().as_bytes()).is_none());
        assert_eq!(render(&data), "local");
        assert_eq!(parts(&data, &fields), ["local"]);
    }

    #[test]
    fn budget_meter_rejects_impossible_totals_without_discarding_reported_zero() {
        assert!(ContextMeter::parse(br#"{"used":1,"capacity":0}"#).is_none());
        let empty = ContextMeter::parse(br#"{"used":0,"capacity":0}"#);
        assert_eq!(
            detail(empty, None),
            "Ctx --\nNo usage reported for the current task"
        );
        let frame = json!({"requests":2, "request_limit":2, "priced_responses":2,
                           "estimated_usd":0, "price_limit_usd":0.125});
        let parse = |frame: &Value| Resources::parse(frame.to_string().as_bytes());
        for (field, invalid) in [
            ("requests", json!(0)),
            ("request_limit", json!(1)),
            ("priced_responses", json!(3)),
            ("estimated_usd", json!(-0.1)),
            ("price_limit_usd", json!(0)),
            ("price_limit_usd", json!("unknown")),
        ] {
            let mut broken = frame.clone();
            broken[field] = invalid;
            assert!(parse(&broken).is_none(), "{broken}");
        }
        let meter = parse(&frame).unwrap();
        assert_eq!(meter.display(), "Req 2/2 · Est. $0.0000 · Soft cap $0.1250");
        let mut report = json!({"resources":frame});
        for (cost, expected) in [
            (0.0, "~$0.0000"),
            (0.00001, "<$0.0001"),
            (0.005, "~$0.0050"),
            (1.25, "~$1.25"),
        ] {
            report["resources"]["estimated_usd"] = json!(cost);
            assert_eq!(parts(&report, &[Bottom::Cost, Bottom::Pricing]), [expected]);
        }
    }

    #[test]
    fn budget_meter_separates_estimates_measurements_and_shared_receipts() {
        let frame = json!({
            "context":{"used":8000,"capacity":10000,"display_estimate":3000,"source":"estimate",
                "state":"fold_threshold","changes":2,"image_count":2,"image_count_estimated":1,
                "usage_prefix_messages":4,"measured_image_tokens":500},
            "resources":{"requests":3,"priced_responses":2,"estimated_usd":0.5,
                "last_usage":{"input":10,"cached":0,"output":4},
                "last_main_usage":{"input":80,"cached":20},
                "reported_image_input":{"tokens":700,"reported_responses":2},
                "summary":{"requests":1,"responses":1,"cache_paired_responses":0},
                "fold_stats":{"changes":2,"provider_input_pair":[100,80]}}
        });
        let context = ContextMeter::parse(frame["context"].to_string().as_bytes()).unwrap();
        let meter = Resources::parse(frame["resources"].to_string().as_bytes()).unwrap();
        assert_eq!(
            parts(
                &frame,
                &[
                    Bottom::Context,
                    Bottom::Images,
                    Bottom::Summary,
                    Bottom::Compression
                ]
            ),
            [
                "Ctx 30% (fold threshold) ↓2",
                "Img:2",
                "Summary:1",
                "Fold ×2"
            ]
        );
        assert_eq!(meter.provider_input_pair(), Some((100, 80)));
        assert_eq!(meter.fold_totals(), Some((2, None, None)));
        let text = detail(Some(context), Some(meter));
        for message in [
            "8000 / 10000 (conservative UTF-8 byte estimate)",
            "Ctx ≈ 3000 / 10000 · UTF-8 ≤ 8000",
            "Measured prefix: 4 messages; 1 image(s) use the per-image estimate",
            "Measured single-image sample: 500 tokens",
            "Provider-reported image input: 700 tokens (2 responses)",
            "provider cache 25.0% (20/80 input tokens) · main model",
            "Last provider response: input 10; cached input 0; output 4",
            "Req 3 · Est. $0.5000 · Priced 2/3 · Summary 1",
        ] {
            assert!(text.contains(message), "{text}");
        }
        #[cfg(unix)]
        assert_eq!(
            meter.share_meter(std::time::Duration::from_millis(2300), &[]),
            json!({"elapsed_seconds":2,"requests":3,"estimated_usd":0.5,"priced_responses":2,
                "last_usage":frame["resources"]["last_usage"],"slots":[]})
        );
    }

    #[test]
    fn cache_meter_rejects_invalid_slots_and_never_falls_back_to_a_stale_rate() {
        let slot = json!({"label":"Cache","paired":1,"responses":1,"bps":4});
        let valid = parse(json!([slot]).to_string().as_bytes()).unwrap();
        assert_eq!(valid[0].display(), "Cache <0.1%");
        for (field, value) in [
            ("label", json!(" ")),
            ("label", json!("x".repeat(21))),
            ("label", json!("A\nB")),
            ("responses", json!(0)),
            ("paired", json!(2)),
            ("paired", json!(0)),
            ("bps", Value::Null),
        ] {
            let mut invalid = slot.clone();
            invalid[field] = value;
            assert!(parse(json!([slot, invalid]).to_string().as_bytes()).is_none());
        }
        let mut data = json!({"slots":[null, slot], "resources":{"requests":1,"priced_responses":0,
            "model":{"requests":1,"responses":1,"cache_paired_responses":2,"cache_basis_points":7000}}});
        assert_eq!(parts(&data, &[Bottom::Cache]), ["Cache:n/a"]);
        data["resources"]["model"]["responses"] = json!(0);
        assert_eq!(parts(&data, &[Bottom::Cache]), ["Cache <0.1%"]);
    }

    #[test]
    fn cache_meter_omits_unpaired_counts_and_labels_unknown_prefixes() {
        let mut frame = json!({"requests":2,"priced_responses":0,
            "prefix_stats":{"stable":0,"system":0,"tools":0,"history":0,"images":0,"unknown":1,"paired":0},
            "prefix":{"compared_prefix_items":1,"input_items":3,"prefix_scan_capped":true,
                "first_change":"scan_capped","first_changed_item":1,"image_changed":true},
            "model":{"requests":2,"responses":2,"cache_zero_reads":2,"cache_zero_after_append":1,
                "cache_paired_responses":1}});
        let report = |v: &Value| detail(None, Resources::parse(v.to_string().as_bytes()));
        for (input, cached, pairs, pending) in [(0, 0, 1, 0), (10, 11, 1, 3), (10, 5, 0, 0)] {
            frame["last_usage"] = json!({"input":input,"cached":cached});
            frame["model"]["paired_input"] = json!(input);
            frame["model"]["paired_cached"] = json!(cached);
            frame["model"]["cache_paired_responses"] = json!(pairs);
            frame["model"]["pending"] = json!(pending);
            let text = report(&frame);
            assert!(!text.contains("paired tokens:"), "{text}");
            assert!(!text.contains("awaiting confirmation"));
            assert_eq!(text.contains("Last request:"), input > 0 && cached <= input);
        }
        let text = report(&frame);
        assert!(text.contains("2 responses with zero cached tokens; 1 after append-only changes"));
        assert!(text.contains("Turn prefix: 1 unknown comparisons"));
        assert!(
            text.contains(
                "scan limit reached; first differing index 1; image changed; scan capped"
            )
        );
        frame["model"]["cache_zero_after_append"] = json!(0);
        frame["prefix_stats"]["stable"] = json!(1);
        let text = report(&frame);
        assert!(text.contains("Provider cache on stable prefixes: not reported"));
        assert!(!text.contains("after append-only changes"));
    }
}
