use super::*;

impl BrowserHost {
    pub(super) async fn try_summary(
        &mut self,
        history: &[Value],
        definitions: &[Value],
    ) -> Result<Option<Value>> {
        let (Some(policy), Some(limits)) =
            (&self.config.context_budget, self.config.context_limits())
        else {
            return Ok(None);
        };
        if policy.auto_summary == Some(false)
            || self.private_context.is_some()
            || self
                .config
                .tool_policy
                .denies("context_history", &json!({"action":"read"}))
            || !self.usage.has_request_slots(2)
        {
            return Ok(None);
        }
        let cost = policy.image_tokens;
        let baseline = request_weight(&self.request_body(history, definitions)?, cost)?;
        let placeholder = compression::summary_placeholder();
        for cut in self
            .run
            .summary_cuts(history, limits.capacity, cost.unwrap_or(8192))
        {
            let preview = self.run.summary_view(history, cut, &placeholder);
            let used = request_weight(
                &self.projected_body(preview.into_owned(), definitions)?,
                cost,
            )?;
            if used >= limits.capacity || used >= baseline {
                continue;
            }
            let request = self.run.begin_summary(
                history,
                cut,
                usize::try_from(limits.capacity / 2).unwrap_or(usize::MAX),
            );
            let mut config = self.config.clone();
            config.max_tokens = config.max_tokens.min(compression::OUTPUT_TOKENS);
            let body = config.analysis_body(&request)?;
            if request_weight(&body, cost)? >= limits.capacity
                || self.usage.begin_summary().is_err()
            {
                return Ok(None);
            }
            self.emit(json!({"type":"tool_result","text":"Summarizing older history once; original records are kept."}))?;
            let event = Closure::<dyn FnMut(JsValue)>::new(|_| {});
            let encoded = body.to_string();
            if self.audit {
                let shape = Shape::from_encoded_body(&body, encoded.len());
                self.emit_request_audit(&shape.compare(None), "summary")?;
            }
            let result = fetch_config(
                &config,
                &encoded,
                &self.controller,
                event.as_ref().unchecked_ref(),
                true,
            )
            .await;
            let response = match result {
                Ok(response) => response,
                Err(error) if self.cancelled() => {
                    return Err(error.context(blockers::Kind::Cancelled));
                }
                Err(_) => {
                    self.emit(json!({"type":"tool_result","text":"Summary request failed; original history unchanged."}))?;
                    return Ok(None);
                }
            };
            self.usage.record(&response["usage"], &self.config.protocol);
            self.emit(json!({"type":"resources","data":self.usage.resources(),"usage":self.usage.snapshot(),"context":self.run.context,"internal":true}))?;
            let Some(note) = config
                .normalize_response(response)
                .ok()
                .and_then(|value| compression::response(&value))
            else {
                self.emit(json!({"type":"tool_result","text":"Summary was not usable; original history unchanged."}))?;
                return Ok(None);
            };
            let projected = self.run.summary_view(history, cut, &note);
            let body = self.projected_body(projected.into_owned(), definitions)?;
            let used = request_weight(&body, cost)?;
            if used >= limits.capacity || used >= baseline {
                return Ok(None);
            }
            self.run.commit_summary(history, cut, note)?;
            self.run.context["estimated_input_tokens"] = json!(used);
            self.run.context["remaining_estimated_input_tokens"] = json!(limits.capacity - used);
            self.run.context["over_budget_by"] = json!(0);
            self.run.context["state"] = json!(limits.state(used));
            self.run.context["fits"] = json!(true);
            return Ok(Some(body));
        }
        Ok(None)
    }
}
