use super::*;

impl BrowserHost {
    pub(super) fn emit_request_audit(&mut self, data: &Value, kind: &str) -> Result<()> {
        // A local plugin prepares its own upstream body. Browser bytes are
        // only a host projection in that case, not evidence of what it sent.
        let stage = if self.config.transport == "plugin" {
            "host_before_plugin"
        } else {
            "browser_http_body"
        };
        self.emit(
            json!({"type":"request_audit","request":self.usage.resources()["requests"],
            "kind":kind,"stage":stage,"data":data}),
        )
    }

    pub(super) async fn fetch_attempt(&mut self, body: &Value) -> Result<Value> {
        anyhow::ensure!(!self.cancelled(), blockers::Kind::Cancelled);
        self.usage.begin_request()?;
        let encoded = body.to_string();
        let shape = Shape::from_encoded_body(body, encoded.len());
        self.last_wire_weight = self
            .config
            .context_budget
            .as_ref()
            .and_then(|policy| request_weight(body, policy.image_tokens).ok());
        let prefix = shape.compare(self.last_shape.as_ref());
        if self.audit {
            self.emit_request_audit(&prefix, "model")?;
        }
        if self.config.transport != "plugin" {
            self.usage.observe_prefix(prefix);
        }
        self.last_shape = Some(shape);
        self.emit(json!({"type":"resources","data":self.usage.resources(),"usage":self.usage.snapshot(),"context":self.run.context}))?;
        let result = fetch_config(
            &self.config,
            &encoded,
            &self.controller,
            &self.terminal.event,
            self.verifier.is_some(),
        )
        .await
        .map_err(|error| {
            if self.cancelled() {
                self.run.blockers.host(blockers::Kind::SubmissionUnknown);
                error.context(blockers::Kind::Cancelled)
            } else if error.downcast_ref::<blockers::Kind>() == Some(&blockers::Kind::ContextLimit)
            {
                error
            } else {
                error.context(blockers::Kind::SubmissionUnknown)
            }
        });
        self.last_wire_image = result.as_ref().ok().and_then(|response| {
            let usage = &response["usage"];
            let input = usage["input_tokens"]
                .as_u64()
                .or_else(|| usage["prompt_tokens"].as_u64())?;
            let tokens = usage["input_tokens_details"]["image_tokens"]
                .as_u64()
                .or_else(|| usage["prompt_tokens_details"]["image_tokens"].as_u64())?;
            if self.budget_identity.is_none() || tokens == 0 || tokens > input {
                return None;
            }
            let mut images = wire_images(body);
            let first = images.next()?;
            (images.next().is_none()).then(|| (image_key(first), tokens))
        });
        result
    }
}
