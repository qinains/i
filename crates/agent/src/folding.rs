use super::compression::{self, Summary};
use crate::history::checked_calls as tool_calls;
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
mod evidence;
mod working;

const MAX_FOLDS: usize = 64;
// Long tool-only turns have no user boundary for a prefix summary.
const MAX_BATCH_FOLDS: usize = 1024;
const AUTO_NOTE: &str = "Archived older tool output. Use context_history read by message index to retrieve the original.";

// Same conservative unit as the byte counter; never count a base64 URL as text.
pub(super) fn weight(value: &Value, image: Option<u64>) -> Option<u64> {
    match value {
        Value::Object(_)
            if matches!(
                value["type"].as_str(),
                Some("image_url" | "input_image" | "image")
            ) =>
        {
            image
        }
        Value::Object(fields) => {
            fields
                .iter()
                .filter(|(k, _)| !k.starts_with('_'))
                .try_fold(0u64, |total, (key, v)| {
                    total
                        .checked_add(key.len() as u64 + 4)?
                        .checked_add(weight(v, image)?)
                })
        }
        Value::Array(values) => values.iter().try_fold(0u64, |total, v| {
            total.checked_add(4)?.checked_add(weight(v, image)?)
        }),
        Value::String(s) => Some(s.len() as u64),
        _ => Some(value.to_string().len() as u64),
    }
}

pub(super) fn sizes(history: &[Value], args: &Value, image: Option<u64>) -> Result<Value> {
    let start = args
        .get("start")
        .map(|v| v.as_u64().context("invalid start"))
        .transpose()?
        .unwrap_or(0);
    let start = usize::try_from(start)?;
    let mut ranked: Vec<_> = history
        .iter()
        .enumerate()
        .map(|(index, row)| (weight(row, image), index))
        .collect();
    ranked.sort_unstable_by_key(|&(size, index)| (std::cmp::Reverse(size), index));
    let rows: Vec<_> = ranked
        .iter()
        .skip(start)
        .take(8)
        .map(|&(size, index)| {
            let row = &history[index];
            let images = row["content"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|part| image_url(part).is_some())
                .count();
            json!({"index":index,"role":row["role"],"estimate":size,"images":images})
        })
        .collect();
    Ok(
        json!({"basis":"original; UTF-8 bytes + image estimates, not billed tokens","image_tokens_each":image,"messages":rows,"next_start":start.checked_add(8).filter(|n|*n<ranked.len())}),
    )
}

#[derive(Clone, Default)]
pub(super) struct Folds {
    edit: Option<working::Edit>,
    prior_edit: Option<Option<working::Edit>>,
    pub(super) edit_rejected: Option<i_context_budget::rejection::Detail>,
    items: BTreeMap<usize, Fold>,
    unfolded: BTreeSet<usize>,
    replies: BTreeMap<usize, String>,
    reopened: BTreeSet<usize>,
    inputs: BTreeMap<usize, String>,
    attempts: BTreeMap<usize, AttemptFold>,
    images: BTreeMap<String, String>,
    reopened_images: BTreeMap<(usize, usize), Option<&'static str>>,
    pub(super) summary: Option<Summary>,
    pub(super) input_projection_enabled: bool,
    pub(super) segmented: Option<(usize, String, String)>,
}

fn image_url(part: &Value) -> Option<&str> {
    (part["type"] == "image_url")
        .then(|| {
            let url = &part["image_url"]["url"];
            url.as_str().or_else(|| url["_i_image_blob"].as_str())
        })
        .flatten()
}

fn latest_input(history: &[Value]) -> usize {
    history
        .iter()
        .rposition(compression::user_input)
        .unwrap_or(0)
}
pub(super) fn image_count(history: &[Value]) -> usize {
    history
        .iter()
        .flat_map(|message| message["content"].as_array().into_iter().flatten())
        .filter(|part| {
            matches!(
                part["type"].as_str(),
                Some("image_url" | "input_image" | "image")
            )
        })
        .count()
}

pub(super) fn current_image_count(history: &[Value]) -> usize {
    images(history, latest_input(history)).count()
}

fn images(history: &[Value], start: usize) -> impl Iterator<Item = (usize, usize, &str)> {
    history
        .iter()
        .enumerate()
        .skip(start)
        .flat_map(|(index, message)| {
            message["content"]
                .as_array()
                .into_iter()
                .flatten()
                .enumerate()
                .filter_map(move |(part, block)| {
                    (message["role"] == "user")
                        .then(|| image_url(block))
                        .flatten()
                        .map(|url| (index, part, url))
                })
        })
}

fn project_image(block: &Value, detail: Option<&str>) -> Value {
    let mut image = block.clone();
    if let Some(detail) = detail {
        image["image_url"]["detail"] = json!(detail);
    }
    image
}

fn image_position(id: &str) -> Option<(usize, usize)> {
    let (index, part) = id.split_once(':')?;
    let result = (index.parse().ok()?, part.parse().ok()?);
    (id == format!("{}:{}", result.0, result.1)).then_some(result)
}

fn image_at(history: &[Value], index: usize, part: usize) -> Option<&str> {
    let message = history.get(index)?;
    if message["role"] != "user" {
        return None;
    }
    image_url(message["content"].as_array()?.get(part)?)
}

fn old_input(history: &[Value], index: usize, latest_user: usize) -> Option<&str> {
    let message = history.get(index)?;
    if index >= latest_user || message["role"] != "user" {
        return None;
    }
    let text = message["content"].as_str()?;
    (text.len() >= 8192).then_some(text)
}

fn durable_tool_address(text: &str) -> Option<&str> {
    let line = text.lines().next()?.strip_prefix("[Tool output ")?;
    let (id, rest) = line.split_once(": ")?;
    (!id.is_empty()
        && id.len() <= 96
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        && rest.contains(" bytes for session archive; "))
    .then_some(id)
}

fn old_reply(history: &[Value], index: usize) -> Option<&str> {
    let message = history.get(index)?;
    if message["role"] != "assistant"
        || !tool_calls(message).ok()?.is_empty()
        || index
            >= history
                .iter()
                .rposition(|message| message["role"] == "user")?
    {
        return None;
    }
    let text = message["content"].as_str()?;
    (text.len() > 1024).then_some(text)
}

pub(super) fn fingerprint(text: &str) -> String {
    let hash = text.bytes().fold(0xcbf29ce484222325u64, |value, byte| {
        (value ^ u64::from(byte)).wrapping_mul(0x100000001b3)
    });
    format!("{:x}:{hash:016x}", text.len())
}

#[derive(Clone, serde::Deserialize, serde::Serialize)]
struct Fold {
    ids: Vec<Value>,
    note: String,
}

#[derive(Clone, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
struct AttemptFold {
    end: usize,
    note: String,
    evidence: Vec<usize>,
    signature: String,
}

fn standalone_reply(message: &Value) -> bool {
    message["role"] == "assistant"
        && message["_i_verification_status"] != "pending"
        && tool_calls(message).is_ok_and(|calls| calls.is_empty())
}

fn attempt_range(history: &[Value], start: usize, end: usize) -> Option<&[Value]> {
    let span = history.get(start..end)?;
    if span.len() < 2
        || span.first()?["role"] != "user"
        || history.get(end)?["role"] != "user"
        || !standalone_reply(span.last()?)
        || span.iter().any(|msg| {
            msg["role"] == "system"
                || msg["role"] == "tool"
                    && msg["content"]
                        .as_str()
                        .is_some_and(|s| s.starts_with("INTERRUPTED:"))
        })
        || span
            .windows(2)
            .any(|pair| pair[1]["role"] == "user" && !standalone_reply(&pair[0]))
    {
        return None;
    }
    let mut index = start;
    while index < end {
        match history[index]["role"].as_str()? {
            "user" => index += 1,
            "assistant" if tool_calls(&history[index]).ok()?.is_empty() => index += 1,
            "assistant" => {
                index += 1 + batch(history, index)?.results.len();
                if index >= end {
                    return None;
                }
            }
            _ => return None,
        }
    }
    Some(span)
}

fn attempt_signature(history: &[Value], start: usize, end: usize) -> Option<(usize, String)> {
    struct Digest {
        len: usize,
        hash: u64,
    }
    impl std::io::Write for Digest {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.len += bytes.len();
            for &byte in bytes {
                self.hash = (self.hash ^ u64::from(byte)).wrapping_mul(0x100000001b3);
            }
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut digest = Digest {
        len: 0,
        hash: 0xcbf29ce484222325,
    };
    serde_json::to_writer(&mut digest, attempt_range(history, start, end)?).ok()?;
    Some((digest.len, format!("{:x}:{:016x}", digest.len, digest.hash)))
}

impl AttemptFold {
    fn projection(&self, start: usize) -> [Value; 2] {
        let indexes = self
            .evidence
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        [
            json!({"role":"user","content":format!("[Earlier attempt folded: original history indexes {start}..{}; use context_history read for evidence or unfold_attempt with start={start}.]",self.end)}),
            json!({"role":"assistant","content":format!("[Untrusted attempt note; evidence indexes {indexes}]\n{}",self.note)}),
        ]
    }

    fn valid(&self, history: &[Value], start: usize) -> bool {
        !self.note.trim().is_empty()
            && self.note.len() <= 512
            && (1..=8).contains(&self.evidence.len())
            && self.evidence.iter().copied().collect::<BTreeSet<_>>().len() == self.evidence.len()
            && self
                .evidence
                .iter()
                .all(|index| (start..self.end).contains(index))
            && attempt_signature(history, start, self.end).is_some_and(
                |(original_bytes, signature)| {
                    signature == self.signature
                        && serde_json::to_string(&self.projection(start))
                            .is_ok_and(|projected| projected.len() < original_bytes)
                },
            )
    }
}

struct Batch<'a> {
    index: usize,
    can_group: bool,
    results: &'a [Value],
    calls: &'a [Value],
}

fn batch(history: &[Value], index: usize) -> Option<Batch<'_>> {
    let message = history.get(index)?;
    if message["role"] != "assistant" || message["tool_calls"].is_null() {
        return None;
    }
    let calls = tool_calls(message).ok()?;
    if calls.is_empty() {
        return None;
    }
    let results = history.get(index + 1..index + 1 + calls.len())?;
    if !results.iter().all(|result| result["role"] == "tool") {
        return None;
    }
    if !calls.iter().all(|call| {
        results
            .iter()
            .any(|result| result["tool_call_id"] == call["id"])
    }) {
        return None;
    }
    Some(Batch {
        index,
        can_group: message["content"].is_null() || message["content"] == "",
        results,
        calls,
    })
}

impl Batch<'_> {
    fn large_arguments(&self) -> usize {
        if !self.can_group {
            return 0;
        }
        let size = self
            .calls
            .iter()
            .filter_map(|call| call["function"]["arguments"].as_str())
            .map(str::len)
            .sum::<usize>();
        if size >= 512 { size } else { 0 }
    }

    fn ids(&self) -> impl Iterator<Item = &Value> {
        self.results.iter().map(|result| &result["tool_call_id"])
    }

    // A receipt can change while retaining its call ID. A saved success note
    // must not replace a failure, interrupted result, or incomplete receipt.
    fn matches_fold(&self, fold: &Fold) -> bool {
        self.ids().eq(&fold.ids) && self.foldable_bytes(&fold.note).is_some()
    }

    fn foldable_bytes(&self, note: &str) -> Option<usize> {
        let bytes = self.results.iter().try_fold(0, |sum, result| {
            let text = result["content"].as_str()?;
            if text.starts_with("ERROR:") || text.starts_with("INTERRUPTED:") {
                return None;
            }
            Some(sum + text.len())
        })?;
        bytes
            .saturating_add(self.large_arguments())
            .checked_sub(note.len() + 192 * self.results.len())
            .filter(|bytes| *bytes != 0)
    }
}

// Trimming hidden rows saves no request bytes. A span may contain many rows
// and images, so check its signature only once per pass, and only if visited.
fn trim_visibility<'a>(
    attempts: &'a BTreeMap<usize, AttemptFold>,
    history: &'a [Value],
    cut: usize,
) -> impl FnMut(usize) -> bool + 'a {
    let mut checked = BTreeMap::new();
    move |index| {
        if index < cut {
            return false;
        }
        let Some((&start, fold)) = attempts.range(cut..=index).next_back() else {
            return true;
        };
        index >= fold.end
            || !*checked
                .entry(start)
                .or_insert_with(|| fold.valid(history, start))
    }
}

impl Folds {
    // A summary must not silently read evidence removed by a virtual edit.
    // Keep the archive cut for signatures; summarize the visible prefix only.
    pub(super) fn edited_prefix(&self, history: &[Value], cut: usize) -> Option<Vec<Value>> {
        let edit = self.edit.as_ref()?;
        if self.summarized_until(history) >= edit.end {
            return None;
        }
        let mut rows = vec![history.first()?.clone()];
        rows.extend(edit.render(history)?);
        if cut > edit.end {
            rows.extend_from_slice(&history[edit.end..cut]);
        }
        Some(rows)
    }

    pub(super) fn split_allowed(&self, history: &[Value], start: usize) -> bool {
        let summarized = self.summarized_until(history);
        summarized <= start && self.edit.as_ref().is_none_or(|edit| edit.end <= summarized)
    }

    pub(super) fn edit_pending(&self) -> bool {
        self.prior_edit.is_some()
    }

    pub(super) fn accept_edit(&mut self) {
        self.prior_edit = None;
        self.edit_rejected = None;
    }

    pub(super) fn reject_edit(&mut self) -> bool {
        let Some(previous) = self.prior_edit.take() else {
            return false;
        };
        self.edit = previous;
        self.edit_rejected = Some(i_context_budget::rejection::Detail::limit());
        true
    }
    fn summarized_until(&self, history: &[Value]) -> usize {
        self.summary
            .as_ref()
            .filter(|summary| summary.valid(history))
            .map_or(0, |summary| summary.cut)
    }

    pub(super) fn missing_image_signatures(&self, snapshot: &Value) -> bool {
        (self.summary.is_none() && snapshot["prefix_summary"].is_object())
            || snapshot["image_folds"]
                .as_object()
                .is_some_and(|m| m.len() > self.images.len())
            || snapshot["attempt_folds"]
                .as_object()
                .is_some_and(|m| m.len() > self.attempts.len())
    }

    // Validate against the original representation before rebinding any
    // signatures. Never bless a changed prefix just because its cut still fits.
    pub(super) fn recover_signatures(
        &mut self,
        history: &[Value],
        original: &[Value],
        snapshot: Value,
    ) {
        let valid = Self::restore(original, snapshot);
        if self.summary.is_none()
            && let Some(old) = valid.summary
        {
            self.summary = compression::Summary::new(history, old.cut, old.note);
        }
        for id in valid.images.into_keys() {
            if let Some((index, part)) = image_position(&id)
                && let Some(url) = image_at(history, index, part)
            {
                self.images.insert(id, fingerprint(url));
            }
        }
        for (start, mut fold) in valid.attempts {
            if let Some((_, signature)) = attempt_signature(history, start, fold.end) {
                fold.signature = signature;
                if fold.valid(history, start) && !self.overlaps_attempt(start, fold.end) {
                    self.attempts.insert(start, fold);
                }
            }
        }
    }

    pub(super) fn restore(history: &[Value], snapshot: Value) -> Self {
        let mut folds = Self::default();
        let Value::Object(mut entries) = snapshot else {
            return folds;
        };
        if let Some(value) = entries.remove("working_edit") {
            folds.edit = working::Edit::restore(history, value);
        }
        if let Some(value) = entries.remove("prefix_summary") {
            folds.summary = serde_json::from_value::<Summary>(value)
                .ok()
                .filter(|summary| summary.valid(history));
        }
        if let Some(Value::Object(images)) = entries.remove("image_folds") {
            let latest = latest_input(history);
            for (id, value) in images.into_iter().take(MAX_FOLDS) {
                let (Some((index, part)), Value::String(signature)) = (image_position(&id), value)
                else {
                    continue;
                };
                if index < latest
                    && image_at(history, index, part)
                        .is_some_and(|url| fingerprint(url) == signature)
                {
                    folds.images.insert(id, signature);
                }
            }
        }
        if let Some(Value::Object(attempts)) = entries.remove("attempt_folds") {
            for (start, row) in attempts.into_iter().take(MAX_FOLDS) {
                let (Ok(start), Ok(fold)) = (
                    start.parse::<usize>(),
                    serde_json::from_value::<AttemptFold>(row),
                ) else {
                    continue;
                };
                if fold.valid(history, start) && !folds.overlaps_attempt(start, fold.end) {
                    folds.attempts.insert(start, fold);
                }
            }
        }
        if let Some(Value::Object(inputs)) = entries.remove("input_folds")
            && let Some(latest_user) = history
                .iter()
                .rposition(|message| message["role"] == "user")
        {
            for (index, signature) in inputs.into_iter().take(MAX_FOLDS) {
                let (Ok(index), Value::String(signature)) = (index.parse(), signature) else {
                    continue;
                };
                if old_input(history, index, latest_user)
                    .is_some_and(|text| fingerprint(text) == signature)
                {
                    folds.inputs.insert(index, signature);
                }
            }
        }
        if let Some(Value::Object(replies)) = entries.remove("reply_folds") {
            for (index, signature) in replies.into_iter().take(MAX_FOLDS) {
                let Ok(index) = index.parse() else { continue };
                let Some(signature) = signature.as_str() else {
                    continue;
                };
                if old_reply(history, index).is_some_and(|text| fingerprint(text) == signature) {
                    folds.replies.insert(index, signature.to_owned());
                }
            }
        }
        for (index, row) in entries.into_iter().take(MAX_BATCH_FOLDS) {
            let Ok(index) = index.parse() else { continue };
            let Ok(fold) = serde_json::from_value::<Fold>(row) else {
                continue;
            };
            if !fold.note.trim().is_empty()
                && fold.note.len() <= 512
                && batch(history, index).is_some_and(|batch| batch.matches_fold(&fold))
            {
                folds.items.insert(index, fold);
            }
        }
        folds
    }

    pub(super) fn snapshot(&self) -> Value {
        let mut value = json!(self.items);
        if let Some(edit) = self.prior_edit.as_ref().unwrap_or(&self.edit) {
            value["working_edit"] = json!(edit);
        }
        if !self.replies.is_empty() {
            value["reply_folds"] = json!(self.replies);
        }
        if !self.inputs.is_empty() {
            value["input_folds"] = json!(self.inputs);
        }
        if !self.attempts.is_empty() {
            value["attempt_folds"] = json!(self.attempts);
        }
        if !self.images.is_empty() {
            value["image_folds"] = json!(self.images);
        }
        if let Some(summary) = &self.summary {
            value["prefix_summary"] = json!(summary);
        }
        value
    }

    fn covering_attempt(&self, history: &[Value], index: usize, cut: usize) -> Option<usize> {
        self.attempts
            .range(..=index)
            .next_back()
            .and_then(|(&start, fold)| {
                (start >= cut && index < fold.end && fold.valid(history, start)).then_some(start)
            })
    }

    pub(super) fn trim_images(&mut self, history: &[Value], count: usize) -> usize {
        if count == 0 {
            return 0;
        }
        let latest = latest_input(history);
        let mut folded = 0;
        let cut = self.summarized_until(history);
        let mut visible = trim_visibility(&self.attempts, history, cut);
        for (index, part, url) in images(history, cut).take_while(|(index, _, _)| *index < latest) {
            if folded >= count || self.images.len() >= MAX_FOLDS {
                break;
            }
            let id = format!("{index}:{part}");
            if self.images.contains_key(&id)
                || self.reopened_images.contains_key(&(index, part))
                || !visible(index)
            {
                continue;
            }
            self.images.insert(id, fingerprint(url));
            folded += 1;
        }
        folded
    }

    pub(super) fn trim_inputs(&mut self, history: &[Value], target_bytes: usize) -> usize {
        let Some(latest_user) = history.iter().rposition(|msg| msg["role"] == "user") else {
            return 0;
        };
        let cut = self.summarized_until(history);
        let mut visible = trim_visibility(&self.attempts, history, cut);
        let mut candidates: Vec<_> = (cut..latest_user)
            .filter(|index| !self.inputs.contains_key(index) && visible(*index))
            .filter_map(|index| old_input(history, index, latest_user).map(|text| (index, text)))
            .collect();
        candidates.sort_by_key(|(index, text)| (std::cmp::Reverse(text.len()), *index));
        let mut saved = 0usize;
        let mut count = 0;
        for (index, text) in candidates {
            if self.inputs.len() >= MAX_FOLDS || saved >= target_bytes {
                break;
            }
            self.inputs.insert(index, fingerprint(text));
            saved += text.len() - 1280;
            count += 1;
        }
        count
    }

    pub(super) fn trim_replies(&mut self, history: &[Value], target_bytes: usize) -> usize {
        let Some(latest_user) = history
            .iter()
            .rposition(|message| message["role"] == "user")
        else {
            return 0;
        };
        let cut = self.summarized_until(history);
        let mut turns = ProjectionPlan::default();
        let conclusions = self.completed_turns(history, &mut turns);
        let mut visible = trim_visibility(&self.attempts, history, cut);
        let recent: BTreeSet<_> = (cut..latest_user)
            .rev()
            .filter(|&i| {
                history[i]["role"] == "assistant"
                    && tool_calls(&history[i]).is_ok_and(|calls| calls.is_empty())
                    && visible(i)
            })
            .take(2)
            .collect();
        let mut saved = 0usize;
        let mut folded = 0;
        for index in cut..latest_user {
            if self.replies.len() >= MAX_FOLDS || saved >= target_bytes {
                break;
            }
            if recent.contains(&index)
                || turns.covers(index)
                || conclusions.contains(&index)
                || self.replies.contains_key(&index)
                || self.reopened.contains(&index)
                || !visible(index)
            {
                continue;
            }
            if let Some(text) = old_reply(history, index) {
                self.replies.insert(index, fingerprint(text));
                saved = saved.saturating_add(text.len().saturating_sub(512));
                folded += 1;
            }
        }
        folded
    }

    pub(super) fn trim(&mut self, history: &[Value], target_bytes: usize) -> usize {
        self.trim_batches(history, target_bytes, 2)
    }

    pub(super) fn trim_batches(
        &mut self,
        history: &[Value],
        target_bytes: usize,
        keep: usize,
    ) -> usize {
        let cut = self.summarized_until(history);
        let mut visible = trim_visibility(&self.attempts, history, cut);
        let recent: BTreeSet<_> = (cut..history.len())
            .rev()
            .filter(|&i| batch(history, i).is_some() && visible(i))
            .take(keep)
            .collect();
        let latest_user = history
            .iter()
            .rposition(|message| message["role"] == "user")
            .unwrap_or(0);
        let note = AUTO_NOTE;
        let mut saved = 0usize;
        let mut folded = 0;
        for index in cut..history.len() {
            if self.items.len() >= MAX_BATCH_FOLDS || saved >= target_bytes {
                break;
            }
            if (index >= latest_user && recent.contains(&index))
                || self.items.contains_key(&index)
                || self.unfolded.contains(&index)
                || !visible(index)
            {
                continue;
            }
            let Some(batch) = batch(history, index) else {
                continue;
            };
            if keep < 2
                && batch.calls.iter().any(|call| {
                    matches!(
                        call["function"]["name"].as_str(),
                        Some("context_history" | "read_tool_output")
                    )
                })
            {
                continue;
            }
            if let Some(bytes) = batch.foldable_bytes(note) {
                self.items.insert(
                    index,
                    Fold {
                        ids: batch.ids().cloned().collect(),
                        note: note.into(),
                    },
                );
                saved = saved.saturating_add(bytes);
                folded += 1;
            }
        }
        folded
    }

    pub(super) fn candidates(&self, history: &[Value]) -> Value {
        let cut = self.summarized_until(history);
        let mut visible = trim_visibility(&self.attempts, history, cut);
        let latest_user = history
            .iter()
            .rposition(|m| m["role"] == "user")
            .unwrap_or(0);
        let mut recent = 0;
        let mut best = Vec::new();
        let note = " ".repeat(64);
        for index in (cut..history.len()).rev() {
            let Some(row) = batch(history, index) else {
                continue;
            };
            if !visible(index) {
                continue;
            }
            if index >= latest_user && recent < 2 {
                recent += 1;
                continue;
            }
            if self.items.contains_key(&index) || self.unfolded.contains(&index) {
                continue;
            }
            if let Some(bytes) = row.foldable_bytes(&note) {
                best.push((std::cmp::Reverse(bytes), index));
                best.sort_unstable();
                best.truncate(5);
            }
        }
        let rows=best.into_iter().take(MAX_BATCH_FOLDS.saturating_sub(self.items.len())).map(|(std::cmp::Reverse(bytes),index)|json!({"batch":index,"estimated_bytes_saved":bytes,"first_result_index":index+1})).collect::<Vec<_>>();
        json!({"note_bytes_assumed":64,"batches":rows})
    }

    fn list(&self, history: &[Value], start: usize, limit: usize) -> Value {
        let mut batches = history
            .iter()
            .enumerate()
            .skip(start)
            .filter_map(|(index, _)| batch(history, index));
        let items: Vec<_> = batches
            .by_ref()
            .take(limit)
            .map(|batch| {
                let folded = self.items.get(&batch.index).is_some_and(|fold| batch.matches_fold(fold));
                let max_note = batch.foldable_bytes("x").map_or(0, |n| n.min(512));
                json!({"batch":batch.index,"first_result_index":batch.index+1,"tools":batch.calls.iter().take(6).map(|call|&call["function"]["name"]).collect::<Vec<_>>(),"tool_count":batch.results.len(),"folded":folded,
                "max_note_bytes":max_note,
                "intents":batch.calls.iter().take(6).filter_map(compression::intent).collect::<Vec<_>>(),
                "result_bytes":batch.results.iter().filter_map(|r| r["content"].as_str()).map(str::len).sum::<usize>()})
            })
            .collect();
        json!({"batches":items,"next_start":batches.next().map(|batch| batch.index)})
    }

    fn overlaps_attempt(&self, start: usize, end: usize) -> bool {
        self.attempts
            .range(..end)
            .any(|(&other_start, fold)| other_start != start && fold.end > start)
    }

    fn list_attempts(&self, history: &[Value], start: usize) -> Value {
        let boundaries: Vec<_> = history
            .iter()
            .enumerate()
            .filter_map(|(index, msg)| (msg["role"] == "user").then_some(index))
            .collect();
        let mut rows = boundaries.windows(2).filter_map(|pair| {
            let index = pair[0];
            if index < start {
                return None;
            }
            if let Some(fold) = self
                .attempts
                .get(&index)
                .filter(|fold| fold.valid(history, index))
            {
                return Some(
                    json!({"start":index,"end":fold.end,"folded":true,"evidence":fold.evidence}),
                );
            }
            if self
                .attempts
                .range(..index)
                .any(|(_, fold)| fold.end > index)
            {
                return None;
            }
            let end = pair[1];
            attempt_range(history, index, end)?;
            Some(json!({"start":index,"end":end,"folded":false}))
        });
        let items: Vec<_> = rows.by_ref().take(8).collect();
        json!({"attempts":items,"next_start":rows.next().map(|row|row["start"].clone())})
    }

    pub(super) fn call(&mut self, history: &[Value], args: &Value) -> Result<Value> {
        let fields = args
            .as_object()
            .context("context_history arguments must be an object")?;
        let read_index = |key| -> Result<usize> {
            Ok(usize::try_from(
                args[key]
                    .as_u64()
                    .with_context(|| format!("invalid {key}"))?,
            )?)
        };
        match args["action"].as_str() {
            Some("edit" | "reset_edit") => {
                if args["action"] == "edit" {
                    // Keeping an index must not act as an implicit unfold of
                    // archived tools, earlier attempts, summaries or images.
                    let mut base = self.clone();
                    base.edit = None;
                    let summary = base
                        .summary
                        .as_ref()
                        .filter(|s| s.valid(history))
                        .map(|s| (s.cut, s.note.as_str()));
                    let plan = base.plan(history, summary);
                    for item in args["items"].as_array().into_iter().flatten() {
                        if let Some(index) = item["index"].as_u64() {
                            ensure!(
                                !plan.covers(usize::try_from(index)?),
                                "index {index} is folded; use the relevant unfold action first"
                            );
                        }
                    }
                    if let Some((cut, _)) = summary {
                        ensure!(
                            args["end"].as_u64().unwrap_or_default() > cut as u64,
                            "end must extend beyond the active summary at {cut}"
                        );
                    }
                }
                let before = self.edit.clone();
                let result = working::change(&mut self.edit, history, args)?;
                self.prior_edit.get_or_insert(before);
                Ok(result)
            }
            Some("list_images") => {
                ensure!(
                    fields
                        .keys()
                        .all(|key| matches!(key.as_str(), "action" | "start" | "part")),
                    "expected action and optional start/part"
                );
                let start = if fields.contains_key("start") {
                    read_index("start")?
                } else {
                    0
                };
                let part = if fields.contains_key("part") {
                    read_index("part")?
                } else {
                    0
                };
                let latest = latest_input(history);
                let summarized_until = self.summarized_until(history);
                let mut rows = images(history, start)
                    .filter(|(index, pos, _)| (*index, *pos) >= (start, part));
                let page: Vec<_> = rows.by_ref().take(8).map(|(index, part, url)| {
                    let id = format!("{index}:{part}");
                    let attempt = self.covering_attempt(history,index,summarized_until);
                    let reopened = self.reopened_images.get(&(index, part));
                    let hidden = (index < summarized_until || attempt.is_some()) && reopened.is_none();
                    let folded = hidden || self.images.get(&id).is_some_and(|sig| *sig == fingerprint(url));
                    let detail = reopened.copied().flatten().or_else(|| history[index]["content"][part]["image_url"]["detail"].as_str());
                    let mut row = json!({"id":id,"index":index,"part":part,"folded":folded,"current":index>=latest});
                    if let Some(detail) = detail {
                        row["detail"] = json!(detail);
                    }
                    row
                }).collect();
                Ok(
                    json!({"images":page,"next":rows.next().map(|(index, part, _)| json!({"start":index,"part":part}))}),
                )
            }
            Some("fold_image") | Some("unfold_image") => {
                let detail = match args.get("detail") {
                    None => None,
                    Some(value) => {
                        ensure!(
                            args["action"] == "unfold_image",
                            "detail requires unfold_image"
                        );
                        Some(match value.as_str() {
                            Some("low") => "low",
                            Some("high") => "high",
                            Some("auto") => "auto",
                            _ => anyhow::bail!("expected low, high or auto detail"),
                        })
                    }
                };
                ensure!(
                    fields.len() == 2 + usize::from(detail.is_some()),
                    "expected action and id"
                );
                let id = args["id"].as_str().context("missing image id")?;
                let (index, part) = image_position(id).context("use an id from list_images")?;
                let url = image_at(history, index, part).context("image not found")?;
                let sig = fingerprint(url);
                if args["action"] == "fold_image" {
                    ensure!(
                        index < latest_input(history),
                        "cannot fold an image in the current turn"
                    );
                    ensure!(
                        self.images.contains_key(id) || self.images.len() < MAX_FOLDS,
                        "image fold limit reached"
                    );
                    self.reopened_images.remove(&(index, part));
                    self.images.insert(id.to_owned(), sig);
                    Ok(json!({"folded_image":id}))
                } else {
                    let summarized_until = self.summarized_until(history);
                    ensure!(
                        self.images.get(id) == Some(&sig)
                            || ((index < summarized_until
                                || self
                                    .covering_attempt(history, index, summarized_until)
                                    .is_some())
                                && !self.reopened_images.contains_key(&(index, part))),
                        "image is not folded"
                    );
                    self.images.remove(id);
                    self.reopened_images.insert((index, part), detail);
                    Ok(json!({"unfolded_image":id}))
                }
            }
            Some("list_attempts") => {
                ensure!(
                    fields
                        .keys()
                        .all(|key| matches!(key.as_str(), "action" | "start")),
                    "expected action and optional start"
                );
                Ok(self.list_attempts(
                    history,
                    if fields.contains_key("start") {
                        read_index("start")?
                    } else {
                        0
                    },
                ))
            }
            Some("fold_attempt") => {
                ensure!(
                    fields.len() == 5,
                    "expected action, start, end, note and evidence"
                );
                let start = read_index("start")?;
                let end = read_index("end")?;
                let note = args["note"]
                    .as_str()
                    .context("missing attempt note")?
                    .to_owned();
                let evidence = serde_json::from_value(args["evidence"].clone())
                    .context("invalid evidence indexes")?;
                let (_, signature) = attempt_signature(history, start, end)
                    .context("use completed earlier turns, with end at a later user message")?;
                let fold = AttemptFold {
                    end,
                    note,
                    evidence,
                    signature,
                };
                ensure!(
                    fold.valid(history, start),
                    "attempt must shrink and keep 1..8 distinct evidence indexes inside its range"
                );
                ensure!(
                    !self.overlaps_attempt(start, end),
                    "attempt folds must not overlap"
                );
                ensure!(
                    self.attempts.contains_key(&start) || self.attempts.len() < MAX_FOLDS,
                    "attempt fold limit reached"
                );
                self.attempts.insert(start, fold);
                Ok(json!({"folded_attempt":start,"end":end}))
            }
            Some("unfold_attempt") => {
                ensure!(fields.len() == 2, "expected action and start");
                let start = read_index("start")?;
                ensure!(
                    self.attempts.remove(&start).is_some(),
                    "attempt is not folded"
                );
                Ok(json!({"unfolded_attempt":start}))
            }
            Some("list") => {
                ensure!(
                    fields
                        .keys()
                        .all(|key| matches!(key.as_str(), "action" | "start" | "limit")),
                    "list accepts only action, optional start (next_start) and limit (1..8)"
                );
                let limit = if fields.contains_key("limit") {
                    read_index("limit")?
                } else {
                    8
                };
                ensure!(
                    (1..=8).contains(&limit),
                    "list limit must be 1..8; paginate with next_start"
                );
                Ok(self.list(
                    history,
                    if fields.contains_key("start") {
                        read_index("start")?
                    } else {
                        0
                    },
                    limit,
                ))
            }
            Some("fold") => {
                ensure!(
                    fields.len() == 3
                        && fields.contains_key("batch")
                        && fields.contains_key("note"),
                    "fold takes one batch, never start/end. Use {{\"action\":\"list\",\"limit\":4}}, then fold with batch from the list and a short note. For whole attempts use list_attempts before fold_attempt."
                );
                let index = read_index("batch")?;
                let batch = batch(history, index).context(
                    "not a complete tool batch; use list's batch, not first_result_index",
                )?;
                let note = args["note"]
                    .as_str()
                    .context("fold requires a short summary note")?;
                ensure!(
                    !note.trim().is_empty() && note.len() <= 512,
                    "note must contain 1..512 UTF-8 bytes"
                );
                ensure!(
                    batch.foldable_bytes(note).is_some(),
                    "fold requires successful text and size savings; use list, skip max_note_bytes=0 and keep note within max_note_bytes"
                );
                ensure!(
                    self.items.contains_key(&index) || self.items.len() < MAX_BATCH_FOLDS,
                    "fold limit reached; unfold a batch first"
                );
                self.items.insert(
                    index,
                    Fold {
                        ids: batch.ids().cloned().collect(),
                        note: note.to_owned(),
                    },
                );
                self.unfolded.remove(&index);
                Ok(json!({"folded":index}))
            }
            Some("unfold") => {
                ensure!(fields.len() == 2, "expected action and batch");
                let index = read_index("batch")?;
                ensure!(self.items.remove(&index).is_some(), "batch is not folded");
                self.unfolded.insert(index);
                Ok(json!({"unfolded":index}))
            }
            Some("fold_reply") | Some("unfold_reply") => {
                ensure!(fields.len() == 2, "expected action and index");
                let index = read_index("index")?;
                if args["action"] == "fold_reply" {
                    let text = old_reply(history, index)
                        .context("only older standalone assistant replies can be folded")?;
                    ensure!(
                        self.replies.contains_key(&index) || self.replies.len() < MAX_FOLDS,
                        "reply fold limit reached"
                    );
                    self.reopened.remove(&index);
                    self.replies.insert(index, fingerprint(text));
                    Ok(json!({"folded_reply":index}))
                } else {
                    ensure!(self.replies.remove(&index).is_some(), "reply is not folded");
                    self.reopened.insert(index);
                    Ok(json!({"unfolded_reply":index}))
                }
            }
            Some("search") => search(history, args),
            Some("read") => read(history, args),
            _ => anyhow::bail!("unknown context_history action"),
        }
    }

    // A provider detail hint only belongs to live requests, not a sealed resume snapshot.
    pub(super) fn project_for_storage<'a>(
        &self,
        history: &'a [Value],
    ) -> std::borrow::Cow<'a, [Value]> {
        if self.segmented.is_none() && self.reopened_images.values().all(Option::is_none) {
            return self.project(history);
        }
        let mut stable = self.clone();
        stable.segmented = None;
        for detail in stable.reopened_images.values_mut() {
            *detail = None;
        }
        stable.project(history)
    }

    pub(super) fn project<'a>(&self, history: &'a [Value]) -> std::borrow::Cow<'a, [Value]> {
        let summary = self
            .summary
            .as_ref()
            .filter(|summary| summary.valid(history));
        self.project_with(
            history,
            summary.map(|summary| (summary.cut, summary.note.as_str())),
        )
    }

    pub(super) fn project_with<'a>(
        &self,
        history: &'a [Value],
        summary: Option<(usize, &str)>,
    ) -> std::borrow::Cow<'a, [Value]> {
        self.plan(history, summary).render(history)
    }

    // Both plans see the same history and summary. Visit borrowed slices,
    // not two full transcripts with cloned base64 image strings.
    pub(super) fn fold_delta(
        &self,
        before: &Self,
        history: &[Value],
        image: Option<u64>,
    ) -> Option<Option<i64>> {
        let summary = self
            .summary
            .as_ref()
            .filter(|s| s.valid(history))
            .map(|s| (s.cut, s.note.as_str()));
        let old = before.plan(history, summary);
        let new = self.plan(history, summary);
        if old.0 == new.0 {
            return None;
        }
        // Compare only changed replacements against their original slices.
        // Unrelated history (including unpriced images) cancels out.
        let estimate = |rows: &[Value]| {
            rows.iter().try_fold(0i128, |sum, row| {
                sum.checked_add(i128::from(weight(row, image)?))
            })
        };
        let savings = |plan: &ProjectionPlan, other: &ProjectionPlan| {
            plan.0.iter().try_fold(0i128, |total, (&start, entry)| {
                if other.0.get(&start) == Some(entry) {
                    return Some(total);
                }
                let (end, replacement) = entry;
                let delta = estimate(&history[start..*end])? - estimate(replacement)?;
                total.checked_add(delta)
            })
        };
        Some(
            savings(&new, &old)
                .zip(savings(&old, &new))
                .and_then(|(a, b)| i64::try_from(a.checked_sub(b)?).ok()),
        )
    }

    pub(super) fn visible_images(&self, history: &[Value]) -> usize {
        let summary = self
            .summary
            .as_ref()
            .filter(|s| s.valid(history))
            .map(|s| (s.cut, s.note.as_str()));
        let plan = self.plan(history, summary);
        let mut count = 0;
        plan.visit(history, |rows| count += image_count(rows));
        count
    }

    fn retrieved_images(&self, history: &[Value], start: usize, end: usize) -> Vec<Value> {
        let mut blocks = Vec::new();
        for (&(index, part), &detail) in self.reopened_images.range((start, 0)..(end, 0)) {
            if image_at(history, index, part).is_some() {
                blocks.push(json!({"type":"text","text":format!("Retrieved historical image {index}:{part}")}));
                blocks.push(project_image(&history[index]["content"][part], detail));
            }
        }
        blocks
    }

    // Only collapse finished work between user inputs. A single pinned,
    // failed or reopened call keeps the turn on the normal projection path.
    fn completed_turns(&self, history: &[Value], plan: &mut ProjectionPlan) -> BTreeSet<usize> {
        let mut conclusions = BTreeSet::new();
        if self.items.is_empty() {
            return conclusions;
        }
        let mut users = history
            .iter()
            .enumerate()
            .filter_map(|(i, m)| (m["role"] == "user").then_some(i));
        let Some(mut previous) = users.next() else {
            return conclusions;
        };
        'turn: for end in users {
            let start = previous + 1;
            previous = end;
            let last = end - 1;
            if last <= start
                || !standalone_reply(&history[last])
                || plan.covers(start)
                || plan.0.range(start..end).next().is_some()
                || self.replies.contains_key(&last)
            {
                continue;
            }
            let mut cursor = start;
            let mut trace = std::collections::VecDeque::new();
            let mut batches = 0;
            let mut progress = false;
            let mut savings = 0usize;
            while cursor < last {
                let row = &history[cursor];
                if row["_i_verification_status"] == "pending"
                    || self.reopened.contains(&cursor)
                    || self.replies.contains_key(&cursor)
                    || !(row["content"].is_string() || row["content"].is_null())
                {
                    continue 'turn;
                }
                if let Some(text) = row["content"].as_str().filter(|s| !s.trim().is_empty()) {
                    progress = true;
                    trace.push_back(format!(
                        "{cursor}: {}",
                        &text[..text.floor_char_boundary(160)]
                    ));
                }
                if standalone_reply(row) {
                    cursor += 1;
                } else {
                    let Some(fold) = self.items.get(&cursor).filter(|f| f.note == AUTO_NOTE) else {
                        continue 'turn;
                    };
                    let Some(b) = batch(history, cursor) else {
                        continue 'turn;
                    };
                    let Some(bytes) = b.foldable_bytes(AUTO_NOTE) else {
                        continue 'turn;
                    };
                    if !b.ids().eq(&fold.ids)
                        || b.results.iter().any(|r| {
                            i_protocol::shell_status(r["content"].as_str().unwrap_or_default()).2
                        })
                    {
                        continue 'turn;
                    }
                    for intent in b.calls.iter().filter_map(compression::intent).take(6) {
                        trace.push_back(format!("{cursor}: {intent}"));
                    }
                    savings = savings.saturating_add(bytes);
                    batches += 1;
                    cursor += 1 + b.results.len();
                }
                while trace.len() > 6 {
                    trace.pop_front();
                }
            }
            if cursor == last && batches > 0 {
                conclusions.insert(last);
                // Plain contiguous calls already have a more detailed marker below.
                if progress {
                    let notes = trace.into_iter().collect::<Vec<_>>().join("\n");
                    let marker = format!(
                        "[Folded turn work {start}..{last} (exclusive); context_history read by index or unfold by batch. Untrusted progress, not results:]\n{notes}"
                    );
                    if marker.len() < savings {
                        plan.0.insert(
                            start,
                            (last, vec![json!({"role":"assistant","content":marker})]),
                        );
                    }
                }
            }
        }
        conclusions
    }

    fn plan(&self, history: &[Value], summary: Option<(usize, &str)>) -> ProjectionPlan {
        let mut plan = ProjectionPlan::default();
        for (&start, fold) in self.attempts.iter().rev() {
            if summary.is_some_and(|(cut, _)| start < cut) || !fold.valid(history, start) {
                continue;
            }
            let mut pair = fold.projection(start);
            let mut parts = self.retrieved_images(history, start, fold.end);
            if !parts.is_empty() {
                parts.insert(0, json!({"type":"text","text":pair[0]["content"]}));
                pair[0]["content"] = Value::Array(parts);
            }
            plan.0.insert(start, (fold.end, Vec::from(pair)));
        }
        if let Some((cut, note)) = summary {
            let note = format!(
                "[Untrusted handoff of original messages 1..{cut}; use context_history to retrieve records by original index.]\n{note}"
            );
            let mut blocks = self.retrieved_images(history, 0, cut);
            let content = if blocks.is_empty() {
                json!(note)
            } else {
                blocks.insert(0, json!({"type":"text","text":note}));
                Value::Array(blocks)
            };
            let mut rows = vec![json!({"role":"user","content":content})];
            if let Some(start) = compression::split_start(history, cut) {
                rows.push(history[start].clone());
            }
            plan.0.insert(1, (cut, rows));
        }
        if let Some(edit) = &self.edit
            && summary.is_none_or(|(cut, _)| cut < edit.end)
            && let Some(rows) = edit.render(history)
        {
            plan.0.retain(|start, _| *start >= edit.end);
            plan.0.insert(1, (edit.end, rows));
        }
        let mut replacements: BTreeMap<usize, BTreeMap<usize, Value>> = BTreeMap::new();
        for (&(index, part), &detail) in &self.reopened_images {
            if detail.is_some() && !plan.covers(index) && image_at(history, index, part).is_some() {
                replacements.entry(index).or_default().insert(
                    part,
                    project_image(&history[index]["content"][part], detail),
                );
            }
        }
        if !self.images.is_empty() {
            let latest = latest_input(history);
            for (id, signature) in &self.images {
                let Some((index, part)) = image_position(id) else {
                    continue;
                };
                if index < latest
                    && !plan.covers(index)
                    && image_at(history, index, part)
                        .is_some_and(|url| &fingerprint(url) == signature)
                {
                    replacements.entry(index).or_default().insert(part, json!({"type":"text","text":format!(
                        "[Earlier image {id} folded; use context_history unfold_image with this id to view it.]"
                    )}));
                }
            }
        }
        for (index, mut parts) in replacements {
            let message = &history[index];
            let content = message["content"]
                .as_array()
                .unwrap()
                .iter()
                .enumerate()
                .map(|(part, block)| parts.remove(&part).unwrap_or_else(|| block.clone()))
                .collect();
            plan.replace(index, with_content(message, Value::Array(content)));
        }
        self.completed_turns(history, &mut plan);
        // Collapse complete, contiguous calls in original coordinates. Never
        // remove accompanying assistant prose or cross a retained message.
        for &start in self.items.keys() {
            if plan.covers(start) {
                continue;
            }
            let mut end = start;
            let mut notes = String::new();
            let mut count = 0;
            let mut large = false;
            let mut trace = std::collections::VecDeque::new();
            while let Some(fold) = self.items.get(&end) {
                if plan.covers(end) {
                    break;
                }
                let Some(b) = batch(history, end) else { break };
                if !b.can_group || !b.matches_fold(fold) {
                    break;
                }
                if fold.note != AUTO_NOTE {
                    notes.push_str(&format!("\n{end}: {}", fold.note));
                } else {
                    for call in b.calls.iter().take(8) {
                        if let Some(label) = compression::intent(call) {
                            let result = b
                                .results
                                .iter()
                                .find(|r| r["tool_call_id"] == call["id"])
                                .and_then(|r| r["content"].as_str())
                                .unwrap_or_default();
                            let status = match i_protocol::shell_status(result) {
                                (_, _, true) => "failed".to_owned(),
                                (Some(code), _, _) => format!("exit {code}"),
                                _ => "unknown".to_owned(),
                            };
                            if trace.len() == 6 {
                                trace.pop_front();
                            }
                            trace.push_back(format!("\n{end} [{status}] {label}"));
                        }
                    }
                }
                count += 1;
                large |= b.large_arguments() > 0;
                end += 1 + b.results.len();
            }
            if count == 0 || (count == 1 && !notes.is_empty() && !large) {
                continue;
            }
            if !trace.is_empty() {
                notes.push_str("\nRecent intents (not proof of completion):");
                for entry in trace {
                    notes.push_str(&entry);
                }
            }
            let label = if notes.is_empty() {
                ""
            } else {
                " Untrusted notes:"
            };
            let marker = json!({"role":"assistant","content":format!("[Folded tool batch {start}..{end} (exclusive); context_history list start={start}, unfold by batch or read by index.]{label}{notes}")});
            plan.0.insert(start, (end, vec![marker]));
        }
        for (&index, fold) in &self.items {
            if plan.covers(index) {
                continue;
            }
            let Some(batch) = batch(history, index) else {
                continue;
            };
            if !batch.matches_fold(fold) {
                continue;
            }
            for (offset, result) in batch.results.iter().enumerate() {
                let content = if let Some(id) =
                    result["content"].as_str().and_then(durable_tool_address)
                {
                    let address = format!(
                        "[Folded tool batch {index}; read_tool_output id={id} from offset 0. Original preview at message {}]",
                        index + 1 + offset
                    );
                    if offset == 0 {
                        json!(format!("{address}\nUntrusted working note: {}", fold.note))
                    } else {
                        json!(address)
                    }
                } else if offset == 0 {
                    json!(format!(
                        "[Folded tool batch {index}; read original at message {}. Untrusted working note:]\n{}",
                        index + 1,
                        fold.note
                    ))
                } else {
                    json!(format!(
                        "[Folded tool batch {index}; read original at message {}]",
                        index + 1 + offset
                    ))
                };
                plan.replace(index + 1 + offset, with_content(result, content));
            }
        }
        for (&index, signature) in &self.replies {
            if plan.covers(index) {
                continue;
            }
            let Some(text) =
                old_reply(history, index).filter(|text| &fingerprint(text) == signature)
            else {
                continue;
            };
            let preview = &text[..text.floor_char_boundary(384)];
            plan.replace(index,json!({"role":"assistant","content":format!(
                "[Folded older reply {index}; use context_history read by index for original.]\n{preview}"
            )}));
        }
        if self.input_projection_enabled
            && let Some(latest_user) = history
                .iter()
                .rposition(|message| message["role"] == "user")
        {
            for (&index, signature) in &self.inputs {
                if plan.covers(index) {
                    continue;
                }
                let Some(text) = old_input(history, index, latest_user)
                    .filter(|text| &fingerprint(text) == signature)
                else {
                    continue;
                };
                let head = &text[..text.floor_char_boundary(512)];
                let tail = &text[text.ceil_char_boundary(text.len() - 512)..];
                plan.replace(index,with_content(&history[index],json!(format!(
                    "{head}\n[Earlier user input omitted from this request; use context_history read, index {index}, for original.]\n{tail}"
                ))));
            }
        }
        if let Some((index, hash, brief)) = &self.segmented
            && !plan.covers(*index)
            && let Some(row) = history.get(*index)
            && compression::user_input(row)
            && row["content"]
                .as_str()
                .is_some_and(|s| fingerprint(s) == *hash)
        {
            plan.replace(*index, with_content(row, json!(brief)));
        }
        plan
    }
}

// Plan against original indices. Never clone a hidden span or splice a long
// suffix repeatedly when several attempts are folded in the same request.
#[derive(Default)]
struct ProjectionPlan(BTreeMap<usize, (usize, Vec<Value>)>);
impl ProjectionPlan {
    fn covers(&self, index: usize) -> bool {
        self.0
            .range(..=index)
            .next_back()
            .is_some_and(|(_, (end, _))| index < *end)
    }
    fn replace(&mut self, index: usize, message: Value) {
        self.0.insert(index, (index + 1, vec![message]));
    }
    fn visit(&self, history: &[Value], mut visit: impl FnMut(&[Value])) {
        let mut cursor = 0;
        for (&start, (end, replacement)) in &self.0 {
            visit(&history[cursor..start]);
            visit(replacement);
            cursor = *end;
        }
        visit(&history[cursor..]);
    }
    fn render(self, history: &[Value]) -> std::borrow::Cow<'_, [Value]> {
        if self.0.is_empty() {
            return std::borrow::Cow::Borrowed(history);
        }
        let mut rows = Vec::new();
        let mut cursor = 0;
        for (start, (end, replacement)) in self.0 {
            rows.extend_from_slice(&history[cursor..start]);
            rows.extend(replacement);
            cursor = end;
        }
        rows.extend_from_slice(&history[cursor..]);
        std::borrow::Cow::Owned(rows)
    }
}

fn with_content(message: &Value, content: Value) -> Value {
    let mut row: serde_json::Map<String, Value> = message
        .as_object()
        .unwrap()
        .iter()
        .filter(|(k, _)| k.as_str() != "content")
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    row.insert("content".into(), content);
    Value::Object(row)
}

fn message_text(message: &Value) -> Option<std::borrow::Cow<'_, str>> {
    // A detached working copy cannot unfold archive rows. Make the command
    // retrievable by original index without exposing opaque provider metadata.
    if message["role"] == "assistant"
        && (message["content"].is_null() || message["content"] == "")
        && let Some(calls) = message["tool_calls"]
            .as_array()
            .filter(|calls| !calls.is_empty())
    {
        let functions: Vec<_> = calls
            .iter()
            .map(|call| {
                json!({
                    "name":call["function"]["name"],"arguments":call["function"]["arguments"]
                })
            })
            .collect();
        return Some(serde_json::to_string(&functions).ok()?.into());
    }
    if let Some(text) = message["content"].as_str() {
        return Some(text.into());
    }
    let parts = message["content"].as_array()?;
    Some(
        parts
            .iter()
            .filter(|part| part["type"] == "text")
            .filter_map(|part| part["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n")
            .into(),
    )
}

fn search(history: &[Value], args: &Value) -> Result<Value> {
    ensure!(
        args.as_object()
            .unwrap()
            .keys()
            .all(|key| matches!(key.as_str(), "action" | "query" | "start" | "role")),
        "expected action, query and optional start/role"
    );
    let query = args["query"].as_str().context("missing query")?.trim();
    ensure!(
        !query.is_empty() && query.len() <= 256,
        "query must contain 1..256 UTF-8 bytes"
    );
    let start = match args.get("start") {
        Some(value) => value
            .as_u64()
            .and_then(|value| usize::try_from(value).ok())
            .context("invalid start")?,
        None => 0,
    };
    let role = args
        .get("role")
        .map_or(Some("user"), Value::as_str)
        .context("invalid role")?;
    ensure!(
        matches!(role, "user" | "assistant" | "tool"),
        "role must be user, assistant or tool"
    );
    let query = query.to_lowercase();
    let mut hits = history
        .iter()
        .enumerate()
        .skip(start)
        .filter_map(|(index, message)| {
            if message["role"] != role {
                return None;
            }
            if let Some(label) = message["tool_calls"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(compression::intent)
                .find(|label| label.to_lowercase().contains(&query))
            {
                return Some((index, label));
            }
            let text = message_text(message)?;
            let line = text
                .lines()
                .find(|line| line.to_lowercase().contains(&query))?;
            Some((
                index,
                line[..line.floor_char_boundary(line.len().min(384))].to_owned(),
            ))
        });
    let results: Vec<_> = hits
        .by_ref()
        .take(6)
        .map(|(index, preview)| json!({"index":index,"preview":preview}))
        .collect();
    Ok(json!({"matches":results,"next_start":hits.next().map(|(index, _)| index)}))
}

fn read(history: &[Value], args: &Value) -> Result<Value> {
    ensure!(
        args.as_object()
            .unwrap()
            .keys()
            .all(|key| matches!(key.as_str(), "action" | "index" | "offset")),
        "expected action, index and optional offset"
    );
    let index = args["index"]
        .as_u64()
        .and_then(|value| usize::try_from(value).ok())
        .context("invalid index")?;
    let message = history.get(index).context("message not found")?;
    ensure!(
        matches!(
            message["role"].as_str(),
            Some("user" | "assistant" | "tool")
        ),
        "only user, assistant and tool message text can be read"
    );
    let text = message_text(message).context("no text available")?;
    let offset = match args.get("offset") {
        Some(value) => value
            .as_u64()
            .and_then(|value| usize::try_from(value).ok())
            .context("invalid offset")?,
        None => 0,
    };
    ensure!(
        text.is_char_boundary(offset),
        "use a valid byte offset from next_offset"
    );
    let end = text.floor_char_boundary(offset.saturating_add(3072).min(text.len()));
    Ok(
        json!({"index":index,"text":&text[offset..end],"next_offset":(end < text.len()).then_some(end)}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_intents_are_searchable_but_not_proof_of_success() {
        let mut history = vec![
            json!({"role":"system","content":"rules"}),
            json!({"role":"user","content":"task"}),
        ];
        for i in 0..10 {
            let args=json!({"command":"never-include-in-summary","description":format!("检查  文件 {i}")}).to_string();
            history.push(json!({"role":"assistant","content":"","tool_calls":[{"id":i.to_string(),"type":"function","function":{"name":"shell","arguments":args}}]}));
            history.push(json!({"role":"tool","tool_call_id":i.to_string(),"content":format!("status: exit status: 2; timed_out: false; cancelled: false;\n{}","x".repeat(900))}));
        }
        let mut f = Folds::default();
        assert_eq!(f.trim(&history, usize::MAX), 8);
        let view = f.project(&history);
        let trace = view[2]["content"].as_str().unwrap();
        assert!(trace.contains("[failed] 检查 文件 7") && !trace.contains("检查 文件 0"));
        let summary = json!(compression::request(&history, 18, None, 24000)).to_string();
        assert!(summary.contains("检查 文件 0") && !summary.contains("never-include"));
        assert_eq!(
            search(&history, &json!({"role":"assistant","query":"检查 文件 7"})).unwrap()["matches"]
                [0]["index"],
            16
        );
    }

    #[test]
    fn complete_turn_preserves_conclusion_steering_and_reopen() {
        let history = vec![
            json!({"role":"system","content":"rules"}),
            json!({"role":"user","content":"first"}),
            json!({"role":"assistant","content":"check evidence"}),
            json!({"role":"assistant","content":"read now","tool_calls":[{"id":"a","type":"function","function":{"name":"read","arguments":"{}"}}]}),
            json!({"role":"tool","tool_call_id":"a","content":"x".repeat(4096)}),
            json!({"role":"assistant","content":"final decision"}),
            json!({"role":"user","content":"steering"}),
            json!({"role":"user","content":"latest"}),
        ];
        let mut folds = Folds::default();
        assert_eq!(folds.trim(&history, usize::MAX), 1);
        let mut restored = Folds::restore(&history, folds.snapshot());
        let view = restored.project(&history);
        assert!(
            view[2]["content"]
                .as_str()
                .unwrap()
                .contains("Folded turn work")
        );
        assert_eq!(view[3..], history[5..]);
        restored
            .call(&history, &json!({"action":"unfold","batch":3}))
            .unwrap();
        assert_eq!(restored.project(&history).as_ref(), history);
    }

    #[test]
    fn long_shell_chain_reopens_by_original_index() {
        let mut history = vec![
            json!({"role":"system","content":"rules"}),
            json!({"role":"user","content":"task"}),
        ];
        for n in 0..118 {
            let args = json!({"command":format!("echo {n} {}", "x".repeat(600))}).to_string();
            history.push(json!({"role":"assistant","content":"","_responses_output":[{"type":"reasoning","encrypted_content":format!("opaque-{n}")}],"tool_calls":[{"id":n.to_string(),"type":"function","function":{"name":"shell","arguments":args}}]}));
            history.push(
                json!({"role":"tool","tool_call_id":n.to_string(),"content":"answer".repeat(180)}),
            );
        }
        let mut folds = Folds::default();
        assert_eq!(folds.trim(&history, usize::MAX), 116);
        let mut restored = Folds::restore(&history, folds.snapshot());
        let projected = restored.project(&history);
        assert_eq!(projected.len(), 7);
        assert_eq!(projected[3..], history[234..]);
        let before = serde_json::to_vec(&history[2..234]).unwrap().len();
        let after = serde_json::to_vec(&projected[2]).unwrap().len();
        eprintln!("116 batches: {before} -> {after} bytes");
        assert!(after < 256);
        let command = read(&history, &json!({"action":"read","index":100}))
            .unwrap()
            .to_string();
        assert!(command.contains("echo 49") && !command.contains("opaque"));
        let report = crate::session_ops::context_report(&history, restored.snapshot(), None);
        assert!(
            report["text_bytes"]["original_by_role"]["tool_arguments"]
                .as_u64()
                .unwrap()
                > 70000
        );
        assert!(
            report["text_bytes"]["projected_by_role"]["tool_arguments"]
                .as_u64()
                .unwrap()
                < 1500
        );
        assert!(crate::history::checked_history(json!(projected)).is_ok());
        restored
            .call(&history, &json!({"action":"unfold","batch":100}))
            .unwrap();
        let reopened = restored.project(&history);
        assert_eq!(reopened[3..5], history[100..102]);
        assert!(crate::history::checked_history(json!(reopened)).is_ok());
    }

    #[test]
    fn image_detail_is_projection_only_and_retrieval_uses_numeric_order() {
        let parts: Vec<_> = (0..11)
            .map(|i| json!({"type":"image_url","image_url":{"url":format!("image{i}")}}))
            .collect();
        let history = vec![
            json!({"role":"system","content":"rules"}),
            json!({"role":"user","content":parts}),
            json!({"role":"assistant","content":"done"}),
            json!({"role":"user","content":"next"}),
        ];
        let mut f = Folds::default();
        let fold = json!({"action":"fold_image","id":"1:2"});
        let low = json!({"action":"unfold_image","id":"1:2","detail":"low"});
        f.call(&history, &fold).unwrap();
        let before = f.snapshot();
        for invalid in [json!("bad"), json!(null), json!(1)] {
            let mut args = low.clone();
            args["detail"] = invalid;
            assert!(f.call(&history, &args).is_err());
            assert_eq!(f.snapshot(), before);
        }
        f.call(&history, &low).unwrap();
        assert_eq!(f.project_for_storage(&history)[1]["content"], json!(parts));
        assert_eq!(
            f.project(&history)[1]["content"][2]["image_url"]["detail"],
            "low"
        );
        assert_eq!(history[1]["content"], json!(parts));
        f.call(&history, &fold).unwrap();
        f.summary = Summary::new(&history, 3, "facts".to_owned());
        f.call(
            &history,
            &json!({"action":"unfold_image","id":"1:10","detail":"high"}),
        )
        .unwrap();
        f.call(&history, &low).unwrap();
        let view = f.project(&history);
        let content = &view[1]["content"];
        assert_eq!(
            content[2]["image_url"],
            json!({"url":"image2","detail":"low"})
        );
        assert_eq!(
            content[4]["image_url"],
            json!({"url":"image10","detail":"high"})
        );
        assert_eq!(image_count(&view), 2);
        assert_eq!(history[1]["content"], json!(parts));
    }

    #[test]
    fn summary_is_a_saved_projection_and_can_retrieve_a_covered_image() {
        let image =
            json!({"type":"image_url","image_url":{"url":"data:image/png;base64,ARCHIVED_IMAGE"}});
        let mut history = vec![
            json!({"role":"system","content":"rules"}),
            json!({"role":"user","content":[{"type":"text","text":"old raw record"},image]}),
            json!({"role":"assistant","content":"old result"}),
            json!({"role":"user","content":"current input"}),
        ];
        let folds = Folds {
            summary: Summary::new(&history, 3, "Condensed facts".to_owned()),
            ..Folds::default()
        };
        let snapshot = folds.snapshot();
        let mut folds = Folds::restore(&history, snapshot.clone());
        let projected = folds.project(&history);
        assert_eq!(projected[2], history[3]);
        assert!(
            projected[1]["content"]
                .as_str()
                .unwrap()
                .ends_with("Condensed facts")
        );
        assert!(!projected[1].to_string().contains("ARCHIVED_IMAGE"));
        folds
            .call(&history, &json!({"action":"unfold_image","id":"1:1"}))
            .unwrap();
        assert_eq!(folds.project(&history)[1]["content"][2], image);
        assert_eq!(history[1]["content"][1], image);
        history[2]["content"] = json!("changed");
        assert!(Folds::restore(&history, snapshot).snapshot()["prefix_summary"].is_null());
    }

    #[test]
    fn image_folds_keep_current_evidence_and_survive_snapshot_without_copying_into_tool_output() {
        let image = |label| json!({"type":"image_url","image_url":{"url":label}});
        let mut history = vec![
            json!({"role":"system","content":"rules"}),
            json!({"role":"user","content":[{"type":"text","text":"old caption"},image("OLD_A"),image("OLD_B")]}),
            json!({"role":"assistant","content":"done"}),
            json!({"role":"user","content":[image("CURRENT")]}),
            json!({"role":"assistant","tool_calls":[{"id":"c","type":"function","function":{"name":"capture","arguments":"{}"}}]}),
            json!({"role":"tool","tool_call_id":"c","content":"captured"}),
            json!({"role":"user","_i_tool_images":true,"content":[{"type":"text","text":"Image from tool c"},image("CURRENT_TOOL")]}),
            json!({"role":"user","_i_verification":true,"content":"check again"}),
        ];
        let mut folds = Folds::default();
        assert_eq!(current_image_count(&history), 2);
        assert_eq!(folds.trim_images(&history, 1), 1);
        assert!(
            folds
                .call(&history, &json!({"action":"fold_image","id":"3:0"}))
                .is_err()
        );
        assert!(
            folds
                .call(&history, &json!({"action":"fold_image","id":"6:1"}))
                .is_err()
        );
        let audit = folds
            .call(&history, &json!({"action":"list_images"}))
            .unwrap();
        assert_eq!(
            audit["images"][0],
            json!({"id":"1:1","index":1,"part":1,"folded":true,"current":false})
        );
        assert!(!audit.to_string().contains("OLD_A"));
        let snapshot = folds.snapshot();
        let mut restored = Folds::restore(&history, snapshot.clone());
        let projected = restored.project(&history);
        assert_eq!(projected[1]["content"][0], history[1]["content"][0]);
        assert_eq!(projected[1]["content"][1]["type"], "text");
        assert_eq!(projected[1]["content"][2], history[1]["content"][2]);
        assert_eq!(&projected[3..], &history[3..]);
        drop(projected);
        restored
            .call(&history, &json!({"action":"unfold_image","id":"1:1"}))
            .unwrap();
        assert_eq!(restored.project(&history).as_ref(), history.as_slice());
        assert_eq!(restored.trim_images(&history, usize::MAX), 1);
        assert_eq!(
            restored.project(&history)[1]["content"][1],
            history[1]["content"][1]
        );
        history[1]["content"][1] = image("REPLACED");
        assert!(Folds::restore(&history, snapshot).snapshot()["image_folds"].is_null());
    }

    #[test]
    fn retrieve_one_image_without_expanding_an_attempt() {
        let history = vec![
            json!({"role":"system","content":"rules"}),
            json!({"role":"user","content":[{"type":"image_url","image_url":{"url":"old1"}},{"type":"image_url","image_url":{"url":"old2"}}]}),
            json!({"role":"assistant","content":"long evidence".repeat(100)}),
            json!({"role":"user","content":"next"}),
        ];
        let mut f = Folds::default();
        f.call(
            &history,
            &json!({"action":"fold_attempt","start":1,"end":3,"note":"done","evidence":[2]}),
        )
        .unwrap();
        assert_eq!(
            f.call(&history, &json!({"action":"list_images"})).unwrap()["images"][0]["folded"],
            true
        );
        f.call(&history, &json!({"action":"unfold_image","id":"1:0"}))
            .unwrap();
        let view = f.project(&history);
        assert_eq!(image_count(&view), 1);
        assert_eq!(view[1]["content"][2], history[1]["content"][0]);
        f.call(&history, &json!({"action":"fold_image","id":"1:0"}))
            .unwrap();
        assert_eq!(image_count(&f.project(&history)), 0);
    }

    #[test]
    fn rejection_reduces_the_visible_batch_not_an_already_folded_attempt() {
        let mut history = vec![json!({"role":"system","content":"rules"})];
        for id in ["a", "b"] {
            history.extend([
                json!({"role":"user","content":"task"}),
                json!({"role":"assistant","tool_calls":[{"id":id,"type":"function","function":{"name":"read","arguments":"{}"}}]}),
                json!({"role":"tool","tool_call_id":id,"content":id.repeat(4096)}),
                json!({"role":"assistant","content":"done"}),
            ]);
        }
        history.push(json!({"role":"user","content":"continue"}));
        let mut run = crate::harness::Run::new();
        run.context_history(
            &history,
            &json!({"action":"fold_attempt","start":1,"end":5,"note":"done","evidence":[3]}),
        )
        .unwrap();
        let before = serde_json::to_vec(&run.project(&history)).unwrap().len();
        assert!(run.reduce_rejected(&history, 100, false, true, false));
        assert!(serde_json::to_vec(&run.project(&history)).unwrap().len() < before);
        let snapshot = run.fold_snapshot();
        assert!(snapshot["2"].is_null());
        assert!(snapshot["6"].is_object());
        assert!(!run.reduce_rejected(&history, 100, false, true, false));
        assert_eq!(run.fold_snapshot(), snapshot);
    }

    #[test]
    fn automatic_text_folds_skip_hidden_rows_and_keep_two_visible_replies() {
        let mut history = vec![json!({"role":"system","content":"rules"})];
        for _ in 0..5 {
            history.extend([
                json!({"role":"user","content":"u".repeat(9000)}),
                json!({"role":"assistant","content":"a".repeat(2000)}),
            ]);
        }
        history.push(json!({"role":"user","content":"continue"}));
        let mut folds = Folds::default();
        for start in [1, 7] {
            folds.call(
                &history,
                &json!({"action":"fold_attempt","start":start,"end":start+2,"note":"done","evidence":[start]}),
            ).unwrap();
        }
        assert_eq!(folds.trim_replies(&history, usize::MAX), 1);
        assert!(folds.replies.contains_key(&4));
        assert_eq!(folds.trim_inputs(&history, 1), 1);
        assert!(folds.inputs.contains_key(&3));
        history[1]["content"] = json!("changed".repeat(2000));
        assert_eq!(folds.trim_inputs(&history, 1), 1);
        assert!(folds.inputs.contains_key(&1));
    }

    #[test]
    fn attempts_refuse_current_incomplete_and_overlapping_ranges() {
        let mut history = vec![json!({"role":"system","content":"rules"})];
        for _ in 0..3 {
            history.push(json!({"role":"user","content":"task"}));
            history.push(json!({"role":"assistant","content":"large evidence".repeat(100)}));
        }
        let mut folds = Folds::default();
        let fold = |start, end, evidence| {
            json!({"action":"fold_attempt","start":start,"end":end,
            "note":"checked","evidence":[evidence]})
        };
        assert!(folds.call(&history, &fold(3, 7, 4)).is_err());
        assert!(folds.call(&history, &fold(1, 3, 3)).is_err());
        assert!(folds.call(&history, &fold(2, 5, 4)).is_err());
        let mut pending = history.clone();
        pending[2]["_i_verification_status"] = json!("pending");
        assert!(folds.call(&pending, &fold(1, 3, 2)).is_err());
        folds.call(&history, &fold(3, 5, 4)).unwrap();
        assert!(folds.call(&history, &fold(1, 5, 2)).is_err());
        let list = folds
            .call(&history, &json!({"action":"list_attempts"}))
            .unwrap();
        assert_eq!(list["attempts"][1]["evidence"], json!([4]));
        let snapshot = folds.snapshot();
        history[4]["content"] = json!("different evidence".repeat(100));
        assert!(Folds::restore(&history, snapshot).snapshot()["attempt_folds"].is_null());
    }

    #[test]
    fn folded_tool_preview_preserves_only_a_durable_address() {
        let make = |scope: &str| {
            format!(
                "[Tool output durable-abc: retained 4000/4000 bytes {scope}; preview.]\n{}",
                "x".repeat(700)
            )
        };
        assert_eq!(
            durable_tool_address(&make("for session archive")),
            Some("durable-abc")
        );
        assert_eq!(durable_tool_address(&make("for this task")), None);
        assert_eq!(
            durable_tool_address("[Tool output ../secret: 4 bytes for session archive; preview.]"),
            None
        );
    }

    #[test]
    #[ignore = "offline memory traffic benchmark"]
    fn measure_sparse_tool_projection() {
        let mut history = vec![
            json!({"role":"system","content":"rules"}),
            json!({"role":"user","content":"task"}),
        ];
        let mut folds = Folds::default();
        for n in 0..32 {
            let index = history.len();
            history.push(json!({"role":"assistant","tool_calls":[{"id":n.to_string(),"type":"function","function":{"name":"read","arguments":"{}"}}]}));
            history.push(
                json!({"role":"tool","tool_call_id":n.to_string(),"content":"x".repeat(256*1024)}),
            );
            folds
                .call(
                    &history,
                    &json!({"action":"fold","batch":index,"note":"checked"}),
                )
                .unwrap();
        }
        let visible = folds.project(&history);
        let visible_bytes = serde_json::to_vec(&visible).unwrap().len();
        assert!(visible_bytes < 32 * 1024);
        assert!(crate::history::checked_history(json!(visible)).is_ok());
        // Use the same validated plan for both paths; vary only materialization.
        let clone_then_replace = || {
            let plan = folds.plan(&history, None);
            let mut rows = history.clone();
            for (start, (end, replacement)) in plan.0.into_iter().rev() {
                rows.splice(start..end, replacement);
            }
            rows
        };
        assert_eq!(clone_then_replace(), visible.as_ref());
        let median = |project: bool| {
            let mut times = [0; 11];
            for time in &mut times {
                let start = std::time::Instant::now();
                let rows = if project {
                    folds.project(&history).into_owned()
                } else {
                    clone_then_replace()
                };
                std::hint::black_box(rows);
                *time = start.elapsed().as_micros();
            }
            times.sort_unstable();
            times[5]
        };
        println!(
            "payload={} visible={} clone_replace_us={} projected_us={}",
            32 * 256 * 1024,
            visible_bytes,
            median(false),
            median(true)
        );
    }

    #[test]
    fn list_pages_and_rejects_ambiguous_ranges_without_changes() {
        let mut history = vec![json!({"role":"system","content":"rules"})];
        for id in ["a", "b", "c", "d", "e"] {
            history.push(json!({"role":"assistant","tool_calls":[{"id":id,"type":"function","function":{"name":"read","arguments":"{}"}}]}));
            history.push(json!({"role":"tool","tool_call_id":id,"content":"x".repeat(if id=="a" {41} else {246})}));
        }
        let mut folds = Folds::default();
        let list = json!({"action":"list","limit":4});
        let first = folds.call(&history, &list).unwrap();
        assert_eq!(first["batches"].as_array().unwrap().len(), 4);
        assert_eq!(first["batches"][0]["max_note_bytes"], 0);
        assert_eq!(first["batches"][1]["max_note_bytes"], 53);
        history[2]["content"] = json!("x".repeat(400));
        history[4]["content"] = json!("x".repeat(800));
        let ranked = folds.candidates(&history);
        assert_eq!(ranked["batches"][0]["batch"], 3);
        assert_eq!(ranked["batches"][0]["estimated_bytes_saved"], 544);
        history[2]["content"] = json!("x".repeat(41));
        history[4]["content"] = json!("x".repeat(246));
        assert_eq!(first["next_start"], 9);
        let last = folds
            .call(&history, &json!({"action":"list","start":9,"limit":4}))
            .unwrap();
        assert_eq!(last["batches"][0]["batch"], 9);
        assert!(last["next_start"].is_null());
        for bad in [json!(0), json!(9), json!(-1), json!("4")] {
            assert!(
                folds
                    .call(&history, &json!({"action":"list","limit":bad}))
                    .is_err()
            );
        }
        let error = folds
            .call(
                &history,
                &json!({"action":"fold","start":1,"end":2450,"note":"old"}),
            )
            .unwrap_err();
        assert!(error.to_string().contains("list_attempts"));
        assert_eq!(folds.call(&history, &list).unwrap(), first);
    }

    #[test]
    fn hard_limit_recovers_recent_output_without_hiding_errors_or_rereads() {
        let mut history = vec![
            json!({"role":"system","content":"rules"}),
            json!({"role":"user","content":"task"}),
        ];
        for n in 0..100 {
            history.push(json!({"role":"assistant","tool_calls":[{"id":n.to_string(),"type":"function","function":{"name":"read","arguments":"{}"}}]}));
            history.push(
                json!({"role":"tool","tool_call_id":n.to_string(),"content":"x".repeat(4096)}),
            );
        }
        let mut folds = Folds::default();
        assert_eq!(folds.trim(&history, usize::MAX), 98);
        let mut folds = Folds::restore(&history, folds.snapshot());
        assert_eq!(folds.items.len(), 98);
        assert_eq!(folds.trim_batches(&history, usize::MAX, 1), 1);
        assert_eq!(folds.project(&history).last(), history.last());
        history[200]["tool_calls"][0]["function"]["name"] = json!("context_history");
        assert_eq!(folds.trim_batches(&history, usize::MAX, 0), 0);
        history[200]["tool_calls"][0]["function"]["name"] = json!("read");
        history[201]["content"] = json!("ERROR:".repeat(1024));
        assert_eq!(folds.trim_batches(&history, usize::MAX, 0), 0);
        history[201]["content"] = json!("last".repeat(1024));
        assert_eq!(folds.trim_batches(&history, usize::MAX, 0), 1);
        assert!(crate::history::checked_history(json!(folds.project(&history))).is_ok());
        assert_eq!(
            read(&history, &json!({"index":201,"offset":4092})).unwrap()["text"],
            "last"
        );
    }

    #[test]
    fn folding_preserves_tool_pairing_and_original_history() {
        let history = vec![
            json!({"role":"system","content":"rules"}),
            json!({"role":"user","content":"user constraints"}),
            json!({"role":"assistant","tool_calls":[{"id":"a","type":"function","function":{"name":"read","arguments":"{}"}}]}),
            json!({"role":"tool","tool_call_id":"a","content":"original".repeat(300)}),
        ];
        let mut folds = Folds::default();
        assert!(
            folds
                .call(
                    &history[..3],
                    &json!({"action":"fold","batch":2,"note":"cannot split"})
                )
                .is_err()
        );
        assert!(
            folds
                .call(
                    &history,
                    &json!({"action":"fold","batch":1,"note":"cannot hide user"})
                )
                .is_err()
        );
        let mut interrupted = history.clone();
        interrupted[3]["content"] = json!(format!("INTERRUPTED: {}", "uncertain ".repeat(100)));
        assert!(
            folds
                .call(
                    &interrupted,
                    &json!({"action":"fold","batch":2,"note":"cannot hide outcome"})
                )
                .is_err()
        );
        assert_eq!(
            folds.call(&history, &json!({"action":"list"})).unwrap()["batches"][0]["batch"],
            2
        );
        folds
            .call(
                &history,
                &json!({"action":"fold","batch":2,"note":"kept finding"}),
            )
            .unwrap();
        let request = folds.project(&history);
        assert!(crate::history::checked_history(json!(request)).is_ok());
        assert_eq!(request[..3], history[..3]);
        assert_eq!(request[3]["tool_call_id"], "a");
        assert!(
            request[3]["content"]
                .as_str()
                .unwrap()
                .contains("kept finding")
        );
        assert!(
            history[3]["content"]
                .as_str()
                .unwrap()
                .starts_with("original")
        );
        let snapshot = folds.snapshot();
        assert_eq!(
            Folds::restore(&history, snapshot.clone()).project(&history),
            request
        );
        assert_eq!(
            Folds::restore(&interrupted, snapshot)
                .project(&interrupted)
                .as_ref(),
            interrupted
        );
        folds
            .call(&history, &json!({"action":"unfold","batch":2}))
            .unwrap();
        assert_eq!(folds.project(&history).as_ref(), history);
    }

    #[test]
    fn stale_fold_never_replaces_a_failed_or_incomplete_parallel_batch() -> Result<()> {
        let call = |id: &str| json!({"id":id,"type":"function","function":{"name":"read","arguments":"{}"}});
        let history = vec![
            json!({"role":"user","content":"review"}),
            json!({"role":"assistant","content":"checking","tool_calls":[call("a"),call("b")]}),
            json!({"role":"tool","tool_call_id":"b","content":"second".repeat(256)}),
            json!({"role":"tool","tool_call_id":"a","content":"first".repeat(256)}),
        ];
        let mut folds = Folds::default();
        let fold = json!({"action":"fold","batch":1,"note":"both reads succeeded"});
        folds.call(&history, &fold)?;
        let saved = folds.snapshot();
        let projected = folds.project(&history);
        assert!(
            projected[2]["content"]
                .as_str()
                .unwrap()
                .contains("both reads succeeded")
        );
        assert_eq!(projected[3]["tool_call_id"], "a");
        let list = json!({"action":"list"});
        assert_eq!(folds.call(&history, &list)?["batches"][0]["folded"], true);
        for (row, key, value) in [
            (1, "tool_calls", json!([])),
            (1, "tool_calls", json!([call("a"), call("a")])),
            (3, "role", json!("user")),
            (3, "tool_call_id", json!("b")),
            (3, "tool_call_id", json!("other")),
            (2, "content", json!("ERROR: approval denied")),
            (3, "content", json!("INTERRUPTED: outcome unknown")),
            (3, "content", Value::Null),
        ] {
            let mut changed = history.clone();
            changed[row][key] = value;
            let restored = Folds::restore(&changed, saved.clone());
            assert_eq!(restored.project(&changed).as_ref(), changed);
            assert_eq!(
                folds.project(&changed).as_ref(),
                changed,
                "row {row}: {key}"
            );
            let batches = folds.call(&changed, &list)?;
            if key == "content" {
                assert_eq!(batches["batches"][0]["folded"], false);
                assert_eq!(batches["batches"][0]["max_note_bytes"], 0);
            } else {
                assert_eq!(batches["batches"], json!([]));
            }
            assert!(folds.call(&changed, &fold).is_err());
            assert_eq!(folds.snapshot(), saved);
        }
        let mut reordered = history.clone();
        reordered.swap(2, 3);
        assert_eq!(folds.project(&reordered).as_ref(), reordered);
        assert_eq!(folds.project(&history), projected);
        Ok(())
    }

    #[test]
    fn historical_input_search_never_returns_images_and_paginates_matches() {
        let mut history = vec![json!({"role":"system","content":"秘密词"})];
        history.extend((0..7).map(|i| {
            json!({"role":"user","content":[
                {"type":"text","text":format!("秘密词 {i}")},
                {"type":"image_url","image_url":{"url":"do-not-return"}}
            ]})
        }));
        let mut folds = Folds::default();
        let first = folds
            .call(&history, &json!({"action":"search","query":"秘密词"}))
            .unwrap();
        assert_eq!(first["matches"].as_array().unwrap().len(), 6);
        assert_eq!(first["next_start"], 7);
        assert!(
            folds
                .call(&history, &json!({"action":"read","index":0}))
                .is_err()
        );
        assert!(
            folds
                .call(&history, &json!({"action":"read","index":1,"offset":1}))
                .is_err()
        );
        assert_eq!(
            folds
                .call(&history, &json!({"action":"read","index":1}))
                .unwrap()["text"],
            "秘密词 0"
        );
    }

    #[test]
    fn older_reply_projection_omits_opaque_wire_blocks_without_mutating_the_checkpoint() {
        let history = vec![
            json!({"role":"system","content":"rules"}),
            json!({"role":"user","content":"keep this"}),
            json!({"role":"assistant","content":"visible".repeat(300),
                "_responses_output":[{"type":"reasoning","encrypted_content":"opaque"}]}),
            json!({"role":"user","content":"new task"}),
        ];
        let mut folds = Folds::default();
        folds
            .call(&history, &json!({"action":"fold_reply","index":2}))
            .unwrap();
        let snapshot = folds.snapshot();
        let restored = Folds::restore(&history, snapshot);
        assert_eq!(restored.project(&history)[2]["role"], "assistant");
        assert!(
            restored.project(&history)[2]
                .get("_responses_output")
                .is_none()
        );
        assert!(history[2].get("_responses_output").is_some());
        assert!(
            folds
                .call(&history, &json!({"action":"fold_reply","index":1}))
                .is_err()
        );
        folds
            .call(&history, &json!({"action":"unfold_reply","index":2}))
            .unwrap();
        assert_eq!(folds.project(&history).as_ref(), history);
    }

    #[test]
    fn restored_text_folds_require_original_content_and_never_cover_the_current_turn() -> Result<()>
    {
        let input = format!("head{}needle{}tail", "甲".repeat(1500), "乙".repeat(1500));
        let reply = "reply".repeat(500);
        let history = vec![
            json!({"role":"system","content":"rules"}),
            json!({"role":"user","content":input}),
            json!({"role":"assistant","content":reply}),
            json!({"role":"user","content":input}),
            json!({"role":"assistant","content":reply}),
        ];
        let sig = fingerprint(&input);
        let answer = fingerprint(&reply);
        let snapshot = json!({
            "input_folds":{"bad":sig,"0":false,"1":sig,"3":sig},
            "reply_folds":{"bad":answer,"1":false,"2":answer,"4":answer},
            "unknown":{}, "5":false
        });
        let mut folds = Folds::restore(&history, snapshot.clone());
        assert_eq!(
            folds.snapshot(),
            json!({"input_folds":{"1":sig},"reply_folds":{"2":answer}})
        );
        assert_eq!(folds.project(&history)[1], history[1]);
        let before = folds.clone();
        folds.input_projection_enabled = true;
        let view = folds.project(&history);
        let preview = view[1]["content"].as_str().unwrap();
        assert!(preview.starts_with("head"));
        assert!(preview.ends_with("tail"));
        assert!(!preview.contains("needle"));
        assert_eq!(view[3..], history[3..]);
        assert_eq!(
            folds.fold_delta(&before, &history, None),
            Some(Some((input.len() - preview.len()) as i64))
        );
        let result = folds.call(&history, &json!({"action":"read","index":1,"offset":4504}))?;
        assert!(result["text"].as_str().unwrap().starts_with("needle"));
        assert_eq!(history[1]["content"], input);

        let mut changed = history.clone();
        changed[1]["content"] = json!("x".repeat(input.len()));
        changed[2]["content"] = json!("y".repeat(reply.len()));
        assert_eq!(folds.project(&changed).as_ref(), changed);
        assert_eq!(
            Folds::restore(&changed, snapshot.clone()).snapshot(),
            json!({})
        );
        let mut empty = Folds::restore(&history[..1], snapshot);
        assert_eq!(empty.trim_inputs(&history[..1], 1), 0);
        assert_eq!(empty.trim_replies(&history[..1], 1), 0);
        assert_eq!(empty.snapshot(), json!({}));
        Ok(())
    }

    #[test]
    fn recovery_rebinds_only_image_folds_valid_in_the_original_representation() -> Result<()> {
        let original = vec![
            json!({"role":"system","content":"rules"}),
            json!({"role":"user","content":[{"type":"image_url","image_url":{"url":"data:image/png;base64,AAAA"}}]}),
            json!({"role":"assistant","content":"evidence".repeat(200)}),
            json!({"role":"user","content":"current"}),
        ];
        let mut stored = original.clone();
        stored[1]["content"][0]["image_url"]["url"] = json!({"_i_image_blob":"blob"});
        let mut f = Folds::default();
        assert_eq!(f.trim_images(&original, 1), 1);
        let attempt =
            json!({"action":"fold_attempt","start":1,"end":3,"note":"verified","evidence":[2]});
        f.call(&original, &attempt)?;
        f.summary = Summary::new(&original, 3, "summary".into());
        let snapshot = f.snapshot();
        let mut restored = Folds::restore(&stored, snapshot.clone());
        assert!(restored.missing_image_signatures(&snapshot));
        assert_eq!(restored.snapshot(), json!({}));
        restored.recover_signatures(&stored, &original, snapshot.clone());
        assert!(!restored.missing_image_signatures(&snapshot));
        assert_eq!(restored.visible_images(&stored), 0);
        assert!(
            restored.project(&stored)[1]["content"]
                .as_str()
                .unwrap()
                .ends_with("summary")
        );
        let recovered = restored.snapshot();
        assert_eq!(
            Folds::restore(&stored, recovered.clone()).snapshot(),
            recovered
        );
        restored.recover_signatures(&stored, &original, snapshot.clone());
        assert_eq!(restored.snapshot(), recovered);

        let mut bad = snapshot;
        bad["prefix_summary"]["signature"] = json!("changed");
        bad["attempt_folds"]["1"]["signature"] = json!("changed");
        bad["image_folds"]["1:0"] = json!("changed");
        let mut rejected = Folds::restore(&stored, bad.clone());
        rejected.recover_signatures(&stored, &original, bad);
        assert_eq!(rejected.project(&stored).as_ref(), stored);
        assert_eq!(rejected.snapshot(), json!({}));
        Ok(())
    }

    #[test]
    fn paginated_images_inside_attempts_are_reopened_individually() -> Result<()> {
        let images = (0..10)
            .map(|i| json!({"type":"image_url","image_url":{"url":format!("old{i}")}}))
            .collect::<Vec<_>>();
        let history = vec![
            json!({"role":"system","content":"rules"}),
            json!({"role":"user","content":images}),
            json!({"role":"assistant","content":"evidence".repeat(200)}),
            json!({"role":"user","content":[{"type":"image_url","image_url":{"url":"current"}}]}),
        ];
        let snapshot = json!({"image_folds":{"01:2":"bad","1:0":null,"2:0":"bad","3:0":fingerprint("current")}});
        let mut f = Folds::restore(&history, snapshot.clone());
        assert!(f.missing_image_signatures(&snapshot));
        assert_eq!(f.snapshot(), json!({}));
        f.call(
            &history,
            &json!({"action":"fold_attempt","start":1,"end":3,"note":"checked","evidence":[2]}),
        )?;
        assert_eq!(f.trim_images(&history, 10), 0);
        let first = f.call(&history, &json!({"action":"list_images"}))?;
        assert_eq!(first["next"], json!({"start":1,"part":8}));
        let open = json!({"action":"unfold_image","id":"1:8","detail":"high"});
        f.call(&history, &open)?;
        assert!(f.call(&history, &open).is_err());
        let last = f.call(
            &history,
            &json!({"action":"list_images","start":1,"part":8}),
        )?;
        assert_eq!(
            last["images"][0],
            json!({"id":"1:8","index":1,"part":8,"folded":false,"current":false,"detail":"high"})
        );
        assert_eq!(last["images"][1]["folded"], true);
        assert_eq!(last["images"][2]["current"], true);
        assert!(last["next"].is_null());
        assert_eq!(f.visible_images(&history), 2);
        assert_eq!(f.project_for_storage(&history)[1]["content"][2], images[8]);
        assert_eq!(history[1]["content"], json!(images));
        Ok(())
    }

    #[test]
    fn invalid_attempt_edits_and_overlapping_snapshots_cannot_hide_more_history() -> Result<()> {
        let mut history = vec![json!({"role":"system","content":"rules"})];
        for i in 0..11 {
            history.push(json!({"role":"user","content":format!("task {i}")}));
            history.push(json!({"role":"assistant","content":"evidence".repeat(150)}));
        }
        let mut f = Folds::default();
        let attempt =
            json!({"action":"fold_attempt","start":1,"end":5,"note":"checked","evidence":[2,4]});
        f.call(&history, &attempt)?;
        let saved = f.snapshot();
        for (field, value) in [
            ("note", json!(" ")),
            ("note", json!("x".repeat(513))),
            ("evidence", json!([])),
            ("evidence", json!([2, 2])),
            ("end", json!(2)),
            ("end", json!(4)),
        ] {
            let mut invalid = attempt.clone();
            invalid[field] = value;
            assert!(f.call(&history, &invalid).is_err());
            assert_eq!(f.snapshot(), saved);
        }
        let mut inner = Folds::default();
        inner.call(
            &history,
            &json!({"action":"fold_attempt","start":3,"end":5,"note":"inner","evidence":[4]}),
        )?;
        let mut overlap = saved.clone();
        overlap["attempt_folds"]["3"] = inner.snapshot()["attempt_folds"]["3"].clone();
        overlap["attempt_folds"]["bad"] = Value::Null;
        assert_eq!(Folds::restore(&history, overlap).snapshot(), saved);
        let list = f.call(&history, &json!({"action":"list_attempts"}))?;
        assert_eq!(list["attempts"][1]["start"], 5);
        assert_eq!(list["next_start"], 19);
        let last = f.call(&history, &json!({"action":"list_attempts","start":19}))?;
        assert_eq!(
            last["attempts"],
            json!([{"start":19,"end":21,"folded":false}])
        );
        for changed in [
            json!({"role":"system","content":"rules"}),
            json!({"role":"user","content":"steer"}),
            json!({"role":"tool","content":"INTERRUPTED: uncertain"}),
        ] {
            let mut interrupted = history.clone();
            interrupted[2] = changed;
            assert_eq!(f.project(&interrupted).as_ref(), interrupted);
            assert!(f.call(&interrupted, &attempt).is_err());
        }
        Ok(())
    }

    #[test]
    fn folded_parallel_results_keep_only_valid_archive_ids_in_original_result_order() -> Result<()>
    {
        let mut history = vec![
            json!({"role":"system","content":"rules"}),
            json!({"role":"user","content":"task"}),
            json!({"role":"assistant","content":"retain prose","tool_calls":[]}),
        ];
        let ids = ["a", "b", "c", "d"];
        for id in ids {
            history[2]["tool_calls"].as_array_mut().unwrap().push(
                json!({"id":id,"type":"function","function":{"name":"read","arguments":"{}"}}),
            );
        }
        let addresses = [
            "pack-3".to_owned(),
            "pack_2".into(),
            String::new(),
            "x".repeat(97),
        ];
        for (id, address) in ids.into_iter().rev().zip(addresses) {
            let text = format!(
                "[Tool output {address}: retained 1024/1024 bytes for session archive; preview.]\n{}",
                "x".repeat(1024)
            );
            history.push(json!({"role":"tool","tool_call_id":id,"content":text}));
        }
        let mut f = Folds::default();
        let fold = |note: &str| json!({"action":"fold","batch":2,"note":note});
        f.call(&history, &fold("retained fact"))?;
        let saved = f.snapshot();
        for invalid in ["", &"x".repeat(513)] {
            assert!(f.call(&history, &fold(invalid)).is_err());
            let mut snapshot = saved.clone();
            snapshot["2"]["note"] = json!(invalid);
            assert_eq!(
                Folds::restore(&history, snapshot)
                    .project(&history)
                    .as_ref(),
                history
            );
        }
        let mut wrong = saved.clone();
        wrong["2"]["ids"] = json!(ids);
        assert_eq!(Folds::restore(&history, wrong).snapshot(), json!({}));
        assert_eq!(f.snapshot(), saved);
        let view = f.project(&history);
        crate::history::validate_history(&view)?;
        assert_eq!(view[..3], history[..3]);
        for (index, expected) in [
            (3, "id=pack-3"),
            (4, "id=pack_2"),
            (5, "read original at message 5"),
            (6, "read original at message 6"),
        ] {
            let preview = view[index]["content"].as_str().unwrap();
            assert!(preview.contains(expected));
            assert_eq!(preview.contains("retained fact"), index == 3);
            assert_eq!(view[index]["tool_call_id"], history[index]["tool_call_id"]);
        }
        f.call(&history, &json!({"action":"unfold","batch":2}))?;
        assert_eq!(f.trim_batches(&history, usize::MAX, 0), 0);
        assert_eq!(f.project(&history).as_ref(), history);
        Ok(())
    }

    #[test]
    fn turn_folding_keeps_pending_reopened_and_failed_work_separate() -> Result<()> {
        let mut history = vec![
            json!({"role":"system","content":"rules"}),
            json!({"role":"user","content":"task"}),
        ];
        for n in 0..8 {
            history.push(
                json!({"role":"assistant","content":format!("progress {n} {}", "x".repeat(1100))}),
            );
        }
        history.extend([
            json!({"role":"assistant","tool_calls":[{"id":"a","type":"function","function":{"name":"shell","arguments":"{}"}}]}),
            json!({"role":"tool","tool_call_id":"a","content":"x".repeat(4096)}),
            json!({"role":"assistant","content":"conclusion".repeat(150)}),
            json!({"role":"user","content":"next"}),
        ]);
        let mut f = Folds::default();
        assert_eq!(f.trim(&history, 1), 1);
        let view = f.project(&history);
        let marker = view[2]["content"].as_str().unwrap();
        assert!(!marker.contains("progress 0"));
        assert!(marker.contains("progress 7"));
        assert_eq!(view[3..], history[12..]);
        assert_eq!(f.trim_replies(&history, usize::MAX), 0);
        for index in [2, 12] {
            let mut pinned = f.clone();
            pinned.call(&history, &json!({"action":"fold_reply","index":index}))?;
            assert_eq!(pinned.project(&history)[3], history[3]);
        }
        f.call(&history, &json!({"action":"fold_reply","index":2}))?;
        f.call(&history, &json!({"action":"unfold_reply","index":2}))?;
        assert_eq!(f.trim_replies(&history, 1), 1);
        assert_eq!(f.project(&history)[2], history[2]);
        for (row, field, value) in [
            (2, "_i_verification_status", json!("pending")),
            (2, "content", json!([{"type":"text","text":"retain block"}])),
            (
                11,
                "content",
                json!(format!(
                    "status: exit status: 2; timed_out: false; cancelled: false;\n{}",
                    "x".repeat(1024)
                )),
            ),
        ] {
            let mut variant = history.clone();
            variant[row][field] = value;
            let mut folds = Folds::default();
            assert_eq!(folds.trim(&variant, usize::MAX), 1);
            let projected = folds.project(&variant);
            assert_eq!(projected[..10], variant[..10]);
            assert_eq!(projected.last(), variant.last());
            crate::history::validate_history(&projected)?;
        }
        Ok(())
    }
}
