//! Renders a single line from host-provided, non-secret console state.
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::Path;

#[derive(Clone, Copy, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Top {
    Session,
    Turn,
    Tool,
}

#[derive(Clone, Copy, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Bottom {
    Quota,
    Cache,
    Context,
    Images,
    Requests,
    Cost,
    Pricing,
    Budget,
    Summary,
    Model,
    Project,
    Session,
    Approval,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Layout {
    pub top: Vec<Top>,
    pub bottom: Vec<Bottom>,
}

impl Default for Layout {
    fn default() -> Self {
        use Bottom::*;
        Self {
            top: vec![Top::Session, Top::Turn, Top::Tool],
            bottom: vec![
                Quota, Cache, Context, Images, Requests, Cost, Pricing, Budget, Summary, Model,
                Session, Approval,
            ],
        }
    }
}

fn unique<T: PartialEq>(fields: &[T], max: usize) -> bool {
    fields.len() <= max
        && fields
            .iter()
            .enumerate()
            .all(|(index, entry)| !fields[..index].contains(entry))
}

impl Layout {
    pub fn load(directory: &Path) -> Result<Self> {
        let path = directory.join("statusline.json");
        ensure!(!path.is_symlink(), "statusline.json cannot be a symlink");
        if !path.try_exists()? {
            return Ok(Self::default());
        }
        let layout: Self = serde_json::from_slice(&super::state::read_bounded(&path, 8192)?)?;
        layout.validate()?;
        Ok(layout)
    }

    fn validate(&self) -> Result<()> {
        ensure!(
            unique(&self.top, 3) && unique(&self.bottom, 13),
            "status line fields cannot repeat"
        );
        Ok(())
    }

    pub fn timings(&self, labels: [String; 3]) -> Option<Vec<String>> {
        (!self.top.is_empty()).then(|| {
            self.top
                .iter()
                .map(|field| {
                    labels[match field {
                        Top::Session => 0,
                        Top::Turn => 1,
                        Top::Tool => 2,
                    }]
                    .clone()
                })
                .collect()
        })
    }

    pub fn save_command(directory: &Path, line: &[&str]) -> Result<Self> {
        std::fs::create_dir_all(directory)?;
        let _lock = super::state::Lock::acquire(&directory.join("statusline.lock"))?;
        let path = directory.join("statusline.json");
        ensure!(!path.is_symlink(), "statusline.json cannot be a symlink");
        let layout = if line == ["reset"] {
            Self::default()
        } else {
            let mut layout = Self::load(directory)?;
            let [row, fields @ ..] = line else {
                anyhow::bail!("missing status line row")
            };
            ensure!(
                !fields.is_empty(),
                "provide fields in display order, or off/default"
            );
            let values = if fields == ["off"] {
                Vec::new()
            } else {
                fields.to_vec()
            };
            match *row {
                "top" => {
                    layout.top = if fields == ["default"] {
                        Self::default().top
                    } else {
                        serde_json::from_value(serde_json::json!(values))?
                    }
                }
                "bottom" => {
                    layout.bottom = if fields == ["default"] {
                        Self::default().bottom
                    } else {
                        serde_json::from_value(serde_json::json!(values))?
                    }
                }
                _ => anyhow::bail!("use /statusline top|bottom FIELD..."),
            }
            layout
        };
        layout.validate()?;
        super::state::atomic(&path, &serde_json::to_value(&layout)?)?;
        Ok(layout)
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct ContextMeter {
    used: u64,
    capacity: u64,
    state: Option<ContextState>,
    source: Option<ContextSource>,
    image_count: Option<u64>,
    image_tokens_per_part: Option<u64>,
    image_count_estimated: Option<u64>,
    usage_prefix_messages: Option<u64>,
    measured_image_tokens: Option<u64>,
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

fn compact_count(count: u64) -> String {
    if count >= 10_000 {
        format!("{:.0}k", count as f64 / 1000.0)
    } else {
        count.to_string()
    }
}
impl ContextMeter {
    pub fn parse(bytes: &[u8]) -> Option<Self> {
        let meter = serde_json::from_slice::<Self>(bytes).ok()?;
        (meter.capacity > 0 || meter.used == 0).then_some(meter)
    }

    fn display(self) -> String {
        if self.capacity == 0 {
            return "Ctx unknown".into();
        }
        let suffix = match self.state {
            Some(ContextState::FoldThreshold) => " (fold threshold)",
            Some(ContextState::HardLimit) => " (hard limit)",
            _ => "",
        };
        let mut label = format!(
            "Ctx ~{:.0}%{suffix}",
            self.used as f64 / self.capacity as f64 * 100.0
        );
        if self.source.is_some() {
            let source = match self.source {
                Some(ContextSource::Usage) => "usage+estimate",
                Some(ContextSource::Bytes) => "byte estimate",
                _ => "estimate",
            };
            label.push_str(&format!(
                " ({}/{}; {source})",
                compact_count(self.used),
                compact_count(self.capacity)
            ));
        }
        label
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
    model: Option<Lane>,
    summary: Option<Lane>,
    prefix: Option<Prefix>,
    prefix_stats: Option<PrefixStats>,
    reported_image_input: Option<ImageUsage>,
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
        let meter = serde_json::from_slice::<Self>(bytes).ok()?;
        (meter.requests > 0
            && meter.priced_responses <= meter.requests
            && meter
                .request_limit
                .is_none_or(|limit| limit >= meter.requests)
            && meter
                .estimated_usd
                .is_none_or(|value| value.is_finite() && value >= 0.0)
            && meter
                .price_limit_usd
                .is_none_or(|value| value.is_finite() && value > 0.0))
        .then_some(meter)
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
        }) = resources.last_usage
            && input > 0
            && cached <= input
        {
            lines.push(format!(
                "Last request: provider cache {:.1}% ({cached}/{input} input tokens)",
                cached as f64 * 100.0 / input as f64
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
        for (label, lane) in [("Task", resources.model), ("Summary", resources.summary)] {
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
            let mut text = format!("{} {:.1}%", self.label, bps as f64 / 100.0);
            if self.paired < self.responses {
                text.push_str(&format!(" ({}/{})", self.paired, self.responses));
            }
            text
        } else {
            format!("{} n/a", self.label)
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
    parts(data, &Layout::default().bottom).join(" \u{b7} ")
}

pub fn parts(data: &Value, fields: &[Bottom]) -> Vec<String> {
    let model = field(data, "model");
    let effort = field(data, "effort");
    let session = field(data, "session");
    let approval = field(data, "approval");
    let project = field(data, "project");
    let meter = serde_json::from_value::<ContextMeter>(data["context"].clone())
        .ok()
        .filter(|meter| meter.capacity > 0 || meter.used == 0);
    let resources = serde_json::from_value::<Resources>(data["resources"].clone()).ok();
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
                        parts.push(slot.display());
                    }
                }
                (parts.len() == before && data["show_provider_stats"] == true)
                    .then(|| "Stats --".into())
            }
            Context => meter.map(ContextMeter::display),
            Images => meter
                .and_then(|m| m.image_count)
                .filter(|n| *n > 0)
                .map(|n| format!("Img {n}")),
            Requests => resources.map(|r| {
                r.request_limit.map_or_else(
                    || format!("Req {}", r.requests),
                    |limit| format!("Req {}/{limit}", r.requests),
                )
            }),
            Cost => resources
                .and_then(|r| r.estimated_usd)
                .map(|cost| format!("Est. ${cost:.4}")),
            Pricing => resources
                .filter(|r| r.priced_responses < r.requests)
                .map(|r| format!("Priced {}/{}", r.priced_responses, r.requests)),
            Budget => resources
                .and_then(|r| r.price_limit_usd)
                .map(|limit| format!("Soft cap ${limit:.4}")),
            Summary => resources
                .and_then(|r| r.summary)
                .filter(|lane| lane.requests > 0)
                .map(|lane| format!("Summary {}", lane.requests)),
            Model => (!model.is_empty()).then(|| {
                if effort.is_empty() {
                    model.clone()
                } else {
                    format!("{model} {effort}")
                }
            }),
            Project => (!project.is_empty()).then(|| format!("project: {project}")),
            Session => (!session.is_empty()).then(|| format!("session: {session}")),
            Approval => {
                matches!(approval.as_str(), "ask" | "auto").then(|| format!("approval: {approval}"))
            }
        };
        if let Some(part) = part {
            parts.push(part);
        }
    }
    parts
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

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
        assert_eq!(
            parts(&data, &layout.bottom),
            ["project: repo", "fixture", "Est. $0.0123"]
        );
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
    fn only_known_display_fields_are_rendered() {
        assert_eq!(
            render(
                &json!({"model":"gpt-local\u{1b}\n","effort":"high","session":"build","approval":"auto","token":"ignored"})
            ),
            "gpt-local high \u{b7} session: build \u{b7} approval: auto"
        );
        assert_eq!(render(&json!({"approval":"unknown"})), "");
    }

    #[test]
    fn generic_slot_display_exposes_partial_coverage_and_never_invents_zero() {
        let slot = |label, bps, paired, responses| {
            render(
                &json!({"slots":[{"label":label,"bps":bps,"paired":paired,"responses":responses}]}),
            )
        };
        assert_eq!(slot("Cache", Some(2575), 1, 2), "Cache 25.8% (1/2)");
        assert_eq!(slot("Cache", None, 0, 2), "Cache n/a");
        assert_eq!(slot("Other", Some(0), 2, 2), "Other 0.0%");
        assert_eq!(slot("Cache", Some(13000), 1, 1), "");
        assert_eq!(
            render(&json!({"model":"fixture","show_provider_stats":true})),
            "Stats -- \u{b7} fixture"
        );
    }

    #[test]
    fn resource_meter_distinguishes_unknown_window_and_reference_cost_soft_cap() {
        let output = render(&json!({"context":{"used":0,"capacity":0},"resources":{
            "requests":2,"request_limit":8,"estimated_usd":0.014,"priced_responses":1,"price_limit_usd":0.05
        }}));
        assert_eq!(
            output,
            "Ctx unknown \u{b7} Req 2/8 \u{b7} Est. $0.0140 \u{b7} Priced 1/2 \u{b7} Soft cap $0.0500"
        );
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
}
