//! Console-only placement metadata for images in a saved user message.
use serde::{Deserialize, Serialize};

pub const FIELD: &str = "_i_image_markers";
pub const ENV: &str = "I_CONSOLE_IMAGE_MARKERS";

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub struct Marker {
    pub offset: usize,
    pub number: usize,
}

pub fn valid(text: &str, count: usize, markers: &[Marker]) -> bool {
    (1..=8).contains(&count)
        && markers.len() == count
        && markers.iter().enumerate().all(|(i, marker)| {
            marker.number != 0
                && text.is_char_boundary(marker.offset)
                && (i == 0 || markers[i - 1].offset <= marker.offset)
                && !markers[..i]
                    .iter()
                    .any(|other| other.number == marker.number)
        })
}

pub fn token(number: usize) -> String {
    format!("[Image #{number}]")
}

pub fn number(token: &str) -> Option<usize> {
    token
        .strip_prefix("[Image #")?
        .strip_suffix(']')?
        .parse()
        .ok()
}

pub fn render(text: &str, markers: &[Marker], number: impl Fn(usize, usize) -> usize) -> String {
    let mut result = String::new();
    let mut offset = 0;
    for (index, marker) in markers.iter().enumerate() {
        result.push_str(&text[offset..marker.offset]);
        result.push_str(&token(number(index, marker.number)));
        offset = marker.offset;
    }
    result.push_str(&text[offset..]);
    result
}

pub fn strip(history: &mut serde_json::Value) {
    for message in history.as_array_mut().into_iter().flatten() {
        if let Some(record) = message.as_object_mut() {
            record.remove(FIELD);
        }
    }
}
