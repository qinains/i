//! Shared wire data and client input helpers without a workspace dependency.
pub mod goal_input;
pub mod goal_progress;
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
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
