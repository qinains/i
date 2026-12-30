//! Native-only Responses transport. Credentials never enter plugin JavaScript.
use crate::Auth;
use anyhow::{anyhow, bail, Result};
use serde_json::{json, Value};
use std::{collections::HashSet, error::Error as _, io, time::Duration};

const FAILURE: &str = "ChatGPT response could not be completed";
const MAX_REQUEST: usize = 16 * 1024 * 1024;
const MAX_STREAM: usize = 48 * 1024 * 1024;
const DEADLINE: Duration = Duration::from_secs(1800);

#[derive(Debug)]
pub struct SafeDiagnostic {
    message: String,
    phase: Option<&'static str>,
    history: Option<i_context_budget::rejection::Detail>,
    // Display only. Never infer retry or history repair eligibility from this field.
    recovery_hint: Option<&'static str>,
}

#[derive(Debug)]
pub(crate) struct RetryableSigningKeys(pub(crate) anyhow::Error);
#[derive(Debug)]
enum RetryableResponseTransport {
    BeforeHeaders,
    InterruptedBody(usize, &'static str),
}
impl std::fmt::Display for RetryableResponseTransport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::BeforeHeaders => f.write_str(
                "ChatGPT response transport interrupted; request may have been submitted",
            ),
            Self::InterruptedBody(bytes, last) => write!(
                f,
                "ChatGPT response body interrupted (bytes={bytes}; last_event={last}): no complete response; \
                    request may have been billed; pending tools were not executed"
            ),
        }
    }
}
impl std::error::Error for RetryableResponseTransport {}
impl std::fmt::Display for RetryableSigningKeys {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(&self.0, f)
    }
}
impl std::error::Error for RetryableSigningKeys {}

#[derive(Debug)]
pub(crate) struct RetryableRefresh(pub(crate) SafeDiagnostic, pub(crate) Duration);
impl std::fmt::Display for RetryableRefresh {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(&self.0, f)
    }
}
impl std::error::Error for RetryableRefresh {}

#[derive(Debug)]
enum ConnectFailure {
    Timeout,
    Interrupted,
    Unreachable,
}
impl std::fmt::Display for ConnectFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Timeout => "ChatGPT response connection failed: network timeout; check proxy",
            Self::Interrupted => {
                "ChatGPT response connection failed: connection closed before TLS or proxy setup completed"
            }
            Self::Unreachable => "ChatGPT response connection failed: proxy or remote host unreachable",
        })
    }
}
impl std::error::Error for ConnectFailure {}
#[derive(Debug)]
struct InterruptedArguments;
impl std::fmt::Display for InterruptedArguments {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("interrupted tool arguments; submission uncertain")
    }
}
pub fn retryable_connection_kind(error: &anyhow::Error) -> Option<&'static str> {
    if error.is::<InterruptedArguments>() {
        return Some("function_arguments_interrupted");
    }
    if let Some(refusal) = error.downcast_ref::<TemporaryRefusal>() {
        return Some(refusal.kind);
    }
    if let Some(failure) = error.downcast_ref::<RetryableResponseTransport>() {
        // Older hosts can replay response_transport_uncertain by default.
        // Use a distinct code so they stop on a broken HTTP success body.
        return Some(match failure {
            RetryableResponseTransport::BeforeHeaders => "response_transport_uncertain",
            RetryableResponseTransport::InterruptedBody(..) => "response_body_interrupted",
        });
    }
    if error.is::<RetryableSigningKeys>() {
        return Some("auth_signing_keys_unavailable");
    }
    if error.is::<RetryableRefresh>() {
        return Some("auth_refresh_not_applied");
    }
    Some(match error.downcast_ref::<ConnectFailure>()? {
        ConnectFailure::Timeout => "connect_timeout",
        ConnectFailure::Interrupted => "connect_interrupted",
        ConnectFailure::Unreachable => "connect_unreachable",
    })
}
pub fn retry_after_seconds(error: &anyhow::Error) -> Option<u64> {
    if let Some(refusal) = error.downcast_ref::<TemporaryRefusal>() {
        return Some(refusal.seconds);
    }
    let delay = error.downcast_ref::<RetryableRefresh>()?.1;
    Some(
        delay
            .as_secs()
            .saturating_add(u64::from(delay.subsec_nanos() != 0)),
    )
}
impl SafeDiagnostic {
    fn new(message: String, phase: Option<&'static str>) -> Self {
        Self {
            message,
            phase,
            history: None,
            recovery_hint: None,
        }
    }
    pub fn authentication_http(stage: &'static str, status: u16, hint: &'static str) -> Self {
        Self::new(
            format!("ChatGPT {stage} failed (HTTP {status}): {hint}"),
            Some("authorization"),
        )
    }
    pub fn stage(stage: &'static str, hint: &'static str) -> Self {
        let phase = match stage {
            "request preparation" => Some("request_preparation"),
            "authorization" => Some("authorization"),
            "response connection" => Some("response_transport"),
            "response stream" => Some("response_body"),
            "response conversion" | "response decoding" | "response JSON" => {
                Some("response_decode")
            }
            _ => None,
        };
        Self::new(format!("ChatGPT {stage} failed: {hint}"), phase)
    }
}
impl std::fmt::Display for SafeDiagnostic {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}
impl std::error::Error for SafeDiagnostic {}
pub fn worker_history_rejection(
    error: &anyhow::Error,
) -> Option<i_context_budget::rejection::Detail> {
    error.downcast_ref::<SafeDiagnostic>()?.history
}
pub(crate) fn worker_recovery_hint(error: &anyhow::Error) -> Option<&'static str> {
    error.downcast_ref::<SafeDiagnostic>()?.recovery_hint
}
pub fn worker_diagnostic_phase(error: &anyhow::Error) -> Option<&'static str> {
    if let Some(failure) = error.downcast_ref::<RetryableResponseTransport>() {
        return Some(match failure {
            RetryableResponseTransport::BeforeHeaders => "response_transport",
            RetryableResponseTransport::InterruptedBody(..) => "response_body",
        });
    }
    if error.is::<RetryableRefresh>() || error.is::<RetryableSigningKeys>() {
        return Some("authorization");
    }
    if error.is::<ConnectFailure>() {
        return Some("connector");
    }
    error.chain().find_map(|error| {
        error
            .downcast_ref::<SafeDiagnostic>()
            .and_then(|diagnostic| diagnostic.phase)
    })
}
pub fn worker_context_rejection(error: &anyhow::Error) -> bool {
    worker_diagnostic_phase(error) == Some("context_rejection")
}
#[derive(Debug)]
struct BodyFailure {
    cause: &'static str,
    elapsed: Duration,
    http: reqwest::Version,
    io: Option<io::ErrorKind>,
}
impl std::fmt::Display for BodyFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "body_error={}; elapsed_ms={}; http={:?}",
            self.cause,
            self.elapsed.as_millis(),
            self.http,
        )?;
        if let Some(kind) = self.io {
            write!(f, "; io={kind:?}")?;
        }
        Ok(())
    }
}
pub fn worker_diagnostic(error: &anyhow::Error) -> String {
    let message = diagnostic_message(error);
    match error.downcast_ref::<BodyFailure>() {
        Some(detail) => format!("{message}; {detail}"),
        None => message,
    }
}
fn diagnostic_message(error: &anyhow::Error) -> String {
    if let Some(failure) = error.downcast_ref::<RetryableResponseTransport>() {
        return failure.to_string();
    }
    if let Some(failure) = error.downcast_ref::<RetryableSigningKeys>() {
        return failure.to_string();
    }
    if let Some(failure) = error.downcast_ref::<RetryableRefresh>() {
        return failure.to_string();
    }
    if let Some(failure) = error.downcast_ref::<ConnectFailure>() {
        return failure.to_string();
    }
    error
        .chain()
        .find_map(|error| error.downcast_ref::<SafeDiagnostic>())
        .map(ToString::to_string)
        .unwrap_or_else(|| "Connection operation failed; check login and model selection".into())
}
// Only inspect validation fields, never the echoed input or arbitrary object values.
fn detail_hint(detail: &Value) -> Option<&'static str> {
    let issue = detail.as_array().and_then(|v| v.first()).unwrap_or(detail);
    let path = issue["loc"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>()
        .join(".");
    let text = [
        issue.as_str(),
        issue["param"].as_str(),
        issue["msg"].as_str(),
        issue["message"].as_str(),
        Some(&path),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join(" ")
    .to_ascii_lowercase();
    let has = |word| {
        text.split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
            .any(|s| s == word)
    };
    if has("persistent") || text.contains("reasoning.experimental") {
        Some("persistent")
    } else if has("clock") {
        Some("clock")
    } else if has("tools") || text.contains("tool_choice") {
        Some("tools")
    } else if text.contains("no tool output found for function call")
        || text.contains("no tool call found for function call output")
        || ["input[", "input.", "messages[", "messages."]
            .iter()
            .any(|prefix| {
                text.match_indices(prefix)
                    .any(|(i, p)| text[i + p.len()..].starts_with(|c: char| c.is_ascii_digit()))
            })
    {
        Some("history")
    } else if text.contains("encrypted content") || has("invalid_encrypted_content") {
        Some("encrypted")
    } else if has("input_image") || has("image_url") || text.contains("invalid image") {
        Some("image")
    } else if has("input") || has("messages") {
        Some("input")
    } else if has("reasoning") || has("effort") {
        Some("reasoning")
    } else {
        None
    }
}

fn http_diagnostic(status: u16, request_id: Option<&str>, body: Option<&Value>) -> SafeDiagnostic {
    request_diagnostic(status, request_id, body, false)
}
fn request_diagnostic(
    status: u16,
    request_id: Option<&str>,
    body: Option<&Value>,
    hosted_clock: bool,
) -> SafeDiagnostic {
    const CODES: &[&str] = &[
        "subscription_sharing_user_not_eligible",
        "subscription_sharing_usage_limit_exceeded",
        "subscription_sharing_usage_unavailable",
        "subscription_sharing_unsupported_capability",
        "subscription_sharing_route_not_supported",
        "subscription_sharing_invalid_user",
        "subscription_sharing_user_unavailable",
        "chatpass_v2_scope_not_authorized",
        "chatpass_v2_invalid_authorization_context",
        "model_not_found",
        "invalid_request_error",
        "insufficient_quota",
        "rate_limit_exceeded",
        "server_error",
        "invalid_api_key",
        "unsupported_parameter",
        "unsupported_value",
        "context_length_exceeded",
        "invalid_tool_parameters",
        "invalid_function_parameters",
        "invalid_image",
        "invalid_image_format",
        "invalid_image_url",
        "image_too_large",
        "invalid_encrypted_content",
        "missing_required_parameter",
        "invalid_value",
        "invalid_type",
        "string_above_max_length",
        "array_above_max_length",
    ];
    const PARAMS: &[&str] = &[
        "model",
        "input",
        "tools",
        "tool_choice",
        "reasoning",
        "reasoning.effort",
        "reasoning.mode",
        "text",
        "store",
        "stream",
        "service_tier",
    ];
    let shape = if body.is_some_and(|body| body.get("error").is_some()) {
        "error"
    } else if body.is_some_and(|body| body.get("detail").is_some()) {
        "detail"
    } else {
        "unrecognized"
    };
    let field = |key: &str| body.and_then(|b| b.get("error")?.get(key)?.as_str());
    let known = |key| match field(key) {
        None => "absent",
        Some(code) if CODES.contains(&code) => code,
        _ => "unrecognized",
    };
    let code = known("code");
    let kind = known("type");
    let param = match field("param") {
        None => "absent",
        Some(p) if PARAMS.contains(&p) => p,
        Some(p) if p.starts_with("input[") || p.starts_with("input.") => "input[*]",
        Some(p) if p.starts_with("tools[") || p.starts_with("tools.") => "tools[*]",
        Some(p) if p.starts_with("reasoning.") => "reasoning.*",
        _ => "unrecognized",
    };
    let request_id = request_id
        .filter(|id| {
            id.starts_with("req_")
                && id.len() <= 128
                && id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
        })
        .unwrap_or("unavailable");
    let context_rejected = matches!(status, 400 | 422) && code == "context_length_exceeded";
    let detail = body
        .and_then(|b| b.get("detail"))
        .filter(|_| shape == "detail" && matches!(status, 400 | 422));
    let topic = detail.and_then(detail_hint);
    let suffix = topic.map_or_else(String::new, |t| format!("; detail_hint={t}"));
    let switch = hosted_clock && matches!(topic, Some("clock" | "persistent"));
    let hint = match status {
        _ if switch => "check persistent reasoning and hosted clock support; no automatic fallback",
        _ if context_rejected => "the provider rejected the input because its context was too long",
        _ if topic.is_some() => match topic {
            Some("persistent" | "clock") => {
                "the provider mentioned clock or persistent reasoning, but this request did not use hosted clock; check /debug"
            }
            Some("tools") => "check tool definitions and tool choice",
            Some("image") => "check image input format and size",
            Some("reasoning") => "check the selected model and thinking mode in /model",
            _ => "check input and tool pairing in /debug before retrying",
        },
        400 | 422 => match (code, param) {
            ("invalid_encrypted_content", _) => {
                "encrypted response history was rejected; compare with a new session on the same connection"
            }
            (
                "invalid_image" | "invalid_image_format" | "invalid_image_url" | "image_too_large",
                _,
            ) => "image input was rejected; check image format and size",
            ("invalid_tool_parameters" | "invalid_function_parameters", _)
            | (_, "tools" | "tools[*]" | "tool_choice") => {
                "check tool definitions, parameter schemas and tool choice"
            }
            (_, "input" | "input[*]") => {
                "check input history, tool call/result pairing and attachments in /debug"
            }
            ("model_not_found", _)
            | (_, "model" | "reasoning" | "reasoning.mode" | "reasoning.effort" | "reasoning.*") => {
                "check the selected model and thinking mode in /model"
            }
            _ => {
                "request rejected; cause not identified; compare requests in /debug before retrying"
            }
        },
        401 => {
            "selected account or signed ChatGPT plan permission was not accepted; check login/scopes"
        }
        403 => {
            "account/workspace/region or direct-route permission was denied; repeated login may not resolve policy restrictions"
        }
        404 => "model or endpoint unavailable for this account; check /model",
        429 => "usage or rate limit reached; check ChatGPT usage and wait before retrying",
        500..=599 => {
            "provider/direct-route service unavailable; credentials were preserved; try later"
        }
        _ => "unexpected provider response; check connection settings",
    };
    let mode = if hosted_clock {
        "; request_mode=persistent; hosted_clock=true"
    } else {
        ""
    };
    SafeDiagnostic {
        message: format!(
            "ChatGPT response request failed (HTTP {status}; body={shape}; code={code}; param={param}; type={kind}; request_id={request_id}{suffix}): {hint}{mode}"
        ),
        phase: Some(if context_rejected {
            "context_rejection"
        } else if status >= 300 {
            "http_rejection"
        } else {
            "response_decode"
        }),
        // The generic HTTP 400 classifier defaults to transcript. An opaque detail
        // is not evidence of bad history and must not authorize a repair.
        history: body
            .filter(|_| {
                detail.is_none()
                    || matches!(topic, Some("history" | "encrypted" | "image"))
                        && detail.is_some_and(Value::is_string)
            })
            .and_then(|body| i_context_budget::rejection::Detail::classify(status, body)),
        recovery_hint: switch.then_some("astra_persistent"),
    }
}
#[derive(Debug)]
struct TemporaryRefusal {
    kind: &'static str,
    seconds: u64,
}
impl std::fmt::Display for TemporaryRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.kind)
    }
}
// Do not infer rejection from a gateway status, diagnostic text, partial JSON,
// duplicate fields or a response that might also contain output/usage.
fn temporary_refusal(
    status: u16,
    headers: &reqwest::header::HeaderMap,
    bytes: &[u8],
) -> Option<TemporaryRefusal> {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Envelope {
        error: Refusal,
    }
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Refusal {
        code: String,
        #[serde(rename = "type")]
        _kind: Option<String>,
        #[serde(rename = "message")]
        _message: Option<String>,
        #[serde(rename = "param")]
        _param: Option<()>,
    }
    let refusal = serde_json::from_slice::<Envelope>(bytes).ok()?;
    let kind = match (status, refusal.error.code.as_str()) {
        (503, "subscription_sharing_user_unavailable") => "subscription_sharing_user_unavailable",
        (429, "rate_limit_exceeded") => "rate_limit_exceeded",
        _ => return None,
    };
    if headers.get_all(reqwest::header::RETRY_AFTER).iter().count() > 1 {
        return None;
    }
    let delay = crate::refresh_retry_after(headers)?;
    (delay <= Duration::from_secs(300)).then(|| TemporaryRefusal {
        kind,
        seconds: delay.as_secs() + u64::from(delay.subsec_nanos() != 0),
    })
}
async fn rejected_response(mut response: reqwest::Response, hosted_clock: bool) -> anyhow::Error {
    let status = response.status().as_u16();
    let request_id = response
        .headers()
        .get("x-request-id")
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    let body = tokio::time::timeout(Duration::from_secs(5), async {
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.ok()? {
            if bytes.len().saturating_add(chunk.len()) > 16_384 {
                return None;
            }
            bytes.extend_from_slice(&chunk);
        }
        inspect_response(status, &bytes);
        Some(bytes)
    })
    .await
    .ok()
    .flatten()
    .unwrap_or_default();
    let parsed = serde_json::from_slice::<Value>(&body).ok();
    let error = anyhow::Error::new(request_diagnostic(
        status,
        request_id.as_deref(),
        parsed.as_ref(),
        hosted_clock,
    ));
    match temporary_refusal(status, response.headers(), &body) {
        Some(refusal) => error.context(refusal),
        None => error,
    }
}

pub(super) fn time_item(kind: &str) -> bool {
    matches!(
        kind,
        "reasoning_deadline" | "current_time_reminder" | "clock_call" | "clock_call_output"
    )
}

pub fn prepare(mut body: Value) -> Result<Value> {
    if serde_json::to_vec(&body)
        .map_err(|_| anyhow!(FAILURE))?
        .len()
        > MAX_REQUEST
    {
        bail!("ChatGPT request is too large");
    }
    let object = body
        .as_object_mut()
        .ok_or_else(|| anyhow!("ChatGPT request must be an object"))?;
    let model = object
        .get("model")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("Choose a ChatGPT model"))?;
    if model.trim().is_empty() || model.len() > 256 {
        bail!("Invalid ChatGPT model");
    }
    // The picker stores this mode in the effort slot. The wire protocol does not.
    // Both history assembly and transport call prepare, so accept the canonical form too.
    let astra = model == "gpt-6.3-astra";
    let mut persistent = false;
    if let Some(reasoning) = object.get_mut("reasoning").and_then(Value::as_object_mut) {
        let effort = reasoning.get("effort");
        if let Some(settings) = reasoning
            .get("experimental")
            .and_then(|v| v.get("persistent"))
        {
            if effort.is_some() || settings["deadline"] != "24h" {
                bail!("Persistent reasoning requires deadline=24h and no effort");
            }
            persistent = true;
        } else if effort.is_some_and(|e| e == "persistent") {
            reasoning.remove("effort");
            let experimental = reasoning
                .entry("experimental")
                .or_insert_with(|| json!({}))
                .as_object_mut()
                .ok_or_else(|| anyhow!("Invalid experimental reasoning settings"))?;
            experimental.insert("persistent".into(), json!({"deadline":"24h"}));
            persistent = true;
        }
    }
    if persistent
        && (!astra || object.contains_key("truncation") || object.contains_key("multi_agent"))
    {
        bail!("Invalid persistent reasoning configuration; use /model gpt-6.3-astra auto");
    }
    for field in [
        "background",
        "conversation",
        "max_output_tokens",
        "max_tool_calls",
        "metadata",
        "moderation",
        "multi_agent",
        "prompt",
        "prompt_cache_retention",
        "safety_identifier",
        "temperature",
        "top_logprobs",
        "top_p",
        "truncation",
        "user",
        "previous_response_id",
    ] {
        object.remove(field);
    }
    object.insert("store".into(), Value::Bool(false));
    object.insert("stream".into(), Value::Bool(true));
    let input = object
        .get_mut("input")
        .and_then(Value::as_array_mut)
        .ok_or_else(|| anyhow!("ChatGPT input must be an array"))?;
    if input.len() > 4096 {
        bail!("ChatGPT input has too many items");
    }
    // Filter the outgoing copy, never the saved history or reusable prefix.
    if !persistent {
        input.retain(|item| !item["type"].as_str().is_some_and(time_item));
    }
    for item in input {
        let item = item
            .as_object_mut()
            .ok_or_else(|| anyhow!("Invalid ChatGPT input item"))?;
        if item.get("role").and_then(Value::as_str) == Some("system") {
            item.insert("role".into(), Value::String("developer".into()));
        }
        match item.get("type").and_then(Value::as_str) {
            Some("function_call") => {
                if item.get("namespace").is_some_and(|n| n != "i") {
                    bail!("Unsupported ChatGPT tool namespace");
                }
                item.insert("namespace".into(), Value::String("i".into()));
            }
            Some("additional_tools" | "input_audio" | "input_video") => {
                bail!("Unsupported ChatGPT input type")
            }
            _ => {}
        }
        if let Some(content) = item.get("content").and_then(Value::as_array) {
            for part in content {
                if part
                    .get("type")
                    .and_then(Value::as_str)
                    .is_some_and(|t| matches!(t, "input_audio" | "input_video" | "audio" | "video"))
                {
                    bail!("Unsupported ChatGPT input type");
                }
            }
        }
    }
    let mut names = HashSet::new();
    if let Some(raw) = object
        .remove("tools")
        .or_else(|| persistent.then(|| json!([])))
    {
        let tools = raw
            .as_array()
            .ok_or_else(|| anyhow!("Invalid ChatGPT tools"))?;
        let mut functions = vec![];
        for tool in tools {
            if persistent && tool == &json!({"type":"clock"}) {
                continue;
            }
            if tool.get("type").and_then(Value::as_str) == Some("namespace") {
                if tool.get("name").and_then(Value::as_str) != Some("i") {
                    bail!("Unsupported ChatGPT tool namespace");
                }
                let nested = tool
                    .get("tools")
                    .and_then(Value::as_array)
                    .ok_or_else(|| anyhow!("Invalid ChatGPT tools"))?;
                for function in nested {
                    validate_tool(function, &mut names)?;
                    functions.push(function.clone());
                }
            } else {
                validate_tool(tool, &mut names)?;
                functions.push(tool.clone());
            }
            if functions.len() > 256 {
                bail!("Too many ChatGPT tools");
            }
        }
        let mut prepared = Vec::new();
        if !functions.is_empty() {
            prepared.push(json!({"type":"namespace","name":"i","description":"Tools supplied by i","tools":functions}));
        }
        if persistent {
            prepared.push(json!({"type":"clock"}));
        }
        object.insert("tools".into(), Value::Array(prepared));
    }
    if let Some(choice) = object.get_mut("tool_choice") {
        if let Some(value) = choice.as_str() {
            if !matches!(value, "auto" | "none" | "required")
                || (value == "required" && names.is_empty())
            {
                bail!("Invalid ChatGPT tool choice");
            }
        } else {
            let selection = choice
                .as_object_mut()
                .ok_or_else(|| anyhow!("Invalid ChatGPT tool choice"))?;
            if selection.get("type").and_then(Value::as_str) != Some("function")
                || !selection
                    .get("name")
                    .and_then(Value::as_str)
                    .is_some_and(|name| names.contains(name))
                || selection.get("namespace").is_some_and(|n| n != "i")
            {
                bail!("Invalid ChatGPT tool choice");
            }
            selection.insert("namespace".into(), json!("i"));
        }
    }
    Ok(body)
}

fn validate_tool(tool: &Value, names: &mut HashSet<String>) -> Result<()> {
    if tool.get("type").and_then(Value::as_str) != Some("function")
        || tool.get("namespace").is_some_and(|n| n != "i")
    {
        bail!("Only local function tools are supported");
    }
    let name = tool
        .get("name")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("Invalid ChatGPT tool name"))?;
    if name.is_empty()
        || name.len() > 64
        || !name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
        || !names.insert(name.to_owned())
    {
        bail!("Invalid or duplicate ChatGPT tool name");
    }
    if tool.get("parameters").is_some_and(|p| !p.is_object()) {
        bail!("Invalid ChatGPT tool parameters");
    }
    Ok(())
}

fn content_type(response: &reqwest::Response) -> &'static str {
    let Some(value) = response.headers().get(reqwest::header::CONTENT_TYPE) else {
        return "missing";
    };
    let value = value
        .to_str()
        .unwrap_or("")
        .split(';')
        .next()
        .unwrap_or("")
        .trim();
    [
        "text/event-stream",
        "application/json",
        "text/html",
        "text/plain",
        "application/problem+json",
        "application/octet-stream",
    ]
    .into_iter()
    .find(|known| value.eq_ignore_ascii_case(known))
    .unwrap_or("other")
}
async fn unexpected_content_type(response: reqwest::Response) -> SafeDiagnostic {
    let mime = content_type(&response);
    let diagnostic = rejected_response(response, false).await;
    SafeDiagnostic::new(
        format!(
            "ChatGPT response format failed (content_type={mime}); {diagnostic}; expected Responses SSE or completed JSON, not HTML, errors or partial tools"
        ),
        Some("response_decode"),
    )
}
async fn send_prepared(
    auth: &Auth,
    body: &Value,
    host_retries_signing_keys: bool,
    session_id: Option<uuid::Uuid>,
) -> Result<(reqwest::Response, usize)> {
    // Namespace wrapping can increase the size after prepare's input check.
    // Bound and measure the same bytes sent, without cloning and re-preparing.
    let bytes = serde_json::to_vec(body).map_err(|_| {
        SafeDiagnostic::stage(
            "request preparation",
            "unsupported input/history or tool schema",
        )
    })?;
    let size = bytes.len();
    if size > MAX_REQUEST {
        return Err(
            SafeDiagnostic::stage("request preparation", "ChatGPT request is too large").into(),
        );
    }
    let token = auth.access_token_with_host_retry(host_retries_signing_keys).await.map_err(|error| {
        if error.is::<SafeDiagnostic>() || error.is::<RetryableSigningKeys>() || error.is::<RetryableRefresh>() {
            return error;
        }
        SafeDiagnostic::stage(
            "authorization",
            "selected account/session or ChatGPT plan permission is unavailable; check login/scopes",
        )
        .into()
    })?;
    let mut request = auth
        .inference_http
        .post("https://api.openai.com/v1/responses")
        .bearer_auth(token);
    if let Some(id) = session_id {
        request = request.header("session_id", id.to_string());
    }
    inspect_payload(&bytes)?;
    let response = tokio::time::timeout(
        DEADLINE,
        request
            .header("content-type", "application/json")
            .body(bytes)
            .send(),
    )
    .await
    .map_err(|_| RetryableResponseTransport::BeforeHeaders)?
    .map_err(connection_diagnostic)?;
    if !response.status().is_success() {
        // prepare() restricts this mode to Astra and supplies the hosted clock.
        let hosted_clock = body.pointer("/reasoning/experimental/persistent").is_some();
        return Err(rejected_response(response, hosted_clock).await);
    }
    Ok((response, size))
}
fn classify_connect(error: &reqwest::Error) -> Option<ConnectFailure> {
    // Only connector failures establish that the HTTP request was never sent.
    if error.is_connect() {
        if error.is_timeout() {
            return Some(ConnectFailure::Timeout);
        }
        let mut cause = error.source();
        while let Some(inner) = cause {
            if let Some(io) = inner.downcast_ref::<io::Error>() {
                match io.kind() {
                    io::ErrorKind::UnexpectedEof
                    | io::ErrorKind::ConnectionReset
                    | io::ErrorKind::ConnectionAborted => return Some(ConnectFailure::Interrupted),
                    io::ErrorKind::ConnectionRefused
                    | io::ErrorKind::NetworkUnreachable
                    | io::ErrorKind::HostUnreachable => return Some(ConnectFailure::Unreachable),
                    _ => {}
                }
            }
            cause = inner.source();
        }
    }
    None
}
pub(super) fn idempotent_request_can_retry(error: &reqwest::Error) -> bool {
    classify_connect(error).is_some() || error.is_timeout() || error.is_body()
}
pub(super) fn pre_submission_can_retry(error: &reqwest::Error) -> bool {
    classify_connect(error).is_some()
}
fn connection_diagnostic(error: reqwest::Error) -> anyhow::Error {
    if let Some(failure) = classify_connect(&error) {
        return failure.into();
    }
    if !error.is_connect() && (error.is_timeout() || error.is_request() || error.is_body()) {
        return RetryableResponseTransport::BeforeHeaders.into();
    }
    SafeDiagnostic::stage(
        "response connection",
        if error.is_timeout() {
            "network timeout; check proxy"
        } else if error.is_connect() {
            "connection/TLS/proxy failure"
        } else {
            "transport failure; check network/proxy"
        },
    )
    .into()
}
pub async fn response(auth: &Auth, body: Value) -> Result<reqwest::Response> {
    let body = prepare(body).map_err(|_| {
        SafeDiagnostic::stage(
            "request preparation",
            "unsupported input/history or tool schema",
        )
    })?;
    let (mut response, _) = send_prepared(auth, &body, false, None).await?;
    let mime = content_type(&response);
    if mime == "text/event-stream" {
        response
            .headers_mut()
            .insert("content-type", "text/event-stream".parse().unwrap());
        return Ok(response);
    }
    if !matches!(mime, "application/json" | "missing") {
        return Err(unexpected_content_type(response).await.into());
    }
    // Only the compatibility path buffers; ordinary SSE still streams immediately.
    let (_, bytes) = read_complete(response, &body, mime).await?;
    let payload = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes);
    let stream = if payload.trim_ascii_start().starts_with(b"{") {
        let completed: Value = serde_json::from_slice(payload)?;
        completed_stream(&completed)?
    } else {
        payload.to_vec()
    };
    Ok(reqwest::Response::from(
        hyper::Response::builder()
            .header("content-type", "text/event-stream")
            .header("cache-control", "no-store")
            .body(stream)?,
    ))
}

fn completed_stream(completed: &Value) -> Result<Vec<u8>> {
    fn append(stream: &mut Vec<u8>, event: Value) -> Result<()> {
        let event = format!("data: {event}\n\n");
        if stream.len().saturating_add(event.len()) > MAX_STREAM {
            return Err(SafeDiagnostic::stage(
                "response conversion",
                "converted stream exceeds 48 MiB limit",
            )
            .into());
        }
        stream.extend_from_slice(event.as_bytes());
        Ok(())
    }
    let invalid = || {
        SafeDiagnostic::stage(
            "response conversion",
            "invalid Responses output item; pending tools were not executed",
        )
    };
    let mut stream = Vec::new();
    append(
        &mut stream,
        json!({"type":"response.created","response":{"id":completed["id"],"object":"response","status":"in_progress","output":[]}}),
    )?;
    for (index, item) in completed["output"]
        .as_array()
        .ok_or_else(invalid)?
        .iter()
        .enumerate()
    {
        if index >= 1000 || item["id"].as_str().is_none_or(str::is_empty) {
            return Err(invalid().into());
        }
        append(
            &mut stream,
            json!({"type":"response.output_item.added","output_index":index,"item":item}),
        )?;
        let (parts, kind, position) = match item["type"].as_str() {
            Some("message") if item["status"] == "completed" => (
                Some(&item["content"]),
                "response.content_part.added",
                "content_index",
            ),
            Some("reasoning") => (
                Some(&item["summary"]),
                "response.reasoning_summary_part.added",
                "summary_index",
            ),
            Some("function_call") => (None, "", ""),
            Some(kind) if time_item(kind) => (None, "", ""),
            _ => return Err(invalid().into()),
        };
        if let Some(parts) = parts {
            for (part_index, part) in parts.as_array().ok_or_else(invalid)?.iter().enumerate() {
                append(
                    &mut stream,
                    json!({"type":kind,"output_index":index,"item_id":item["id"],(position):part_index,"part":part}),
                )?;
            }
        }
        append(
            &mut stream,
            json!({"type":"response.output_item.done","output_index":index,"item":item}),
        )?;
    }
    append(
        &mut stream,
        json!({"type":"response.completed","response":completed}),
    )?;
    Ok(stream)
}

pub async fn complete(auth: &Auth, body: Value) -> Result<Value> {
    complete_with_host_retry(auth, body, false).await
}

pub async fn complete_with_host_retry(
    auth: &Auth,
    body: Value,
    host_retries_signing_keys: bool,
) -> Result<Value> {
    Ok(
        complete_audited(auth, body, host_retries_signing_keys, false, None)
            .await?
            .0,
    )
}

pub async fn complete_audited(
    auth: &Auth,
    body: Value,
    host_retries_signing_keys: bool,
    audit: bool,
    session_id: Option<uuid::Uuid>,
) -> Result<(Value, Option<i_context_budget::request_audit::Shape>)> {
    let body = prepare(body).map_err(|_| {
        SafeDiagnostic::stage(
            "request preparation",
            "unsupported input/history or tool schema",
        )
    })?;
    let (response, size) =
        send_prepared(auth, &body, host_retries_signing_keys, session_id).await?;
    let mime = content_type(&response);
    if !matches!(mime, "text/event-stream" | "application/json" | "missing") {
        return Err(unexpected_content_type(response).await.into());
    }
    let response = read_complete(response, &body, mime).await?.0;
    Ok((
        response,
        audit.then(|| i_context_budget::request_audit::Shape::from_encoded_body(&body, size)),
    ))
}

tokio::task_local! {pub(crate) static PROGRESS_ID: Option<u64>;}
tokio::task_local! {pub(crate) static DEBUG_ID: Option<u64>;}
tokio::task_local! {pub(crate) static RESPONSE_ID: Option<u64>;}

pub(crate) fn inspect_response(status: u16, bytes: &[u8]) {
    use std::io::Write;
    let Ok(Some(id)) = RESPONSE_ID.try_with(|id| *id) else {
        return;
    };
    let Ok(body) = std::str::from_utf8(bytes) else {
        return;
    };
    if bytes.len() <= MAX_REQUEST {
        let frame = serde_json::json!({"id":id,"status":status,"debug_response":body}).to_string();
        if frame.len() < 34 * 1024 * 1024 {
            let mut out = std::io::stdout().lock();
            let _ = writeln!(out, "{frame}");
            let _ = out.flush();
        }
    }
}

pub(crate) fn inspect_payload(bytes: &[u8]) -> anyhow::Result<()> {
    use std::io::Write;
    if let Ok(Some(id)) = DEBUG_ID.try_with(|id| *id) {
        let body = std::str::from_utf8(bytes)?;
        let mut out = std::io::stdout().lock();
        writeln!(out, "{}", serde_json::json!({"id":id,"debug_body":body}))?;
        out.flush()?;
    }
    Ok(())
}

async fn read_complete(
    mut response: reqwest::Response,
    body: &Value,
    mime: &'static str,
) -> Result<(Value, Vec<u8>)> {
    tokio::time::timeout(DEADLINE, async {
        let started = std::time::Instant::now();
        let mut bytes = Vec::new();
        let progress = PROGRESS_ID
            .try_with(|id| *id)
            .ok()
            .flatten()
            .filter(|_| mime != "application/json");
        let mut signal = i_context_budget::request_audit::WritingSignal::default();
        // A successful HTTP status means even a missing first chunk is not a
        // safe connector retry. The host must explicitly opt in to any replay.
        loop {
            let chunk = match response.chunk().await {
                Ok(Some(chunk)) => chunk,
                Ok(None) => break,
                Err(error) => {
                    // reqwest can wrap a socket EOF as a decode error. Never print the source text.
                    let mut source = error.source();
                    let mut io = None;
                    let mut cause = if error.is_timeout() {
                        "timeout"
                    } else if error.is_decode() {
                        "decode"
                    } else {
                        "transport"
                    };
                    while let Some(inner) = source {
                        if let Some(err) = inner.downcast_ref::<io::Error>() {
                            io = Some(err.kind());
                        }
                        if let Some(err) = inner.downcast_ref::<hyper::Error>() {
                            if err.is_incomplete_message() {
                                cause = "incomplete_http";
                            } else if err.is_closed() {
                                cause = "http_closed";
                            }
                        }
                        source = inner.source();
                    }
                    let detail = BodyFailure {
                        cause,
                        io,
                        http: response.version(),
                        elapsed: started.elapsed(),
                    };
                    let reply = completed_text_after_disconnect(&bytes, body, mime)
                        .map_err(|err| err.context(detail))?;
                    inspect_response(response.status().as_u16(), &bytes);
                    return Ok((reply, bytes));
                }
            };
            if bytes.len().saturating_add(chunk.len()) > MAX_STREAM {
                return Err(SafeDiagnostic::stage(
                    "response stream",
                    "stream exceeds 48 MiB limit",
                )
                .into());
            }
            bytes.extend_from_slice(&chunk);
            let Some(id) = progress else { continue };
            if let Some(n) = signal.observe(&bytes) {
                use std::io::Write;
                let _ = writeln!(
                    std::io::stdout().lock(),
                    "{{\"id\":{id},\"writing_chars\":{n}}}"
                );
            }
        }
        inspect_response(response.status().as_u16(), &bytes);
        Ok((decode_complete(&bytes, body, mime)?, bytes))
    })
    .await
    .map_err(|_| SafeDiagnostic::stage("response stream", "body timed out; no automatic replay"))?
}

fn completed_text_after_disconnect(
    bytes: &[u8],
    request: &Value,
    mime: &'static str,
) -> Result<Value> {
    let interrupted = RetryableResponseTransport::InterruptedBody(bytes.len(), "none");
    if !matches!(mime, "text/event-stream" | "missing") {
        return Err(interrupted.into());
    }
    // A partial tail may follow a complete error frame. Never trim it to
    // manufacture a success, even if it is just part of a [DONE] marker.
    let payload = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
    let end = (1..payload.len()).rev().find(|&i| {
        payload[i] == b'\n' && (payload[i - 1] == b'\n' || payload[..i].ends_with(b"\n\r"))
    });
    let Some(end) = end else {
        return Err(interrupted.into());
    };
    let invalid = |reason: &str, last: &str| {
        SafeDiagnostic::new(
            format!(
                "ChatGPT response stream interrupted (content_type={mime}; bytes={}; reason={reason}; last_event={last}): \
                 no verified text-only completion; pending tools were not executed; request may have been billed",
                bytes.len()
            ),
            Some("response_body"),
        )
    };
    let frames = &payload[..=end];
    let events = match sse_events(frames, Some(request)) {
        Ok(events) => events,
        Err(error) if worker_diagnostic_phase(&error) == Some("response_stream_error") => {
            // A broken HTTP body must not authorize a history repair and resubmission.
            return Err(SafeDiagnostic::new(
                worker_diagnostic(&error),
                Some("response_stream_error"),
            )
            .into());
        }
        Err(_) => return Err(invalid("invalid_sse", "unknown").into()),
    };
    let invalid = |reason: &str| invalid(reason, events.last);
    if let Some(first) = events.first_non_text {
        let mut diagnostic = invalid(&format!(
            "non_text_event; first_non_text={first}; completed={}; tail_bytes={}",
            events.completed.is_some(),
            payload.len() - frames.len()
        ));
        if frames.len() == payload.len() && events.completed.is_none() && events.interrupted_tools {
            return Err(anyhow::Error::new(diagnostic).context(InterruptedArguments));
        }
        if first == "function_call" {
            // response.completed describes the SSE envelope, not a clean HTTP EOF.
            // This only selects advice: neither the calls nor a retry are authorized.
            diagnostic.recovery_hint = Some(if events.completed.is_some() {
                "tool_stream_after_completion"
            } else if frames.len() < payload.len() {
                "tool_stream_partial_frame"
            } else {
                "tool_stream_interrupted"
            });
        }
        return Err(diagnostic.into());
    }
    let response = events
        .completed
        .ok_or(RetryableResponseTransport::InterruptedBody(
            bytes.len(),
            events.last,
        ))?;
    if frames.len() != payload.len() {
        return Err(invalid("partial_tail").into());
    }
    // Without a media type, require a native Responses envelope, not legacy [DONE].
    if !is_complete_text(&response, events.done && mime == "text/event-stream") {
        return Err(invalid("unverified_output").into());
    }
    let reply = normalize(response, request).map_err(|_| invalid("invalid_output"))?;
    if reply["choices"][0]["message"]["content"]
        .as_str()
        .is_none_or(|s| s.trim().is_empty())
    {
        return Err(invalid("empty_text").into());
    }
    Ok(reply)
}

fn is_complete_text(response: &Value, done: bool) -> bool {
    // Responses ends at response.completed. Require the extra [DONE] for
    // compatibility streams that omit the native response envelope.
    let legacy = done && response.get("object").is_none();
    (response["object"] == "response" || legacy)
        && response["usage"]["input_tokens"].is_u64()
        && response["usage"]["output_tokens"].is_u64()
        && response["output"].as_array().is_some_and(|items| {
            items.iter().all(|item| match item["type"].as_str() {
                Some("reasoning") => item.get("status").is_none_or(|s| s == "completed"),
                Some("message") => {
                    item["status"] == "completed"
                        && (legacy
                            || (item["role"] == "assistant"
                                && item["id"].as_str().is_some_and(|id| !id.is_empty())))
                        && item["content"].as_array().is_some_and(|parts| {
                            parts.iter().all(|part| part["type"] == "output_text")
                        })
                }
                _ => false,
            })
        })
}

fn decode_complete(bytes: &[u8], request: &Value, mime: &'static str) -> Result<Value> {
    let payload = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
    let start = payload.trim_ascii_start();
    let format = if start.is_empty() {
        "empty"
    } else if start.starts_with(b"{") {
        "json"
    } else if [b"data:".as_slice(), b"event:", b":", b"id:", b"retry:"]
        .iter()
        .any(|prefix| start.starts_with(prefix))
    {
        "sse"
    } else {
        "unrecognized"
    };
    let parsed = if bytes.len() > MAX_STREAM {
        Err(SafeDiagnostic::stage("response decoding", "response exceeds 48 MiB limit").into())
    } else if mime == "application/json" || mime == "missing" && format == "json" {
        parse_json(payload, request)
    } else if mime == "text/event-stream" || mime == "missing" && format == "sse" {
        parse_sse(payload, request)
    } else {
        Err(SafeDiagnostic::stage(
            "response decoding",
            if format == "empty" {
                "empty response body; check proxy/provider; no automatic replay"
            } else {
                "not a Responses SSE or JSON payload; pending tools were not executed"
            },
        )
        .into())
    };
    parsed.map_err(|error: anyhow::Error| {
        if worker_diagnostic_phase(&error) == Some("response_stream_error") {
            return error;
        }
        let safe = error
            .chain()
            .find_map(|error| error.downcast_ref::<SafeDiagnostic>())
            .map(ToString::to_string)
            .unwrap_or_else(|| "invalid or incomplete Responses payload; pending tools were not executed".into());
        SafeDiagnostic {
            message: format!(
                "ChatGPT response decoding failed (content_type={mime}; format={format}; bytes={}): {safe}",
                bytes.len()
            ),
            phase: Some("response_decode"),
            history: worker_history_rejection(&error),
            recovery_hint: None,
        }.into()
    })
}

fn parse_json(bytes: &[u8], request: &Value) -> Result<Value> {
    if bytes.len() > MAX_STREAM {
        return Err(SafeDiagnostic::stage("response JSON", "response exceeds 48 MiB").into());
    }
    let value: Value = serde_json::from_slice(bytes).map_err(|_| {
        SafeDiagnostic::stage(
            "response JSON",
            "invalid JSON; pending tools were not executed",
        )
    })?;
    if value.get("error").is_some_and(|error| !error.is_null()) || value.get("detail").is_some() {
        return Err(http_diagnostic(200, None, Some(&value)).into());
    }
    if value["object"] != "response"
        || value["status"] != "completed"
        || value["id"].as_str().is_none_or(str::is_empty)
        || value
            .get("incomplete_details")
            .is_some_and(|details| !details.is_null())
    {
        return Err(SafeDiagnostic::stage(
            "response JSON",
            "not a completed Responses object; pending tools were not executed",
        )
        .into());
    }
    normalize(value, request).map_err(|_| {
        SafeDiagnostic::stage(
            "response JSON",
            "invalid output or tool call; pending tools were not executed",
        )
        .into()
    })
}

fn parse_sse(bytes: &[u8], request: &Value) -> Result<Value> {
    let events = sse_events(bytes, None)?;
    normalize(
        events
            .completed
            .ok_or_else(|| anyhow!("ChatGPT response stream ended without completion"))?,
        request,
    )
}

struct SseEvents {
    last: &'static str,
    completed: Option<Value>,
    done: bool,
    first_non_text: Option<&'static str>,
    interrupted_tools: bool,
}

#[derive(PartialEq)]
enum CallStage {
    Started,
    ArgumentsDone,
    ItemDone,
}

// Track identities only. A completed item is not a completed response: no tool
// can have been dispatched by the host until the entire response is delivered.
#[derive(Default)]
struct PendingCalls {
    items: std::collections::HashMap<String, (String, String, CallStage)>,
    ids: HashSet<String>,
}

impl PendingCalls {
    fn observe(&mut self, request: &Value, kind: &str, event: &Value) -> bool {
        let item = &event["item"];
        match kind {
            "response.output_item.added" | "response.output_item.done" => {
                if item["type"].as_str().is_some_and(time_item) {
                    return true;
                }
                let field = |key: &str| {
                    item[key]
                        .as_str()
                        .filter(|s| !s.is_empty() && s.len() <= 256)
                };
                let (Some(id), Some(name), Some(call)) =
                    (field("id"), field("name"), field("call_id"))
                else {
                    return false;
                };
                if item["type"] != "function_call"
                    || item.get("namespace").is_some_and(|ns| ns != "i")
                {
                    return false;
                }
                if kind == "response.output_item.done" {
                    let Some((original, tool, stage)) = self.items.get_mut(id) else {
                        return false;
                    };
                    if original != call
                        || tool != name
                        || *stage == CallStage::ItemDone
                        || item["status"] != "completed"
                        || !item["arguments"].is_string()
                    {
                        return false;
                    }
                    *stage = CallStage::ItemDone;
                    return true;
                }
                if self.items.len() >= 1000
                    || self.items.contains_key(id)
                    || !self.ids.insert(call.to_owned())
                    || item.get("status").is_some_and(|s| s != "in_progress")
                    || !request["tools"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter(|t| t["type"] == "namespace" && t["name"] == "i")
                        .flat_map(|t| t["tools"].as_array().into_iter().flatten())
                        .any(|tool| tool["name"] == name)
                {
                    return false;
                }
                self.items.insert(
                    id.to_owned(),
                    (call.to_owned(), name.to_owned(), CallStage::Started),
                );
                true
            }
            "response.function_call_arguments.delta" | "response.function_call_arguments.done" => {
                let Some((_, name, stage)) = event["item_id"]
                    .as_str()
                    .and_then(|id| self.items.get_mut(id))
                else {
                    return false;
                };
                if *stage != CallStage::Started
                    || event.get("name").is_some_and(|n| n != name.as_str())
                {
                    return false;
                }
                if kind == "response.function_call_arguments.delta" {
                    return event["delta"].is_string();
                }
                *stage = CallStage::ArgumentsDone;
                event["arguments"].is_string()
            }
            _ => false,
        }
    }
}

fn sse_events(bytes: &[u8], mut recovery: Option<&Value>) -> Result<SseEvents> {
    if bytes.len() > MAX_STREAM {
        bail!(FAILURE);
    }
    let text = std::str::from_utf8(bytes)
        .map_err(|_| anyhow!(FAILURE))?
        .replace("\r\n", "\n");
    if !text.ends_with("\n\n") {
        bail!("ChatGPT response stream was interrupted");
    }
    let mut created: Option<String> = None;
    let mut completed = None;
    let mut done = false;
    let mut output_started = false;
    let mut first_non_text = None;
    let mut calls = PendingCalls::default();
    let mut last = "none";
    for frame in text.split("\n\n") {
        let mut event_name = None;
        let mut data = Vec::new();
        for line in frame.lines() {
            if let Some(value) = line.strip_prefix("event:") {
                if event_name.replace(value.trim()).is_some() {
                    bail!(FAILURE);
                }
            } else if let Some(value) = line.strip_prefix("data:") {
                data.push(value.strip_prefix(' ').unwrap_or(value));
            } else if !line.is_empty()
                && !line.starts_with(':')
                && !line.starts_with("id:")
                && !line.starts_with("retry:")
            {
                bail!(FAILURE);
            }
        }
        if data.is_empty() {
            if event_name.is_some() {
                first_non_text.get_or_insert("empty_named_event");
                recovery = None;
            }
            continue;
        }
        let data = data.join("\n");
        if data == "[DONE]" {
            if completed.is_none() || done {
                bail!(FAILURE);
            }
            if event_name.is_some() {
                first_non_text.get_or_insert("named_done");
            }
            done = true;
            last = "[DONE]";
            continue;
        }
        let event: Value = serde_json::from_str(&data).map_err(|_| anyhow!(FAILURE))?;
        let kind = event
            .get("type")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow!(FAILURE))?;
        if let Some(kind) = i_context_budget::stream_diagnostic::event(kind) {
            let error = event
                .pointer("/response/error")
                .or_else(|| event.get("error"))
                .unwrap_or(&event);
            let code = event
                .pointer("/response/incomplete_details/reason")
                .and_then(Value::as_str)
                .filter(|s| matches!(*s, "max_output_tokens" | "content_filter"))
                .or_else(|| error.get("code").and_then(Value::as_str))
                .or_else(|| error.get("type").and_then(Value::as_str));
            let rejection = if !output_started
                && kind != "response.incomplete"
                && event_name.is_none_or(|name| name == kind)
                && event
                    .pointer("/response/output")
                    .is_none_or(|v| v.as_array().is_some_and(Vec::is_empty))
            {
                i_context_budget::rejection::Detail::classify(200, error)
            } else {
                None
            };
            return Err(SafeDiagnostic {
                message: i_context_budget::stream_diagnostic::diagnostic(kind, code),
                phase: Some("response_stream_error"),
                history: rejection,
                recovery_hint: None,
            }
            .into());
        }
        if completed.is_some() || done {
            bail!(FAILURE);
        }
        // Never echo arbitrary provider strings into diagnostics.
        last = match kind {
            "response.created" => "created",
            "response.in_progress" => "in_progress",
            "response.output_item.added" | "response.output_item.done" => {
                match event["item"]["type"].as_str() {
                    Some("function_call") if kind == "response.output_item.added" => {
                        "function_call_added"
                    }
                    Some("function_call") => "function_call_done",
                    Some("clock_call") => "clock_call",
                    Some("clock_call_output") => "clock_call_output",
                    Some("reasoning_deadline") => "reasoning_deadline",
                    Some("current_time_reminder") => "current_time_reminder",
                    Some("reasoning") => "reasoning",
                    Some("message") => "message",
                    _ => "unknown_item",
                }
            }
            "response.function_call_arguments.delta" => "function_arguments_delta",
            "response.function_call_arguments.done" => "function_arguments_done",
            "response.content_part.added" | "response.content_part.done"
                if event["part"]["type"] == "refusal" =>
            {
                "refusal"
            }
            "response.content_part.added" | "response.content_part.done" => "content_part",
            "response.reasoning_summary_text.delta" => "reasoning_summary_delta",
            "response.reasoning_summary_text.done" => "reasoning_summary_done",
            "response.reasoning_summary_part.added" | "response.reasoning_summary_part.done" => {
                "reasoning_summary_part"
            }
            "response.reasoning_text.delta" | "response.reasoning_text.done" => "reasoning_text",
            "response.output_text.delta" => "text_delta",
            "response.output_text.done" => "text_done",
            "response.queued" => "queued",
            "response.completed" => "completed",
            _ => "unknown_event",
        };
        // The final output array alone cannot rule out a tool announced earlier.
        let non_text = match kind {
            "response.created" | "response.queued" | "response.in_progress" => event
                .pointer("/response/output")
                .is_some_and(|items| !items.as_array().is_some_and(Vec::is_empty)),
            "response.output_item.added" | "response.output_item.done" => !matches!(
                event["item"]["type"].as_str(),
                Some("message" | "reasoning")
            ),
            "response.content_part.added" | "response.content_part.done" => !matches!(
                event["part"]["type"].as_str(),
                Some("output_text" | "reasoning_text")
            ),
            "response.completed"
            | "response.output_text.delta"
            | "response.output_text.done"
            | "response.reasoning_summary_part.added"
            | "response.reasoning_summary_part.done"
            | "response.reasoning_summary_text.delta"
            | "response.reasoning_summary_text.done"
            | "response.reasoning_text.delta"
            | "response.reasoning_text.done" => false,
            _ => true,
        };
        if non_text {
            first_non_text.get_or_insert(match last {
                "function_call_added" | "function_call_done" => "function_call",
                _ => last,
            });
            recovery = recovery.filter(|request| calls.observe(request, kind, &event));
        }
        output_started |= !matches!(
            kind,
            "response.created" | "response.in_progress" | "response.queued"
        );
        if event.get("error").is_some_and(|error| !error.is_null())
            || event
                .pointer("/response/error")
                .is_some_and(|error| !error.is_null())
            || event
                .pointer("/response/incomplete_details")
                .is_some_and(|details| !details.is_null())
        {
            bail!(FAILURE);
        }
        if event_name.is_some_and(|name| name != kind) {
            bail!(FAILURE);
        }
        if matches!(
            kind,
            "error" | "response.error" | "response.failed" | "response.incomplete"
        ) {
            bail!(FAILURE);
        }
        if let Some(id) = event.get("response_id") {
            if id.as_str() != created.as_deref() || created.is_none() {
                bail!(FAILURE);
            }
        }
        if kind == "response.created" {
            let id = event
                .pointer("/response/id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| anyhow!(FAILURE))?;
            if created.replace(id.to_owned()).is_some() {
                bail!(FAILURE);
            }
        } else {
            if created.is_none() {
                bail!(FAILURE);
            }
            if let Some(response) = event.get("response") {
                if response.get("id").and_then(Value::as_str) != created.as_deref() {
                    bail!(FAILURE);
                }
            }
        }
        if kind == "response.completed" {
            let response = event
                .get("response")
                .filter(|r| r.get("status").and_then(Value::as_str) == Some("completed"))
                .ok_or_else(|| anyhow!(FAILURE))?;
            completed = Some(response.clone());
        }
    }
    Ok(SseEvents {
        last,
        completed,
        done,
        first_non_text,
        interrupted_tools: recovery.is_some() && !calls.items.is_empty(),
    })
}

fn normalize(response: Value, request: &Value) -> Result<Value> {
    anyhow::ensure!(response["refusal"].is_null(), "provider declined this turn");
    let output = response
        .get("output")
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow!(FAILURE))?;
    let allowed: HashSet<_> = request
        .get("tools")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|n| n.get("tools").and_then(Value::as_array))
        .flatten()
        .filter_map(|t| t.get("name").and_then(Value::as_str))
        .collect();
    let mut content = Vec::new();
    let mut calls = Vec::new();
    let mut ids = HashSet::new();
    let mut item_ids = HashSet::new();
    for item in output {
        if let Some(id) = item.get("id").and_then(Value::as_str) {
            if id.is_empty() || !item_ids.insert(id) {
                bail!(FAILURE);
            }
        }
        match item.get("type").and_then(Value::as_str) {
            Some("message") => {
                if item.get("status").is_some_and(|s| s != "completed")
                    || item.get("role").is_some_and(|r| r != "assistant")
                {
                    bail!(FAILURE);
                }
                for part in item
                    .get("content")
                    .and_then(Value::as_array)
                    .ok_or_else(|| anyhow!(FAILURE))?
                {
                    match part.get("type").and_then(Value::as_str) {
                        Some("output_text") => content.push(
                            part.get("text")
                                .and_then(Value::as_str)
                                .ok_or_else(|| anyhow!(FAILURE))?,
                        ),
                        Some("refusal") => content.push(
                            part.get("refusal")
                                .and_then(Value::as_str)
                                .ok_or_else(|| anyhow!(FAILURE))?,
                        ),
                        _ => bail!(FAILURE),
                    }
                }
            }
            Some("function_call") => {
                let name = item
                    .get("name")
                    .and_then(Value::as_str)
                    .ok_or_else(|| anyhow!(FAILURE))?;
                let id = item
                    .get("call_id")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| anyhow!(FAILURE))?;
                let arguments = item
                    .get("arguments")
                    .and_then(Value::as_str)
                    .ok_or_else(|| anyhow!(FAILURE))?;
                if item.get("status").and_then(Value::as_str) != Some("completed")
                    || item.get("namespace").is_some_and(|n| n != "i")
                    || !allowed.contains(name)
                    || !ids.insert(id)
                    || !serde_json::from_str::<Value>(arguments)
                        .map_err(|_| anyhow!(FAILURE))?
                        .is_object()
                {
                    bail!("ChatGPT returned an invalid local tool call");
                }
                calls.push(json!({"id":id,"type":"function","function":{"name":name,"arguments":arguments}}));
            }
            Some("reasoning") => {}
            Some(kind) if time_item(kind) => {}
            _ => bail!("ChatGPT returned an unsupported output item"),
        }
    }
    let usage = &response["usage"];
    let mut tokens = json!({});
    for (from, to) in [
        ("input_tokens", "prompt_tokens"),
        ("output_tokens", "completion_tokens"),
        ("total_tokens", "total_tokens"),
    ] {
        if let Some(count) = usage[from].as_u64() {
            tokens[to] = json!(count);
        }
    }
    if let Some(count) = usage["input_tokens_details"]["cached_tokens"].as_u64() {
        tokens["prompt_tokens_details"] = json!({"cached_tokens":count});
    }
    if let Some(count) = usage["input_tokens_details"]["image_tokens"].as_u64() {
        tokens["prompt_tokens_details"]["image_tokens"] = json!(count);
    }
    Ok(
        json!({"id":response.get("id"),"object":"chat.completion","model":request.get("model"),"choices":[{"index":0,"finish_reason":if calls.is_empty() {"stop"} else {"tool_calls"},"message":{"role":"assistant","content":content.join("\n"),"tool_calls":calls,"_responses_output":output}}],"usage":tokens}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn temporary_rejection_requires_complete_unambiguous_http_error() {
        use tokio::{
            io::{AsyncReadExt, AsyncWriteExt},
            net::TcpListener,
        };
        let refusal = r#"{"error":{"code":"subscription_sharing_user_unavailable","type":"private-type","message":"private-text","param":null}}"#;
        let rate = r#"{"error":{"code":"rate_limit_exceeded"}}"#;
        let huge = "x".repeat(16385);
        for (status, body, header, truncated, expected) in [
            (
                503,
                refusal,
                "",
                false,
                Some(("subscription_sharing_user_unavailable", 0)),
            ),
            (
                429,
                rate,
                "Retry-After: 300\r\n",
                false,
                Some(("rate_limit_exceeded", 300)),
            ),
            (502, refusal, "", false, None),
            (504, refusal, "", false, None),
            (401, refusal, "", false, None),
            (403, refusal, "", false, None),
            (503, rate, "", false, None),
            (429, refusal, "", false, None),
            (503, refusal, "", true, None),
            (503, refusal, "Retry-After: 301\r\n", false, None),
            (503, refusal, "Retry-After: bad\r\n", false, None),
            (
                503,
                refusal,
                "Retry-After: 2\r\nRetry-After: 3\r\n",
                false,
                None,
            ),
            (503, &huge, "", false, None),
            (503, "gateway error", "", false, None),
            (
                429,
                r#"{"error":{"code":"insufficient_quota"}}"#,
                "",
                false,
                None,
            ),
            (
                429,
                r#"{"error":{"code":"rate_limit_exceeded"},"usage":{}}"#,
                "",
                false,
                None,
            ),
            (
                429,
                r#"{"error":{"code":"rate_limit_exceeded","code":"rate_limit_exceeded"}}"#,
                "",
                false,
                None,
            ),
        ] {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let wire = format!(
                "HTTP/1.1 {status} refused\r\n{header}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len() + usize::from(truncated)
            );
            let server = tokio::spawn(async move {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut request = Vec::new();
                while !request.ends_with(b"\r\n\r\n") {
                    request.push(socket.read_u8().await.unwrap());
                }
                socket.write_all(wire.as_bytes()).await.unwrap();
            });
            let response = reqwest::Client::builder()
                .no_proxy()
                .build()
                .unwrap()
                .post(format!("http://{address}/"))
                .send()
                .await
                .unwrap();
            let error = rejected_response(response, false).await;
            server.await.unwrap();
            assert_eq!(worker_diagnostic_phase(&error), Some("http_rejection"));
            assert_eq!(retryable_connection_kind(&error), expected.map(|v| v.0));
            assert_eq!(retry_after_seconds(&error), expected.map(|v| v.1));
            assert!(worker_diagnostic(&error).contains(&format!("HTTP {status}")));
            assert!(!worker_diagnostic(&error).contains("private-"));
            assert!(!error.to_string().contains("private-"));
        }
    }

    #[tokio::test]
    async fn missing_mime_disconnect_recovers_only_verified_native_text() {
        let request = prepare(json!({"model":"fixture","input":[]})).unwrap();
        let bytes = completed_stream(&native_text()).unwrap();
        let response = |data: Vec<u8>| {
            let stream = futures_util::stream::iter([
                Ok(data),
                Err(io::Error::new(io::ErrorKind::UnexpectedEof, "PRIVATE")),
            ]);
            reqwest::Response::from(hyper::Response::new(reqwest::Body::wrap_stream(stream)))
        };
        let res = response(bytes.clone());
        assert_eq!(content_type(&res), "missing");
        let reply = read_complete(res, &request, "missing").await.unwrap().0;
        assert_eq!(reply, parse_sse(&bytes, &request).unwrap());
        let partial = b"data: {\"type\":\"response.created\",\"response\":{\"id\":\"PRIVATE\"}}\n\ndata: PRIVATE";
        let err = read_complete(response(partial.to_vec()), &request, "missing")
            .await
            .unwrap_err();
        assert_eq!(
            retryable_connection_kind(&err),
            Some("response_body_interrupted")
        );
        let diagnostic = worker_diagnostic(&err);
        assert!(diagnostic.contains("last_event=created"));
        assert!(diagnostic.contains("io=UnexpectedEof"), "{diagnostic}");
        assert!(diagnostic.contains("http=HTTP/1.1"));
        assert!(!diagnostic.contains("PRIVATE"));
    }

    #[tokio::test]
    async fn disconnected_body_keeps_complete_provider_errors_even_with_a_partial_tail() {
        let request = prepare(json!({"model":"fixture","input":[]})).unwrap();
        for mime in ["text/event-stream", "missing"] {
            for tail in ["", "data: PRIVATE", "data: [DON"] {
                let event = json!({"type":"error","error":{"code":"validation_error",
                    "message":"No tool output found for function call PRIVATE"}});
                let prefix = format!("data: {event}\r\n\r\n{tail}");
                let stream = futures_util::stream::iter([
                    Ok(prefix),
                    Err(io::Error::new(io::ErrorKind::UnexpectedEof, "PRIVATE")),
                ]);
                let response = reqwest::Response::from(hyper::Response::new(
                    reqwest::Body::wrap_stream(stream),
                ));
                let error = read_complete(response, &request, mime).await.unwrap_err();
                let frame = crate::cli::error_reply(json!(3), error);
                assert_eq!(frame["diagnostic_phase"], "response_stream_error");
                assert!(frame.get("error_kind").is_none());
                assert!(frame.get("history_rejection").is_none());
                assert!(!frame.to_string().contains("PRIVATE"));
            }
        }
    }

    #[tokio::test]
    async fn truncated_success_body_is_uncertain_transport_not_safe_to_replay() {
        use tokio::{
            io::{AsyncReadExt, AsyncWriteExt},
            net::TcpListener,
        };
        let body = prepare(json!({"model":"test","input":[]})).unwrap();
        let mut completed = stream(json!([{"type":"message","status":"completed",
            "content":[{"type":"output_text","text":"kept"}]}]));
        completed.extend_from_slice(b"data: [DONE]\n\n");
        let completed = String::from_utf8(completed).unwrap();
        let native = String::from_utf8(completed_stream(&native_text()).unwrap()).unwrap();
        for (prefix, expected) in [
            ("", "response_body"),
            ("data: partial-private-response", "response_body"),
            (
                "data: {\"type\":\"response.failed\"}\n\n",
                "response_stream_error",
            ),
            (completed.as_str(), "success"),
            (native.as_str(), "success"),
        ] {
            let wire = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: 4096\r\nContent-Type: text/event-stream\r\n\r\n{prefix}"
            );
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let server = tokio::spawn(async move {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut request = Vec::new();
                while !request.ends_with(b"\r\n\r\n") {
                    request.push(socket.read_u8().await.unwrap());
                }
                socket.write_all(wire.as_bytes()).await.unwrap();
                socket.shutdown().await.unwrap();
            });
            let response = reqwest::Client::builder()
                .no_proxy()
                .timeout(Duration::from_secs(3))
                .build()
                .unwrap()
                .post(format!("http://{address}/"))
                .send()
                .await
                .unwrap();
            assert!(response.status().is_success());
            let result = read_complete(response, &body, "text/event-stream").await;
            server.await.unwrap();
            if expected == "success" {
                let (reply, _) = result.unwrap();
                assert_eq!(reply, parse_sse(prefix.as_bytes(), &body).unwrap());
                continue;
            }
            let error = result.unwrap_err().context("private-response");
            let frame = crate::cli::error_reply(json!(1), error);
            assert_eq!(frame["diagnostic_phase"], expected);
            assert!(frame["error"].as_str().unwrap().contains("body_error="));
            assert!(frame["error"].as_str().unwrap().contains("elapsed_ms="));
            assert!(!frame.to_string().contains("private-response"));
            if expected == "response_stream_error" {
                assert!(frame.get("error_kind").is_none());
            } else {
                assert_eq!(frame["error_kind"], "response_body_interrupted");
                assert!(frame["error"]
                    .as_str()
                    .unwrap()
                    .contains(&format!("bytes={}", prefix.len())));
            }
        }
    }

    #[tokio::test]
    async fn only_timeout_during_connection_is_marked_for_retry() {
        use tokio::{io::AsyncReadExt, net::TcpListener};

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut tls, _) = listener.accept().await.unwrap();
            assert_eq!(tls.read_u8().await.unwrap(), 0x16);
            let (mut http, _) = listener.accept().await.unwrap();
            assert_eq!(http.read_u8().await.unwrap(), b'P');
            std::future::pending::<()>().await;
        });
        let client = reqwest::Client::builder()
            .no_proxy()
            .connect_timeout(Duration::from_millis(200))
            .build()
            .unwrap();
        let connect_error = client
            .post(format!("https://{address}/"))
            .send()
            .await
            .unwrap_err();
        assert_eq!(
            retryable_connection_kind(&connection_diagnostic(connect_error)),
            Some("connect_timeout")
        );

        let headers_error = client
            .post(format!("http://{address}/"))
            .timeout(Duration::from_millis(200))
            .send()
            .await
            .unwrap_err();
        assert!(headers_error.is_timeout());
        let error = connection_diagnostic(headers_error).context("PRIVATE");
        let reply = crate::cli::error_reply(json!(2), error);
        assert_eq!(reply["error_kind"], "response_transport_uncertain");
        assert_eq!(reply["diagnostic_phase"], "response_transport");
        assert!(reply["error"]
            .as_str()
            .unwrap()
            .contains("may have been submitted"));
        assert!(!reply.to_string().contains("PRIVATE"));
        assert!(reply.get("data").is_none());
        server.abort();
    }
    #[tokio::test]
    async fn dropped_tls_tunnel_retries_but_an_invalid_tls_reply_does_not() {
        use tokio::{
            io::{AsyncReadExt, AsyncWriteExt},
            net::TcpListener,
        };

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            for invalid in [false, true] {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut connect = Vec::new();
                while !connect.ends_with(b"\r\n\r\n") {
                    connect.push(socket.read_u8().await.unwrap());
                }
                assert!(connect.starts_with(b"CONNECT fixture.invalid:443 "));
                socket
                    .write_all(b"HTTP/1.1 200 Connection established\r\n\r\n")
                    .await
                    .unwrap();
                let mut header = [0u8; 5];
                socket.read_exact(&mut header).await.unwrap();
                assert_eq!(header[0], 0x16);
                let length = u16::from_be_bytes([header[3], header[4]]) as usize;
                socket.read_exact(&mut vec![0u8; length]).await.unwrap();
                if invalid {
                    socket.write_all(b"not a TLS record").await.unwrap();
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
                socket.shutdown().await.unwrap();
            }
        });
        let proxy = reqwest::Proxy::all(format!("http://{address}")).unwrap();
        let client = reqwest::Client::builder()
            .proxy(proxy)
            .timeout(Duration::from_secs(2))
            .build()
            .unwrap();
        for expected in [Some("connect_interrupted"), None] {
            let failure = client
                .post("https://fixture.invalid")
                .send()
                .await
                .unwrap_err();
            let debug = format!("{failure:?}");
            assert_eq!(
                retryable_connection_kind(&connection_diagnostic(failure)),
                expected,
                "{debug}"
            );
        }
        server.await.unwrap();
    }
    #[test]
    fn normalized_usage_preserves_cached_tokens_without_synthesizing_zeros() {
        let body = prepare(json!({"model":"test","input":[]})).unwrap();
        let mut response = json!({"id":"r1","object":"response","status":"completed","output":[]});
        assert_eq!(
            normalize(response.clone(), &body).unwrap()["usage"],
            json!({})
        );
        response["usage"] =
            json!({"input_tokens":10,"input_tokens_details":{"cached_tokens":0},"output_tokens":2});
        assert_eq!(
            normalize(response, &body).unwrap()["usage"],
            json!({"prompt_tokens":10,"prompt_tokens_details":{"cached_tokens":0},"completion_tokens":2})
        );
    }
    #[test]
    fn json_conversion_preserves_output_items_and_emits_the_full_browser_lifecycle() {
        let response = json!({"id":"r1","object":"response","status":"completed","output":[
            {"id":"rs1","type":"reasoning","summary":[{"type":"summary_text","text":"Plan"}],"encrypted_content":"OPAQUE"},
            {"id":"m1","type":"message","role":"assistant","status":"completed","content":[{"type":"output_text","text":"OK"}]},
            {"id":"f1","type":"function_call","call_id":"c1","name":"read","arguments":"{}","status":"completed"}
        ],"usage":{"input_tokens":1,"output_tokens":2}});
        let stream = completed_stream(&response).unwrap();
        let events: Vec<Value> = std::str::from_utf8(&stream)
            .unwrap()
            .lines()
            .filter_map(|line| line.strip_prefix("data: "))
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(events.first().unwrap()["type"], "response.created");
        assert_eq!(events.last().unwrap()["response"], response);
        for (index, item) in response["output"].as_array().unwrap().iter().enumerate() {
            let items: Vec<_> = events
                .iter()
                .filter(|event| {
                    event["type"] == "response.output_item.done" && event["output_index"] == index
                })
                .collect();
            assert_eq!(items.len(), 1);
            assert_eq!(items[0]["item"], *item);
        }
        let request = prepare(json!({"model":"fixture","input":[],"tools":[{"type":"function","name":"read","parameters":{"type":"object"}}]})).unwrap();
        assert!(parse_sse(&stream, &request).is_ok());
        let mut bad = response.clone();
        bad["output"][1].as_object_mut().unwrap().remove("id");
        assert!(completed_stream(&bad).is_err());
    }
    #[test]
    fn completed_json_responses_are_accepted_but_errors_and_incomplete_tools_are_not() {
        let request = prepare(json!({"model":"fixture","input":[]})).unwrap();
        let response = json!({"object":"response","id":"r1","status":"completed","output":[{"type":"message","role":"assistant","content":[{"type":"output_text","text":"OK"}]}]});
        let result = parse_json(&serde_json::to_vec(&response).unwrap(), &request).unwrap();
        assert_eq!(result["choices"][0]["message"]["content"], "OK");
        for bad in [
            json!({"choices":[{"message":{"content":"fake chat completion"}}]}),
            json!({"object":"response","id":"r1","status":"incomplete","output":[]}),
            json!({"object":"response","id":"r1","status":"completed","output":[{"type":"function_call","name":"unrequested","call_id":"c1","arguments":"{}"}]}),
            json!({"error":{"code":"model_not_found","message":"PRIVATE_PROMPT"}}),
        ] {
            let error = parse_json(&serde_json::to_vec(&bad).unwrap(), &request).unwrap_err();
            assert!(!worker_diagnostic(&error).contains("PRIVATE_PROMPT"));
        }
    }
    #[test]
    fn only_a_structured_context_http_rejection_is_recoverable() {
        let body = json!({"error":{"code":"context_length_exceeded","message":"PRIVATE"}});
        for status in [400, 422] {
            let error = anyhow::Error::new(http_diagnostic(status, None, Some(&body)));
            assert!(worker_context_rejection(&error));
            assert!(!worker_diagnostic(&error).contains("PRIVATE"));
        }
        for status in [200, 413, 429, 503] {
            assert!(!worker_context_rejection(
                &http_diagnostic(status, None, Some(&body)).into()
            ));
        }
        let vague = json!({"error":{"message":"prompt is too long; context_length_exceeded"}});
        assert!(!worker_context_rejection(
            &http_diagnostic(400, None, Some(&vague)).into()
        ));
    }

    #[test]
    fn detail_only_errors_do_not_invent_history_failures_or_expose_text() {
        for (detail, label) in [
            (json!("PRIVATE"), "cause not identified"),
            (
                json!("Unsupported parameter: reasoning.experimental.persistent PRIVATE"),
                "detail_hint=persistent",
            ),
            (
                json!("Unsupported tool type: clock PRIVATE"),
                "detail_hint=clock",
            ),
            (
                json!("Unsupported reasoning parameter PRIVATE"),
                "detail_hint=reasoning",
            ),
            (
                json!({"message":"invalid image PRIVATE"}),
                "detail_hint=image",
            ),
            (
                json!({"param":"reasoning.experimental","message":"PRIVATE"}),
                "detail_hint=persistent",
            ),
            (
                json!([{"loc":["body","tools",1,"type"],"msg":"PRIVATE"}]),
                "detail_hint=tools",
            ),
            (
                json!([{"loc":["body","reasoning","experimental","persistent","deadline"],"input":"PRIVATE"}]),
                "detail_hint=persistent",
            ),
            (
                json!([{"loc":["body","input",1],"input":"PRIVATE"}]),
                "detail_hint=input",
            ),
            (json!({"unexpected":"PRIVATE"}), "cause not identified"),
        ] {
            let error = http_diagnostic(400, None, Some(&json!({"detail":detail})));
            let frame = crate::cli::error_reply(json!(1), error.into());
            assert!(frame["error"].as_str().unwrap().contains(label), "{frame}");
            assert_eq!(frame["diagnostic_phase"], "http_rejection");
            assert!(frame.get("history_detail").is_none(), "{frame}");
            assert!(frame.get("history_rejection").is_none());
            assert!(frame.get("error_kind").is_none());
            assert!(!frame.to_string().contains("PRIVATE"));
        }
        for detail in [
            "No tool output found for function call PRIVATE",
            "invalid type in input[2].content PRIVATE",
            "invalid encrypted content PRIVATE",
        ] {
            let error = http_diagnostic(400, None, Some(&json!({"detail":detail})));
            assert!(error.history.is_some());
            assert!(!error.to_string().contains("PRIVATE"));
        }
    }

    #[test]
    fn rejection_separates_absent_and_unknown_fields_without_echoing_input() {
        for (error, expected) in [
            (
                json!({"type":"invalid_request_error","param":null}),
                "code=absent; param=absent; type=invalid_request_error",
            ),
            (
                json!({"code":"PRIVATE","param":"input[9].PRIVATE"}),
                "code=unrecognized; param=input[*]",
            ),
            (json!({"param":"tools.3.PRIVATE"}), "parameter schemas"),
            (
                json!({"code":"invalid_encrypted_content"}),
                "encrypted response history",
            ),
            (
                json!({"message":"PRIVATE context_length_exceeded"}),
                "cause not identified",
            ),
        ] {
            let diagnostic = http_diagnostic(400, None, Some(&json!({"error":error})));
            assert!(diagnostic.to_string().contains(expected));
            assert!(!diagnostic.to_string().contains("PRIVATE"));
            assert!(!worker_context_rejection(&diagnostic.into()));
        }
    }

    #[test]
    fn context_error_frame_is_not_a_temporary_refusal() {
        let error = http_diagnostic(
            400,
            None,
            Some(&json!({"error":{"code":"context_length_exceeded"}})),
        );
        let reply = crate::cli::error_reply(json!(1), error.into());
        assert_eq!(reply["error_kind"], "context_length_exceeded");
        assert!(reply.get("retry_after_seconds").is_none());
    }

    #[test]
    fn repair_signal_requires_explicit_validation_before_output() {
        use i_context_budget::rejection::Rejection;
        let body = prepare(json!({"model":"fixture","input":[]})).unwrap();
        let err = json!({"type":"error","error":{"code":"validation_error","message":"No tool output found for function call PRIVATE_TOKEN"}});
        let created = json!({"type":"response.created","response":{"id":"r1"}});
        let started = json!({"type":"response.output_item.added","output_index":0,"item":{"id":"tool","type":"function_call"}});
        for (middle, expected) in [
            (String::new(), Some(Rejection::Transcript)),
            (format!("data: {started}\n\n"), None),
        ] {
            let raw = format!("data: {created}\n\n{middle}data: {err}\n\n");
            let error = parse_sse(raw.as_bytes(), &body).unwrap_err();
            assert_eq!(worker_history_rejection(&error).map(|d| d.kind), expected);
            assert!(!worker_diagnostic(&error).contains("PRIVATE_TOKEN"));
            let reply = crate::cli::error_reply(json!(2), error);
            assert_eq!(reply.get("history_detail").is_some(), expected.is_some());
            assert!(!reply.to_string().contains("PRIVATE_TOKEN"));
        }
        let fields = json!({"error":{"param":"reasoning.effort","message":"invalid"}});
        assert!(http_diagnostic(400, None, Some(&fields)).history.is_none());
    }

    #[test]
    fn worker_reports_only_typed_safe_diagnostics_and_never_response_secrets() {
        let body = json!({"error":{"code":"subscription_sharing_unsupported_capability","param":"reasoning.effort","message":"PRIVATE_TOKEN_AND_PROMPT"}});
        let error = http_diagnostic(400, Some("req_fixture"), Some(&body));
        let error = anyhow::Error::new(error).context("untrusted PRIVATE_TOKEN_AND_PROMPT");
        let displayed = worker_diagnostic(&error);
        assert_eq!(worker_diagnostic_phase(&error), Some("http_rejection"));
        assert_eq!(retryable_connection_kind(&error), None);
        assert!(
            displayed.contains("HTTP 400")
                && displayed.contains("subscription_sharing_unsupported_capability")
        );
        assert!(displayed.contains("reasoning.effort") && displayed.contains("req_fixture"));
        assert!(!displayed.contains("PRIVATE_TOKEN_AND_PROMPT"));
        let error = http_diagnostic(
            403,
            Some("PRIVATE_TOKEN"),
            Some(&json!({"detail":"PRIVATE_TOKEN"})),
        );
        let displayed = error.to_string();
        assert!(displayed.contains("HTTP 403") && displayed.contains("detail"));
        assert!(!displayed.contains("PRIVATE_TOKEN"));
        assert!(!worker_diagnostic(&anyhow!("PRIVATE_TOKEN")).contains("PRIVATE_TOKEN"));
        let body = json!({"error":{"code":"PRIVATE_TOKEN","param":"PRIVATE_TOKEN"}});
        assert!(!http_diagnostic(400, None, Some(&body))
            .to_string()
            .contains("PRIVATE_TOKEN"));
    }
    #[test]
    fn failed_and_incomplete_stream_events_keep_only_safe_metadata() {
        let body = prepare(json!({"model":"fixture","input":[]})).unwrap();
        for (kind, error, reason) in [
            (
                "response.failed",
                json!({"code":"model_not_found","message":"PRIVATE_PROMPT"}),
                Value::Null,
            ),
            (
                "response.incomplete",
                Value::Null,
                json!({"reason":"max_output_tokens","message":"PRIVATE_PROMPT"}),
            ),
        ] {
            let bytes = format!(
                "data: {}\n\ndata: {}\n\n",
                json!({"type":"response.created","response":{"id":"r1"}}),
                json!({"type":kind,"response":{"id":"r1","error":error,"incomplete_details":reason}})
            );
            let error = parse_sse(bytes.as_bytes(), &body).unwrap_err();
            let text = worker_diagnostic(&error);
            assert!(
                text.contains(kind) && !text.contains("PRIVATE_PROMPT"),
                "{text}"
            );
            assert!(text.contains("model_not_found") || text.contains("max_output_tokens"));
        }
    }
    use serde_json::json;

    #[test]
    fn multiple_output_parts_normalize_with_newlines() {
        let output = json!([{"type":"message","status":"completed","role":"assistant","content":[{"type":"output_text","text":"first"},{"type":"refusal","refusal":"second"}]},{"type":"message","status":"completed","role":"assistant","content":[{"type":"output_text","text":"third"}]}]);
        let response =
            normalize(json!({"id":"r","output":output}), &json!({"model":"test"})).unwrap();
        assert_eq!(
            response["choices"][0]["message"]["content"],
            "first\nsecond\nthird"
        );
    }

    #[test]
    fn prepares_plan_request_and_preserves_encrypted_reasoning() {
        let prepared = prepare(json!({"model":"test", "store":true,"stream":false,"temperature":1,"max_output_tokens":10,"previous_response_id":"old", "input":[{"type":"message","role":"system","content":"rules"},{"type":"reasoning","encrypted_content":"opaque"},{"type":"function_call","name":"read","call_id":"call1","arguments":"{}"}],"tools":[{"type":"function","name":"read","parameters":{"type":"object"}}]})).unwrap();
        assert_eq!(prepared["store"], false);
        assert_eq!(prepared["stream"], true);
        assert!(prepared.get("temperature").is_none());
        assert!(prepared.get("max_output_tokens").is_none());
        assert!(prepared.get("previous_response_id").is_none());
        assert_eq!(prepared["input"][0]["role"], "developer");
        assert_eq!(prepared["input"][1]["encrypted_content"], "opaque");
        assert_eq!(prepared["input"][2]["namespace"], "i");
        assert_eq!(prepared["tools"][0]["type"], "namespace");
        assert_eq!(prepared["tools"][0]["tools"][0]["name"], "read");
    }

    #[test]
    fn rejects_untrusted_tools_and_bad_inputs() {
        for tools in [
            json!([{"type":"web_search"}]),
            json!([{"type":"mcp","server_url":"https://other.invalid"}]),
            json!([{"type":"namespace","name":"other","tools":[]}]),
            json!([{"type":"function","name":"read"},{"type":"function","name":"read"}]),
        ] {
            assert!(prepare(json!({"model":"test","input":[],"tools":tools})).is_err());
        }
        for value in [
            json!({"model":" ","input":[]}),
            json!({"model":"test","input":"text"}),
            json!({"model":"test","input":[],"tool_choice":{"type":"function","name":"missing"}}),
            json!({"model":"test","input":[{"type":"function_call","namespace":"other","name":"read"}]}),
        ] {
            assert!(prepare(value).is_err());
        }
    }

    fn stream(output: serde_json::Value) -> Vec<u8> {
        format!("event: response.created\ndata: {}\n\nevent: response.completed\ndata: {}\n\n", json!({"type":"response.created","response":{"id":"resp1","status":"in_progress"}}), json!({"type":"response.completed","response":{"id":"resp1","status":"completed","output":output,"usage":{"input_tokens":2,"output_tokens":3,"total_tokens":5}}})).into_bytes()
    }

    fn native_text() -> Value {
        json!({"object":"response","id":"resp1","status":"completed","output":[
            {"type":"reasoning","id":"rs1","summary":[],"encrypted_content":"opaque"},
            {"type":"message","id":"m1","role":"assistant","status":"completed",
             "content":[{"type":"output_text","text":"final reply"}]}
        ],"usage":{"input_tokens":12,"output_tokens":3,"total_tokens":15,
            "input_tokens_details":{"cached_tokens":4}}})
    }

    #[test]
    fn persistent_is_not_a_wire_effort_and_clock_is_not_a_local_call() {
        let base = json!({"model":"gpt-6.3-astra","input":[],"reasoning":{"effort":"persistent"}});
        let body = prepare(base.clone()).unwrap();
        assert_eq!(body["tools"], json!([{"type":"clock"}]));
        assert!(body["reasoning"].get("effort").is_none());
        assert_eq!(
            body["reasoning"]["experimental"]["persistent"]["deadline"],
            "24h"
        );
        let mut native = native_text();
        let items = native["output"].as_array_mut().unwrap();
        items.insert(0, json!({"id":"cc","type":"clock_call","call_id":"t"}));
        items.insert(1,json!({"id":"co","type":"clock_call_output","call_id":"t","output":"2026-12-07T14:20:00Z"}));
        let stream = completed_stream(&native).unwrap();
        let reply = parse_sse(&stream, &body).unwrap();
        let msg = &reply["choices"][0]["message"];
        assert_eq!(msg["tool_calls"], json!([]));
        assert_eq!(msg["_responses_output"], native["output"]);
        assert!(completed_text_after_disconnect(&stream, &body, "missing").is_err());
        let mut ordinary = base.clone();
        ordinary["reasoning"]["effort"] = json!("high");
        let high = prepare(ordinary.clone()).unwrap();
        assert_eq!(high["reasoning"], ordinary["reasoning"]);
        assert!(high.get("tools").is_none());
        ordinary["tools"] = json!([{"type":"clock"}]);
        assert!(prepare(ordinary).is_err());
        for (key, value) in [
            ("model", json!("unsupported")),
            ("truncation", json!("auto")),
            ("multi_agent", json!(true)),
        ] {
            let mut bad = base.clone();
            bad[key] = value;
            assert!(prepare(bad).is_err(), "{key}");
        }
        let mut mixed = body.clone();
        mixed["reasoning"]["effort"] = json!("high");
        assert!(prepare(mixed).is_err());
        let mut bad = body;
        bad["reasoning"]["experimental"]["persistent"]["deadline"] = json!("48h");
        assert!(prepare(bad).is_err());
    }

    #[test]
    fn disconnected_native_responses_accepts_only_the_whole_terminal_event() {
        let body = prepare(json!({"model":"fixture","input":[]})).unwrap();
        let bytes = completed_stream(&native_text()).unwrap();
        let recover =
            |data: &[u8]| completed_text_after_disconnect(data, &body, "text/event-stream");
        for cut in 0..bytes.len() {
            assert!(recover(&bytes[..cut]).is_err(), "cut at {cut}");
        }
        let clean = parse_sse(&bytes, &body).unwrap();
        assert_eq!(recover(&bytes).unwrap(), clean);
        assert_eq!(clean["usage"]["prompt_tokens_details"]["cached_tokens"], 4);
        let crlf = String::from_utf8(bytes.clone())
            .unwrap()
            .replace('\n', "\r\n");
        assert_eq!(recover(crlf.as_bytes()).unwrap(), clean);
        for tail in [
            "data: [DON",
            "data: {\"type\":\"error\"}\n\n",
            "data: {}\n\n",
        ] {
            assert!(recover(&[bytes.as_slice(), tail.as_bytes()].concat()).is_err());
        }
        assert!(completed_text_after_disconnect(&bytes, &body, "application/json").is_err());
        assert_eq!(
            completed_text_after_disconnect(&bytes, &body, "missing").unwrap(),
            clean
        );
        for cut in 0..bytes.len() {
            assert!(completed_text_after_disconnect(&bytes[..cut], &body, "missing").is_err());
        }
        for (tail, reason) in [
            ("data: [DON", "partial_tail"),
            ("data: private\n\n", "invalid_sse"),
        ] {
            let err = completed_text_after_disconnect(
                &[bytes.as_slice(), tail.as_bytes()].concat(),
                &body,
                "missing",
            )
            .unwrap_err();
            let diagnostic = worker_diagnostic(&err);
            assert!(diagnostic.contains(reason), "{diagnostic}");
            assert!(!diagnostic.contains("private"));
            assert_eq!(retryable_connection_kind(&err), None);
        }
    }

    #[test]
    fn disconnected_terminal_with_invalid_output_is_not_a_retry_signal() {
        let request = prepare(json!({"model":"fixture","input":[]})).unwrap();
        let created = json!({"type":"response.created","response":{"id":"resp1"}});
        for (field, value) in [
            ("/id", json!("mismatch")),
            ("/object", json!("other")),
            ("/status", json!("incomplete")),
            ("/usage", Value::Null),
            ("/usage/input_tokens", json!("12")),
            ("/usage/output_tokens", json!(-1)),
            ("/output/0/id", json!("m1")),
            ("/output/1/id", Value::Null),
            ("/output/1/role", json!("user")),
            ("/output/1/status", json!("in_progress")),
            ("/output/1/content/0/text", json!(" \n ")),
            ("/output/1/content/0/text", Value::Null),
            ("/output/1/content/0/type", json!("refusal")),
        ] {
            let mut response = native_text();
            *response.pointer_mut(field).unwrap() = value;
            let terminal = json!({"type":"response.completed","response":response});
            let raw = format!("data: {created}\n\ndata: {terminal}\n\ndata: [DONE]\n\n");
            let error =
                completed_text_after_disconnect(raw.as_bytes(), &request, "text/event-stream")
                    .unwrap_err();
            let reply = crate::cli::error_reply(json!(1), error);
            assert_eq!(reply["diagnostic_phase"], "response_body", "{field}");
            assert!(reply.get("error_kind").is_none());
            assert!(reply.get("data").is_none());
            assert!(reply["error"]
                .as_str()
                .unwrap()
                .contains(&format!("bytes={}", raw.len())));
            assert!(!reply.to_string().contains("opaque"));
        }
    }

    #[test]
    fn tool_stream_retry_requires_matched_local_call_and_clean_frame_boundary() {
        let request =
            prepare(json!({"model":"test","input":[],"tools":[{"type":"function","name":"read"}]}))
                .unwrap();
        let created = json!({"type":"response.created","response":{"id":"r"}});
        let added = json!({"type":"response.output_item.added","item":{"id":"f","call_id":"c","type":"function_call","status":"in_progress","name":"read"}});
        let delta = json!({"type":"response.function_call_arguments.delta","item_id":"f","delta":"PRIVATE"});
        let check = |events: Vec<Value>, tail: &str| {
            let mut stream = events
                .iter()
                .map(|e| format!("data: {e}\n\n"))
                .collect::<String>();
            stream.push_str(tail);
            let err = completed_text_after_disconnect(stream.as_bytes(), &request, "missing")
                .unwrap_err();
            let frame = crate::cli::error_reply(json!(1), err);
            assert!(frame.get("data").is_none() && frame.get("history_rejection").is_none());
            assert!(!frame.to_string().contains("PRIVATE"));
            frame["error_kind"].clone()
        };
        let arguments = json!({"type":"response.function_call_arguments.done","item_id":"f","name":"read","arguments":"{}"});
        let done = json!({"type":"response.output_item.done","item":{"id":"f","call_id":"c","type":"function_call","status":"completed","name":"read","arguments":"{}"}});
        let mut second = added.clone();
        second["item"]["id"] = json!("f2");
        assert_eq!(
            check(vec![created.clone(), added.clone(), second.clone()], ""),
            Value::Null
        );
        second["item"]["call_id"] = json!("c2");
        for batch in [
            vec![
                created.clone(),
                added.clone(),
                second.clone(),
                delta.clone(),
                arguments.clone(),
                done.clone(),
            ],
            vec![created.clone(), added.clone(), done.clone(), second],
        ] {
            assert_eq!(check(batch, ""), "function_arguments_interrupted");
        }
        let mut wrong = done.clone();
        wrong["item"]["call_id"] = json!("another");
        for invalid in [
            vec![created.clone(), done.clone()],
            vec![created.clone(), added.clone(), wrong],
            vec![
                created.clone(),
                added.clone(),
                arguments.clone(),
                delta.clone(),
            ],
            vec![created.clone(), added.clone(), done.clone(), done.clone()],
            vec![
                created.clone(),
                added.clone(),
                done,
                json!({"type":"response.completed","response":{"id":"r","status":"completed","output":[]}}),
            ],
        ] {
            assert_eq!(check(invalid, ""), Value::Null);
        }
        for (key, value) in [
            ("name", json!("other")),
            ("namespace", json!("other")),
            ("status", json!("completed")),
            ("id", Value::Null),
        ] {
            let mut wrong = added.clone();
            wrong["item"][key] = value;
            assert_eq!(
                check(vec![created.clone(), wrong, delta.clone()], ""),
                Value::Null
            );
        }
        for extra in [
            added.clone(),
            json!({"type":"response.function_call_arguments.done"}),
            json!({"type":"response.function_call_arguments.delta","item_id":"other","delta":"PRIVATE"}),
            json!({"type":"response.output_item.added","item":{"type":"unknown"}}),
        ] {
            assert_eq!(
                check(
                    vec![created.clone(), added.clone(), extra, delta.clone()],
                    ""
                ),
                Value::Null
            );
        }
        assert_eq!(
            check(
                vec![created.clone(), added.clone(), delta.clone()],
                "data: PRIV"
            ),
            Value::Null
        );
        let events = vec![
            created,
            json!({"type":"response.output_item.done","item":{"type":"clock_call_output"}}),
            added,
            delta.clone(),
            delta,
        ];
        assert_eq!(check(events.clone(), ""), "function_arguments_interrupted");
        assert_eq!(
            check(events, "data: {\"type\":\"response.failed\"}\n\n"),
            Value::Null
        );
    }

    #[test]
    fn interrupted_named_frames_do_not_override_terminal_checks() {
        let body = prepare(json!({"model":"fixture","input":[]})).unwrap();
        let mut bytes = completed_stream(&native_text()).unwrap();
        for (tail, kind) in [
            ("event: PRIVATE\n\n", "empty_named_event"),
            ("event: PRIVATE\ndata: [DONE]\n\n", "named_done"),
        ] {
            let end = bytes.len();
            bytes.extend_from_slice(tail.as_bytes());
            let error = completed_text_after_disconnect(&bytes, &body, "missing").unwrap_err();
            let diagnostic = worker_diagnostic(&error);
            assert!(diagnostic.contains(&format!("first_non_text={kind}")));
            assert!(diagnostic.contains("completed=true; tail_bytes=0"));
            assert!(!diagnostic.contains("PRIVATE"));
            assert_eq!(retryable_connection_kind(&error), None);
            bytes.truncate(end);
        }
    }

    #[test]
    fn interrupted_persistent_events_report_the_blocker_without_replay() {
        let body = prepare(
            json!({"model":"gpt-6.3-astra","input":[],"reasoning":{"effort":"persistent"}}),
        )
        .unwrap();
        for (event, first, last) in [
            (
                json!({"type":"response.output_item.added","item":{"type":"PRIVATE"}}),
                "unknown_item",
                "unknown_item",
            ),
            (
                json!({"type":"response.output_item.added","item":{"type":"clock_call"}}),
                "clock_call",
                "clock_call",
            ),
            (
                json!({"type":"response.output_item.done","item":{"type":"reasoning_deadline"}}),
                "reasoning_deadline",
                "reasoning_deadline",
            ),
            (
                json!({"type":"response.output_item.added","item":{"type":"function_call"}}),
                "function_call",
                "function_call_added",
            ),
            (
                json!({"type":"response.function_call_arguments.delta","delta":"PRIVATE"}),
                "function_arguments_delta",
                "function_arguments_delta",
            ),
            (
                json!({"type":"response.content_part.done","part":{"type":"refusal"}}),
                "refusal",
                "refusal",
            ),
            (json!({"type":"PRIVATE"}), "unknown_event", "unknown_event"),
        ] {
            let raw = format!(
                "data: {{\"type\":\"response.created\",\"response\":{{\"id\":\"r\"}}}}\n\ndata: {event}\n\n"
            );
            for (extra, end) in [
                ("", last),
                (
                    "data: {\"type\":\"response.reasoning_summary_text.delta\",\"delta\":\"PRIVATE\"}\n\n",
                    "reasoning_summary_delta",
                ),
            ] {
                let bytes = format!("{raw}{extra}data: PRIVATE");
                let error = completed_text_after_disconnect(bytes.as_bytes(), &body, "missing")
                    .unwrap_err();
                let diagnostic = worker_diagnostic(&error);
                assert!(
                    diagnostic.contains(&format!("first_non_text={first}")),
                    "{diagnostic}"
                );
                assert!(diagnostic.contains(&format!("last_event={end}")));
                assert!(diagnostic.contains("completed=false; tail_bytes=13"));
                assert!(!diagnostic.contains("PRIVATE"));
                assert_eq!(retryable_connection_kind(&error), None);
                assert!(worker_history_rejection(&error).is_none());
            }
        }
    }

    #[test]
    fn disconnected_text_never_masks_an_earlier_tool_or_a_refusal() {
        let body = prepare(json!({"model":"fixture","input":[]})).unwrap();
        let mut raw = String::from_utf8(completed_stream(&native_text()).unwrap()).unwrap();
        raw.push_str("data: [DONE]\n\n");
        for event in [
            json!({"type":"response.output_item.added","item":{"type":"function_call"}}),
            json!({"type":"response.function_call_arguments.delta","delta":"PRIVATE"}),
            json!({"type":"response.content_part.done","part":{"type":"refusal"}}),
            json!({"type":"response.in_progress","response":{"id":"resp1","output":[{"type":"function_call"}]}}),
            json!({"type":"response.output_text.delta","response_id":"other","delta":"PRIVATE"}),
        ] {
            let mixed = raw.replacen("\n\n", &format!("\n\ndata: {event}\n\n"), 1);
            let error =
                completed_text_after_disconnect(mixed.as_bytes(), &body, "text/event-stream")
                    .unwrap_err();
            assert_eq!(worker_diagnostic_phase(&error), Some("response_body"));
            assert_eq!(retryable_connection_kind(&error), None);
            assert_eq!(
                worker_recovery_hint(&error),
                (event["item"]["type"] == "function_call")
                    .then_some("tool_stream_after_completion")
            );
            assert!(!worker_diagnostic(&error).contains("PRIVATE"));
        }
        let mut refused = native_text();
        refused["output"][1]["content"] = json!([{"type":"refusal","refusal":"no"}]);
        let mut bytes = completed_stream(&refused).unwrap();
        bytes.extend_from_slice(b"data: [DONE]\n\n");
        assert!(completed_text_after_disconnect(&bytes, &body, "text/event-stream").is_err());
    }

    #[test]
    fn disconnected_legacy_body_requires_done_complete_text_and_no_calls() {
        let request =
            prepare(json!({"model":"test","input":[],"tools":[{"type":"function","name":"read"}]}))
                .unwrap();
        let recover =
            |bytes: &[u8]| completed_text_after_disconnect(bytes, &request, "text/event-stream");
        let text = json!({"type":"message","status":"completed","content":[{"type":"output_text","text":"ok"}]});
        let mut bytes = stream(json!([text.clone()]));
        bytes.extend_from_slice(b"data: [DONE]\n\n");
        for cut in 0..bytes.len() {
            assert!(recover(&bytes[..cut]).is_err());
        }
        assert_eq!(
            recover(&bytes).unwrap()["choices"][0]["message"]["content"],
            "ok"
        );
        assert!(completed_text_after_disconnect(&bytes, &request, "application/json").is_err());
        assert!(completed_text_after_disconnect(&bytes, &request, "missing").is_err());
        let call = json!({"type":"function_call","status":"completed","namespace":"i","name":"read","call_id":"c","arguments":"{}"});
        let mut tools = stream(json!([text, call]));
        tools.extend_from_slice(b"data: [DONE]\n\n");
        assert!(recover(&tools).is_err());
        bytes.extend_from_slice(b"data: {\"type\":\"error\"}\n\ndata: [DONE]\n\n");
        assert!(recover(&bytes).is_err());
    }

    #[test]
    fn completed_sse_normalizes_text_and_function_calls() {
        let body =
            prepare(json!({"model":"test","input":[],"tools":[{"type":"function","name":"read"}]}))
                .unwrap();
        let bytes = stream(
            json!([{"type":"message","status":"completed","content":[{"type":"output_text","text":"hello"}]},{"type":"function_call","status":"completed","namespace":"i","name":"read","id":"item1","call_id":"call1","arguments":"{\"path\":\"README.md\"}"}]),
        );
        let result = parse_sse(&bytes, &body).unwrap();
        assert_eq!(result["choices"][0]["message"]["content"], "hello");
        assert_eq!(result["choices"][0]["finish_reason"], "tool_calls");
        assert_eq!(
            result["choices"][0]["message"]["tool_calls"][0]["id"],
            "call1"
        );
        assert_eq!(result["usage"]["prompt_tokens"], 2);
    }

    #[test]
    fn declared_sse_failure_without_content_type_is_not_reported_as_decode_failure() {
        let body = prepare(json!({"model":"test","input":[]})).unwrap();
        let bytes=b"data: {\"type\":\"response.created\",\"response\":{\"id\":\"resp1\"}}\n\ndata: {\"type\":\"error\",\"error\":{\"code\":\"server_error\",\"message\":\"PRIVATE\",\"param\":\"PRIVATE\"}}\n\n";
        let error = decode_complete(bytes, &body, "missing").unwrap_err();
        assert_eq!(
            worker_diagnostic_phase(&error),
            Some("response_stream_error")
        );
        let text = worker_diagnostic(&error);
        assert!(
            text.contains("server_error")
                && text.contains("temporary service error")
                && text.contains("no automatic replay"),
            "{text}"
        );
        assert!(!text.contains("PRIVATE"), "{text}");
    }

    #[test]
    fn sse_rejects_failures_truncation_and_unsafe_tools() {
        let body =
            prepare(json!({"model":"test","input":[],"tools":[{"type":"function","name":"read"}]}))
                .unwrap();
        for bytes in [
            b"data: {\"type\":\"response.failed\"}\n\n".to_vec(),
            b"data: {\"type\":\"response.created\",\"response\":{\"id\":\"resp1\"}}\n\n".to_vec(),
            stream(
                json!([{"type":"function_call","status":"completed","name":"evil","call_id":"call1","arguments":"{}"}]),
            ),
            stream(
                json!([{"type":"function_call","status":"completed","name":"read","call_id":"call1","arguments":"[]"}]),
            ),
            stream(
                json!([{"type":"function_call","status":"in_progress","name":"read","call_id":"call1","arguments":"{}"}]),
            ),
        ] {
            assert!(parse_sse(&bytes, &body).is_err());
        }
        let good = stream(json!([]));
        let mut duplicate = good.clone();
        duplicate.extend_from_slice(&good);
        assert!(parse_sse(&duplicate, &body).is_err());
        let wrong_id = String::from_utf8(good.clone()).unwrap().replacen(
            "\"id\":\"resp1\",\"output\"",
            "\"id\":\"other\",\"output\"",
            1,
        );
        assert!(parse_sse(wrong_id.as_bytes(), &body).is_err());
        assert!(parse_sse(&good[..good.len() - 2], &body).is_err());
    }

    #[test]
    fn sse_preserves_reasoning_and_handles_crlf_multiline_frames() {
        let body = prepare(json!({"model":"test","input":[]})).unwrap();
        let bytes = stream(
            json!([{"type":"reasoning","id":"reason1","encrypted_content":"opaque"},{"type":"message","status":"completed","role":"assistant","content":[{"type":"output_text","text":"hello \u{1f30d}"}]}]),
        );
        let fixture = String::from_utf8(bytes).unwrap().replace("\n", "\r\n");
        let result = parse_sse(fixture.as_bytes(), &body).unwrap();
        assert_eq!(
            result["choices"][0]["message"]["_responses_output"][0]["encrypted_content"],
            "opaque"
        );
        assert_eq!(
            result["choices"][0]["message"]["content"],
            "hello \u{1f30d}"
        );
        let multiline = b": heartbeat\n\nevent: response.created\ndata: {\"type\":\"response.created\",\ndata: \"response\":{\"id\":\"r\"}}\n\nevent: response.completed\ndata: {\"type\":\"response.completed\",\ndata: \"response\":{\"id\":\"r\",\"status\":\"completed\",\"output\":[]}}\n\n";
        assert!(parse_sse(multiline, &body).is_ok());
    }

    #[test]
    fn sse_rejects_duplicate_call_ids_foreign_namespace_and_post_completion_errors() {
        let body =
            prepare(json!({"model":"test","input":[],"tools":[{"type":"function","name":"read"}]}))
                .unwrap();
        let call = json!({"type":"function_call","status":"completed","name":"read","namespace":"i","call_id":"c","arguments":"{}"});
        assert!(parse_sse(&stream(json!([call.clone(), call.clone()])), &body).is_err());
        let mut foreign = call;
        foreign["namespace"] = json!("foreign");
        assert!(parse_sse(&stream(json!([foreign])), &body).is_err());
        let mut late_error = stream(json!([]));
        late_error.extend_from_slice(
            b"data: {\"type\":\"error\",\"message\":\"secret server detail\"}\n\n",
        );
        let error = parse_sse(&late_error, &body).unwrap_err().to_string();
        assert!(!error.contains("secret server detail"));
        let missing_created = b"data: {\"type\":\"response.completed\",\"response\":{\"id\":\"r\",\"status\":\"completed\",\"output\":[]}}\n\n";
        assert!(parse_sse(missing_created, &body).is_err());
        for kind in ["response.failed", "response.incomplete", "error"] {
            assert!(parse_sse(
                format!("data: {{\"type\":\"{kind}\"}}\n\n").as_bytes(),
                &body
            )
            .is_err());
        }
    }

    #[test]
    fn prepare_is_idempotent_and_validates_selected_function() {
        let body = prepare(json!({"model":"test","input":[],"tools":[{"type":"function","name":"read","parameters":{"type":"object"}}],"tool_choice":{"type":"function","name":"read"}})).unwrap();
        assert_eq!(body["tool_choice"]["namespace"], "i");
        assert_eq!(prepare(body.clone()).unwrap(), body);
        assert!(prepare(
            json!({"model":"test","input":vec![json!({"role":"user","content":"x"});4097]})
        )
        .is_err());
        assert!(prepare(json!({"model":"x".repeat(257),"input":[]})).is_err());
    }

    #[test]
    fn completed_status_cannot_hide_an_explicit_response_error() {
        let body = prepare(json!({"model":"test","input":[]})).unwrap();
        let bytes = String::from_utf8(stream(json!([]))).unwrap().replace(
            "\"status\":\"completed\"",
            "\"status\":\"completed\",\"error\":{\"message\":\"private\"}",
        );
        assert!(parse_sse(bytes.as_bytes(), &body).is_err());
    }
}
