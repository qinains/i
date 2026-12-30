use super::{Rejection, Value};
use serde::{Deserialize, Serialize};

// Never carry server-controlled text (including param, IDs or URLs) across
// worker IPC or into a later prompt. Only structural coordinates may vary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Detail {
    pub kind: Rejection,
    status: u16,
    location: Option<(Field, u32)>,
    #[serde(default)]
    path: [Option<Segment>; 4],
    cause: Cause,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
enum Field {
    Messages,
    Input,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
enum Segment {
    Content,
    ToolCalls,
    Function,
    Arguments,
    Role,
    Type,
    Text,
    ImageUrl,
    CallId,
    ToolCallId,
    Index(u32),
}

fn safe_path(mut s: &str) -> [Option<Segment>; 4] {
    let mut path = [None; 4];
    for slot in &mut path {
        let Some(rest) = s.strip_prefix(['.', '[']) else {
            break;
        };
        let end = rest
            .find(|c: char| !c.is_ascii_alphanumeric() && c != '_')
            .unwrap_or(rest.len());
        *slot = Some(match &rest[..end] {
            "content" => Segment::Content,
            "tool_calls" => Segment::ToolCalls,
            "function" => Segment::Function,
            "arguments" => Segment::Arguments,
            "role" => Segment::Role,
            "type" => Segment::Type,
            "text" => Segment::Text,
            "image_url" => Segment::ImageUrl,
            "call_id" => Segment::CallId,
            "tool_call_id" => Segment::ToolCallId,
            key => match key.parse::<u32>() {
                Ok(n) if n < 100_000 => Segment::Index(n),
                _ => break,
            },
        });
        s = rest[end..].trim_start_matches(']');
    }
    path
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
enum Cause {
    Missing,
    Unknown,
    Type,
    Pair,
    Image,
    Vision,
    Reasoning,
    Limit,
    Validation,
}

fn location(s: &str) -> Option<(Field, u32, &str)> {
    for (name, field) in [("messages", Field::Messages), ("input", Field::Input)] {
        for (i, key) in s.match_indices(name) {
            let tail = &s[i + key.len()..];
            if let Some(digits) = tail.strip_prefix(['[', '.']) {
                let n = digits.bytes().take_while(u8::is_ascii_digit).count();
                if let Ok(index) = digits[..n].parse() {
                    return Some((field, index, digits[n..].trim_start_matches(']')));
                }
            }
        }
    }
    None
}

impl From<Rejection> for Detail {
    fn from(kind: Rejection) -> Self {
        Self {
            kind,
            status: 0,
            location: None,
            path: [None; 4],
            cause: match kind {
                Rejection::Transcript => Cause::Validation,
                Rejection::Image => Cause::Image,
                Rejection::Reasoning => Cause::Reasoning,
            },
        }
    }
}
impl Detail {
    pub fn limit() -> Self {
        Self {
            kind: Rejection::Transcript,
            status: 0,
            location: None,
            path: [None; 4],
            cause: Cause::Limit,
        }
    }

    pub fn classify(status: u16, body: &Value) -> Option<Self> {
        let kind = Rejection::classify(status, body)?;
        let error = body.get("error").unwrap_or(body);
        let text = error
            .as_str()
            .or_else(|| error["message"].as_str())
            .or_else(|| body["detail"].as_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        let location = error["param"]
            .as_str()
            .and_then(location)
            .or_else(|| location(&text));
        let cause = match kind {
            Rejection::Image if text.contains("does not support images") => Cause::Vision,
            Rejection::Image => Cause::Image,
            Rejection::Reasoning => Cause::Reasoning,
            _ if text.contains("missing field") => Cause::Missing,
            _ if text.contains("unknown field") || text.contains("unknown variant") => {
                Cause::Unknown
            }
            _ if text.contains("invalid type") => Cause::Type,
            _ if status == 200
                || [
                    "tool_call",
                    "tool call",
                    "tool output",
                    "tool_result",
                    "function call",
                ]
                .iter()
                .any(|s| text.contains(s)) =>
            {
                Cause::Pair
            }
            _ => Cause::Validation,
        };
        Some(Self {
            kind,
            status,
            location: location.map(|(key, index, _)| (key, index)),
            path: safe_path(location.map_or("", |(_, _, s)| s)),
            cause,
        })
    }

    pub fn note(self, action: Rejection) -> String {
        let stage = match self.status {
            200 => "stream validation before output".to_owned(),
            0 if self.cause == Cause::Limit => "context budget".to_owned(),
            0 => "provider validation".to_owned(),
            code => format!("HTTP {code}"),
        };
        let field = self
            .location
            .map(|(key, index)| {
                format!(
                    " at {}[{index}]",
                    match key {
                        Field::Messages => "messages",
                        Field::Input => "input",
                    }
                )
            })
            .unwrap_or_default();
        let help = match self.cause {
            Cause::Missing => {
                "missing required field; retain complete items in the active API format."
            }
            Cause::Unknown => {
                "unknown field or variant; remove unsupported fields and use native content types."
            }
            Cause::Type => {
                "invalid field type; check object, array and text values against the active API format."
            }
            Cause::Pair => {
                "tool history validation failed; keep each call and its result together with the same ID."
            }
            Cause::Vision => "model does not support images; use text evidence instead.",
            Cause::Image => {
                "image input rejected; verify image format and encoding before including it again."
            }
            Cause::Reasoning => {
                "reasoning metadata rejected; do not reconstruct signatures or encrypted items."
            }
            Cause::Limit => {
                "input exceeds capacity; shorten older evidence and retain the current task."
            }
            Cause::Validation => {
                "input validation failed; check message roles, content types and call IDs."
            }
        };
        let mut note = format!("{} Diagnostic: {stage}{field}: {help}", action.note());
        if self.path[0].is_some() && !field.is_empty() {
            note.push_str(" Check");
            note.push_str(field.trim_start_matches(" at"));
            for segment in self.path.iter().flatten() {
                note.push_str(match segment {
                    Segment::Content => ".content",
                    Segment::ToolCalls => ".tool_calls",
                    Segment::Function => ".function",
                    Segment::Arguments => ".arguments",
                    Segment::Role => ".role",
                    Segment::Type => ".type",
                    Segment::Text => ".text",
                    Segment::ImageUrl => ".image_url",
                    Segment::CallId => ".call_id",
                    Segment::ToolCallId => ".tool_call_id",
                    Segment::Index(n) => {
                        note.push_str(&format!("[{n}]"));
                        continue;
                    }
                });
            }
            note.push('.');
        }
        note
    }
}
impl std::fmt::Display for Detail {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.kind.fmt(f)
    }
}
impl std::error::Error for Detail {}

#[test]
fn nested_paths_stop_at_untrusted_names() {
    let detail = Detail::classify(400, &serde_json::json!({"error":{"param":"messages[2].content[3].text.SECRET","message":"invalid type SECRET"}})).unwrap();
    let note = detail.note(detail.kind);
    assert!(note.contains("messages[2].content[3].text"), "{note}");
    assert!(!note.contains("SECRET"));
}

#[test]
fn worker_round_trip_retains_only_safe_structural_details() {
    for (status, msg, expected) in [
        (
            422,
            "input.17.content: missing field SECRET",
            "HTTP 422 at input[17]: missing required field",
        ),
        (
            200,
            "no tool output found for function call SECRET",
            "stream validation before output",
        ),
        (
            422,
            "messages[4].role: unknown variant SECRET",
            "unknown field or variant",
        ),
        (
            400,
            "model SECRET does not support images",
            "use text evidence",
        ),
        (
            400,
            "could not decode image data SECRET",
            "image input rejected",
        ),
        (400, "invalid image SECRET", "image input rejected"),
        (
            400,
            "invalid signature SECRET",
            "reasoning metadata rejected",
        ),
    ] {
        let body =
            serde_json::json!({"error":{"message":msg,"code":"validation_error","param":"SECRET"}});
        let detail = Detail::classify(status, &body).unwrap();
        let ipc = serde_json::to_string(&detail).unwrap();
        assert!(!ipc.contains("SECRET"));
        let restored: Detail = serde_json::from_str(&ipc).unwrap();
        let notice = restored.note(restored.kind);
        assert!(notice.contains(expected), "{notice}");
        assert!(!notice.contains("SECRET"));
    }
}
