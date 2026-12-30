use super::*;

pub(super) fn prefers_chinese() -> bool {
    i_services::paths::preferred_language()
        .unwrap_or_else(i18n::detect_system_language)
        .starts_with("zh")
}

pub(super) fn checked_history(value: Value) -> Result<Vec<Value>> {
    i::agent::history::checked_history(value)
}
pub(super) fn tool_calls(message: &Value) -> Result<Vec<Value>> {
    i::agent::history::tool_calls(message)
}
pub(super) fn setting(value: Option<String>, key: &str) -> Result<String> {
    value
        .or_else(|| env::var(key).ok())
        .filter(|v| !v.trim().is_empty())
        .with_context(|| format!("set {key}"))
}
pub(super) fn config_dir() -> Option<PathBuf> {
    env::var_os("I_CONFIG_DIR").map(PathBuf::from).or_else(|| {
        env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
            .map(|home| PathBuf::from(home).join(".i/config"))
    })
}
#[cfg(test)]
pub(super) fn load_config(path: Option<&Path>) -> Result<ApiConfig> {
    load_config_with(path, |_| Ok(()))
}
pub(super) fn load_config_with(
    path: Option<&Path>,
    overlay: impl FnOnce(&mut Value) -> Result<()>,
) -> Result<ApiConfig> {
    let text = path
        .map(read_text)
        .transpose()?
        .unwrap_or_else(|| "{}".into());
    // Validate before converting to Value so duplicate fields aren't silently discarded.
    serde_json::from_str::<ApiConfig>(&text).context("parse API config")?;
    let mut value = serde_json::from_str(&text)?;
    overlay(&mut value)?;
    let config: ApiConfig = serde_json::from_value(value).context("parse effective API config")?;
    ensure!(
        config.network_retries.unwrap_or(5) <= 8,
        "network_retries must be 0..8"
    );
    ensure!(
        !matches!(
            config.uncertain_retries,
            crate::config::UncertainRetries::Count(4..)
        ),
        "uncertain_retries must be 0..3 or \"unlimited\""
    );
    ensure!(
        config
            .managed_attempt_limit
            .is_none_or(|limit| (1..=16).contains(&limit)),
        "managed_attempt_limit must be 1..16"
    );
    Ok(config)
}
pub(super) fn provider_header(name: &str) -> Result<http::header::HeaderName> {
    let name = http::header::HeaderName::from_bytes(name.as_bytes())
        .context("invalid provider header name")?;
    ensure!(
        ![
            "host",
            "content-type",
            "content-length",
            "transfer-encoding",
            "connection",
            "proxy-authorization"
        ]
        .contains(&name.as_str()),
        "reserved provider header"
    );
    Ok(name)
}
pub(super) struct ConsoleToolTiming(pub(super) Instant);
pub(super) struct ConsoleModelWait;
pub(super) struct ConsoleVerification;
impl ConsoleVerification {
    pub(super) fn start() -> Self {
        console_frame(":verifying");
        Self
    }
}
impl Drop for ConsoleVerification {
    fn drop(&mut self) {
        console_frame(":verifying-done");
    }
}
pub(super) struct ConsoleCompaction;
impl ConsoleCompaction {
    pub(super) fn start() -> Self {
        console_frame(":compacting");
        Self
    }
}
impl Drop for ConsoleCompaction {
    fn drop(&mut self) {
        console_frame(":compacting-done");
    }
}
impl ConsoleModelWait {
    pub(super) fn new() -> Self {
        console_frame(":model");
        Self
    }
}
impl Drop for ConsoleModelWait {
    fn drop(&mut self) {
        console_frame(":model-done");
    }
}
impl Drop for ConsoleToolTiming {
    fn drop(&mut self) {
        if env::var_os("I_APPROVAL_TOKEN").is_some() {
            console_frame(&format!(":tool-done:{}", self.0.elapsed().as_millis()));
        }
    }
}
pub(super) fn console_image_markers(
    task: &str,
    images: &[Value],
    content: &Value,
) -> Option<Value> {
    use i_session::image_markers::{self, Marker};
    if images.is_empty() {
        return None;
    }
    let raw = env::var(image_markers::ENV).ok()?;
    if raw.len() > 1024 {
        return None;
    }
    let markers: Vec<Marker> = serde_json::from_str(&raw).ok()?;
    if !image_markers::valid(task, images.len(), &markers) {
        return None;
    }
    // A user-input hook may rewrite content; discard positions if they no longer refer to it.
    let mut parts = content.as_array()?.iter();
    if !task.is_empty()
        && !parts
            .next()
            .is_some_and(|part| part["type"] == "text" && part["text"] == task)
    {
        return None;
    }
    parts.eq(images).then(|| json!(markers))
}

pub(super) fn content_with_images(text: &str, images: &Value) -> Value {
    if images.as_array().is_none_or(Vec::is_empty) {
        return json!(text);
    }
    let mut parts = if text.is_empty() {
        Vec::new()
    } else {
        vec![json!({"type":"text","text":text})]
    };
    parts.extend(images.as_array().into_iter().flatten().cloned());
    json!(parts)
}
pub(super) fn image_mime(bytes: &[u8]) -> Result<&'static str> {
    i::workspace::text::image_mime(bytes)
}
pub(super) fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-_".contains(&c))
}
pub(super) fn field<'a>(value: &'a Value, name: &str) -> Result<&'a str> {
    value[name]
        .as_str()
        .with_context(|| format!("missing string argument: {name}"))
}
pub(super) fn number(value: &Value, name: &str, default: usize) -> Result<usize> {
    match value.get(name) {
        None => Ok(default),
        Some(v) => usize::try_from(v.as_u64().with_context(|| format!("invalid {name}"))?)
            .context("number too large"),
    }
}
pub(super) fn read_text(path: &Path) -> Result<String> {
    ensure!(path.metadata()?.is_file(), "expected a regular file");
    let mut text = String::new();
    fs::File::open(path)?
        .take(2_000_001)
        .read_to_string(&mut text)?;
    ensure!(
        text.len() <= 2_000_000,
        "file exceeds 2 MB; use shell to inspect sections"
    );
    Ok(text)
}
#[cfg(test)]
pub(super) fn replace_once(
    text: &str,
    old: &str,
    new: &str,
    line_number: Option<usize>,
) -> Result<String> {
    i::workspace::text::replace_once(text, old, new, line_number)
}
pub(super) fn prompt(label: &str) -> Result<String> {
    if label.starts_with("Allow?") {
        console_frame("");
    }
    read_prompt(label)
}

pub(super) fn read_prompt(label: &str) -> Result<String> {
    eprint!("{label}");
    io::stderr().flush()?;
    let mut line = String::new();
    io::stdin().read_line(&mut line)?;
    Ok(line.trim().into())
}
pub(super) fn console_phase(phase: i::agent::lifecycle::Phase) {
    if console_tools_enabled() {
        console_frame(&format!(":tool-view:{}", phase.event()));
    }
}
pub(super) fn console_frame(event: &str) {
    if let Ok(token) = env::var("I_APPROVAL_TOKEN") {
        eprint!("\x1e{token}{event}\x1e");
    }
}
pub(super) fn debug_enabled() -> bool {
    env::var_os("I_CONSOLE_NET").is_some_and(|s| s == "debug")
        && env::var_os("I_APPROVAL_TOKEN").is_some()
        && env::var_os("I_CONSOLE_SHARED_TASK").is_none()
}

pub(super) fn net_sample(stage: &str, body: &serde_json::Value) {
    let raw = (debug_enabled() && stage.ends_with(".before_plugin")).then(|| body.to_string());
    emit_sample(stage, body, raw);
}

pub(super) fn wire_response(status: u16, bytes: &[u8]) {
    if debug_enabled() {
        let raw = std::str::from_utf8(bytes).ok();
        emit_sample(
            "wire.response",
            &serde_json::json!({"status":status,"failed":!(200..300).contains(&status),"bytes":bytes.len(),"utf8":raw.is_some()}),
            raw.map(str::to_owned),
        );
    }
}

pub(super) fn wire_sample(bytes: &[u8]) {
    if debug_enabled()
        && let Ok(raw) = std::str::from_utf8(bytes)
    {
        emit_sample(
            "wire.request",
            &serde_json::Value::Null,
            Some(raw.to_owned()),
        );
    }
}

pub(super) fn emit_sample(stage: &str, body: &serde_json::Value, raw: Option<String>) {
    if env::var_os("I_CONSOLE_NET").is_none() {
        return;
    }
    fn redact(value: &serde_json::Value) -> serde_json::Value {
        use serde_json::{Value, json};
        match value {
            Value::Object(entries) => Value::Object(
                entries
                    .iter()
                    .map(|(key, value)| {
                        let name = key.to_ascii_lowercase().replace('-', "_");
                        let hide = matches!(
                            name.as_str(),
                            "authorization"
                                | "proxy_authorization"
                                | "cookie"
                                | "set_cookie"
                                | "api_key"
                                | "apikey"
                                | "access_token"
                                | "refresh_token"
                                | "secret"
                                | "password"
                                | "encrypted_content"
                                | "signature"
                        ) || (name == "data"
                            && entries.get("type").and_then(Value::as_str) == Some("base64"));
                        (
                            key.clone(),
                            if hide {
                                json!("[redacted]")
                            } else {
                                redact(value)
                            },
                        )
                    })
                    .collect(),
            ),
            Value::Array(values) => Value::Array(values.iter().map(redact).collect()),
            Value::String(s) if s.starts_with("data:image/") => {
                json!(format!("[image data: {} bytes]", s.len()))
            }
            Value::String(s) if s.len() > 8192 => {
                let end = s.floor_char_boundary(8192);
                json!(format!(
                    "{} [truncated: {} bytes total]",
                    &s[..end],
                    s.len()
                ))
            }
            other => other.clone(),
        }
    }
    static TURN: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    static REQUEST: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let order = std::sync::atomic::Ordering::Relaxed;
    let request = if matches!(
        stage,
        "host.model.before_plugin"
            | "host.summary.before_plugin"
            | "native.model.request"
            | "native.summary.request"
    ) {
        REQUEST.fetch_add(1, order) + 1
    } else {
        REQUEST.load(order)
    };
    let mut sample = serde_json::json!({"stage":stage,"body":redact(body),
        "turn":TURN.get_or_init(||format!("{}-{}",std::process::id(),std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos())),
        "request":request,"time_ms":std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis()});
    if sample.to_string().len() > 48 * 1024 {
        sample.as_object_mut().unwrap().remove("body");
        sample["omitted"] = serde_json::json!("body exceeds 48 KiB inspection limit");
    }
    if let Some(raw) = raw {
        if raw.len() <= 16 * 1024 * 1024 {
            sample["raw_body"] = serde_json::Value::String(raw);
        } else {
            sample["raw_omitted"] = serde_json::json!(raw.len());
        }
    }
    console_frame(&format!(":net:{sample}"));
}
pub(super) fn goal_tools_enabled() -> bool {
    env::var_os("I_APPROVAL_TOKEN").is_some()
        && env::var_os(i_protocol::goal_input::GOAL_ENV).is_some()
        && !share_sandbox::shared()
}

pub(super) fn goal_proposal_enabled() -> bool {
    env::var_os("I_APPROVAL_TOKEN").is_some()
        && env::var_os(i_protocol::goal_input::PROPOSAL_ENV).is_some()
        && !share_sandbox::shared()
}

pub(super) fn interactive_question() -> bool {
    env::var_os("I_APPROVAL_TOKEN").is_some() && env::var_os("I_CONSOLE_QUESTIONS").is_some()
}
pub(super) fn console_tools_enabled() -> bool {
    env::var_os("I_APPROVAL_TOKEN").is_some() && env::var_os("I_CONSOLE_TOOL_DETAILS").is_some()
}
