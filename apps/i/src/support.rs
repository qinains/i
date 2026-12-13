use super::*;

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
pub(super) fn load_config(path: Option<&Path>) -> Result<ApiConfig> {
    let text = path
        .map(read_text)
        .transpose()?
        .unwrap_or_else(|| "{}".into());
    let config: ApiConfig = serde_json::from_str(&text).context("parse API config")?;
    ensure!(
        config.network_retries.unwrap_or(5) <= 8,
        "network_retries must be 0..8"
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
pub(super) fn interactive_question() -> bool {
    env::var_os("I_APPROVAL_TOKEN").is_some() && env::var_os("I_CONSOLE_QUESTIONS").is_some()
}
pub(super) fn console_tools_enabled() -> bool {
    env::var_os("I_APPROVAL_TOKEN").is_some() && env::var_os("I_CONSOLE_TOOL_DETAILS").is_some()
}
