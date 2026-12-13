pub mod advice;
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::collections::VecDeque;
#[cfg(not(target_arch = "wasm32"))]
use std::time::Instant;

const PREVIEW: usize = 1024;
const INLINE_BYTES: usize = 4096;
const PAGE_BYTES: usize = 3072;
const MAX_PAGE_BYTES: usize = 8192;
const MAX_BYTES: usize = 8 * 1024 * 1024;
const MAX_ENTRIES: usize = 64;

const CHANGES: [&str; 8] = [
    "fold",
    "unfold",
    "fold_image",
    "unfold_image",
    "fold_reply",
    "unfold_reply",
    "fold_attempt",
    "unfold_attempt",
];

pub fn changes(args: &Value) -> Result<&[Value]> {
    if args["action"] != "batch" {
        return Ok(&[]);
    }
    let ops = args["operations"]
        .as_array()
        .context("missing operations")?;
    ensure!(
        args.as_object()
            .is_some_and(|o| o.len() == 2 || (o.len() == 3 && args["preview"].is_boolean()))
            && (1..=16).contains(&ops.len())
            && ops
                .iter()
                .all(|op| op["action"].as_str().is_some_and(|a| CHANGES.contains(&a))),
        "expected 1..16 fold/unfold operations"
    );
    Ok(ops)
}

pub struct Projection(super::folding::Folds);

pub fn ranges(args: &Value) -> Result<&[Value]> {
    let Some(value) = args.get("ranges") else {
        return Ok(std::slice::from_ref(args));
    };
    let rows = value.as_array().context("expected ranges array")?;
    ensure!(
        args.as_object().unwrap().len() == 1 && (1..=8).contains(&rows.len()),
        "expected 1..8 ranges only"
    );
    for row in rows {
        Run::page_parameters(row)?;
    }
    Ok(rows)
}

pub fn pages(pages: Vec<Value>, args: &Value, limit: usize) -> Result<Value> {
    let mut results = Vec::new();
    let n = pages.len();
    let rows = ranges(args)?;
    ensure!(n == rows.len(), "output page count mismatch");
    let per = if args.get("ranges").is_some() {
        limit.saturating_sub(2 + n) / n
    } else {
        limit
    };
    for (page, row) in pages.into_iter().zip(rows) {
        let offset = page["offset"]
            .as_u64()
            .unwrap_or_else(|| row["offset"].as_u64().unwrap_or_default());
        results.push(Run::page_within_budget(page, offset as usize, per)?);
    }
    let output = if args.get("ranges").is_some() {
        format!("[{}]", results.join(","))
    } else {
        results.pop().context("missing output")?
    };
    Ok(json!({"output":output}))
}

pub struct Run {
    pub blockers: super::blockers::Ledger,
    #[cfg(not(target_arch = "wasm32"))]
    started: Instant,
    #[cfg(target_arch = "wasm32")]
    started_ms: f64,
    nonce: String,
    serial: usize,
    bytes: usize,
    entries: VecDeque<(String, String, bool)>,
    folds: super::folding::Folds,
    summary_attempted: bool,
    pub context: Value,
    pressure_note: Option<String>,
    pressure: super::usage::Pressure,
    advisor: Option<Box<dyn advice::Advisor>>,
    advice: Option<&'static str>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextFold {
    Output,
    Reply,
    Input,
}

impl TextFold {
    pub fn target(used: u64, trigger: u64) -> usize {
        usize::try_from(
            used.saturating_sub(trigger)
                .saturating_add(trigger / 20 + 1),
        )
        .unwrap_or(usize::MAX)
    }

    pub fn apply(self, run: &mut Run, history: &[Value], target: usize) -> usize {
        match self {
            Self::Output => run.trim_old_output(history, target),
            Self::Reply => run.trim_old_replies(history, target),
            Self::Input => run.trim_old_inputs(history, target),
        }
    }
}

impl Run {
    // A rejection permits one reduction. The adapter verifies the new wire size.
    pub fn reduce_rejected(
        &mut self,
        history: &[Value],
        weight: u64,
        restore_images: bool,
        outputs: bool,
        replies: bool,
    ) -> bool {
        let target = TextFold::target(weight, weight);
        (restore_images && self.trim_old_images(history, 1) > 0)
            || (outputs && self.trim_old_output(history, target) > 0)
            || (replies && self.trim_old_replies(history, target) > 0)
    }
    pub fn new() -> Self {
        static SERIAL: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let serial = SERIAL.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        #[cfg(not(target_arch = "wasm32"))]
        let nonce = {
            let epoch = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default();
            format!("{:x}-{:x}-{serial:x}", std::process::id(), epoch.as_nanos())
        };
        #[cfg(target_arch = "wasm32")]
        let nonce = format!(
            "{:x}-{:x}-{serial:x}",
            js_sys::Date::now() as u64,
            js_sys::Math::random().to_bits()
        );
        Self {
            blockers: super::blockers::Ledger::default(),
            #[cfg(not(target_arch = "wasm32"))]
            started: Instant::now(),
            #[cfg(target_arch = "wasm32")]
            started_ms: web_now(),
            nonce,
            serial: 0,
            bytes: 0,
            entries: VecDeque::new(),
            folds: super::folding::Folds::default(),
            summary_attempted: false,
            context: Value::Null,
            pressure_note: None,
            pressure: Default::default(),
            advisor: Some(Box::new(advice::RepeatedRead::default())),
            advice: None,
        }
    }

    pub fn elapsed(&self) -> u64 {
        #[cfg(not(target_arch = "wasm32"))]
        return self.started.elapsed().as_secs();
        #[cfg(target_arch = "wasm32")]
        return ((web_now() - self.started_ms) / 1000.0).max(0.0) as u64;
    }

    // Keep structured tool responses parseable and original archives unchanged.
    pub fn begin_batch(&mut self, usage: &super::usage::TaskUsage) {
        self.advice = None;
        self.pressure_note = usage.feedback(&self.context, self.elapsed(), &mut self.pressure);
    }

    // Advisory only. A matching signature never skips execution or approval.
    pub fn observe_read(&mut self, name: &str, args: &str, result: &Value) {
        if let Some(observer) = &mut self.advisor
            && let Some(note) = observer.observe(name, args, result)
        {
            self.advice = Some(note);
        }
    }

    pub fn set_advisor(&mut self, advisor: Option<Box<dyn advice::Advisor>>) {
        self.advisor = advisor;
        self.advice = None;
    }

    // Keep JSON tool results intact. Only the next projected request sees this note.
    pub fn request_view<'a>(&self, history: &'a [Value]) -> std::borrow::Cow<'a, [Value]> {
        let mut view = self.project(history);
        if history
            .last()
            .is_some_and(|row| row["role"] == "tool" || row["_i_tool_images"] == true)
        {
            let mut note = self.pressure_note.clone().unwrap_or_default();
            if let Some(hint) = self.advice {
                note.push_str(hint);
            }
            if !note.is_empty() {
                view.to_mut()
                    .push(i_context_budget::request_audit::InputOrigin::meter(&note));
            }
        }
        view
    }

    pub fn finish_output(
        &mut self,
        name: &str,
        args: &str,
        result: &mut Value,
        limit: usize,
        store: impl FnOnce(&mut Self, &str) -> Option<(String, usize)>,
    ) -> Result<bool> {
        self.observe_read(name, args, result);
        let text = result["output"].as_str().context("missing tool output")?;
        if is_query(name) || name == super::question::TOOL {
            if text.len() > limit {
                result["output"] = if name == OUTPUT_PAGE_TOOL {
                    json!("ERROR: too little context space to return an output page")
                } else {
                    json!(i_protocol::clip(text, limit))
                };
            }
            return Ok(false);
        }
        let force = text.len() > limit;
        let archive = if force || Self::needs_paging(text) {
            store(self, text)
        } else {
            None
        };
        let stored = archive.is_some();
        self.externalize_bounded(result, archive, force, limit);
        Ok(stored)
    }

    fn externalize_bounded(
        &mut self,
        result: &mut Value,
        archived: Option<(String, usize)>,
        force: bool,
        limit: usize,
    ) {
        let Some(output) = result.get_mut("output") else {
            return;
        };
        let Some(text) = output.as_str() else { return };
        if text.is_empty() || (!force && !Self::needs_paging(text)) {
            return;
        }
        let original = text.len();
        let error = if text.starts_with("ERROR:") {
            "ERROR: "
        } else {
            ""
        };
        let retained = text.floor_char_boundary(
            original.min(archived.as_ref().map_or(MAX_BYTES, |(_, bytes)| *bytes)),
        );
        let text = text[..retained].to_owned();
        let prior = self.entries.iter().position(|(id, prior, complete)| {
            *complete
                && retained == original
                && prior == &text
                && archived.as_ref().is_none_or(|(key, _)| id == key)
        });
        let reused = prior
            .and_then(|index| self.entries.remove(index))
            .map(|(id, previous, _)| {
                self.bytes -= previous.len();
                id
            });
        while self.bytes + retained > MAX_BYTES || self.entries.len() >= MAX_ENTRIES {
            if let Some((_, previous, _)) = self.entries.pop_front() {
                self.bytes -= previous.len();
            }
        }
        let durable = archived.is_some();
        let hint = if reused.is_some() {
            " Same complete result as before;"
        } else {
            ""
        };
        let id = archived
            .map(|(id, _)| id)
            .or(reused)
            .unwrap_or_else(|| self.output_id());
        let preview = match (
            self.context["estimated_input_tokens"].as_u64(),
            self.context["capacity"].as_u64(),
        ) {
            (Some(used), Some(cap)) if cap > 0 && used >= cap - cap / 10 => PREVIEW / 4,
            (Some(used), Some(cap)) if cap > 0 && used >= cap - cap / 4 => PREVIEW / 2,
            _ => PREVIEW,
        };
        let boundary = text.floor_char_boundary(preview);
        let scope = if durable {
            "for session archive"
        } else {
            "for this task"
        };
        let header = |offset| {
            format!(
                "{error}[Tool output {id}: retained {retained}/{original} bytes {scope};{hint} the preview below covers bytes 0..{offset}. Use read_tool_output with offset {offset} to continue.]"
            )
        };
        let size = header(boundary).len() + 1;
        let boundary = text.floor_char_boundary(boundary.min(limit.saturating_sub(size)));
        let preview = if boundary > 0 {
            format!("{}\n{}", header(boundary), &text[..boundary])
        } else {
            // Keep the address usable even at a zero preview budget. The host
            // still checks the full context before sending the next request.
            format!("{error}[Tool output {id}: use read_tool_output]")
        };
        *output = json!(preview);
        self.bytes += retained;
        self.entries.push_back((id, text, retained == original));
    }

    pub fn needs_paging(text: &str) -> bool {
        text.len() > INLINE_BYTES
    }

    fn output_id(&mut self) -> String {
        self.serial += 1;
        format!("{}-{:x}", self.nonce, self.serial)
    }

    #[cfg(target_arch = "wasm32")]
    pub fn session_output_id(&mut self) -> String {
        self.output_id()
    }

    pub fn page_parameters(args: &Value) -> Result<(&str, usize, usize)> {
        ensure!(
            args.as_object().is_some_and(|fields| fields
                .keys()
                .all(|key| matches!(key.as_str(), "id" | "offset" | "limit" | "tail"))),
            "expected output id and optional offset/limit"
        );
        let id = args["id"].as_str().context("missing output id")?;
        ensure!(
            args.get("tail").is_none_or(Value::is_boolean)
                && !(args["tail"] == true && args.get("offset").is_some()),
            "tail:true replaces offset"
        );
        let offset = match args.get("offset") {
            Some(value) => usize::try_from(value.as_u64().context("invalid output offset")?)?,
            None => 0,
        };
        let limit = match args.get("limit") {
            Some(value) => value
                .as_u64()
                .and_then(|n| usize::try_from(n).ok())
                .filter(|n| (4..=MAX_PAGE_BYTES).contains(n))
                .context("limit must be 4..8192 bytes")?,
            None => PAGE_BYTES,
        };
        Ok((id, offset, limit))
    }

    pub fn page(&self, args: &Value) -> Result<Value> {
        let (id, offset, limit) = Self::page_parameters(args)?;
        let (_, text, _) = self
            .entries
            .iter()
            .find(|(key, _, _)| key == id)
            .context("output unavailable in this task")?;
        if args["tail"] == true {
            let start = text.ceil_char_boundary(text.len().saturating_sub(limit));
            return Ok(json!({"offset":start,"text":&text[start..],"next_offset":null}));
        }
        ensure!(
            text.is_char_boundary(offset),
            "use a valid byte offset from next_offset"
        );
        let end = text.floor_char_boundary(offset.saturating_add(limit).min(text.len()));
        Ok(json!({"text": &text[offset..end], "next_offset": (end < text.len()).then_some(end)}))
    }

    pub fn page_within_budget(page: Value, offset: usize, limit: usize) -> Result<String> {
        let full = page.to_string();
        if full.len() <= limit {
            return Ok(full);
        }
        let text = page["text"].as_str().context("missing page text")?;
        let bound = |bytes| {
            let mut limited =
                json!({"text": &text[..bytes], "next_offset": offset.saturating_add(bytes)});
            if let Some(index) = page.get("index") {
                limited["index"] = index.clone();
            }
            if page.get("offset").is_some() {
                limited["offset"] = json!(offset);
            }
            limited.to_string()
        };
        let ends: Vec<_> = text
            .char_indices()
            .skip(1)
            .map(|(index, _)| index)
            .collect();
        let fits = ends.partition_point(|&end| bound(end).len() <= limit);
        ensure!(
            fits > 0,
            "too little context space to return an output page"
        );
        Ok(bound(ends[fits - 1]))
    }

    pub fn meter(&self, history: &[Value], usage: &super::usage::TaskUsage) -> Value {
        let all = super::folding::image_count(history);
        let visible = if all == 0 {
            0
        } else {
            self.folds.visible_images(history)
        };
        let report = usage.snapshot();
        let stats = &report["resources"];
        json!({"elapsed_seconds":self.elapsed(),"requests":stats["requests"],
            "remaining_requests":stats["remaining_requests"],"cache_basis_points":report["cache_hit"]["basis_points"],
            "model_zero_reads":stats["model"]["cache_zero_reads"],"model_zero_after_append":stats["model"]["cache_zero_after_append"],
            "cache_paired":report["cache_hit"]["paired_responses"],"responses":report["responses"],
            "estimated_usd":stats["estimated_usd"],"unpriced_requests":stats["unpriced_requests"],"price_limit_usd":stats["price_limit_usd"],
            "used_estimate":self.context["estimated_input_tokens"],"capacity":self.context["capacity"],
            "remaining_estimate":self.context["remaining_estimated_input_tokens"],"state":self.context["state"],
            "active_images":visible,"inactive_images":all.saturating_sub(visible),
            "prefix_change":stats["prefix"]["first_change"],"first_changed_item":stats["prefix"]["first_changed_item"],
            "first_changed_tool":stats["prefix"]["first_changed_tool"],
            "image_changed":stats["prefix"]["image_changed"],
            "section_json_bytes":stats["prefix"]["section_json_bytes"],
            "shared_items":stats["prefix"]["compared_prefix_items"]})
    }

    pub fn context_history(&mut self, history: &[Value], args: &Value) -> Result<Value> {
        let cost = self.context["image_tokens_per_part"].as_u64();
        if args["action"] == "sizes" {
            return super::folding::sizes(history, args, cost);
        }
        let ops = changes(args)?;
        if ops.is_empty() {
            return self.folds.call(history, args);
        }
        let mut next = self.folds.clone();
        let mut results = Vec::with_capacity(ops.len());
        for (index, op) in ops.iter().enumerate() {
            results.push(
                next.call(history, op)
                    .with_context(|| format!("operation {}", index + 1))?,
            );
        }
        if args["preview"] == true {
            let weight = |rows: &[Value]| {
                rows.iter().try_fold(0u64, |sum, row| {
                    sum.checked_add(super::folding::weight(row, cost)?)
                })
            };
            let old = self.project(history);
            let new = next.project(history);
            let before = weight(&old);
            let after = weight(&new);
            let shared = old
                .iter()
                .zip(new.iter())
                .take_while(|(a, b)| a == b)
                .count();
            let changed = shared != old.len() || shared != new.len();
            let old_images = super::folding::image_count(&old);
            let new_images = super::folding::image_count(&new);
            return Ok(
                json!({"preview":true,"before_estimate":before,"after_estimate":after,
                "saved_estimate":before.zip(after).map(|(a,b)| i128::from(a)-i128::from(b)),
                "basis":"UTF-8 bytes + image estimates, not billed tokens",
                "images_before":old_images,"images_after":new_images,
                "shared_projection_items":shared,"first_changed_projection_item":changed.then_some(shared),
                "shared_prefix_estimate":weight(&old[..shared]),"changed_suffix_before_estimate":weight(&old[shared..]),
                "prefix_basis":"projected messages, not provider cache hits","results":results}),
            );
        }
        self.folds = next;
        Ok(json!({"results":results}))
    }

    pub fn projection_backup(&self, args: &Value) -> Option<Projection> {
        (args["preview"] != true
            && matches!(args["action"].as_str(), Some("batch" | "unfold_image")))
        .then(|| Projection(self.folds.clone()))
    }

    pub fn rollback(&mut self, backup: Projection) {
        self.folds = backup.0;
    }

    pub fn restore_folds(&mut self, history: &[Value], snapshot: Value) {
        self.folds = super::folding::Folds::restore(history, snapshot);
    }

    pub fn fold_snapshot(&self) -> Value {
        self.folds.snapshot()
    }

    pub fn trim_old_output(&mut self, history: &[Value], target_bytes: usize) -> usize {
        self.folds.trim(history, target_bytes)
    }
    pub fn trim_old_replies(&mut self, history: &[Value], target_bytes: usize) -> usize {
        self.folds.trim_replies(history, target_bytes)
    }
    pub fn trim_old_inputs(&mut self, history: &[Value], target_bytes: usize) -> usize {
        self.folds.trim_inputs(history, target_bytes)
    }
    pub fn trim_old_images(&mut self, history: &[Value], count: usize) -> usize {
        self.folds.trim_images(history, count)
    }
    pub fn has_images(history: &[Value]) -> bool {
        super::folding::image_count(history) != 0
    }

    pub fn current_image_count(history: &[Value]) -> usize {
        super::folding::current_image_count(history)
    }

    pub fn image_folds_needed(used: u64, capacity: u64, cost: u64) -> usize {
        if used < capacity || cost == 0 {
            return 0;
        }
        // A text reference replaces each image; the full request is measured again afterwards.
        usize::try_from((used - capacity + 1).div_ceil(cost.saturating_sub(256).max(1)))
            .unwrap_or(usize::MAX)
    }
    pub fn set_input_projection(&mut self, enabled: bool) -> bool {
        std::mem::replace(&mut self.folds.input_projection_enabled, enabled) != enabled
    }

    pub fn project<'a>(&self, history: &'a [Value]) -> std::borrow::Cow<'a, [Value]> {
        self.folds.project(history)
    }

    pub fn summary_cuts(&self, history: &[Value], capacity: u64, image_cost: u64) -> Vec<usize> {
        if self.summary_attempted {
            return Vec::new();
        }
        super::compression::cuts(history, self.folds.summary.as_ref(), capacity, image_cost)
    }

    pub fn summary_view<'a>(
        &self,
        history: &'a [Value],
        cut: usize,
        note: &str,
    ) -> std::borrow::Cow<'a, [Value]> {
        self.folds.project_with(history, Some((cut, note)))
    }

    pub fn begin_summary(&mut self, history: &[Value], cut: usize, limit: usize) -> Vec<Value> {
        self.summary_attempted = true;
        super::compression::request(history, cut, self.folds.summary.as_ref(), limit)
    }

    pub fn commit_summary(&mut self, history: &[Value], cut: usize, note: String) -> Result<()> {
        self.folds.summary = Some(
            super::compression::Summary::new(history, cut, note)
                .context("invalid summary projection")?,
        );
        Ok(())
    }
}

impl Default for Run {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(target_arch = "wasm32")]
fn web_now() -> f64 {
    use wasm_bindgen::JsCast;
    let global = js_sys::global();
    js_sys::Reflect::get(&global, &"performance".into())
        .ok()
        .and_then(|performance| {
            let now: js_sys::Function = js_sys::Reflect::get(&performance, &"now".into())
                .ok()?
                .dyn_into()
                .ok()?;
            now.call0(&performance).ok()?.as_f64()
        })
        .unwrap_or(0.0)
}

pub fn is_query(name: &str) -> bool {
    matches!(
        name,
        "runtime_status" | OUTPUT_PAGE_TOOL | "context_history" | super::blockers::TOOL
    )
}

pub const OUTPUT_PAGE_TOOL: &str = "read_tool_output";

pub fn output_page_schema() -> Value {
    let mut fields = json!({"id":{"type":"string"},"offset":{"type":"integer","minimum":0},"limit":{"type":"integer","minimum":4,"maximum":MAX_PAGE_BYTES},"tail":{"type":"boolean"}});
    fields["ranges"] = json!({"type":"array","minItems":1,"maxItems":8,"items":{"type":"object","properties":fields,"required":["id"],"additionalProperties":false}});
    json!({"type":"function","function":{"name":OUTPUT_PAGE_TOOL,
        "description":"Read retained output by id and byte offset or tail:true (default 3072 bytes). Or pass ranges only, for ordered pages across IDs.",
        "parameters":{"type":"object","properties":fields,"additionalProperties":false}}})
}

pub fn schemas() -> [Value; 3] {
    [
        json!({"type":"function","function":{"name":"runtime_status",
            "description":"Inspect environment, usage and context. meter:true returns compact budget, cache, image and prefix stats. No model request.",
            "parameters":{"type":"object","properties":{"meter":{"type":"boolean"}},"additionalProperties":false}}}),
        output_page_schema(),
        json!({"type":"function","function":{"name":"context_history",
            "description":"Search or read original transcript by index. Use outputs for archived output IDs; search_outputs finds literal text in an archive ID and returns byte offsets for read_tool_output. List, fold or unfold tool batches, earlier attempts, or images. Use list_images for image IDs; unfold_image includes the saved image in the next request, not the tool result. Attempt end indexes are exclusive.",
                "parameters":{"type":"object","properties":{"action":{"type":"string","enum":["list","fold","unfold","fold_reply","unfold_reply","list_attempts","fold_attempt","unfold_attempt","search","read","outputs","search_outputs","list_images","fold_image","unfold_image","batch","sizes"]},
                "preview":{"type":"boolean","description":"Dry-run batch: estimated savings and shared prefix. sizes ranks originals by weight; paginate with start."},
                "operations":{"type":"array","description":"Atomic fold/unfold operations using the same fields as single actions.","minItems":1,"maxItems":16,"items":{"type":"object","properties":{"action":{"type":"string","enum":CHANGES}},"required":["action"]}},
                "id":{"type":"string","maxLength":96},"part":{"type":"integer","minimum":0},
                "detail":{"type":"string","enum":["low","high","auto"],"description":"Optional provider hint for unfold_image only. Omit to keep original detail."},
                "start":{"type":"integer","minimum":0},"batch":{"type":"integer","minimum":1},"note":{"type":"string"},
                "end":{"type":"integer","minimum":1},"evidence":{"type":"array","minItems":1,"maxItems":8,"items":{"type":"integer","minimum":1}},
                "query":{"type":"string","maxLength":256},"role":{"type":"string","enum":["user","assistant","tool"]},
                "index":{"type":"integer","minimum":0},"offset":{"type":"integer","minimum":0}},
            "required":["action"],"additionalProperties":false}}}),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn batch_rolls_back_invalid_changes_and_can_restore_after_budget_rejection() {
        let mut run = Run::new();
        let history = vec![
            json!({"role":"user","content":[{"type":"image_url","image_url":{"url":"old pixels"}}]}),
            json!({"role":"user","content":[{"type":"image_url","image_url":{"url":"current pixels"}}]}),
        ];
        let fold = json!({"action":"fold_image","id":"0:0"});
        let sizes = run
            .context_history(&history, &json!({"action":"sizes"}))
            .unwrap();
        assert!(sizes["messages"][0]["estimate"].is_null());
        run.context = json!({"image_tokens_per_part":2048});
        let dry = run
            .context_history(
                &history,
                &json!({"action":"batch","operations":[fold],"preview":true}),
            )
            .unwrap();
        assert!(dry["before_estimate"].as_u64().unwrap() > dry["after_estimate"].as_u64().unwrap());
        assert_eq!(dry["first_changed_projection_item"], 0);
        assert!(dry["saved_estimate"].as_i64().unwrap() > 0);
        assert_eq!(dry["images_after"], 1);
        assert_eq!(&*run.project(&history), &history);
        let invalid =
            json!({"action":"batch","operations":[fold,{"action":"fold_image","id":"1:0"}]});
        assert!(run.context_history(&history, &invalid).is_err());
        assert_eq!(&*run.project(&history), &history);
        let valid = json!({"action":"batch","operations":[fold]});
        run.context_history(&history, &valid).unwrap();
        let meter = run.meter(&history, &Default::default());
        assert_eq!(meter["active_images"], 1);
        assert_eq!(meter["inactive_images"], 1);
        assert!(meter["cache_basis_points"].is_null());
        let saved = run.fold_snapshot();
        let restore = json!({"action":"batch","operations":[{"action":"unfold_image","id":"0:0"}]});
        let backup = run.projection_backup(&restore).unwrap();
        run.context_history(&history, &restore).unwrap();
        assert_eq!(&*run.project(&history), &history);
        run.rollback(backup);
        assert_eq!(saved, run.fold_snapshot());
        assert!(changes(&json!({"action":"batch","operations":[valid]})).is_err());
        assert!(changes(&json!({"action":"batch","operations":vec![fold;17]})).is_err());
    }

    #[test]
    fn rejection_only_reduces_permitted_history_and_preserves_current_input() {
        let rows = vec![
            json!({"role":"system","content":"rules"}),
            json!({"role":"user","content":"previous"}),
            json!({"role":"assistant","content":"old".repeat(4096)}),
            json!({"role":"user","content":"next"}),
            json!({"role":"assistant","content":"recent".repeat(1024)}),
            json!({"role":"user","content":"next again"}),
            json!({"role":"assistant","content":"latest".repeat(1024)}),
            json!({"role":"user","content":"current"}),
        ];
        let mut run = Run::new();
        assert_eq!(TextFold::target(110, 100), 16);
        assert!(!run.reduce_rejected(&rows, 100, false, true, false));
        assert_eq!(run.project(&rows).as_ref(), rows.as_slice());
        assert!(run.reduce_rejected(&rows, 100, false, true, true));
        let view = run.project(&rows);
        assert_eq!(view[3..], rows[3..]);
        assert_ne!(view[2], rows[2]);
        assert!(!run.reduce_rejected(&rows, 100, false, true, true));
    }

    #[test]
    fn repeated_read_hints_are_ephemeral_and_never_change_results() {
        let mut run = Run::new();
        let rows = [json!({"role":"tool","content":"ok"})];
        for i in 1..=7 {
            if i == 4 {
                run.set_advisor(None);
            }
            run.begin_batch(&Default::default());
            run.observe_read("read", "{}", &json!({"output":"ok"}));
            assert_eq!(run.request_view(&rows).len(), if i == 3 { 2 } else { 1 });
            assert_eq!(run.project(&rows).as_ref(), rows.as_slice());
        }
    }

    #[test]
    fn meter_preserves_json_budget_and_unknown_cost() {
        let mut run = Run::new();
        run.context = json!({"estimated_input_tokens":80,"window":100});
        let mut usage = crate::usage::TaskUsage::default();
        usage.record(
            &json!({"prompt_tokens":100,"prompt_tokens_details":{"cached_tokens":0}}),
            "chat",
        );
        run.begin_batch(&usage);
        let rows = [json!({"role":"tool","content":"{}"})];
        let request = run.request_view(&rows);
        assert_eq!(request[0], rows[0]);
        assert!(request[1]["content"].as_str().unwrap().contains("ctx ~80%"));
        assert_eq!(run.project(&rows).len(), 1);
        assert!(
            request[1]["content"]
                .as_str()
                .unwrap()
                .contains("cache 0.0%")
        );
        assert!(!request[1].to_string().contains('$'));
        let text = [json!({"role":"tool","content":"hello"})];
        assert_eq!(run.request_view(&text)[0], text[0]);
        run.context = json!({"estimated_input_tokens":20,"window":100});
        run.begin_batch(&usage);
        assert_eq!(run.request_view(&text).len(), 1);
    }

    #[test]
    fn pressure_shortens_preview_without_losing_the_archived_text() {
        for (used, size) in [(50, 1024), (75, 512), (90, 256)] {
            let mut run = Run::new();
            run.context = json!({"capacity":100,"estimated_input_tokens":used});
            let mut result = json!({"output":"a".repeat(9000)});
            run.externalize_bounded(&mut result, None, true, usize::MAX);
            assert!(
                result["output"]
                    .as_str()
                    .unwrap()
                    .ends_with(&format!("\n{}", "a".repeat(size)))
            );
            assert_eq!(run.entries[0].1.len(), 9000);
        }
    }

    #[test]
    fn compact_archive_reference_survives_zero_preview_and_page_fits_encoded_budget() {
        let mut run = Run::new();
        let text = "你\"\n".repeat(50);
        let mut result = json!({"output":text});
        run.externalize_bounded(&mut result, Some(("durable-1".into(), text.len())), true, 0);
        assert_eq!(
            result["output"],
            "[Tool output durable-1: use read_tool_output]"
        );
        let page = run.page(&json!({"id":"durable-1","offset":5})).unwrap();
        let content = Run::page_within_budget(page, 5, 75).unwrap();
        assert!(content.len() <= 75);
        let page: Value = serde_json::from_str(&content).unwrap();
        let excerpt = page["text"].as_str().unwrap();
        assert!(!excerpt.is_empty());
        assert_eq!(excerpt, &text[5..5 + excerpt.len()]);
        assert_eq!(page["next_offset"], 5 + excerpt.len());
    }

    #[test]
    fn output_is_paged_without_splitting_utf8_or_crossing_tasks() {
        assert!(pages(vec![], &json!({"ranges":[{"id":"test"}]}), 256).is_err());
        let text = "你;".repeat(1800);
        let mut result = json!({"output":text});
        let mut run = Run::new();
        run.externalize_bounded(&mut result, None, false, usize::MAX);
        let id = &run.entries[0].0;
        assert!(result["output"].as_str().unwrap().contains(id));
        assert!(result["output"].as_str().unwrap().len() < text.len());
        let mut collected = String::new();
        let mut offset = json!(0);
        loop {
            let page = run.page(&json!({"id":id,"offset":offset})).unwrap();
            collected.push_str(page["text"].as_str().unwrap());
            offset = page["next_offset"].clone();
            if offset.is_null() {
                break;
            }
        }
        assert_eq!(collected, text);
        let tail = run.page(&json!({"id":id,"limit":6,"tail":true})).unwrap();
        assert_eq!(tail["text"], ";你;");
        assert_eq!(tail["offset"], text.len() - 5);
        assert!(run.page(&json!({"id":id,"offset":1})).is_err());
        assert!(run.page(&json!({"id":id,"limit":3})).is_err());
        let range = run.page(&json!({"id":id,"offset":1024,"limit":4})).unwrap();
        assert_eq!(range, json!({"text":"你;","next_offset":1028}));
        assert!(Run::new().page(&json!({"id":id})).is_err());
    }

    #[test]
    fn inline_boundary_preserves_short_output_without_allocating_a_reference() {
        let input = "x".repeat(INLINE_BYTES);
        let mut result = json!({"output":input});
        let mut run = Run::new();
        run.externalize_bounded(&mut result, None, false, usize::MAX);
        assert_eq!(result, json!({"output":input}));
        assert!(run.entries.is_empty());
        let mut result = json!({"output":input + "x"});
        run.externalize_bounded(&mut result, None, false, usize::MAX);
        assert!(result["output"].as_str().unwrap().contains("offset 1024"));
        assert_eq!(run.entries.len(), 1);
    }

    #[test]
    fn output_store_evicts_old_references_at_its_bound() {
        let mut run = Run::new();
        let text = "x".repeat(INLINE_BYTES + 1);
        run.externalize_bounded(&mut json!({"output":text}), None, false, usize::MAX);
        let oldest = run.entries.front().unwrap().0.clone();
        let mut repeat = json!({"output":text});
        run.externalize_bounded(&mut repeat, None, false, usize::MAX);
        assert!(
            repeat["output"]
                .as_str()
                .unwrap()
                .contains("Same complete result")
        );
        assert_eq!(run.entries.len(), 1);
        assert_eq!(run.entries[0].0, oldest);
        for n in 0..MAX_ENTRIES {
            run.externalize_bounded(
                &mut json!({"output":format!("{text}{n}")}),
                None,
                false,
                usize::MAX,
            );
        }
        assert_eq!(run.entries.len(), MAX_ENTRIES);
        assert!(run.page(&json!({"id":oldest})).is_err());
        assert!(
            run.page(&json!({"id":run.entries.back().unwrap().0}))
                .is_ok()
        );
    }
}
