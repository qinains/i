use i_wasm_sdk::*;

#[derive(Default)]
pub struct Prompts;
impl Plugin for Prompts {
    fn start(&mut self, request: ToolRequest) -> StepOutput {
        let args = &request.data.arguments;
        match args["action"].as_str() {
            Some("get") => host_kv_get(1, "system"),
            Some("reset") => host_kv_delete(1, "system"),
            Some("set") => match args["prompt"].as_str() {
                Some(prompt) if !prompt.trim().is_empty() && prompt.len() <= 131072 => {
                    host_kv_put(1, "system", json!(prompt))
                }
                _ => StepOutput::Error {
                    error: "prompt must contain 1-131072 UTF-8 bytes".into(),
                },
            },
            _ => StepOutput::Error {
                error: "action must be get, set or reset".into(),
            },
        }
    }
    fn resume(&mut self, response: HostResponse) -> StepOutput {
        if !response.ok {
            return StepOutput::Error {
                error: response
                    .error
                    .unwrap_or_else(|| "prompt operation failed".into()),
            };
        }
        StepOutput::Done { output: json!({"result":response.result,"note":"Changes take effect on the next user task. Null means the built-in system prompt."}).to_string() }
    }
}
export_plugin!(crate::Prompts);

#[cfg(test)]
mod tests {
    use super::*;

    fn start(arguments: Value) -> StepInput {
        StepInput::Start {
            request: ToolRequest {
                id: "fixture".into(),
                event: "tool".into(),
                workspace_id: "local".into(),
                data: ToolInvocation {
                    name: "manage_prompt".into(),
                    arguments,
                },
            },
        }
    }

    #[test]
    fn prompt_limits_check_utf8_bytes_before_requesting_storage() {
        let full = "é".repeat(65_536);
        for args in [
            json!({"action":"append"}),
            json!({"action":"set"}),
            json!({"action":"set","prompt":" \t "}),
            json!({"action":"set","prompt":format!("{full}a")}),
        ] {
            let mut plugin = Machine::<Prompts>::default();
            assert!(matches!(plugin.step(start(args)), StepOutput::Error { .. }));
        }
        let mut plugin = Machine::<Prompts>::default();
        let args = json!({"action":"set","prompt":full});
        let StepOutput::HostCall { request } = plugin.step(start(args)) else {
            panic!()
        };
        assert_eq!(request.op, "kv.put");
        assert_eq!(request.args, json!({"key":"system", "value":full}));
        let denied = StepInput::Resume {
            response: HostResponse {
                id: request.id,
                ok: false,
                error: Some("denied".into()),
                result: None,
            },
        };
        assert!(matches!(plugin.step(denied), StepOutput::Error { error } if error == "denied"));
    }

    #[test]
    fn read_and_reset_only_report_the_confirmed_host_result() {
        for (action, op, value) in [
            ("get", "kv.get", json!("saved")),
            ("reset", "kv.delete", Value::Null),
        ] {
            let mut plugin = Machine::<Prompts>::default();
            let StepOutput::HostCall { request } = plugin.step(start(json!({"action":action})))
            else {
                panic!()
            };
            assert_eq!(request.op, op);
            assert_eq!(request.args, json!({"key":"system"}));
            let reply = StepInput::Resume {
                response: HostResponse {
                    id: request.id,
                    ok: true,
                    error: None,
                    result: Some(value.clone()),
                },
            };
            let StepOutput::Done { output } = plugin.step(reply) else {
                panic!()
            };
            let body: Value = serde_json::from_str(&output).unwrap();
            assert_eq!(body.get("result"), Some(&value));
            assert!(body["note"].as_str().unwrap().contains("next user task"));
        }
    }
}
