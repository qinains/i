//! Local debug view. No message bodies, identifiers, arguments or hashes cross
//! the inspection boundary. Positions are one-based within each displayed view.
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};
use std::io::{self, Write};

// Keep both ends of large views within the 48 KiB inspection frame limit.
const EDGE: usize = 240;

struct Size(usize);
impl Write for Size {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0 += buf.len();
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn kind(item: &Value) -> &'static str {
    match item["type"].as_str() {
        Some("function_call" | "custom_tool_call") => "call",
        Some("function_call_output" | "custom_tool_call_output") => "tool",
        Some("reasoning") => "reason",
        _ => match item["role"].as_str() {
            Some("user") => "user",
            Some("assistant") if item["tool_calls"].is_array() => "call",
            Some("assistant") => "reply",
            Some("tool") => "tool",
            Some("system" | "developer") => "system",
            _ => "other",
        },
    }
}

fn side<'a>(items: impl ExactSizeIterator<Item = &'a Value>, links: &[usize]) -> Value {
    let total = items.len();
    let mut size = Size(0);
    let mut rows = Vec::new();
    for (i, item) in items.enumerate() {
        let start = size.0;
        serde_json::to_writer(&mut size, item).expect("JSON value into byte counter");
        if i < EDGE || total - i <= EDGE {
            rows.push(json!([
                i + 1,
                kind(item),
                size.0 - start,
                links.get(i).copied().unwrap_or(0)
            ]));
        }
    }
    json!({"total":total,"bytes":size.0,"rows":rows})
}

pub(super) fn compare(
    event: &'static str,
    before: &[Value],
    after: &[Value],
    tail: &[Value],
) -> Value {
    // Match exact JSON values in occurrence order, including duplicates. The
    // separately appended tail never consumes a match, even for equal values.
    let mut positions = HashMap::<&Value, VecDeque<usize>>::new();
    for (i, row) in before.iter().enumerate() {
        positions.entry(row).or_default().push_back(i);
    }
    let mut forward = vec![0; before.len()];
    let mut backward = vec![0; after.len()];
    let mut retained = 0;
    for (i, row) in after.iter().enumerate() {
        if let Some(j) = positions.get_mut(row).and_then(VecDeque::pop_front) {
            forward[j] = i + 1;
            backward[i] = j + 1;
            retained += 1;
        }
    }
    json!({"event":event,"retained":retained,
        "before":side(before.iter(), &forward),
        "after":side((0..after.len()+tail.len()).map(|i| if i < after.len() {&after[i]} else {&tail[i-after.len()]}), &backward),
        "tail":tail.len()})
}

pub(super) fn emit(trace: &Value) {
    crate::support::net_sample("debug.fold", trace);
}

// Projection row zero is the non-editable system instruction, not a working item.
pub(super) fn projected(event: &'static str, before: &[Value], after: &[Value]) {
    if before != after {
        emit(&compare(
            event,
            before.get(1..).unwrap_or_default(),
            after.get(1..).unwrap_or_default(),
            &[],
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matching_does_not_reuse_duplicates_or_expose_content() {
        let a = json!({"role":"user","content":"text 中文"});
        let b = json!({"role":"assistant","content":"sensitive"});
        let c = json!({"type":"private-type","role":"private-role"});
        let before = [a.clone(), b.clone(), a.clone(), c.clone()];
        let after = [b, a.clone(), a.clone(), a];
        let v = compare("edit", &before, &after, &[c]);
        assert_eq!(v["retained"], 3);
        assert_eq!(
            v["before"]["rows"][0],
            json!([1, "user", serde_json::to_vec(&before[0]).unwrap().len(), 2])
        );
        assert_eq!(v["after"]["rows"][0][3], 2);
        assert_eq!(v["after"]["rows"][2][3], 3);
        assert_eq!(v["after"]["rows"][3][3], 0);
        assert_eq!(v["before"]["rows"][3][3], 0);
        assert_eq!(v["after"]["rows"][4][1], "other");
        assert_eq!(v["tail"], 1);
        assert_eq!(v["after"]["total"], 5);
        for secret in ["text", "中文", "sensitive", "private"] {
            assert!(!v.to_string().contains(secret));
        }
    }

    #[test]
    fn large_views_count_unshown_items_and_preserve_cross_gap_links() {
        let rows: Vec<_> = (0..4096)
            .map(|id| json!({"type":"reasoning","id":id}))
            .collect();
        let mut next = rows.clone();
        next.swap(0, 2048);
        let v = compare("fold", &rows, &next, &[]);
        assert_eq!(v["retained"], 4096);
        assert_eq!(
            v["before"]["bytes"],
            serde_json::to_vec(&rows).unwrap().len() - rows.len() - 1
        );
        assert_eq!(v["before"]["rows"][0][3], 2049);
        assert_eq!(v["after"]["rows"][EDGE * 2 - 1][0], 4096);
        assert_eq!(v["after"]["rows"].as_array().unwrap().len(), EDGE * 2);
        assert!(v.to_string().len() < 47 * 1024);
        assert_eq!(
            compare("edit", &[], &[], &[])["before"],
            json!({"bytes":0,"rows":[],"total":0})
        );
    }

    #[test]
    fn types_are_a_fixed_vocabulary() {
        for (row, label) in [
            (json!({"role":"assistant","tool_calls":[{}]}), "call"),
            (json!({"role":"assistant"}), "reply"),
            (json!({"role":"developer"}), "system"),
            (json!({"role":"tool"}), "tool"),
            (json!({"type":"function_call"}), "call"),
            (json!({"type":"function_call_output"}), "tool"),
        ] {
            assert_eq!(kind(&row), label);
        }
    }
}
