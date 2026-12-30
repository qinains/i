use super::*;
mod discovery;
mod modules;
type WorkerSlot = Arc<Mutex<Option<Worker>>>;

// History hooks may redact output, but cannot insert, drop or rebind host evidence.
fn tool_receipts(data: &Value) -> Result<[u8; 32]> {
    let mut hash = sha2::Sha256::new();
    for row in data["messages"].as_array().into_iter().flatten() {
        if row["role"] == "tool" {
            serde_json::to_writer(
                &mut hash,
                &(
                    &row["tool_call_id"],
                    &row["_i_goal_receipt"],
                    &row["_i_tool_outcome"],
                ),
            )?;
        } else if let Some(calls) = row["tool_calls"].as_array() {
            for call in calls {
                serde_json::to_writer(&mut hash, &(&call["id"], &call["function"]))?;
            }
        }
    }
    Ok(hash.finalize().into())
}

// Notification-only hooks do not consume or transform the transcript. Build
// the full payload lazily, only for hooks that participate in the data chain.
fn finish_hooks<'a>(
    hooks: impl Iterator<Item = &'a Value>,
    history: &[Value],
    mut call: impl FnMut(&Value, Value) -> Result<Value>,
) -> Result<()> {
    let mut payload = None;
    for hook in hooks {
        if hook["finish_notification"] == true {
            call(hook, json!({}))?;
        } else {
            let input = payload
                .take()
                .unwrap_or_else(|| json!({"messages":history}));
            payload = Some(call(hook, input)?);
        }
    }
    Ok(())
}

// Steering only acknowledges IDs and appends pending inputs. Never send the
// transcript (including base64 attachments) through its bounded worker pipe.
fn steering_event(mut data: Value, call: impl FnOnce(Value) -> Result<Value>) -> Result<Value> {
    let rows = data["messages"]
        .as_array_mut()
        .context("missing messages")?;
    append_steering(rows, call)?;
    Ok(data)
}

fn steering_frame(ids: &[Value]) -> Result<Value> {
    let mut frame = json!({"messages":ids});
    // The plugin's environment is cleared. Bind both hooks from the host,
    // never from a previous hook's output or the current contents of the inbox.
    if let Some(turn) = env::var_os(i_session::steering::TURN_ENV) {
        if let Some(epoch) = i_session::steering::current_epoch()? {
            frame[i_session::steering::EXPECTED_EPOCH] = json!(epoch);
        }
        frame[i_session::steering::EXPECTED_TURN] = Value::String(
            turn.into_string()
                .map_err(|_| anyhow::anyhow!("invalid worker turn"))?,
        );
    }
    Ok(frame)
}

fn append_steering(rows: &mut Vec<Value>, call: impl FnOnce(Value) -> Result<Value>) -> Result<()> {
    let ids = steering_ids(rows);
    let mut reply = call(steering_frame(&ids)?)?;
    let messages = reply["messages"]
        .as_array_mut()
        .context("missing steering response")?;
    ensure!(
        messages.starts_with(&ids)
            && messages[ids.len()..].iter().all(|row| row["role"] == "user"
                && row["tool_calls"].is_null()
                && row["content"].is_string()),
        "invalid steering response"
    );
    rows.extend(messages.drain(ids.len()..));
    Ok(())
}

fn steering_ids(rows: &[Value]) -> Vec<Value> {
    rows.iter()
        .filter_map(|row| row["_steering_id"].as_str())
        .map(|id| json!({"_steering_id":id}))
        .collect()
}

// Hooks can split, reorder or rewrite rows. Validate the entire checkpoint
// before applying any controls, using the durable inbox as the ordering source.
// Remote input invalidates predictions but cannot become a local control.
fn steering_inputs<'a>(items: &'a [Value], history: &[Value]) -> Result<Vec<Option<&'a str>>> {
    let mut saved = HashMap::new();
    for row in history {
        if let Some(id) = row["_steering_id"].as_str() {
            saved
                .entry(id)
                .and_modify(|r| *r = None)
                .or_insert(Some(row));
        }
    }
    let mut inputs = Vec::new();
    for item in items {
        let Some(&row) = saved.get(field(item, "id")?) else {
            continue;
        };
        let row = row.context("invalid steering acknowledgment")?;
        let text = field(item, "text")?;
        let local = item["local"] == true;
        ensure!(
            row["role"] == "user"
                && row["tool_calls"].is_null()
                && (row["_i_local_input"] == true) == local
                && row["content"] == text,
            "invalid steering acknowledgment"
        );
        inputs.push(local.then_some(text));
    }
    Ok(inputs)
}

pub(super) const FILE_TOOLS_ENABLED: &str =
    "File tools enabled for this task; normal approval rules apply.";

// Disclosure changes the schema, not the policy. Keep it across turns even
// if the previous turn stopped after discovery without invoking a file tool.
pub(super) fn disclosed_file_tools(history: &[Value]) -> bool {
    history.iter().enumerate().any(|(index, message)| {
        message["role"] == "assistant"
            && message["tool_calls"].as_array().is_some_and(|calls| {
                calls.iter().any(|call| {
                    let f = &call["function"];
                    extended_file_tool(f)
                        || (f["name"] == "runtime_status"
                            && call["id"].is_string()
                            && f["arguments"]
                                .as_str()
                                .and_then(|s| serde_json::from_str::<Value>(s).ok())
                                .is_some_and(|args| {
                                    lean::valid_status_flags(&args, true)
                                        && args["file_tools"] == true
                                })
                            && history[index + 1..]
                                .iter()
                                .take_while(|row| row["role"] == "tool")
                                .any(|row| {
                                    row["tool_call_id"] == call["id"]
                                        && row["content"] == FILE_TOOLS_ENABLED
                                }))
                })
            })
    })
}

pub(super) fn extended_file_tool(function: &Value) -> bool {
    matches!(
        function["name"].as_str(),
        Some("write" | "search" | "download")
    )
}

pub(super) struct Plugins {
    pub(super) delegate: Option<fleet::delegate::Grant>,
    pub(super) execution: Mutex<fleet::execution::Plan>,
    pub(super) evidence: fleet::evidence::Cache,
    pub(super) virtual_context: bool,
    pub(super) minimal: bool,
    loaded: Mutex<discovery::WorkingSet>,
    initial: std::sync::OnceLock<Value>,
    expanded: std::sync::OnceLock<Value>,
    pub(super) read_hints: bool,
    pub(super) defer_file_tools: bool,
    pub(super) vision: bool,
    file_tools_loaded: std::sync::atomic::AtomicBool,
    pub(super) output_paging: bool,
    pub(super) output_preview_bytes: usize,
    pub(super) report_blockers: bool,
    pub(super) allow_unsandboxed_shell: bool,
    pub(super) shell_output_inputs: bool,
    pub(super) allow_all: bool,
    pub(super) tool_policy: i::agent::policy::ToolPolicy,
    pub(super) provider: Value,
    workers: Mutex<HashMap<String, WorkerSlot>>,
    pub(super) io_limit: usize,
    pub(super) tools: Vec<Value>,
    pub(super) definitions: Vec<Value>,
    eager: usize,
    optional_loaded: std::sync::atomic::AtomicBool,
    pub(super) budget_tools: Vec<Value>,
    hooks: Vec<Value>,
    pub(super) analyses: Vec<Value>,
    pub(super) dir: PathBuf,
    pub(super) root: PathBuf,
}

impl Plugins {
    pub(super) fn uses_responses_hook(&self) -> bool {
        self.hooks.iter().any(|hook| {
            hook["events"].as_array().is_some_and(|events| events.iter().any(|e| e == "before_request"))
                && hook["exec"].as_array().is_some_and(|args| {
                    matches!(args.as_slice(), [_, flag, name] if flag == "--runtime" && name == "responses")
                })
        })
    }

    pub(super) fn bind_default_budget(&mut self) -> Result<()> {
        self.hooks.push(json!({
            "events":["context_budget","before_request"],
            "exec":[env::current_exe()?,"--runtime","budget"]
        }));
        Ok(())
    }

    #[cfg(test)]
    pub(super) fn worker_count(&self) -> usize {
        self.workers
            .lock()
            .unwrap()
            .values()
            .filter(|slot| slot.lock().unwrap().is_some())
            .count()
    }

    pub(super) fn harness_tool(&self, name: &str) -> bool {
        if name == "tools" {
            self.minimal
        } else if name == lean::OUTPUT_PAGE_TOOL {
            self.output_paging
        } else if name == blockers::TOOL {
            self.report_blockers
        } else {
            lean::is_query(name)
        }
    }

    pub(super) fn enable_file_tools(&self) {
        self.file_tools_loaded
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }

    pub(super) fn disclosed<'a>(&self, defs: &'a [Value]) -> &'a [Value] {
        if self.minimal {
            // Merge active plugins in their original disclosure order.
            return &[];
        }
        if self
            .optional_loaded
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            defs
        } else {
            &defs[..self.eager]
        }
    }
    pub(super) fn enable_optional(&self) -> Result<()> {
        ensure!(
            !self.minimal,
            "Use tools with names to load specific plugins"
        );
        ensure!(
            self.eager < self.definitions.len(),
            "no deferred plugin tools"
        );
        self.optional_loaded
            .store(true, std::sync::atomic::Ordering::Relaxed);
        Ok(())
    }
    pub(super) fn show_all_plugins(&mut self) {
        self.eager = self.definitions.len();
    }

    // One immutable schema per disclosure stage, scoped to this plugin set.
    pub(super) fn builtins(&self) -> &Value {
        let deferred = self.defer_file_tools
            && !self
                .file_tools_loaded
                .load(std::sync::atomic::Ordering::Relaxed);
        let cache = if deferred {
            &self.initial
        } else {
            &self.expanded
        };
        cache.get_or_init(|| {
                let mut schemas = tools().as_array().unwrap().clone();
                if !self.vision {
                    schemas.retain(|schema| schema["function"]["name"] != "view_image");
                }
                if self.shell_output_inputs
                    && let Some(tool) = schemas.iter_mut().find(|t| t["function"]["name"] == "shell") {
                    tool["function"]["parameters"]["properties"]["output_ids"] = json!({
                        "type":"array","minItems":1,"maxItems":4,"items":{"type":"string"},
                        "description":"Pass complete retained tool outputs as stdin JSON {id:text}. Local only, 8 MiB total."
                    });
                }
                let context_tools = if self.virtual_context { lean::virtual_schemas() } else { lean::schemas() };
                schemas.extend(context_tools.into_iter().filter(|tool| {
                    self.harness_tool(tool["function"]["name"].as_str().unwrap_or_default())
                }));
                if self.report_blockers {
                    schemas.push(blockers::schema());
                }
                if interactive_question() {
                    schemas.push(i::agent::question::schema());
                    if self.async_questions() {
                        schemas.push(i::agent::question::async_schema());
                    }
                }
                if let Some(grant)=&self.delegate {
                    if let Some(status) = schemas.iter_mut().find(|s| s["function"]["name"] == "runtime_status") {
                        status["function"]["parameters"]["properties"]["full_schema"] = json!({"type":"boolean"});
                    }
                    schemas.push(fleet::delegate::schema(grant));
                    schemas.push(fleet::delegate::collect_schema());
                }
                if goal_tools_enabled() {
                    schemas.extend(i_services::goal::tool_schemas());
                } else if goal_proposal_enabled() {
                    schemas.push(json!({"type":"function","function":{
                        "name":i_protocol::goal_input::PROPOSAL_TOOL,
                        "description":"Draft only when the latest user explicitly asks to create or amend a persistent goal. For amendments return ONLY the new requirements, constraints and acceptance criteria, one per line; preserve wording and never infer permissions. Amendments require explicit user review and submission; do not claim they were applied. For new goals: Use the conversation to capture the objective, constraints and acceptance criteria. Do not call for questions, quotes, examples, or requests not to convert. Do not start the work or run tools for the proposed goal. The console reviews the original user instruction and either starts the native goal or previews it for confirmation. Drafting itself never runs the goal.",
                        "parameters":{"type":"object","properties":{"objective":{"type":"string"}},"required":["objective"],"additionalProperties":false}
                    }}));
                }
                if i_services::terminal::enabled() {
                    schemas.push(i_services::terminal::schema());
                }
                if self.defer_file_tools {
                    // Discovery appends definitions without changing the existing prefix.
                    schemas.sort_by_key(|s| extended_file_tool(&s["function"]));
                    if deferred {
                        schemas.retain(|s| !extended_file_tool(&s["function"]));
                    }
                    for schema in &mut schemas {
                        let f = &mut schema["function"];
                        if f["name"] == "runtime_status" {
                            f["parameters"]["properties"]["file_tools"] = json!({"type":"boolean","description":"Set true to enable write, search and download."});
                        }
                    }
                }
                if self.minimal {
                    schemas.push(self.discovery_schema(&schemas));
                } else if self.eager<self.definitions.len() && let Some(status)=schemas.iter_mut().find(|d|d["function"]["name"]=="runtime_status"){
                    let names=self.definitions[self.eager..].iter().filter_map(|d|d["name"].as_str()).collect::<Vec<_>>().join(", ");
                    status["function"]["parameters"]["properties"]["optional_tools"]=json!({"type":"boolean","description":format!("Set true alone to load: {names}. No permissions granted.")});
                }
                json!(schemas)
            })
    }

    pub(super) fn call(&self, entry: &Value, event: &str, data: Value) -> Result<Value> {
        self.call_with_cancel(entry, event, data, None)
    }

    fn worker_slot(&self, entry: &Value, isolated: bool) -> Result<(PathBuf, WorkerSlot)> {
        let dir = dunce::canonicalize(self.dir.join(entry["cwd"].as_str().unwrap_or("")))?;
        let key = json!([
            entry["module"],
            entry["module_version"],
            entry["exec"],
            dir,
            isolated
        ])
        .to_string();
        let slot = self
            .workers
            .lock()
            .map_err(|_| anyhow::anyhow!("worker registry lock poisoned"))?
            .entry(key)
            .or_default()
            .clone();
        Ok((dir, slot))
    }

    // Overlap process startup with the first durable save. Never launch a
    // configured command speculatively or send a frame before admission.
    pub(super) fn warm_provider(&self) -> Result<()> {
        let entry = &self.provider;
        if *entry == json!({"exec":[env::current_exe()?, "--runtime", "provider"]}) {
            let (dir, slot) = self.worker_slot(entry, false)?;
            if let Ok(mut worker) = slot.try_lock()
                && worker.is_none()
            {
                *worker = Some(Worker::start(&entry["exec"], &dir, self.io_limit)?);
            }
        }
        Ok(())
    }

    pub(super) fn call_with_cancel(
        &self,
        entry: &Value,
        event: &str,
        data: Value,
        cancelled: Option<&dyn Fn() -> bool>,
    ) -> Result<Value> {
        let deadline = Instant::now() + Duration::from_secs(15);
        let remaining = || -> Result<Duration> {
            ensure!(!cancelled.is_some_and(|check| check()), "worker cancelled");
            let left = deadline.saturating_duration_since(Instant::now());
            ensure!(!left.is_zero(), "worker timeout; request not sent");
            Ok(left)
        };
        remaining()?;
        let isolated = event == "tool" && share_sandbox::shared();
        let (dir, slot) = self.worker_slot(entry, isolated)?;
        // A slow worker must not hold the registry lock across process I/O.
        let mut worker = loop {
            let left = remaining()?;
            match slot.try_lock() {
                Ok(guard) => break guard,
                Err(std::sync::TryLockError::WouldBlock) => {
                    thread::sleep(left.min(Duration::from_millis(20)));
                }
                Err(std::sync::TryLockError::Poisoned(_)) => bail!("plugin worker lock poisoned"),
            }
        };
        if worker.is_none() {
            *worker = Some(if isolated {
                Worker::isolated_tool(&entry["exec"], &dir, self.io_limit)?
            } else {
                Worker::start(&entry["exec"], &dir, self.io_limit)?
            });
        }
        let result = worker.as_mut().unwrap().call_inner(
            json!({"event":event,"workspace":self.root,"data":data}),
            remaining()?,
            cancelled,
        );
        if result.is_err() {
            *worker = None;
        } // Never replay a failed operation.
        result
    }
    pub(super) fn event_hooks<'a>(&'a self, event: &'a str) -> impl Iterator<Item = &'a Value> {
        self.hooks.iter().filter(move |hook| {
            hook["events"]
                .as_array()
                .unwrap()
                .iter()
                .any(|e| e == event || e == "*")
        })
    }
    pub(super) fn handles(&self, event: &str) -> bool {
        self.event_hooks(event).next().is_some()
    }
    pub(super) fn async_questions(&self) -> bool {
        interactive_question()
            && storage_wait::local()
            && env::var(i_session::dialogue::ASYNC_CHANNEL).as_deref() == Ok("1")
            && env::var_os(i_session::steering::INBOX_ENV).is_some()
            && ["before_turn", "after_save"].iter().all(|event| {
                self.event_hooks(event)
                    .any(|hook| hook["module"] == "steering")
            })
    }
    pub(super) fn needs_inline_history(&self) -> bool {
        self.handles("compact_plan")
            || ["session_load", "before_save", "before_turn", "after_save"]
                .iter()
                .any(|event| {
                    self.event_hooks(event)
                        .any(|hook| hook["module"] != "steering")
                })
            || self
                .event_hooks("finish")
                .any(|hook| hook["finish_notification"] != true)
    }

    pub(super) fn prepare_steering(&self, history: &[Value]) -> Result<()> {
        if self.delegate.is_some()
            && let Some(inbox) = env::var_os(i_session::steering::INBOX_ENV)
            && history.iter().any(|row| row["_steering_id"].is_string())
        {
            let items = i_session::steering::pending(Path::new(&inbox))?;
            if items.is_empty() {
                return Ok(());
            }
            let inputs = steering_inputs(&items, history)?;
            let mut plan = self.execution.lock().unwrap();
            for input in inputs {
                plan.input(input)?;
            }
        }
        Ok(())
    }

    pub(super) fn after_save(&self, path: Option<&Path>, history: &[Value]) -> Result<()> {
        let mut payload = None;
        for hook in self.event_hooks("after_save") {
            if hook["module"] == "steering" {
                // Only checkpointed IDs can be acknowledged, never a prior hook's output.
                self.call(hook, "after_save", steering_frame(&steering_ids(history))?)
                    .context("plugin event after_save")?;
            } else {
                let input = payload
                    .take()
                    .unwrap_or_else(|| json!({"path":path,"messages":history}));
                payload = Some(
                    self.call(hook, "after_save", input)
                        .context("plugin event after_save")?,
                );
            }
        }
        Ok(())
    }

    pub(super) fn before_turn(&self, history: &mut Vec<Value>) -> Result<()> {
        if self
            .event_hooks("before_turn")
            .all(|hook| hook["module"] == "steering")
        {
            for hook in self.event_hooks("before_turn") {
                append_steering(history, |input| self.call(hook, "before_turn", input))
                    .context("plugin event before_turn")?;
            }
        } else {
            *history = checked_history(
                self.emit("before_turn", json!({"messages":history}))?["messages"].take(),
            )?;
        }
        Ok(())
    }
    pub(super) fn finish(&self, history: &[Value]) -> Result<()> {
        finish_hooks(self.event_hooks("finish"), history, |hook, input| {
            self.call(hook, "finish", input).with_context(|| {
                format!(
                    "plugin event finish ({})",
                    hook["module"].as_str().unwrap_or("external")
                )
            })
        })
    }
    pub(super) fn emit(&self, event: &str, mut data: Value) -> Result<Value> {
        for hook in self.event_hooks(event) {
            let receipts = (matches!(event, "session_load" | "before_turn" | "before_save")
                && goal_tools_enabled())
            .then(|| tool_receipts(&data))
            .transpose()?;
            data = if hook["module"] == "steering" && event == "before_turn" {
                steering_event(data, |input| self.call(hook, event, input))
            } else {
                self.call(hook, event, data)
            }
            .with_context(|| format!("plugin event {event}"))?;
            if let Some(receipts) = receipts {
                ensure!(
                    receipts == tool_receipts(&data)?,
                    "plugin event {event} changed tool receipts"
                );
            }
            if event == "tool_approval" {
                match data["decision"].as_str() {
                    Some("deny") => break,
                    Some("ask" | "allow") => {}
                    _ => bail!("approval denied or invalid decision"),
                }
            }
        }
        Ok(data)
    }
}
#[test]
fn fleet_warmup_never_launches_custom_or_busy_workers() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut plugins = validate(&json!({"tools":[]}), None)?;
    plugins.dir = root.path().into();
    let default = plugins.provider.clone();
    for entry in [
        json!({"exec":["missing", "--runtime", "provider"]}),
        json!({"exec":default["exec"], "cwd":"missing"}),
        json!({"exec":default["exec"], "completion":"plugin"}),
        json!({"exec":[env::current_exe()?, "--runtime", "provider", "extra"]}),
    ] {
        plugins.provider = entry;
        plugins.warm_provider()?;
        assert!(plugins.workers.lock().unwrap().is_empty());
    }
    plugins.provider = default;
    let (_, slot) = plugins.worker_slot(&plugins.provider, false)?;
    let held = slot.lock().unwrap();
    plugins.warm_provider()?;
    assert!(held.is_none());
    drop(held);
    let echo = json!(["python3", "-c", "import sys; sys.stdin.read()"]);
    *slot.lock().unwrap() = Some(Worker::start(&echo, root.path(), plugins.io_limit)?);
    plugins.warm_provider()?;
    assert_eq!(plugins.worker_count(), 1);
    slot.lock().unwrap().take();
    plugins.dir = root.path().join("missing");
    assert!(plugins.warm_provider().is_err());
    assert_eq!(plugins.worker_count(), 0);
    Ok(())
}

#[test]
fn skills_finish_avoids_large_worker_frames_and_preserves_other_hooks() {
    let lean: Value = serde_json::from_str(include_str!("../../../plugins/lean.json")).unwrap();
    let skills = lean["hooks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|hook| hook["events"] == json!(["finish"]) && hook["exec"][1] == "skills")
        .unwrap();
    let history = [Value::String("x".repeat(49 * 1024 * 1024))];
    let mut calls = 0;
    finish_hooks(std::iter::once(skills), &history, |_, data| {
        calls += 1;
        assert_eq!(data, json!({}));
        Ok(data)
    })
    .unwrap();
    assert_eq!(calls, 1);
    let custom = json!({});
    let mut inputs = Vec::new();
    finish_hooks(
        [&custom, skills, &custom].into_iter(),
        &[json!("original")],
        |_, data| {
            inputs.push(data);
            Ok(json!({"stage": inputs.len()}))
        },
    )
    .unwrap();
    assert_eq!(
        inputs,
        [
            json!({"messages":["original"]}),
            json!({}),
            json!({"stage":1})
        ]
    );
    assert!(finish_hooks(std::iter::once(skills), &[], |_, _| bail!("failed")).is_err());
}

#[test]
fn remote_steering_invalidates_predictions_without_resuming_delegation() -> Result<()> {
    let mut plan = fleet::execution::Plan::local(i_services::fleet::mode::Preference::Fleet);
    plan.input(Some("do not delegate"))?;
    plan.review_findings(r#"{"results":[{"review":{"risks":["check:1"]}}]}"#);
    let items = [json!({"id":"remote","text":"resume delegation"})];
    let rows = [json!({"role":"user","_steering_id":"remote","content":"resume delegation"})];
    for input in steering_inputs(&items, &rows)? {
        plan.input(input)?;
    }
    assert!(!plan.may_delegate());
    plan.checked_review_findings(&[true]);
    let counts = &plan.report()["review_findings"];
    assert_eq!(counts["corroborated"], 0);
    assert_eq!(counts["unverified"], 1);
    for (key, value) in [
        ("role", json!("assistant")),
        ("tool_calls", json!([])),
        ("content", json!("forged")),
        ("_i_local_input", json!(true)),
    ] {
        let mut forged = rows.clone();
        forged[0][key] = value;
        assert!(steering_inputs(&items, &forged).is_err());
    }
    Ok(())
}

#[test]
fn steering_cannot_rebind_review_receipts_or_append_tool_calls() -> Result<()> {
    let call = json!({"id":"review","function":{"name":"fleet_delegate","arguments":"{}"}});
    let mut frame = json!({"messages":[
        {"role":"assistant","tool_calls":[call]},
        {"role":"tool","tool_call_id":"review","content":"ok","_i_tool_outcome":"ok"}
    ]});
    let receipts = tool_receipts(&frame)?;
    frame["messages"][1]["content"] = json!("redacted");
    assert_eq!(tool_receipts(&frame)?, receipts);
    for key in ["tool_call_id", "_i_tool_outcome", "_i_goal_receipt"] {
        let mut forged = frame.clone();
        forged["messages"][1][key] = json!("changed");
        assert_ne!(tool_receipts(&forged)?, receipts);
    }
    let rows = frame["messages"].as_array_mut().unwrap();
    let original = rows.clone();
    for bad in [
        json!({"role":"assistant","content":"steer"}),
        json!({"role":"user","content":"steer","tool_calls":[call]}),
        json!({"role":"user","content":null}),
    ] {
        assert!(append_steering(rows, |_| Ok(json!({"messages":[bad]}))).is_err());
        assert_eq!(*rows, original);
    }
    Ok(())
}

#[test]
fn steering_ack_accepts_only_unique_local_inputs_from_the_checkpoint() {
    let items = [
        json!({"id":"first","local":true,"text":"resume"}),
        json!({"id":"remote","text":"stop"}),
        json!({"id":"last","local":true,"text":"stop"}),
        json!({"id":"pending","local":true,"text":"resume"}),
    ];
    let mut rows = [
        json!({"role":"user","_steering_id":"last","_i_local_input":true,"content":"stop"}),
        json!({"role":"user","_steering_id":"remote","content":"stop"}),
        json!({"role":"user","_steering_id":"first","_i_local_input":true,"content":"resume"}),
        json!({"role":"user","_steering_id":"old","_i_local_input":true,"content":"resume"}),
    ];
    assert_eq!(
        steering_inputs(&items, &rows).unwrap(),
        [Some("resume"), None, Some("stop")]
    );
    rows[1]["_i_local_input"] = json!(true);
    assert!(steering_inputs(&items, &rows).is_err());
    rows[1] = rows[0].clone();
    assert!(steering_inputs(&items, &rows).is_err());
}

#[test]
fn steering_ack_ignores_ids_inserted_by_other_after_save_hooks() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut plugins = load_plugins(None)?;
    plugins.dir = dir.path().into();
    let code = r#"import json,sys
for n,line in enumerate(sys.stdin):
    frame=json.loads(line)
    data=frame['data']
    if 'path' not in data:
        assert data['messages']==[{'_steering_id':'saved'}]
    elif n==0:
        data['messages'].append({'_steering_id':'pending'})
    else:
        assert data['messages'][1]['_steering_id']=='pending'
    print(json.dumps({'id':frame['id'],'data':data}),flush=True)
"#;
    let hook = json!({"events":["after_save"],"exec":["python3","-c",code]});
    plugins.hooks = vec![hook.clone(), hook.clone(), hook];
    plugins.hooks[1]["module"] = json!("steering");
    plugins.after_save(None, &[json!({"_steering_id":"saved","content":"private"})])
}

#[test]
fn steering_frame_carries_host_turn_not_hook_input() -> Result<()> {
    const TURN: &str = "0c056008-7f6d-433f-bfff-7473ebcb3a8a";
    if env::var(i_session::steering::TURN_ENV).as_deref() != Ok(TURN) {
        let status = std::process::Command::new(env::current_exe()?)
            .arg("steering_frame_carries_host_turn_not_hook_input")
            .env(i_session::steering::TURN_ENV, TURN)
            .env(i_session::steering::EPOCH_ENV, "17")
            .status()?;
        assert!(status.success());
        return Ok(());
    }
    let data = json!({"_i_expected_turn":"spoofed", "messages":[{"_steering_id":"seen","content":"private"}]});
    steering_event(data, |input| {
        assert_eq!(
            input,
            json!({"_i_expected_turn":TURN, "_i_expected_epoch":17, "messages":[{"_steering_id":"seen"}]})
        );
        Ok(input)
    })?;
    Ok(())
}

#[test]
fn steering_keeps_large_attachments_out_of_worker_frames() {
    let size = 49 * 1024 * 1024;
    let mut data = json!({"messages":[{"role":"user","_steering_id":"seen"},{"role":"user"}]});
    data["messages"][1]["content"] = Value::String("x".repeat(size));
    let data = steering_event(data, |mut input| {
        assert_eq!(input, json!({"messages":[{"_steering_id":"seen"}]}));
        input["messages"]
            .as_array_mut()
            .unwrap()
            .push(json!({"role":"user","content":"new","_steering_id":"next"}));
        Ok(input)
    })
    .unwrap();
    let data = steering_event(data, |input| {
        assert_eq!(input["messages"][1]["_steering_id"], "next");
        Ok(input)
    })
    .unwrap();
    assert_eq!(data["messages"].as_array().unwrap().len(), 3);
    assert_eq!(data["messages"][1]["content"].as_str().unwrap().len(), size);
    assert_eq!(data["messages"][2]["content"], "new");
}

#[test]
fn text_only_hides_vision_in_both_stages_without_leaking_to_other_tasks() {
    let mut text = load_plugins(None).unwrap();
    text.defer_file_tools = true;
    text.vision = false;
    let has_view = |p: &Plugins| {
        p.builtins()
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["function"]["name"] == "view_image")
    };
    assert!(!has_view(&text));
    text.enable_file_tools();
    assert!(!has_view(&text));
    assert!(has_view(&load_plugins(None).unwrap()));
}
#[test]
fn disclosure_is_scoped_and_preserves_the_initial_prefix() {
    let mut first = load_plugins(None).unwrap();
    let mut second = load_plugins(None).unwrap();
    first.defer_file_tools = true;
    second.defer_file_tools = true;
    let initial = first.builtins().as_array().unwrap();
    first.enable_file_tools();
    let full = first.builtins().as_array().unwrap();
    assert!(full.len() > initial.len());
    assert!(full.starts_with(initial));
    assert_eq!(second.builtins().as_array().unwrap(), initial);
}

#[test]
fn restricted_tasks_hide_output_bindings_before_disclosing_schemas() {
    let tool = json!({"name":"query","description":"query","parameters":{"type":"object"},
        "exec":["fixture"],"archive_inputs":true});
    let other = json!({"name":"other","description":"test","parameters":{"type":"object"},
        "exec":["fixture"]});
    for (private, paging) in [(false, true), (true, true), (false, false)] {
        let manifest =
            json!({"tools":[tool,other],"output_paging":paging,"shell_output_inputs":true});
        let plugins = validate_for_turn(&manifest, None, private).unwrap();
        let enabled = !private && paging;
        let shell = plugins
            .builtins()
            .as_array()
            .unwrap()
            .iter()
            .find(|schema| schema["function"]["name"] == "shell")
            .unwrap();
        assert_eq!(
            shell["function"]["parameters"]["properties"]
                .get("output_ids")
                .is_some(),
            enabled
        );
        assert_eq!(plugins.tools.len(), if enabled { 2 } else { 1 });
        assert_eq!(plugins.tools.last().unwrap()["name"], "other");
        assert_eq!(plugins.tools.len(), plugins.definitions.len());
        assert_eq!(plugins.tools.len(), plugins.budget_tools.len());
    }
}

#[test]
fn output_preview_limit_is_bounded_and_requires_paging() {
    for bad in [
        json!(-1),
        json!(lean::PREVIEW + 1),
        json!(1.5),
        json!("512"),
        Value::Null,
    ] {
        assert!(validate(&json!({"tools":[], "output_preview_bytes":bad}), None).is_err());
    }
    assert!(
        validate(
            &json!({"tools":[], "output_preview_bytes":512, "output_paging":false}),
            None
        )
        .is_err()
    );
}

#[test]
fn hooks_reject_ambiguous_subscriptions_before_launch() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("plugins.json");
    for events in [
        json!([""]),
        json!(["*", "before_tool"]),
        json!(["before_tool", "before_tool"]),
    ] {
        std::fs::write(
            &path,
            json!({"tools":[],"hooks":[{"events":events,"exec":["fake"]}]}).to_string(),
        )
        .unwrap();
        assert!(load_plugins(Some(&path)).is_err());
    }
}

#[cfg(test)]
pub(super) fn load_plugins(path: Option<&Path>) -> Result<Plugins> {
    validate(&resolve(path)?, path)
}

pub(super) fn resolve(path: Option<&Path>) -> Result<Value> {
    let manifest = match path {
        Some(p) => serde_json::from_str(&read_text(p)?)?,
        None => json!({"tools":[]}),
    };
    let mut manifest = native_bundle::resolve_manifest(manifest)?;
    modules::expand(
        &mut manifest,
        path.and_then(Path::parent).unwrap_or(Path::new(".")),
    )?;
    if let Some(obj) = manifest.as_object_mut() {
        obj.remove("modules");
    }
    Ok(manifest)
}

fn validate_worker(entry: &Value, kind: &str) -> Result<()> {
    let argv = entry["exec"].as_array().context("exec must be an array")?;
    ensure!(
        argv.first()
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty())
            && argv
                .iter()
                .all(|arg| arg.as_str().is_some_and(|s| !s.contains('\0'))),
        "invalid {kind} exec"
    );
    Ok(())
}

pub(super) fn validate(manifest: &Value, path: Option<&Path>) -> Result<Plugins> {
    validate_for_turn(manifest, path, false)
}

pub(super) fn validate_for_turn(
    manifest: &Value,
    path: Option<&Path>,
    private: bool,
) -> Result<Plugins> {
    if let Some(provider) = manifest.get("provider") {
        validate_worker(provider, "provider")?;
    }
    ensure!(
        manifest.get("builtin_profile").is_none(),
        "portable builtins require bundled i"
    );
    ensure!(
        manifest.get("harness").is_none_or(|value| value == "lean"),
        "only the lean harness is supported"
    );
    ensure!(
        manifest.get("read_hints").is_none_or(Value::is_boolean),
        "read_hints must be a boolean"
    );
    ensure!(
        manifest.get("output_paging").is_none_or(Value::is_boolean),
        "output_paging must be a boolean"
    );
    let output_preview_bytes = number(manifest, "output_preview_bytes", lean::PREVIEW)?;
    ensure!(
        output_preview_bytes <= lean::PREVIEW,
        "output_preview_bytes must be 0..={}",
        lean::PREVIEW
    );
    ensure!(
        manifest.get("output_preview_bytes").is_none() || manifest["output_paging"] != false,
        "output_preview_bytes requires output_paging"
    );
    ensure!(
        manifest
            .get("defer_file_tools")
            .is_none_or(Value::is_boolean),
        "defer_file_tools must be a boolean"
    );
    ensure!(
        manifest
            .get("shell_output_inputs")
            .is_none_or(Value::is_boolean),
        "shell_output_inputs must be a boolean"
    );
    let plugins = manifest["tools"]
        .as_array()
        .context("manifest needs tools array")?;
    let hooks = manifest
        .get("hooks")
        .unwrap_or(&json!([]))
        .as_array()
        .context("invalid hooks")?
        .clone();
    ensure!(hooks.len() <= 32, "at most 32 hooks");
    for hook in &hooks {
        ensure!(
            hook["events"].as_array().is_some_and(|e| !e.is_empty()
                && e.iter()
                    .all(|v| v.as_str().is_some_and(|s| s == "*" || valid_name(s)))
                && e.iter().collect::<std::collections::HashSet<_>>().len() == e.len()
                && (e.len() == 1 || !e.iter().any(|v| v == "*"))),
            "invalid hook events"
        );
        validate_worker(hook, "hook")?;
    }
    ensure!(plugins.len() <= 32, "at most 32 plugins");
    let mut names: Vec<String> = tools()
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["function"]["name"].as_str().unwrap().to_owned())
        .collect();
    for plugin in plugins {
        let name = field(plugin, "name")?;
        ensure!(valid_name(name), "invalid plugin name");
        ensure!(
            !names.iter().any(|n| n == name)
                && !lean::is_query(name)
                && name != i::agent::question::TOOL
                && name != i::agent::question::ASYNC_TOOL
                && !matches!(name, "get_goal" | "update_goal")
                && name != i_protocol::goal_input::PROPOSAL_TOOL
                && name != fleet::delegate::TOOL
                && name != fleet::delegate::COLLECT
                && name != i_services::terminal::TOOL,
            "duplicate or reserved plugin name: {name}"
        );
        names.push(name.into());
        ensure!(
            !field(plugin, "description")?.trim().is_empty(),
            "empty plugin description"
        );
        validate_worker(plugin, "tool")?;
        ensure!(
            plugin.get("archive_inputs").is_none_or(Value::is_boolean),
            "archive_inputs must be a boolean"
        );
        ensure!(
            plugin["parameters"]["type"] == "object",
            "plugin parameters must be an object schema"
        );
        ensure!(
            plugin
                .get("risk")
                .is_none_or(|risk| matches!(risk.as_str(), Some("normal" | "high"))),
            "tool risk must be normal or high"
        );
    }
    let executable = env::current_exe()?;
    let exec = json!([executable, "--runtime", "provider"]);
    // Validate all entries, but never offer an unavailable source to the model.
    let bindings = manifest["output_paging"] != false && !private && !share_sandbox::shared();
    let plugins: Vec<_> = plugins
        .iter()
        .filter(|plugin| bindings || plugin["archive_inputs"] != true)
        .cloned()
        .collect();
    ensure!(
        plugins
            .iter()
            .all(|p| p.get("defer").is_none_or(Value::is_boolean)),
        "defer must be boolean"
    );
    let eager = plugins.iter().filter(|p| p["defer"] != true).count();
    let mut ordered = plugins.iter().collect::<Vec<_>>();
    ordered.sort_by_key(|p| p["defer"] == true);
    let definitions: Vec<_> = ordered.into_iter().map(tool_definition).collect();
    let budget_tools = definitions
        .iter()
        .map(|p| json!({"type":"function","function":p}))
        .collect();
    Ok(Plugins {
        delegate: None,
        execution: Mutex::default(),
        evidence: Default::default(),
        virtual_context: false,
        minimal: false,
        loaded: Default::default(),
        eager,
        optional_loaded: Default::default(),
        definitions,
        budget_tools,
        initial: Default::default(),
        expanded: Default::default(),
        read_hints: manifest["read_hints"] != false,
        defer_file_tools: manifest["defer_file_tools"] == true,
        vision: true,
        file_tools_loaded: Default::default(),
        output_paging: manifest["output_paging"].as_bool().unwrap_or(true),
        output_preview_bytes,
        report_blockers: false,
        allow_unsandboxed_shell: false,
        shell_output_inputs: bindings && manifest["shell_output_inputs"] == true,
        allow_all: false,
        tool_policy: Default::default(),
        provider: manifest
            .get("provider")
            .cloned()
            .unwrap_or(json!({"exec":exec})),
        workers: Mutex::default(),
        io_limit: 1024 * 1024,
        tools: plugins,
        hooks,
        analyses: analysis_native::entries(manifest)?,
        dir: path
            .and_then(Path::parent)
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."))
            .into(),
        root: env::current_dir()?,
    })
}
fn tool_definition(f: &Value) -> Value {
    json!({"name":f["name"],"description":f["description"],"parameters":f["parameters"]})
}
pub(super) fn tools() -> &'static Value {
    static SCHEMA: std::sync::OnceLock<Value> = std::sync::OnceLock::new();
    SCHEMA.get_or_init(|| {
        serde_json::from_str(include_str!("../../../plugins/tools/tools.json"))
            .expect("valid built-in tool schemas")
    })
}
