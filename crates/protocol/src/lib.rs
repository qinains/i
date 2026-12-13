//! Wire data helpers shared by tools and the agent without a workspace dependency.
use anyhow::{Context, Result, bail};
use serde_json::Value;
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
