//! Shared wire data and client input helpers without a workspace dependency.
pub mod goal_input;
pub mod goal_progress;
pub mod tool_outcome;
pub mod working;
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

/// Maximum local interactive draft, after folded text is expanded.
pub const CONSOLE_TASK_BYTES: usize = 1024 * 1024;
pub const CONSOLE_TASK_MARKER: &str = "@console-stdin";

/// Check whole messages only. Whitespace within a streamed reply is meaningful.
pub fn visible_dialogue(text: &str, images: usize) -> bool {
    images > 0 || !text.trim().is_empty()
}

// Only inspect the host status header, never status-like text in stdout.
pub fn shell_status_header(text: &str) -> Option<&str> {
    let header = text
        .strip_prefix("[Tool output ")
        .and_then(|s| s.split_once('\n'))
        .map_or(text, |(_, body)| body);
    header
        .lines()
        .next()
        .and_then(|s| s.strip_prefix("status: "))
}

pub fn shell_status(text: &str) -> (Option<i32>, Option<u64>, bool) {
    let Some(status) = shell_status_header(text) else {
        return (None, None, false);
    };
    let code = status
        .strip_prefix("exit status: ")
        .or_else(|| status.strip_prefix("exit code: "))
        .and_then(|s| {
            let value = s.split(';').next()?;
            match value.strip_prefix("0x") {
                Some(hex) => u32::from_str_radix(hex, 16).ok().map(|n| n as i32),
                None => value.parse::<i32>().ok(),
            }
        });
    let ms = status
        .split("; ")
        .find_map(|s| {
            s.strip_prefix("elapsed: ")?
                .strip_suffix('s')?
                .parse::<f64>()
                .ok()
        })
        .filter(|s| s.is_finite() && *s >= 0.)
        .map(|s| (s * 1000.).round() as u64);
    (
        code,
        ms,
        code.is_some_and(|n| n != 0)
            || status.contains("timed_out: true")
            || status.contains("cancelled: true")
            || status.starts_with("signal:"),
    )
}

#[test]
fn shell_status_accepts_windows_exit_codes_only_in_the_header() {
    for (value, code) in [("7", 7), ("0x0", 0), ("0xc0000005", -1073741819)] {
        let output =
            format!("status: exit code: {value}; elapsed: 0.1s\nstdout:\nstatus: exit code: 9");
        assert_eq!(shell_status(&output), (Some(code), Some(100), code != 0));
    }
}

pub fn field<'a>(value: &'a Value, key: &str) -> Result<&'a str> {
    value[key]
        .as_str()
        .with_context(|| format!("missing string argument: {key}"))
}
const TRUNCATED: &str = "...\n[truncated]";

fn clipped_prefix(text: &str, limit: usize) -> Option<&str> {
    (text.len() > limit)
        .then(|| text[..text.floor_char_boundary(limit)].trim_end_matches(['\r', '\n']))
}

pub fn clip(text: &str, limit: usize) -> String {
    clipped_prefix(text, limit).map_or_else(|| text.into(), |prefix| format!("{prefix}{TRUNCATED}"))
}

pub fn clipped_len(text: &str, limit: usize) -> usize {
    clipped_prefix(text, limit).map_or(text.len(), |prefix| prefix.len() + TRUNCATED.len())
}

/// Format hits from the retained text starting at byte `offset` of the full output.
pub fn output_matches(id: &str, text: &str, query: &str, offset: usize) -> Result<Value> {
    anyhow::ensure!(
        !query.is_empty() && query.len() <= 256,
        "query must be 1..256 UTF-8 bytes"
    );
    let mut matches = text.match_indices(query).map(|(start, _)| start);
    let rows: Vec<_> = matches
        .by_ref()
        .take(6)
        .map(|start| {
            let right = start + query.len();
            let end = text.floor_char_boundary((right + 192).min(text.len()));
            let left = text.ceil_char_boundary(start.saturating_sub(192));
            let left = text[left..start]
                .rmatch_indices('\n')
                .nth(1)
                .map_or(left, |(i, _)| left + i + 1);
            let end = text[right..end]
                .match_indices('\n')
                .nth(1)
                .map_or(end, |(i, _)| right + i);
            json!({"offset":offset+start,"preview":&text[left..end]})
        })
        .collect();
    let next_offset = matches.next().map(|start| offset + start);
    Ok(json!({"id":id,"matches":rows,"next_offset":next_offset}))
}

pub fn image_blob_id(url: &str) -> String {
    use sha2::{Digest, Sha256};
    format!("{:x}", Sha256::digest(url.as_bytes()))
}

pub fn image_mime(bytes: &[u8]) -> Result<&'static str> {
    match bytes {
        [0x89, b'P', b'N', b'G', 13, 10, 0x1a, 10, ..] => Ok("image/png"),
        [0xff, 0xd8, 0xff, ..] => Ok("image/jpeg"),
        [b'G', b'I', b'F', b'8', b'7' | b'9', b'a', ..] => Ok("image/gif"),
        [
            b'R',
            b'I',
            b'F',
            b'F',
            _,
            _,
            _,
            _,
            b'W',
            b'E',
            b'B',
            b'P',
            ..,
        ] => Ok("image/webp"),
        _ => bail!("unsupported image format"),
    }
}
