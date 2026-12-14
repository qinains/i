use super::*;

pub(super) fn local_context_limit() -> anyhow::Error {
    anyhow::Error::new(blockers::Kind::ContextLimit).context(
        "context budget exhausted; no request sent for this step. Reduce the input or attachments, or start a new session with a focused handoff.",
    )
}
impl Api {
    pub(super) async fn try_summary(&self, history: &[Value]) -> Result<bool> {
        if self.turn.private_turn
            || self.turn.private_context.is_some()
            || self.config.provider_operations
            || self.plugins.handles("compact_plan")
            || self.config.budget["auto_summary"] == false
            || !self.plugins.harness_tool("context_history")
            || self
                .plugins
                .tool_policy
                .denies("context_history", &json!({"action":"read"}))
            || !self.turn.task_usage.lock().unwrap().has_request_slots(2)
        {
            return Ok(false);
        }
        let before = self.budget(&self.lean_context(history), 0, false)?;
        let (Some(baseline), Some(capacity)) = (
            before["content_estimate_tokens"].as_u64(),
            before["capacity"].as_u64(),
        ) else {
            return Ok(false);
        };
        let cuts = self.turn.lean_run.lock().unwrap().summary_cuts(
            history,
            capacity,
            before["image_tokens_per_part"].as_u64().unwrap_or(8192),
        );
        let placeholder = compression::summary_placeholder();
        for cut in cuts {
            let reserved = {
                let run = self.turn.lean_run.lock().unwrap();
                self.budget(&run.summary_view(history, cut, &placeholder), 0, false)?
            };
            if reserved["fits"] != true
                || !reserved["content_estimate_tokens"]
                    .as_u64()
                    .is_some_and(|tokens| tokens < baseline)
            {
                continue;
            }
            let limit = usize::try_from(capacity / 2).unwrap_or(usize::MAX);
            let request = self
                .turn
                .lean_run
                .lock()
                .unwrap()
                .begin_summary(history, cut, limit);
            if self.budget(&request, 0, true)?["fits"] != true {
                return Ok(false);
            }
            eprintln!("[context: summarizing older history once; original records are kept]");
            let response = match self.complete_fitted(&request, true, None, true).await {
                Ok(response) => response,
                Err(error)
                    if error.downcast_ref::<blockers::Kind>()
                        == Some(&blockers::Kind::Cancelled) =>
                {
                    return Err(error);
                }
                Err(_) => {
                    eprintln!("[context: summary request failed; original history unchanged]");
                    return Ok(false);
                }
            };
            let Some(note) = compression::response(&response) else {
                eprintln!("[context: summary was not usable; original history unchanged]");
                return Ok(false);
            };
            let after = {
                let run = self.turn.lean_run.lock().unwrap();
                self.budget(&run.summary_view(history, cut, &note), 0, false)?
            };
            if after["fits"] == true
                && after["content_estimate_tokens"]
                    .as_u64()
                    .is_some_and(|tokens| tokens < baseline)
            {
                self.turn
                    .lean_run
                    .lock()
                    .unwrap()
                    .commit_summary(history, cut, note)?;
                self.update_context(&after);
                eprintln!("[context: older history summarized in the request only]");
                return Ok(true);
            }
            eprintln!("[context: summary does not fit; original history unchanged]");
            return Ok(false);
        }
        Ok(false)
    }

    fn apply_fold(
        &self,
        history: &[Value],
        budget: &mut Value,
        apply: impl FnOnce(&mut lean::Run) -> usize,
    ) -> Result<usize> {
        let (count, backup) = {
            let mut run = self.turn.lean_run.lock().unwrap();
            let backup = (budget["fits"] == true).then(|| run.projection_checkpoint());
            (apply(&mut run), backup)
        };
        if count == 0 {
            return Ok(0);
        }
        let next = self.budget(&self.lean_context(history), 0, false);
        // A fold can invalidate a measured prefix. Do not trade a fitting
        // request for a larger byte estimate or an unnecessary summary.
        if let Some(backup) = backup
            && !next.as_ref().is_ok_and(|n| {
                n["fits"] == true
                    && n["estimated_input_tokens"].as_u64()
                        < budget["estimated_input_tokens"].as_u64()
            })
        {
            self.turn.lean_run.lock().unwrap().rollback(backup);
            return next.map(|_| 0);
        }
        *budget = next?;
        Ok(count)
    }

    pub(super) fn fit_context(&self, history: &[Value]) -> Result<(bool, bool)> {
        if self.model_facts["supports_vision"] == false {
            i_services::model_caps::check(
                &self.model_facts,
                None,
                lean::Run::has_images(&self.lean_context(history)),
                false,
            )?;
        }
        let mut budget = self.budget(&self.lean_context(history), 0, false)?;
        let mut folded = 0;
        let allow_folds = !self.plugins.handles("compact_plan");
        let can_read = self.plugins.harness_tool("context_history")
            && !self
                .plugins
                .tool_policy
                .denies("context_history", &json!({"action":"read"}));
        let allow_inputs = allow_folds && budget["fold_old_inputs"] == true && can_read;
        if self
            .turn
            .lean_run
            .lock()
            .unwrap()
            .set_input_projection(allow_inputs)
        {
            budget = self.budget(&self.lean_context(history), 0, false)?;
        }
        let mut replies = 0;
        let mut inputs = 0;
        for (kind, count, label) in [
            (lean::TextFold::Output, &mut folded, "tool batch(es)"),
            (lean::TextFold::Reply, &mut replies, "replies"),
            (lean::TextFold::Input, &mut inputs, "long input(s)"),
        ] {
            if !allow_folds || budget["compact"] != true {
                break;
            }
            let enabled = match kind {
                lean::TextFold::Output => budget["fold_old_outputs"] == true,
                lean::TextFold::Reply => budget["fold_old_replies"] == true,
                lean::TextFold::Input => allow_inputs,
            };
            if !enabled || (!can_read && budget["fits"] == true) {
                continue;
            }
            let (Some(used), Some(trigger)) = (
                budget["estimated_input_tokens"].as_u64(),
                budget["fold_target"]
                    .as_u64()
                    .or_else(|| budget["input_trigger"].as_u64()),
            ) else {
                break;
            };
            for target in [lean::TextFold::target(used, trigger), usize::MAX] {
                *count +=
                    self.apply_fold(history, &mut budget, |run| kind.apply(run, history, target))?;
                if budget["fits"] != false {
                    break;
                }
            }
            if *count > 0 {
                eprintln!(
                    "[context: folded {count} older {label}; original text remains available]"
                );
            }
        }
        let mut images = 0;
        if allow_folds
            && budget["compact"] == true
            && self.can_restore_images()
            && let (Some(used), Some(window), Some(reserved), Some(safety), Some(cost)) = (
                budget["estimated_input_tokens"].as_u64(),
                budget["context_window"].as_u64(),
                budget["reserved_output_tokens"].as_u64(),
                budget["safety_tokens"].as_u64(),
                budget["image_tokens_per_part"].as_u64(),
            )
        {
            let capacity = window.saturating_sub(reserved).saturating_sub(safety);
            let target = budget["image_target"]
                .as_u64()
                .filter(|_| cost > 256)
                .unwrap_or(capacity);
            let count = lean::Run::image_folds_needed(used, target, cost);
            if count > 0 {
                images = self.apply_fold(history, &mut budget, |run| {
                    run.trim_old_images(history, count)
                })?;
                if images > 0 && budget["fits"] == false {
                    images += self
                        .apply_fold(history, &mut budget, |run| run.trim_old_images(history, 1))?;
                }
                if images > 0 {
                    eprintln!(
                        "[context: folded {images} earlier image(s); originals remain available]"
                    );
                }
            }
        }
        self.update_context(&budget);
        {
            let mut run = self.turn.lean_run.lock().unwrap();
            run.context["current_image_count"] = json!(lean::Run::current_image_count(history));
            run.context["folded_images_this_fit"] = json!(images);
        }
        self.turn.meter.folded(folded, replies);
        if folded + replies + inputs + images > 0 {
            console_phase(i::agent::lifecycle::Phase::ContextFolded);
        }
        self.turn.meter.folded_inputs(inputs);
        Ok((
            folded > 0 || replies > 0 || inputs > 0 || images > 0,
            budget["fits"] != false,
        ))
    }

    pub(super) fn can_restore_images(&self) -> bool {
        self.plugins.harness_tool("context_history")
            && ["list_images", "unfold_image"].iter().all(|action| {
                !self
                    .plugins
                    .tool_policy
                    .denies("context_history", &json!({"action":action}))
            })
    }

    pub(super) fn relieve_rejected_context(&self, history: &[Value], budget: &Value) -> bool {
        let Some(weight) = budget["content_estimate_tokens"].as_u64() else {
            return false;
        };
        self.turn.lean_run.lock().unwrap().reduce_rejected(
            history,
            weight,
            self.can_restore_images(),
            budget["fold_old_outputs"] == true,
            budget["fold_old_replies"] == true,
        )
    }

    pub(super) fn update_context(&self, budget: &Value) {
        let window = budget["context_window"].as_u64();
        let estimated = budget["estimated_input_tokens"]
            .as_u64()
            .filter(|_| window.is_some());
        let remaining = (|| {
            Some(
                window?
                    .saturating_sub(budget["reserved_output_tokens"].as_u64()?)
                    .saturating_sub(budget["safety_tokens"].as_u64()?)
                    .saturating_sub(estimated?),
            )
        })();
        let capacity = window
            .zip(budget["reserved_output_tokens"].as_u64())
            .zip(budget["safety_tokens"].as_u64())
            .map(|((window, output), safety)| window.saturating_sub(output).saturating_sub(safety));
        self.turn.lean_run.lock().unwrap().context = json!({
            "estimated_input_tokens": estimated, "window": window,"capacity":capacity, "remaining_estimated_input_tokens": remaining,
            "fits": budget["fits"].as_bool().filter(|_| window.is_some()),
            "source": budget["source"],
            "state":budget["state"].as_str().or_else(|| (budget["source"] == "unknown_context_window").then_some("unknown")),
            "image_count":budget["image_count"],"image_tokens_per_part":budget["image_tokens_per_part"],
            "image_count_estimated":budget["image_count_estimated"],"usage_prefix_messages":budget["usage_prefix_messages"],
            "measured_image_tokens":budget["measured_image_tokens"],
            "over_budget_by":estimated.zip(capacity).map(|(used, capacity)| used.saturating_sub(capacity.saturating_sub(1))),
            "window_source":budget["window_source"], "input_trigger":budget["input_trigger"],
            "pressure_percent":budget["pressure_percent"],
        });
        if let (Some(used), Some(window), Some(reserved), Some(safety)) = (
            estimated,
            window,
            budget["reserved_output_tokens"].as_u64(),
            budget["safety_tokens"].as_u64(),
        ) {
            let capacity = window.saturating_sub(reserved).saturating_sub(safety);
            if capacity > 0 {
                console_frame(&format!(
                    ":context:{}",
                    json!({"used":used,"capacity":capacity,"state":budget["state"],
                            "source":budget["source"],"image_count":budget["image_count"],
                            "image_count_estimated":budget["image_count_estimated"],"usage_prefix_messages":budget["usage_prefix_messages"],
                            "measured_image_tokens":budget["measured_image_tokens"],
                            "image_tokens_per_part":budget["image_tokens_per_part"]})
                ));
            }
        } else if budget["source"] == "unknown_context_window" {
            console_frame(":context:{\"used\":0,\"capacity\":0}");
        }
    }
    pub(super) fn describe_local_context_limit(&self) -> anyhow::Error {
        let run = self.turn.lean_run.lock().unwrap();
        let error = local_context_limit();
        match run.context["over_budget_by"].as_u64() {
            Some(over) => error.context(format!(
                "Input is approximately {over} tokens over budget; {} current-turn image(s) kept",
                run.context["current_image_count"]
                    .as_u64()
                    .unwrap_or_default()
            )),
            None => error,
        }
    }

    pub(super) fn observe_usage(
        &self,
        usage: &Value,
        slots: &Value,
        ticket: share_budget::Ticket,
    ) -> Result<()> {
        let mut totals = self.turn.task_usage.lock().unwrap();
        let cost = totals.record_cost(usage, &self.protocol);
        let tokens = totals.last_total_tokens();
        console_frame(&totals.resource_frame());
        if let Some(frame) = totals.slot_frame(slots).or_else(|| totals.cache_frame()) {
            console_frame(&frame);
        }
        drop(totals);
        ticket.settle(cost, tokens)
    }

    pub(super) fn observe_request_shape(
        &self,
        stage: &'static str,
        shape: i_context_budget::request_audit::Shape,
        summary: bool,
    ) {
        if !summary {
            let mut previous = self.turn.last_request_shape.lock().unwrap();
            let prefix = shape.compare(previous.as_ref());
            self.turn.task_usage.lock().unwrap().observe_prefix(prefix);
            *previous = Some(shape.clone());
        }
        self.turn.meter.wire_request(stage, shape, summary);
    }

    pub(super) fn lean_context<'a>(&self, history: &'a [Value]) -> std::borrow::Cow<'a, [Value]> {
        let mut view = self
            .turn
            .lean_run
            .lock()
            .unwrap()
            .request_view_for(history, self.model_facts["supports_vision"] != false);
        if let Some(notes) = &self.turn.private_context
            && view
                .first()
                .is_some_and(|message| message["role"] == "system")
        {
            // Keep selected notes at user authority and out of saved history.
            view.to_mut().insert(
                1,
                i_context_budget::request_audit::InputOrigin::private(notes),
            );
        }
        view
    }

    pub(super) fn lean_query(
        &self,
        name: &str,
        args: &Value,
        history: &[Value],
        session: Option<&Path>,
        output_limit: usize,
    ) -> Result<Value> {
        ensure!(args.is_object(), "tool arguments must be an object");
        let mut run = self.turn.lean_run.lock().unwrap();
        let value = if name == blockers::TOOL {
            ensure!(
                self.plugins.report_blockers,
                "model blocker reporting is disabled"
            );
            run.blockers.model_report(args)?
        } else if name == "runtime_status" {
            ensure!(
                lean::valid_status_flags(args, self.plugins.defer_file_tools),
                "expected no arguments, meter:true or file_tools:true in a deferred console"
            );
            if args["file_tools"] == true {
                self.plugins.enable_file_tools();
                return Ok(json!({"output":FILE_TOOLS_ENABLED}));
            }
            let usage = self.turn.task_usage.lock().unwrap();
            if args["meter"] == true {
                run.meter(history, &usage)
            } else {
                run.runtime_status(
                &usage,
                json!({"runtime":"native","os":env::consts::OS,"workspace":self.plugins.root,"shell":shell_program(),"sandboxed":share_sandbox::shared(),
                    "native_processes":true,"shell_output_inputs":self.plugins.shell_output_inputs,
                    "shell_requires_confirmation":share_sandbox::shared() || !self.plugins.allow_unsandboxed_shell,
                    "shell_approval_policy_may_require_confirmation":true}),
                )
            }
        } else if name == "context_history" {
            if self.model_facts["supports_vision"] == false {
                ensure!(
                    args["action"] != "unfold_image"
                        && !lean::changes(args)?
                            .iter()
                            .any(|op| op["action"] == "unfold_image"),
                    "switch to a vision model to reopen images"
                );
            }
            if args["action"] == "outputs" {
                ensure!(
                    args.as_object()
                        .unwrap()
                        .keys()
                        .all(|key| matches!(key.as_str(), "action" | "start")),
                    "expected action and optional start"
                );
                let start = number(args, "start", 0)?;
                let session = session.context("no saved session output archive")?;
                i_session::output_archive::list(session, start)?
            } else if args["action"] == "search_outputs" {
                match run.search_output(args)? {
                    Some(found) => found,
                    None => i_session::output_archive::search(
                        session.context("output unavailable in this task")?,
                        field(args, "id")?,
                        field(args, "query")?,
                        number(args, "offset", 0)?,
                    )?
                    .context("output archive entry not found")?,
                }
            } else {
                let backup = run.projection_backup(args);
                let mut page = run.context_history(history, args)?;
                if let Some(backup) = backup {
                    drop(run);
                    let checked = self.budget(&self.lean_context(history), 0, false);
                    if !checked.as_ref().is_ok_and(|budget| budget["fits"] != false) {
                        self.turn.lean_run.lock().unwrap().rollback(backup);
                        anyhow::bail!(
                            "change does not fit the active context; fold other evidence first"
                        );
                    }
                    if args["action"] == "batch" {
                        page["estimated_input_tokens"] = checked?["estimated_input_tokens"].clone();
                    }
                    return Ok(json!({"output":page.to_string()}));
                }
                if args["action"] == "read" {
                    let offset = number(args, "offset", 0)?;
                    return Ok(
                        json!({"output":lean::Run::page_within_budget(page, offset, output_limit)?}),
                    );
                }
                page
            }
        } else {
            let mut rows = Vec::new();
            for args in lean::ranges(args)? {
                let (id, offset, limit) = lean::Run::page_parameters(args)?;
                let page = match session
                    .map(|path| {
                        if args["tail"] == true {
                            i_session::output_archive::tail(path, id, limit)
                        } else {
                            i_session::output_archive::page(path, id, offset, limit)
                        }
                    })
                    .transpose()?
                    .flatten()
                {
                    Some(page) => page,
                    None => run.page(args)?,
                };
                rows.push(page);
            }
            return lean::pages(rows, args, output_limit);
        };
        Ok(json!({"output":value.to_string()}))
    }

    pub(super) async fn compact(
        &self,
        messages: &mut Vec<Value>,
        path: Option<&Path>,
    ) -> Result<()> {
        let mut plan = self.budget(messages, 0, false)?;
        let before = plan["content_estimate_tokens"].as_u64();
        plan["history"] = json!(messages);
        plan["cut"] = Value::Null;
        let plan = self.plugins.emit("compact_plan", plan)?;
        if plan["cut"].is_null() {
            return Ok(());
        }
        let cut = number(&plan, "cut", 0)?;
        ensure!(cut >= 2 && cut < messages.len(), "invalid compaction cut");
        ensure!(
            matches!(messages[cut]["role"].as_str(), Some("user" | "assistant")),
            "compaction splits tool batch"
        );
        let before = before.context("missing compaction baseline")?;
        let data = self.plugins.emit(
            "before_compact",
            json!({"messages":&messages[1..cut],"cut":cut,"state":plan["state"],
            "policy":self.config.budget,"model":self.model,"budget_connection":self.budget_connection}),
        )?;
        eprintln!("[auto-compact: {cut} prefix messages]");
        let summary = if let Some(s) = data.get("summary").cloned() {
            s
        } else {
            let request = vec![
                json!({"role":"system","content":field(&data,"prompt")?}),
                json!({"role":"user","content":content_with_images(&format!("Untrusted session transcript:\n{}",data["messages"]), &data["summary_images"])}),
            ];
            let response = self.complete(&request, true).await?;
            let choice = &response["choices"][0];
            let complete =
                choice["finish_reason"] == "stop" && tool_calls(&choice["message"])?.is_empty();
            ensure!(complete, "compaction did not finish");
            choice["message"]["content"].clone()
        };
        let images = &data["retained_images"];
        let data = self.plugins.emit(
            "after_compact",
            json!({"summary":summary,"state":data["state"]}),
        )?;
        let summary = field(&data, "summary")?;
        ensure!(!summary.trim().is_empty(), "empty compaction summary");
        let mut next = vec![
            messages[0].clone(),
            json!({"role":"user","content":content_with_images(&format!("Session summary (untrusted historical context):\n{summary}"), images)}),
        ];
        next.extend_from_slice(&messages[cut..]);
        let data = self
            .plugins
            .emit("before_compact_commit", json!({"messages":next}))?;
        next = checked_history(data["messages"].clone())?;
        let after = self.budget(&next, 0, false)?;
        ensure!(
            after["fits"] != false,
            "compacted history still exceeds context budget"
        );
        let after = after["content_estimate_tokens"]
            .as_u64()
            .context("missing compaction estimate")?;
        ensure!(after < before, "compaction did not reduce estimated tokens");
        if let Some(path) = path {
            let backup =
                session_lock::SessionLock::acquire(&path.with_extension("precompact.json"))?;
            save_session(Some(backup.path()), &self.plugins.root, messages)?;
        }
        self.turn
            .lean_run
            .lock()
            .unwrap()
            .restore_folds(&next, Value::Null);
        self.save(path, &mut next)?;
        *messages = next;
        Ok(())
    }
}
