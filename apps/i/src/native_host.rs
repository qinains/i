use super::*;

pub(super) struct NativeHost<'a> {
    pub(super) disk_workspace: PathBuf,
    pub(super) session: Option<&'a Path>,
    pub(super) i18n: &'a i18n::I18n,
    pub(super) saved: Vec<Value>,
    pub(super) archived_result: bool,
    pub(super) pending_archive: Vec<(String, Value)>,
    pub(super) cancel_file: Option<PathBuf>,
    pub(super) output_limit: usize,
    pub(super) archive: i_session::output_archive::Batch,
    pub(super) verifier: Option<verification::Verification>,
    pub(super) meter: task_meter::Meter,
    pub(super) first_turn: bool,
    pub(super) preflight_done: bool,
}
impl NativeHost<'_> {
    async fn wait_for_disk(&self) -> Result<()> {
        storage_wait::wait(
            &self.disk_workspace,
            self.session,
            self.cancel_file.as_deref(),
        )
        .await
    }
}
pub(super) fn archive_pending_preview(result: &Value) -> Value {
    let mut preview = result.clone();
    let text = result["output"].as_str().unwrap_or_default();
    let head = if text.starts_with("ERROR:") {
        "ERROR: "
    } else {
        ""
    };
    preview["output"] = json!(format!(
        "{head}[Full tool output not yet saved]\n{}",
        text.split_once('\n').map_or("", |(_, preview)| preview)
    ));
    preview
}
impl ApplicationHost<Api, Workspace> for NativeHost<'_> {
    async fn before_turn(
        &mut self,
        services: &Services<Api, Workspace>,
        messages: &mut Vec<Value>,
    ) -> Result<()> {
        self.wait_for_disk().await?;
        let first = std::mem::replace(&mut self.first_turn, false);
        let session = self.session;
        // A promotion is advisory, not steering. Finish the current tool batch;
        // consume it only if this worker actually needs another model request.
        if let Some(notice) = self.cancel_file.as_ref().map(|p| p.with_extension("goal"))
            && notice.try_exists()?
        {
            let prompt: String =
                serde_json::from_slice(&i_session::state::read_bounded(&notice, 65536)?)?;
            ensure!(prompt.starts_with("Session goal: "), "invalid goal notice");
            std::fs::remove_file(notice)?;
            messages.push(json!({"role":"user","content":prompt}));
        }
        self.preflight_done = services
            .provider()
            .call_async(|api, _| async move {
                if api.turn.private_turn {
                    return Ok(false);
                }
                *messages = checked_history(
                    api.plugins
                        .emit("before_turn", json!({"messages":messages}))?["messages"]
                        .take(),
                )?;
                let uses_compactor = api.plugins.handles("compact_plan");
                let preflight = first && !uses_compactor;
                let next = api.prepare_save(session, messages)?;
                if preflight && !api.fit_context(&next)?.1 {
                    let summary = api.try_summary(&next).await;
                    if !matches!(summary, Ok(true)) {
                        console_frame(":draft-context-limit");
                        return Err(summary
                            .err()
                            .unwrap_or_else(|| api.describe_local_context_limit()));
                    }
                }
                api.commit_save(session, &next)?;
                *messages = next;
                if first && api.turn.private_context.is_some() {
                    api.with_session_writer(session, |writer| writer.mark_private_context())?;
                }
                if uses_compactor {
                    api.compact(messages, session).await?;
                }
                Ok(preflight)
            })
            .await?;
        Ok(())
    }
    async fn complete(
        &mut self,
        services: &Services<Api, Workspace>,
        history: &[Value],
    ) -> Result<Value> {
        self.wait_for_disk().await?;
        let preflight_done = std::mem::take(&mut self.preflight_done);
        services
            .provider()
            .call_async(|api, _| async move {
                if !preflight_done {
                    let (mut changed, mut fits) = api.fit_context(history)?;
                    if !fits && api.try_summary(history).await? {
                        fits = true;
                        changed = true;
                    }
                    if changed && !api.turn.private_turn {
                        api.write_checkpoint(self.session, history)?;
                    }
                    if !fits {
                        if api.turn.private_turn && api.turn.task_usage.lock().unwrap().resources()["requests"] == 0 {
                            console_frame(":draft-context-limit");
                        }
                        return Err(api.describe_local_context_limit());
                    }
                }
                api.turn.lean_run.lock().unwrap().measure_folds(history, &mut api.turn.task_usage.lock().unwrap());
                let context = api.lean_context(history);
                let _waiting_model = ConsoleModelWait::new();
                let result = api.complete_fitted(&context, false, None, false).await;
                if result.as_ref().is_err_and(|error| error.is::<worker::ContextRejection>())
                    && api.config.network_retries != Some(0)
                    && (api.plugins.provider["completion"] != "plugin"
                        || api.plugins.managed_context())
                    && !api.plugins.handles("compact_plan")
                    && !api.config.provider_operations
                    && api.turn.network.lock().unwrap().can_start()
                {
                    let before = api.budget(&context, 0, false)?;
                    let relieved = api.relieve_rejected_context(history, &before);
                    let projected = api.lean_context(history);
                    let lossless_fits = relieved && api.budget(&projected, 0, false)?["fits"] == true;
                    if lossless_fits || api.try_summary(history).await? {
                        let context = api.lean_context(history);
                        let after = api.budget(&context, 0, false)?;
                        api.update_context(&after);
                        if after["fits"] == true
                            && let (Some(before), Some(after)) = (
                                before["content_estimate_tokens"].as_u64(),
                                after["content_estimate_tokens"].as_u64(),
                            )
                            && after < before
                        {
                            if !api.turn.private_turn {
                                api.write_checkpoint(self.session, history)?;
                            }
                            let rejected_bytes = result.as_ref().err()
                                .and_then(|error| error.downcast_ref::<RejectedPayloadBytes>())
                                .map(|size| size.0);
                            if rejected_bytes.is_none() {
                                eprintln!("[context: provider rejected the request; retrying once with less history]");
                            }
                            api.turn.lean_run.lock().unwrap().measure_folds(history, &mut api.turn.task_usage.lock().unwrap());
                            return api.complete_fitted(&context, false, rejected_bytes, false).await;
                        }
                    }
                }
                result
            })
            .await
    }
    async fn steering_pending(&mut self, services: &Services<Api, Workspace>) -> Result<bool> {
        let Some(inbox) = env::var_os(i_session::steering::INBOX_ENV) else {
            return Ok(false);
        };
        if services.provider().call(|api, _| api.turn.private_turn)? {
            return Ok(false);
        }
        i_session::steering::has_pending(Path::new(&inbox))
    }
    async fn before_tools(
        &mut self,
        services: &Services<Api, Workspace>,
        history: &[Value],
        pending: usize,
    ) -> Result<usize> {
        self.wait_for_disk().await?;
        let budget = services
            .provider()
            .call(|api, _| api.budget(&api.lean_context(history), pending, false))??;
        services.provider().call(|api, _| {
            api.update_context(&budget);
            api.turn
                .lean_run
                .lock()
                .unwrap()
                .begin_batch(&api.turn.task_usage.lock().unwrap());
        })?;
        let limit = services
            .workspace()
            .call(|workspace, _| workspace.io_limit)?;
        let limit = number(&budget, "tool_output_bytes", limit)?.min(limit);
        self.output_limit = limit;
        let paging = services
            .provider()
            .call(|api, _| api.plugins.output_paging)?;
        let assistant = history
            .last()
            .context("missing assistant tool batch")?
            .clone();
        let calls: Vec<_> = tool_calls(&assistant)?
            .iter()
            .map(|call| json!({"id":call["id"],"status":"pending"}))
            .collect();
        self.saved = history[..history.len() - 1].to_vec();
        let journal = json!({"assistant":assistant,"calls":calls});
        services.provider().call(|api, _| {
            api.write_checkpoint(self.session, &self.saved)?;
            api.with_session_writer(self.session, |writer| writer.begin(&journal))
        })??;
        // The paging path budgets the payload and writes an indivisible
        // archive reference. The final request still passes the hard limit check.
        Ok(if paging { usize::MAX } else { limit })
    }
    async fn after_dispatch(
        &mut self,
        services: &Services<Api, Workspace>,
        _: &[Value],
        call: &Value,
        result: &Value,
    ) -> Result<()> {
        let id = field(call, "id")?;
        if std::mem::take(&mut self.archived_result) {
            let preview = archive_pending_preview(result);
            services.provider().call(|api, _| {
                api.tool_checkpoint(self.session, id, "finished", Some(&preview))
            })??;
            self.pending_archive.push((id.to_owned(), result.clone()));
        } else {
            services
                .provider()
                .call(|api, _| api.tool_checkpoint(self.session, id, "finished", Some(result)))??;
        }
        Ok(())
    }
    async fn dispatch(
        &mut self,
        services: &Services<Api, Workspace>,
        call: &Value,
        slots: usize,
    ) -> Result<Value> {
        let _tool = self.meter.span("tool");
        let cancel_file = self.cancel_file.as_deref();
        let prior_history = &self.saved;
        let session = self.session;
        let id = field(call, "id")?;
        self.archived_result = false;
        let archived_result = &mut self.archived_result;
        let archive = &mut self.archive;
        let output_limit = self.output_limit;
        services
            .provider()
            .call_async(|provider, _| async move {
                let api = &*provider;
                let waiting = || api.tool_checkpoint(session, id, "waiting_approval", None);
                let executing = || api.tool_checkpoint(session, id, "executing", None);
                let invocation = api.plugins.emit(
                    "before_tool",
                    json!({"name":call["function"]["name"],"arguments":call["function"]["arguments"]}),
                )?;
                let name = field(&invocation, "name")?;
                let arguments = field(&invocation, "arguments")?;
                if console_tools_enabled() {
                    console_frame(&format!(":tool-view:{}",i::agent::display_tool_call(&call["id"],name,arguments)));
                }
                let parsed = serde_json::from_str(arguments).context("invalid tool arguments");
                if let Ok(args) = &parsed {
                    api.turn.meter.tool_input(name, args);
                }
                let result = match parsed {
                    Ok(args) if name == i_services::terminal::TOOL => {
                        services.workspace().call(|workspace, _| {
                            ensure!(i_services::terminal::enabled() && !api.turn.private_turn, "terminal unavailable");
                            let action = i_services::terminal::Action::parse(&args)?;
                            // Start/send use the shell approval below; stop has its own effect.
                            let stop = matches!(action, i_services::terminal::Action::Stop { .. });
                            workspace.authorize_tool(name, &args, &api.plugins, None, !stop, &waiting)?;
                            if let Some(command) = action.shell_input() {
                                let input = json!({"command": command, "background_terminal": args});
                                workspace.authorize_tool("shell", &input, &api.plugins, None, false, &waiting)?;
                            }
                            ensure!(!services.is_cancelled() && !cancel_file.is_some_and(Path::exists), "cancelled");
                            executing()?;
                            console_frame(&format!(":terminal:{args}"));
                            let reply: String = serde_json::from_str(&prompt("")?)?;
                            Ok(json!({"output":reply}))
                        })?
                    }
                    Ok(args) if name == i::agent::question::TOOL => {
                        services.workspace().call(|workspace, _| {
                            let spec = i::agent::question::validate(&args)?;
                            ensure!(interactive_question(), "no interactive question channel");
                            workspace.authorize_tool(name, &args, &api.plugins, None, true, &waiting)?;
                            api.tool_checkpoint(session, id, "waiting_user", None)?;
                            console_phase(i::agent::lifecycle::Phase::QuestionRequested);
                            console_frame(&format!(":question:{spec}"));
                            let response = prompt("");
                            console_frame(":question-done");
                            let response = serde_json::from_str(&response?)?;
                            let answer = i::agent::question::answer(&spec, &response)?;
                            Ok(json!({"output":answer.to_string()}))
                        })?
                    }
                    Ok(args) if api.plugins.harness_tool(name) => {
                        services.workspace().call(|workspace, _| {
                            workspace.authorize_tool(name, &args, &api.plugins, None, true, &waiting)?;
                            if name == "context_history" {
                                if args["action"] == "search_outputs" {
                                    let read=json!({"id":field(&args,"id")?,"offset":number(&args,"offset",0)?,"destination":name});
                                    workspace.authorize_tool(lean::OUTPUT_PAGE_TOOL,&read,&api.plugins,None,true,&waiting)?;
                                }
                                for op in lean::changes(&args)? {
                                    workspace.authorize_tool(name, op, &api.plugins, None, true, &waiting)?;
                                }
                            }
                            if name == lean::OUTPUT_PAGE_TOOL && args.get("ranges").is_some(){
                                for row in lean::ranges(&args)?{
                                    workspace.authorize_tool(name,row,&api.plugins,None,true,&waiting)?;
                                }
                            }
                            executing()?;
                            api.lean_query(name, &args, prior_history, session, output_limit)
                        })?
                    }
                    Ok(args) => {
                        services
                            .workspace()
                            .call_async(|workspace, _| async move {
                                let record=|change|api.with_session_writer(session,|writer|writer.file_change(json!(change)));
                                workspace
                                    .dispatch_tool(name, &args, &api.plugins, slots, ToolLifecycle {
                                        load_output: &|key, limit| {
                                            ensure!(!api.turn.private_turn, "output inputs unavailable in private turns");
                                            if let Some(path)=session
                                                && let Some(text)=i_session::output_archive::complete(path,key,limit)? {
                                                return Ok(text);
                                            }
                                            api.turn.lean_run.lock().unwrap().complete_output(key,limit)
                                        },
                                        waiting: &waiting,
                                        executing: &executing,
                                        cancelled: &|| services.is_cancelled() || cancel_file.is_some_and(Path::exists),
                                        record:if session.is_some()&&!api.turn.private_turn {Some(&record)} else {None},
                                    })
                                    .await
                            })
                            .await
                    }
                    Err(error) => Err(error),
                };
                let mut result = result.unwrap_or_else(|e| {
                    api.turn.lean_run.lock().unwrap().blockers.tool_error(&e);
                    json!({"output":format!("ERROR: {e:#}")})
                });
                if name == "shell" && let Some(fields) = result.as_object_mut()
                    && fields.remove("_i_shell_timed_out") == Some(json!(true))
                {
                    api.turn.lean_run.lock().unwrap().blockers.host(blockers::Kind::ToolTimedOut);
                }
                let diff = result.as_object_mut().and_then(|object|object.remove("_i_diff"))
                    .filter(|_| matches!(name, "write" | "edit")).unwrap_or_default();
                result["name"] = json!(name);
                let mut result = api.plugins.emit("after_tool", result)?;
                let captured = result["output"].as_str().unwrap_or_default().len();
                let display = (console_tools_enabled() || diff.is_object())
                    .then(|| i::agent::tool_display(result["output"].as_str().unwrap_or_default(), diff));
                if api.plugins.output_paging {
                    *archived_result=api.turn.lean_run.lock().unwrap().finish_output(name,arguments,&mut result,output_limit,
                        |_,text| session.and_then(|path| archive.store(path,name,text)))?;
                } else {
                    api.turn.lean_run.lock().unwrap().observe_read(name,arguments,&result);
                }
                let rendered = result["output"].as_str().unwrap_or_default();
                let rendered = if api.plugins.output_paging {rendered.len()}
                    else {clipped_len(rendered, output_limit)};
                api.turn.meter.tool_output(name, captured, rendered);
                if let Some(display) = display {
                    result["_i_tool_display"] = display;
                }
                Ok(result)
            })
            .await
    }
    async fn checkpoint(
        &mut self,
        services: &Services<Api, Workspace>,
        history: &mut Vec<Value>,
    ) -> Result<()> {
        self.wait_for_disk().await?;
        if let Some(session) = self.session {
            let archived = {
                let _span = self.meter.span("storage");
                std::mem::take(&mut self.archive).commit(session)
            };
            match archived {
                Ok(near_limit) => {
                    if near_limit {
                        eprintln!(
                            "[tool output archive reached 80% of its session quota; consider starting a new session]"
                        );
                    }
                    let outputs = std::mem::take(&mut self.pending_archive);
                    services.provider().call(|api, _| {
                        api.with_session_writer(Some(session), |writer| writer.archived(outputs))
                    })??;
                }
                Err(error) => {
                    eprintln!("[tool output not archived: {error:#}]");
                    for (id, result) in self.pending_archive.drain(..) {
                        if let Some(message) = history
                            .iter_mut()
                            .rev()
                            .find(|msg| msg["tool_call_id"] == id)
                        {
                            message["content"] = archive_pending_preview(&result)["output"].clone();
                        }
                    }
                }
            }
        }
        services
            .provider()
            .call(|api, _| api.save(self.session, history))??;
        self.saved = history.clone();
        Ok(())
    }
    async fn finish(
        &mut self,
        services: &Services<Api, Workspace>,
        history: &[Value],
    ) -> Result<()> {
        services.provider().call(|api, _| {
            if !api.turn.private_turn {
                api.plugins.emit("finish", json!({"messages":history}))?;
            }
            Ok::<_, anyhow::Error>(())
        })??;
        Ok(())
    }
    async fn verify_completion(
        &mut self,
        services: &Services<Api, Workspace>,
    ) -> Result<i::agent::CompletionCheck> {
        let Some(plan) = &mut self.verifier else {
            return Ok(i::agent::CompletionCheck::Pass);
        };
        let _span = self.meter.span("verification");
        let cancel = self.cancel_file.as_deref();
        services.provider().call(|api, _| {
            let result = services.workspace().call(|ws, _| {
                plan.run(ws, &api.plugins, &|| {
                    services.is_cancelled() || cancel.is_some_and(Path::exists)
                })
            })??;
            if matches!(result, i::agent::CompletionCheck::Failed { .. }) {
                api.turn
                    .lean_run
                    .lock()
                    .unwrap()
                    .blockers
                    .host(blockers::Kind::VerificationFailed);
            }
            Ok(result)
        })?
    }
    fn verifies_completion(&self) -> bool {
        self.verifier.is_some()
    }
    fn emit(&mut self, event: Value) -> Result<()> {
        match event["type"].as_str() {
            Some("step" | "lifecycle") if console_tools_enabled() => {
                console_frame(&format!(":tool-view:{event}"))
            }
            Some("step") => {
                let step = event["step"].to_string();
                let max = event["max_steps"].to_string();
                eprintln!(
                    "{}",
                    if event["max_steps"] == json!(usize::MAX) {
                        self.i18n.tf("status.step", &[&step])
                    } else {
                        self.i18n.tf("status.step_of", &[&step, &max])
                    }
                );
            }
            Some("assistant") => println!("{}", field(&event, "text")?),
            Some("tool") if console_tools_enabled() => {}
            Some("tool_result") if console_tools_enabled() => {
                console_frame(&format!(":tool-view:{event}"));
            }
            Some("tool") => eprintln!(
                "tool: {} {}",
                field(&event, "name")?,
                clip(field(&event, "arguments")?, 500)
            ),
            Some("tool_result") => eprintln!("{}", field(&event, "text")?),
            _ => {}
        }
        Ok(())
    }
    fn cancelled(&self) -> bool {
        self.cancel_file.as_deref().is_some_and(Path::exists)
    }
}
