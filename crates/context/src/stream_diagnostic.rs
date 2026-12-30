//! Display only. Never use provider text to authorize retries or tool calls.
const EVENTS: &[&str] = &[
    "error",
    "response.error",
    "response.failed",
    "response.incomplete",
];
const REASONS: &[(&str, &str)] = &[
    (
        "max_output_tokens",
        "response reached the output limit (max_output_tokens)",
    ),
    (
        "content_filter",
        "response was stopped by the provider's content filter",
    ),
    ("rate_limit_exceeded", "provider reported a rate limit"),
    (
        "server_error",
        "provider reported a temporary service error",
    ),
    (
        "overloaded_error",
        "provider reported a temporary service error",
    ),
    (
        "service_unavailable",
        "provider reported a temporary service error",
    ),
    (
        "context_length_exceeded",
        "provider reported a context limit",
    ),
    (
        "model_not_found",
        "provider could not access the selected model (model_not_found)",
    ),
    ("insufficient_quota", "provider reported insufficient quota"),
    (
        "invalid_request_error",
        "provider reported an invalid request",
    ),
];
const UNKNOWN: &str = "provider did not supply a recognized reason";
const PREFIX: &str = "ChatGPT ended the response stream (";
const SUFFIX: &str = ". Pending tools were not executed; no automatic replay.";

pub fn event(name: &str) -> Option<&'static str> {
    EVENTS.iter().copied().find(|&v| v == name)
}

pub fn diagnostic(kind: &str, code: Option<&str>) -> String {
    let kind = event(kind).unwrap_or("unknown");
    let reason = REASONS
        .iter()
        .find(|(key, _)| Some(*key) == code)
        .map_or_else(
            || UNKNOWN.to_owned(),
            |(key, text)| format!("{key}: {text}"),
        );
    format!("{PREFIX}{kind}): {reason}{SUFFIX}")
}

/// Accept only exact known templates, including older helpers without codes.
pub fn display_detail(message: &str) -> Option<String> {
    // Older helpers wrapped the event in a decoding diagnostic. Never echo
    // its MIME metadata, arbitrary fields, or raw provider message.
    if let Some(old) = message.strip_prefix("ChatGPT response decoding failed (") {
        let (_, fields) = old
            .strip_suffix("pending tools were not executed")?
            .split_once("): ChatGPT stream event=")?;
        let mut fields = fields.split([';', ',', ' ']);
        let kind = event(fields.next()?)?;
        let code = fields.find_map(|field| {
            let (key, value) = field.split_once('=')?;
            (matches!(key, "code" | "reason") && REASONS.iter().any(|(c, _)| *c == value))
                .then_some(value)
        });
        return Some(match code {
            Some(code) => format!("{kind}: {code}"),
            None => kind.to_owned(),
        });
    }
    let (kind, reason) = message
        .strip_prefix(PREFIX)?
        .strip_suffix(SUFFIX)?
        .split_once("): ")?;
    let kind = event(kind)?;
    let safe = reason == UNKNOWN
        || REASONS.iter().any(|(key, text)| {
            reason == *text
                || reason.strip_prefix(key).and_then(|v| v.strip_prefix(": ")) == Some(*text)
        });
    safe.then(|| format!("{kind}: {reason}"))
}

#[test]
fn safe_templates_only() {
    let old = "ChatGPT response decoding failed (PRIVATE): ChatGPT stream event=response.failed; code=server_error; pending tools were not executed";
    assert_eq!(
        display_detail(old).unwrap(),
        "response.failed: server_error"
    );
    assert_eq!(
        display_detail(&old.replace("server_error", "PRIVATE")).unwrap(),
        "response.failed"
    );
    assert!(display_detail(&old.replace("response.failed", "PRIVATE")).is_none());
    for (key, text) in REASONS {
        let msg = diagnostic("response.failed", Some(key));
        assert_eq!(
            display_detail(&msg).unwrap(),
            format!("response.failed: {key}: {text}")
        );
        assert_eq!(
            display_detail(&msg.replace(&format!("{key}: "), "")).unwrap(),
            format!("response.failed: {text}")
        );
        assert!(display_detail(&msg.replace(text, "PRIVATE")).is_none());
    }
    let msg = diagnostic("error", Some("PRIVATE"));
    assert!(!msg.contains("PRIVATE"));
    assert!(display_detail(&msg).is_some());
    assert!(display_detail(&diagnostic("PRIVATE", None)).is_none());
}
