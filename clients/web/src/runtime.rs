use super::{
    input::user_content, plugins::PluginRegistry, provider::BrowserConfig,
    verification::Verification,
};
use crate::{
    agent::{self, AgentHost, blockers, compression, harness, usage::TaskUsage},
    platform::{
        FileSystem,
        wasm::{OpfsFileSystem, UnknownEffect, WebTerminal, js_error, to_js},
    },
    workspace::WorkspaceTools,
    workspace::{
        Limits, Workspace,
        archive::{Archive, DownloadRequest},
        field,
    },
};
use anyhow::{Context, Result, bail, ensure};
use i_context_budget::request_audit::Shape;
use i_protocol::goal_progress::ToolReceipt;
use i_protocol::harness::{Action, Boundary, HarnessEvent, Scheduler};
use js_sys::{Function, Object, Promise, Reflect, Uint8Array};
use serde_json::{Value, json};
use std::{
    cell::{Cell, RefCell},
    path::PathBuf,
    rc::Rc,
};
use wasm_bindgen::{JsCast, prelude::*};
use wasm_bindgen_futures::JsFuture;

#[wasm_bindgen(module = "/app/platform.js")]
extern "C" {
    #[wasm_bindgen(js_name = createController)]
    fn controller() -> JsValue;
    #[wasm_bindgen(js_name = abortFetch)]
    fn abort(controller: &JsValue);
    #[wasm_bindgen(catch, js_name = fetchModel)]
    async fn fetch(
        url: &str,
        body: &str,
        key: &str,
        controller: &JsValue,
        options: &JsValue,
        on_event: &Function,
    ) -> std::result::Result<JsValue, JsValue>;
    #[wasm_bindgen(catch, js_name = awaitWithController)]
    async fn await_with_controller(
        value: &JsValue,
        controller: &JsValue,
    ) -> std::result::Result<JsValue, JsValue>;
}
mod budget;
use budget::*;
mod transport;
mod turn;
use transport::*;
mod checkpoint;
mod projection;
mod request;
mod summary;

const SYSTEM: &str = agent::LEAN_PROMPT;
const EXECUTION: &str = "Execution: browser-wasm. File paths are workspace-relative or use the /workspace and /tmp mounts. Shell and native processes are unavailable.";
fn initial_history() -> Vec<Value> {
    vec![json!({"role":"system","content":SYSTEM})]
}
fn failure(error: anyhow::Error) -> JsValue {
    format!("{error:#}").into()
}
#[derive(Default)]
struct Operations {
    closing: Cell<bool>,
    active: Cell<usize>,
    idle: RefCell<Vec<Function>>,
}
struct Busy {
    exclusive: Option<Rc<Cell<bool>>>,
    operations: Rc<Operations>,
}
impl Drop for Busy {
    fn drop(&mut self) {
        if let Some(busy) = &self.exclusive {
            busy.set(false);
        }
        self.operations.active.set(self.operations.active.get() - 1);
        if self.operations.active.get() == 0 {
            let idle = std::mem::take(&mut *self.operations.idle.borrow_mut());
            for resolve in idle {
                let _ = resolve.call0(&JsValue::UNDEFINED);
            }
        }
    }
}
fn acquire(busy: &Rc<Cell<bool>>, operations: &Rc<Operations>) -> Result<Busy> {
    ensure!(!operations.closing.get(), "agent is closed");
    ensure!(!busy.replace(true), "busy: another operation is running");
    operations.active.set(operations.active.get() + 1);
    Ok(Busy {
        exclusive: Some(busy.clone()),
        operations: operations.clone(),
    })
}
fn observe(operations: &Rc<Operations>) -> Result<Busy> {
    ensure!(!operations.closing.get(), "agent is closed");
    operations.active.set(operations.active.get() + 1);
    Ok(Busy {
        exclusive: None,
        operations: operations.clone(),
    })
}
struct State {
    history_reader: Option<Function>,
    config: BrowserConfig,
    history: Vec<Value>,
    context_folds: Value,
    output_archive: Option<Function>,
    file_history: Option<Function>,
    question: Option<Function>,
    plugins: PluginRegistry,
    invoke: Option<Function>,
    request_audit: bool,
    previous_request_shape: Option<Shape>,
}

struct PendingInput {
    interrupt: bool,
    text: String,
    receipt: Option<Promise>,
}

#[derive(Default)]
struct LiveInput {
    turn: u32,
    open: bool,
    revisable: bool,
    revised: bool,
    awaiting_response: bool,
    pending: Vec<PendingInput>,
    questions: Vec<Value>,
    sequence: u32,
    wake: Option<Function>,
}

impl LiveInput {
    fn interrupted(&self) -> bool {
        self.revised || self.pending.iter().any(|row| row.interrupt)
    }

    fn push(&mut self, interrupt: bool, text: String, receipt: Option<Promise>) {
        self.pending.push(PendingInput {
            interrupt,
            text,
            receipt,
        });
        self.wake();
    }

    fn wake(&mut self) {
        if let Some(resolve) = self.wake.take() {
            let _ = resolve.call0(&JsValue::NULL);
        }
    }

    fn answer(&mut self, id: &str, response: &str, receipt: Option<Promise>) -> Result<()> {
        let (interrupt, event) =
            super::input::take_async_answer(&mut self.questions, id, response)?;
        self.push(interrupt, event.to_string(), receipt);
        Ok(())
    }
}

#[wasm_bindgen]
pub struct BrowserAgent {
    input: Rc<RefCell<LiveInput>>,
    async_question: RefCell<Option<Function>>,
    goal_notice: Rc<RefCell<Option<String>>>,
    goal_snapshot: RefCell<Option<Value>>,
    goal_allowance: Cell<(Option<u32>, Option<f64>)>,
    workspace: Rc<Workspace<OpfsFileSystem>>,
    state: RefCell<State>,
    busy: Rc<Cell<bool>>,
    operations: Rc<Operations>,
    cancelled: Rc<Cell<bool>>,
    controller: RefCell<Option<JsValue>>,
    terminal: WebTerminal,
    download: Function,
    checkpoint: Option<Function>,
}
#[wasm_bindgen]
impl BrowserAgent {
    pub async fn create(
        event: Function,
        approval: Function,
        download: Function,
    ) -> std::result::Result<BrowserAgent, JsValue> {
        Self::create_workspace("default", event, approval, download, None).await
    }
    pub async fn create_workspace(
        id: &str,
        event: Function,
        approval: Function,
        download: Function,
        checkpoint: Option<Function>,
    ) -> std::result::Result<BrowserAgent, JsValue> {
        let fs = OpfsFileSystem::open_workspace(id).await.map_err(failure)?;
        Ok(Self {
            input: Rc::default(),
            async_question: RefCell::default(),
            goal_notice: Rc::default(),
            goal_snapshot: RefCell::default(),
            goal_allowance: Cell::default(),
            workspace: Rc::new(Workspace::new(fs, Limits::browser())),
            state: RefCell::new(State {
                config: BrowserConfig::default(),
                history: initial_history(),
                context_folds: Value::Null,
                output_archive: None,
                history_reader: None,
                file_history: None,
                question: None,
                plugins: PluginRegistry::default(),
                invoke: None,
                request_audit: false,
                previous_request_shape: None,
            }),
            busy: Rc::new(Cell::new(false)),
            operations: Rc::default(),
            cancelled: Rc::new(Cell::new(false)),
            controller: RefCell::new(None),
            terminal: WebTerminal { event, approval },
            download,
            checkpoint,
        })
    }
    pub fn configure(&self, text: &str) -> std::result::Result<(), JsValue> {
        let _busy = acquire(&self.busy, &self.operations).map_err(failure)?;
        let config: BrowserConfig = serde_json::from_str(text)
            .map_err(|_| JsValue::from_str("invalid model configuration"))?;
        config.validate().map_err(failure)?;
        let mut state = self.state.borrow_mut();
        state.config = config;
        state.previous_request_shape = None;
        Ok(())
    }
    pub fn clear_configuration(&self) -> std::result::Result<(), JsValue> {
        self.forget_credentials()
    }
    pub fn set_request_audit(&self, enabled: bool) -> std::result::Result<(), JsValue> {
        let _busy = acquire(&self.busy, &self.operations).map_err(failure)?;
        let mut state = self.state.borrow_mut();
        state.request_audit = enabled;
        state.previous_request_shape = None;
        Ok(())
    }
    pub fn default_system_prompt() -> String {
        SYSTEM.into()
    }
    pub fn set_system_prompt(&self, text: &str) -> std::result::Result<(), JsValue> {
        let _busy = acquire(&self.busy, &self.operations).map_err(failure)?;
        ensure_prompt(text).map_err(failure)?;
        let mut state = self.state.borrow_mut();
        let system = state
            .history
            .first_mut()
            .ok_or_else(|| JsValue::from_str("missing system message"))?;
        system["content"] = json!(if text.is_empty() { SYSTEM } else { text });
        Ok(())
    }
    pub fn forget_credentials(&self) -> std::result::Result<(), JsValue> {
        let _busy = acquire(&self.busy, &self.operations).map_err(failure)?;
        self.state.borrow_mut().config = BrowserConfig::default();
        Ok(())
    }
    pub fn new_session(&self) -> std::result::Result<(), JsValue> {
        let _busy = acquire(&self.busy, &self.operations).map_err(failure)?;
        let mut state = self.state.borrow_mut();
        state.history = initial_history();
        state.history_reader = None;
        state.context_folds = Value::Null;
        state.previous_request_shape = None;
        Ok(())
    }
    pub fn validate_history(text: &str) -> std::result::Result<(), JsValue> {
        ensure_history(text).map(|_| ()).map_err(failure)
    }
    pub fn recover_history(history: &str, journal: &str) -> std::result::Result<String, JsValue> {
        (|| {
            let history: Vec<Value> = serde_json::from_str(history)?;
            let journal: Value = serde_json::from_str(journal)?;
            Ok(serde_json::to_string(&agent::recovery::recover(
                &history,
                Some(&journal),
            )?)?)
        })()
        .map_err(failure)
    }
    pub fn import_history(&self, text: &str) -> std::result::Result<(), JsValue> {
        self.import_context(text, "null")
    }
    pub fn import_context(&self, text: &str, folds: &str) -> std::result::Result<(), JsValue> {
        let _busy = acquire(&self.busy, &self.operations).map_err(failure)?;
        let history = ensure_history(text).map_err(failure)?;
        ensure_fold_size(folds).map_err(failure)?;
        let folds = serde_json::from_str(folds).map_err(|error| failure(error.into()))?;
        let mut state = self.state.borrow_mut();
        state.history = history;
        state.history_reader = None;
        state.context_folds = folds;
        state.previous_request_shape = None;
        Ok(())
    }
    pub fn export_history(&self) -> std::result::Result<String, JsValue> {
        serde_json::to_string(&self.state.borrow().history).map_err(|error| failure(error.into()))
    }
    pub fn set_plugin_tools(
        &self,
        definitions: &str,
        invoke: Function,
    ) -> std::result::Result<(), JsValue> {
        let _busy = acquire(&self.busy, &self.operations).map_err(failure)?;
        let plugins = PluginRegistry::from_json(definitions).map_err(failure)?;
        let mut state = self.state.borrow_mut();
        state.plugins = plugins;
        state.invoke = Some(invoke);
        Ok(())
    }
    pub fn set_output_archive(&self, callback: Function) -> std::result::Result<(), JsValue> {
        let _busy = acquire(&self.busy, &self.operations).map_err(failure)?;
        self.state.borrow_mut().output_archive = Some(callback);
        Ok(())
    }
    pub fn set_file_history(&self, callback: Function) -> std::result::Result<(), JsValue> {
        let _busy = acquire(&self.busy, &self.operations).map_err(failure)?;
        self.state.borrow_mut().file_history = Some(callback);
        Ok(())
    }
    pub fn set_question_handler(&self, callback: Function) -> std::result::Result<(), JsValue> {
        let _busy = acquire(&self.busy, &self.operations).map_err(failure)?;
        self.state.borrow_mut().question = Some(callback);
        Ok(())
    }
    pub fn set_async_question_handler(
        &self,
        callback: Option<Function>,
    ) -> std::result::Result<(), JsValue> {
        let _busy = acquire(&self.busy, &self.operations).map_err(failure)?;
        self.async_question.replace(callback);
        Ok(())
    }
    pub fn answer_async(
        &self,
        turn: u32,
        id: &str,
        response: &str,
        receipt: Option<Promise>,
    ) -> bool {
        let mut input = self.input.borrow_mut();
        self.busy.get()
            && !self.cancelled.get()
            && input.open
            && input.turn == turn
            && response.len() <= 8192
            && input.pending.len() < 23
            && input.answer(id, response, receipt).is_ok()
    }
    pub fn goal_promotion(text: &str) -> Option<String> {
        i_protocol::goal_input::promotion(text).map(str::to_owned)
    }
    pub fn goal_from_message(message: &str, reply: Option<String>) -> Option<String> {
        let reply = reply.as_deref().and_then(|r| serde_json::from_str(r).ok());
        i_protocol::goal_input::from_discussion(
            &serde_json::from_str(message).ok()?,
            reply.as_ref(),
        )
    }
    pub fn goal_prompt(objective: &str, turn: u32, turns: u8) -> String {
        let bound = if turns == 0 {
            format!("Continuous goal turn {turn}")
        } else {
            format!("Bounded goal turn {turn}/{turns}")
        };
        format!(
            "Session goal: {objective}\n{bound}. Read get_goal. Work on ready items, skip blockers, never bypass approvals or repeat side effects. Submit one update_goal with the initial checklist or changed items before your final reply. Verify the entire objective before complete. No control markers."
        )
    }
    pub fn goal_limits(&self, requests: Option<u32>, usd: Option<f64>) {
        self.goal_allowance.set((requests, usd));
    }
    pub fn inject_input(
        &self,
        turn: u32,
        text: &str,
        interrupt: bool,
        receipt: Option<Promise>,
    ) -> bool {
        let mut input = self.input.borrow_mut();
        if !self.busy.get()
            || self.cancelled.get()
            || !input.open
            || turn != input.turn
            || input.pending.len() >= 20
            || text.trim().is_empty()
            || text.len() > 8192
        {
            return false;
        }
        input.push(interrupt, text.to_owned(), receipt);
        true
    }
    /// Freeze the old plan before the durable amendment. A failed save must not re-arm it.
    pub fn revise_goal(&self, turn: u32) -> bool {
        let mut input = self.input.borrow_mut();
        if !self.busy.get()
            || self.cancelled.get()
            || input.turn != turn
            || !input.revisable
            || input.revised
        {
            return false;
        }
        input.open = false;
        input.revised = true;
        input.wake();
        true
    }
    pub fn notify_goal(&self, prompt: &str) -> bool {
        if !self.busy.get()
            || !self.input.borrow().open
            || self.controller.borrow().is_none()
            || self.cancelled.get()
            || !prompt.starts_with("Session goal: ")
            || prompt.len() > 16384
            || self.goal_notice.borrow().is_some()
        {
            return false;
        }
        self.goal_notice.replace(Some(prompt.to_owned()));
        self.input.borrow_mut().revisable = true;
        true
    }
    pub fn goal_snapshot(&self, input: Option<String>) -> std::result::Result<(), JsValue> {
        let parse = || -> Result<Option<Value>> {
            ensure!(!self.busy.get(), "busy");
            let Some(input) = input else { return Ok(None) };
            ensure!(input.len() <= 65536, "goal snapshot too large");
            let mut data: Value = serde_json::from_str(&input)?;
            let tasks: i_protocol::goal_tools::Checklist =
                serde_json::from_value(data["tasks"].clone())?;
            data["ready_ids"] = json!(tasks.ready_ids());
            Ok(Some(data))
        };
        self.goal_snapshot.replace(parse().map_err(failure)?);
        Ok(())
    }
    pub fn goal_review(
        &self,
        expected: &str,
        progress: &str,
    ) -> std::result::Result<String, JsValue> {
        let run = || -> Result<String> {
            ensure!(
                !self.busy.get() && progress.len() <= 65536,
                "goal report unavailable"
            );
            let data: Value = serde_json::from_str(progress)?;
            let mut previous: i_protocol::goal_progress::Progress =
                serde_json::from_value(data.clone())?;
            let mut recent = previous.observations.iter().cloned().collect();
            if let Some(window) = data.get("recent") {
                recent = serde_json::from_value(window.clone())?;
            }
            let old = serde_json::from_value(data["tasks"].clone())?;
            let report = i_protocol::goal_tools::review_browser(
                expected,
                &self.state.borrow().history,
                &old,
                &mut previous,
                &mut recent,
            );
            Ok(report.to_string())
        };
        run().map_err(failure)
    }
    pub fn session_export(history: &str, evidence: &str) -> std::result::Result<String, JsValue> {
        let run = || -> Result<String> {
            let history: Vec<Value> = serde_json::from_str(history)?;
            let evidence: Vec<(String, String)> = serde_json::from_str(evidence)?;
            ensure!(
                evidence.len() <= 4
                    && evidence
                        .iter()
                        .all(|(id, text)| id.len() <= 96 && text.len() <= 8300),
                "invalid export evidence"
            );
            Ok(agent::session_export::render(&history, false, &evidence))
        };
        run().map_err(failure)
    }
    pub fn fork_history(
        history: &str,
        folds: &str,
        at: Option<usize>,
    ) -> std::result::Result<String, JsValue> {
        let history = ensure_history(history).map_err(failure)?;
        ensure_fold_size(folds).map_err(failure)?;
        let folds = serde_json::from_str(folds).map_err(|error| failure(error.into()))?;
        agent::session_ops::branch(&history, folds, at)
            .map(|result| result.to_string())
            .map_err(failure)
    }
    pub fn set_history_reader(&self, callback: Function) -> std::result::Result<(), JsValue> {
        let _busy = acquire(&self.busy, &self.operations).map_err(failure)?;
        self.state.borrow_mut().history_reader = Some(callback);
        Ok(())
    }

    pub fn split_history(
        text: &str,
        folds: &str,
        archive: Option<String>,
    ) -> std::result::Result<String, JsValue> {
        (|| -> Result<String> {
            let mut rows = ensure_history(text)?;
            ensure_fold_size(folds)?;
            let snapshot = serde_json::from_str(folds)?;
            let (folds, evidence) = match archive {
                Some(data) => (
                    harness::Run::unpack_history(
                        &mut rows,
                        snapshot,
                        serde_json::from_str(&data)?,
                    )?,
                    Value::Null,
                ),
                None => harness::Run::pack_history(&mut rows, snapshot)?,
            };
            Ok(serde_json::to_string(
                &json!({"history":rows,"folds":folds,"evidence":evidence}),
            )?)
        })()
        .map_err(failure)
    }

    pub fn inspect_context(
        history: &str,
        folds: &str,
        can_undo: bool,
        previous: Option<String>,
    ) -> std::result::Result<String, JsValue> {
        let history = ensure_history(history).map_err(failure)?;
        ensure_fold_size(folds).map_err(failure)?;
        let folds = serde_json::from_str(folds).map_err(|error| failure(error.into()))?;
        let prior = if can_undo {
            let raw = previous.as_deref().unwrap_or("null");
            ensure_fold_size(raw).map_err(failure)?;
            Some(serde_json::from_str(raw).map_err(|error| failure(error.into()))?)
        } else {
            None
        };
        Ok(agent::session_ops::context_report(&history, folds, prior).to_string())
    }
    pub fn inspect_versions(
        text: &str,
        snapshots: &str,
        index: Option<u32>,
    ) -> std::result::Result<String, JsValue> {
        (|| -> Result<String> {
            let history = ensure_history(text)?;
            ensure!(
                snapshots.len() <= 3 * 512 * 1024 + 16,
                "context versions too large"
            );
            let versions: Vec<Value> = serde_json::from_str(snapshots)?;
            ensure!(
                (1..=5).contains(&versions.len()),
                "invalid context versions"
            );
            for version in &versions {
                ensure_fold_size(&version.to_string())?;
            }
            let refs = versions.iter().collect::<Vec<_>>();
            let report =
                agent::session_ops::version_report(&history, &refs, index.map(|i| i as usize))?;
            Ok(serde_json::to_string_pretty(&report)?)
        })()
        .map_err(failure)
    }

    pub fn validate_projection(&self, text: &str, folds: &str) -> std::result::Result<(), JsValue> {
        let result = (|| -> Result<()> {
            let history = ensure_history(text)?;
            ensure_fold_size(folds)?;
            let mut run = harness::Run::new();
            let snapshot: Value = serde_json::from_str(folds)?;
            run.restore_folds(&history, snapshot.clone());
            ensure!(
                snapshot.is_null() || run.fold_snapshot() == snapshot,
                "saved projection no longer matches this history"
            );
            let state = self.state.borrow();
            let limits = state
                .config
                .context_limits()
                .context("the model window is unknown")?;
            let mut tools = state.plugins.schemas();
            tools.extend(browser_schemas());
            if state.question.is_some() {
                tools.push(agent::question::schema());
            }
            if state.config.report_blockers {
                tools.push(blockers::schema());
            }
            let mut projected = run.project(&history).into_owned();
            let system = projected.first_mut().context("missing system prompt")?;
            if let Some(text) = system["content"].as_str() {
                system["content"] = json!(format!("{text}\n{EXECUTION}"));
            }
            let body =
                state
                    .config
                    .body_with_profile(&projected, &tools, files_loaded(&history))?;
            let used = request_weight(
                &body,
                state
                    .config
                    .context_budget
                    .as_ref()
                    .and_then(|budget| budget.image_tokens),
            )?;
            ensure!(
                used.saturating_add(128) < limits.capacity,
                "previous context does not fit the current model budget"
            );
            Ok(())
        })();
        result.map_err(failure)
    }
    pub async fn review_changes(
        &self,
        records: &str,
        id: &str,
        apply: bool,
    ) -> std::result::Result<JsValue, JsValue> {
        use crate::workspace::rewind::plan;
        let _busy = acquire(&self.busy, &self.operations).map_err(failure)?;
        let rows: Vec<Value> =
            serde_json::from_str(records).map_err(|error| failure(error.into()))?;
        if rows.len() > 8 {
            return Err(failure(anyhow::anyhow!("too many rewind records")));
        }
        if !apply && id.is_empty() {
            return to_js(&json!({"text":plan::list(&rows)})).map_err(failure);
        }
        let signal = Reflect::get(&controller(), &"signal".into())
            .map_err(js_error)
            .map_err(failure)?;
        let lease = self
            .workspace
            .fs
            .transaction(if apply { "exclusive" } else { "shared" }, &signal)
            .await
            .map_err(failure)?;
        let result = plan::review(&lease, &rows, id, apply, |_| Ok(())).await;
        let release = lease.release().await;
        let result = result.map_err(failure)?;
        release.map_err(failure)?;
        to_js(&json!(result)).map_err(failure)
    }

    pub async fn rewind_file(
        &self,
        change: &str,
        apply: bool,
    ) -> std::result::Result<String, JsValue> {
        let _busy = acquire(&self.busy, &self.operations).map_err(failure)?;
        let change: crate::workspace::rewind::FileChange =
            serde_json::from_str(change).map_err(|error| failure(error.into()))?;
        let ctl = controller();
        let signal = Reflect::get(&ctl, &"signal".into())
            .map_err(js_error)
            .map_err(failure)?;
        let lease = self
            .workspace
            .fs
            .transaction(if apply { "exclusive" } else { "shared" }, &signal)
            .await
            .map_err(failure)?;
        let result = change.apply(&lease, apply).await;
        let release = lease.release().await;
        let result = result.map_err(failure)?;
        release.map_err(failure)?;
        Ok(result)
    }
    pub fn cancel(&self) {
        self.cancelled.set(true);
        if let Some(controller) = self.controller.borrow().as_ref() {
            abort(controller);
        }
        let _ = self.terminal.event.call1(
            &JsValue::NULL,
            &to_js(&json!({"type":"cancelled"})).unwrap_or(JsValue::NULL),
        );
    }
    pub async fn close(&self) -> std::result::Result<(), JsValue> {
        if !self.operations.closing.replace(true) {
            self.cancel();
        }
        if self.operations.active.get() > 0 {
            let idle = Promise::new(&mut |resolve, _| {
                self.operations.idle.borrow_mut().push(resolve);
            });
            JsFuture::from(idle).await?;
        }
        let mut state = self.state.borrow_mut();
        state.config = BrowserConfig::default();
        state.invoke = None;
        state.plugins = PluginRegistry::default();
        Ok(())
    }
    pub async fn run(
        &self,
        task: &str,
        admission: Option<String>,
    ) -> std::result::Result<JsValue, JsValue> {
        self.run_message(task, "[]", admission).await
    }
    pub async fn reflect(&self, scope: &str) -> std::result::Result<String, JsValue> {
        let _busy = acquire(&self.busy, &self.operations).map_err(failure)?;
        let spec = crate::analysis::AnalysisSpec::reflection(scope).map_err(failure)?;
        let (config, mut transcript) = {
            let state = self.state.borrow();
            (
                state.config.clone(),
                crate::analysis::project(&state.history, &spec.selection).map_err(failure)?,
            )
        };
        let controller = controller();
        self.controller.replace(Some(controller.clone()));
        let result = async {
            let mut usage = TaskUsage::with_policy(&config.resources, &config.model)?;
            crate::analysis::redact(&mut transcript, &[&config.api_key, &config.relay_token]);
            let history = crate::analysis::request(&spec.prompt, &transcript, &json!([]))?;
            let body = config.analysis_body(&history)?;
            let ignore = Closure::wrap(Box::new(|_: JsValue| {}) as Box<dyn FnMut(JsValue)>);
            usage.begin_request()?;
            let response = fetch_config(
                &config,
                &body.to_string(),
                &controller,
                ignore.as_ref().unchecked_ref(),
                false,
            )
            .await?;
            usage.record(&response["usage"], &config.protocol);
            self.terminal
                .event
                .call1(
                    &JsValue::NULL,
                    &to_js(&json!({"type":"resources","data":usage.resources(),
                "usage":usage.snapshot(),"context":null}))?,
                )
                .map_err(js_error)?;
            let mut summary = config.analysis_response_text(response)?;
            for secret in [&config.api_key, &config.relay_token] {
                if !secret.is_empty() {
                    summary = summary.replace(secret, "[redacted]");
                }
            }
            Ok(summary)
        }
        .await;
        self.controller.replace(None);
        result.map_err(failure)
    }
    pub async fn run_message(
        &self,
        task: &str,
        images_json: &str,
        admission: Option<String>,
    ) -> std::result::Result<JsValue, JsValue> {
        self.run_task(task, images_json, "[]", "null", admission)
            .await
    }

    pub async fn run_with_memory(
        &self,
        task: &str,
        images_json: &str,
        notes_json: &str,
    ) -> std::result::Result<JsValue, JsValue> {
        self.run_task(task, images_json, notes_json, "null", None)
            .await
    }

    pub async fn run_verified(
        &self,
        task: &str,
        images_json: &str,
        completion_plan_json: &str,
    ) -> std::result::Result<JsValue, JsValue> {
        self.run_task(task, images_json, "[]", completion_plan_json, None)
            .await
    }
}

impl BrowserAgent {
    async fn run_task(
        &self,
        task: &str,
        images_json: &str,
        notes_json: &str,
        plan_json: &str,
        admission: Option<String>,
    ) -> std::result::Result<JsValue, JsValue> {
        let _busy = acquire(&self.busy, &self.operations).map_err(failure)?;
        let result = self
            .run_inner(task, images_json, notes_json, plan_json, admission)
            .await;
        self.controller.replace(None);
        result.map_err(|error| {
            let state = self.state.borrow();
            let mut text = format!("{error:#}");
            for secret in [&state.config.api_key, &state.config.relay_token] {
                if !secret.is_empty() {
                    text = text.replace(secret, "[redacted]");
                }
            }
            JsValue::from_str(&text)
        })
    }
}

#[wasm_bindgen]
impl BrowserAgent {
    pub async fn upload(
        &self,
        name: &str,
        bytes: &[u8],
        signal: JsValue,
        expected_version: JsValue,
    ) -> std::result::Result<(), JsValue> {
        let _busy = acquire(&self.busy, &self.operations).map_err(failure)?;
        let path = self
            .workspace
            .fs
            .resolve_path(name, false)
            .map_err(failure)?;
        if bytes.len() > self.workspace.limits.file_bytes {
            return Err("file exceeds 8 MiB".into());
        }
        let lease = self
            .workspace
            .fs
            .transaction("exclusive", &signal)
            .await
            .map_err(failure)?;
        let result = if expected_version.is_undefined() {
            lease.write_file(&path, bytes).await
        } else {
            lease
                .write_if_version(&path, bytes, &expected_version)
                .await
        };
        let release = lease.release().await;
        result.and(release).map_err(failure)
    }
    pub async fn list_files(&self, signal: JsValue) -> std::result::Result<JsValue, JsValue> {
        let _read = observe(&self.operations).map_err(failure)?;
        let lease = self
            .workspace
            .fs
            .transaction("shared", &signal)
            .await
            .map_err(failure)?;
        let result: Result<Value> = async {
            let mut stack = vec![PathBuf::new(), PathBuf::from("/tmp")];
            let mut entries = Vec::new();
            while let Some(dir) = stack.pop() {
                for path in lease.read_dir(&dir).await? {
                    ensure!(entries.len() < 10000, "file list exceeds 10000 entries");
                    if let Some(meta) = lease.metadata(&path).await? {
                        if meta.is_dir {
                            stack.push(path.clone());
                        }
                        entries.push(json!({"path":path.to_string_lossy(),"size":meta.len,"directory":meta.is_dir}));
                    }
                }
            }
            entries.sort_by(|a, b| a["path"].as_str().cmp(&b["path"].as_str()));
            Ok(json!(entries))
        }
        .await;
        let release = lease.release().await;
        let value = result.map_err(failure)?;
        release.map_err(failure)?;
        to_js(&value).map_err(failure)
    }
    pub async fn export_zip(
        &self,
        text: &str,
        signal: JsValue,
    ) -> std::result::Result<JsValue, JsValue> {
        let _busy = acquire(&self.busy, &self.operations).map_err(failure)?;
        let request: DownloadRequest = serde_json::from_str(text)
            .map_err(|_| JsValue::from_str("invalid download arguments"))?;
        let lease = self
            .workspace
            .fs
            .transaction("shared", &signal)
            .await
            .map_err(failure)?;
        let workspace = Workspace::new(lease, self.workspace.limits);
        let result = workspace.archive(&request).await;
        let release = workspace.fs.release().await;
        let archive = result.map_err(failure)?;
        release.map_err(failure)?;
        archive_value(&archive).map_err(failure)
    }
}
impl BrowserAgent {}
fn archive_value(archive: &Archive) -> Result<JsValue> {
    let value = Object::new();
    Reflect::set(&value, &"filename".into(), &archive.filename.clone().into()).map_err(js_error)?;
    Reflect::set(
        &value,
        &"bytes".into(),
        &Uint8Array::from(archive.bytes.as_slice()),
    )
    .map_err(js_error)?;
    Ok(value.into())
}
const FILES_READY: &str = "File schemas loaded. Normal approval rules still apply.";

fn files_loaded(history: &[Value]) -> bool {
    history.iter().enumerate().any(|(i, row)| {
        row["role"] == "tool"
            && row["content"] == FILES_READY
            && row["tool_call_id"].is_string()
            && history[..i]
                .iter()
                .rev()
                .find(|r| r["role"] != "tool")
                .is_some_and(|r| {
                    r["role"] == "assistant"
                        && r["tool_calls"].as_array().into_iter().flatten().any(|c| {
                            c["id"] == row["tool_call_id"]
                                && c["function"]["name"] == "runtime_status"
                                && c["function"]["arguments"]
                                    .as_str()
                                    .and_then(|a| serde_json::from_str::<Value>(a).ok())
                                    .is_some_and(|a| {
                                        harness::valid_status_flags(&a, true)
                                            && a["file_tools"] == true
                                    })
                        })
                })
    })
}

fn browser_schemas() -> [Value; 3] {
    let mut schemas = harness::virtual_schemas();
    schemas[0]["function"]["parameters"]["properties"]["file_tools"] = json!({
        "type":"boolean","description":"Set true alone to load list, glob, search, edit, view_image and download. Grants no permissions."
    });
    schemas
}

struct BrowserHost {
    input: Rc<RefCell<LiveInput>>,
    async_question: Option<Function>,
    goal_snapshot: Option<Value>,
    files_loaded: bool,
    repairs: i_context_budget::rejection::Repairs,
    goal_notice: Rc<RefCell<Option<String>>>,
    config: BrowserConfig,
    read_versions: crate::workspace::ReadVersions,
    workspace: Rc<Workspace<OpfsFileSystem>>,
    terminal: WebTerminal,
    cancelled: Rc<Cell<bool>>,
    controller: JsValue,
    download: Function,
    checkpoint: Option<Function>,
    delta_checkpoint: Cell<bool>,
    expanded: bool,
    history_reader: Option<Function>,
    saved: Vec<Value>,
    journal: Option<Value>,
    tool_succeeded: bool,
    run: harness::Run,
    usage: TaskUsage,
    private_context: Option<String>,
    plugins: PluginRegistry,
    invoke: Option<Function>,
    output_archive: Option<Function>,
    file_history: Option<Function>,
    file_turn: Object,
    question: Option<Function>,
    output_batch: Vec<Value>,
    output_bytes: usize,
    output_limit: usize,
    verifier: Option<Verification>,
    criteria: Option<Value>,
    limits: Option<String>,
    audit: bool,
    last_shape: Option<Shape>,
    unsent_context: bool,
    budget_identity: Option<String>,
    last_wire_weight: Option<u64>,
    last_wire_image: Option<(String, u64)>,
}
impl BrowserHost {
    async fn prepare_history_query(&mut self, args: &Value) -> Result<Option<Value>> {
        let Some(reader) = &self.history_reader else {
            return Ok(None);
        };
        let lookup = matches!(args["action"].as_str(), Some("read" | "search" | "list"));
        let promise = reader
            .call1(&JsValue::NULL, &JsValue::from_bool(!lookup))
            .map_err(js_error)?;
        let value = JsFuture::from(Promise::resolve(&promise))
            .await
            .map_err(js_error)?;
        let archive =
            serde_json::from_str(&value.as_string().context("missing archived evidence")?)?;
        ensure!(!self.cancelled(), blockers::Kind::Cancelled);
        let mut history = self.saved.clone();
        let folds = harness::Run::unpack_history(&mut history, self.run.fold_snapshot(), archive)?;
        if lookup {
            let mut query = harness::Run::new();
            query.restore_folds(&history, folds);
            return query.context_history(&history, args).map(Some);
        }
        self.saved = history;
        self.run.restore_folds(&self.saved, folds);
        self.expanded = true;
        self.history_reader = None;
        self.delta_checkpoint.set(false);
        Ok(None)
    }

    fn sync_expanded(&mut self, history: &mut [Value]) -> Result<()> {
        if self.expanded {
            history
                .get_mut(..self.saved.len())
                .context("incomplete working history")?
                .clone_from_slice(&self.saved);
            self.expanded = false;
        }
        Ok(())
    }
}
impl AgentHost for BrowserHost {
    fn goal_mode(&self) -> bool {
        self.goal_snapshot.is_some()
    }
    fn schedule(&self, boundary: Boundary) -> Result<Action> {
        let input = self.input.borrow();
        let has = |kind| {
            input
                .questions
                .iter()
                .any(|q| agent::question::kind(q) == kind)
        };
        Ok(Scheduler {
            cancelled: self.cancelled(),
            goal_changed: input.revised,
            steering: input.pending.iter().any(|row| row.interrupt),
            pending_input: !input.pending.is_empty(),
            decision: has(agent::question::Kind::Decision),
            blocking: has(agent::question::Kind::Blocking),
        }
        .decide(boundary))
    }
    async fn handoff_revised_goal(&mut self, _: &[Value]) -> Result<bool> {
        Ok(self.input.borrow().revised)
    }
    fn question_gate(&self, next_tool: Option<&str>) -> bool {
        super::input::question_gate(
            &self.input.borrow().questions,
            next_tool,
            next_tool.is_some_and(|name| self.plugins.find(name).is_some()),
        )
    }
    async fn settle_input(&mut self) -> Result<bool> {
        let wait = {
            let input = self.input.borrow();
            !input.revised
                && input.pending.is_empty()
                && input
                    .questions
                    .iter()
                    .any(|q| agent::question::kind(q) != agent::question::Kind::Optional)
        };
        if wait {
            let turn = self.input.borrow().turn;
            let pending = Promise::new(&mut |resolve, _| {
                self.input.borrow_mut().wake = Some(resolve);
            });
            self.emit(json!({"type":"await_answers","turn":turn}))?;
            let result = await_with_controller(&pending, &self.controller).await;
            ensure!(!self.cancelled(), blockers::Kind::Cancelled);
            result.map_err(js_error)?;
        }
        let input = self.input.borrow();
        Ok(input.revised || !input.pending.is_empty())
    }
    fn seal_reply(&mut self) -> Result<bool> {
        // Checkpointing yields to JS. Seal the same turn synchronously before publication.
        if self.schedule(Boundary::BeforeFinish)? != Action::Continue {
            return Ok(false);
        }
        let mut input = self.input.borrow_mut();
        input.open = false;
        input.revisable = false;
        Ok(true)
    }
    async fn before_turn(&mut self, history: &mut Vec<Value>) -> Result<()> {
        if self.input.borrow().revised {
            return Ok(());
        }
        if let Some(prompt) = self.goal_notice.take() {
            let objective = prompt
                .strip_prefix("Session goal: ")
                .and_then(|s| s.rsplit_once("\nContinuous goal turn "))
                .context("invalid promoted goal")?
                .0;
            self.goal_snapshot = Some(
                json!({"prompt":prompt,"objective":objective,"tasks":[],"ready_ids":[],"recent_evidence":[],"constraints":[]}),
            );
            history.push(json!({"role":"user","content":prompt}));
        }
        let (turn, pending) = {
            let mut input = self.input.borrow_mut();
            input.open = self.private_context.is_none();
            input.revisable = input.open && self.goal_mode();
            (input.turn, std::mem::take(&mut input.pending))
        };
        let included = pending.len();
        let mut rows = Vec::with_capacity(included);
        for item in pending {
            // Reserve the boundary synchronously, but do not send until the inbox save commits.
            let id = if let Some(receipt) = item.receipt {
                await_with_controller(&receipt, &self.controller)
                    .await
                    .map_err(js_error)?
                    .as_string()
                    .context("live input was not saved; review before resending")?
            } else {
                format!("browser-{turn}-{}", history.len() + rows.len())
            };
            rows.push(json!({"role":"user","content":item.text,"_steering_id":id}));
        }
        if self.input.borrow().revised {
            return Ok(());
        }
        if included > 0 {
            self.input.borrow_mut().awaiting_response = true;
            history.extend(rows);
        }
        let first = self.usage.resources()["requests"] == 0;
        if !first {
            self.checkpoint(history).await?;
        }
        if self.private_context.is_none() && (first || included > 0) {
            self.emit(json!({"type":"live_input","turn":turn,"included":included}))?;
        }
        Ok(())
    }
    async fn complete(&mut self, history: &[Value]) -> Result<Value> {
        let definitions = self.tool_schemas();
        let first = self.usage.resources()["requests"] == 0;
        let (body, folded) = match self.fit_request(history, &definitions) {
            Ok(fit) => fit,
            Err(error) => {
                if error.downcast_ref::<blockers::Kind>() != Some(&blockers::Kind::ContextLimit) {
                    return Err(error);
                }
                self.unsent_context = first;
                if let Some(body) = self.try_summary(history, &definitions, true).await? {
                    self.unsent_context = false;
                    (body, true)
                } else {
                    return Err(error);
                }
            }
        };
        let due = self.config.context_budget.as_ref().is_some_and(|budget| {
            let mut settings = budget
                .compaction
                .resolve(&self.config.protocol, &self.config.model);
            if budget.compaction.enabled.is_none() && budget.auto_summary == Some(true) {
                settings.enabled = true;
            }
            self.run.summary_due(settings)
        });
        let (body, folded) =
            if due && let Some(shorter) = self.try_summary(history, &definitions, false).await? {
                (shorter, true)
            } else {
                (body, folded)
            };
        if (first || folded)
            && let Err(error) = self.persist(history, None).await
        {
            // Failed admission must also roll back the in-memory input before a retry.
            self.unsent_context = first
                && history
                    .last()
                    .is_some_and(|row| row["_i_admission_id"].is_string());
            return Err(error);
        }
        self.run.measure_folds(history, &mut self.usage);
        let result = self.fetch_attempt(&body).await;
        use i_context_budget::rejection::{Detail, Recovery, Rejection};
        let recovery = result.as_ref().err().map_or(Recovery::Stop, |error| {
            Recovery::plan(
                error.downcast_ref::<Detail>().copied(),
                error.downcast_ref::<blockers::Kind>() == Some(&blockers::Kind::ContextLimit),
                self.run.edit_pending(),
                !self.cancelled(),
            )
        });
        // A superseded retry must still roll back the rejected projection before replanning.
        let response = if recovery == Recovery::CompactPending
            && self.schedule(Boundary::BeforeRetry)? == Action::Continue
            && let Some(shorter) = self.try_summary(history, &definitions, true).await?
        {
            self.persist(history, None).await?;
            self.run.measure_folds(history, &mut self.usage);
            self.fetch_attempt(&shorter).await?
        } else if let Some(reason) = recovery.repair()
            && !self.cancelled()
            && self.run.reject_with_detail(reason)
        {
            self.require_current(Boundary::BeforeRetry)?;
            let (repaired, _) = self.fit_request(history, &definitions)?;
            anyhow::ensure!(repaired != body, blockers::Kind::ProviderHttpError);
            self.emit(json!({"type":"tool_result","text":reason.note(Rejection::Transcript)}))?;
            self.fetch_attempt(&repaired).await?
        } else if let Some(reason) = recovery.repair()
            && !self.cancelled()
            && self.repairs.record(reason, &self.run.request_view(history))
        {
            self.require_current(Boundary::BeforeRetry)?;
            let (repaired, _) = self.fit_request(history, &definitions)?;
            anyhow::ensure!(repaired != body, blockers::Kind::ProviderHttpError);
            self.emit(json!({"type":"tool_result","text":reason.note(reason.kind)}))?;
            self.fetch_attempt(&repaired).await?
        } else if recovery == Recovery::Compact && !self.cancelled() {
            self.require_current(Boundary::BeforeRetry)?;
            let shorter = match self.relieve_rejected_context(history, &definitions, &body) {
                Ok(Some(body)) => Some(body),
                Ok(None) => self.try_summary(history, &definitions, true).await?,
                Err(error)
                    if error.downcast_ref::<blockers::Kind>()
                        == Some(&blockers::Kind::ContextLimit) =>
                {
                    self.try_summary(history, &definitions, true).await?
                }
                Err(error) => return Err(error),
            };
            if let Some(shorter) = shorter {
                self.persist(history, None).await?;
                self.emit(json!({"type":"tool_result","text":"Provider rejected the context; retrying once with less history."}))?;
                self.run.measure_folds(history, &mut self.usage);
                self.fetch_attempt(&shorter).await?
            } else {
                result?
            }
        } else {
            result?
        };
        self.usage.record(&response["usage"], &self.config.protocol);
        self.emit(json!({"type":"resources","data":self.usage.resources(),"usage":self.usage.snapshot(),"context":self.run.context}))?;
        let normalized = self
            .config
            .normalize_response_with_tools(response, &definitions)
            .context(blockers::Kind::ProviderInvalidResponse)?;
        let turn = {
            let mut input = self.input.borrow_mut();
            std::mem::take(&mut input.awaiting_response).then_some(input.turn)
        };
        if let Some(turn) = turn {
            self.emit(json!({"type":"live_input","turn":turn,"responded":true}))?;
        }
        self.run.accept_edit();
        Ok(normalized)
    }
    fn budget_baseline(&self) -> Option<Value> {
        let identity = self.budget_identity.as_ref()?;
        let weight = self.last_wire_weight?;
        let reported = self.usage.last_provider_input()?;
        let (items, prefix) = self.last_shape.as_ref()?.complete_prefix()?;
        Some(json!({
            "scope":identity,"items":items,"prefix":prefix,"weight":weight,"reported":reported,
            "image":self.last_wire_image
        }))
    }
    async fn before_tools(&mut self, history: &[Value], pending: usize) -> Result<usize> {
        self.output_limit = self.workspace.limits.output_bytes;
        if let (Some(policy), Some(limits)) =
            (&self.config.context_budget, self.config.context_limits())
        {
            let definitions = self.tool_schemas();
            let body = self.request_body(history, &definitions)?;
            let estimate = request_weight(&body, policy.image_tokens)?;
            let (used, source) =
                self.calibrated_weight(history, &body, policy.image_tokens, estimate);
            self.run.context["estimated_input_tokens"] = json!(used);
            self.run.context["source"] = json!(source);
            self.run.context["state"] = json!(limits.state(used));
            self.run.context["fits"] = json!(used < limits.capacity);
            self.run.context["remaining_estimated_input_tokens"] =
                json!(limits.capacity.saturating_sub(used));
            self.run.context["over_budget_by"] =
                json!(used.saturating_sub(limits.capacity.saturating_sub(1)));
            self.output_limit = self.output_limit.min(
                limits.tool_bytes(
                    used,
                    pending as u64,
                    policy
                        .tool_output_ratio
                        .unwrap_or(i_context_budget::TOOL_RATIO),
                ) as usize,
            );
        }
        self.run.begin_batch(&self.usage);
        let assistant = history
            .last()
            .context("missing assistant tool batch")?
            .clone();
        let calls: Vec<_> = agent::history::tool_calls(&assistant)?
            .iter()
            .map(|call| json!({"id":call["id"],"status":"pending"}))
            .collect();
        let journal = json!({"assistant":assistant,"calls":calls});
        self.persist(&history[..history.len() - 1], Some(&journal))
            .await?;
        self.journal = Some(journal);
        Ok(usize::MAX)
    }
    async fn dispatch(&mut self, call: &Value, slots: usize) -> Result<Value> {
        let authorized = self.authorize(call, slots).await;
        // Revocation may have dismissed an approval while authorize() was waiting.
        if self.input.borrow().interrupted() {
            bail!(agent::RefreshInput);
        }
        let (name, args) = match authorized {
            Ok(value) => value,
            Err(error) => {
                self.run.blockers.tool_error(&error);
                return Ok(self.tool_failure(call, &error));
            }
        };
        let question = name == agent::question::TOOL;
        self.update_journal(
            call,
            if question {
                "waiting_user"
            } else {
                "executing"
            },
            None,
        )
        .await?;
        let independent =
            agent::question::can_run_while_deciding(&name) && self.plugins.find(&name).is_none();
        self.require_current(if independent {
            Boundary::BeforeTool { independent }
        } else {
            Boundary::BeforeEffect
        })?;
        self.emit(agent::lifecycle::Phase::ToolStarted.event())?;
        self.emit(json!({"type":"harness_tool","id":call["id"],"kind":HarnessEvent::ToolStarted}))?;
        let executed = self.execute(&name, &args).await;
        let _ = self.emit(agent::lifecycle::Phase::ToolCompleted.event());
        self.tool_succeeded = executed.is_ok();
        let mut result = match executed {
            Ok(result) => result,
            // Leave the executing journal intact instead of asking the model to try again.
            Err(error) if error.is::<UnknownEffect>() => return Err(error),
            Err(error) => {
                self.run.blockers.tool_error(&error);
                self.tool_failure(call, &error)
            }
        };
        let diff = result
            .as_object_mut()
            .and_then(|object| object.remove("_i_diff"))
            .filter(|_| matches!(name.as_str(), "write" | "edit"))
            .unwrap_or_default();
        let display = agent::tool_display(result["output"].as_str().unwrap_or_default(), diff);
        self.run.finish_output(
            &name,
            &args.to_string(),
            &mut result,
            self.output_limit,
            |run, text| {
                if self.output_archive.is_none() || self.output_batch.len() >= 64 {
                    return None;
                }
                let bytes = text.floor_char_boundary(
                    text.len()
                        .min((8 * 1024 * 1024usize).saturating_sub(self.output_bytes)),
                );
                if bytes == 0 {
                    return None;
                }
                let id = run.session_output_id();
                self.output_batch.push(
                    json!({"id":id,"tool":name,"text":&text[..bytes],"original_bytes":text.len()}),
                );
                self.output_bytes += bytes;
                Some((id, bytes))
            },
        )?;
        result["_i_tool_display"] = display;
        if self.tool_succeeded {
            // A plugin can return arbitrary fields, but cannot certify its own progress.
            result["_i_goal_receipt"] = json!(if question && self.input.borrow().revised {
                ToolReceipt::Blocked
            } else if name == "update_goal" {
                ToolReceipt::Staged
            } else {
                ToolReceipt::Done
            });
        }
        Ok(result)
    }
    async fn after_dispatch(
        &mut self,
        _: &[Value],
        call: &Value,
        result: &Value,
        superseded: bool,
    ) -> Result<()> {
        let succeeded = std::mem::take(&mut self.tool_succeeded);
        let kind = if superseded {
            HarnessEvent::ToolSkipped
        } else if succeeded {
            HarnessEvent::ToolFinished
        } else if self.cancelled() {
            HarnessEvent::ToolCancelled
        } else {
            HarnessEvent::ToolFailed
        };
        // The terminal event and result must be in the same journal checkpoint.
        self.emit(json!({"type":"harness_tool","id":call["id"],"kind":kind}))?;
        self.update_journal(call, "finished", Some(result)).await
    }
    async fn checkpoint(&mut self, history: &mut Vec<Value>) -> Result<()> {
        self.sync_expanded(history)?;
        agent::history::checked_history(json!(history))?;
        if !self.output_batch.is_empty() {
            let entries = std::mem::take(&mut self.output_batch);
            self.output_bytes = 0;
            let result = self
                .archive_call(&json!({"action":"commit","entries":entries}))
                .await;
            let warning = match result {
                Ok(value) if value["near_limit"] == true => Some(
                    "Tool output archive reached 80% of its session quota. Consider starting a new session.",
                ),
                Err(_) => Some(
                    "Tool output archive could not be saved; current-task pages may still be available.",
                ),
                _ => None,
            };
            if let Some(text) = warning {
                self.emit(json!({"type":"tool_result","text":text}))?;
            }
        }
        self.persist(history, None).await?;
        self.journal = None;
        Ok(())
    }
    async fn finish(&mut self, _: &[Value]) -> Result<()> {
        Ok(())
    }
    fn verifies_completion(&self) -> bool {
        self.verifier.is_some()
    }
    async fn verify_completion(&mut self) -> Result<agent::CompletionCheck> {
        let result = self
            .verifier
            .as_mut()
            .context("missing completion plan")?
            .check(&self.workspace.fs)
            .await?;
        let passed = matches!(result, agent::CompletionCheck::Pass);
        if !passed {
            self.run.blockers.host(blockers::Kind::VerificationFailed);
        }
        self.emit(json!({"type":"verification","passed":passed}))?;
        Ok(result)
    }
    fn emit(&mut self, event: Value) -> Result<()> {
        self.terminal
            .event
            .call1(&JsValue::NULL, &to_js(&event)?)
            .map_err(js_error)?;
        Ok(())
    }
    fn cancelled(&self) -> bool {
        self.cancelled.get()
    }
}
impl BrowserHost {
    fn require_current(&self, boundary: Boundary) -> Result<()> {
        match self.schedule(boundary)? {
            Action::Continue => Ok(()),
            Action::Cancel => bail!(blockers::Kind::Cancelled),
            Action::Refresh | Action::Revise | Action::Wait => bail!(agent::RefreshInput),
        }
    }
    fn tool_schemas(&self) -> Vec<Value> {
        let mut schemas = self.plugins.schemas();
        schemas.extend(browser_schemas());
        if self.goal_mode() {
            schemas.extend(i_protocol::goal_tools::tool_schemas());
        }
        if self.question.is_some() {
            schemas.push(agent::question::schema());
        }
        if self.async_question.is_some() {
            schemas.push(agent::question::async_schema());
        }
        if self.config.report_blockers {
            schemas.push(blockers::schema());
        }
        schemas
    }
    fn tool_failure(&self, call: &Value, error: &anyhow::Error) -> Value {
        let schemas = self.tool_schemas();
        let f = &call["function"];
        let mut result = agent::tool_failure(
            error,
            f["name"].as_str().unwrap_or(""),
            f["arguments"].as_str().unwrap_or(""),
            schemas.iter(),
        );
        let blocked = self.cancelled()
            || matches!(
                blockers::terminal(error),
                blockers::Kind::ApprovalDenied
                    | blockers::Kind::PolicyDenied
                    | blockers::Kind::Cancelled
            );
        result["_i_goal_receipt"] = json!(if blocked {
            ToolReceipt::Blocked
        } else {
            ToolReceipt::Failed
        });
        result
    }
    async fn authorize(&mut self, call: &Value, slots: usize) -> Result<(String, Value)> {
        let name = field(&call["function"], "name")?.to_string();
        let args: Value = serde_json::from_str(field(&call["function"], "arguments")?)?;
        ensure!(
            !self.config.tool_policy.denies(&name, &args),
            blockers::Kind::PolicyDenied
        );
        let schemas = self.tool_schemas();
        self.run.preflight(&name, &args, schemas.iter())?;
        let mut mandatory = self.config.tool_policy.requires_confirmation(&name, &args);
        if name == agent::question::ASYNC_TOOL {
            ensure!(
                self.async_question.is_some() && self.plugins.find(&name).is_none(),
                "asynchronous question channel unavailable"
            );
            ensure!(
                !self.config.tool_policy.denies(agent::question::TOOL, &args),
                blockers::Kind::PolicyDenied
            );
            mandatory |= self
                .config
                .tool_policy
                .requires_confirmation(agent::question::TOOL, &args);
        }
        if name == harness::OUTPUT_PAGE_TOOL && args.get("ranges").is_some() {
            for row in harness::ranges(&args)? {
                ensure!(
                    !self.config.tool_policy.denies(&name, row),
                    blockers::Kind::PolicyDenied
                );
                mandatory |= self.config.tool_policy.requires_confirmation(&name, row);
            }
        }
        if name == "context_history" {
            for op in harness::changes(&args)? {
                ensure!(
                    !self.config.tool_policy.denies(&name, op),
                    blockers::Kind::PolicyDenied
                );
                mandatory |= self.config.tool_policy.requires_confirmation(&name, op);
            }
        }
        if matches!(name.as_str(), "get_goal" | "update_goal") {
            ensure!(
                self.goal_mode() && self.plugins.find(&name).is_none(),
                "goal tool unavailable or shadowed"
            );
        }
        if self.plugins.find(&name).is_some() {
            self.plugins.validate_call(&name, &args)?;
            self.update_journal(call, "waiting_approval", None).await?;
            ensure!(
                self.approve(&format!("PLUGIN {name}\n{args}"), mandatory)
                    .await?,
                blockers::Kind::ApprovalDenied
            );
        } else {
            ensure!(
                matches!(name.as_str(), "get_goal" | "update_goal")
                    || harness::is_query(&name)
                    || name == agent::question::TOOL && self.question.is_some()
                    || name == agent::question::ASYNC_TOOL && self.async_question.is_some()
                    || matches!(
                        name.as_str(),
                        "read"
                            | "write"
                            | "edit"
                            | "view_image"
                            | "list"
                            | "glob"
                            | "search"
                            | "download"
                    ),
                "unsupported tool in browser: {name}"
            );
            if mandatory || matches!(name.as_str(), "write" | "edit") {
                self.update_journal(call, "waiting_approval", None).await?;
                ensure!(
                    self.approve(&format!("TOOL {name}\n{args}"), mandatory)
                        .await?,
                    blockers::Kind::ApprovalDenied
                );
            }
        }
        ensure!(!self.cancelled(), "cancelled");
        ensure!(
            name != "view_image" || slots > 0,
            "at most 8 images per tool batch"
        );
        Ok((name, args))
    }
    async fn execute(&mut self, name: &str, args: &Value) -> Result<Value> {
        if matches!(name, "get_goal" | "update_goal") {
            let snapshot = self.goal_snapshot.as_ref().context("goal unavailable")?;
            if name == "get_goal" {
                ensure!(args == &json!({}), "no arguments expected");
                return Ok(json!({"output":snapshot.to_string()}));
            }
            let update: i_protocol::goal_tools::Update = serde_json::from_value(args.clone())?;
            update.merge(&serde_json::from_value(snapshot["tasks"].clone())?, 0)?;
            return Ok(json!({"output":i_protocol::goal_input::STAGED}));
        }
        if name == agent::question::ASYNC_TOOL {
            let handler = self
                .async_question
                .as_ref()
                .context("no asynchronous question channel")?;
            let mut spec = agent::question::validate_async(args)?;
            let id = {
                let mut input = self.input.borrow_mut();
                ensure!(
                    input.open && input.questions.len() < 3,
                    "await existing questions first"
                );
                input.sequence = input
                    .sequence
                    .checked_add(1)
                    .context("question id exhausted")?;
                let id = format!("web-{}-{}", input.turn, input.sequence);
                spec["turn"] = json!(input.turn);
                spec["id"] = json!(id);
                id
            };
            let accepted = handler
                .call1(&JsValue::NULL, &to_js(&spec)?)
                .map_err(js_error)?;
            ensure!(accepted.as_bool() == Some(true), "question not accepted");
            self.input.borrow_mut().questions.push(spec);
            let ack = json!({"accepted":true,"question_id":id,"status":"pending"});
            return Ok(json!({"output":ack.to_string()}));
        }
        if name == agent::question::TOOL {
            let spec = agent::question::validate(args)?;
            self.emit(agent::lifecycle::Phase::QuestionRequested.event())?;
            let handler = self
                .question
                .as_ref()
                .context("no interactive question channel")?;
            let pending = handler
                .call1(&JsValue::NULL, &to_js(&spec)?)
                .map_err(js_error)?;
            let response = await_with_controller(&pending, &self.controller)
                .await
                .map_err(js_error)?;
            ensure!(!self.cancelled(), "cancelled");
            if self.input.borrow().revised {
                return Ok(json!({"output":"INTERRUPTED: Goal revised before an answer arrived."}));
            }
            let answer =
                agent::question::answer(&spec, &crate::platform::wasm::from_js(&response)?)?;
            return Ok(json!({"output":answer.to_string()}));
        }
        if harness::is_query(name) {
            ensure!(args.is_object(), "tool arguments must be an object");
            let value = if name == blockers::TOOL {
                ensure!(
                    self.config.report_blockers,
                    "model blocker reporting is disabled"
                );
                self.run.blockers.model_report(args)?
            } else if name == "runtime_status" && args == &json!({"meter":true}) {
                self.run.meter(&self.saved, &self.usage)
            } else if name == "runtime_status" {
                ensure!(
                    harness::valid_status_flags(args, true),
                    "runtime_status expects no arguments, meter:true or file_tools:true"
                );
                if args["file_tools"] == true {
                    self.files_loaded = true;
                    return Ok(json!({"output":FILES_READY}));
                }
                self.run.runtime_status(
                    &self.usage,
                    json!({"runtime":"browser-wasm","os":null,"shell":null,"file_scope":"browser workspace",
                        "native_processes":false}),
                )
            } else if name == "context_history" {
                if args["action"] == "outputs" {
                    ensure!(
                        args.as_object()
                            .unwrap()
                            .keys()
                            .all(|key| matches!(key.as_str(), "action" | "start")),
                        "expected action and optional start"
                    );
                    self.archive_call(args).await?
                } else if args["action"] == "search_outputs" {
                    let found = match self.run.search_output(args)? {
                        Some(found) => found,
                        None => self.archive_call(args).await?,
                    };
                    ensure!(!found.is_null(), "output archive entry not found");
                    found
                } else {
                    let lookup = self.prepare_history_query(args).await?;
                    let backup = self.run.projection_backup(args);
                    let mut result = match lookup {
                        Some(value) => value,
                        None => self.run.context_history(&self.saved, args)?,
                    };
                    if args["action"] == "read" {
                        let offset = usize::try_from(args["offset"].as_u64().unwrap_or(0))?;
                        let output =
                            harness::Run::page_within_budget(result, offset, self.output_limit)?;
                        return Ok(json!({"output":output}));
                    }
                    if let Some(backup) = backup
                        && let (Some(policy), Some(limits)) =
                            (&self.config.context_budget, self.config.context_limits())
                    {
                        let definitions = self.tool_schemas();
                        let weight =
                            self.request_body(&self.saved, &definitions)
                                .and_then(|body| {
                                    let raw = request_weight(&body, policy.image_tokens)?;
                                    Ok(self
                                        .calibrated_weight(
                                            &self.saved,
                                            &body,
                                            policy.image_tokens,
                                            raw,
                                        )
                                        .0)
                                });
                        if !weight.as_ref().is_ok_and(|used| *used < limits.capacity) {
                            self.run.rollback(backup);
                            anyhow::bail!(
                                "change does not fit the active context; fold other evidence first"
                            );
                        }
                        if args["action"] == "batch" {
                            result["estimated_input_tokens"] = json!(weight?);
                        }
                    }
                    result
                }
            } else {
                let mut rows = Vec::new();
                for args in harness::ranges(args)? {
                    let (id, offset, limit) = harness::Run::page_parameters(args)?;
                    let page = if self.output_archive.is_some() {
                        self.archive_call(
                        &json!({"action":"page","id":id,"offset":offset,"limit":limit,"tail":args["tail"]==true}),
                    )
                    .await?
                    } else {
                        Value::Null
                    };
                    let page = if page.is_null() {
                        self.run.page(args)?
                    } else {
                        page
                    };
                    rows.push(page);
                }
                return harness::pages(rows, args, self.output_limit);
            };
            return Ok(json!({"output":value.to_string()}));
        }
        if self.plugins.find(name).is_some() {
            let invoke = self
                .invoke
                .as_ref()
                .context("plugin invocation is unavailable")?;
            let result = invoke
                .call2(&JsValue::NULL, &name.into(), &args.to_string().into())
                .map_err(js_error)?;
            return crate::platform::wasm::from_js(
                &JsFuture::from(Promise::resolve(&result))
                    .await
                    .map_err(|error| {
                        if Reflect::get(&error, &"effectUnknown".into())
                            .ok()
                            .and_then(|v| v.as_bool())
                            == Some(true)
                        {
                            js_error(error).context(UnknownEffect)
                        } else {
                            js_error(error)
                        }
                    })?,
            );
        }
        let mode = if matches!(name, "write" | "edit") {
            "exclusive"
        } else {
            "shared"
        };
        let signal = Reflect::get(&self.controller, &"signal".into()).map_err(js_error)?;
        let lease = self.workspace.fs.transaction(mode, &signal).await?;
        let mut workspace = Workspace::new(lease, self.workspace.limits);
        workspace.read_versions = self.read_versions.clone();
        let result: Result<Value> = async {
            if name == "download" {
                let request: DownloadRequest = serde_json::from_value(args.clone())?;
                let archive = workspace.archive(&request).await?;
                self.download.call1(&JsValue::NULL, &archive_value(&archive)?).map_err(js_error)?;
                Ok(json!({"output":format!("ZIP ready: {} ({} entries). Use the download link to save it.",archive.filename,archive.entries)}))
            } else if let Some(file_history)=&self.file_history{
                let file_turn=&self.file_turn;
                workspace.execute_recorded(name,args,Some(|change|async move {
                    let pending=file_history.call2(&JsValue::NULL,&to_js(&json!(change))?,file_turn).map_err(js_error)?;
                    JsFuture::from(Promise::resolve(&pending)).await.map_err(js_error)?;
                    Ok(())
                })).await
            } else { WorkspaceTools.execute(&workspace, name, args).await }
        }.await;
        let release = workspace.fs.release().await;
        let result = result?;
        if mode == "exclusive" {
            release.context(UnknownEffect)?;
        } else {
            release?;
        }
        Ok(result)
    }
}
