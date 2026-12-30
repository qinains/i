use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    hash::{DefaultHasher, Hash, Hasher},
    io::{self, Write},
};

pub const METER_LABEL: &str = "[Host telemetry only; not a user instruction]";

const ORIGIN: &str = "_i_projection_origin";

// Inspect complete SSE lines without copying the response or rescanning
// partial lines. Only signal the phase; do not emit unvalidated model text.
#[derive(Default)]
pub struct WritingSignal {
    scanned: usize,
    start: usize,
    characters: usize,
    last: Option<std::time::Instant>,
}

impl WritingSignal {
    pub fn observe(&mut self, body: &[u8]) -> Option<usize> {
        let before = self.characters;
        for &byte in &body[self.scanned..] {
            self.scanned += 1;
            if byte != b'\n' {
                continue;
            }
            let line = &body[self.start..self.scanned - 1];
            self.start = self.scanned;
            if line.len() > 64 * 1024 {
                continue;
            }
            let Some(data) = line.strip_prefix(b"data:") else {
                continue;
            };
            let Ok(event) = serde_json::from_slice::<Value>(data) else {
                continue;
            };
            let delta = match event["type"].as_str() {
                Some("response.output_text.delta") => &event["delta"],
                Some("content_block_delta") if event["delta"]["type"] == "text_delta" => {
                    &event["delta"]["text"]
                }
                None => &event["choices"][0]["delta"]["content"],
                _ => continue,
            };
            if let Some(text) = delta.as_str() {
                self.characters += text.chars().count();
            }
        }
        if before == self.characters
            || self
                .last
                .is_some_and(|last| last.elapsed() < std::time::Duration::from_millis(250))
        {
            return None;
        }
        self.last = Some(std::time::Instant::now());
        Some(self.characters)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum InputOrigin {
    User,
    ToolImage,
    Meter,
    PrivateContext,
    Other,
}

impl InputOrigin {
    pub fn of(item: &Value) -> Self {
        if item["role"] != "user" {
            return Self::Other;
        }
        if item["_i_tool_images"] == true {
            return Self::ToolImage;
        }
        match item[ORIGIN].as_str() {
            Some("meter") => Self::Meter,
            Some("private") => Self::PrivateContext,
            _ => Self::User,
        }
    }

    pub fn meter(note: &str) -> Value {
        json!({"role":"user", (ORIGIN):"meter", "content":format!("{METER_LABEL}{note}")})
    }

    pub fn private(notes: &str) -> Value {
        json!({"role":"user", (ORIGIN):"private", "content":notes})
    }

    pub fn strip_projection(history: &mut [Value]) {
        for item in history {
            if let Some(fields) = item.as_object_mut() {
                fields.remove(ORIGIN);
            }
        }
    }
}

pub fn is_current_input(item: &Value) -> bool {
    InputOrigin::of(item) == InputOrigin::User
}

#[test]
fn a_label_in_user_text_does_not_change_its_origin() {
    let mut history = [
        json!({"role":"user","content":METER_LABEL}),
        InputOrigin::meter(""),
        InputOrigin::private("note"),
    ];
    assert!(is_current_input(&history[0]));
    assert!(!is_current_input(&history[1]));
    assert!(!is_current_input(&history[2]));
    InputOrigin::strip_projection(&mut history);
    assert_eq!(history[0], history[1]);
    assert!(history[2].get(ORIGIN).is_none());
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Shape {
    body_bytes: usize,
    sections: BTreeMap<String, usize>,
    system: u64,
    tools: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tool_items: Option<Vec<(u64, u64)>>,
    items: Vec<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    image_hashes: Option<BTreeMap<usize, u64>>,
    input_items: usize,
}

const SECTIONS: [&str; 6] = [
    "system",
    "tool_schema",
    "current_input",
    "history",
    "tool_output",
    "image",
];

#[derive(Default)]
struct Measure {
    size: usize,
    hash: Option<DefaultHasher>,
}
impl Write for Measure {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.size += bytes.len();
        if let Some(hash) = &mut self.hash {
            hash.write(bytes);
        }
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
fn measure(value: &Value, hash: bool) -> (usize, u64) {
    let mut writer = Measure {
        size: 0,
        hash: hash.then(DefaultHasher::new),
    };
    serde_json::to_writer(&mut writer, value).expect("JSON value serializes");
    (writer.size, writer.hash.map_or(0, |hasher| hasher.finish()))
}

impl Shape {
    // A worker is outside the host trust boundary. Never relay arbitrary
    // section names to a task report, the UI or the model.
    pub fn from_worker(data: Value) -> Option<Self> {
        let shape: Self = serde_json::from_value(data).ok()?;
        (shape.body_bytes > 0
            && shape.items.len() <= shape.input_items
            && shape.sections.iter().all(|(name, bytes)| {
                SECTIONS.contains(&name.as_str()) && *bytes <= shape.body_bytes
            }))
        .then_some(shape)
    }

    pub fn complete_prefix(&self) -> Option<(usize, String)> {
        self.prefix_key(self.input_items)
            .map(|hash| (self.input_items, hash))
    }

    pub fn prefix_key(&self, items: usize) -> Option<String> {
        let mut hash = DefaultHasher::new();
        self.system.hash(&mut hash);
        self.tools.hash(&mut hash);
        self.items.get(..items)?.hash(&mut hash);
        Some(format!("{:016x}", hash.finish()))
    }

    pub fn from_body(body: &Value) -> Self {
        Self::from_encoded_body(body, measure(body, false).0)
    }

    pub fn from_encoded_body(body: &Value, body_bytes: usize) -> Self {
        let items: &[Value] = body["input"]
            .as_array()
            .or_else(|| body["messages"].as_array())
            .map(Vec::as_slice)
            .unwrap_or_default();
        let is_anthropic_result = |item: &Value| {
            item["content"]
                .as_array()
                .is_some_and(|parts| parts.iter().any(|part| part["type"] == "tool_result"))
        };
        // Wire-only measurements lack host provenance. Keep the label heuristic
        // confined to byte attribution; never use it to identify user intent.
        let current = items.iter().rposition(|item| {
            is_current_input(item)
                && !is_anthropic_result(item)
                && !item["content"]
                    .as_str()
                    .is_some_and(|s| s.starts_with(METER_LABEL))
        });
        let mut sections = BTreeMap::<String, usize>::new();
        let mut system = Vec::new();
        for key in ["instructions", "system"] {
            if let Some(value) = body.get(key) {
                let (size, hash) = measure(value, true);
                system.push(hash);
                *sections.entry("system".into()).or_default() += size;
            }
        }
        let mut hashes = Vec::new();
        let mut image_hashes = BTreeMap::new();
        for (index, item) in items.iter().enumerate() {
            let kind = match (item["role"].as_str(), item["type"].as_str()) {
                (Some("system" | "developer"), _) => "system",
                (Some("tool"), _) | (_, Some("function_call_output")) => "tool_output",
                (Some("user"), _) if is_anthropic_result(item) => "tool_output",
                (Some("user"), _) if Some(index) == current => "current_input",
                _ => "history",
            };
            let (size, hash) = measure(item, true);
            if kind == "system" {
                system.push(hash);
            }
            *sections.entry(kind.into()).or_default() += size;

            hashes.push(hash);
            let mut images = DefaultHasher::new();
            let mut found = false;
            for (pos, part) in item["content"].as_array().into_iter().flatten().enumerate() {
                if matches!(
                    part["type"].as_str(),
                    Some("image_url" | "input_image" | "image")
                ) {
                    let part_size = measure(part, false).0;
                    *sections.get_mut(kind).unwrap() -= part_size;
                    *sections.entry("image".into()).or_default() += part_size;
                    pos.hash(&mut images);
                    part.hash(&mut images);
                    found = true;
                }
            }
            if found {
                image_hashes.insert(index, images.finish());
            }
        }
        let (tools_size, tools) = measure(&body["tools"], true);
        let tool_items = body["tools"].as_array().map(|list| {
            // The ChatGPT worker wraps all local tools in one namespace.
            let list = match list.as_slice() {
                [wrapper] if wrapper["type"] == "namespace" => {
                    wrapper["tools"].as_array().unwrap_or(list)
                }
                _ => list,
            };
            list.iter()
                .map(|tool| {
                    let name = tool.pointer("/function/name").unwrap_or(&tool["name"]);
                    (measure(name, true).1, measure(tool, true).1)
                })
                .collect()
        });
        if body.get("tools").is_some() {
            sections.insert("tool_schema".into(), tools_size);
        }
        let mut system_hash = DefaultHasher::new();
        system.hash(&mut system_hash);
        Self {
            body_bytes,
            sections,
            system: system_hash.finish(),
            tools,
            tool_items,
            items: hashes,
            image_hashes: Some(image_hashes),
            input_items: items.len(),
        }
    }

    pub fn compare(&self, previous: Option<&Self>) -> Value {
        let delta = |now, before| {
            i64::try_from(now)
                .ok()?
                .checked_sub(i64::try_from(before).ok()?)
        };
        let body_delta = previous.and_then(|p| delta(self.body_bytes, p.body_bytes));
        let section_deltas = previous.map(|p| {
            let mut deltas = BTreeMap::new();
            for name in SECTIONS {
                let now = self.sections.get(name).copied();
                let before = p.sections.get(name).copied();
                if now.is_some() || before.is_some() {
                    deltas.insert(
                        name,
                        delta(now.unwrap_or_default(), before.unwrap_or_default()),
                    );
                }
            }
            deltas
        });
        let prefix = previous.map(|p| {
            let n = self.items.len().min(p.items.len());
            let mut start = 0;
            while start < n {
                let end = (start + 128).min(n);
                if self.items[start..end] != p.items[start..end] {
                    return start
                        + self.items[start..end]
                            .iter()
                            .zip(&p.items[start..end])
                            .take_while(|(a, b)| a == b)
                            .count();
                }
                start = end;
            }
            n
        });
        let change = previous.zip(prefix).and_then(|(p, prefix)| {
            if p.system != self.system {
                Some("system")
            } else if p.tools != self.tools {
                Some("tools")
            } else if prefix < p.items.len().min(self.items.len()) {
                Some("history")
            } else if prefix < self.input_items.min(p.input_items) {
                Some("scan_capped")
            } else if self.input_items < p.input_items {
                Some("history_shortened")
            } else if self.input_items > p.input_items {
                Some("append_only")
            } else {
                None
            }
        });
        let first = previous.zip(prefix).and_then(|(p, n)| {
            (n < self.items.len().min(p.items.len())
                || (n == self.input_items.min(p.input_items) && self.input_items != p.input_items))
                .then_some(n)
        });
        let image_changed = previous.zip(first).and_then(|(p, n)| {
            if (n >= self.items.len() && n < self.input_items)
                || (n >= p.items.len() && n < p.input_items)
            {
                return None;
            }
            Some(self.image_hashes.as_ref()?.get(&n) != p.image_hashes.as_ref()?.get(&n))
        });
        let tool_change = previous.filter(|p| p.tools != self.tools).and_then(|p| {
            let old = p.tool_items.as_ref()?;
            let new = self.tool_items.as_ref()?;
            let n = old.iter().zip(new).take_while(|(a, b)| a == b).count();
            let reason = match (old.get(n), new.get(n)) {
                (Some(a), Some(b)) if a.0 == b.0 => "schema",
                (Some(_), Some(_)) => "name_or_order",
                (None, Some(_)) => "added",
                (Some(_), None) => "removed",
                _ => return None,
            };
            Some(json!({"index":n,"kind":reason}))
        });
        json!({"body_bytes":self.body_bytes,"first_changed_item":first,"first_changed_tool":tool_change,"image_changed":image_changed,"section_json_bytes":self.sections,
            "body_bytes_delta":body_delta,"section_json_bytes_delta":section_deltas,
            "input_items":self.input_items,"compared_prefix_items":prefix,
            "prefix_scan_capped":self.items.len()<self.input_items || previous.is_some_and(|p|p.items.len()<p.input_items),
            "system_unchanged":previous.map(|p|p.system==self.system),
            "tool_schema_unchanged":previous.map(|p|p.tools==self.tools),
            "first_change":change})
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn body_deltas_are_signed_and_namespace_changes_use_the_inner_tool_index() {
        let first = Shape::from_body(&json!({"input":[{"role":"user","content":"private"}],
            "tools":[{"type":"namespace","tools":[{"name":"read"}]}]}));
        let next = Shape::from_body(&json!({"input":[{"role":"user","content":"private"},
            {"type":"function_call_output","output":"ok"}],
            "tools":[{"type":"namespace","tools":[{"name":"read"},{"name":"private_tool"}]}]}));
        let initial = first.compare(None);
        assert!(
            initial["body_bytes_delta"].is_null() && initial["section_json_bytes_delta"].is_null()
        );
        let same = first.compare(Some(&first));
        assert_eq!(same["body_bytes_delta"], 0);
        let inc = next.compare(Some(&first));
        assert_eq!(inc["first_changed_tool"], json!({"index":1,"kind":"added"}));
        let delta = inc["body_bytes_delta"].as_i64().unwrap();
        assert!(delta > 0);
        let dec = first.compare(Some(&next));
        assert_eq!(dec["body_bytes_delta"], -delta);
        assert_eq!(dec["section_json_bytes_delta"]["current_input"], 0);
        assert_eq!(
            dec["section_json_bytes_delta"]["tool_output"],
            -inc["section_json_bytes"]["tool_output"].as_i64().unwrap()
        );
        assert!(!inc.to_string().contains("private"));
        let mut wire = serde_json::to_value(&next).unwrap();
        assert!(Shape::from_worker(wire.clone()).is_some());
        wire["sections"]["private"] = json!(1);
        assert!(Shape::from_worker(wire).is_none());
    }

    #[test]
    fn long_prefix_is_exact_and_legacy_truncation_stays_unknown() {
        let mut rows = vec![json!({"role":"user","content":"row"}); 400];
        let before = Shape::from_body(&json!({"messages":rows}));
        rows[332]["content"] = json!("edited");
        let after = Shape::from_body(&json!({"messages":rows}));
        assert_eq!(after.compare(Some(&before))["first_changed_item"], 332);
        assert_eq!(before.prefix_key(332), after.prefix_key(332));
        assert_ne!(before.complete_prefix(), after.complete_prefix());
        let mut legacy = before;
        legacy.items.truncate(128);
        let audit = after.compare(Some(&legacy));
        assert_eq!(audit["first_change"], "scan_capped");
        assert!(audit["first_changed_item"].is_null());
    }

    #[test]
    fn legacy_index_missing_the_changed_item_cannot_confirm_image_identity() {
        let short = Shape::from_body(&json!({"messages":[{"role":"user","content":"row"}]}));
        let mut long = Shape::from_body(&json!({"messages":[{"role":"user","content":"row"},
            {"role":"user","content":[{"type":"image_url","image_url":{"url":"fixture"}}]}]}));
        assert_eq!(long.compare(Some(&short))["image_changed"], true);
        long.items.truncate(1);
        let legacy = Shape::from_worker(serde_json::to_value(&long).unwrap()).unwrap();
        assert_eq!(legacy.complete_prefix(), None);
        assert_eq!(legacy.prefix_key(1), short.prefix_key(1));
        for (audit, change) in [
            (legacy.compare(Some(&short)), "append_only"),
            (short.compare(Some(&legacy)), "history_shortened"),
        ] {
            assert_eq!(audit["first_change"], change);
            assert_eq!(audit["first_changed_item"], 1);
            assert_eq!(audit["prefix_scan_capped"], true);
            assert_eq!(audit.get("image_changed"), Some(&Value::Null));
        }
    }

    #[test]
    fn distinguishes_text_and_pixel_changes() {
        let shape = |text: &str, img: &str| {
            Shape::from_body(
                &json!({"messages":[{"role":"user","content":[{"type":"text","text":text},{"type":"image_url","image_url":{"url":img}}]}]}),
            )
        };
        let old = shape("a", "private");
        let text = shape("b", "private").compare(Some(&old));
        assert_eq!(text["image_changed"], false);
        let image = shape("a", "other").compare(Some(&old));
        assert_eq!(image["first_changed_item"], 0);
        assert_eq!(image["image_changed"], true);
        assert!(image["section_json_bytes"]["image"].as_u64().unwrap() > 0);
        assert!(!image.to_string().contains("private"));
        assert!(old.compare(None)["image_changed"].is_null());
        let mut legacy = serde_json::to_value(&old).unwrap();
        legacy.as_object_mut().unwrap().remove("image_hashes");
        let legacy = serde_json::from_value(legacy).unwrap();
        assert!(shape("b", "other").compare(Some(&legacy))["image_changed"].is_null());
    }

    #[test]
    fn reports_changes_without_exporting_text_or_fingerprints() {
        let first = Shape::from_body(
            &json!({"instructions":"SECRET","input":[{"role":"user","content":"one"}],"tools":[{"name":"read"}]}),
        );
        let next = Shape::from_body(
            &json!({"instructions":"SECRET","input":[{"role":"user","content":"one"},{"role":"assistant","content":"two"},{"role":"user","content":"three"}],"tools":[]}),
        );
        let report = next.compare(Some(&first));
        assert_eq!(report["compared_prefix_items"], 1);
        assert_eq!(report["system_unchanged"], true);
        assert_eq!(report["tool_schema_unchanged"], false);
        assert_eq!(
            report["first_changed_tool"],
            json!({"index":0,"kind":"removed"})
        );
        let changed = Shape::from_body(&json!({"tools":[{"name":"read","description":"PRIVATE"}]}));
        let audit = changed.compare(Some(&first));
        assert_eq!(
            audit["first_changed_tool"],
            json!({"index":0,"kind":"schema"})
        );
        assert!(!audit.to_string().contains("PRIVATE"));
        let expanded = Shape::from_body(&json!({"tools":[{"name":"read"},{"name":"PRIVATE"}]}));
        assert_eq!(
            expanded.compare(Some(&first))["first_changed_tool"],
            json!({"index":1,"kind":"added"})
        );
        assert!(!report.to_string().contains("SECRET"));
    }

    #[test]
    fn writing_skips_tool_payloads_invalid_data_and_oversized_lines_then_resumes() {
        let mut signal = WritingSignal::default();
        let mut body = br#": keepalive
data: {"choices":[{"delta":{"tool_calls":[{"arguments":"private"}]}}]}
data: {"type":"response.function_call_arguments.delta","delta":"private"}
data: {"type":"content_block_delta","delta":{"type":"input_json_delta","text":"private"}}
data: {"type":"response.output_text.delta","delta":42}
data: {"choices":[{"delta":{"content":null}}]}
data: not-json
"#
        .to_vec();
        let large = json!({"type":"response.output_text.delta","delta":"x".repeat(64 * 1024)});
        writeln!(body, "data: {large}").unwrap();
        assert_eq!(signal.observe(&body), None);
        body.extend_from_slice(
            b"data: {\"type\":\"response.output_text.delta\",\"delta\":\"ok\"}\n",
        );
        assert_eq!(signal.observe(&body), Some(2));
    }

    #[test]
    fn provider_deltas_count_split_utf8_once_and_retain_throttled_progress() {
        use std::time::{Duration, Instant};
        let text = "\u{4e2d}\u{1f680}";
        for event in [
            json!({"choices":[{"delta":{"content":text}}]}),
            json!({"type":"response.output_text.delta","delta":text}),
            json!({"type":"content_block_delta","delta":{"type":"text_delta","text":text}}),
        ] {
            let mut signal = WritingSignal::default();
            let mut body = Vec::new();
            let line = format!("data: {event}\r");
            for byte in line.bytes() {
                body.push(byte);
                assert_eq!(signal.observe(&body), None);
            }
            body.push(b'\n');
            assert_eq!(signal.observe(&body), Some(2));

            // Pin elapsed time to zero even if the test thread is descheduled.
            signal.last = Some(Instant::now() + Duration::from_secs(60));
            writeln!(body, "{line}").unwrap();
            assert_eq!(signal.observe(&body), None);
            signal.last = Instant::now().checked_sub(Duration::from_secs(1));
            body.push(b'\n');
            assert_eq!(signal.observe(&body), None);
            writeln!(body, "{line}").unwrap();
            assert_eq!(signal.observe(&body), Some(6));
        }
    }
}
