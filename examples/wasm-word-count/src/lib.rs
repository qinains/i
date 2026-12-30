use i_wasm_sdk::*;
#[derive(Default)]
pub struct WordCount;
impl Plugin for WordCount {
    fn start(&mut self, request: ToolRequest) -> StepOutput {
        if request.data.name != "count_words" {
            return StepOutput::Error {
                error: "unknown tool".into(),
            };
        }
        match request.data.arguments["path"].as_str() {
            Some(path) => host_read(1, path),
            None => StepOutput::Error {
                error: "path required".into(),
            },
        }
    }
    fn resume(&mut self, response: HostResponse) -> StepOutput {
        if !response.ok {
            return StepOutput::Error {
                error: response.error.unwrap_or_else(|| "read failed".into()),
            };
        }
        let result = response.result.unwrap_or(Value::Null);
        match result["text"].as_str(){Some(text)=>StepOutput::Done{output:json!({"words":text.split_whitespace().count(),"characters":text.chars().count()}).to_string()},None=>StepOutput::Error{error:"invalid text response".into()}}
    }
}
export_plugin!(crate::WordCount);

#[cfg(test)]
mod tests {
    use super::*;

    fn start(name: &str, arguments: Value) -> ToolRequest {
        ToolRequest {
            id: "fixture".into(),
            event: "tool".into(),
            workspace_id: "local".into(),
            data: ToolInvocation {
                name: name.into(),
                arguments,
            },
        }
    }

    #[test]
    fn invalid_requests_and_failed_reads_never_publish_counts() {
        for request in [
            start("other", json!({"path":"file"})),
            start("count_words", json!({"path":false})),
        ] {
            assert!(matches!(WordCount.start(request), StepOutput::Error { .. }));
        }
        for (ok, result, error, expected) in [
            (false, None, Some("denied".into()), "denied"),
            (
                true,
                Some(json!({"text":null})),
                None,
                "invalid text response",
            ),
        ] {
            let reply = WordCount.resume(HostResponse {
                id: 1,
                ok,
                result,
                error,
            });
            assert!(matches!(reply, StepOutput::Error{error} if error == expected));
        }
    }

    #[test]
    fn one_read_counts_unicode_characters_not_bytes() {
        let mut plugin = Machine::<WordCount>::default();
        let request = start("count_words", json!({"path":"notes"}));
        let StepOutput::HostCall { request } = plugin.step(StepInput::Start { request }) else {
            panic!()
        };
        assert_eq!(request.op, "fs.read");
        assert_eq!(request.args, json!({"path":"notes"}));
        let response = HostResponse {
            id: request.id,
            ok: true,
            result: Some(json!({"text":"é\t字\n"})),
            error: None,
        };
        let StepOutput::Done { output } = plugin.step(StepInput::Resume { response }) else {
            panic!()
        };
        assert_eq!(
            serde_json::from_str::<Value>(&output).unwrap(),
            json!({"words":2,"characters":4})
        );
    }
}
