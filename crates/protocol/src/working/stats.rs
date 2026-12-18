use super::*;
use std::collections::HashSet;

/// Display-only data. No message content, tool arguments or image IDs.
#[derive(Debug, Serialize)]
pub struct EditStats {
    pub items_before: usize,
    pub items_after: usize,
    pub removed: usize,
    pub added: usize,
    pub images_before: usize,
    pub images_after: usize,
    pub viewed_images: Option<usize>,
    pub tokens_before: Option<u64>,
    pub tokens_after_est: Option<u64>,
}

enum Token<'a> {
    Text(&'a str),
    Fields(&'a Value),
}

fn same(a: &Token<'_>, b: &Token<'_>) -> bool {
    match (a, b) {
        (Token::Text(x), Token::Text(y)) => x == y,
        (Token::Fields(x), Token::Fields(y)) => match (x.as_object(), y.as_object()) {
            (Some(left), Some(right)) => left
                .iter()
                .filter(|(k, _)| *k != "content")
                .eq(right.iter().filter(|(k, _)| *k != "content")),
            _ => x == y,
        },
        _ => false,
    }
}

#[derive(Default)]
struct Parts<'a> {
    tokens: Vec<Token<'a>>,
    images: Vec<&'a Value>,
}

fn payload(v: &Value) -> Option<&Value> {
    match v["type"].as_str()? {
        "image" => v["source"].get("data").or_else(|| v["source"].get("url")),
        "image_url" | "input_image" => v["image_url"]
            .get("url")
            .or_else(|| v.get("image_url"))
            .or_else(|| v.get("file_id")),
        _ => None,
    }
}

impl<'a> Parts<'a> {
    fn collect(&mut self, v: &'a Value) {
        match v {
            Value::Null => (),
            Value::String(s) => self.tokens.push(Token::Text(s)),
            Value::Array(parts) => {
                for part in parts {
                    self.collect(part)
                }
            }
            _ => {
                if let Some(image) = payload(v) {
                    self.images.push(image);
                } else if matches!(
                    v["type"].as_str(),
                    None | Some("text" | "input_text" | "output_text")
                ) && v.get("content").is_none()
                    && let Some(s) = v["text"].as_str()
                {
                    self.tokens.push(Token::Text(s));
                } else {
                    self.tokens.push(Token::Fields(v));
                    if let Some(content) = v.get("content") {
                        self.collect(content);
                    }
                }
            }
        }
    }

    fn viewed(&self, next: &Parts<'_>) -> Option<usize> {
        let known = self.images.iter().copied().collect::<HashSet<_>>();
        let count = next.images.iter().filter(|v| !known.contains(**v)).count();
        if count == 0 {
            return None;
        }
        let mut old = self.tokens.iter().peekable();
        let mut label = 0;
        for token in &next.tokens {
            if old.peek().is_some_and(|item| same(item, token)) {
                old.next();
                continue;
            }
            match token {
                Token::Text(text) => {
                    label += text.chars().count();
                    if label > 400 {
                        return None;
                    }
                }
                Token::Fields(row)
                    if row["role"] == "user"
                        && matches!(row["type"].as_str(), None | Some("message")) => {}
                _ => return None,
            }
        }
        old.next().is_none().then_some(count)
    }
}

// Count JSON characters with default separators, without materializing
// a second serialized transcript or charging base64 as ordinary text.
fn size(v: &Value) -> usize {
    match v {
        Value::Array(rows) => array_size(rows),
        Value::Object(_) if payload(v).is_some() => 12 + v["type"].as_str().unwrap().len(),
        Value::Object(map) => {
            2 + 2 * map.len().saturating_sub(1)
                + map
                    .iter()
                    .map(|(key, value)| quoted(key) + 2 + size(value))
                    .sum::<usize>()
        }
        Value::String(s) => quoted(s),
        _ => v.to_string().len(),
    }
}
fn quoted(text: &str) -> usize {
    2 + text
        .chars()
        .map(|c| match c {
            '"' | '\\' | '\n' | '\r' | '\t' | '\x08' | '\x0c' => 2,
            '\0'..='\x1f' => 6,
            _ => 1,
        })
        .sum::<usize>()
}
fn array_size(rows: &[Value]) -> usize {
    2 + 2 * rows.len().saturating_sub(1) + rows.iter().map(size).sum::<usize>()
}

impl EditStats {
    pub fn compare(before: &[Value], after: &[Value], tokens: Option<u64>, mid_turn: bool) -> Self {
        let mut old = Parts::default();
        let mut new = Parts::default();
        let mut counts = HashMap::new();
        for row in before {
            old.collect(row);
            *counts.entry(row).or_insert(0usize) += 1;
        }
        let mut kept = 0;
        for row in after {
            new.collect(row);
            if let Some(n) = counts.get_mut(row)
                && *n > 0
            {
                *n -= 1;
                kept += 1;
            }
        }
        let images_before = old.images.len();
        let images_after = new.images.len();
        let tokens_before = tokens.filter(|n| *n > 0);
        let tokens_after_est = tokens_before.map(|tokens| {
            let text = tokens.saturating_sub(images_before as u64 * 1500);
            (text as f64 * array_size(after) as f64 / array_size(before) as f64
                + images_after as f64 * 1500.)
                .round_ties_even() as u64
        });
        Self {
            items_before: before.len(),
            items_after: after.len(),
            removed: before.len() - kept,
            added: after.len() - kept,
            images_before,
            images_after,
            viewed_images: if mid_turn { old.viewed(&new) } else { None },
            tokens_before,
            tokens_after_est,
        }
    }
}
