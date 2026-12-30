use super::*;

enum Target<'a> {
    History(usize),
    Draft(usize, &'a str),
}

impl BrowserHost {
    pub(super) async fn try_summary(
        &mut self,
        history: &[Value],
        definitions: &[Value],
        forced: bool,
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
        let cuts = self.run.summary_cuts(
            history,
            limits.capacity,
            if forced {
                0
            } else {
                policy
                    .compaction
                    .resolve(&self.config.protocol, &self.config.model)
                    .recent
            },
        );
        let draft = history
            .last()
            .filter(|row| {
                forced
                    && baseline >= limits.capacity
                    && row["role"] == "user"
                    && row["_i_verification"] != true
                    && row["_i_tool_images"] != true
            })
            .and_then(|row| row["content"].as_str())
            .map(|text| Target::Draft(history.len() - 1, text));
        for target in cuts.into_iter().map(Target::History).chain(draft) {
            let requests = match target {
                Target::History(cut) => {
                    let preview = self.run.summary_view(history, cut, &placeholder);
                    let used = request_weight(
                        &self.projected_body(preview.into_owned(), definitions)?,
                        cost,
                    )?;
                    if used >= limits.capacity || used >= baseline {
                        continue;
                    }
                    self.run.summary_requests(
                        history,
                        cut,
                        usize::try_from(limits.capacity / 2).unwrap_or(usize::MAX),
                    )
                }
                Target::Draft(index, text) => {
                    let mut config = self.config.clone();
                    if let Some(model) = &summary_model {
                        config.model.clone_from(model);
                    }
                    config.max_tokens = config.max_tokens.min(compression::OUTPUT_TOKENS);
                    let Some(requests) =
                        compression::input_requests(text, limits.capacity, |request| {
                            Ok(request_weight(&config.analysis_body(request)?, cost)?
                                < limits.capacity)
                        })?
                    else {
                        return Ok(None);
                    };
                    let backup = self.run.projection_checkpoint();
                    self.run.segment_input(index, text, &[]);
                    let preview = self.request_body(history, definitions);
                    self.run.rollback(backup);
                    if request_weight(&preview?, cost)? >= limits.capacity {
                        return Ok(None);
                    }
                    requests
                }
            };
            let mut local = !self.usage.has_request_slots(requests.len() as u64 + 1);
            if local && (baseline < limits.capacity || matches!(target, Target::Draft(..))) {
                return Ok(None);
            }
            let mut parts = Vec::new();
            for request in requests {
                if local {
                    break;
                }
                self.require_current(Boundary::BeforeRetry)?;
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
            if !self.usage.has_request_slots(1) {
                return Ok(None);
            }
            let (body, used) = match target {
                Target::History(cut) => {
                    if local {
                        if !forced {
                            return Ok(None);
                        }
                        parts = vec![self.run.local_handoff(history, cut)];
                    }
                    let Some(note) = compression::combine_sections(parts) else {
                        return Ok(None);
                    };
                    let projected = self.run.summary_view(history, cut, &note);
                    let body = self.projected_body(projected.into_owned(), definitions)?;
                    let used = request_weight(&body, cost)?;
                    if used >= limits.capacity || used >= baseline {
                        return Ok(None);
                    }
                    self.run.commit_summary(history, cut, note)?;
                    (body, used)
                }
                Target::Draft(index, text) => {
                    if local || parts.iter().any(String::is_empty) {
                        return Ok(None);
                    }
                    let backup = self.run.projection_checkpoint();
                    self.run.segment_input(index, text, &parts);
                    let result = self.request_body(history, definitions).and_then(|body| {
                        let used = request_weight(&body, cost)?;
                        Ok((body, used))
                    });
                    if !result
                        .as_ref()
                        .is_ok_and(|(_, used)| *used < limits.capacity && *used < baseline)
                    {
                        self.run.rollback(backup);
                        result?;
                        return Ok(None);
                    }
                    result?
                }
            };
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
