//! Shared wire data and client input helpers without a workspace dependency.
pub mod approval;
pub mod goal_input;
pub mod goal_progress;
pub mod goal_tools;
pub mod harness;
pub mod question;
pub mod tool_outcome;
pub mod working;
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

/// Legacy messages can omit the marker. Only an explicit false is equivalent
/// to absence; a damaged marker must not release private dialogue or evidence.
pub fn requires_privacy(message: &Value) -> bool {
    !matches!(
        message.get("_i_private_context_used"),
        None | Some(Value::Bool(false))
    )
}

/// Maximum local interactive draft, after folded text is expanded.
pub const CONSOLE_TASK_BYTES: usize = 1024 * 1024;
pub const CONSOLE_TASK_MARKER: &str = "@console-stdin";

/// Numeric per-turn counters; independent of raw network inspection.
#[derive(Clone, Copy, Default, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NetworkSummary {
    pub attempts: u64,
    pub failed: u64,
    pub safe_retries: u64,
    pub uncertain_retries: u64,
    pub tool_interruptions: u64,
    pub tool_retries: u64,
    pub elapsed_ms: u64,
}

/// Native language preferences, from regional overrides to the default catalog.
pub fn locale_codes(input: &str) -> Vec<String> {
    let tag = input
        .trim()
        .split(['.', '@'])
        .next()
        .unwrap_or_default()
        .replace('_', "-")
        .to_ascii_lowercase();
    let mut parts = tag.split('-');
    let base = parts.next().unwrap_or_default();
    if matches!(base, "" | "c" | "posix")
        || !tag
            .split('-')
            .all(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric()))
    {
        return vec!["en".into()];
    }
    if base == "zh" {
        return if parts.any(|p| matches!(p, "tw" | "hk" | "mo" | "hant")) {
            vec!["zh-TW".into(), "zh-CN".into(), "en".into()]
        } else {
            vec!["zh-CN".into(), "en".into()]
        };
    }
    let mut codes = vec![tag.clone(), base.to_owned(), "en".into()];
    codes.dedup();
    codes
}

#[test]
fn locale_fallback_resolves_region_and_script_without_duplicate_lookups() {
    assert_eq!(locale_codes("zh_CN.UTF-8"), ["zh-CN", "en"]);
    for tag in ["zh-HK", "zh_TW", "zh-Hant-HK", "zh_MO"] {
        assert_eq!(locale_codes(tag), ["zh-TW", "zh-CN", "en"]);
    }
    assert_eq!(locale_codes("fr_CA.UTF-8"), ["fr-ca", "fr", "en"]);
    assert_eq!(locale_codes("en_US"), ["en-us", "en"]);
    assert_eq!(locale_codes("ja"), ["ja", "en"]);
    for invalid in ["en", "C.UTF-8", "POSIX", " ", "/tmp", "x--y", "fr/ca"] {
        assert_eq!(locale_codes(invalid), ["en"]);
    }
}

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

#[test]
fn clip_and_estimate_agree_at_every_utf8_boundary() {
    let text = "a\r\n甲🦀";
    for limit in 0..=text.len() + 1 {
        assert_eq!(clip(text, limit).len(), clipped_len(text, limit));
    }
    assert_eq!(clip(text, 4), "a...\n[truncated]");
    assert_eq!(clip(text, text.len()), text);
}

#[test]
fn retained_output_pagination_uses_original_byte_positions() -> Result<()> {
    let body = "前\n甲\n".repeat(7);
    let page = output_matches("log", &body, "甲", 100)?;
    assert_eq!(page["matches"].as_array().unwrap().len(), 6);
    assert_eq!(page["matches"][1]["preview"], "前\n甲\n前");
    assert_eq!(page["next_offset"], 152);
    let last = output_matches("log", &body[52..], "甲", 152)?;
    assert_eq!(last["matches"][0]["offset"], 152);
    assert!(last["next_offset"].is_null());
    assert!(output_matches("log", &body, "", 0).is_err());
    assert!(output_matches("log", &body, &"甲".repeat(86), 0).is_err());
    Ok(())
}

#[test]
fn image_signatures_reject_truncated_or_unknown_data() -> Result<()> {
    for (signature, mime) in [
        (&b"\x89PNG\r\n\x1a\n"[..], "image/png"),
        (b"\xff\xd8\xff", "image/jpeg"),
        (b"GIF87a", "image/gif"),
        (b"GIF89a", "image/gif"),
        (b"RIFF1234WEBP", "image/webp"),
    ] {
        assert_eq!(image_mime(signature)?, mime);
        assert!(image_mime(&signature[..signature.len() - 1]).is_err());
    }
    assert!(image_mime(b"unknown").is_err());
    Ok(())
}
