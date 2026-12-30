//! Only explicit provider validation errors may authorize a changed request.
//! Never classify transport failures or parse rendered worker diagnostics.
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
mod detail;
pub use detail::Detail;

/// One transition after a definitive rejection. Hosts own persistence and
/// request budgets, and must never feed a retry back into this transition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Recovery {
    Stop,
    Compact,
    CompactPending,
    Repair(Detail),
}

impl Recovery {
    pub fn plan(detail: Option<Detail>, overflow: bool, pending: bool, eligible: bool) -> Self {
        if !eligible {
            return Self::Stop;
        }
        if overflow || detail == Some(Detail::limit()) {
            return if pending {
                Self::CompactPending
            } else {
                Self::Compact
            };
        }
        detail.map_or(Self::Stop, Self::Repair)
    }

    pub fn repair(self) -> Option<Detail> {
        match self {
            Self::CompactPending => Some(Detail::limit()),
            Self::Repair(detail) => Some(detail),
            _ => None,
        }
    }
}

#[test]
fn rejected_context_transitions_require_definitive_evidence() {
    let detail = Detail::classify(400, &json!({"error":{"code":"invalid_image"}})).unwrap();
    assert_eq!(Recovery::plan(None, false, true, true), Recovery::Stop);
    assert_eq!(
        Recovery::plan(Some(detail), true, true, false),
        Recovery::Stop
    );
    assert_eq!(
        Recovery::plan(Some(detail), false, false, true).repair(),
        Some(detail)
    );
    assert_eq!(Recovery::plan(None, true, false, true), Recovery::Compact);
    assert_eq!(Recovery::plan(None, true, false, true).repair(), None);
    assert_eq!(
        Recovery::plan(None, true, true, true).repair(),
        Some(Detail::limit())
    );
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Rejection {
    Transcript,
    Image,
    Reasoning,
}

impl std::fmt::Display for Rejection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Transcript => "provider rejected message history",
            Self::Image => "provider rejected image input",
            Self::Reasoning => "provider rejected earlier reasoning data",
        })
    }
}
impl std::error::Error for Rejection {}

fn indexed_input(s: &str) -> bool {
    ["messages", "input"].iter().any(|key| {
        s.match_indices(key).any(|(i, _)| {
            let suffix = &s[i + key.len()..];
            let Some(rest) = suffix
                .strip_prefix('[')
                .or_else(|| suffix.strip_prefix('.'))
            else {
                return false;
            };
            rest.starts_with(|c: char| c.is_ascii_digit())
        })
    })
}

impl Rejection {
    pub fn classify(status: u16, body: &Value) -> Option<Self> {
        if !matches!(status, 200 | 400 | 422) {
            return None;
        }
        let error = body.get("error").unwrap_or(body);
        let field = |k: &str| error[k].as_str().unwrap_or_default();
        let code = field("code");
        let param = field("param");
        let msg = error
            .as_str()
            .or_else(|| error["message"].as_str())
            .or_else(|| body["detail"].as_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        let has = |terms: &[&str]| terms.iter().any(|t| msg.contains(t));
        if matches!(
            code,
            "context_length_exceeded"
                | "invalid_api_key"
                | "model_not_found"
                | "rate_limit_exceeded"
                | "insufficient_quota"
        ) || matches!(
            param,
            "model" | "reasoning" | "tools" | "thinking" | "temperature" | "max_tokens"
        ) || param.starts_with("tools[")
            || param.starts_with("tools.")
            || param.starts_with("reasoning.")
            || param.contains("effort")
            || has(&[
                "effort",
                "reasoning mode",
                "thinking budget",
                "thinking level",
                "tool definition",
                "invalid schema for function",
            ])
        {
            return None;
        }
        if code == "invalid_image"
            || code.starts_with("invalid_image_")
            || has(&[
                "invalid image",
                "invalid_image",
                "input_image image_url normalization error",
            ])
            || (msg.contains("image data") && has(&["decode", "invalid", "valid image"]))
            || (status != 200
                && (param.contains("image_url")
                    || has(&["image_url", "input_image", "does not support images"])))
        {
            return Some(Self::Image);
        }
        if status == 200 {
            return (matches!(code, "validation_error" | "invalid_request_error")
                && has(&[
                    "no tool call found for function call output",
                    "no tool output found for function call",
                    "tool_use` ids were found without `tool_result",
                    "must be followed by tool messages responding to each",
                    "number of function response parts",
                    "not the same number of function calls and responses",
                ]))
            .then_some(Self::Transcript);
        }
        if status == 422 {
            return ((indexed_input(&msg) || indexed_input(param))
                && has(&[
                    "missing field",
                    "invalid type",
                    "unknown variant",
                    "unknown field",
                ]))
            .then_some(Self::Transcript);
        }
        if has(&["encrypted", "reasoning", "thinking", "signature", "thought"])
            || code == "invalid_encrypted_content"
        {
            return Some(Self::Reasoning);
        }
        Some(Self::Transcript)
    }

    pub fn note(self) -> &'static str {
        match self {
            Self::Transcript => {
                "[harness] A validation or context limit check rejected your transcript edit. Restored the previously accepted history and kept new results. Continue without repeating tools. Preserve matched tool calls and outputs when editing."
            }
            Self::Image => {
                "[harness] The provider rejected an image. Images were omitted from the working history; originals remain in the archive. Do not infer their contents."
            }
            Self::Reasoning => {
                "[harness] The provider rejected earlier reasoning state. Removed that state, preserving text and tool results."
            }
        }
    }

    /// Only call on a disposable working view, never on a journal or execution queue.
    pub fn repair(self, rows: &mut [Value]) -> bool {
        let mut changed = false;
        for row in rows {
            match self {
                Self::Transcript => return false,
                Self::Image => {
                    if let Some(parts) = row.get_mut("content").and_then(Value::as_array_mut) {
                        for part in parts {
                            if matches!(
                                part["type"].as_str(),
                                Some("image_url" | "input_image" | "image")
                            ) {
                                *part = json!({"type":"text","text":"[Image omitted after provider rejection]"});
                                changed = true;
                            }
                        }
                    }
                }
                Self::Reasoning if row["role"] == "assistant" => {
                    let Some(fields) = row.as_object_mut() else {
                        continue;
                    };
                    for key in [
                        "reasoning_content",
                        "reasoning",
                        "reasoning_details",
                        "thinking",
                        "signature",
                        "thought_signature",
                    ] {
                        changed |= fields.remove(key).is_some();
                    }
                    for key in ["_responses_output", "_anthropic_content"] {
                        if let Some(items) = fields.get_mut(key).and_then(Value::as_array_mut) {
                            let old = items.len();
                            items.retain(|v| {
                                !matches!(
                                    v["type"].as_str(),
                                    Some("reasoning" | "thinking" | "redacted_thinking")
                                )
                            });
                            if old != items.len() {
                                changed = true;
                                if items.is_empty() {
                                    fields.remove(key);
                                }
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        changed
    }
}

/// Ephemeral projection for platforms without a writable session directory.
/// Only matching rejected rows are affected, never new user attachments.
#[derive(Default)]
pub struct Repairs {
    entries: Vec<(Detail, std::collections::HashSet<u64>)>,
    hash: std::collections::hash_map::RandomState,
}
use std::hash::BuildHasher;

impl Repairs {
    pub fn record(&mut self, detail: Detail, rows: &[Value]) -> bool {
        let reason = detail.kind;
        if reason == Rejection::Transcript || self.entries.iter().any(|(r, _)| r.kind == reason) {
            return false;
        }
        let keys = rows
            .iter()
            .filter(|row| reason.repair(std::slice::from_mut(&mut (*row).clone())))
            .map(|row| self.hash.hash_one(row))
            .collect::<std::collections::HashSet<_>>();
        if keys.is_empty() {
            return false;
        }
        self.entries.push((detail, keys));
        true
    }

    pub fn apply(&self, view: &mut std::borrow::Cow<'_, [Value]>) {
        for (reason, keys) in &self.entries {
            let rows = view.to_mut();
            let mut changed = false;
            for row in rows.iter_mut() {
                if keys.contains(&self.hash.hash_one(&*row)) {
                    changed |= reason.kind.repair(std::slice::from_mut(row));
                }
            }
            if changed {
                rows.push(json!({"role":"user","content":reason.note(reason.kind)}));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_deterministic_history_errors() {
        let classify = |status, code: &str, message: &str| {
            Rejection::classify(status, &json!({"error":{"code":code,"message":message}}))
        };
        for (status, message) in [
            (400, "reasoning_effort invalid"),
            (422, "tools[0] invalid type"),
            (422, "input missing field"),
            (500, "invalid image"),
            (200, "stream interrupted"),
        ] {
            assert_eq!(classify(status, "validation_error", message), None);
        }
        assert_eq!(
            classify(422, "", "messages[0].content: invalid type"),
            Some(Rejection::Transcript)
        );
        assert_eq!(
            classify(
                200,
                "validation_error",
                "No tool output found for function call"
            ),
            Some(Rejection::Transcript)
        );
        assert_eq!(
            classify(
                200,
                "server_error",
                "No tool output found for function call"
            ),
            None
        );
        assert_eq!(
            classify(400, "invalid_encrypted_content", ""),
            Some(Rejection::Reasoning)
        );
        assert_eq!(
            classify(200, "invalid_image_data", ""),
            Some(Rejection::Image)
        );
    }
    #[test]
    fn configuration_errors_never_authorize_repairs_even_if_the_detail_mentions_history() {
        for param in [
            "tools[0].name",
            "tools.function",
            "reasoning.mode",
            "effort",
        ] {
            let body = json!({"error":{"param":param,"message":"invalid image in input[0]"}});
            let detail = Detail::classify(400, &body);
            assert_eq!(detail, None, "{param}");
            assert_eq!(Recovery::plan(detail, false, false, true), Recovery::Stop);
        }
    }

    #[test]
    fn preserves_visible_items_and_never_retries_unchanged_input() {
        let mut rows = vec![
            json!({"role":"assistant","content":"answer","_responses_output":[{"type":"reasoning"},{"type":"function_call","call_id":"x"}]}),
            json!({"role":"user","content":[{"type":"image_url"},{"type":"text","text":"keep"}]}),
        ];
        for kind in [Rejection::Image, Rejection::Reasoning] {
            assert!(kind.repair(&mut rows));
            assert!(!kind.repair(&mut rows));
        }
        assert_eq!(rows[0]["_responses_output"][0]["call_id"], "x");
        assert_eq!(rows[0]["content"], "answer");
        assert_eq!(rows[1]["content"][1]["text"], "keep");
    }

    #[test]
    fn pending_limit_or_no_matching_row_does_not_arm_a_deferred_repair() {
        use std::borrow::Cow;
        let rows = [json!({"role":"user","content":[{"type":"image"}]})];
        let image = Detail::from(Rejection::Image);
        let mut repairs = Repairs::default();
        for decision in [
            Recovery::plan(Some(Detail::limit()), false, true, true),
            Recovery::plan(Some(image), true, true, true),
        ] {
            assert_eq!(decision, Recovery::CompactPending);
            assert!(!repairs.record(decision.repair().unwrap(), &rows));
        }
        assert!(
            Recovery::plan(Some(image), false, true, false)
                .repair()
                .is_none()
        );
        assert!(!repairs.record(image, &[json!({"role":"user","content":"text"})]));
        let mut view = Cow::Borrowed(rows.as_slice());
        repairs.apply(&mut view);
        assert!(matches!(view, Cow::Borrowed(_)));
        assert!(repairs.record(image, &rows));
    }

    #[test]
    fn deferred_repairs_follow_rejected_rows_once_without_replaying_tool_pairs() {
        use std::borrow::Cow;
        let call = json!({"role":"assistant","tool_calls":[{"id":"one"}]});
        let mut proposal = call.clone();
        proposal["_anthropic_content"] = json!([{"type":"redacted_thinking"}]);
        proposal["signature"] = json!("obsolete");
        let result = json!({"role":"tool","tool_call_id":"one","content":"done"});
        let attachment = |id| json!({"role":"user","content":[{"type":"input_image","id":id}]});
        let mut history = vec![proposal, result.clone(), attachment(1)];
        let mut repairs = Repairs::default();
        assert!(repairs.record(Rejection::Reasoning.into(), &history));
        assert!(repairs.record(Rejection::Image.into(), &history));
        history.insert(0, attachment(2));
        let original = history.clone();
        assert!(!repairs.record(Rejection::Image.into(), &history));
        let mut view = Cow::Borrowed(history.as_slice());
        repairs.apply(&mut view);
        assert_eq!(&view[..3], &[attachment(2), call, result]);
        assert_eq!(view[3]["content"][0]["type"], "text");
        assert_eq!(view.len(), history.len() + 2);
        let once = view.clone();
        repairs.apply(&mut view);
        assert_eq!(view, once);
        assert_eq!(history, original);
    }
}
