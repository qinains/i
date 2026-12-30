//! Rebase interleaved plain range reads onto visible full receipts.
//! Validate actual results, not paths, timestamps, or cached fingerprints.
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Page {
    results: [Range; 1],
    next: (),
    skipped: usize,
    truncated: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Range {
    path: String,
    total_lines: usize,
    content: String,
}

struct Base {
    id: String,
    args: String,
    range: Range,
}

fn read(message: &Value, reply: &Value) -> Option<Base> {
    let args = super::pair(message, reply, "read")?;
    let id = reply["tool_call_id"].as_str()?;
    let text = reply["content"].as_str()?;
    if !(512..=65536).contains(&text.len())
        || args.len() > 8192
        || reply.as_object()?.len() != 3
        || id.is_empty()
        || id.len() > 128
    {
        return None;
    }
    let Page {
        results: [range],
        next: (),
        skipped: 0,
        truncated: false,
    } = serde_json::from_str(text).ok()?
    else {
        return None;
    };
    Some(Base {
        id: id.into(),
        args: args.into(),
        range,
    })
}

fn delta(base: &Base, now: &Range) -> Option<String> {
    if base.range.total_lines != now.total_lines {
        return None;
    }
    let mut old = base.range.content.split_inclusive('\n');
    let mut changed = String::new();
    let mut last = None;
    for line in now.content.split_inclusive('\n') {
        let prior = old.next()?;
        let (label, _) = line.split_once(": ")?;
        let n = label.parse::<usize>().ok()?;
        if !line.ends_with('\n')
            || !prior.ends_with('\n')
            || prior.split_once(": ")?.0 != label
            || n == 0
            || n > now.total_lines
            || last.is_some_and(|p| p != n - 1)
        {
            return None;
        }
        last = Some(n);
        if prior != line {
            changed.push_str(line);
        }
    }
    if last.is_none() || old.next().is_some() {
        return None;
    }
    let mut result = json!({"base_tool_call":base.id});
    if changed.is_empty() {
        result["unchanged"] = json!(true);
    } else {
        result["replace_numbered_lines"] = Value::String(changed);
    }
    Some(result.to_string())
}

pub(in crate::inference) fn project(rows: &mut [Value]) {
    // At most eight full pages. A delta never becomes an anchor.
    let mut bases = std::collections::VecDeque::<Base>::new();
    let mut i = 0;
    while i + 1 < rows.len() {
        let Some(now) = read(&rows[i], &rows[i + 1]) else {
            bases.clear();
            i += 1;
            continue;
        };
        let content = &mut rows[i + 1]["content"];
        if bases.iter().any(|b| b.id == now.id) {
            bases.clear();
            i += 2;
            continue;
        }
        let matches = |b: &Base| b.args == now.args && b.range.path == now.range.path;
        if let Some(short) = bases
            .iter()
            .find(|b| matches(b))
            .and_then(|b| delta(b, &now.range))
            && short.len() * 10 <= content.as_str().unwrap().len() * 9
        {
            *content = Value::String(short);
        } else {
            bases.retain(|b| !matches(b));
            if bases.len() == 8 {
                bases.pop_front();
            }
            bases.push_back(now);
        }
        i += 2;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pair(id: &str, text: &str) -> [Value; 2] {
        let page = json!({"next":null,"skipped":0,"truncated":false,
            "results":[{"content":text,"path":"file","total_lines":10}]});
        [
            json!({"role":"assistant","content":null,"tool_calls":[{"id":id,"type":"function",
            "function":{"name":"read","arguments":"{}"}}]}),
            json!({"role":"tool","tool_call_id":id,"content":page.to_string()}),
        ]
    }

    #[test]
    fn always_rebase_on_visible_full_receipt() {
        let line = format!("4: {}\n", "x".repeat(900));
        let full = format!("{line}5: original\n");
        let mut rows = [
            pair("a", &full),
            pair("b", &format!("{line}5: changed\n")),
            pair("c", &full),
        ]
        .concat();
        let original = rows.clone();
        project(&mut rows);
        assert_eq!(&rows[..2], &original[..2]);
        assert_eq!(
            rows[3]["content"],
            json!({"base_tool_call":"a","replace_numbered_lines":"5: changed\n"}).to_string()
        );
        assert_eq!(
            rows[5]["content"],
            json!({"base_tool_call":"a","unchanged":true}).to_string()
        );
        let mut folded = original[2..].to_vec();
        project(&mut folded);
        assert_eq!(folded[1], original[3]);
        assert!(folded[3]["content"].as_str().unwrap().contains("\"b\""));
    }

    #[test]
    fn interleaved_ranges_retain_only_full_visible_anchors() {
        let range = |n: usize, id: &str| {
            let mut rows = pair(id, &format!("1: {}\n", "x".repeat(900)));
            rows[0]["tool_calls"][0]["function"]["arguments"] = json!(format!("{{\"start\":{n}}}"));
            rows
        };
        let mut rows: Vec<_> = (0..9).flat_map(|i| range(i, &format!("r{i}"))).collect();
        rows.extend(range(3, "hit"));
        rows.extend(range(0, "evicted"));
        rows.extend(range(2, "r3"));
        rows.extend(range(3, "ambiguous"));
        project(&mut rows);
        assert_eq!(
            rows[19]["content"],
            json!({"base_tool_call":"r3","unchanged":true}).to_string()
        );
        for i in [21, 23, 25] {
            assert!(rows[i]["content"].as_str().unwrap().contains("results"));
        }
    }

    #[test]
    fn ambiguous_or_interrupted_reads_stay_full() {
        let line = format!("4: {}\n", "x".repeat(900));
        let full = format!("{line}5: original\n");
        let a = pair("a", &full);
        let b = pair("b", &full);
        let unchanged = |mut rows: Vec<Value>| {
            let copy = rows.clone();
            project(&mut rows);
            assert_eq!(rows, copy);
        };
        for barrier in ["user", "system", "tool"] {
            let mut rows = a.to_vec();
            rows.push(json!({"role":barrier}));
            rows.extend(b.clone());
            unchanged(rows);
        }
        for id in ["a", "", "x".repeat(129).as_str()] {
            unchanged([a.clone(), pair(id, &full)].concat());
        }
        for args in ["{\"start\":4}".to_owned(), "x".repeat(8193)] {
            let mut other = b.clone();
            other[0]["tool_calls"][0]["function"]["arguments"] = json!(args);
            unchanged([a.clone(), other].concat());
        }
        for (key, value) in [
            ("path", json!("different")),
            ("total_lines", json!(12)),
            ("version", json!("track")),
        ] {
            let mut other = b.clone();
            let mut page: Value =
                serde_json::from_str(other[1]["content"].as_str().unwrap()).unwrap();
            page["results"][0][key] = value;
            other[1]["content"] = json!(page.to_string());
            unchanged([a.clone(), other].concat());
        }
        for malformed in [
            format!("{line}6: gap\n"),
            full.replace("4: ", "0: "),
            full.replace("4: ", "11: "),
        ] {
            unchanged([pair("a", &malformed), pair("b", &malformed)].concat());
        }
        unchanged([pair("a", full.trim_end()), b.clone()].concat());
        for other in [
            line.clone(),
            format!("{line}5: original\n6: new\n"),
            format!("{line}6: gap\n"),
            format!("{line}5: missing newline"),
            format!("4: {}\n5: {}\n", "y".repeat(900), "z".repeat(900)),
        ] {
            unchanged([a.clone(), pair("b", &other)].concat());
        }
        for (index, key, value) in [
            (0, "signature", json!("opaque")),
            (1, "extra", json!(true)),
            (1, "tool_call_id", json!("wrong")),
            (1, "content", json!("ERROR")),
        ] {
            let mut bad = b.clone();
            bad[index][key] = value;
            unchanged([a.clone(), bad].concat());
        }
        for (key, value) in [
            ("truncated", json!(true)),
            ("next", json!(1)),
            ("skipped", json!(1)),
            ("extra", json!("marker")),
        ] {
            let mut bad = b.clone();
            let mut page: Value =
                serde_json::from_str(bad[1]["content"].as_str().unwrap()).unwrap();
            page[key] = value;
            bad[1]["content"] = json!(page.to_string());
            unchanged([a.clone(), bad].concat());
        }
        let mut write = b.clone();
        write[0]["tool_calls"][0]["function"]["name"] = json!("edit");
        unchanged([a, write, b].concat());
    }
}
