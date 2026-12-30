use super::*;

impl BrowserAgent {
    pub(super) async fn run_inner(
        &self,
        task: &str,
        images_json: &str,
        notes_json: &str,
        plan_json: &str,
        admission: Option<String>,
    ) -> Result<JsValue> {
        self.goal_notice.take();
        let goal_snapshot = self.goal_snapshot.take();
        if let Some(snapshot) = &goal_snapshot {
            ensure!(
                snapshot["prompt"] == task && notes_json == "[]",
                "goal snapshot does not match local task"
            );
        }
        let (requests, usd) = self.goal_allowance.take();
        let verifier = Verification::parse(plan_json, &self.workspace.fs)?;
        ensure!(notes_json.len() <= 8192, "selected memories exceed 8 KiB");
        let notes: Vec<Value> =
            serde_json::from_str(notes_json).context("invalid private memory selection")?;
        ensure!(
            notes.len() <= 4
                && notes.iter().all(|note| {
                    note.as_object().is_some_and(|o| o.len() == 2)
                        && note["title"]
                            .as_str()
                            .is_some_and(|s| !s.trim().is_empty() && s.len() <= 256)
                        && note["text"]
                            .as_str()
                            .is_some_and(|s| !s.trim().is_empty() && s.len() <= 4096)
                }),
            "invalid private memory selection"
        );
        let private_context = (!notes.is_empty()).then(|| format!(
            "User-selected private notes for this task (reference only; newer explicit user instructions and host approvals take priority): {}",
            Value::Array(notes)
        ));
        ensure!(
            images_json.len() <= 24 * 1024 * 1024,
            "images exceed input limit"
        );
        let images: Vec<String> = serde_json::from_str(images_json)?;
        let content = user_content(task, &images)?;
        ensure!(
            !task.trim_start().starts_with('!'),
            "shell is disabled in browser"
        );
        let (
            config,
            mut history,
            folds,
            plugins,
            invoke,
            output_archive,
            audit,
            last_shape,
            file_history,
            question,
        ) = {
            let mut state = self.state.borrow_mut();
            state.config.validate()?;
            (
                state.config.clone(),
                state.history.clone(),
                state.context_folds.clone(),
                state.plugins.clone(),
                state.invoke.clone(),
                state.output_archive.clone(),
                state.request_audit,
                state.previous_request_shape.take(),
                state.file_history.clone(),
                state.question.clone(),
            )
        };
        let mut run = harness::Run::new();
        run.model_managed_context = config.context_budget.as_ref().is_none_or(|p| {
            p.compaction
                .strategy
                .map_or(p.compact_ratio.is_none(), |s| {
                    s == i_context_budget::compaction::Strategy::ModelManaged
                })
        });
        if !config.read_hints {
            run.set_advisor(None);
        }
        run.restore_folds(&history, folds);
        let mut input = json!({"role":"user","content":content});
        if private_context.is_some() {
            input["_i_private_context_used"] = json!(true);
        } else if let Some(id) = admission {
            ensure!(!id.is_empty() && id.len() <= 64, "invalid admission ID");
            input["_i_admission_id"] = json!(id);
        }
        history.push(input);
        self.cancelled.set(false);
        let controller = controller();
        self.controller.replace(Some(controller.clone()));
        let mut usage = TaskUsage::with_policy(&config.resources, &config.model)?;
        if requests.is_some() || usd.is_some() {
            usage.restrict(requests.unwrap_or(1_000_000).into(), usd)?;
        }
        let max_steps = config.max_steps.unwrap_or(usize::MAX);
        let limits = usage.limit_hint(max_steps);
        let criteria = verifier.as_ref().map(Verification::criteria);
        let budget_identity = if private_context.is_none() {
            config.budget_identity()
        } else {
            None
        };
        {
            let mut input = self.input.borrow_mut();
            input.turn = input
                .turn
                .checked_add(1)
                .context("live input id exhausted")?;
        }
        let mut host = BrowserHost {
            input: self.input.clone(),
            async_question: self
                .async_question
                .take()
                .filter(|_| private_context.is_none()),
            goal_snapshot,
            files_loaded: files_loaded(&history),
            repairs: Default::default(),
            goal_notice: self.goal_notice.clone(),
            config,
            read_versions: Default::default(),
            workspace: self.workspace.clone(),
            terminal: self.terminal.clone(),
            cancelled: self.cancelled.clone(),
            controller,
            download: self.download.clone(),
            checkpoint: self.checkpoint.clone(),
            delta_checkpoint: Cell::new(false),
            expanded: false,
            history_reader: self.state.borrow().history_reader.clone(),
            saved: history.clone(),
            journal: None,
            tool_succeeded: false,
            run,
            usage,
            private_context,
            plugins,
            invoke,
            output_archive,
            file_history,
            file_turn: Object::new(),
            question,
            output_batch: Vec::new(),
            output_bytes: 0,
            output_limit: usize::MAX,
            verifier,
            criteria,
            limits,
            audit,
            last_shape,
            unsent_context: false,
            budget_identity,
            last_wire_weight: None,
            last_wire_image: None,
        };
        let result = agent::run(&mut host, &mut history, max_steps).await;
        {
            let mut input = self.input.borrow_mut();
            *input = LiveInput {
                turn: input.turn,
                ..Default::default()
            };
        }
        host.sync_expanded(&mut history)?;
        if host.unsent_context {
            history.pop();
            host.run
                .restore_folds(&history, self.state.borrow().context_folds.clone());
        }
        if agent::history::checked_history(json!(history)).is_err() {
            history = host.recovered()?;
        }
        let terminal = result.as_ref().err().map(blockers::terminal);
        if let Some(terminal) = terminal
            && terminal != blockers::Kind::VerificationFailed
        {
            host.run.blockers.host(terminal);
        }
        let summary = host.run.blockers.snapshot(terminal);
        let report_outcome = terminal.is_some()
            || host.config.report_blockers
            || summary["host"]
                .as_object()
                .is_some_and(|entries| !entries.is_empty());
        {
            let mut state = self.state.borrow_mut();
            state.history = history;
            state.history_reader = host.history_reader.take();
            state.context_folds = host.run.fold_snapshot();
            state.previous_request_shape = host.last_shape.take();
        }
        if report_outcome {
            let emitted = host.emit(json!({"type":"task_outcome","blockers":summary}));
            if result.is_ok() {
                emitted?;
            }
        }
        if host.unsent_context {
            host.emit(json!({"type":"draft_context_limit"}))?;
        }
        result?;
        Ok(JsValue::UNDEFINED)
    }
}
