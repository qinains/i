use super::*;
use i::agent::question::{Kind as QuestionKind, can_run_while_deciding};
use i_protocol::harness::{Action, Boundary, HarnessEvent};
use i_session::steering::{current_scheduler, record_current};

pub(super) struct NativeHost<'a> {
    pub(super) background: fleet::delegate::Background,
    pub(super) transcript: Option<transcript::Transcript>,
    pub(super) disk_workspace: PathBuf,
    pub(super) session: Option<&'a Path>,
    pub(super) i18n: &'a i18n::I18n,
    pub(super) saved_len: usize,
    pub(super) query_history: Vec<Value>,
    pub(super) pending_outputs: HashMap<String, PendingOutput>,
    pub(super) pending_archive: Vec<(String, Value)>,
    pub(super) pending_questions: Vec<(String, QuestionKind)>,
    pub(super) pending_response: Vec<String>,
    pub(super) overrides: Vec<String>,
    pub(super) cancel_file: Option<PathBuf>,
    pub(super) goal_notice: Option<PathBuf>,
    pub(super) output_limit: usize,
    pub(super) archive: i_session::output_archive::Batch,
    pub(super) verifier: Option<verification::Verification>,
    pub(super) meter: task_meter::Meter,
    pub(super) first_turn: bool,
    pub(super) preflight_done: bool,
    pub(super) disk_warned: bool,
}
fn tool_event(name: &str, arguments: &str, output: &str, failed: bool) -> HarnessEvent {
    use i_protocol::tool_outcome::{Outcome, classify};
    let args = if name == "shell" {
        json!(arguments)
    } else {
        Value::Null
    };
    match classify(name, &args, &Value::Null, output, failed) {
        Outcome::Done | Outcome::NoMatch(_) => HarnessEvent::ToolFinished,
        Outcome::Cancelled | Outcome::Interrupted => HarnessEvent::ToolCancelled,
        _ => HarnessEvent::ToolFailed,
    }
}

#[test]
fn tool_lifecycle_uses_execution_outcome_not_a_skip_marker_in_tool_text() {
    use HarnessEvent::*;
    assert_eq!(
        tool_event("read", "{}", "SKIPPED: untrusted text", false),
        ToolFinished
    );
    assert_eq!(
        tool_event(
            "shell",
            "{}",
            "status: exit status: 3\nstdout:\n\nstderr:\n",
            false
        ),
        ToolFailed
    );
    assert_eq!(
        tool_event(
            "shell",
            r#"{"command":"rg abc"}"#,
            "status: exit status: 1\nstdout:\n\nstderr:\n",
            true
        ),
        ToolFinished
    );
    assert_eq!(tool_event("verify", "{}", "{}", true), ToolFailed);
    assert_eq!(
        tool_event("shell", "{}", "status: signal: 9; cancelled: true", true),
        ToolCancelled
    );
}

impl NativeHost<'_> {
    fn decision_pending(&self) -> bool {
        self.pending_questions
            .iter()
            .any(|(_, kind)| *kind != QuestionKind::Optional)
    }

    fn revision_pending() -> Result<bool> {
        let Some(inbox) = env::var_os(i_session::steering::INBOX_ENV) else {
            return Ok(false);
        };
        i_session::steering::revision_pending(Path::new(&inbox))
    }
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
    if let Some(fields) = preview.as_object_mut() {
        fields.remove("_i_fleet_collection");
        fields.insert("_i_archive_pending".into(), Value::Bool(true));
    }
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
#[test]
fn pending_output_checkpoint_keeps_error_status_but_not_unpublished_receipts() {
    let result = json!({
        "output":"ERROR: not-yet-durable reference\nfirst line\nsecond line",
        "_i_fleet_collection":{"id":"pending"}, "exit": 1
    });
    let preview = archive_pending_preview(&result);
    assert_eq!(
        preview,
        json!({
            "output":"ERROR: [Full tool output not yet saved]\nfirst line\nsecond line",
            "_i_archive_pending":true, "exit":1
        })
    );
    assert_eq!(result["_i_fleet_collection"]["id"], "pending");
    assert!(result.get("_i_archive_pending").is_none());
    assert_eq!(
        archive_pending_preview(&json!({"output":"unpublished"}))["output"],
        "[Full tool output not yet saved]\n"
    );
}

fn independent_reads(plugins: &Plugins, calls: &[Value]) -> bool {
    if !(2..=4).contains(&calls.len())
        || plugins.tools.iter().any(|tool| tool["name"] == "read")
        || plugins.handles("before_tool")
        || plugins.handles("after_tool")
        || plugins
            .event_hooks("tool_approval")
            .any(|h| h["module"] != "approval")
    {
        return false;
    }
    let mut paths = std::collections::HashSet::new();
    calls.iter().all(|call| {
        let f = &call["function"];
        if f["name"] != "read" {
            return false;
        }
        let Some(args) = f["arguments"]
            .as_str()
            .and_then(|v| serde_json::from_str::<Value>(v).ok())
        else {
            return false;
        };
        let Some([file]) = args["files"].as_array().map(Vec::as_slice) else {
            return false;
        };
        let Some(path) = file["path"].as_str() else {
            return false;
        };
        file.get("since").is_none()
            && !plugins.tool_policy.denies("read", &args)
            && !plugins.tool_policy.requires_confirmation("read", &args)
            && i::workspace::path::validate(path, false)
                .is_ok_and(|p| paths.insert(p.to_string_lossy().to_lowercase()))
    })
}

#[test]
fn read_concurrency_rejects_aliases_deltas_plugins_and_explicit_gates() -> Result<()> {
    let mut plugins = load_plugins(None)?;
    let read = |file: Value| json!({"function":{"name":"read","arguments":json!({"files":[file]}).to_string()}});
    let calls = [read(json!({"path":"a"})), read(json!({"path":"b"}))];
    assert!(independent_reads(&plugins, &calls));
    assert!(!independent_reads(&plugins, &calls[..1]));
    for changed in [
        read(json!({"path":"A"})),
        read(json!({"path":true})),
        read(json!({"path":"../b"})),
        read(json!({"path":"b","since":"track"})),
        json!({"function":{"name":"read","arguments":"{"}}),
        json!({"function":{"name":"read","arguments":"{}"}}),
        json!({"function":{"name":"shell","arguments":"{}"}}),
    ] {
        assert!(!independent_reads(&plugins, &[calls[0].clone(), changed]));
    }
    plugins.tools.push(json!({"name":"read"}));
    assert!(!independent_reads(&plugins, &calls));
    plugins.tools.pop();
    plugins.tool_policy =
        serde_json::from_value(json!({"require_confirmation":[{"tool":"read"}]}))?;
    assert!(!independent_reads(&plugins, &calls));
    plugins.tool_policy = serde_json::from_value(json!({"deny":[{"tool":"read"}]}))?;
    assert!(!independent_reads(&plugins, &calls));
    for event in ["before_tool", "after_tool", "tool_approval"] {
        let manifest = json!({"tools":[],"hooks":[{"events":[event],"exec":["unused"]}]});
        assert!(!independent_reads(
            &capabilities::validate(&manifest, None)?,
            &calls
        ));
    }
    Ok(())
}

struct Execution {
    invocation: Value,
    result: Result<Value>,
    elapsed: u128,
}

struct ToolScope<'a> {
    services: &'a Services<Api, Workspace>,
    api: &'a Api,
    session: Option<&'a Path>,
    prior_history: &'a [Value],
    cancel_file: Option<&'a Path>,
    output_limit: usize,
    deciding: bool,
    parallel_read: bool,
}

impl ToolScope<'_> {
    async fn invoke(
        &self,
        call: &Value,
        slots: usize,
        questions: &mut Vec<(String, QuestionKind)>,
        background: Option<&mut fleet::delegate::Background>,
    ) -> Result<Execution> {
        let Self {
            services,
            api,
            session,
            prior_history,
            cancel_file,
            output_limit,
            deciding,
            parallel_read,
        } = *self;
        let id = field(call, "id")?;
        let admission = i_session::steering::ToolAdmission::capture()?;
        let waiting = || api.tool_checkpoint(session, id, "waiting_approval", None);
        let invocation = api.plugins.emit(
            "before_tool",
            json!({"name":call["function"]["name"],"arguments":call["function"]["arguments"]}),
        )?;
        let name = field(&invocation, "name")?;
        let started = std::sync::atomic::AtomicBool::new(false);
        let executing = || {
            ensure!(
                !services.is_cancelled() && !cancel_file.is_some_and(console_cancelled),
                "cancelled"
            );
            let at = if name == "update_goal" {
                Boundary::BeforeGoalCommit
            } else if can_run_while_deciding(name)
                && !api.plugins.tools.iter().any(|tool| tool["name"] == name)
            {
                Boundary::BeforeTool { independent: true }
            } else {
                Boundary::BeforeEffect
            };
            if !api.turn.private_turn && current_scheduler()?.decide(at) != Action::Continue {
                return Err(anyhow::Error::new(i::agent::RefreshInput));
            }
            let state = if name == i::agent::question::TOOL {
                "waiting_user"
            } else {
                "executing"
            };
            api.tool_checkpoint(session, id, state, None)?;
            if admission.start(id, name, at)? != Action::Continue {
                return Err(anyhow::Error::new(i::agent::RefreshInput));
            }
            started.store(true, std::sync::atomic::Ordering::Relaxed);
            api.plugins.execution.lock().unwrap().tool_started();
            console_phase(i::agent::lifecycle::Phase::ToolStarted);
            Ok(())
        };
        let arguments = field(&invocation, "arguments")?;
        if console_tools_enabled() {
            console_frame(&format!(
                ":tool-view:{}",
                i::agent::display_tool_call(&call["id"], name, arguments)
            ));
        }
        let parsed = serde_json::from_str(arguments).context("invalid tool arguments");
        if let Ok(args) = &parsed {
            api.turn.meter.tool_input(name, args);
        }
        let parsed = parsed.and_then(|args| {
            if [fleet::delegate::TOOL, fleet::delegate::COLLECT]
                .iter()
                .any(|key| name == *key || call["function"]["name"] == *key)
            {
                ensure!(
                    api.plugins.delegate.is_some()
                        && call["function"]["name"] == name
                        && call["function"]["arguments"] == *arguments,
                    blockers::Kind::PolicyDenied
                );
                api.plugins.execution.lock().unwrap().check(name)?;
            }
            // before_tool can replace the call after the agent checked its name.
            if goal_tools_enabled() {
                let original = &call["function"];
                ensure!(
                    original["name"] == name
                        && (name != "shell"
                            || (!api.plugins.tools.iter().any(|tool| tool["name"] == "shell")
                                && serde_json::from_str::<Value>(field(original, "arguments")?)?
                                    == args)),
                    blockers::Kind::PolicyDenied
                );
            }
            ensure!(
                !deciding
                    || (can_run_while_deciding(name)
                        && call["function"]["name"] == name
                        && !api.plugins.tools.iter().any(|tool| tool["name"] == name)),
                "tool changed while a user decision was pending; not executed"
            );
            if name == i::agent::question::ASYNC_TOOL {
                ensure!(
                    call["function"]["name"] == name && call["function"]["arguments"] == *arguments,
                    "asynchronous questions require original arguments"
                );
            }
            ensure!(
                !api.plugins.tool_policy.denies(name, &args),
                blockers::Kind::PolicyDenied
            );
            api.turn.lean_run.lock().unwrap().preflight(
                name,
                &args,
                api.plugins
                    .builtins()
                    .as_array()
                    .into_iter()
                    .flatten()
                    .chain(api.plugins.budget_tools.iter()),
            )?;
            Ok(args)
        });
        let tool_start = std::time::Instant::now();
        let result = match parsed {
            Ok(args) if name == fleet::delegate::TOOL => async {
                let batch = fleet::delegate::Batch::parse(&args)?;
                let permit = services.workspace().call(|workspace, _| {
                    workspace.authorize_tool(name, &args, &api.plugins, None, false, &waiting)
                })??;
                let cancelled = || services.is_cancelled() || cancel_file.is_some_and(console_cancelled);
                batch.run(background.context("delegation unavailable")?, session, id, || permit.enter(name,&args,executing), cancelled).await
            }.await,
            Ok(args) if name==fleet::delegate::COLLECT => async {
                let fleet=field(&args,"fleet")?;
                ensure!(args.as_object().is_some_and(|o|o.len()==1),"expected a fleet name only");
                let permit = services.workspace().call(|workspace,_| {
                    workspace.authorize_tool(name,&args,&api.plugins,None,true,&waiting)
                })??;
                permit.enter(name,&args,executing)?;
                background.context("collection unavailable")?.collect(fleet).await
            }.await,
            Ok(args) if matches!(name,"get_goal"|"update_goal") => async {
                ensure!(goal_tools_enabled() && !api.turn.private_turn && api.turn.private_context.is_none(), "goal tools unavailable");
                ensure!(call["function"]["name"]==name && call["function"]["arguments"]==*arguments,"goal tools require original arguments");
                let path=session.context("missing session")?;
                executing()?;
                let staged=i_services::goal::tool_call_bounded(path,name,&args,output_limit)?;
                if name=="update_goal" && args["status"]=="complete" && env::var("I_GOAL_REVIEW").as_deref()==Ok("1") {
                    let snapshot=i_services::goal::tool_call(path,"get_goal",&json!({}))?;
                    api.audit_goal(&snapshot["output"],&args).await?;
                }
                Ok(staged)
            }.await,
            Ok(args) if name == i_protocol::goal_input::PROPOSAL_TOOL => (|| {
                ensure!(goal_proposal_enabled() && !api.turn.private_turn && api.turn.private_context.is_none(), "goal proposals unavailable for this turn");
                ensure!(args.as_object().is_some_and(|obj| obj.len() == 1), "expected only an objective");
                let objective = i_protocol::goal_input::proposal_objective(field(&args, "objective")?)
                    .context("invalid goal objective")?;
                executing()?;
                console_frame(&format!(":goal-draft:{}", json!(objective)));
                Ok(json!({"output":"Goal draft sent to the console. No goal has been created yet. The console will handle starting or previewing it after this turn; do not begin the proposed work now."}))
            })(),
            Ok(args) if name == i_services::terminal::TOOL => {
                services.workspace().call(|workspace, _| {
                    ensure!(i_services::terminal::enabled() && !api.turn.private_turn, "terminal unavailable");
                    let action = i_services::terminal::Action::parse(&args)?;
                    // Start/send use the shell approval below; stop has its own effect.
                    let stop = matches!(action, i_services::terminal::Action::Stop { .. });
                    let permit = workspace.authorize_tool(name, &args, &api.plugins, None, !stop, &waiting)?;
                    if let Some(command) = action.shell_input() {
                        let input = json!({"command": command, "background_terminal": args});
                        workspace.check_tool("shell", &input, &api.plugins, None, false, &waiting)?;
                    }
                    permit.enter(name, &args, executing)?;
                    console_frame(&format!(":terminal:{args}"));
                    let reply: String = serde_json::from_str(&prompt("")?)?;
                    Ok(json!({"output":reply}))
                })?
            }
            Ok(args) if name == i::agent::question::ASYNC_TOOL => {
                services.workspace().call(|workspace, _| {
                    ensure!(api.plugins.async_questions() && !api.turn.private_turn && api.turn.private_context.is_none(), "no asynchronous question channel");
                    ensure!(questions.len() < i_session::dialogue::MAX_PENDING, "await existing questions first");
                    let mut spec = i::agent::question::validate_async(&args)?;
                    workspace.check_tool(i::agent::question::TOOL, &args, &api.plugins, None, true, &waiting)?;
                    workspace.authorize_tool(name, &args, &api.plugins, None, true, &waiting)?.enter(name, &args, executing)?;
                    let key = i_session::dialogue::question_id();
                    spec["id"] = json!(key);
                    i_session::steering::record_async_question(id, &key, &spec)?;
                    console_frame(&format!(":async-question:{spec}"));
                    let ack = json!({"accepted":true,"question_id":key,"status":"pending"});
                    questions.push((key, i_protocol::question::kind(&spec)));
                    Ok(json!({"output":ack.to_string()}))
                })?
            }
            Ok(args) if name == i::agent::question::TOOL => {
                services.workspace().call(|workspace, _| {
                    let spec = i::agent::question::validate(&args)?;
                    ensure!(interactive_question(), "no interactive question channel");
                    workspace.authorize_tool(name, &args, &api.plugins, None, true, &waiting)?.enter(name, &args, executing)?;
                    let question_id = i_session::dialogue::question_id();
                    i_session::steering::record_question(id, &question_id, QuestionKind::Blocking)?;
                    console_phase(i::agent::lifecycle::Phase::QuestionRequested);
                    console_frame(&format!(":question:{spec}"));
                    let response = prompt("");
                    console_frame(":question-done");
                    let response = serde_json::from_str(&response?)?;
                    let answer = i::agent::question::answer(&spec, &response)?;
                    record_current(HarnessEvent::QuestionAnswered, Some(id), Some(&question_id))?;
                    Ok(json!({"output":answer.to_string()}))
                })?
            }
            Ok(args) if api.plugins.harness_tool(name) => {
                services.workspace().call(|workspace, _| {
                    let permit = workspace.authorize_tool(name, &args, &api.plugins, None, true, &waiting)?;
                    if name == "context_history" {
                        if args["action"] == "search_outputs" {
                            let read=json!({"id":field(&args,"id")?,"offset":number(&args,"offset",0)?,"destination":name});
                            workspace.check_tool(lean::OUTPUT_PAGE_TOOL,&read,&api.plugins,None,true,&waiting)?;
                        }
                        for op in lean::changes(&args)? {
                            workspace.check_tool(name, op, &api.plugins, None, true, &waiting)?;
                        }
                    }
                    if name == lean::OUTPUT_PAGE_TOOL && args.get("ranges").is_some(){
                        for row in lean::ranges(&args)?{
                            workspace.check_tool(name,row,&api.plugins,None,true,&waiting)?;
                        }
                    }
                    permit.enter(name, &args, executing)?;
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
                                api:Some(api), parallel_read,
                                load_output: &|key, limit| {
                                    ensure!(!api.turn.private_turn, "output inputs unavailable in private turns");
                                    if let Some(path)=session
                                        && let Some(text)=i_session::output_archive::complete(path,key,limit)? {
                                        return Ok(text);
                                    }
                                    api.turn.lean_run.lock().unwrap().complete_output(key,limit)
                                },
                                waiting: &waiting,
                                executing,
                                cancelled: &|| services.is_cancelled() || cancel_file.is_some_and(console_cancelled),
                                record:if session.is_some()&&!api.turn.private_turn {Some(&record)} else {None},
                            })
                            .await
                    })
                    .await
            }
            Err(error) => Err(error),
        };
        if started.load(std::sync::atomic::Ordering::Relaxed) {
            console_phase(i::agent::lifecycle::Phase::ToolCompleted);
        }
        Ok(Execution {
            invocation,
            result,
            elapsed: tool_start.elapsed().as_millis(),
        })
    }
}

pub(super) enum PendingOutput {
    Archived,
    Saved(Value),
}

fn take_output(
    pending: &mut HashMap<String, PendingOutput>,
    id: &str,
    result: &Value,
) -> Result<Option<PendingOutput>> {
    if let Some(PendingOutput::Saved(saved)) = pending.get(id) {
        ensure!(saved == result, "changed inline tool receipt");
    }
    Ok(pending.remove(id))
}

#[test]
fn fleet_receipts_are_consumed_once_by_id_and_exact_payload() -> Result<()> {
    let ok = json!({"output":"ok","_i_harness_outcome":"tool_finished"});
    let mut pending = HashMap::from([
        ("a".into(), PendingOutput::Saved(ok.clone())),
        ("b".into(), PendingOutput::Archived),
    ]);
    assert!(take_output(&mut pending, "a", &json!({"output":"ok"})).is_err());
    assert!(matches!(
        take_output(&mut pending, "b", &ok)?,
        Some(PendingOutput::Archived)
    ));
    assert!(matches!(
        take_output(&mut pending, "a", &ok)?,
        Some(PendingOutput::Saved(_))
    ));
    assert!(take_output(&mut pending, "a", &ok)?.is_none());
    Ok(())
}

fn inline_output(result: &Value, limit: usize) -> bool {
    result.as_object().is_some_and(|fields| fields.len() == 1)
        && result["output"]
            .as_str()
            .is_some_and(|text| text.len() <= limit && !lean::Run::needs_paging(text))
}

#[test]
fn fleet_inline_receipts_require_only_bounded_text() {
    assert!(inline_output(&json!({"output":"ok"}), 2));
    for result in [
        Value::Null,
        json!({"output":null}),
        json!({"output":"ok","metadata":true}),
        json!({"output":"long"}),
    ] {
        assert!(!inline_output(&result, 2));
    }
    assert!(!inline_output(
        &json!({"output":"a".repeat(65536)}),
        usize::MAX
    ));
}

impl NativeHost<'_> {
    fn finish_tool(&mut self, api: &Api, call: &Value, execution: Execution) -> Result<Value> {
        let id = field(call, "id")?;
        let Execution {
            invocation,
            result,
            elapsed,
        } = execution;
        let name = field(&invocation, "name")?;
        let arguments = field(&invocation, "arguments")?;
        let session = self.session;
        let output_limit = self.output_limit;
        if matches!(&result, Err(error) if error.is::<i::agent::RefreshInput>()) {
            return result;
        }
        use i_protocol::goal_progress::ToolReceipt;
        let blocked = result.as_ref().is_err_and(|e| {
            matches!(
                e.downcast_ref::<blockers::Kind>(),
                Some(
                    blockers::Kind::ApprovalDenied
                        | blockers::Kind::PolicyDenied
                        | blockers::Kind::Cancelled
                )
            )
        });
        let execution_failed = result.is_err();
        let mut invalid_arguments = false;
        let mut result = result.unwrap_or_else(|e| {
            api.turn.lean_run.lock().unwrap().blockers.tool_error(&e);
            let (result, invalid) = i::agent::classified_tool_failure(
                &e,
                name,
                arguments,
                api.plugins
                    .builtins()
                    .as_array()
                    .into_iter()
                    .flatten()
                    .chain(api.plugins.budget_tools.iter()),
            );
            invalid_arguments = invalid;
            result
        });
        let shell = result
            .as_object_mut()
            .and_then(|fields| fields.remove("_i_shell_receipt"))
            .filter(|_| name == "shell" && !api.plugins.tools.iter().any(|p| p["name"] == name))
            .map(serde_json::from_value::<i_protocol::goal_progress::ShellReceipt>)
            .transpose()?;
        if shell.as_ref().is_some_and(|s| s.timed_out) {
            api.turn
                .lean_run
                .lock()
                .unwrap()
                .blockers
                .host(blockers::Kind::ToolTimedOut);
        }
        let diff = result
            .as_object_mut()
            .and_then(|object| object.remove("_i_diff"))
            .filter(|_| matches!(name, "write" | "edit" | "shell"))
            .unwrap_or_default();
        // A renderer or output page must not change the execution receipt.
        let raw = result["output"].as_str().unwrap_or_default();
        let verification = matches!(name, "browser_verify" | "mac_verify");
        let evidence = verification
            .then(|| serde_json::from_str::<Value>(raw).ok())
            .flatten();
        let failed = execution_failed
            || result["failed"] == true
            || evidence.as_ref().is_some_and(|e| e["failed"] == true)
            || (name == "shell" && i_protocol::shell_status(raw).2);
        let outcome = tool_event(name, arguments, raw, failed);
        let native_read = name == "read"
            && outcome == HarnessEvent::ToolFinished
            && api.plugins.delegate.is_some()
            && call["function"]["name"] == name
            && call["function"]["arguments"] == *arguments
            && !api.plugins.tools.iter().any(|tool| tool["name"] == name);
        let exit = shell.as_ref().and_then(|s| s.exit_code);
        let receipt = shell
            .map(ToolReceipt::Shell)
            .unwrap_or_else(|| match outcome {
                _ if blocked => ToolReceipt::Blocked,
                HarnessEvent::ToolCancelled => ToolReceipt::Blocked,
                HarnessEvent::ToolFinished
                    if name == "update_goal" && raw == i_protocol::goal_input::STAGED =>
                {
                    ToolReceipt::Staged
                }
                HarnessEvent::ToolFinished => ToolReceipt::Done,
                _ => ToolReceipt::Failed,
            });
        // The journal accepts a second finished row replacing this receipt with
        // the rendered result. Never checkpoint unfiltered stdout or arguments.
        let custom = api.plugins.handles("after_tool")
            || api.plugins.tools.iter().any(|tool| tool["name"] == name);
        if matches!(name, fleet::delegate::TOOL | "read")
            && outcome == HarnessEvent::ToolFinished
            && !custom
            && inline_output(&result, output_limit)
        {
            // Native, already bounded text needs neither a hook nor an archive.
            // Commit the final receipt at the original durability boundary.
            let saved = json!({"name":name, "output":raw,
                "_i_harness_outcome":outcome, "_i_goal_receipt":receipt});
            api.tool_checkpoint(session, id, "finished", Some(&saved))?;
            self.pending_outputs
                .insert(id.to_owned(), PendingOutput::Saved(saved));
        } else if custom || api.plugins.output_paging || !can_run_while_deciding(name) {
            let status = match outcome {
                HarnessEvent::ToolFinished => "execution succeeded",
                HarnessEvent::ToolCancelled => "execution cancelled",
                _ if blocked => "execution blocked",
                _ => "execution failed",
            };
            api.tool_checkpoint(session, id, "finished", Some(&json!({
                "_i_output_pending":true, "_i_harness_outcome":outcome, "_i_goal_receipt":receipt,
                "output":format!("INTERRUPTED: {status}; output not saved. Inspect effects; do not automatically repeat this operation.")
            })))?;
        }
        result["name"] = json!(name);
        let mut result = api.plugins.emit("after_tool", result)?;
        if let Some(fields) = result.as_object_mut() {
            fields.remove("_i_output_pending");
            fields.remove("_i_archive_pending");
            fields.remove("_i_fleet_collection");
        }
        let captured = result["output"].as_str().unwrap_or_default().len();
        let mut display = (console_tools_enabled() || diff.is_object())
            .then(|| i::agent::tool_display(result["output"].as_str().unwrap_or_default(), diff));

        let output = result["output"].as_str().unwrap_or_default();
        let failed = outcome != HarnessEvent::ToolFinished;
        if let Some(view) = &mut display {
            view["elapsed_ms"] = json!(elapsed);
            view["exit_code"] = json!(exit);
            view["failed"] = json!(failed);
        }
        if env::var_os("I_CONSOLE_NET").is_some() {
            let sample = json!({"name":name,"id":id,"elapsed_ms":elapsed,"exit_code":exit,"failed":failed,"invalid_arguments":invalid_arguments,
                "arguments":serde_json::from_str::<Value>(arguments).ok(),"output_bytes":captured,
                "result":evidence.unwrap_or_else(||json!(i_protocol::clip(output,2048)))});
            let stage = if verification {
                "tool.verification"
            } else {
                "tool.result"
            };
            if crate::debug_enabled()
                && !api.turn.private_turn
                && api.turn.private_context.is_none()
            {
                let raw = json!({"arguments":arguments,"result":output});
                crate::support::emit_sample(stage, &sample, Some(raw.to_string()));
            } else {
                net_sample(stage, &sample);
            }
        }
        if api.plugins.output_paging {
            let mut collection = None;
            if api.turn.lean_run.lock().unwrap().finish_output(
                name,
                arguments,
                &mut result,
                output_limit,
                |_, text| {
                    let stored = self.archive.store(session?, name, text)?;
                    if name == fleet::delegate::COLLECT && !failed && stored.1 == text.len() {
                        collection = Some((stored.0.clone(), text.to_owned()));
                    }
                    Some(stored)
                },
            )? {
                self.pending_outputs
                    .insert(id.to_owned(), PendingOutput::Archived);
            }
            if let Some((archive, body)) = collection
                && let Some(receipt) = self.background.collection_receipt(
                    id,
                    &body,
                    field(&result, "output")?,
                    &archive,
                )
            {
                result["_i_fleet_collection"] = receipt;
            }
        } else {
            api.turn
                .lean_run
                .lock()
                .unwrap()
                .observe_read(name, arguments, &result);
        }
        let rendered = result["output"].as_str().unwrap_or_default();
        if api.plugins.delegate.is_some() {
            api.plugins
                .execution
                .lock()
                .unwrap()
                .progress(name, arguments, rendered, failed)?;
        }
        let rendered = if api.plugins.output_paging {
            rendered.len()
        } else {
            clipped_len(rendered, output_limit)
        };
        api.turn.meter.tool_output(name, captured, rendered);
        if native_read
            && captured == rendered
            && !api.plugins.handles("after_tool")
            && api.plugins.execution.lock().unwrap().track_reads()
        {
            let page = field(&result, "output")?;
            api.plugins.execution.lock().unwrap().read_page(page);
            api.plugins.evidence.observe(&api.plugins.root, page);
        }
        if let Some(display) = display {
            result["_i_tool_display"] = display;
        }
        // Keep the typed outcome in the tool journal across an interrupted event write.
        result["_i_harness_outcome"] = json!(outcome);
        result["_i_goal_receipt"] = json!(receipt);
        Ok(result)
    }
}

impl ApplicationHost<Api, Workspace> for NativeHost<'_> {
    fn reply_turn(&self) -> Option<String> {
        self.session?;
        env::var(i_session::steering::TURN_ENV).ok()
    }
    fn seal_reply(&mut self) -> Result<bool> {
        i_session::steering::seal_current_reply()
    }

    fn schedule(&self, at: Boundary) -> Result<Action> {
        Ok(current_scheduler()?.decide(at))
    }

    async fn before_turn(
        &mut self,
        services: &Services<Api, Workspace>,
        messages: &mut Vec<Value>,
    ) -> Result<()> {
        self.wait_for_disk().await?;
        ensure!(!current_scheduler()?.cancelled, blockers::Kind::Cancelled);
        let first = std::mem::replace(&mut self.first_turn, false);
        let session = self.session;
        let delivery = self.background.before_turn(first, messages).await?;
        let background = &mut self.background;
        for row in &delivery {
            messages.push(row.clone());
        }
        // A promotion is advisory, not steering. Finish the current tool batch;
        // consume it only if this worker actually needs another model request.
        if let Some(notice) = &self.goal_notice
            && notice.try_exists()?
        {
            let prompt: String =
                serde_json::from_slice(&i_session::state::read_bounded(notice, 65536)?)?;
            ensure!(prompt.starts_with("Session goal: "), "invalid goal notice");
            std::fs::remove_file(notice)?;
            messages.push(json!({"role":"user","content":prompt}));
        }
        let transcript = &mut self.transcript;
        let questions = &mut self.pending_questions;
        let pending_response = &mut self.pending_response;
        self.preflight_done = services
            .provider()
            .call_async(|api, _| async move {
                if api.turn.private_turn {
                    return Ok(false);
                }
                let previous_len = messages.len();
                api.plugins.before_turn(messages)?;
                api.plugins
                    .execution
                    .lock()
                    .unwrap()
                    .before_request(background.pending());
                if api.plugins.delegate.is_some() {
                    api.plugins.evidence.before_request();
                }
                let uses_compactor = api.plugins.handles("compact_plan");
                let preflight = first && !uses_compactor;
                let next = api.prepare_save(session, messages)?;
                for row in &delivery {
                    ensure!(
                        next.iter().filter(|m| *m == row).count() == 1,
                        "fleet result changed before save"
                    );
                }
                if let Some(work) = transcript.as_mut() {
                    if first {
                        let _ = api.plugins.warm_provider();
                    }
                    api.sync_working(work, &next, !first)?;
                }
                let working = transcript
                    .as_ref()
                    .filter(|w| w.detached())
                    .map_or(next.as_slice(), |w| w.rows());
                api.plugins.update_catalog(working);
                let revised = Self::revision_pending()?;
                if !revised && preflight && !api.fit_context(working)?.1 {
                    let summary = api.try_summary(working, transcript.as_ref(), true).await;
                    if !matches!(summary, Ok(true)) {
                        console_frame(":draft-context-limit");
                        return Err(summary
                            .err()
                            .unwrap_or_else(|| api.describe_local_context_limit()));
                    }
                }
                // Preflight may await a summary while the supervisor retires this worker.
                ensure!(!current_scheduler()?.cancelled, blockers::Kind::Cancelled);
                api.commit_save(session, &next)?;
                background.confirm(&next)?;
                if first && session.is_some() {
                    i_session::steering::confirm_current(&next)?;
                }
                for row in next.iter().skip(previous_len) {
                    if row["_i_local_input"] == true
                        && let Some(id) = row["_steering_id"].as_str()
                        && id.len() == 32
                        && id.bytes().all(|b| b.is_ascii_hexdigit())
                    {
                        console_frame(&format!(":included:{id}"));
                        if questions.iter().any(|(key, _)| key == id)
                            && let Some(raw) = row["content"].as_str()
                            && let Ok(answer) = serde_json::from_str::<Value>(raw)
                            && answer["question_id"] == id
                            && answer["type"] == "question_answered"
                            && let Some(choice) = answer["choice"].as_u64()
                        {
                            console_frame(&format!(":async-choice:{id}:{choice}"));
                        }
                        pending_response.push(id.to_owned());
                        questions.retain(|(pending, _)| pending != id);
                    }
                }
                *messages = next;
                if first && api.turn.private_context.is_some() {
                    api.with_session_writer(session, |writer| writer.mark_private_context())?;
                }
                if !revised
                    && uses_compactor
                    && !questions
                        .iter()
                        .any(|(_, kind)| *kind == QuestionKind::Blocking)
                {
                    api.compact(messages, session).await?;
                }
                Ok(preflight)
            })
            .await?;
        Ok(())
    }
    async fn handoff_revised_goal(
        &mut self,
        services: &Services<Api, Workspace>,
        history: &[Value],
    ) -> Result<bool> {
        if !Self::revision_pending()? {
            return Ok(false);
        }
        ensure!(
            storage_wait::local()
                && !share_sandbox::shared()
                && self.session.is_some()
                && self.verifier.is_none()
                && !self.decision_pending(),
            "goal changed; review unresolved decisions and /recover before resuming"
        );
        services.provider().call(|api, _| {
            ensure!(
                !api.turn.private_turn && api.turn.private_context.is_none(),
                "private input cannot transfer to a revised goal"
            );
            if let Some(work) = self.transcript.as_mut() {
                work.finish(history, api)?;
            }
            Ok::<_, anyhow::Error>(())
        })??;
        // The parent also requires a clean child exit and a newer verified document.
        // No finish hook: this is not a successful completion of the old objective.
        console_frame(":goal-revised");
        Ok(true)
    }
    async fn complete(
        &mut self,
        services: &Services<Api, Workspace>,
        history: &[Value],
    ) -> Result<Value> {
        self.wait_for_disk().await?;
        let preflight_done = std::mem::take(&mut self.preflight_done);
        let snapshot_failed = self
            .transcript
            .as_mut()
            .is_some_and(|w| w.take_disk_failure());
        let disk_workspace = &self.disk_workspace;
        let disk_warned = &mut self.disk_warned;
        let original = history;
        let session = self.session;
        let transcript = &mut self.transcript;
        services
            .provider()
            .call_async(|api, _| async move {
                let history = transcript.as_ref().filter(|w|w.detached()).map_or(original,|w|w.rows());
                if !preflight_done {
                    let (mut changed, mut fits) = api.fit_context(history)?;
                    if !fits && api.try_summary(history, transcript.as_ref(),true).await? {
                        fits = true;
                        changed = true;
                    }
                    if changed && !api.turn.private_turn {
                        api.write_checkpoint(session, original)?;
                    }
                    if !fits {
                        if api.turn.private_turn && api.turn.task_usage.lock().unwrap().resources()["requests"] == 0 {
                            console_frame(":draft-context-limit");
                        }
                        return Err(api.describe_local_context_limit());
                    }
                }
                let settings = api.compaction_settings()?;
                if !api.config.budget.is_null() && api.config.budget["auto_summary"] != false {
                    let due = api.turn.lean_run.lock().unwrap().summary_due(settings);
                    if due && api.try_summary(history,transcript.as_ref(),false).await? {
                        if !api.turn.private_turn { api.write_checkpoint(session, original)?; }
                    } else if due && !api.turn.private_turn && let Some(work)=transcript.as_mut()
                        && !work.deferred() && !work.unchanged() {
                        // Re-read through the same validator as a normal checkpoint.
                        // Never send the stale pre-summary view over a concurrent edit.
                        api.sync_working(work,original,true)?;
                    }
                }
                let history=transcript.as_ref().filter(|w|w.detached()).map_or(original,|w|w.rows());
                api.turn.lean_run.lock().unwrap().measure_folds(history,&mut api.turn.task_usage.lock().unwrap());
                let mut context=api.lean_context(history);
                let failed = api.turn.disk_failure.swap(false, std::sync::atomic::Ordering::Relaxed) || snapshot_failed;
                let warning = storage_wait::warning(disk_workspace, session, failed);
                let notify = warning.filter(|_| failed || !*disk_warned);
                *disk_warned = warning.is_some();
                if let Some(reason) = notify {
                    context.to_mut().push(storage_wait::notice(reason));
                    if api.config.budget.is_null() || api.budget(&context, 0, false)?["fits"] == true {
                        eprintln!("{}", storage_wait::diagnostic(failed, true));
                    } else {
                        context.to_mut().pop();
                        eprintln!("{}", storage_wait::diagnostic(failed, false));
                    }
                }
                let _waiting_model = ConsoleModelWait::new();
                let uncertain=api.turn.network.lock().unwrap().uncertain_retries;
                let result = api.complete_fitted(&context, false, None, false).await;
                if result.is_err() && api.turn.network.lock().unwrap().uncertain_retries!=uncertain {
                    return result;
                }
                use i_context_budget::rejection::{Detail, Recovery};
                let recovery = result.as_ref().err().map_or(Recovery::Stop, |error| Recovery::plan(
                    error.downcast_ref::<Detail>().copied(),
                    error.is::<worker::ContextRejection>(),
                    transcript.as_ref().map_or_else(
                        || api.turn.lean_run.lock().unwrap().edit_pending(),
                        |work| work.pending(),
                    ),
                    (api.plugins.provider["completion"] != "plugin" || api.plugins.managed_context())
                        && !api.config.provider_operations,
                ));
                if recovery == Recovery::CompactPending && api.config.network_retries != Some(0)
                    && api.turn.network.lock().unwrap().can_start()
                    && api.try_summary(history, transcript.as_ref(),true).await?
                {
                    if !api.turn.private_turn {
                        api.write_checkpoint(session, original)?;
                    }
                    let retry = api.lean_context(history);
                    let rejected_bytes = result.as_ref().err()
                        .and_then(|e| e.downcast_ref::<RejectedPayloadBytes>()).map(|size| size.0);
                    return api.retry_fitted(&retry, rejected_bytes).await;
                }
                if let Some(reason)=recovery.repair()
                {
                    let transient=transcript.is_none() && (api.turn.lean_run.lock().unwrap().reject_with_detail(reason)
                        || api.turn.repairs.lock().unwrap().record(reason,&context));
                    let repaired=if let Some(work)=transcript.as_mut(){
                        if !work.repair(reason)? {return result;}
                        let mut run=api.turn.lean_run.lock().unwrap();
                        api.turn.archive_folds.get_or_init(||run.fold_snapshot());
                        run.restore_folds(work.rows(),Value::Null);
                        true
                    }else{transient};
                    if repaired && api.config.network_retries != Some(0) && api.turn.network.lock().unwrap().can_start(){
                        let retry=api.lean_context(transcript.as_ref().map_or(original,|w|w.rows()));
                        if api.budget(&retry,0,false)?["fits"]!=false{
                            eprintln!("[Context: {reason}; retrying once with repaired history]");
                            return api.retry_fitted(&retry,None).await;
                        }
                    }
                    return result;
                }
                if recovery == Recovery::Compact
                    && api.config.network_retries != Some(0)
                    && !api.plugins.handles("compact_plan")
                    && api.turn.network.lock().unwrap().can_start()
                {
                    let before = api.budget(&context, 0, false)?;
                    let relieved = api.relieve_rejected_context(history, &before);
                    let projected = api.lean_context(history);
                    let lossless_fits = relieved && api.budget(&projected, 0, false)?["fits"] == true;
                    if lossless_fits || api.try_summary(history, transcript.as_ref(),true).await? {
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
                                api.write_checkpoint(session, original)?;
                            }
                            let rejected_bytes = result.as_ref().err()
                                .and_then(|error| error.downcast_ref::<RejectedPayloadBytes>())
                                .map(|size| size.0);
                            if rejected_bytes.is_none() {
                                eprintln!("[Context: provider rejected the request; retrying once with less history]");
                            }
                            api.turn.lean_run.lock().unwrap().measure_folds(history, &mut api.turn.task_usage.lock().unwrap());
                            return api.retry_fitted(&context, rejected_bytes).await;
                        }
                    }
                }
                result
            })
            .await.and_then(|response|{
                if let Some(work)=self.transcript.as_mut(){
                    let choice=&response["choices"][0];
                    let message=&choice["message"];
                    ensure!(message.is_object(),"API response has no assistant message");
                    ensure!(tool_calls(message)?.is_empty() || choice["finish_reason"]=="tool_calls","incomplete tool response");
                    services.provider().call(|api,_|work.refresh(original,&api.turn.lean_run.lock().unwrap()))??;
                    work.accept(original)?;
                } else {
                    services.provider().call(|api,_|api.turn.lean_run.lock().unwrap().accept_edit())?;
                }
                for id in self.pending_response.drain(..) {
                    console_frame(&format!(":responded:{id}"));
                }
                Ok(response)
            })
    }
    fn question_gate(&self, next_tool: Option<&str>) -> bool {
        self.pending_questions.iter().any(|(_, kind)| match kind {
            QuestionKind::Optional => false,
            QuestionKind::Blocking => true,
            QuestionKind::Decision => next_tool.is_some_and(|name| {
                !can_run_while_deciding(name) || self.overrides.iter().any(|alias| alias == name)
            }),
        })
    }
    async fn settle_input(&mut self, services: &Services<Api, Workspace>) -> Result<bool> {
        if self.background.require_collection() {
            return Ok(true);
        }
        let Some(inbox) = env::var_os(i_session::steering::INBOX_ENV) else {
            return Ok(false);
        };
        if services.provider().call(|api, _| api.turn.private_turn)? {
            return Ok(false);
        }
        let pending = || i_session::steering::has_pending(Path::new(&inbox));
        if !self.decision_pending() {
            return pending();
        }
        let wake = crate::input_wake::InputWake::listen();
        if pending()? {
            return Ok(true);
        }
        // No independent work remains. Sleep locally, not in a billable model loop.
        console_frame(":await-answers");
        let result = loop {
            if self.cancel_file.as_deref().is_some_and(console_cancelled) {
                break Err(anyhow::anyhow!(blockers::Kind::Cancelled));
            }
            wake.changed().await;
            match pending() {
                Ok(false) => continue,
                other => break other,
            }
        };
        console_frame(":answers-ready");
        result
    }
    async fn before_tools(
        &mut self,
        services: &Services<Api, Workspace>,
        history: &[Value],
        pending: usize,
    ) -> Result<usize> {
        self.wait_for_disk().await?;
        let budget = services.provider().call(|api, _| {
            if let Some(work) = self.transcript.as_ref().filter(|w| w.detached()) {
                let mut view = work.rows().to_vec();
                view.extend_from_slice(&history[history.len().saturating_sub(1)..]);
                api.budget(&api.lean_context(&view), pending, false)
            } else {
                api.budget(&api.lean_context(history), pending, false)
            }
        })??;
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
        let prior = &history[..history.len() - 1];
        self.saved_len = prior.len();
        let detached = self.transcript.as_ref().is_some_and(|w| w.detached());
        let needs_history = !detached
            && services.provider().call(|api, _| {
                api.plugins.handles("before_tool")
                    || assistant["tool_calls"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .any(|call| {
                            call["function"]["name"]
                                .as_str()
                                .is_some_and(|name| api.plugins.harness_tool(name))
                        })
            })?;
        if needs_history {
            self.query_history.extend_from_slice(prior);
        }
        self.archive = i_session::output_archive::Batch::for_calls(calls.len());
        let journal = json!({"assistant":assistant,"calls":calls});
        services.provider().call(|api, _| {
            api.write_checkpoint(self.session, prior)?;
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
        superseded: bool,
    ) -> Result<()> {
        let id = field(call, "id")?;
        match take_output(&mut self.pending_outputs, id, result)? {
            Some(PendingOutput::Saved(_)) => {}
            Some(PendingOutput::Archived) => {
                let preview = archive_pending_preview(result);
                services.provider().call(|api, _| {
                    api.tool_checkpoint(self.session, id, "finished", Some(&preview))
                })??;
                self.pending_archive.push((id.to_owned(), result.clone()));
            }
            None => services
                .provider()
                .call(|api, _| api.tool_checkpoint(self.session, id, "finished", Some(result)))??,
        }
        let event = if superseded {
            HarnessEvent::ToolSkipped
        } else if result["_i_harness_outcome"].is_null() && result["output"] == "ERROR: cancelled" {
            HarnessEvent::ToolCancelled
        } else {
            i_session::steering::saved_tool_event(result)
        };
        record_current(event, Some(id), None)
    }
    async fn dispatch(
        &mut self,
        services: &Services<Api, Workspace>,
        call: &Value,
        slots: usize,
    ) -> Result<Value> {
        let _tool = self.meter.span("tool");
        services
            .provider()
            .call_async(|provider, _| async move {
                let scope = ToolScope {
                    services,
                    api: &provider,
                    session: self.session,
                    cancel_file: self.cancel_file.as_deref(),
                    prior_history: self
                        .transcript
                        .as_ref()
                        .filter(|w| w.detached())
                        .map_or(self.query_history.as_slice(), |w| w.rows()),
                    output_limit: self.output_limit,
                    deciding: self.decision_pending(),
                    parallel_read: false,
                };
                let execution = scope
                    .invoke(
                        call,
                        slots,
                        &mut self.pending_questions,
                        Some(&mut self.background),
                    )
                    .await?;
                self.finish_tool(&provider, call, execution)
            })
            .await
    }

    async fn dispatch_reads(
        &mut self,
        services: &Services<Api, Workspace>,
        calls: &[Value],
    ) -> Result<Vec<Result<Value>>> {
        services
            .provider()
            .call_async(|provider, _| async move {
                let api = &*provider;
                if api.turn.private_turn
                    || api.turn.private_context.is_some()
                    || share_sandbox::shared()
                    || !independent_reads(&api.plugins, calls)
                {
                    return Ok(Vec::new());
                }
                let _tool = self.meter.span("tool");
                let scope = ToolScope {
                    services,
                    api,
                    session: self.session,
                    cancel_file: self.cancel_file.as_deref(),
                    prior_history: &[],
                    output_limit: self.output_limit,
                    deciding: self.decision_pending(),
                    parallel_read: true,
                };
                let scope = &scope;
                let total = calls.len();
                let done = std::sync::atomic::AtomicUsize::new(0);
                let done = &done;
                console_frame(&format!(":reads:[0,{total}]"));
                let read = |i: usize| async move {
                    let call = calls.get(i)?;
                    // Keep four invoke futures off the CLI's small Windows stack.
                    let execution = Box::pin(scope.invoke(call, 0, &mut Vec::new(), None)).await;
                    // This is transient progress only. Receipts stay in model order.
                    if execution.as_ref().is_ok_and(|run| run.result.is_ok()) {
                        let n = done.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
                        console_frame(&format!(":reads:[{n},{total}]"));
                    }
                    Some(execution)
                };
                // Poll admissions in model order. Each invocation yields only after
                // authorization and its own journal/start fence, at blocking file I/O.
                let (a, b, c, d) = tokio::join!(biased; read(0),read(1),read(2),read(3));
                console_frame(":reads-done");
                Ok(calls
                    .iter()
                    .zip([a, b, c, d].into_iter().flatten())
                    .map(|(call, execution)| self.finish_tool(api, call, execution?))
                    .collect())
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
                    if storage_wait::full(&error) {
                        storage_wait::release();
                        services.provider().call(|api, _| {
                            api.turn
                                .disk_failure
                                .store(true, std::sync::atomic::Ordering::Relaxed)
                        })?;
                        self.wait_for_disk().await?;
                    }
                    for (id, result) in self.pending_archive.drain(..) {
                        if let Some(message) = history
                            .iter_mut()
                            .rev()
                            .find(|msg| msg["tool_call_id"] == id)
                        {
                            message["content"] = archive_pending_preview(&result)["output"].clone();
                            if let Some(fields) = message.as_object_mut() {
                                fields.remove("_i_fleet_collection");
                            }
                        }
                    }
                }
            }
        }
        services.provider().call(|api, _| {
            if history
                .last()
                .is_some_and(|row| row["_i_verification_status"] == "superseded")
            {
                *api.turn.verification.lock().unwrap() = None;
                api.plugins
                    .execution
                    .lock()
                    .unwrap()
                    .supersede_review_findings();
            }
            if self.transcript.is_some() {
                api.with_session_writer(self.session, |writer| {
                    for row in history.iter_mut().skip(self.saved_len) {
                        writer.capture_images(row)?;
                    }
                    Ok(())
                })?;
            }
            api.save(self.session, history)
        })??;
        self.background.confirm(history)?;
        self.saved_len = history.len();
        self.query_history.clear();
        Ok(())
    }
    async fn finish(
        &mut self,
        services: &Services<Api, Workspace>,
        history: &[Value],
    ) -> Result<()> {
        if history
            .last()
            .is_some_and(|row| row["_i_reply_state"] == "committed")
            && let Err(error) = record_current(HarnessEvent::ReplyPublished, None, None)
        {
            eprintln!("[reply delivered; publication receipt unavailable: {error}]");
        }
        services.provider().call(|api, _| {
            if !api.turn.private_turn {
                api.plugins.finish(history)?;
                if let Some(work) = self.transcript.as_mut() {
                    work.finish(history, api)?;
                }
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
        let _verification = ConsoleVerification::start();
        let _span = self.meter.span("verification");
        let cancel = self.cancel_file.as_deref();
        services.provider().call(|api, _| {
            let result = services.workspace().call(|ws, _| {
                plan.run(ws, &api.plugins, &|| {
                    services.is_cancelled() || cancel.is_some_and(console_cancelled)
                })
            })??;
            // Only a completed host check counts; a repaired proposal replaces the earlier failure.
            *api.turn.verification.lock().unwrap() =
                Some(matches!(result, i::agent::CompletionCheck::Pass));
            if matches!(
                result,
                i::agent::CompletionCheck::Failed { retry: true, .. }
            ) {
                api.plugins.execution.lock().unwrap().repair();
            }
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
    fn goal_mode(&self) -> bool {
        goal_tools_enabled()
    }
    fn verifies_completion(&self) -> bool {
        self.verifier.is_some()
    }
    fn emit(&mut self, event: Value) -> Result<()> {
        match event["type"].as_str() {
            Some("step" | "lifecycle" | "reasoning_summary") if console_tools_enabled() => {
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
            Some("assistant") => {
                let text = field(&event, "text")?;
                if !text.is_empty() {
                    console_frame(":writing");
                }
                println!("{text}");
            }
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
        self.cancel_file.as_deref().is_some_and(console_cancelled)
    }
}

#[cfg(all(test, unix))]
mod offline {
    use super::*;
    use i_session::session_log::inspect;

    // Run the real CLI orchestration in an isolated libtest child so stdin and
    // the desktop paths never come from the developer's shell.
    fn launch(input: &str) -> Result<bool> {
        if let Some(root) = env::var_os("I_TEST_NATIVE_ROOT") {
            assert_eq!(env::current_dir()?, Path::new(&root));
            assert_eq!(env::var_os("HOME"), Some(root));
            return Ok(false);
        }
        let temp = tempfile::tempdir()?;
        let root = temp.path().canonicalize()?;
        fs::write(root.join("answers"), input)?;
        let mut cmd = Command::new(env::current_exe()?);
        cmd.env_clear()
            .current_dir(&root)
            .env("I_TEST_NATIVE_ROOT", &root)
            .env("HOME", &root)
            .env("TMPDIR", &root)
            .env("PATH", "/bin")
            .env("I_OFFLINE_RATES", "1")
            .env("I_TOOL_PROFILE", "full")
            .stdin(fs::File::open(root.join("answers"))?)
            .args(["--exact", "--nocapture", thread::current().name().unwrap()]);
        if let Some(profile) = env::var_os("LLVM_PROFILE_FILE") {
            cmd.env("LLVM_PROFILE_FILE", profile);
        }
        let output = cmd.output()?;
        assert!(output.status.success(), "{output:?}");
        assert!(root.join("request1").is_file());
        Ok(true)
    }

    // A fresh unmanaged completion worker handles each request, starting at ID 1.
    const WORKER: &str = r#"set -e
IFS= read -r request
for n in 1 2 3 4; do
    if [ ! -f "request$n" ]; then
        printf '%s\n' "$request" > "request$n"
        exec /bin/cat "reply$n"
    fi
done
exit 1"#;

    async fn turn(mut config: Value, flags: &[&str]) -> Result<()> {
        let root = env::current_dir()?;
        config["provider"] = json!({"completion":"plugin","exec":["/bin/sh","-c",WORKER]});
        config["model"] = json!("fixture");
        config["base_url"] = json!("https://unused.invalid/v1");
        config["network_retries"] = json!(0);
        fs::write("config.json", config.to_string())?;
        let args = Args::try_parse_from(
            [
                "i",
                "--config",
                "./config.json",
                "--session",
                "./session.json",
            ]
            .into_iter()
            .chain(flags.iter().copied()),
        )?;
        commands::execute(args, i18n::I18n::load("en", &root)).await
    }

    fn call(id: &str, name: &str, args: Value) -> Value {
        json!({"type":"function","id":id,"function":{"name":name,"arguments":args.to_string()}})
    }

    fn reply(n: usize, calls: &[Value]) -> Result<()> {
        let choice = if calls.is_empty() {
            json!({"finish_reason":"stop","message":{"role":"assistant","content":"reviewed"}})
        } else {
            json!({"finish_reason":"tool_calls","message":{"role":"assistant","content":"","tool_calls":calls}})
        };
        let frame = json!({"id":1,"data":{"version":1,"response":{"choices":[choice]}}});
        Ok(fs::write(format!("reply{n}"), format!("{frame}\n"))?)
    }

    fn observed(n: usize) -> Result<Vec<Value>> {
        let frame: Value = serde_json::from_slice(&fs::read(format!("request{n}"))?)?;
        assert_eq!(frame["event"], "provider_complete");
        Ok(frame["data"]["history"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|row| row["role"] == "tool")
            .cloned()
            .collect())
    }

    #[tokio::test]
    async fn write_policy_does_not_consume_prompt_answers_or_reorder_parallel_reads() -> Result<()>
    {
        if launch("n\ny\n")? {
            return Ok(());
        }
        fs::write("source", "existing data")?;
        reply(
            1,
            &[
                call(
                    "policy",
                    "write",
                    json!({"path":"locked","content":"blocked"}),
                ),
                call(
                    "deny",
                    "write",
                    json!({"path":"refused","content":"blocked"}),
                ),
                call(
                    "grant",
                    "write",
                    json!({"path":"allowed","content":"committed data"}),
                ),
                call("new", "read", json!({"files":[{"path":"allowed"}]})),
                call("old", "read", json!({"files":[{"path":"source"}]})),
            ],
        )?;
        reply(2, &[])?;
        let policy = json!({"tool_policy":{"deny":[{"tool":"write","when":{"path":"locked"}}]}});
        turn(policy, &["inspect files"]).await?;
        assert!(!Path::new("locked").try_exists()? && !Path::new("refused").try_exists()?);
        assert_eq!(fs::read_to_string("allowed")?, "committed data");
        let results = observed(2)?;
        let ids: Vec<_> = results
            .iter()
            .map(|r| r["tool_call_id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, ["policy", "deny", "grant", "new", "old"]);
        assert!(field(&results[0], "content")?.contains("denied by host policy"));
        assert!(field(&results[1], "content")?.contains("user denied"));
        assert!(field(&results[3], "content")?.contains("committed data"));
        assert!(field(&results[4], "content")?.contains("existing data"));
        assert!(inspect(Path::new("session.json"))?["journal"].is_null());
        assert!(!Path::new("request3").try_exists()?);
        Ok(())
    }

    #[tokio::test]
    async fn failed_output_hook_preserves_receipt_and_requires_fresh_approval_on_resume()
    -> Result<()> {
        if launch("n\n")? {
            return Ok(());
        }
        let fail = r#"IFS= read -r request
printf '%s\n' '{"id":1,"error":"fixture stopped after write"}'"#;
        let manifest =
            json!({"tools":[],"hooks":[{"events":["after_tool"],"exec":["/bin/sh","-c",fail]}]});
        fs::write("manifest.json", manifest.to_string())?;
        reply(
            1,
            &[call(
                "original",
                "write",
                json!({"path":"note","content":"saved"}),
            )],
        )?;
        let error = turn(
            json!({"plugins":"manifest.json"}),
            &["--yolo", "write once"],
        )
        .await
        .unwrap_err();
        assert!(format!("{error:#}").contains("after_tool"));
        assert_eq!(fs::read_to_string("note")?, "saved");
        let session = Path::new("session.json");
        let before = inspect(session)?;
        let receipt = &before["journal"]["calls"][0];
        assert_eq!(receipt["status"], "finished");
        assert_eq!(receipt["result"]["_i_harness_outcome"], "tool_finished");
        assert_eq!(receipt["result"]["_i_output_pending"], true);
        fs::write("note", "later user change")?;
        reply(
            2,
            &[call(
                "retry",
                "write",
                json!({"path":"other","content":"unexpected"}),
            )],
        )?;
        reply(3, &[])?;
        turn(json!({}), &["--yolo", "--allow-all", "review only"]).await?;
        let first = observed(2)?;
        assert_eq!(first.len(), 1);
        assert_eq!(first[0]["tool_call_id"], "original");
        assert!(field(&first[0], "content")?.contains("execution succeeded; output not saved"));
        let next = observed(3)?;
        assert_eq!(next.len(), 2);
        assert_eq!(next[1]["tool_call_id"], "retry");
        assert!(field(&next[1], "content")?.contains("user denied"));
        assert_eq!(fs::read_to_string("note")?, "later user change");
        assert!(!Path::new("other").try_exists()?);
        assert!(inspect(session)?["journal"].is_null());
        Ok(())
    }

    #[tokio::test]
    async fn request_cap_keeps_the_last_read_checkpoint_and_private_work_does_not_mutate_it()
    -> Result<()> {
        if launch("")? {
            return Ok(());
        }
        fs::write("source", "local evidence")?;
        reply(
            1,
            &[call(
                "evidence",
                "read",
                json!({"files":[{"path":"source"}]}),
            )],
        )?;
        let err = turn(json!({"resources":{"max_requests":1}}), &["inspect"])
            .await
            .unwrap_err();
        assert!(format!("{err:#}").contains("task request budget exhausted"));
        assert!(!Path::new("request2").try_exists()?);
        let session = Path::new("session.json");
        let before = inspect(session)?;
        let last = before["messages"].as_array().unwrap().last().unwrap();
        assert_eq!(last["tool_call_id"], "evidence");
        assert!(field(last, "content")?.contains("local evidence"));
        assert!(before["journal"].is_null());
        reply(2, &[])?;
        turn(json!({}), &["--private-turn", "review in private"]).await?;
        assert_eq!(observed(2)?[0]["tool_call_id"], "evidence");
        assert_eq!(inspect(session)?, before);
        Ok(())
    }
}
