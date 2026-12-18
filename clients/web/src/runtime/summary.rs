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
            || !self.usage.has_request_slots(1)
        {
            return Ok(None);
        }
        let cost = policy.image_tokens;
        let summary_model = policy.compaction.summary_model.clone();
        let baseline = request_weight(&self.request_body(history, definitions)?, cost)?;
        let placeholder = compression::summary_placeholder();
        for cut in self.run.summary_cuts(
            history,
            limits.capacity,
            policy
                .compaction
                .resolve(&self.config.protocol, &self.config.model)
                .recent,
        ) {
            let preview = self.run.summary_view(history, cut, &placeholder);
            let used = request_weight(
                &self.projected_body(preview.into_owned(), definitions)?,
                cost,
            )?;
            if used >= limits.capacity || used >= baseline {
                continue;
            }
            let requests = self.run.summary_requests(
                history,
                cut,
                usize::try_from(limits.capacity / 2).unwrap_or(usize::MAX),
            );
            let mut local = !self.usage.has_request_slots(requests.len() as u64 + 1);
            if local && baseline < limits.capacity {
                return Ok(None);
            }
            let mut parts = Vec::new();
            for request in requests {
                if local {
                    break;
                }
                let mut config = self.config.clone();
                if let Some(model) = &summary_model {
                    config.model.clone_from(model);
                }
                config.max_tokens = config.max_tokens.min(compression::OUTPUT_TOKENS);
                let body = config.analysis_body(&request)?;
                if request_weight(&body, cost)? >= limits.capacity {
                    local = true;
                    break;
                }
                if self
                    .usage
                    .begin_summary_for(&config.resources, &config.model)
                    .is_err()
                {
                    return Ok(None);
                }
                self.emit(json!({"type":"tool_result","text":"Summarizing history; original records are kept."}))?;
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
                match result {
                    Ok(response) => {
                        self.usage.record(&response["usage"], &self.config.protocol);
                        self.emit(json!({"type":"resources","data":self.usage.resources(),"usage":self.usage.snapshot(),"context":self.run.context,"internal":true}))?;
                        let truncated = response["choices"][0]["finish_reason"] == "length"
                            && response["choices"][0]["message"]["refusal"].is_null();
                        let Some(note) = config
                            .normalize_response(response)
                            .ok()
                            .and_then(|value| compression::response(&value))
                        else {
                            if truncated {
                                local = true;
                                break;
                            }
                            self.emit(json!({"type":"tool_result","text":"Summary was not usable; original history unchanged."}))?;
                            return Ok(None);
                        };
                        parts.push(note);
                    }
                    Err(error) if self.cancelled() => {
                        return Err(error.context(blockers::Kind::Cancelled));
                    }
                    Err(error)
                        if error.is::<ServerFailure>()
                            || error.downcast_ref::<blockers::Kind>()
                                == Some(&blockers::Kind::ContextLimit) =>
                    {
                        local = true;
                        break;
                    }
                    Err(_) => {
                        self.emit(json!({"type":"tool_result","text":"Summary request failed; original history unchanged."}))?;
                        return Ok(None);
                    }
                };
            }
            if local {
                parts = vec![self.run.local_handoff(history, cut)];
            }
            let Some(note) = compression::combine_sections(parts) else {
                return Ok(None);
            };
            if !self.usage.has_request_slots(1) {
                return Ok(None);
            }
            let projected = self.run.summary_view(history, cut, &note);
            let body = self.projected_body(projected.into_owned(), definitions)?;
            let used = request_weight(&body, cost)?;
            if used >= limits.capacity || used >= baseline {
                return Ok(None);
            }
            self.run.commit_summary(history, cut, note)?;
            if local {
                self.emit(json!({"type":"tool_result","text":"Summary unavailable; using incomplete local excerpts. Original records are kept."}))?;
            }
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
