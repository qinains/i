use super::*;

fn reply(content: &str, calls: Value) -> Value {
    json!({"choices":[{"finish_reason":if calls.is_null(){"stop"}else{"tool_calls"},
        "message":{"role":"assistant","content":content,"tool_calls":calls}}],
        "usage":{"input_tokens":100,"cache_read_input_tokens":50,"cache_creation_input_tokens":10,"output_tokens":5}})
}
fn lookup(id: &str, key: &str) -> Value {
    json!({"type":"function","id":id,"function":{"name":"lookup","arguments":json!({"key":key}).to_string()}})
}
#[test]
fn managed_roundtrip_binds_call_ids_and_refuses_duplicate_or_unknown_calls() {
    for protocol in ["responses", "anthropic"] {
        let mut n = 0;
        let s = evaluate("fixture", "high", protocol, &json!({}), true, |data| {
            n += 1;
            let extra = &data["extra_body"];
            assert_eq!(
                extra[if protocol == "responses" {
                    "reasoning"
                } else {
                    "output_config"
                }]["effort"],
                "high"
            );
            if n == 1 {
                Ok(reply("", json!([lookup("x", "B4"), lookup("y", "A7")])))
            } else {
                assert_eq!(
                    data["history"][2],
                    json!({"role":"tool","tool_call_id":"x","content":"59"})
                );
                assert_eq!(data["history"][3]["content"], "137");
                Ok(reply("196", Value::Null))
            }
        })
        .unwrap();
        assert_eq!(s.requests, 2);
        assert_eq!(s.outcomes["roundtrip"], "pass");
        assert_eq!(
            (s.input, s.cached, s.output),
            (Some(320), Some(100), Some(10))
        );
        for mut invalid in [
            lookup("x", "A7"),
            lookup("z", "B4"),
            lookup("y", "C9"),
            Value::Null,
        ] {
            if invalid.is_null() {
                invalid = lookup("y", "A7");
                invalid["function"]["name"] = json!("shell");
            }
            let sample = evaluate("fixture", "auto", protocol, &Value::Null, true, |_| {
                Ok(reply("", json!([lookup("x", "B4"), invalid])))
            })
            .unwrap();
            assert_eq!(sample.requests, 1);
            assert_eq!(sample.outcomes["roundtrip"], "unknown");
        }
    }
}
#[test]
fn probes_bound_cost_and_do_not_persist_native_messages_or_diagnostics() {
    let mut replies = vec![
        reply("3, 2", Value::Null),
        reply("private", json!([lookup("x", "B4")])),
        reply(r#"{"total":354}"#, Value::Null),
        reply(r#"{"total":345}"#, Value::Null),
    ];
    let s = evaluate(
        "fixture",
        "auto",
        "responses",
        &json!({"supports_vision":true}),
        false,
        |_| Ok(replies.pop().unwrap()),
    )
    .unwrap();
    assert_eq!(s.requests, 4);
    for field in ["calculation", "json", "images", "cache", "tools"] {
        assert_eq!(s.outcomes[field], "pass");
    }
    assert!(!json!(s).to_string().contains("private"));
    let failed = evaluate("fixture", "none", "anthropic", &Value::Null, false, |_| {
        anyhow::bail!("private")
    })
    .unwrap();
    assert_eq!(
        (failed.requests, failed.failures, failed.input),
        (1, 1, None)
    );
    assert!(!json!(failed).to_string().contains("private"));
}
