//! Shorten completed delegations using visible reads and lossless patch briefs.
//! Only the outgoing plain chat view changes, never an executable call or receipt.
use super::*;
pub(super) mod reads;

pub(super) fn project(rows: &mut [Value]) {
    let mut previous = None;
    for end in 1..rows.len() {
        if matches!(rows[end]["role"].as_str(), Some("user" | "system")) {
            previous = None;
        }
        if rows[end]["role"] != "tool"
            || rows[end - 1]["tool_calls"][0]["function"]["name"] != fleet::delegate::TOOL
        {
            continue;
        }
        let shorter = review(&rows[end - 1], &rows[end], &mut previous)
            .or_else(|| arguments(&rows[end.checked_sub(3)?..=end]));
        if let Some(shorter) = shorter {
            rows[end - 1]["tool_calls"][0]["function"]["arguments"] = Value::String(shorter);
        }
    }
}

// Keep the first visible patch self-contained. Only a zero-change receipt
// naming that exact patch can refer back to it, never a partial review.
fn review(
    message: &Value,
    reply: &Value,
    previous: &mut Option<(String, String)>,
) -> Option<String> {
    let raw = pair(message, reply, fleet::delegate::TOOL)?;
    let content = reply["content"].as_str()?;
    if raw.len() > 65536 || content.len() > 131072 {
        return None;
    }
    let mut args: Value = serde_json::from_str(raw).ok()?;
    if args["review"] != true {
        return None;
    }
    let receipt: Value = serde_json::from_str(content).ok()?;
    let (patch, files) = fleet::delegate::Batch::history_patch(&args)?;
    let replacement = match receipt["results"].as_array()?.as_slice() {
        [result] if result["state"] == "review" && result["review"]["conclusion"].is_string() => {
            let name = receipt["fleet"].as_str()?;
            let id = name.strip_prefix("auto-")?;
            if id.len() != 32 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
                return None;
            }
            *previous = Some((name.to_owned(), patch.clone()));
            patch
        }
        [] => {
            let (name, prior) = previous.as_ref()?;
            let delta = &receipt["delta"];
            if prior != &patch
                || delta["since"] != *name
                || delta["added"] != 0
                || delta["changed"] != 0
                || delta["removed"] != 0
                || delta["unchanged"] != files
                || args.get("since").is_some_and(|id| id != name)
            {
                return None;
            }
            format!("[history: same patch as {name}]")
        }
        _ => return None,
    };
    if args["context"] == replacement {
        return None;
    }
    args["context"] = Value::String(replacement);
    let shorter = args.to_string();
    (shorter.len() < raw.len()).then_some(shorter)
}

fn pair<'a>(message: &'a Value, reply: &Value, name: &str) -> Option<&'a str> {
    let [call] = message["tool_calls"].as_array()?.as_slice() else {
        return None;
    };
    let function = &call["function"];
    // Unknown provider fields can contain signatures or opaque replay data.
    if message["role"] != "assistant"
        || reply["role"] != "tool"
        || !message
            .as_object()?
            .keys()
            .all(|k| matches!(k.as_str(), "role" | "content" | "tool_calls" | "_usage"))
        || !message["content"].is_null()
        || call.as_object()?.len() != 3
        || call["type"] != "function"
        || call["id"].as_str()? != reply["tool_call_id"].as_str()?
        || function.as_object()?.len() != 2
        || function["name"] != name
    {
        return None;
    }
    function["arguments"].as_str()
}

fn arguments(rows: &[Value]) -> Option<String> {
    pair(&rows[0], &rows[1], "read")?;
    let raw = pair(&rows[2], &rows[3], fleet::delegate::TOOL)?;
    let read = rows[1]["content"].as_str()?;
    let receipt = rows[3]["content"].as_str()?;
    if !(128..=65536).contains(&raw.len()) || read.len() > 65536 || receipt.len() > 131072 {
        return None;
    }
    let mut args: Value = serde_json::from_str(raw).ok()?;
    if args
        .as_object()?
        .keys()
        .any(|k| !matches!(k.as_str(), "tasks" | "context" | "related"))
    {
        return None;
    }
    let related = args["related"] == true;
    let tasks = args["tasks"].as_array_mut()?;
    let receipt: Value = serde_json::from_str(receipt).ok()?;
    let results = receipt["results"].as_array()?;
    if !(1..=8).contains(&tasks.len())
        || !receipt["fleet"].as_str()?.starts_with("auto-")
        || results.iter().any(|r| r["state"] != "review")
    {
        return None;
    }
    if results.len() == tasks.len() {
        if results.iter().any(|r| !r["answer"].is_string()) {
            return None;
        }
    } else {
        if !related || !(2..tasks.len()).contains(&results.len()) {
            return None;
        }
        let mut next = 1;
        for result in results {
            let answers = result["answers"].as_array()?;
            if !(1..=3).contains(&answers.len()) {
                return None;
            }
            for answer in answers {
                if answer["task"] != next || !answer["answer"].is_string() {
                    return None;
                }
                next += 1;
            }
        }
        if next != tasks.len() + 1 {
            return None;
        }
    }
    let page: Value = serde_json::from_str(read).ok()?;
    let mut changed = false;
    for (i, row) in page["results"].as_array()?.iter().take(16).enumerate() {
        if row["delta"] == true || !row["error"].is_null() {
            continue;
        }
        let text = row["content"].as_str()?;
        if text.len() < 128 {
            continue;
        }
        let mut plain = String::new();
        let mut previous = None;
        for line in text.split_inclusive('\n') {
            let (number, body) = line.split_once(": ")?;
            let n = number.parse::<u32>().ok()?;
            if !line.ends_with('\n') || n == 0 || previous.is_some_and(|last| n - 1 != last) {
                return None;
            }
            previous = Some(n);
            plain.push_str(body);
        }
        if plain.len() < 128 {
            continue;
        }
        let marker = format!("[copy: prior read item {}, unnumbered]", i + 1);
        let quoted = serde_json::to_string(&plain).ok()?;
        for task in tasks.iter_mut() {
            let original = task.as_str()?;
            let shorter = if original.contains(&plain) {
                original.replace(&plain, &marker)
            } else if original.contains(&quoted) {
                original.replace(&quoted, &format!("\"{marker}\""))
            } else {
                continue;
            };
            *task = Value::String(shorter);
            changed = true;
        }
    }
    if !changed {
        return None;
    }
    let shorter = serde_json::to_string(&args).ok()?;
    (shorter.len() < raw.len()).then_some(shorter)
}

#[test]
fn review_projection_requires_the_same_visible_patch_and_complete_receipts() {
    let name = format!("auto-{}", "a".repeat(32));
    let patch = (0..6).map(|i|format!(
        "diff --git a/m{i} b/m{i}\nindex abc..de{i} 100644\n--- a/m{i}\n+++ b/m{i}\n@@ -1 +1 @@\n-old{i}\n+shared\n"
    )).collect::<String>();
    let args = json!({"review":true,"tasks":["inspect"],"context":patch});
    let call = |id: &str, input: &Value| {
        json!({"role":"assistant","content":null,
        "tool_calls":[{"id":id,"type":"function","function":{"name":fleet::delegate::TOOL,"arguments":input.to_string()}}]})
    };
    let tool = |id: &str, receipt: &Value| json!({"role":"tool","tool_call_id":id,"content":receipt.to_string()});
    let first = json!({"fleet":name,"results":[{"state":"review","review":{"conclusion":"checked","risks":[],"evidence":[],"remaining":[]}}]});
    let delta = json!({"since":name,"changed":0,"added":0,"removed":0,"unchanged":6});
    let repeat = |delta: &Value| tool("b", &json!({"delta":delta,"results":[]}));
    let mut again = args.clone();
    again["since"] = json!(name);
    let rows = vec![
        call("a", &args),
        tool("a", &first),
        call("b", &again),
        repeat(&delta),
    ];
    let view = |rows: &[Value]| {
        let mut wire = provider_history(rows, &Value::Null);
        project(wire.as_array_mut().unwrap());
        wire
    };
    let projected = view(&rows);
    let arguments = |row: &Value| {
        serde_json::from_str::<Value>(
            row["tool_calls"][0]["function"]["arguments"]
                .as_str()
                .unwrap(),
        )
        .unwrap()
    };
    let mut expected = again.clone();
    expected["context"] = json!(format!("[history: same patch as {name}]"));
    assert_eq!(arguments(&projected[2]), expected);
    assert_eq!(arguments(&rows[0]), args);
    assert_eq!(arguments(&rows[2]), again);
    assert_eq!(projected[1], rows[1]);
    assert_eq!(projected[3], rows[3]);
    assert_eq!(view(&rows[2..]), json!(rows[2..]));
    assert_eq!(view(&rows[..1]), json!(rows[..1]));
    assert_eq!(view(projected.as_array().unwrap()), projected);
    for (field, value) in [
        ("changed", json!(1)),
        ("removed", json!(1)),
        ("added", json!(1)),
        ("unchanged", json!(5)),
        ("since", json!("other")),
    ] {
        let mut bad = rows.clone();
        let mut changed = delta.clone();
        changed[field] = value;
        bad[3] = repeat(&changed);
        assert_eq!(view(&bad)[2], bad[2]);
    }
    for (key, value) in [
        ("context", json!(patch.replace("old3", "moved"))),
        ("since", json!(format!("auto-{}", "b".repeat(32)))),
    ] {
        let mut bad = rows.clone();
        let mut changed = again.clone();
        changed[key] = value;
        bad[2] = call("b", &changed);
        assert_eq!(view(&bad)[2], bad[2]);
    }
    let mut split = rows.clone();
    split.insert(2, json!({"role":"user","content":"new task"}));
    assert_eq!(view(&split)[3], rows[2]);
    let mut signed = rows.clone();
    signed[0]["tool_calls"][0]["extra_content"] = json!({"signature":"opaque"});
    assert_eq!(view(&signed), json!(signed));
    for (i, key, value) in [
        (0, "_responses_output", json!([])),
        (1, "tool_call_id", json!("wrong")),
        (1, "content", json!("error")),
        (1, "content", json!("x".repeat(131073))),
    ] {
        let mut bad = rows.clone();
        bad[i][key] = value;
        assert_eq!(view(&bad), json!(bad));
    }
    for invalid in [
        json!("auto-short"),
        json!(format!("auto-{}", "z".repeat(32))),
    ] {
        let mut malformed = first.clone();
        malformed["fleet"] = invalid;
        let mut bad = rows.clone();
        bad[1] = tool("a", &malformed);
        assert_eq!(view(&bad), json!(bad));
    }
    for invalid in [
        json!({"state":"pending"}),
        json!({"state":"review","review":null}),
    ] {
        let mut bad = rows.clone();
        bad[1] = tool("a", &json!({"fleet":name,"results":[invalid]}));
        assert_eq!(view(&bad), json!(bad));
    }
    for (field, value) in [
        ("background", json!(true)),
        (
            "evidence",
            json!([{"path":"file","start_line":1,"end_line":2}]),
        ),
        ("context", json!("not a patch")),
        ("context", json!("x".repeat(65537))),
        ("unknown", json!(true)),
    ] {
        let mut invalid = args.clone();
        invalid[field] = value;
        let bad = vec![call("a", &invalid), rows[1].clone()];
        assert_eq!(view(&bad), json!(bad));
    }
}

#[test]
fn only_complete_plain_pairs_elide_exact_copies_in_the_outgoing_view() {
    let source = format!("{}\nlet name = \"abc\";\n", "x".repeat(160));
    let numbered = format!("8: {}9: let name = \"abc\";\n", "x".repeat(160) + "\n");
    let page = json!({"results":[{"delta":true},{"error":"missing"},{"content":"1: ok\n"},
        {"content":(1..=24).map(|i|format!("{i}: x\n")).collect::<String>()},
        {"content":numbered}]});
    let args = json!({"tasks":[format!("Check: {source}"),json!({"body":source}).to_string(),"other"],"context":"shared"});
    let receipt =
        json!({"fleet":"auto-sample","results":vec![json!({"state":"review","answer":"ok"});3]});
    let call = |name: &str, id: &str, args: &Value| {
        json!({"role":"assistant","content":null,"_usage":{},
        "tool_calls":[{"id":id,"type":"function","function":{"name":name,"arguments":args.to_string()}}]})
    };
    let rows = vec![
        call("read", "r", &json!({})),
        json!({"role":"tool","tool_call_id":"r","content":page.to_string()}),
        call(fleet::delegate::TOOL, "d", &args),
        json!({"role":"tool","tool_call_id":"d","content":receipt.to_string()}),
    ];
    let mut view = provider_history(&rows, &Value::Null);
    project(view.as_array_mut().unwrap());
    let projected: Value = serde_json::from_str(
        view[2]["tool_calls"][0]["function"]["arguments"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(
        projected["tasks"][0],
        "Check: [copy: prior read item 5, unnumbered]"
    );
    assert_eq!(
        projected["tasks"][1],
        r#"{"body":"[copy: prior read item 5, unnumbered]"}"#
    );
    assert_eq!(projected["tasks"][2], "other");
    assert_eq!(projected["context"], "shared");
    assert_eq!(
        rows[2]["tool_calls"][0]["function"]["arguments"],
        args.to_string()
    );
    for i in [0, 1, 3] {
        assert_eq!(view[i], rows[i]);
    }
    for (i, key, replace) in [
        (0, "role", json!("user")),
        (0, "tool_calls", json!([])),
        (1, "role", json!("user")),
        (1, "tool_call_id", json!("wrong")),
        (2, "_responses_output", json!([])),
        (2, "content", json!("reasoning")),
        (3, "content", json!("ERROR")),
        (
            3,
            "content",
            json!(json!({"fleet":"auto-sample","results":[]}).to_string()),
        ),
        (
            1,
            "content",
            json!(
                json!({"results":[{"content":format!("1: {}\n3: gap\n","x".repeat(160))}]})
                    .to_string()
            ),
        ),
        (
            1,
            "content",
            json!(json!({"results":[{"content":numbered.replace("abc","abd")}]}).to_string()),
        ),
    ] {
        let mut bad = rows.clone();
        bad[i][key] = replace;
        assert!(arguments(&bad).is_none());
    }
    let mut signed = rows.clone();
    signed[2]["tool_calls"][0]["extra_content"] = json!({"signature":"opaque"});
    assert!(arguments(&signed).is_none());
    let mut grouped = rows.clone();
    let mut related = args.clone();
    related["related"] = json!(true);
    grouped[2] = call(fleet::delegate::TOOL, "d", &related);
    let mut receipt = json!({"fleet":"auto-sample","results":[
        {"state":"review","answers":[{"task":1,"answer":"ok"},{"task":2,"answer":"ok"}]},
        {"state":"review","answers":[{"task":3,"answer":"ok"}]}]});
    grouped[3]["content"] = json!(receipt.to_string());
    assert!(arguments(&grouped).is_some());
    for bad in [json!([{"task":2,"answer":"ok"}]), json!([])] {
        receipt["results"][1]["answers"] = bad;
        grouped[3]["content"] = json!(receipt.to_string());
        assert!(arguments(&grouped).is_none());
    }
    receipt["results"][0]["answers"]
        .as_array_mut()
        .unwrap()
        .pop();
    receipt["results"][1]["answers"] = json!([{"task":2,"answer":"ok"}]);
    grouped[3]["content"] = json!(receipt.to_string());
    assert!(arguments(&grouped).is_none());
    for extra in [
        json!({"tasks":["tiny"]}),
        json!({"tasks":args["tasks"],"review":true}),
    ] {
        let mut bad = rows.clone();
        bad[2] = call(fleet::delegate::TOOL, "d", &extra);
        assert!(arguments(&bad).is_none());
    }
}
