use super::{
    approval, brand, codex_usage, console_sessions, console_tools,
    console_ui::{Input, PickerKind, ProgramStatus, Ui},
    image_markers::{self, Marker},
    option,
    paths::AppPaths,
    state, statusline, steering,
};
use anyhow::{Context, Result, ensure};
use command_group::{CommandGroup, GroupChild};
use serde_json::{Value, json};
use std::{
    cell::RefCell,
    collections::VecDeque,
    env, fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use i_services::without;
mod launch;
use launch::{manifest, validate_args};

mod timing;
use timing::{TurnTiming, elapsed_label, idle_labels, remember_turn};

use i_services::terminal as background;
mod commands;
pub(crate) mod goal;
mod process;
#[cfg(test)]
use process::task_command;
#[cfg(test)]
pub(crate) use process::{RunSignals, ToolClock, relay};
use process::{Running, start};

use i_session::dialogue::question_response;

#[test]
fn runtime_reply_handles_choices_and_literal_text() {
    let spec = json!({"options":["甲","乙","丙"]});
    assert_eq!(
        question_response(&spec, "b：补充"),
        Some(json!({"choice":1,"text":"补充"}))
    );
    assert_eq!(
        question_response(&spec, "/answer B"),
        Some(json!({"text":"B"}))
    );
    assert_eq!(question_response(&spec, "3"), Some(json!({"choice":2})));
    assert_eq!(
        question_response(&spec, "换个方案"),
        Some(json!({"text":"换个方案"}))
    );
    assert_eq!(question_response(&spec, "/approve"), None);
}

mod drafts;
use drafts::*;

fn valid_session_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-_".contains(&c))
}
fn named_session(store: &Path, name: &str) -> Result<PathBuf> {
    ensure!(valid_session_name(name), "invalid session name");
    state::inside(store, &Path::new("sessions").join(format!("{name}.json")))
}
fn new_session(store: &Path) -> Result<PathBuf> {
    named_session(store, &format!("console-{}", uuid::Uuid::new_v4().simple()))
}
fn report_local(ui: &mut Ui, child: &mut Command) -> Result<()> {
    match child.stdin(Stdio::null()).output() {
        Ok(output) => {
            if !output.stdout.is_empty() {
                ui.note(&String::from_utf8_lossy(&output.stdout))?;
            }
            if !output.status.success() {
                ui.note(&format!(
                    "[local command failed: {}]",
                    String::from_utf8_lossy(&output.stderr).trim()
                ))?;
            }
        }
        Err(error) => ui.note(&format!("[could not start local command: {error}]"))?,
    }
    Ok(())
}
fn reflection_args(text: &str) -> Result<Option<Vec<String>>> {
    let words: Vec<_> = text.split_whitespace().collect();
    if words.first().copied() != Some("/reflect") {
        return Ok(None);
    }
    ensure!(
        !text.contains(['\n', '\r']),
        "usage: /reflect [all|user|assistant]"
    );
    let role = match words.as_slice() {
        ["/reflect"] | ["/reflect", "all"] => None,
        ["/reflect", role @ ("user" | "assistant")] => Some(*role),
        _ => anyhow::bail!("usage: /reflect [all|user|assistant]"),
    };
    let mut args = vec!["--analyze".into(), "reflection".into()];
    if let Some(role) = role {
        args.extend(["--analysis-role".into(), role.into()]);
    }
    Ok(Some(args))
}
#[cfg(unix)]
fn share_requires_ask(access: Option<crate::share::Access>) -> bool {
    use crate::share::Access;
    matches!(access, Some(Access::Submit | Access::Control))
}

fn reflection_when_idle(text: &str, busy: bool) -> Result<Option<Vec<String>>> {
    let args = reflection_args(text)?;
    ensure!(
        args.is_none() || !busy,
        "reflection requires an idle console with no pending approvals or queued work"
    );
    Ok(args)
}
fn show_connection_message(
    ui: &mut Ui,
    menu: &super::connections::Menu,
    paths: &AppPaths,
    backend: &[String],
    message: &str,
) -> io::Result<()> {
    if ui.is_interactive()
        && let Some(picker) = menu.picker(paths, backend)
    {
        ui.choice_note(&picker.heading)?;
        ui.open_picker(PickerKind::Connection, picker.options, picker.selected)
    } else if menu.awaits_choice() {
        ui.choice_note(message)
    } else {
        ui.note(message)
    }
}

pub fn run(args: &[String]) -> Result<i32> {
    if args.iter().any(|arg| arg == "--help") {
        eprintln!(
            "lninl / i console: i-plugins console [--bin PATH] [--task TEXT] [--no-logo] [--no-statusline] [--ask] [--allow-unsandboxed-shell | --allow-all] [i options]\n/new starts a new conversation; /resume [NAME] lists or resumes workspace sessions; /approval ask|auto switches policy; Esc twice stops the current task; /exit finishes; Ctrl-C exits."
        );
        return Ok(0);
    }
    validate_args(args)?;
    let sibling = env::current_exe()?
        .parent()
        .unwrap()
        .join(format!("i{}", env::consts::EXE_SUFFIX));
    // A custom task runner may interpret validation arguments as a real task.
    let validator = if i_services::bundled_host() {
        env::current_exe()?.to_string_lossy().into_owned()
    } else if sibling.is_file() {
        sibling.to_string_lossy().into_owned()
    } else {
        "i".into()
    };
    let binary = option(args, "--bin").unwrap_or_else(|| validator.clone());
    let paths = AppPaths::desktop()?;
    let mut backend = without(&without(args, "--bin"), "--task");
    ensure!(
        option(&backend, "--use-memory").is_none(),
        "Use /memory in the console or --use-memory on a single CLI task"
    );
    ensure!(
        !backend
            .iter()
            .any(|arg| arg.split('=').next() == Some("--private-turn")),
        "--private-turn is a single-task CLI option, not a console-wide setting"
    );
    let auto = |arg: &str| matches!(arg, "--yolo" | "--dangerously-skip-permissions");
    let initial_mode = if backend.iter().any(|arg| arg == "--ask") {
        "ask"
    } else {
        "auto"
    };
    let statusline_enabled = !backend.iter().any(|arg| arg == "--no-statusline");
    backend.retain(|arg| {
        !matches!(arg.as_str(), "--no-logo" | "--no-statusline" | "--ask") && !auto(arg)
    });
    let default = paths.config_dir.join("config.json");
    if option(&backend, "--config").is_none() && default.try_exists()? {
        backend.extend(["--config".into(), default.to_string_lossy().into_owned()]);
    }
    let root = option(&backend, "-C")
        .or_else(|| option(&backend, "--dir"))
        .unwrap_or_else(|| ".".into());
    let workspace = dunce::canonicalize(&root)?;
    let (_, store) = paths.workspace(&workspace, None)?;
    let sessions = state::inside(&store, Path::new("sessions"))?;
    let mut current_session = PathBuf::from(option(&backend, "--session").unwrap_or_default());
    if current_session.as_os_str().is_empty() {
        current_session = match option(&backend, "--session-name") {
            Some(name) => named_session(&store, &name)?,
            None => new_session(&store)?,
        };
        backend = without(&backend, "--session-name");
        backend.extend([
            "--session".into(),
            current_session.to_string_lossy().into_owned(),
        ]);
    }
    fs::create_dir_all(&paths.runtime_dir)?;
    let directory = tempfile::tempdir_in(&paths.runtime_dir)?;
    let inbox = directory.path().join("inbox.json");
    let mode = directory.path().join("approval-mode.json");
    approval::set_mode(&mode, initial_mode)?;
    let path = directory.path().join("plugins.json");
    let plugin_source = backend.clone();
    let (initial, external) = manifest(&plugin_source, &inbox, &mode, &paths)?;
    if external {
        launch::replace_plugins(&validator, &path, initial, false)?;
    } else {
        fs::write(&path, serde_json::to_vec(&initial)?)?;
    }
    backend = without(&backend, "--plugins");
    backend.extend(["--plugins".into(), path.to_string_lossy().into_owned()]);
    let cancelled = Arc::new(AtomicBool::new(false));
    let signal = cancelled.clone();
    ctrlc::set_handler(move || signal.store(true, Ordering::Release))?;
    let mut ui = Ui::new()?;
    ui.set_workspace(&workspace);
    if !args.iter().any(|arg| arg == "--no-logo") {
        ui.note(&brand::banner())?;
    }
    ui.note(&format!("[session: {}]", current_session.display()))?;
    ui.session_title(console_sessions::explicit_title(&store, &current_session))?;
    ui.refresh_program_title(false)?;
    let layout = RefCell::new(match statusline::Layout::load(&paths.config_dir) {
        Ok(layout) => layout,
        Err(error) => {
            ui.note(&format!("[statusline config ignored: {error:#}]"))?;
            statusline::Layout::default()
        }
    });
    let restore_input_history = |ui: &mut Ui, session: &Path| -> Result<()> {
        if ui.is_interactive() {
            match console_sessions::input_history(session, &workspace) {
                Ok(history) => ui.replace_input_history(history),
                Err(error) => {
                    ui.replace_input_history(Vec::new());
                    ui.note(&format!("[input history unavailable: {error:#}]"))?;
                }
            }
        }
        Ok(())
    };
    let last_slots = RefCell::new(Vec::<statusline::Slot>::new());
    let last_context = RefCell::new(None::<statusline::ContextMeter>);
    let last_resources = RefCell::new(None::<statusline::Resources>);
    let quota = RefCell::new(Vec::<codex_usage::Window>::new());
    struct QuotaJob {
        handle: thread::JoinHandle<Result<Vec<codex_usage::Window>>>,
        manual: bool,
        stale: bool,
    }
    let start_quota = |args: &[String], manual| -> std::io::Result<QuotaJob> {
        let paths = paths.clone();
        let args = args.to_owned();
        let handle = thread::Builder::new().spawn(move || {
            use super::connections::active_chatgpt_email;
            let email = active_chatgpt_email(&paths, &args)
                .context("a managed i ChatGPT login with a matching email is required")?;
            let windows = codex_usage::read(&email)?;
            ensure!(
                active_chatgpt_email(&paths, &args)
                    .is_ok_and(|current| current.eq_ignore_ascii_case(&email)),
                "the i ChatGPT account changed while loading usage"
            );
            Ok(windows)
        })?;
        Ok(QuotaJob {
            handle,
            manual,
            stale: false,
        })
    };
    let mut quota_job: Option<QuotaJob> = None;
    let mut quota_due = false;
    let refresh_footer = |ui: &mut Ui, backend: &[String], session: &Path| -> Result<()> {
        if statusline_enabled && ui.is_interactive() {
            let (model, effort, connection_plugin) =
                super::model_settings::selection(&paths, backend).unwrap_or_default();
            ui.footer(statusline::parts(
                &json!({
                    "model": model,
                    "effort": effort,
                    "project": workspace.file_name().and_then(|name|name.to_str()),
                    "session": console_sessions::title(&store, session),
                    "approval": approval::mode(&mode)?,
                    "slots": &*last_slots.borrow(),
                    "context": &*last_context.borrow(),
                    "resources": &*last_resources.borrow(),
                    "show_provider_stats": connection_plugin,
                    "codex_usage": &*quota.borrow(),
                }),
                &layout.borrow().bottom,
            ))?;
        }
        Ok(())
    };
    let mut followups: VecDeque<Task> =
        option(args, "--task").into_iter().map(Task::from).collect();
    let mut held = VecDeque::new();
    // Declared after TempDir so process cleanup always precedes directory deletion.
    let mut running: Option<Running> = None;
    let mut goal_running = false;
    let mut goal_label = String::new();
    let mut terminals = background::Terminals::default();
    let mut connections = super::connections::Menu::default();
    if ui.is_interactive() && followups.is_empty() {
        connections.maintain(&paths, &backend);
    }
    let mut resume_choices: Vec<String> = Vec::new();
    let mut memory_choices: Vec<String> = Vec::new();
    let mut memory_draft = MemoryDraft::default();
    let mut rewind_preview: Option<(PathBuf, String)> = None;
    let mut session_elapsed = console_sessions::elapsed(&store, &current_session);
    let mut last_turn: Option<TurnTiming> = None;
    let approval = Arc::new(AtomicBool::new(false));
    let (mut eof, mut exiting, mut status) = (false, false, 0);
    ui.note("Type a task; Ctrl-V attaches a clipboard image. /new starts fresh; /resume lists saved conversations.\nEsc twice within 2s stops the current task or exits when idle. While busy: plain text or /steer TEXT steers, /queue TEXT follows up.\nApprovals: y/n or /approve /deny ONLY when prompted. /approval ask|auto switches policy; /exit finishes; Ctrl-C exits.")?;
    ui.note(&format!(
        "[mode: {initial_mode}; auto may allow actions without asking; shell is NOT sandboxed]"
    ))?;
    let allow_all = backend.iter().any(|arg| arg == "--allow-all");
    // Never trust a client-supplied origin or persist an approval across restarts.
    #[cfg(unix)]
    let mut local_tickets = std::collections::HashSet::new();
    let shell_opt_in = allow_all || backend.iter().any(|arg| arg == "--allow-unsandboxed-shell");
    if allow_all {
        ui.note("[--allow-all: auto pre-approves local tools (including unsandboxed Shell) and paired Share Control tasks. Denials, shared sandbox and interrupted-batch checks still apply. /approval ask restores prompts.]")?;
    } else if shell_opt_in {
        ui.note("[unsandboxed Shell can run without a prompt in auto mode; explicit policy still applies]")?;
    }
    restore_input_history(&mut ui, &current_session)?;
    refresh_footer(&mut ui, &backend, &current_session)?;
    #[cfg(unix)]
    let mut shared = {
        use super::share::{console, local::LocalClient};
        if ui.is_interactive()
            && followups.is_empty()
            && let Some(path) = console::directory(&store, &current_session)
            && let Ok(client) = LocalClient::discover(&path)
            && client.request(super::share::Request::Status).is_ok()
        {
            console::attach(client, &mut ui, &current_session, &workspace, &cancelled)?;
            return Ok(0);
        }
        console::bind(&mut ui, &store, &current_session)?
    };
    #[cfg(unix)]
    let mut bridge = super::share::commands::Bridge::default();
    #[cfg(unix)]
    if let Some(host) = &shared {
        host.state()?
            .attach_history(current_session.clone(), workspace.clone());
        if super::share::commands::background() {
            host.state()?.install_jobs(Box::new(background::Detached {
                workspace: workspace.clone(),
                jobs: Default::default(),
            }));
        }
    }
    loop {
        #[cfg(unix)]
        if let Some(host) = &shared {
            let notice = {
                let mut state = host.state()?;
                state.set_goal_running(goal_running && running.is_some());
                state.goal_notice()
            };
            if let Some(notice) = notice {
                ui.note(&notice)?;
            }
        }
        for event in terminals.poll()? {
            ui.note(&event)?;
        }
        if let Some(task) = &mut running
            && let Some(args) = task
                .signals
                .terminal
                .lock()
                .unwrap()
                .take_if(|args| exiting || !terminals.model_waiting(args))
            && let Some(stdin) = task.child.inner().stdin.as_mut()
        {
            let reply = if task.draft.as_ref().is_some_and(|t| t.terminal) && !exiting {
                terminals
                    .model_request(&workspace, &args)
                    .unwrap_or_else(|e| format!("ERROR: {e}"))
            } else {
                "ERROR: terminal not enabled for this task".into()
            };
            if let Err(error) = writeln!(stdin, "{}", serde_json::to_string(&reply)?) {
                ui.note(&format!(
                    "[terminal result unavailable: {error}; check /bg before retrying]"
                ))?;
            }
        }
        if let Some(task) = &running {
            task.show_tools(&mut ui)?;
        }
        ui.drain()?;
        #[cfg(unix)]
        if let Some(notice) = bridge.next_notice() {
            ui.note(&notice)?;
        }
        #[cfg(unix)]
        if let Some(notice) = bridge.exit_notice() {
            approval::set_mode(&mode, &approval::mode(&mode)?)?;
            bridge.stop();
            if let Some(host) = &shared {
                host.state()?.foreground_share(None);
            }
            ui.note(notice)?;
        }
        #[cfg(unix)]
        if let Some(host) = &shared
            && (super::share::commands::background()
                || bridge.access() == Some(crate::share::Access::Control))
        {
            let mut state = host.state()?;
            if super::share::commands::background()
                && state.idle_expired(running.is_some(), !followups.is_empty())
            {
                break;
            }
            if approval.load(Ordering::Acquire)
                && let Some(task) = running.as_mut()
                && task.draft.as_ref().is_some_and(Task::requires_share_gate)
            {
                let description = if state.can_offer_approval() {
                    task.signals.gate.lock().unwrap().take()
                } else {
                    None
                };
                if let Some(allow) = state.approval(description) {
                    approval.store(false, Ordering::Release);
                    if let Some(input) = task.child.inner().stdin.as_mut() {
                        input.write_all(if allow { b"y\n" } else { b"n\n" })?;
                        input.flush()?;
                    }
                    if !allow {
                        state.emit(crate::share::HostEvent::Notice {
                            notice: "Approval denied or expired.".into(),
                        })?;
                    }
                }
            }
        }
        #[cfg(unix)]
        if let Some(host) = &shared
            && !exiting
            && !eof
            && (running.is_some() || followups.is_empty())
        {
            if running.is_some() {
                for input in host.session().deliver_steering(&inbox)? {
                    ui.note(&format!("[shared queue] {}", input.text))?;
                }
            } else if let Some(input) = host.session().claim_followup()? {
                ui.note(&format!("[shared queue] {}", input.text))?;
                let mut task = if let Some(data) = input.png {
                    use base64::Engine;
                    let png = base64::engine::general_purpose::STANDARD.decode(data)?;
                    image_task(input.text, vec![png], vec![], &backend)?
                } else {
                    input.text.into()
                };
                task.submission = Some(input.id);
                task.local_ticket = local_tickets.remove(&input.id);
                task.model = input.model;
                followups.push_back(task);
            }
        }
        if quota_job
            .as_ref()
            .is_some_and(|job| job.handle.is_finished())
        {
            let QuotaJob {
                handle,
                manual,
                stale,
            } = quota_job.take().expect("finished quota job");
            let result = handle
                .join()
                .unwrap_or_else(|_| Err(anyhow::anyhow!("usage lookup stopped")));
            if !stale {
                match result {
                    Ok(windows) => {
                        if manual {
                            ui.note(&codex_usage::details(&windows))?;
                        }
                        quota.replace(windows);
                    }
                    Err(error) => {
                        quota.borrow_mut().clear();
                        if manual {
                            ui.note(&format!(
                                "Codex usage unavailable: {error}. ChatGPT usage: {}",
                                codex_usage::SETTINGS
                            ))?;
                        }
                    }
                }
                refresh_footer(&mut ui, &backend, &current_session)?;
            }
        }
        match connections.poll(&paths) {
            Ok(Some(message)) => {
                show_connection_message(&mut ui, &connections, &paths, &backend, &message)?;
                refresh_footer(&mut ui, &backend, &current_session)?;
            }
            Err(error) => ui.note(&format!(
                "[plugin operation failed: {error:#}; current connection preserved]"
            ))?,
            Ok(None) => {}
        }
        ui.approval_pending(approval.load(Ordering::Acquire))?;
        if cancelled.load(Ordering::Acquire) {
            if let Some(task) = &running {
                remember_turn(
                    &store,
                    &current_session,
                    &mut session_elapsed,
                    task.timing(),
                );
            }
            return Ok(130);
        }
        if let Some(task) = &mut running
            && let Some(exit) = task.poll()?
        {
            task.show_tools(&mut ui)?;
            ui.interrupt_tools();
            status = exit;
            last_slots.replace(task.signals.slots.lock().unwrap().clone());
            last_context.replace(*task.signals.context.lock().unwrap());
            last_resources.replace(*task.signals.resources.lock().unwrap());
            last_turn = Some(remember_turn(
                &store,
                &current_session,
                &mut session_elapsed,
                task.timing(),
            ));
            let rejected_draft = (status != 0
                && !exiting
                && task.signals.draft_context_limit.load(Ordering::Acquire))
            .then(|| task.draft.take())
            .flatten();
            running = None;
            quota_due = true;
            ui.disarm_escape();
            let finished_goal = std::mem::take(&mut goal_running);
            ui.drain()?;
            #[cfg(unix)]
            if let Some(host) = &shared {
                if let (Some(resources), Some(timing)) = (*last_resources.borrow(), last_turn) {
                    host.state()?.emit(crate::share::HostEvent::Meter {
                        meter: resources.share_meter(timing.elapsed, &last_slots.borrow()),
                    })?;
                }
                host.session().finish(status, &inbox)?;
            }
            ui.task_status(
                None,
                layout
                    .borrow()
                    .timings(idle_labels(session_elapsed, last_turn)),
                false,
            )?;
            ui.report_program_status(if status == 0 {
                ProgramStatus::Done
            } else {
                ProgramStatus::Idle
            })?;
            approval.store(false, Ordering::Release);
            if status == 0 && !exiting && !steering::pending(&inbox)?.is_empty() {
                followups.push_front("Continue with the queued steering instructions.".into());
            } else if let Some(mut draft) = rejected_draft {
                if !draft.memory.is_empty() {
                    draft.memory.clear();
                    ui.note(
                        "[private memory not restored; select it again explicitly before sending]",
                    )?;
                }
                let mut rejected = VecDeque::from([draft]);
                restore_drafts(&mut ui, &mut rejected)?;
                if !rejected.is_empty() {
                    ui.note("[unsent input retained; clear space in the editor to restore it]")?;
                }
                rejected.append(&mut followups);
                rejected.append(&mut held);
                held = rejected;
            } else if status != 0 {
                ui.note(&format!(
                    "[task failed: {status}; no automatic task replay; enter a task to continue]"
                ))?;
            }
            if finished_goal {
                let queued = !followups.is_empty() || !held.is_empty();
                #[cfg(unix)]
                let queued = queued
                    || match &shared {
                        Some(host) => host.state()?.has_queued(crate::share::Intent::FollowUp),
                        None => false,
                    };
                if status == 0 {
                    match goal::next(
                        &store,
                        &current_session,
                        &workspace,
                        !exiting && !eof && !queued,
                    ) {
                        Ok(Some(next)) => {
                            goal_running = true;
                            goal_label = goal::label(&store, &current_session)
                                .unwrap_or_else(|_| "Goal".into());
                            followups.push_back(next);
                        }
                        Ok(None) => {}
                        Err(error) => ui.note(&format!("[goal paused: {error:#}]"))?,
                    }
                } else if let Err(e) = goal::pause(
                    &store,
                    &current_session,
                    &workspace,
                    "task failed; review /recover before resuming",
                ) {
                    ui.note(&format!("[goal: {e:#}]"))?;
                }
                if !goal_running {
                    ui.note("[goal saved; /goal resume to continue or /goal done to finish]")?;
                }
            }
            if status == 0 {
                ui.finish_tool_turn()?;
            }
            let _ = console_sessions::remember_title(&store, &current_session);
            refresh_footer(&mut ui, &backend, &current_session)?;
        }
        if quota_due
            && quota_job.is_none()
            && !connections.working()
            && !connections.awaits_choice()
        {
            quota_due = false;
            if statusline_enabled
                && ui.is_interactive()
                && !exiting
                && !eof
                && layout.borrow().bottom.contains(&statusline::Bottom::Quota)
            {
                quota_job = start_quota(&backend, false).ok();
            }
        }
        if running.is_none() {
            if exiting || (eof && followups.is_empty()) {
                break;
            }
            if let Some(mut task) = followups.pop_front() {
                ui.disarm_escape();
                #[cfg(unix)]
                let local = task.submission.is_none() && bridge.access().is_none();
                #[cfg(not(unix))]
                let local = true;
                if local && ui.is_interactive() && !eof && task.memory.is_empty() {
                    connections.maintain(&paths, &backend);
                }
                task.terminal = terminals.model_enabled()
                    && ui.is_interactive()
                    && !eof
                    && task.memory.is_empty();
                #[cfg(unix)]
                if task.submission.is_some() || bridge.access().is_some() {
                    task.terminal = false;
                }
                let task_args = backend.clone();
                #[cfg(unix)]
                if allow_all && let Some(id) = task.submission {
                    let selected = approval::mode(&mode)?;
                    if let Some(host) = &shared
                        && host.state()?.take_control_task(id)
                        && bridge.access() == Some(crate::share::Access::Control)
                        && selected == "auto"
                    {
                        state::atomic(
                            &mode,
                            &serde_json::json!({"mode":"auto","control_task":id}),
                        )?;
                    } else {
                        approval::set_mode(&mode, &selected)?;
                    }
                }
                #[cfg(unix)]
                let mut task_args = task_args;
                #[cfg(unix)]
                if let Some(host) = &shared
                    && let Some(key) = host.session().begin(
                        &task.text,
                        !task.memory.is_empty(),
                        task.submission,
                    )?
                {
                    task_args.extend(["--completion-key".into(), key.to_string()]);
                }
                ui.begin_tool_turn()?;
                let had_context = last_context.take().is_some();
                let had_resources = last_resources.take().is_some();
                if !last_slots.take().is_empty() || had_context || had_resources {
                    refresh_footer(&mut ui, &backend, &current_session)?;
                }
                if !ui.is_interactive() {
                    let label = if task.text.chars().count() >= 1000 {
                        format!("[Pasted Content {} chars]", task.text.chars().count())
                    } else {
                        task.text.clone()
                    };
                    ui.note(&format!("[task: {label}; {} image(s)]", task.images.len()))?;
                }
                if reflection_args(&task.text)?.is_some() {
                    ui.note("[reflection makes an additional model request; report only, conversation history is unchanged]")?;
                } else if task.memory.is_empty() && !current_session.try_exists()? {
                    // A running task may be adopted before the worker's first checkpoint.
                    goal::ensure_checkpoint(&current_session, &workspace)?;
                }
                running = Some(start(
                    &binary,
                    &task_args,
                    task,
                    eof,
                    approval.clone(),
                    &ui,
                    directory.path(),
                )?);
            }
        }
        let backing_off = running.as_ref().is_some_and(Running::backing_off);
        let question = running.as_ref().and_then(|task| {
            let question = task.signals.question.lock().unwrap().clone()?;
            Some((
                question,
                !task.signals.question_announced.swap(true, Ordering::AcqRel),
            ))
        });
        if question.is_none() && ui.picker_kind() == Some(PickerKind::Question) {
            ui.close_picker()?;
        }
        if let Some((spec, true)) = &question {
            #[cfg(unix)]
            if let Some(host) = &shared
                && (!allow_all
                    || running
                        .as_ref()
                        .and_then(|r| r.draft.as_ref())
                        .is_some_and(Task::requires_share_gate))
                && host.state()?.remote_questions()
            {
                host.state()?.ask(spec)?;
            }
            let mut label = format!("? {}", spec["question"].as_str().unwrap_or_default());
            let options = spec["options"]
                .as_array()
                .into_iter()
                .flatten()
                .enumerate()
                .map(|(index, item)| {
                    format!(
                        "{}. {}",
                        (b'A' + index as u8) as char,
                        item.as_str().unwrap_or_default()
                    )
                })
                .collect::<Vec<_>>();
            if ui.is_interactive() && !options.is_empty() {
                ui.choice_note(&label)?;
                ui.open_numbered_picker(PickerKind::Question, options)?;
            } else {
                for option in options {
                    label.push_str(&format!("\n  {option}"));
                }
                label.push_str("\nType your answer. Esc twice stops the task.");
                ui.choice_note(&label)?;
            }
        }
        if ui.is_interactive() {
            let pending = approval.load(Ordering::Acquire);
            let layout = layout.borrow();
            let (status, timings) = if let Some(task) = &running {
                let report = task.signals.slots.lock().unwrap();
                let context = *task.signals.context.lock().unwrap();
                let resources = *task.signals.resources.lock().unwrap();
                let changed_slots = !report.is_empty() && *report != *last_slots.borrow();
                if changed_slots {
                    last_slots.replace(report.clone());
                }
                if context != *last_context.borrow()
                    || resources != *last_resources.borrow()
                    || changed_slots
                {
                    last_context.replace(context);
                    last_resources.replace(resources);
                    refresh_footer(&mut ui, &backend, &current_session)?;
                }
                let timing = task.timing();
                let (status, model_wait) = task.status(pending);
                #[cfg(unix)]
                let status =
                    if pending && task.draft.as_ref().is_some_and(Task::requires_share_gate) {
                        format!("{status} · Share requires ask")
                    } else {
                        status
                    };
                (
                    Some(timing.live_status(status, &layout.top, model_wait)),
                    timing.live_labels(session_elapsed, model_wait),
                )
            } else {
                (None, idle_labels(session_elapsed, last_turn))
            };
            let count = terminals.count();
            let mut labels = status.into_iter().collect::<Vec<_>>();
            let mut timings = layout.timings(timings);
            if ui.escape_armed() {
                if running.is_some() {
                    labels.insert(0, "[Esc again to stop]".into());
                } else {
                    // Keep the clickable history rows stationary while confirming.
                    timings
                        .get_or_insert_default()
                        .insert(0, "[Esc again to exit]".into());
                }
            }
            if goal_running {
                labels.push(goal_label.clone());
            }
            if count > 0 {
                labels.push(format!(
                    "{count} background terminal{} running · /bg",
                    if count == 1 { "" } else { "s" }
                ));
            }
            ui.task_status(
                (!labels.is_empty()).then(|| labels.join(" · ")),
                timings,
                running.is_some() && !pending && !backing_off && question.is_none(),
            )?;
            if running.is_some() {
                ui.report_program_status(if pending {
                    ProgramStatus::Approval
                } else if question.is_some() {
                    ProgramStatus::Choice
                } else {
                    ProgramStatus::Working
                })?;
            } else if connections.awaits_choice() || !resume_choices.is_empty() {
                ui.report_program_status(ProgramStatus::Choice)?;
            } else {
                ui.clear_program_choice()?;
            }
            ui.refresh_program_title(!backing_off)?;
        }
        #[cfg(unix)]
        if question.is_some()
            && let Some(host) = &shared
            && let Some(task) = running.as_mut()
        {
            let (response, stopping) = {
                let mut state = host.state()?;
                (state.take_reply(), state.stopping())
            };
            if let Some(response) = response {
                let mut pending = task.signals.question.lock().unwrap();
                if let Some(stdin) = task.child.inner().stdin.as_mut() {
                    writeln!(stdin, "{response}")?;
                    stdin.flush()?;
                }
                *pending = None;
                drop(pending);
                ui.close_picker()?;
                continue;
            } else if stopping {
                task.child.inner().stdin.take();
            }
        }
        let mut picked_question = false;
        #[cfg(unix)]
        let interrupt = if let Some(host) = &shared {
            host.state()?.take_interrupt()
        } else {
            false
        };
        #[cfg(not(unix))]
        let interrupt = false;
        let event = if interrupt {
            Some(Input::Escape)
        } else {
            // Output and keyboard events wake the UI directly. Keep a bounded
            // tick for resize, status timers and signals without a wake source.
            let tick = if ui.is_interactive()
                && running.is_none()
                && !connections.working()
                && !connections.awaits_choice()
                && quota_job.is_none()
                && resume_choices.is_empty()
            {
                1000
            } else if ui.is_interactive() {
                250
            } else if backing_off {
                1000
            } else {
                2000
            };
            ui.next(Duration::from_millis(tick))?
        };
        let local_escape = !interrupt && matches!(&event, Some(Input::Escape));
        let event = match event {
            Some(Input::Line(line)) if goal_running && line.trim() == "/goal pause" => {
                Some(Input::Escape)
            }
            other => other,
        };
        let mut line = match event {
            Some(Input::Line(line)) => line,
            Some(Input::Picked(kind, value)) => {
                ui.close_picker()?;
                match kind {
                    PickerKind::Tool => value,
                    PickerKind::Connection if connections.awaits_choice() => value,
                    PickerKind::Session if !resume_choices.is_empty() => value,
                    PickerKind::Memory if !memory_choices.is_empty() => value,
                    PickerKind::Question => {
                        picked_question = true;
                        value
                    }
                    _ => continue,
                }
            }
            Some(Input::Clipboard) => {
                match super::clipboard::read_png()
                    .and_then(|bytes| ui.stage_image(bytes).map_err(Into::into))
                {
                    Ok(()) => {}
                    Err(error) => ui.note(&format!(
                        "[image paste failed: {error:#}; text paste still uses terminal paste]"
                    ))?,
                }
                continue;
            }
            Some(Input::Attachments {
                line,
                images,
                markers,
            }) => {
                if exiting || approval.load(Ordering::Acquire) {
                    ui.note(
                        "[attachments are not approval answers; send after the pending approval]",
                    )?;
                    continue;
                }
                resume_choices.clear();
                ui.close_picker()?;
                match image_task(line, images, markers, &backend) {
                    Ok(mut task) => {
                        if running.is_none() && followups.is_empty() && !memory_draft.is_empty() {
                            match memory_draft.take(&paths, &backend, &mut ui) {
                                Ok(ids) => task.memory = ids,
                                Err(_) => {
                                    let mut draft = VecDeque::from([task]);
                                    restore_drafts(&mut ui, &mut draft)?;
                                    held.append(&mut draft);
                                    continue;
                                }
                            }
                            ui.note("[private memory attached to this task only]")?;
                        }
                        followups.push_back(task);
                        ui.note("[image message queued; sent after the current task]")?;
                    }
                    Err(error) => ui.note(&format!("[image message rejected: {error:#}]"))?,
                }
                continue;
            }
            Some(Input::Cancel) => {
                if let Some(task) = &running {
                    remember_turn(
                        &store,
                        &current_session,
                        &mut session_elapsed,
                        task.timing(),
                    );
                }
                return Ok(130);
            }
            Some(Input::Escape) => {
                let picker = ui.picker_kind();
                if local_escape && picker.is_none() && ui.close_saved_tools()? {
                    ui.disarm_escape();
                    continue;
                }
                let dismissing = local_escape
                    && (picker.is_some_and(|kind| kind != PickerKind::Question)
                        || (running.is_none()
                            && (connections.awaits_choice() || connections.working()))
                        || !memory_choices.is_empty()
                        || !memory_draft.is_empty()
                        || !resume_choices.is_empty());
                if local_escape && !dismissing && !ui.confirm_escape() {
                    continue;
                }
                ui.disarm_escape();
                ui.close_picker()?;
                if dismissing && picker == Some(PickerKind::Tool) {
                    continue;
                }
                if running.is_none() && (connections.awaits_choice() || connections.working()) {
                    if let Some(message) =
                        connections.handle("/cancel", &paths, &mut backend, false)?
                    {
                        ui.clear_program_choice()?;
                        ui.note(&message)?;
                    }
                    continue;
                }
                if !memory_choices.is_empty() || !memory_draft.is_empty() {
                    memory_choices.clear();
                    memory_draft.clear();
                    ui.note("[private memory selection cleared]")?;
                }
                if !resume_choices.is_empty() {
                    resume_choices.clear();
                    ui.note("[session selection cancelled]")?;
                }
                if dismissing {
                    continue;
                }
                if local_escape && running.is_none() {
                    break;
                }
                if let Some(task) = running.take() {
                    quota_due = true;
                    task.show_tools(&mut ui)?;
                    ui.interrupt_tools();
                    last_turn = Some(remember_turn(
                        &store,
                        &current_session,
                        &mut session_elapsed,
                        task.timing(),
                    ));
                    drop(task);
                    status = 130;
                    #[cfg(unix)]
                    if let Some(host) = &shared {
                        host.session().finish(status, &inbox)?;
                    }
                    held.extend(steering::take_pending(&inbox)?.into_iter().map(Task::from));
                    held.append(&mut followups);
                    approval.store(false, Ordering::Release);
                    ui.approval_pending(false)?;
                    ui.drain()?;
                    ui.task_status(
                        None,
                        layout
                            .borrow()
                            .timings(idle_labels(session_elapsed, last_turn)),
                        false,
                    )?;
                    ui.report_program_status(ProgramStatus::Idle)?;
                    if std::mem::take(&mut goal_running) {
                        if let Err(e) =
                            goal::pause(&store, &current_session, &workspace, "interrupted by user")
                        {
                            ui.note(&format!("[goal: {e:#}]"))?;
                        }
                        ui.note("[goal paused; /goal resume to continue]")?;
                    } else {
                        ui.note("[task interrupted by Esc]")?;
                    }
                    let _ = console_sessions::remember_title(&store, &current_session);
                    refresh_footer(&mut ui, &backend, &current_session)?;
                    if let Err(error) = restore_drafts(&mut ui, &mut held) {
                        ui.note(&format!(
                            "[could not restore all queued work; it remains held: {error:#}]"
                        ))?;
                    }
                }
                continue;
            }
            Some(Input::Eof) => {
                #[cfg(unix)]
                if super::share::commands::background() {
                    continue;
                }
                eof = true;
                if let Some(task) = &mut running {
                    task.child.inner().stdin.take();
                }
                continue;
            }
            None => continue,
        };
        if line.trim().is_empty() {
            continue;
        }
        if ui.picker_kind() == Some(PickerKind::Tool) && !line.trim_start().starts_with('/') {
            if line.trim().trim_start_matches('#').parse::<usize>().is_ok() {
                line = format!("/tools {}", line.trim());
            } else {
                ui.note("[select a tool call or enter its number; Esc closes]")?;
                continue;
            }
        }
        if ui.picker_kind() == Some(PickerKind::Tool) {
            ui.close_picker()?;
            if line.trim() == "/cancel" {
                continue;
            }
        }
        if line.split_whitespace().next() == Some("/tools") {
            let occupied = question.is_some()
                || connections.awaits_choice()
                || !resume_choices.is_empty()
                || !memory_choices.is_empty();
            commands::tools(
                &mut ui,
                &line.split_whitespace().skip(1).collect::<Vec<_>>(),
                occupied,
            )?;
            continue;
        }
        if line.trim() == "/jobs" {
            if terminals.count() > 0 {
                ui.note(&terminals.command(&workspace, "list")?)?;
            }
            if let Some(task) = &running {
                let (status, model_wait) = task.status(approval.load(Ordering::Acquire));
                let timings = task.timing().phase_labels(session_elapsed, model_wait);
                ui.note(&format!(
                    "{} · {} · {} queued · {} held",
                    status,
                    timings.join(" · "),
                    followups.len() + steering::pending(&inbox)?.len(),
                    held.len()
                ))?;
            } else {
                let interrupted = super::session_log::inspect(&current_session)
                    .is_ok_and(|state| !state["journal"].is_null());
                ui.note(if interrupted {
                    "[No live job; interrupted checkpoint exists. Execution is not reattached.]"
                } else if last_turn.is_some() && status != 0 {
                    "[No live job; last task stopped or failed.]"
                } else if last_turn.is_some() {
                    "[No live job; last task finished.]"
                } else {
                    "[No live job.]"
                })?;
                if let Some(timing) = last_turn {
                    ui.note(&timing.labels(session_elapsed).join(" · "))?;
                }
            }
            continue;
        }
        if let Some(task) = running.as_mut() {
            let mut pending = task.signals.question.lock().unwrap();
            if let Some(spec) = pending.as_ref()
                && !matches!(line.trim(), "/share stop" | "/share revoke")
            {
                let response = question_response(spec, line.trim());
                if let (Some(response), Some(stdin)) = (response, task.child.inner().stdin.as_mut())
                {
                    #[cfg(unix)]
                    let response = if let Some(host) = &shared {
                        host.state()?.local_reply(response)
                    } else {
                        response
                    };
                    writeln!(stdin, "{response}")?;
                    stdin.flush()?;
                    let choice = response["choice"].as_u64().map(|n| {
                        format!(
                            "{}. {}",
                            (b'A' + n as u8) as char,
                            spec["options"][n as usize].as_str().unwrap_or_default()
                        )
                    });
                    let answer = [choice.as_deref(), response["text"].as_str()]
                        .into_iter()
                        .flatten()
                        .collect::<Vec<_>>()
                        .join(" · ");
                    ui.choice_note(&format!(
                        "↪ Re: {}\n  {answer}",
                        spec["question"].as_str().unwrap_or_default()
                    ))?;
                    *pending = None;
                    ui.close_picker()?;
                } else {
                    ui.note("[choose an option or enter a reply up to 2048 bytes; /answer TEXT for literal text]")?;
                }
                continue;
            }
        }
        if picked_question {
            continue;
        }
        if !memory_choices.is_empty() {
            if let Some(id) = line
                .trim()
                .parse::<usize>()
                .ok()
                .and_then(|n| n.checked_sub(1))
                .and_then(|n| memory_choices.get(n))
            {
                line = format!("/memory use {id}");
            } else if !line.trim().starts_with('/') {
                ui.note("[enter a listed memory number, or /memory clear]")?;
                continue;
            }
            memory_choices.clear();
            ui.close_picker()?;
            if line.trim() == "/cancel" {
                line = "/memory clear".into();
            }
        }
        if !resume_choices.is_empty() {
            let input = line.trim();
            if input == "/cancel" {
                resume_choices.clear();
                ui.close_picker()?;
                ui.note("[session selection cancelled]")?;
                continue;
            }
            if !input.starts_with('/') {
                let choice = input
                    .parse::<usize>()
                    .ok()
                    .and_then(|n| n.checked_sub(1))
                    .and_then(|n| resume_choices.get(n));
                let Some(choice) = choice else {
                    ui.note("[enter a listed session number, or /cancel]")?;
                    continue;
                };
                line = format!("/resume {choice}");
            }
            resume_choices.clear();
            ui.close_picker()?;
        }
        if !line.contains(['\n', '\r']) {
            if ui.picker_kind() == Some(PickerKind::Connection) {
                ui.close_picker()?;
            }
            match connections.handle(
                &line,
                &paths,
                &mut backend,
                running.is_some()
                    || !followups.is_empty()
                    || approval.load(Ordering::Acquire)
                    || exiting
                    || !steering::pending(&inbox)?.is_empty(),
            ) {
                Ok(Some(message)) => {
                    quota.borrow_mut().clear();
                    quota_due = false;
                    if let Some(job) = &mut quota_job {
                        job.stale = true;
                    }
                    if !memory_draft.is_empty() {
                        memory_draft.clear();
                        ui.note("[private memory selection cleared; reselect for the current connection]")?;
                    }
                    show_connection_message(&mut ui, &connections, &paths, &backend, &message)?;
                    refresh_footer(&mut ui, &backend, &current_session)?;
                    continue;
                }
                Err(error) => {
                    ui.note(&format!(
                        "[plugin operation failed: {error:#}; current connection preserved]"
                    ))?;
                    continue;
                }
                Ok(None) => {}
            }
        }
        if line.split_whitespace().next() == Some("/reflect") {
            let busy = running.is_some()
                || !followups.is_empty()
                || approval.load(Ordering::Acquire)
                || exiting
                || !steering::pending(&inbox)?.is_empty();
            match reflection_when_idle(&line, busy) {
                Ok(Some(_)) => {
                    ui.begin_tool_turn()?;
                    let had_context = last_context.take().is_some();
                    let had_resources = last_resources.take().is_some();
                    if !last_slots.take().is_empty() || had_context || had_resources {
                        refresh_footer(&mut ui, &backend, &current_session)?;
                    }
                    ui.note("[reflection makes an additional model request; report only, conversation history is unchanged]")?;
                    running = Some(start(
                        &binary,
                        &backend,
                        line.into(),
                        eof,
                        approval.clone(),
                        &ui,
                        directory.path(),
                    )?);
                }
                Err(error) => ui.note(&format!("[reflection rejected: {error:#}]"))?,
                Ok(None) => unreachable!(),
            }
            continue;
        }
        if ["/queue", "/steer"].contains(&line.trim()) {
            ui.note("[usage: /queue TEXT or /steer TEXT]")?;
            continue;
        }
        let command: Vec<_> = line.split_whitespace().collect();
        if command.first().is_some_and(|name| {
            [
                "/help", "/approve", "/deny", "/exit", "/restore", "/recover",
            ]
            .contains(name)
        }) && command.len() != 1
        {
            ui.note("[invalid slash command arguments; type /help]")?;
            continue;
        }
        if command.first().copied() == Some("/help") {
            let help = super::console_editor::catalog("console")
                .into_iter()
                .filter(|entry| {
                    approval.load(Ordering::Acquire)
                        || !["/approve", "/deny"].contains(&entry.0.as_str())
                })
                .map(|entry| format!("{}  {}", entry.0, entry.1))
                .collect::<Vec<_>>()
                .join("\n");
            ui.note(&help)?;
            continue;
        }
        if command.first() == Some(&"/recover") {
            if running.is_some() || !followups.is_empty() {
                ui.note("[wait for the active turn before reviewing recovery]")?;
            } else if !current_session.exists() {
                ui.note("[no saved checkpoint]")?;
            } else {
                match console_sessions::recovery_notice(&current_session, &workspace) {
                    Ok(Some(message)) => ui.note(&message)?,
                    Ok(None) => ui.note("[no interrupted batch in the last checkpoint]")?,
                    Err(error) => ui.note(&format!("[recovery unavailable: {error:#}]"))?,
                }
                if goal::is_open(&store, &current_session) {
                    ui.note("[open goal: review /goal and /history before explicitly using /goal resume]")?;
                }
            }
            continue;
        }
        if line == "/restore" {
            if running.is_some() {
                ui.note("[stop or finish the current task before restoring queued work]")?;
            } else if held.is_empty() {
                ui.note("[no held queued work]")?;
            } else if let Err(error) = restore_drafts(&mut ui, &mut held) {
                ui.note(&format!(
                    "[could not restore all queued work; it remains held: {error:#}]"
                ))?;
            }
            continue;
        }
        let command_name = command.first().copied();
        if matches!(command_name, Some("/copy" | "/raw")) {
            let number = match command.as_slice() {
                [_] => Some(1),
                [_, n] => n.parse::<usize>().ok().filter(|n| *n > 0),
                _ => None,
            };
            if !ui.is_interactive() {
                ui.note("[requires a local interactive terminal]")?;
            } else if let Some(n) = number {
                match console_sessions::raw_reply(&current_session, &workspace, n) {
                    Ok(text) if command_name == Some("/copy") => {
                        match super::clipboard::write_markdown(&text) {
                            Ok(()) => ui.note(&format!("[copied Markdown · reply {n}]"))?,
                            Err(error) => {
                                ui.note(&format!("[copy failed: {error}; try /raw {n}]"))?
                            }
                        }
                    }
                    Ok(text) => ui.note(&text.replace('\x1b', "\\x1b"))?,
                    Err(error) => ui.note(&format!("[Markdown unavailable: {error}]"))?,
                }
            } else {
                ui.note("[usage: /copy [N] or /raw [N]; 1 = latest saved assistant reply]")?;
            }
            continue;
        }
        let promotion = i_protocol::goal_input::promotion(&line);
        if promotion.is_some() || matches!(command_name, Some("/goal" | "/bg")) {
            if exiting || approval.load(Ordering::Acquire) {
                ui.note("[finish approval or exit first]")?;
            } else if command_name == Some("/bg") {
                let arg = line.trim_start()["/bg".len()..].trim();
                if !ui.is_interactive() {
                    ui.note("[background commands require a local interactive terminal]")?;
                } else {
                    if arg == "model off" {
                        terminals.disable_model();
                        ui.note("[model terminals disabled; existing jobs remain local]")?;
                        continue;
                    }
                    if arg == "model on" {
                        #[cfg(unix)]
                        if bridge.access().is_some() {
                            ui.note("[stop writable sharing before enabling model terminals]")?;
                            continue;
                        }
                        if running.is_some() || !followups.is_empty() {
                            ui.note("[enable model terminals only while idle]")?;
                        } else {
                            terminals.enable_model();
                            ui.note("[model terminals enabled for local tasks: unsandboxed, shell policy applies; /bg model off revokes access]")?;
                        }
                        continue;
                    }
                    #[cfg(unix)]
                    if let Some(args) = arg.strip_prefix("share ") {
                        let grant = shared
                            .as_ref()
                            .context("no Share host")
                            .and_then(|host| terminals.share(&mut *host.state()?, args));
                        match grant {
                            Ok(message) => ui.note(&message)?,
                            Err(error) => ui.note(&format!("[background: {error:#}]"))?,
                        }
                        continue;
                    }
                    match terminals.command(&workspace, arg) {
                        Ok(message) => ui.note(&message)?,
                        Err(error) => ui.note(&format!("[background: {error:#}]"))?,
                    }
                }
            } else if promotion.is_some()
                && (!memory_draft.is_empty()
                    || !followups.is_empty()
                    || !held.is_empty()
                    || steering::has_pending(&inbox)?)
            {
                ui.note(
                    "[goal: resolve queued work or private attachments before promoting a task]",
                )?;
            } else {
                let bounded = promotion.is_some() && i_protocol::goal_input::until_done(&line);
                let draft = running
                    .as_ref()
                    .and_then(|r| r.draft.as_ref().map(|task| (task, &r.cancel_file)));
                let request = match (promotion, draft) {
                    (Some(""), Some((task, cancel))) => goal::Request::Adopt(task, cancel, bounded),
                    (Some(text), _) => goal::Request::Promote(text, bounded),
                    (None, _) => goal::Request::Command(line.trim_start()["/goal".len()..].trim()),
                };
                #[cfg(unix)]
                let resolved;
                #[cfg(unix)]
                let request = if let ["/goal", action @ ("accept" | "reject"), rest @ ..] =
                    command.as_slice()
                {
                    if running.is_some()
                        || !followups.is_empty()
                        || !held.is_empty()
                        || !memory_draft.is_empty()
                        || steering::has_pending(&inbox)?
                    {
                        ui.note("[goal: resolve active and pending work first]")?;
                        continue;
                    }
                    let result = (|| -> Result<_> {
                        let [id] = rest else {
                            anyhow::bail!("usage: /goal accept|reject ID")
                        };
                        let host = shared.as_ref().context("no Share host")?;
                        host.state()?
                            .resolve_goal_proposal(id.parse()?, *action == "accept")
                    })();
                    match result {
                        Ok(Some(pair)) => {
                            resolved = pair;
                            goal::Request::Confirmed(&resolved.0, &resolved.1)
                        }
                        Ok(None) => {
                            ui.note("[goal proposal rejected]")?;
                            continue;
                        }
                        Err(error) => {
                            ui.note(&format!("[goal: {error:#}]"))?;
                            continue;
                        }
                    }
                } else {
                    request
                };
                match goal::command(
                    &store,
                    &current_session,
                    &workspace,
                    request,
                    running.is_some() || !followups.is_empty(),
                ) {
                    Ok((message, task)) => {
                        ui.note(&message)?;
                        if promotion.is_some() || task.is_some() {
                            goal_running = true;
                            goal_label = goal::label(&store, &current_session)
                                .unwrap_or_else(|_| "Goal".into());
                        }
                        if let Some(task) = task {
                            followups.push_back(task);
                        }
                    }
                    Err(error) => ui.note(&format!("[goal: {error:#}]"))?,
                }
            }
            continue;
        }
        #[cfg(unix)]
        if command_name == Some("/share") {
            let Some(host) = &shared else {
                ui.note("[Share requires an interactive workspace session]")?;
                continue;
            };
            let args = &command[1..];
            let requested = match args {
                [] => Some(crate::share::Access::Control),
                _ => None,
            };
            if share_requires_ask(requested) && !allow_all {
                approval::set_mode(&mode, "ask")?;
                ui.note("[Share switched to ask mode. Shell commands require approval.]")?;
                refresh_footer(&mut ui, &backend, &current_session)?;
            }
            if matches!(args, [] | ["view" | "stop"] | ["revoke" | "untrust", ..]) {
                approval::set_mode(&mode, &approval::mode(&mode)?)?;
                host.state()?.revoke_control_tasks();
            }
            let previous = bridge.access();
            let result = bridge.control(&store, &current_session, args);
            if previous != bridge.access() {
                if bridge.access().is_some() {
                    terminals.disable_model();
                }
                host.state()?.foreground_share(bridge.access());
                if allow_all && bridge.access() == Some(crate::share::Access::Control) {
                    ui.note("[--allow-all: auto pre-approves tools for Control link holders. Shared sandbox and denials still apply. /approval ask restores prompts.]")?;
                } else if allow_all && share_requires_ask(bridge.access()) {
                    ui.note(
                        "[Write tasks still require approval. --allow-all applies to local tasks.]",
                    )?;
                } else if bridge.access().is_none() && approval::mode(&mode)? == "ask" {
                    ui.note("[Approval stays in ask mode. Review queued work before using /approval auto.]")?;
                }
            }
            ui.note(&result.unwrap_or_else(|e| format!("[share: {e:#}]")))?;
            continue;
        }
        if line.starts_with('/')
            && (line.contains(['\n', '\r'])
                || !super::console_editor::catalog("console")
                    .iter()
                    .any(|entry| command.first().copied() == Some(entry.0.as_str())))
        {
            ui.note("[unknown or multiline slash command; type /help]")?;
            continue;
        }
        if command.len() == 1
            && matches!(command_name, Some("/meter" | "/usage" | "/cache"))
            && let Some(totals) = super::session_meter::Totals::read(&current_session)
        {
            ui.note(&totals.detail())?;
        }
        if matches!(command_name, Some("/meter" | "/cache")) {
            if command.len() == 1 {
                ui.note(&statusline::detail(
                    *last_context.borrow(),
                    *last_resources.borrow(),
                ))?;
            } else {
                ui.note("[usage: /meter or /cache]")?;
            }
            continue;
        }
        if command_name == Some("/statusline") {
            match &command[1..] {
                [] | ["show"] => {
                    ui.note(&format!(
                        "{}\n{}",
                        paths.config_dir.join("statusline.json").display(),
                        serde_json::to_string_pretty(&*layout.borrow())?
                    ))?;
                    ui.note("Top: session turn tool. Bottom: quota cache context images requests cost pricing budget summary model project session approval. Use /statusline top|bottom FIELD... (or off/default), /statusline reload, or /statusline reset.")?;
                }
                args => {
                    let result = if args == ["reload"] {
                        statusline::Layout::load(&paths.config_dir)
                    } else {
                        statusline::Layout::save_command(&paths.config_dir, args)
                    };
                    match result {
                        Ok(prefs) => {
                            layout.replace(prefs);
                            refresh_footer(&mut ui, &backend, &current_session)?;
                            ui.note("[statusline updated]")?;
                        }
                        Err(error) => ui.note(&format!("[statusline unchanged: {error:#}]"))?,
                    }
                }
            }
            continue;
        }
        if command_name == Some("/reload") {
            if command.len() != 1 {
                ui.note("[usage: /reload]")?;
                continue;
            }
            if running.is_some()
                || !followups.is_empty()
                || approval.load(Ordering::Acquire)
                || connections.working()
                || connections.awaits_choice()
                || exiting
                || !steering::pending(&inbox)?.is_empty()
            {
                ui.note("[reload requires an idle console]")?;
                continue;
            }
            match manifest(&plugin_source, &inbox, &mode, &paths)
                .and_then(|(next, _)| launch::replace_plugins(&validator, &path, next, true))
            {
                Ok(()) => {
                    memory_draft.clear();
                    quota.borrow_mut().clear();
                    quota_due = false;
                    if let Some(job) = &mut quota_job {
                        job.stale = true;
                    }
                    refresh_footer(&mut ui, &backend, &current_session)?;
                    ui.note("[plugins reloaded for next task; private memory selection cleared]")?;
                }
                Err(error) => ui.note(&format!(
                    "[reload failed; previous plugins retained: {error:#}]"
                ))?,
            }
            continue;
        }
        if command_name == Some("/export") {
            if running.is_some() {
                ui.note("[finish the current task before exporting]")?;
                continue;
            }
            let mut child = Command::new(&binary);
            child
                .arg("--dir")
                .arg(&workspace)
                .arg("--session")
                .arg(&current_session)
                .arg("--session-export");
            let evidence = match command.as_slice() {
                ["/export"] => &command[1..],
                ["/export", "preview", rest @ ..] => rest,
                ["/export", "save", path, rest @ ..] => {
                    child.arg("--export-to").arg(path);
                    rest
                }
                _ => {
                    ui.note("[usage: /export preview [OUTPUT_ID ...] or /export save PATH [OUTPUT_ID ...]]")?;
                    continue;
                }
            };
            for id in evidence {
                child.arg(format!("--export-evidence={id}"));
            }
            report_local(&mut ui, &mut child)?;
            continue;
        }
        if command_name == Some("/task") {
            let argument = line.trim().strip_prefix("/task").unwrap_or_default().trim();
            let mutation = match argument {
                "" | "show" => {
                    match console_sessions::task_brief(&current_session, &workspace) {
                        Ok(Some(brief)) => ui.note(&brief)?,
                        Ok(None) => ui.note("[no active task card; use /task set FILE]")?,
                        Err(_) => ui.note("[could not read this session's task card]")?,
                    }
                    continue;
                }
                "clear" => Some(("clear", None)),
                other => other
                    .strip_prefix("set ")
                    .map(str::trim)
                    .filter(|p| !p.is_empty())
                    .map(|file| ("set", Some(file))),
            };
            let Some((action, file)) = mutation else {
                ui.note("[usage: /task [show | set FILE | clear]]")?;
                continue;
            };
            if running.is_some()
                || !followups.is_empty()
                || !held.is_empty()
                || exiting
                || !steering::pending(&inbox)?.is_empty()
            {
                ui.note("[finish the current task and resolve queued work before changing its task card]")?;
                continue;
            }
            let mut command = Command::new(&binary);
            command
                .args(["--task-card", action, "--dir"])
                .arg(&workspace)
                .arg("--session")
                .arg(&current_session)
                .current_dir(&workspace);
            if let Some(file) = file {
                // Join relative paths to the workspace; a filename cannot be parsed as a flag.
                command.arg("--task-card-file").arg(workspace.join(file));
            }
            match command.stdin(Stdio::null()).output() {
                Ok(output) if output.status.success() => {
                    ui.note(if action == "set" {
                        "[task card saved]"
                    } else {
                        "[task card cleared]"
                    })?;
                    if let Ok(Some(brief)) =
                        console_sessions::task_brief(&current_session, &workspace)
                    {
                        ui.note(&brief)?;
                    }
                }
                _ => ui.note(
                    "[task card not changed; check the session lock, file and JSON schema]",
                )?,
            }
            continue;
        }
        if command_name == Some("/usage") {
            if command.len() != 1 {
                ui.note("[usage: /usage]")?;
            } else if let Some(job) = &mut quota_job {
                job.manual = true;
                ui.note("[Codex usage lookup already running]")?;
            } else if connections.awaits_choice() || connections.working() {
                ui.note("[finish the connection selection before checking usage]")?;
            } else {
                quota.borrow_mut().clear();
                refresh_footer(&mut ui, &backend, &current_session)?;
                quota_job = Some(start_quota(&backend, true)?);
                ui.note("[Reading Codex allowance; no model request]")?;
            }
            continue;
        }
        if commands::inspect(
            &mut ui,
            &current_session,
            &workspace,
            &paths,
            &line,
            &command,
        )? {
            continue;
        }
        if command_name == Some("/memory") {
            if running.is_some()
                || !followups.is_empty()
                || !held.is_empty()
                || exiting
                || connections.awaits_choice()
                || connections.working()
            {
                ui.note("[private memory can only be selected for a new task while idle]")?;
                continue;
            }
            match &command[1..] {
                [] => match super::personal_memory::list(&workspace) {
                    Ok(notes) if notes.is_empty() => {
                        ui.note("[no private memories; use i --memory add to save one]")?
                    }
                    Ok(notes) => {
                        let labels = notes
                            .iter()
                            .map(|note| note.title.clone())
                            .collect::<Vec<_>>();
                        memory_choices = notes.into_iter().map(|note| note.id).collect();
                        ui.note("[choose a private memory for the next task; Esc clears]")?;
                        if ui.is_interactive() {
                            ui.open_numbered_picker(PickerKind::Memory, labels)?;
                        } else {
                            for (index, label) in labels.iter().enumerate() {
                                ui.note(&format!("  {}. {label}", index + 1))?;
                            }
                        }
                    }
                    Err(error) => ui.note(&format!("[memory unavailable: {error:#}]"))?,
                },
                ["clear"] => {
                    memory_draft.clear();
                    ui.note("[private memory selection cleared]")?;
                }
                ["use", ids @ ..] if !ids.is_empty() => {
                    let ids = ids.iter().map(|id| (*id).to_owned()).collect::<Vec<_>>();
                    match super::personal_memory::select(&workspace, &ids) {
                        Ok(notes) => {
                            let (cfg, connection) = memory_connection(&paths, &backend)?;
                            let endpoint = option(&backend, "--base-url")
                                .or_else(|| cfg["base_url"].as_str().map(str::to_owned))
                                .or_else(|| env::var("API_BASE_URL").ok());
                            let host = endpoint
                                .as_deref()
                                .and_then(|value| url::Url::parse(value).ok())
                                .and_then(|url| url.host_str().map(str::to_owned));
                            let provider = cfg["provider"]["managed_connection"]
                                .as_str()
                                .or(host.as_deref())
                                .or_else(|| cfg["protocol"].as_str())
                                .unwrap_or("configured provider");
                            let model = super::model_settings::selection(&paths, &backend)?.0;
                            let label = notes
                                .iter()
                                .map(|note| note.title.as_str())
                                .collect::<Vec<_>>()
                                .join(", ");
                            ui.note(&format!("[private memory attached: {label} | next task sends contents to {provider} / {model}; /memory clear removes]"))?;
                            memory_draft = MemoryDraft {
                                ids,
                                connection: Some(connection),
                            };
                        }
                        Err(error) => ui.note(&format!("[memory not attached: {error:#}]"))?,
                    }
                }
                _ => ui.note("[usage: /memory | /memory use ID [ID ...] | /memory clear]")?,
            }
            continue;
        }
        if let Some(action @ ("/context" | "/rewind")) = command_name {
            if running.is_some() || exiting || !followups.is_empty() || !held.is_empty() {
                ui.note("[finish the task and resolve queued work first]")?;
                continue;
            }
            let args = &command[1..];
            let mut task = Command::new(&binary);
            if action == "/context" && args == ["undo"] {
                task.args(without(&without(&backend, "--session"), "--session-name"));
                task.current_dir(&workspace);
            } else {
                task.args(["--dir"]).arg(&workspace);
            }
            task.arg("--session").arg(&current_session);
            match (action, args) {
                ("/context", [] | ["show"]) => {
                    task.args(["--session-context", "show"]);
                }
                ("/context", ["undo"]) => {
                    task.args(["--session-context", "undo"]);
                }
                ("/rewind", [] | ["list"]) => {
                    task.args(["--file-rewind", "list"]);
                }
                ("/rewind", [id]) => {
                    task.args(["--file-rewind", "preview"])
                        .arg(format!("--rewind-id={id}"));
                }
                ("/rewind", ["apply", id]) => {
                    if !rewind_preview
                        .as_ref()
                        .is_some_and(|(session, shown)| session == &current_session && shown == id)
                    {
                        ui.note("[preview this change with /rewind ID before applying it]")?;
                        continue;
                    }
                    rewind_preview = None;
                    task.args(["--file-rewind", "apply"])
                        .arg(format!("--rewind-id={id}"));
                }
                _ => {
                    ui.note("[usage: /context [show|undo] or /rewind [list|ID|apply ID]]")?;
                    continue;
                }
            }
            match task.stdin(Stdio::null()).output() {
                Ok(output) if output.status.success() => {
                    if args == ["undo"] {
                        last_context.take();
                    }
                    if let ("/rewind", [id]) = (action, args)
                        && *id != "list"
                    {
                        rewind_preview = Some((current_session.clone(), (*id).to_owned()));
                    }
                    ui.note(String::from_utf8_lossy(&output.stdout).trim_end())?;
                    refresh_footer(&mut ui, &backend, &current_session)?;
                }
                Ok(output) => ui.note(&format!(
                    "[unchanged: {}]",
                    String::from_utf8_lossy(&output.stderr).trim()
                ))?,
                Err(error) => ui.note(&format!("[unchanged: {error}]"))?,
            }
            continue;
        }
        if let Some(action @ ("/new" | "/resume" | "/fork")) = command_name {
            let args = &command[1..];
            let worktree = match args {
                ["--worktree", name] if action == "/fork" => Some(*name),
                _ => None,
            };
            if (action == "/new" && !args.is_empty()) || args.len() > 1 && worktree.is_none() {
                ui.note(if action == "/new" {
                    "[usage: /new]"
                } else if action == "/fork" {
                    "[usage: /fork [USER_MESSAGE_INDEX] or /fork --worktree NAME]"
                } else {
                    "[usage: /resume [NAME]]"
                })?;
                continue;
            }
            if running.is_some()
                || exiting
                || !followups.is_empty()
                || !held.is_empty()
                || !steering::pending(&inbox)?.is_empty()
            {
                ui.note(
                    "[finish the current task and resolve queued work before switching sessions]",
                )?;
                continue;
            }
            if let Some(name) = worktree {
                report_local(
                    &mut ui,
                    Command::new(&binary)
                        .arg("--dir")
                        .arg(&workspace)
                        .arg("--session")
                        .arg(&current_session)
                        .arg(format!("--fork-worktree={name}")),
                )?;
                continue;
            }
            if action == "/resume" && args.is_empty() {
                match console_sessions::listing(&store, &sessions, &current_session) {
                    Ok(list) => {
                        if ui.is_interactive() {
                            ui.choice_note(&list.heading)?;
                            ui.open_numbered_picker(PickerKind::Session, list.labels)?;
                        } else {
                            let mut heading = list.heading;
                            for label in list.labels {
                                heading.push_str(&format!("\n  {label}"));
                            }
                            if !list.ids.is_empty() {
                                heading.push_str("\nEnter a number to resume, or /cancel.");
                            }
                            ui.note(&heading)?;
                        }
                        resume_choices = list.ids;
                    }
                    Err(error) => ui.note(&format!("[could not list sessions: {error:#}]"))?,
                }
                continue;
            }
            let selected = if action == "/new" {
                new_session(&store)
            } else if action == "/fork" {
                new_session(&store).and_then(|destination| {
                    let mut task = Command::new(&binary);
                    task.arg("--dir")
                        .arg(&workspace)
                        .arg("--session")
                        .arg(&current_session)
                        .arg("--fork-session")
                        .arg(&destination);
                    if let Some(index) = args.first() {
                        task.arg("--fork-at").arg(
                            index
                                .parse::<usize>()
                                .context("invalid user message index")?
                                .to_string(),
                        );
                    }
                    let result = task.stdin(Stdio::null()).output()?;
                    ensure!(
                        result.status.success(),
                        "{}",
                        String::from_utf8_lossy(&result.stderr).trim()
                    );
                    let _ = console_sessions::rename(
                        &store,
                        &destination,
                        &format!(
                            "{} (branch)",
                            console_sessions::title(&store, &current_session)
                        ),
                    );
                    Ok(destination)
                })
            } else {
                named_session(&store, args[0]).and_then(|path| {
                    ensure!(
                        fs::symlink_metadata(&path).is_ok_and(|attr| attr.is_file()),
                        "no saved session with that name in this workspace"
                    );
                    Ok(path)
                })
            };
            match selected {
                Ok(path) => {
                    #[cfg(unix)]
                    if path != current_session && ui.is_interactive() {
                        bridge.stop();
                        if let Some(host) = &shared {
                            host.state()?.foreground_share(None);
                        }
                        use super::share::{console, local::LocalClient};
                        let previous = shared.take();
                        ui.publisher = Default::default();
                        if let Some(dir) = console::directory(&store, &path)
                            && let Ok(client) = LocalClient::discover(&dir)
                            && client.request(super::share::Request::Status).is_ok()
                        {
                            let outcome =
                                console::attach(client, &mut ui, &path, &workspace, &cancelled);
                            ui.task_status(None, None, false)?;
                            ui.reset_tools()?;
                            ui.restore_transcript(&current_session, &workspace)?;
                            shared = previous;
                            if let Some(host) = &shared {
                                ui.publisher = host.publisher();
                            }
                            match outcome {
                                Ok(()) => ui.note("[left shared session]")?,
                                Err(error) => {
                                    ui.note(&format!("[shared session disconnected: {error:#}]"))?
                                }
                            }
                            continue;
                        }
                        match console::bind(&mut ui, &store, &path) {
                            Ok(host) => {
                                if let Some(h) = &host {
                                    h.state()?.attach_history(path.clone(), workspace.clone());
                                }
                                shared = host;
                            }
                            Err(error) => {
                                shared = previous;
                                if let Some(host) = &shared {
                                    ui.publisher = host.publisher();
                                }
                                ui.note(&format!("[session unchanged: {error:#}]"))?;
                                continue;
                            }
                        }
                    }
                    ui.reset_tools()?;
                    memory_draft.clear();
                    rewind_preview = None;
                    backend = without(&without(&backend, "--session"), "--session-name");
                    backend.extend(["--session".into(), path.to_string_lossy().into_owned()]);
                    terminals.disable_model();
                    #[cfg(unix)]
                    local_tickets.clear();
                    current_session = path;
                    ui.session_title(console_sessions::explicit_title(&store, &current_session))?;
                    session_elapsed = console_sessions::elapsed(&store, &current_session);
                    last_turn = None;
                    last_slots.borrow_mut().clear();
                    last_context.take();
                    last_resources.take();
                    if !ui.restore_transcript(&current_session, &workspace)? {
                        restore_input_history(&mut ui, &current_session)?;
                    }
                    let label = if action == "/new" {
                        "new session"
                    } else if action == "/fork" {
                        "forked conversation; workspace files unchanged"
                    } else {
                        "session"
                    };
                    ui.note(&format!(
                        "[{label}: {}; next task uses this conversation]",
                        console_sessions::title(&store, &current_session)
                    ))?;
                    if action == "/resume" {
                        if goal::is_open(&store, &current_session) {
                            ui.note("[open goal: /goal to inspect, /goal resume to continue]")?;
                        }
                        match console_sessions::recovery_notice(&current_session, &workspace) {
                            Ok(Some(notice)) => ui.note(&notice)?,
                            Ok(None) => {}
                            Err(_) => ui.note(
                                "[could not read session recovery status; no work was replayed]",
                            )?,
                        }
                    }
                    refresh_footer(&mut ui, &backend, &current_session)?;
                }
                Err(error) => ui.note(&format!("[session unchanged: {error:#}]"))?,
            }
            continue;
        }
        if command_name == Some("/rename") {
            let title = line.trim_start().strip_prefix("/rename").unwrap().trim();
            if title.is_empty() {
                ui.note("[usage: /rename TITLE]")?;
            } else {
                match console_sessions::rename(&store, &current_session, title) {
                    Ok(title) => {
                        ui.note(&format!("[session renamed: {title}]"))?;
                        ui.session_title(Some(title))?;
                        refresh_footer(&mut ui, &backend, &current_session)?;
                    }
                    Err(error) => ui.note(&format!("[session unchanged: {error:#}]"))?,
                }
            }
            continue;
        }
        if command_name == Some("/approval") {
            let selected = match &command[1..] {
                [] | ["status"] => None,
                ["auto"] => Some("auto"),
                ["ask"] => Some("ask"),
                _ => {
                    ui.note(
                        "[usage: /approval to show current mode, /approval ask|auto to change it]",
                    )?;
                    continue;
                }
            };
            if let Some(selected) = selected {
                #[cfg(unix)]
                if selected == "auto" && !allow_all && share_requires_ask(bridge.access()) {
                    ui.note("[This Share permission requires ask. Use /share stop, review queued work, then /approval auto.]")?;
                    continue;
                }
                approval::set_mode(&mode, selected)?;
                #[cfg(unix)]
                if selected == "ask"
                    && let Some(host) = &shared
                {
                    host.state()?.revoke_control_tasks();
                }
                refresh_footer(&mut ui, &backend, &current_session)?;
            }
            ui.note(&format!(
                "[mode: {}; auto may allow actions without asking; shell is NOT sandboxed]",
                approval::mode(&mode)?
            ))?;
            if selected.is_some() && approval.load(Ordering::Acquire) {
                ui.note("[current approval still needs /approve or /deny; new mode applies to subsequent requests]")?;
            }
            continue;
        }
        #[cfg(unix)]
        if bridge.access().is_some()
            && !exiting
            && !approval.load(Ordering::Acquire)
            && memory_draft.is_empty()
            && (!line.starts_with('/') || line.starts_with("/queue "))
            && let Some(host) = &shared
        {
            let input = crate::share::Input {
                id: uuid::Uuid::new_v4(),
                intent: crate::share::Intent::FollowUp,
                text: line.strip_prefix("/queue ").unwrap_or(&line).to_owned(),
                model: None,
                png: None,
            };
            let id = input.id;
            let result = host.state()?.submit(input);
            if let Err(e) = result {
                ui.note(&format!("[not queued: {e}]"))?;
            } else if allow_all {
                local_tickets.insert(id);
            }
            continue;
        }
        if ["/approve", "/deny"].contains(&line.as_str())
            || (approval.load(Ordering::Acquire)
                && ["y", "n"].contains(&line.to_lowercase().as_str()))
        {
            if approval.swap(false, Ordering::AcqRel) {
                if let Some(input) = running
                    .as_mut()
                    .and_then(|r| r.child.inner().stdin.as_mut())
                {
                    let allow = ["/approve", "y", "Y"].contains(&line.as_str());
                    #[cfg(unix)]
                    let allow = if let Some(host) = &shared {
                        host.state()?.local_approval(allow)
                    } else {
                        allow
                    };
                    input.write_all(if allow { b"y\n" } else { b"n\n" })?;
                    input.flush()?;
                }
            } else {
                ui.note("[no pending approval]")?;
            }
        } else if line == "/exit" {
            exiting = true;
            followups.clear();
            ui.note("[exit requested; queued follow-ups discarded, current task will finish]")?;
        } else if exiting {
            ui.note("[exiting; only approvals are accepted]")?;
        } else if let Some(text) = line.strip_prefix("/queue ") {
            followups.push_back(text.to_owned().into());
            ui.note("[follow-up queued]")?;
        } else if line.starts_with('/') && !line.starts_with("/steer ") {
            ui.note("[invalid slash command arguments; type /help]")?;
        } else if running.is_some() || line.starts_with("/steer ") {
            let (_, count) =
                steering::enqueue_local(&inbox, line.strip_prefix("/steer ").unwrap_or(&line))?;
            #[cfg(unix)]
            if let Some(host) = &shared {
                host.state()?.emit(crate::share::HostEvent::User {
                    user: line.to_string(),
                })?;
            }
            ui.note(&format!(
                "[steering queued: {count}; checked at the next tool or model boundary]"
            ))?;
            if running.is_none() && followups.is_empty() {
                followups.push_back("Continue with the queued steering instructions.".into());
            }
        } else {
            let mut task = Task::from(line);
            match memory_draft.take(&paths, &backend, &mut ui) {
                Ok(ids) => task.memory = ids,
                Err(_) => {
                    let mut draft = VecDeque::from([task]);
                    restore_drafts(&mut ui, &mut draft)?;
                    held.append(&mut draft);
                    continue;
                }
            }
            followups.push_back(task);
        }
    }
    Ok(status)
}

#[cfg(test)]
mod composer_tests;
