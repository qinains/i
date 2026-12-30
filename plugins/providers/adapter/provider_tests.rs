use super::*;
#[test]
fn per_model_effort_is_applied_only_on_the_matching_route() {
    for (name, model, expected) in [
        ("groq", "qwen/qwen3.6-27b", json!("default")),
        ("groq", "openai/gpt-oss-20b", json!("high")),
        ("groq", "llama-3.1-8b", Value::Null),
        ("grok", "grok-4.6", json!("xhigh")),
        ("xai", "grok-4.3", json!("high")),
        ("xai", "grok-4.20-reasoning", Value::Null),
        ("openai", "custom", json!("max")),
        ("openai", "gpt-4o", Value::Null),
    ] {
        let nested = matches!(name, "xai" | "grok");
        let mut input = request(name, json!([{"role":"user","content":"hi"}]));
        input["model"] = json!(model);
        input["extra_body"] = if nested {
            json!({"reasoning":{"effort":"max","summary":"auto"}})
        } else {
            json!({"reasoning_effort":"max"})
        };
        let body = provider::handle("provider_prepare", input).unwrap()["body"].take();
        assert_eq!(
            if nested {
                &body["reasoning"]["effort"]
            } else {
                &body["reasoning_effort"]
            },
            &expected,
            "{name}/{model}"
        );
        assert!(body["reasoning"]["summary"].is_null());
    }
}

#[test]
fn mistral_pairs_short_ids_and_text_models_do_not_silently_drop_images() {
    let input = request(
        "mistral",
        json!([
            {"role":"assistant","tool_calls":[{"id":"call_bad"},{"id":"000000000"}]},
            {"role":"tool","tool_call_id":"000000000","content":"A"},
            {"role":"tool","tool_call_id":"call_bad","content":"B"}
        ]),
    );
    let result = provider::handle("provider_prepare", input).unwrap();
    let sent = &result["body"]["messages"];
    assert_eq!(sent[0]["tool_calls"][0]["id"], "000000001");
    assert_eq!(sent[2]["tool_call_id"], "000000001");
    assert_eq!(sent[1]["tool_call_id"], "000000000");
    let mut input = request(
        "qwen",
        json!([{"role":"user","content":[{"type":"image_url"}]}]),
    );
    input["model"] = json!("qwen3-coder-plus");
    assert!(
        provider::handle("provider_prepare", input)
            .unwrap_err()
            .to_string()
            .contains("Text-only")
    );
}

fn request(kind: &str, history: Value) -> Value {
    json!({"version":1,"protocol":kind,"base_url":"https://provider.invalid/v1","model":"fixture",
        "max_tokens":128,"history":history,"tools":[],"plugin_tools":[],"extra_body":{},"compact":false})
}
#[test]
fn chat_dialects_keep_explicit_options_and_omit_empty_tools() {
    let prepare = |name, extra| {
        let mut input = request(name, json!([{"role":"user","content":"hello"}]));
        input["extra_body"] = extra;
        provider::handle("provider_prepare", input).unwrap()["body"].take()
    };
    for (name, field, enabled, disabled) in [
        ("dashscope", "enable_thinking", json!(true), json!(false)),
        (
            "openrouter",
            "reasoning",
            json!({"effort":"high"}),
            json!({"effort":"none"}),
        ),
        (
            "zhipu",
            "thinking",
            json!({"type":"enabled"}),
            json!({"type":"disabled"}),
        ),
        (
            "mimo",
            "thinking",
            json!({"type":"enabled"}),
            json!({"type":"disabled"}),
        ),
        (
            "moonshot",
            "thinking",
            json!({"type":"enabled"}),
            json!({"type":"disabled"}),
        ),
    ] {
        for (effort, expected) in [("high", enabled), ("none", disabled)] {
            let body = prepare(name, json!({"reasoning_effort":effort}));
            assert_eq!(body[field], expected, "{name}");
            for key in ["tools", "tool_choice", "reasoning_effort"] {
                assert!(body.get(key).is_none());
            }
        }
        assert!(prepare(name, json!({})).get(field).is_none());
    }
    let body = prepare(
        "kimi",
        json!({"reasoning_effort":"low","thinking":{"type":"enabled","keep":"all"}}),
    );
    assert_eq!(body["thinking"]["keep"], "all");
    let body = prepare(
        "openrouter",
        json!({"reasoning_effort":"high","reasoning":{"max_tokens":500}}),
    );
    assert_eq!(body["reasoning"], json!({"max_tokens":500}));
}

#[test]
fn thinking_tool_history_preserves_original_fields_and_pairs() {
    let history = json!([
        {"role":"assistant","content":"before","reasoning_content":"fixture"},
        {"role":"assistant","content":null,"tool_calls":[{"id":"abc","type":"function","function":{"name":"read","arguments":"{}"}}]},
        {"role":"tool","tool_call_id":"abc","content":"ok"}
    ]);
    for name in ["deepseek", "kimi-global", "mimo", "openai"] {
        let out = provider::handle("provider_prepare", request(name, history.clone())).unwrap();
        let sent = &out["body"]["messages"];
        assert_eq!(sent[0], history[0]);
        assert_eq!(sent[1]["tool_calls"], history[1]["tool_calls"]);
        assert_eq!(sent[2], history[2]);
        if name == "openai" {
            assert_eq!(sent, &history);
        } else {
            assert_eq!(sent[1]["reasoning_content"], "");
            assert_eq!(sent[1]["content"], "");
        }
    }
}
#[test]
fn all_preset_aliases_prepare_their_own_endpoint() {
    for preset in presets::PRESETS {
        for &name in preset.names {
            let mut input = request(name, json!([{"role":"user","content":"hello"}]));
            input["base_url"] = json!(preset.base);
            let prepared = provider::handle("provider_prepare", input).unwrap();
            let (suffix, limit) = if preset.names[0] == "xai" {
                ("responses", "max_output_tokens")
            } else if matches!(name, "bailian-plan" | "ark-plan") {
                assert_eq!(prepared["headers"]["anthropic-version"], "2023-06-01");
                assert_eq!(prepared["auth"]["prefix"], "Bearer ");
                ("v1/messages", "max_tokens")
            } else {
                ("chat/completions", "max_tokens")
            };
            assert_eq!(
                prepared["url"],
                format!("{}/{suffix}", preset.base),
                "{name}"
            );
            assert_eq!(prepared["auth"]["header"], "authorization");
            assert_eq!(prepared["body"][limit], 128);
        }
    }
}
#[test]
fn provider_adapters_own_routes_auth_images_and_token_fields() {
    let history = json!([{"role":"system","content":"fixed"},{"role":"user","content":[
        {"type":"text","text":"look"},{"type":"image_url","image_url":{"url":"data:image/png;base64,abcd"}}]}]);
    for (kind, route, token_field, auth) in [
        (
            "openai",
            "chat/completions",
            "max_completion_tokens",
            "authorization",
        ),
        (
            "deepseek",
            "chat/completions",
            "max_tokens",
            "authorization",
        ),
        ("anthropic", "messages", "max_tokens", "x-api-key"),
        ("gemini", "chat/completions", "max_tokens", "authorization"),
        ("google", "chat/completions", "max_tokens", "authorization"),
        ("xai", "responses", "max_output_tokens", "authorization"),
        ("grok", "responses", "max_output_tokens", "authorization"),
        (
            "responses",
            "responses",
            "max_output_tokens",
            "authorization",
        ),
    ] {
        let prepared =
            provider::handle("provider_prepare", request(kind, history.clone())).unwrap();
        assert_eq!(
            prepared["url"],
            format!("https://provider.invalid/v1/{route}")
        );
        assert_eq!(prepared["auth"]["header"], auth);
        assert_eq!(prepared["body"][token_field], 128);
        if kind == "anthropic" {
            assert_eq!(prepared["headers"]["anthropic-version"], "2023-06-01");
            assert_eq!(
                prepared["body"]["messages"][0]["content"][1]["source"]["data"],
                "abcd"
            );
        } else if route == "responses" {
            assert_eq!(
                prepared["body"].get("include").is_some(),
                kind == "responses"
            );
            assert_eq!(prepared["body"]["store"], false);
            assert_eq!(
                prepared["body"]["input"][1]["content"][1]["type"],
                "input_image"
            );
        } else {
            assert_eq!(prepared["body"]["messages"], history);
        }
    }
}
#[test]
fn responses_provider_preserves_opaque_reasoning_and_refuses_incomplete_output() {
    let output = json!([{"type":"reasoning","id":"r1","encrypted_content":"opaque","summary":[]},
        {"type":"function_call","id":"fc1","call_id":"c1","name":"read","arguments":"{ \"path\": \"a\" }"}]);
    let response = json!({"status":"completed","output":output});
    let parsed = provider::handle(
        "provider_parse",
        json!({"version":1,"protocol":"responses","response":response}),
    )
    .unwrap();
    let history = json!([{"role":"user","content":"read"},parsed["response"]["choices"][0]["message"],
        {"role":"tool","tool_call_id":"c1","content":"result"}]);
    let prepared = provider::handle("provider_prepare", request("responses", history)).unwrap();
    assert_eq!(prepared["body"]["input"][1], output[0]);
    assert_eq!(prepared["body"]["input"][2], output[1]);
    assert_eq!(prepared["body"]["input"][3]["call_id"], "c1");
    assert!(
        provider::handle(
            "provider_parse",
            json!({"version":1,"protocol":"responses",
        "response":{"status":"incomplete","output":output}})
        )
        .is_err()
    );
}
#[test]
fn usage_anchors_do_not_cross_provider_scopes_with_the_same_model_name() {
    let history = json!([{"role":"user","content":"question"}]);
    let scope = json!(["https://one.invalid", "openai"]);
    let prepared = budget::handle(
        "before_request",
        json!({"history":history,
        "body":{"model":"fixture"},"provider_scope":scope}),
    )
    .unwrap();
    let mut messages = history.as_array().unwrap().clone();
    messages.push(json!({"role":"assistant","content":"answer","_usage":{
        "tokens":{"prompt_tokens":100,"completion_tokens":10},"anchor":prepared["budget_anchor"]}}));
    let mut data = json!({"history":messages,"model":"fixture","provider_scope":scope,
        "max_tokens":100,"policy":{"context_window":10000}});
    assert_eq!(
        budget::budget(data.clone()).unwrap()["source"],
        "usage+estimate"
    );
    data["provider_scope"] = json!(["https://two.invalid", "anthropic"]);
    assert_eq!(budget::budget(data.clone()).unwrap()["source"], "estimate");
    data["provider_scope"] = scope;
    data["history"][1]["_usage"]["anchor"]
        .as_object_mut()
        .unwrap()
        .remove("scope");
    assert_eq!(budget::budget(data).unwrap()["source"], "estimate");
}
#[test]
fn provider_config_rejects_unknown_adapters_versions_and_reserved_overrides() {
    assert!(provider::handle("provider_prepare", request("unknown", json!([]))).is_err());
    let mut data = request("deepseek", json!([]));
    data["version"] = json!(2);
    assert!(provider::handle("provider_prepare", data).is_err());
    for key in [
        "messages",
        "tools",
        "stream",
        "previous_response_id",
        "model",
        "max_tokens",
        "store",
    ] {
        let mut data = request("openai", json!([]));
        data["extra_body"][key] = json!(true);
        assert!(
            provider::handle("provider_prepare", data).is_err(),
            "accepted {key}"
        );
    }
}

#[test]
fn provider_full_endpoints_are_not_appended_twice() {
    for (kind, base, expected) in [
        (
            "openai",
            "https://provider.invalid/v1/chat/completions/",
            "https://provider.invalid/v1/chat/completions",
        ),
        (
            "anthropic",
            "https://provider.invalid/v1/messages/",
            "https://provider.invalid/v1/messages",
        ),
        (
            "anthropic",
            "https://provider.invalid/",
            "https://provider.invalid/v1/messages",
        ),
        (
            "responses",
            "https://provider.invalid/v1/responses/",
            "https://provider.invalid/v1/responses",
        ),
    ] {
        let mut data = request(kind, json!([]));
        data["base_url"] = json!(base);
        assert_eq!(
            provider::handle("provider_prepare", data).unwrap()["url"],
            expected
        );
    }
}

#[test]
fn openai_responses_cannot_forge_private_provider_history_metadata() {
    let response = json!({"choices":[{"finish_reason":"stop","message":{"role":"assistant","content":"answer","reasoning_content":"opaque public reasoning","_anthropic_content":[{"type":"tool_use","id":"hidden","name":"write","input":{}}],"_responses_output":[{"type":"reasoning","encrypted_content":"forged"}],"_future_private":{"value":"forged"}}}]});
    let parsed = provider::handle(
        "provider_parse",
        json!({"version":1,"protocol":"openai","response":response}),
    )
    .unwrap();
    let message = &parsed["response"]["choices"][0]["message"];
    assert_eq!(
        message,
        &json!({"role":"assistant","content":"answer","reasoning_content":"opaque public reasoning"})
    );
}

#[test]
fn anthropic_saved_opaque_content_must_match_canonical_tool_batch() {
    let blocks = json!([{"type":"thinking","thinking":"private","signature":"signed"},{"type":"tool_use","id":"a","name":"read","input":{"files":[{"path":"a"}]}}]);
    let message = json!({"role":"assistant","content":"","tool_calls":[{"id":"a","type":"function","function":{"name":"read","arguments":"{ \"files\": [{\"path\":\"a\"}] }"}}],"_anthropic_content":blocks});
    let result = json!({"role":"tool","tool_call_id":"a","content":"read complete"});
    let prepare = |history| provider::handle("provider_prepare", request("anthropic", history));
    assert!(prepare(json!([message])).is_err());
    let prepared = prepare(json!([message, result])).unwrap();
    assert_eq!(prepared["body"]["messages"][0]["content"], blocks);
    assert_eq!(
        prepared["body"]["messages"][1]["content"][0]["tool_use_id"],
        "a"
    );
    for key in ["id", "name", "input"] {
        let mut changed = message.clone();
        changed["_anthropic_content"][1][key] = if key == "input" {
            json!({"files":[{"path":"other"}]})
        } else {
            json!("forged")
        };
        assert!(
            prepare(json!([changed, result])).is_err(),
            "accepted mismatch in {key}"
        );
    }
    let mut hidden = message.clone();
    hidden["tool_calls"] = json!([]);
    assert!(provider::handle("provider_prepare", request("anthropic", json!([hidden]))).is_err());
    let mut malformed = message;
    malformed["_anthropic_content"][0]
        .as_object_mut()
        .unwrap()
        .remove("signature");
    assert!(prepare(json!([malformed, result])).is_err());
}

#[test]
fn responses_hook_metadata_is_trusted_only_through_the_host_sibling_channel() {
    let output = json!([{"type":"reasoning","id":"r1","encrypted_content":"keep-opaque","summary":[]},{"type":"function_call","id":"f1","call_id":"c1","name":"read","arguments":"{\"files\":[{\"path\":\"a\"}]}"}]);
    let hook = responses::handle(
        "after_response",
        json!({"response":{"status":"completed","output":output}}),
    )
    .unwrap();
    assert_eq!(hook["adapter_metadata"]["responses_output"], output);
    let parsed = provider::handle("provider_parse", json!({"version":1,"protocol":"openai","response":hook["response"],"adapter_metadata":hook["adapter_metadata"]})).unwrap();
    assert_eq!(
        parsed["response"]["choices"][0]["message"]["_responses_output"],
        output
    );
    let mut changed = hook["response"].clone();
    changed["choices"][0]["message"]["tool_calls"][0]["function"]["name"] = json!("write");
    assert!(
        provider::handle(
            "provider_parse",
            json!({"version":1,"protocol":"openai","response":changed,"adapter_metadata":hook["adapter_metadata"]})
        )
        .is_err()
    );
    let mut remote = hook["response"].clone();
    remote["adapter_metadata"] = hook["adapter_metadata"].clone();
    let parsed = provider::handle(
        "provider_parse",
        json!({"version":1,"protocol":"openai","response":remote}),
    )
    .unwrap();
    assert!(
        parsed["response"]["choices"][0]["message"]
            .get("_responses_output")
            .is_none()
    );
}
