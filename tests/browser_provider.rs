use i::browser::provider::BrowserConfig;
use serde_json::json;

#[test]
fn request_preserves_history_and_excludes_credentials() {
    let cfg: BrowserConfig = serde_json::from_value(
        json!({"base_url":"http://localhost:1234/v1/","model":"test","api_key":"SECRET"}),
    )
    .unwrap();
    assert_eq!(
        cfg.endpoint().unwrap(),
        "http://localhost:1234/v1/chat/completions"
    );
    let body = cfg
        .body(&[json!({"role":"assistant","content":null,"reasoning_content":"opaque"})])
        .unwrap();
    assert_eq!(body["messages"][0]["reasoning_content"], "opaque");
    assert!(!body.to_string().contains("SECRET"));
    assert!(
        !body["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["function"]["name"] == "shell")
    );
}
#[test]
fn openai_outbound_history_removes_provider_private_metadata_without_mutating_history() {
    let cfg: BrowserConfig =
        serde_json::from_value(json!({"base_url":"https://api.example/v1","model":"test"}))
            .unwrap();
    let history = vec![
        json!({"role":"assistant","content":"public text","reasoning_content":"public reasoning","_anthropic_content":[{"type":"thinking","thinking":"private reasoning","signature":"private signature"}],"_future_provider_metadata":{"secret":"private"}}),
    ];
    let body = cfg.body(&history).unwrap();
    assert_eq!(
        body["messages"][0],
        json!({"role":"assistant","content":"public text"})
    );
    assert!(
        body["messages"][1]["content"]
            .as_str()
            .unwrap()
            .contains("earlier reasoning")
    );
    assert_eq!(history[0]["reasoning_content"], "public reasoning");
    assert!(history[0].get("_anthropic_content").is_some());
    assert!(!body.to_string().contains("private"));
}
#[test]
fn browser_switch_preserves_pairs_and_does_not_modify_source() {
    let cfg: BrowserConfig = serde_json::from_value(
        json!({"base_url":"https://api.example/v1","model":"test","protocol":"anthropic"}),
    )
    .unwrap();
    let history = vec![
        json!({"role":"user","content":"go"}),
        json!({"role":"assistant","content":"looking","_responses_output":[{"type":"reasoning","encrypted_content":"opaque-old"}],"tool_calls":[{"id":"call|1","type":"function","function":{"name":"read","arguments":"{}"}}]}),
        json!({"role":"tool","tool_call_id":"call|1","content":"saved result"}),
        json!({"role":"user","content":"continue"}),
    ];
    let body = cfg.body(&history).unwrap();
    let id = body["messages"][1]["content"][1]["id"].as_str().unwrap();
    assert!(!id.contains('|'));
    assert_eq!(body["messages"][2]["content"][0]["tool_use_id"], id);
    assert!(body.to_string().contains("saved result"));
    assert!(!body.to_string().contains("opaque-old"));
    assert_eq!(history[2]["tool_call_id"], "call|1");
    assert!(history[1].get("_responses_output").is_some());
}

#[test]
fn browser_configuration_rejects_unsupported_protocols_and_invalid_limits() {
    for changes in [
        json!({"protocol":"unsupported"}),
        json!({"reasoning_effort":"ultra"}),
        json!({"max_tokens":0}),
        json!({"base_url":"https://user:pass@example.test"}),
        json!({"base_url":"javascript:bad"}),
    ] {
        let mut value =
            json!({"base_url":"https://example.test/v1","model":"test","api_key":"key"});
        value
            .as_object_mut()
            .unwrap()
            .extend(changes.as_object().unwrap().clone());
        let cfg: BrowserConfig = serde_json::from_value(value).unwrap();
        assert!(cfg.validate().is_err());
    }
}

#[test]
fn local_helper_transport_accepts_only_a_canonical_token_bound_loopback_endpoint() {
    let settings = json!({"base_url":"http://127.0.0.1:12345/v1/responses","model":"fixture",
        "transport":"plugin","protocol":"responses","api_key":"a".repeat(32),"stream":true});
    let cfg: BrowserConfig = serde_json::from_value(settings.clone()).unwrap();
    cfg.validate().unwrap();
    assert_eq!(
        cfg.endpoint().unwrap(),
        "http://127.0.0.1:12345/v1/responses"
    );
    for (key, value) in [
        ("base_url", json!("http://127.1:12345/v1/responses")),
        ("base_url", json!("http://127.0.0.1:012345/v1/responses")),
        ("base_url", json!("http://127.0.0.1:12345/v1/messages")),
        ("base_url", json!("https://127.0.0.1:12345/v1/responses")),
        ("api_key", json!("a".repeat(31))),
        ("relay_token", json!("fixture")),
        ("custom_headers", json!("{}")),
        ("stream", json!(false)),
    ] {
        let mut invalid = settings.clone();
        invalid[key] = value;
        let cfg: BrowserConfig = serde_json::from_value(invalid).unwrap();
        assert!(cfg.validate().is_err(), "{key}");
    }
}

#[test]
fn responses_replays_only_validated_native_output() {
    let cfg: BrowserConfig = serde_json::from_value(json!({
        "base_url":"https://api.example", "model":"fixture", "protocol":"responses",
        "reasoning_effort":"high", "max_tokens":4096, "api_key":"SECRET"
    }))
    .unwrap();
    assert_eq!(cfg.endpoint().unwrap(), "https://api.example/v1/responses");
    let output = json!([
        {"type":"reasoning","id":"rs_1","summary":[],"encrypted_content":"opaque"},
        {"type":"function_call","id":"fc_1","call_id":"call_1","name":"write","arguments":"{}","status":"completed"}
    ]);
    let response = json!({"object":"response","status":"completed","output":output});
    let normalized = cfg.normalize_response(response.clone()).unwrap();
    let mut history = vec![
        json!({"role":"user","content":"hello"}),
        normalized["choices"][0]["message"].clone(),
        json!({"role":"tool","tool_call_id":"call_1","content":"ok"}),
    ];
    let body = cfg.body(&history).unwrap();
    assert_eq!(body["store"], false);
    assert_eq!(body["max_output_tokens"], 4096);
    assert_eq!(body["reasoning"]["effort"], "high");
    assert_eq!(body["input"][1], output[0]);
    assert_eq!(body["input"][2], output[1]);
    assert_eq!(body["input"][3]["call_id"], "call_1");
    assert!(
        body["tools"]
            .as_array()
            .unwrap()
            .iter()
            .all(|tool| tool["strict"] == false)
    );
    assert!(!body.to_string().contains("SECRET"));
    history[1]["_responses_output"][1]["arguments"] = json!("{\"path\":\"forged\"}");
    assert!(cfg.body(&history).is_err());
    for (path, value) in [
        ("/status", json!("incomplete")),
        ("/output/1/name", json!("shell")),
        ("/output/1/arguments", json!("[]")),
    ] {
        let mut bad = response.clone();
        *bad.pointer_mut(path).unwrap() = value;
        assert!(cfg.normalize_response(bad).is_err());
    }
}

#[test]
fn anthropic_roundtrip_preserves_opaque_blocks_and_native_tools() {
    let cfg: BrowserConfig = serde_json::from_value(
        json!({"base_url":"https://api.example","model":"test","protocol":"anthropic"}),
    )
    .unwrap();
    assert_eq!(cfg.endpoint().unwrap(), "https://api.example/v1/messages");
    let blocks = json!([{"type":"thinking","thinking":"private","signature":"opaque"},{"type":"tool_use","id":"t1","name":"write","input":{"path":"a","content":"ok"}}]);
    let normalized = cfg
        .normalize_response(
            json!({"type":"message","role":"assistant","content":blocks,"stop_reason":"tool_use"}),
        )
        .unwrap();
    let body = cfg
        .body(&[
            json!({"role":"system","content":"instructions"}),
            json!({"role":"user","content":"task"}),
            normalized["choices"][0]["message"].clone(),
            json!({"role":"tool","tool_call_id":"t1","content":"ok"}),
        ])
        .unwrap();
    assert_eq!(body["system"][0]["text"], "instructions");
    assert_eq!(body["messages"][1]["content"], blocks);
    assert_eq!(body["messages"][2]["content"][0]["tool_use_id"], "t1");
    assert!(body["tools"][0]["input_schema"].is_object());
    assert!(body["max_tokens"].is_number());
}

#[test]
fn anthropic_rejects_incomplete_or_unsupported_batches_before_dispatch() {
    let cfg: BrowserConfig = serde_json::from_value(
        json!({"base_url":"https://api.example/v1/messages","model":"test","protocol":"anthropic"}),
    )
    .unwrap();
    for (reason, blocks) in [
        ("max_tokens", json!([])),
        (
            "end_turn",
            json!([{"type":"tool_use","id":"a","name":"write","input":{}}]),
        ),
        ("tool_use", json!([])),
        (
            "tool_use",
            json!([{"type":"tool_use","id":"a","name":"shell","input":{}}]),
        ),
        (
            "tool_use",
            json!([{"type":"tool_use","id":"a","name":"write","input":{}},{"type":"tool_use","id":"a","name":"read","input":{}}]),
        ),
    ] {
        assert!(
            cfg.normalize_response(
                json!({"type":"message","role":"assistant","content":blocks,"stop_reason":reason})
            )
            .is_err()
        );
    }
}
#[test]
fn deepseek_thinking_controls_are_explicit_and_not_sent_to_other_providers() {
    for effort in ["default", "none", "low", "high", "max"] {
        let mut config: i::browser::provider::BrowserConfig = serde_json::from_value(json!({
            "base_url":"https://api.deepseek.com", "model":"deepseek-flash", "max_tokens":393216, "reasoning_effort":effort
        })).unwrap();
        let body = config.body(&[]).unwrap();
        assert_eq!(body["max_tokens"], 393216);
        if effort == "default" {
            assert!(body.get("thinking").is_none());
            assert!(body.get("reasoning_effort").is_none());
        } else {
            assert_eq!(body["reasoning_effort"], effort);
            assert_eq!(
                body["thinking"]["type"],
                if effort == "none" {
                    "disabled"
                } else {
                    "enabled"
                }
            );
        }
        config.base_url = "https://api.other.example/v1".into();
        let body = config.body(&[]).unwrap();
        assert!(body.get("thinking").is_none());
        assert!(body.get("reasoning_effort").is_none());
    }
}
#[test]
fn deepseek_maximum_is_bounded_and_uses_documented_token_parameter() {
    let mut config: BrowserConfig = serde_json::from_value(json!({"base_url":"https://api.deepseek.com","model":"deepseek-flash","max_tokens":393216,"use_max_tokens":false})).unwrap();
    let body = config.body(&[]).unwrap();
    assert_eq!(body["max_tokens"], 393216);
    assert!(body.get("max_completion_tokens").is_none());
    config.max_tokens = 393217;
    assert!(config.validate().is_err());
}

#[test]
fn browser_accepts_ui_configuration_but_rejects_reserved_custom_headers() {
    let value = json!({"base_url":"https://example.test/v1","model":"test","language":"zh-CN","reasoning_effort":"default","custom_headers":"{\"X-Project\":\"test\"}"});
    let mut cfg: BrowserConfig = serde_json::from_value(value).unwrap();
    cfg.validate().unwrap();
    for raw in [
        "[]",
        "{\"Authorization\":\"secret\"}",
        "{\"X-Harness-Token\":\"secret\"}",
        "{\"X-Test\":1}",
        "{\"X-Test\":\"a\\r\\nb\"}",
    ] {
        cfg.custom_headers = raw.into();
        assert!(cfg.validate().is_err(), "accepted {raw}");
    }
}

#[test]
fn browser_rejects_unknown_ui_language_and_bounds_steps() {
    for change in [
        json!({"language":"unknown"}),
        json!({"max_steps":0}),
        json!({"max_steps":33}),
    ] {
        let mut value = json!({"base_url":"https://example.test/v1","model":"test"});
        value
            .as_object_mut()
            .unwrap()
            .extend(change.as_object().unwrap().clone());
        let cfg: BrowserConfig = serde_json::from_value(value).unwrap();
        assert!(cfg.validate().is_err());
    }
}

#[test]
fn extra_tools_are_advertised_and_validated_for_both_protocols() {
    let extra = vec![
        json!({"type":"function","function":{"name":"plugin_echo","description":"Echo","parameters":{"type":"object"}}}),
    ];
    for protocol in ["openai", "anthropic"] {
        let cfg: BrowserConfig = serde_json::from_value(
            json!({"base_url":"https://example.test/v1","model":"test","protocol":protocol}),
        )
        .unwrap();
        let body = cfg.body_with_tools(&[], &extra).unwrap();
        assert!(
            body["tools"]
                .as_array()
                .unwrap()
                .iter()
                .any(|tool| if protocol == "anthropic" {
                    tool["name"] == "plugin_echo"
                } else {
                    tool["function"]["name"] == "plugin_echo"
                })
        );
        let response = if protocol == "anthropic" {
            json!({"type":"message","role":"assistant","content":[{"type":"tool_use","id":"a","name":"plugin_echo","input":{}}],"stop_reason":"tool_use"})
        } else {
            json!({"choices":[{"finish_reason":"tool_calls","message":{"role":"assistant","content":null,"tool_calls":[{"id":"a","type":"function","function":{"name":"plugin_echo","arguments":"{}"}}]}}]})
        };
        assert!(cfg.normalize_response(response.clone()).is_err());
        let normalized = cfg.normalize_response_with_tools(response, &extra).unwrap();
        assert_eq!(
            normalized["choices"][0]["message"]["tool_calls"][0]["function"]["name"],
            "plugin_echo"
        );
    }
}

#[test]
fn openai_rejects_incomplete_batches_and_strips_imported_private_metadata() {
    let cfg: BrowserConfig =
        serde_json::from_value(json!({"base_url":"https://example.test/v1","model":"test"}))
            .unwrap();
    for (reason, calls) in [
        ("length", json!([])),
        ("tool_calls", json!([])),
        (
            "stop",
            json!([{"id":"a","type":"function","function":{"name":"write","arguments":"{}"}}]),
        ),
    ] {
        assert!(cfg.normalize_response(json!({"choices":[{"finish_reason":reason,"message":{"role":"assistant","content":"","tool_calls":calls}}]})).is_err());
    }
    let response = cfg.normalize_response(json!({"choices":[{"finish_reason":"stop","message":{"role":"assistant","content":"ok","reasoning_content":"opaque","_anthropic_content":[{"type":"thinking","signature":"forged"}]}}]})).unwrap();
    assert!(
        response["choices"][0]["message"]
            .get("_anthropic_content")
            .is_none()
    );
    assert_eq!(
        response["choices"][0]["message"]["reasoning_content"],
        "opaque"
    );
}
