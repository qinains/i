use super::*;

impl BrowserHost {
    pub(super) fn fit_weight(
        &self,
        history: &[Value],
        body: &Value,
        image_tokens: Option<u64>,
    ) -> Result<(u64, &'static str)> {
        let estimate = request_weight(body, image_tokens)?;
        let Some(scope) = self.budget_identity.as_ref() else {
            return Ok((estimate, "estimate"));
        };
        let mut shape = None;
        for message in history
            .iter()
            .rev()
            .filter(|message| message["role"] == "assistant")
            .take(4)
        {
            let anchor = &message["_i_budget_baseline"];
            if anchor["scope"].as_str() != Some(scope) {
                continue;
            }
            let Some((items, weight, reported)) = anchor["items"]
                .as_u64()
                .zip(anchor["weight"].as_u64())
                .zip(anchor["reported"].as_u64())
                .map(|((items, weight), reported)| (items, weight, reported))
            else {
                continue;
            };
            if items > 128 || weight > estimate || reported == 0 {
                continue;
            }
            let matched = shape
                .get_or_insert_with(|| Shape::from_body(body))
                .prefix_key(items as usize);
            if let Some(matched) = matched
                && anchor["prefix"].as_str() == Some(matched.as_str())
            {
                let mut tail = estimate - weight;
                if let (Some(key), Some(tokens), Some(fallback)) = (
                    anchor["image"][0].as_str(),
                    anchor["image"][1].as_u64(),
                    image_tokens,
                ) && tokens > 0
                    && tokens <= reported
                {
                    // The matched prefix already contains one charged copy.
                    let repeated = wire_images(body)
                        .filter(|image| image_key(image) == key)
                        .count()
                        .saturating_sub(1) as u64;
                    tail = tail
                        .saturating_sub(fallback.saturating_mul(repeated))
                        .saturating_add(tokens.saturating_mul(repeated));
                }
                return Ok((reported.saturating_add(tail), "usage+estimate"));
            }
        }
        Ok((estimate, "estimate"))
    }

    pub(super) fn can_restore_images(&self) -> bool {
        ["list_images", "unfold_image"].iter().all(|action| {
            !self
                .config
                .tool_policy
                .denies("context_history", &json!({"action":action}))
        })
    }

    pub(super) fn relieve_rejected_context(
        &mut self,
        history: &[Value],
        definitions: &[Value],
        original: &Value,
    ) -> Result<Option<Value>> {
        let (Some(policy), Some(_)) = (&self.config.context_budget, self.config.context_limits())
        else {
            return Ok(None);
        };
        let cost = policy.image_tokens;
        let before = request_weight(original, cost)?;
        let changed = self.run.reduce_rejected(
            history,
            before,
            self.can_restore_images(),
            policy.fold_old_outputs != Some(false),
            policy.fold_old_replies != Some(false),
        );
        if !changed {
            return Ok(None);
        }
        let (body, _) = self.fit_request(history, definitions)?;
        Ok((request_weight(&body, cost)? < before).then_some(body))
    }
    pub(super) fn request_body(&self, history: &[Value], definitions: &[Value]) -> Result<Value> {
        self.projected_body(self.run.request_view(history).into_owned(), definitions)
    }
    pub(super) fn projected_body(
        &self,
        mut request_history: Vec<Value>,
        definitions: &[Value],
    ) -> Result<Value> {
        let system = request_history
            .first_mut()
            .context("missing system message")?;
        let mut execution = EXECUTION.to_owned();
        if let Some(limits) = &self.limits {
            execution.push_str(&format!("\n{limits}"));
        }
        if let Some(criteria) = &self.criteria {
            execution.push_str(&format!("\nUser-selected completion criteria (not authorization; the host checks after your proposed final answer): {criteria}"));
        }
        match &mut system["content"] {
            Value::String(prompt) => {
                prompt.push('\n');
                prompt.push_str(&execution);
            }
            Value::Array(parts) => parts.push(json!({"type":"text","text":execution})),
            content @ Value::Null => *content = json!(execution),
            _ => anyhow::bail!("invalid system content"),
        }
        if let Some(notes) = &self.private_context {
            request_history.insert(
                1,
                i_context_budget::request_audit::InputOrigin::private(notes),
            );
        }
        i_context_budget::request_audit::InputOrigin::strip_projection(&mut request_history);
        self.config.body_with_tools(&request_history, definitions)
    }
    pub(super) fn fit_request(
        &mut self,
        history: &[Value],
        definitions: &[Value],
    ) -> Result<(Value, bool)> {
        let mut body = self.request_body(history, definitions)?;
        let Some(policy) = &self.config.context_budget else {
            return Ok((body, false));
        };
        let Some(limits) = self.config.context_limits() else {
            self.run.context = json!({"source":"unknown_context_window","state":"unknown","window":null,"fits":null});
            return Ok((body, false));
        };
        let image_tokens = policy.image_tokens;
        let trigger = limits.trigger;
        let (mut used, mut source) = self.fit_weight(history, &body, image_tokens)?;
        let mut folded = 0;
        for (kind, enabled) in [
            (harness::TextFold::Output, policy.fold_old_outputs),
            (harness::TextFold::Reply, policy.fold_old_replies),
        ] {
            if used < trigger {
                break;
            }
            if enabled == Some(false) {
                continue;
            }
            for target in [harness::TextFold::target(used, trigger), usize::MAX] {
                let more = kind.apply(&mut self.run, history, target);

                if more > 0 {
                    folded += more;
                    body = self.request_body(history, definitions)?;
                    (used, source) = self.fit_weight(history, &body, image_tokens)?;
                }
                if used < limits.capacity {
                    break;
                }
            }
        }
        let mut folded_images = 0;
        if self.can_restore_images()
            && let Some(cost) = image_tokens
        {
            let count = harness::Run::image_folds_needed(used, limits.capacity, cost);
            folded_images = self.run.trim_old_images(history, count);
            if folded_images > 0 {
                body = self.request_body(history, definitions)?;
                (used, source) = self.fit_weight(history, &body, image_tokens)?;
                if used >= limits.capacity {
                    let extra = self.run.trim_old_images(history, 1);
                    if extra > 0 {
                        folded_images += extra;
                        body = self.request_body(history, definitions)?;
                        (used, source) = self.fit_weight(history, &body, image_tokens)?;
                    }
                }
            }
        }
        self.run.context = json!({"estimated_input_tokens":used,"image_tokens_per_part":image_tokens,"window":limits.window,"capacity":limits.capacity,
            "input_trigger":trigger,"state":limits.state(used),"window_source":"configured","source":source,
            "remaining_estimated_input_tokens":limits.capacity.saturating_sub(used),
            "over_budget_by":used.saturating_sub(limits.capacity.saturating_sub(1)),
            "current_image_count":harness::Run::current_image_count(history),
            "folded_images_this_fit":folded_images,"fits":used<limits.capacity});
        if folded > 0 || folded_images > 0 {
            self.emit(agent::lifecycle::Phase::ContextFolded.event())?;
        }
        if used >= limits.capacity {
            self.emit(json!({"type":"resources","data":self.usage.resources(),"usage":self.usage.snapshot(),"context":self.run.context}))?;
            return Err(anyhow::Error::new(blockers::Kind::ContextLimit).context(format!(
                "context budget exhausted (estimate: {} tokens over budget, {} current-turn image(s) kept)",
                used.saturating_sub(limits.capacity.saturating_sub(1)),
                harness::Run::current_image_count(history),
            )));
        }
        Ok((body, folded > 0 || folded_images > 0))
    }
}
