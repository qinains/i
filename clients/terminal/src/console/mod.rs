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
mod storage;
use launch::{manifest, validate_args};

mod footer;
mod timing;
#[cfg(unix)]
mod upgrade;
use timing::{TurnTiming, elapsed_label, idle_labels, remember_turn};

use i_services::terminal as background;
mod commands;
pub(crate) mod goal;
mod process;
mod questions;
use process::Running;
#[cfg(test)]
use process::task_command;
pub(crate) use process::tool_phase_label;
#[cfg(test)]
pub(crate) use process::{RunSignals, ToolClock, relay};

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

mod activity;
mod dashboard;
mod dialogue;
mod events;
mod git;
mod improve;
mod inspection;
mod lifecycle;
#[cfg(target_os = "macos")]
mod login;
mod queue;
mod repeat;
mod sessions;
#[cfg(unix)]
mod shared_events;
pub(crate) use dashboard::open_url;
mod drafts;
use drafts::*;

fn valid_session_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-_".contains(&c))
}
mod settings;
#[cfg(test)]
use settings::config_options;
mod policy;
#[cfg(unix)]
use policy::share_requires_ask;
fn named_session(store: &Path, name: &str) -> Result<PathBuf> {
    ensure!(valid_session_name(name), "invalid session name");
    state::inside(store, &Path::new("sessions").join(format!("{name}.json")))
}
fn new_session(store: &Path) -> Result<PathBuf> {
    named_session(store, &format!("console-{}", uuid::Uuid::new_v4().simple()))
}

fn resume_session(store: &Path, id: &str) -> Result<PathBuf> {
    let exact = named_session(store, id)?;
    let saved = |p: &Path| fs::symlink_metadata(p).is_ok_and(|attr| attr.is_file());
    if matches!(id.len(), 32 | 36)
        && let Ok(uuid) = uuid::Uuid::parse_str(id)
    {
        let generated = named_session(store, &format!("console-{}", uuid.simple()))?;
        if saved(&generated) {
            ensure!(
                !saved(&exact),
                "ambiguous session ID; use the full console- name or start --session-name NAME"
            );
            return Ok(generated);
        }
    }
    ensure!(
        saved(&exact),
        "no saved session with that name in this workspace"
    );
    Ok(exact)
}

fn short_session(name: &str) -> &str {
    name.strip_prefix("console-")
        .filter(|id| {
            id.len() == 32
                && id
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        })
        .unwrap_or(name)
}

pub fn resume_args(args: &[String]) -> Result<Vec<String>> {
    let (id, flags) = args
        .split_first()
        .context("usage: i resume ID [--allow-all] [-C DIR]")?;
    ensure!(
        valid_session_name(id) && !id.starts_with('-'),
        "expected a session ID or name"
    );
    let mut rest = flags;
    while let Some((flag, tail)) = rest.split_first() {
        rest = match flag.as_str() {
            "--allow-all"
            | "--ask"
            | "--allow-unsandboxed-shell"
            | "--no-logo"
            | "--no-statusline" => tail,
            "-C" | "--dir" | "--config" | "--model" | "-m" | "--effort" | "--timeout"
                if !tail.is_empty() && !tail[0].starts_with('-') =>
            {
                &tail[1..]
            }
            _ => anyhow::bail!("unexpected resume option: {flag}"),
        };
    }
    let root = option(flags, "-C")
        .or_else(|| option(flags, "--dir"))
        .unwrap_or_else(|| ".".into());
    let workspace = dunce::canonicalize(root)?;
    let (_, store) = AppPaths::desktop()?.workspace(&workspace, None)?;
    let path = resume_session(&store, id)?;
    let mut start = flags.to_vec();
    start.push(format!(
        "--session-name={}",
        console_sessions::name(&path).context("invalid session name")?
    ));
    Ok(start)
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
    let words: Vec<_> = text.split_whitespace().take(3).collect();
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
fn reflection_when_idle(text: &str, busy: bool) -> Result<Option<Vec<String>>> {
    let args = reflection_args(text)?;
    ensure!(
        args.is_none() || !busy,
        "reflection requires an idle console with no pending approvals or queued work"
    );
    Ok(args)
}
pub fn plugin_failure(error: &anyhow::Error) -> Option<&'static str> {
    error
        .is::<super::connections::InvalidNativePluginRecord>()
        .then(|| crate::labels::ACTIVITY.invalid_plugin.as_str())
}

fn show_connection_message(
    ui: &mut Ui,
    menu: &super::connections::Menu,
    paths: &AppPaths,
    backend: &[String],
    message: &str,
) -> io::Result<()> {
    if ui.is_interactive()
        && let Some(picker) = menu.picker(
            paths,
            backend,
            crate::labels::UI.timing.goal.starts_with('目'),
        )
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
    let Ok(paths) = AppPaths::desktop() else {
        return run_inner(args);
    };
    state::storage::with_reserve(&paths.cache_dir, || run_inner(args))
}

fn run_inner(args: &[String]) -> Result<i32> {
    #[cfg(unix)]
    {
        let mut restart = None;
        let code = console_run(args, &mut restart)?;
        if let Some((watch, options)) = restart {
            return watch.restart(options);
        }
        Ok(code)
    }
    #[cfg(not(unix))]
    console_run(args)
}

fn console_run(
    args: &[String],
    #[cfg(unix)] restart: &mut Option<(upgrade::Watch, Vec<String>)>,
) -> Result<i32> {
    #[cfg(target_os = "macos")]
    let recovery = match args {
        [flag] if flag == "--login-restore" => return login::open_windows(),
        [flag] => flag
            .strip_prefix("--login-ticket=")
            .map(login::claim)
            .transpose()?,
        _ => None,
    };
    #[cfg(target_os = "macos")]
    let args = recovery.as_ref().map_or(args, |r| r.args.as_slice());
    #[cfg(unix)]
    let mut upgrade = upgrade::Watch::new();
    #[cfg(unix)]
    let (handoff, args) = match args.split_first() {
        Some((arg, rest)) if arg.starts_with("--upgrade-goal=") => {
            (arg.strip_prefix("--upgrade-goal="), rest)
        }
        _ => (None, args),
    };
    if args.iter().any(|arg| arg == "--help") {
        eprintln!(
            "lninl / i console: i-plugins console [--bin PATH] [--task TEXT] [--no-logo] [--no-statusline] [--ask] [--allow-unsandboxed-shell | --allow-all] [i options]\n/new starts a new conversation; /resume [NAME] lists or resumes workspace sessions; /approval ask|auto switches policy; Esc twice stops the current task; /exit finishes; Ctrl-C clears the draft, or exits if empty."
        );
        return Ok(0);
    }
    validate_args(args)?;
    let initial_task = option(args, "--task");
    #[cfg(unix)]
    let initial_task = if super::share::commands::background()
        && env::var("I_SHARE_BACKGROUND").as_deref() == Ok("owner-task")
    {
        ensure!(
            initial_task.is_none() && env::var_os("I_CONSOLE_SHARED_TASK").is_none(),
            "conflicting task origin"
        );
        Some(super::share::commands::owner_task(std::io::stdin().lock())?)
    } else {
        initial_task
    };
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
    ensure!(
        !backend
            .iter()
            .any(|arg| arg.split('=').next() == Some("--agent-mode")),
        "--agent-mode applies to a single CLI task; use /agent in the console"
    );
    let auto = |arg: &str| matches!(arg, "--yolo" | "--dangerously-skip-permissions");
    let policy = policy::LaunchPolicy::from_args(&backend);
    let allow_all = policy.allow_all;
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
    storage::startup(&paths);
    let (_, store) = paths.workspace(&workspace, None)?;
    let sessions = state::inside(&store, Path::new("sessions"))?;
    let reopen_session =
        option(&backend, "--session-name").is_some() || option(&backend, "--session").is_some();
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
    let directory = state::storage::stage(|| {
        fs::create_dir_all(&paths.runtime_dir)?;
        Ok(tempfile::tempdir_in(&paths.runtime_dir)?)
    })?;
    let mut inbox = steering::session_path(&store, &current_session)?;
    let mode = directory.path().join("approval-mode.json");
    let initial_mode = policy.mode(&store, &sessions, &current_session);
    approval::set_mode(&mode, &initial_mode)?;
    let path = directory.path().join("plugins.json");
    let plugin_source = backend.clone();
    let (initial, external) = manifest(&plugin_source, &inbox, &mode, &paths)?;
    if external {
        launch::replace_plugins(&validator, &path, initial, false)?;
    } else {
        state::storage::stage(|| Ok(fs::write(&path, serde_json::to_vec(&initial)?)?))?;
    }
    backend = without(&backend, "--plugins");
    backend.extend(["--plugins".into(), path.to_string_lossy().into_owned()]);
    let cancelled = Arc::new(AtomicBool::new(false));
    let signal = cancelled.clone();
    ctrlc::set_handler(move || signal.store(true, Ordering::Release))?;
    let settings = statusline::Layout::load(&paths.config_dir);
    let mut ui = Ui::new(
        settings
            .as_ref()
            .map(|layout| layout.screen)
            .unwrap_or_default(),
    )?;
    ui.set_workspace(&workspace, &paths.cache_dir);
    ui.set_notes_roots(&store, &paths.data_dir);
    ui.notification_session(&current_session);
    if !args.iter().any(|arg| arg == "--no-logo") {
        if ui.is_interactive() {
            // Paint before restoring history, including on `i resume`.
            ui.note(&brand::welcome(ui.color_enabled()))?;
        } else {
            ui.note(&brand::banner())?;
        }
    }
    if !ui.is_interactive() {
        ui.note(&format!("[session: {}]", current_session.display()))?;
    }
    ui.session_title(console_sessions::terminal_title(&store, &current_session))?;
    ui.refresh_program_title(false)?;
    let layout = RefCell::new(match settings {
        Ok(layout) => layout,
        Err(error) => {
            ui.note(&format!("[statusline config ignored: {error:#}]"))?;
            statusline::Layout::default()
        }
    });
    ui.apply_appearance(&layout.borrow())?;
    let meters = RefCell::new(activity::Meters::default());
    let quota = RefCell::new(Vec::<codex_usage::Window>::new());
    let mut usage = commands::usage::Usage::default();
    let footer = RefCell::new(footer::Snapshot::default());
    let update_footer = |ui: &mut Ui,
                         backend: &[String],
                         session: &Path,
                         event: footer::Event|
     -> Result<()> {
        if statusline_enabled && ui.is_interactive() {
            let mut snapshot = footer.borrow_mut();
            if snapshot.refresh(event) {
                let (model, effort, connection_plugin) =
                    super::model_settings::selection(&paths, backend).unwrap_or_default();
                snapshot.update(event, model, effort, json!({
                    "project": workspace.file_name().and_then(|name|name.to_str()),
                    "git": layout.borrow().bottom.contains(&statusline::Bottom::Git).then(|| git::branch(&workspace)),
                    "session": console_sessions::title(&store, session),
                    "approval": approval::mode(&mode)?,
                    "show_provider_stats": connection_plugin,
                    "cache_last_request": layout.borrow().cache_last_request,
                }));
            }
            ui.footer(snapshot.items(&meters.borrow(), &quota.borrow(), &layout.borrow().bottom))?;
        }
        Ok(())
    };
    let refresh_footer = |ui: &mut Ui, backend: &[String], session: &Path| {
        update_footer(ui, backend, session, footer::Event::Change)
    };
    let mut queue = queue::Queue::new(initial_task);
    let mut lifecycle = lifecycle::Lifecycle::new();
    let mut approval_failed = false;

    let mut inspection = inspection::Inspection::default();

    let mut goal_running = false;
    let mut goal_timer = goal::timer(&store, &current_session);
    // Promotion during an existing turn counts only time after adoption.
    let mut goal_offset = Duration::ZERO;
    let mut repeat = repeat::Repeat::default();
    let mut terminals = background::Terminals::default();
    let mut connections = super::connections::Menu::default();
    if ui.is_interactive() && !queue.ready() {
        connections.maintain(&paths, &backend);
    }
    let mut resume_choices: Vec<String> = Vec::new();
    let mut memory_choices: Vec<String> = Vec::new();
    let mut settings = settings::Menu::new(&workspace);
    let mut prompt = improve::Editor::new(&workspace);
    let mut memory_draft = MemoryDraft::default();
    let mut rewind_preview: Option<(PathBuf, String)> = None;
    let mut goal_draft: Option<String> = None;
    let mut session_elapsed = console_sessions::elapsed(&store, &current_session);
    let mut last_turn: Option<TurnTiming> = None;
    let approval = Arc::new(AtomicBool::new(false));
    let mut launcher = process::Launcher {
        binary: &binary,
        runtime: directory.path(),
        inbox: inbox.clone(),
        session: current_session.clone(),
        goal: None,
        share: None,
        approval: &approval,
    };
    let mut disk = storage::Gate::default();

    if !ui.is_interactive() {
        ui.note("Type a task; /help lists commands.")?;
        ui.note(&format!(
            "[mode: {initial_mode}; auto may allow actions without asking; shell is NOT sandboxed]"
        ))?;
    }
    // Never trust a client-supplied origin or persist an approval across restarts.
    #[cfg(unix)]
    let mut local_tickets = std::collections::HashSet::new();
    let shell_opt_in = policy.shell_opt_in;
    if ui.is_interactive() {
        let access = if allow_all && initial_mode == "auto" {
            "--allow-all · Local + Share Control auto-approved"
        } else if initial_mode == "ask" {
            "Ask before running tools"
        } else if shell_opt_in {
            "Auto · Shell may run without asking"
        } else {
            "Auto · Some tools run without asking"
        };
        ui.note(&format!("  {access} · Shell not sandboxed"))?;
    } else if allow_all {
        ui.note("[--allow-all: auto pre-approves new local calls (including unsandboxed Shell) and paired Share Control tasks. Denials and shared safeguards still apply. /approval ask restores prompts.]")?;
    } else if shell_opt_in {
        ui.note("[unsandboxed Shell can run without a prompt in auto mode; explicit policy still applies]")?;
    }
    let mut display_watch = i_session::session_log::DisplayWatch::new(&current_session);
    let mut next_sync = Instant::now() + Duration::from_secs(2);
    if reopen_session {
        ui.restore_transcript(&current_session, &workspace)?;
    }
    refresh_footer(&mut ui, &backend, &current_session)?;
    #[cfg(unix)]
    let mut shared = {
        use super::share::console::{self, Destination};
        match console::prepare(&ui, &store, &current_session, &workspace, !queue.ready())? {
            Destination::Guest(client, status) => {
                console::attach(
                    client,
                    status,
                    &mut ui,
                    &current_session,
                    &workspace,
                    &cancelled,
                )?;
                return Ok(0);
            }
            Destination::Owner(host) => {
                ui.publisher = host.as_ref().map(|h| h.publisher()).unwrap_or_default();
                host
            }
        }
    };
    let mut _inbox_owner = steering::claim(&inbox)?;
    queue.recover(&mut ui, &inbox, &current_session)?;
    #[cfg(unix)]
    let mut bridge = super::share::commands::Bridge::default();
    #[cfg(target_os = "macos")]
    let mut login_ticket = None;
    #[cfg(target_os = "macos")]
    let login_enabled = ui.is_interactive() && login::enabled(args);
    #[cfg(target_os = "macos")]
    if let Some(recovery) = recovery.as_ref().filter(|_| !queue.has_held()) {
        ensure!(ui.is_interactive(), "login recovery requires a terminal");
        match recovery.continuation(&store, &current_session, &workspace) {
            Ok((task, goal)) => {
                if goal {
                    goal_running = true;
                }
                queue.push(task);
                ui.note("[Login recovery · continuing from checkpoint · approvals required]")?;
            }
            Err(_) => ui.note("[Login recovery · review /recover before continuing]")?,
        }
    }
    #[cfg(unix)]
    if let Some(expected) = handoff {
        match goal::handoff(&store, &current_session, &workspace) {
            Ok((token, task)) if token == expected && !queue.busy() => {
                goal_running = true;
                queue.push(task);
                ui.note("[CLI updated · continuing goal]")?;
            }
            _ => ui.note("[Goal handoff unavailable · review /recover and /goal]")?,
        }
    }
    if reopen_session && !queue.ready() && current_session.is_file() {
        if let Some(line) = super::session_meter::Totals::last_recorded(&current_session) {
            ui.note(&line)?;
        }
        match console_sessions::interrupted_at_open(&current_session, &workspace) {
            Ok(true) => {
                ui.note("[Interrupted turn · /recover to inspect · no commands replayed]")?;
                match questions::review(
                    &current_session,
                    &workspace,
                    &queue,
                    (!allow_all).then_some(&mode),
                ) {
                    Ok((Some(notice), _)) => ui.note(&notice)?,
                    Ok((None, _)) => {}
                    Err(_) => ui.note("[Recovery details unavailable · review /history]")?,
                }
                if goal::is_open(&store, &current_session) {
                    ui.note("[Open goal · review /goal and /history before /goal resume]")?;
                }
                refresh_footer(&mut ui, &backend, &current_session)?;
            }
            Err(_) => ui.note("[Recovery status unavailable · /recover to inspect]")?,
            Ok(false) if goal::is_open(&store, &current_session) => {
                if ui.is_interactive() && !queue.has_held() {
                    goal::menu(
                        &mut ui,
                        goal::saved(&store, &current_session)?.as_ref(),
                        false,
                        false,
                        None,
                    )?;
                } else {
                    ui.note(&crate::labels::GOAL.reopened)?;
                }
            }
            Ok(false) => {}
        }
    }
    #[cfg(unix)]
    if let Some(host) = &shared
        && super::share::commands::background()
    {
        host.state()?.install_jobs(Box::new(background::Detached {
            workspace: workspace.clone(),
            jobs: Default::default(),
        }));
    }
    loop {
        if !lifecycle.active()
            && !queue.busy()
            && ui.can_sync_history()
            && Instant::now() >= next_sync
        {
            next_sync = Instant::now() + Duration::from_secs(2);
            if display_watch.changed(&current_session) {
                ui.restore_transcript(&current_session, &workspace)?;
                refresh_footer(&mut ui, &backend, &current_session)?;
            }
        }
        if prompt.poll(&mut ui).is_err() {
            prompt.cancel();
            ui.close_picker()?;
            ui.inspect(
                &crate::labels::PROMPT["improve"],
                &crate::labels::PROMPT["error"],
            )?;
        }
        if let Some(task) = lifecycle.current() {
            queue.feedback.acknowledge(task);
        }
        inspection.sync(&current_session, || meters.borrow().detail());
        #[cfg(unix)]
        if let Some(host) = &shared {
            let notice = {
                let mut state = host.state()?;
                state.set_goal_running(goal_running && lifecycle.active());
                state.goal_notice()
            };
            if let Some(notice) = notice {
                ui.note(&notice)?;
            }
        }
        commands::work::poll_terminals(&mut ui, &mut terminals, &mut lifecycle, &workspace)?;
        if let Some(task) = lifecycle.current() {
            task.show_tools(&mut ui)?;
        }
        ui.drain()?;
        #[cfg(unix)]
        if (shared_events::SharedEvents {
            shared: &shared,
            bridge: &mut bridge,
            mode: &mode,
            inbox: &inbox,
            approval: &approval,
            local_tickets: &mut local_tickets,
        })
        .poll(&mut ui, &mut lifecycle, &mut queue, &backend)?
        {
            break;
        }
        if usage.poll(&mut ui, &current_session, &quota)? {
            refresh_footer(&mut ui, &backend, &current_session)?;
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
        if !approval_failed
            && approval.load(Ordering::Acquire)
            && let Some(task) = lifecycle.current_mut()
            && task.draft.as_ref().is_some_and(|draft| draft.live_input)
            && let Some(input) = task.child.inner().stdin.as_mut()
        {
            match task.signals.supersede_approval(&approval, &inbox, input) {
                Ok(true) => {
                    ui.note("[Approval superseded by new instructions; tool not started]")?
                }
                Ok(false) => {}
                Err(_) => approval_failed = true,
            }
        }
        ui.approval_pending(approval.load(Ordering::Acquire))?;
        if cancelled.load(Ordering::Acquire) {
            if let Some(task) = lifecycle.current() {
                // Cancellation itself must not depend on writable storage.
                let _ = steering::publish(
                    &inbox,
                    i_protocol::harness::HarnessEvent::CancellationRequested,
                );
                remember_turn(
                    &store,
                    &current_session,
                    &mut session_elapsed,
                    task.timing(),
                );
            }
            return Ok(130);
        }
        // An undeliverable decision must take the interrupt path even if the
        // worker exited successfully in the meantime. Never retry the write.
        if !approval_failed && let Some(mut task) = lifecycle.poll()? {
            display_watch = i_session::session_log::DisplayWatch::new(&current_session);
            #[cfg(target_os = "macos")]
            drop(login_ticket.take());
            let status = lifecycle.status;
            if status != 0 {
                repeat.stop(&mut ui)?;
            }
            #[cfg(unix)]
            if status != 0
                && let Some(watch) = &mut upgrade
                && watch.scheduled
            {
                watch.scheduled = false;
                ui.note("[Upgrade deferred · review /recover before Ctrl+G]")?;
            }
            queue.feedback.acknowledge(&task);
            queue.feedback.finished();
            task.show_tools(&mut ui)?;
            ui.interrupt_tools();

            meters.borrow_mut().observe(&task, true);
            let completed = remember_turn(
                &store,
                &current_session,
                &mut session_elapsed,
                task.timing(),
            );
            last_turn = Some(completed);
            let goal_delta = completed
                .elapsed
                .saturating_sub(std::mem::take(&mut goal_offset));
            if goal_running {
                goal_timer.get_or_insert_default().advance(goal_delta);
            }
            let rejected_draft = (status != 0
                && !lifecycle.exiting
                && !task
                    .draft
                    .as_ref()
                    .is_some_and(|t| t.followup_id.is_some() && t.held_input.is_some())
                && task.signals.draft_context_limit.load(Ordering::Acquire))
            .then(|| task.draft.take())
            .flatten();
            let proposed_goal = if status == 0
                && !lifecycle.exiting
                && task.draft.as_ref().is_some_and(process::goal_draft_allowed)
            {
                task.signals.goal_draft.lock().unwrap().take()
            } else {
                None
            };
            let amendment = proposed_goal.is_some()
                && task
                    .draft
                    .as_ref()
                    .is_some_and(|draft| i_protocol::goal_input::amendment_candidate(&draft.text));
            let auto_start = task
                .draft
                .as_ref()
                .is_some_and(|draft| i_protocol::goal_input::proposal_auto_start(&draft.text));
            let goal_resources = *task.signals.resources.lock().unwrap();
            inspection.observe_network(&current_session, *task.signals.network.lock().unwrap());
            let revised = task.signals.goal_revised.load(Ordering::Acquire);
            if let Some(notice) = task.signals.questions.lock().unwrap().notice() {
                ui.choice_note(&notice)?;
            }
            let unresolved_questions = task.signals.questions.lock().unwrap().requires_answer();
            let unknown = status != 0 && task.signals.submission_unknown.load(Ordering::Acquire);
            let invalid = status != 0 && task.signals.invalid_response.load(Ordering::Acquire);
            // A piped /queue is a separate explicit submission, not a retry.
            // Only drain it after a closed batch with no unresolved execution.
            if status != 0 && queue.ready() {
                let safe_batch = task.signals.step_limit.load(Ordering::Acquire)
                    && !ui.is_interactive()
                    && !goal_running
                    && !unknown
                    && !invalid
                    && !unresolved_questions
                    && i_session::session_log::index::Index::shared(
                        &current_session,
                        Some(&workspace),
                    )
                    .is_ok_and(|idx| {
                        idx.metadata["journal"].is_null()
                            && idx
                                .len()
                                .checked_sub(1)
                                .is_some_and(|n| idx.is_tool_output(n))
                    });
                if !safe_batch {
                    queue.release_followups();
                }
            }
            drop(task);
            usage.turn_finished();
            ui.disarm_escape();
            let finished_goal = std::mem::take(&mut goal_running);
            ui.drain()?;
            #[cfg(unix)]
            if let Some(host) = &shared {
                if let (Some(resources), Some(timing)) = (meters.borrow().resources, last_turn) {
                    host.state()?.emit(crate::share::HostEvent::Meter {
                        meter: resources.share_meter(timing.elapsed, &meters.borrow().slots),
                    })?;
                }
                host.session().finish(status, &inbox)?;
            }
            if !finished_goal {
                if status == 0 && !lifecycle.exiting {
                    queue.settle(&inbox, &current_session, true)?;
                } else {
                    queue.recover(&mut ui, &inbox, &current_session)?;
                }
            }
            ui.task_status(
                None,
                timing::with_goal(
                    &layout.borrow(),
                    idle_labels(session_elapsed, last_turn),
                    goal_timer,
                ),
                false,
            )?;

            if let Some(text) = proposed_goal {
                let mut started = false;
                let idle = !finished_goal
                    && !lifecycle.eof
                    && !queue.busy()
                    && !approval.load(Ordering::Acquire)
                    && memory_draft.is_empty()
                    && !steering::has_pending(&inbox)?;
                #[cfg(unix)]
                let idle = idle && bridge.access().is_none();
                if auto_start && idle {
                    match goal::command(
                        &store,
                        &current_session,
                        &workspace,
                        goal::Request::Promote(&text),
                        false,
                    ) {
                        Ok((message, Some(next))) => {
                            ui.note(&format!("[AI goal created and started]\n{text}\n{message}"))?;
                            goal_running = true;
                            queue.push(next);
                            goal_timer = Some(Default::default());
                            started = true;
                        }
                        Ok((message, None)) => ui.note(&message)?,
                        Err(error) => ui.note(&format!("[goal not started: {error:#}]"))?,
                    }
                }
                if amendment {
                    if matches!(goal::saved(&store,&current_session),Ok(Some(g)) if !g.done && g.verification.is_none())
                    {
                        ui.note(&format!("[Amendment draft · not applied]\n{text}\n[/goal · edit amendment draft, then submit to apply]"))?;
                        goal_draft = Some(text);
                    } else {
                        ui.note("[No editable goal; amendment not applied or promoted]")?;
                    }
                } else if !started {
                    ui.note(&format!(
                        "[AI goal draft · not started]\n{text}\n[Type /goal to review the draft. Select Start draft to run it.]"
                    ))?;
                    goal_draft = Some(text);
                }
            }
            approval.store(false, Ordering::Release);
            if status == 0
                && !finished_goal
                && !lifecycle.exiting
                && steering::pending(&inbox)?
                    .iter()
                    .any(|item| item["local"] == true)
            {
                queue.continue_pending();
            } else if let Some(mut draft) =
                rejected_draft.and_then(|task| queue.rejected_draft(task))
            {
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
                queue.reject(rejected);
            } else if status != 0 && !unknown && !invalid {
                ui.note(&format!(
                    "[Turn failed: {status}; no automatic task replay; enter a task to continue]"
                ))?;
            }
            if unknown {
                ui.note(goal::submission_notice())?;
            } else if invalid {
                ui.note(goal::response_notice())?;
            }
            if finished_goal {
                let queued = queue.busy();
                #[cfg(unix)]
                let queued = queued
                    || match &shared {
                        Some(host) => host.state()?.has_queued(crate::share::Intent::FollowUp),
                        None => false,
                    };
                let end = if status == 0 {
                    let can_continue = !lifecycle.exiting && !lifecycle.eof && !queued;
                    if unresolved_questions {
                        goal::End::Paused("unanswered user question; review before resuming")
                    } else if revised {
                        goal::End::Revised { can_continue }
                    } else {
                        goal::End::Completed { can_continue }
                    }
                } else {
                    goal::End::Paused(if unknown {
                        goal::UNKNOWN_SUBMISSION
                    } else if invalid {
                        goal::INVALID_RESPONSE
                    } else {
                        "task failed; review /recover before resuming"
                    })
                };
                match goal::finish(
                    &store,
                    &current_session,
                    &workspace,
                    end,
                    goal_delta,
                    goal_resources,
                    Some(&inbox),
                ) {
                    Ok(Some(next)) => {
                        goal_running = true;
                        queue.push(next);
                    }
                    Ok(None) => {}
                    Err(error) => ui.note(&format!("[goal paused: {error:#}]"))?,
                }
                goal_timer = goal::timer(&store, &current_session);
                if !goal_running {
                    if let Ok(Some(g)) = goal::saved(&store, &current_session) {
                        ui.note(&goal::stop_notice(&g))?;
                        ui.goal_outcome(g.done)?;
                    } else {
                        ui.goal_outcome(false)?;
                    }
                }
            } else if !goal_running {
                ui.turn_outcome(status == 0)?;
            }
            if finished_goal {
                queue.recover(&mut ui, &inbox, &current_session)?;
            }
            if status == 0 {
                ui.finish_tool_turn()?;
            } else {
                ui.finish_tool_changes()?;
            }
            let _ = console_sessions::remember_title(&store, &current_session);
            update_footer(&mut ui, &backend, &current_session, footer::Event::Finish)?;
        }
        #[cfg(unix)]
        if !lifecycle.active()
            && !lifecycle.exiting
            && !lifecycle.eof
            && (goal_running || !queue.busy())
            && upgrade
                .as_ref()
                .is_some_and(|w| w.scheduled && w.confirmed())
            && !approval.load(Ordering::Acquire)
            && !connections.working()
            && !connections.awaits_choice()
            && !usage.working()
            && terminals.count() == 0
            && bridge.access().is_none()
            && memory_draft.is_empty()
            && ui.upgrade_idle()
            && steering::pending(&inbox)?.is_empty()
        {
            let mut options = upgrade::resume(
                args,
                &backend,
                &current_session,
                approval::mode(&mode)? != "auto",
            )?;
            let ready = if goal_running {
                match goal::handoff(&store, &current_session, &workspace) {
                    Ok((token, task)) if queue.only_goal(&task) => {
                        options.insert(0, format!("--upgrade-goal={token}"));
                        true
                    }
                    _ => false,
                }
            } else {
                true
            };
            if ready
                && match &shared {
                    Some(host) => host.session().stop_for_upgrade()?,
                    None => true,
                }
            {
                *restart = Some((upgrade.take().unwrap(), options));
                return Ok(0);
            }
        }
        if let Some(task) = lifecycle.current() {
            usage.tools(task.signals.completed_tools.swap(0, Ordering::Relaxed));
        }
        usage.schedule(
            &paths,
            &backend,
            connections.working() || connections.awaits_choice(),
            statusline_enabled
                && ui.is_interactive()
                && !lifecycle.exiting
                && !lifecycle.eof
                && layout.borrow().bottom.contains(&statusline::Bottom::Quota),
        );
        if !lifecycle.active() {
            if lifecycle.drained(queue.ready()) {
                break;
            }
            #[cfg(unix)]
            if repeat.enabled()
                && let Some(host) = &shared
                && host.state()?.has_queued(crate::share::Intent::FollowUp)
            {
                repeat.stop(&mut ui)?;
            }
            if queue.busy() || lifecycle.exiting || lifecycle.eof || goal_running {
                repeat.stop(&mut ui)?;
            } else if let Some((text, remaining)) = repeat.next() {
                ui.note(&format!("> {text}  [/continue ×{remaining}]"))?;
                queue.push(text.into());
            }
            if let Some(_pending_task) = queue.front()
                && let Some((owner, task_args)) = disk.acquire(&paths, &store, &mut ui, || {
                    let owner = launcher.lease()?;
                    let args = backend.clone();
                    #[cfg(unix)]
                    let args = {
                        let mut args = args;
                        launcher.share = shared_events::begin(
                            _pending_task,
                            &mut args,
                            &shared,
                            &bridge,
                            &mode,
                            allow_all,
                        )?;
                        args
                    };
                    Ok((owner, args))
                })?
                && let Some(mut task) = queue.dispatch(&inbox)?
            {
                ui.disarm_escape();
                #[cfg(unix)]
                let local = task.submission.is_none() && bridge.access().is_none();
                #[cfg(not(unix))]
                let local = true;
                task.live_input =
                    local && ui.is_interactive() && !lifecycle.eof && task.memory.is_empty();
                if task.live_input {
                    connections.maintain(&paths, &backend);
                }
                task.terminal = terminals.model_enabled()
                    && ui.is_interactive()
                    && !lifecycle.eof
                    && task.memory.is_empty();
                #[cfg(unix)]
                if task.submission.is_some() || bridge.access().is_some() {
                    task.terminal = false;
                }
                ui.begin_tool_turn()?;
                meters.borrow_mut().clear();
                update_footer(&mut ui, &task_args, &current_session, footer::Event::Start)?;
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
                let closed = lifecycle.eof;
                #[cfg(target_os = "macos")]
                if login_enabled
                    && local
                    && !closed
                    && task.memory.is_empty()
                    && task.images.is_empty()
                    && task.verification.is_none()
                    && current_session.parent() == Some(&sessions)
                {
                    match state::storage::stage(|| {
                        login::arm(
                            &paths,
                            &workspace,
                            &current_session,
                            &task.text,
                            goal_running,
                        )
                    }) {
                        Ok(ticket) => login_ticket = Some(ticket),
                        Err(error) if state::storage::full(&error) => ui.note(&format!(
                            "[{} · Login recovery unavailable for this turn]",
                            crate::labels::ACTIVITY.storage
                        ))?,
                        Err(_) => ui.note("[Login recovery unavailable for this turn]")?,
                    }
                }
                goal_draft = None;
                launcher.goal = if task.goal_tools {
                    goal::saved(&store, &current_session)?
                        .as_ref()
                        .map(i_services::goal::Goal::event_binding)
                } else {
                    None
                };
                lifecycle.launch(|| {
                    launcher.start(
                        owner,
                        &task_args,
                        task,
                        closed,
                        &ui,
                        inspection.capture(&current_session),
                    )
                })?;
            }
        }
        let backing_off = lifecycle.current().is_some_and(Running::backing_off);
        if let Some(notice) = lifecycle
            .current()
            .and_then(|task| task.signals.questions.lock().unwrap().notice())
        {
            repeat.stop(&mut ui)?;
            ui.choice_note(&notice)?;
        }
        let question = lifecycle
            .current()
            .and_then(|task| task.signals.question.lock().unwrap().snapshot());
        ui.local_question = question.is_some();
        if let Some(PickerKind::AsyncQuestion(id)) = ui.picker_kind()
            && (question.is_some()
                || approval.load(Ordering::Acquire)
                || !lifecycle
                    .current()
                    .is_some_and(|task| task.signals.questions.lock().unwrap().contains(id)))
        {
            ui.close_picker()?;
        }
        if question.is_some() || approval.load(Ordering::Acquire) {
            repeat.stop(&mut ui)?;
        }
        if (question.is_some() || approval.load(Ordering::Acquire)) && connections.switching_model()
        {
            connections.cancel_model_switch();
            if ui.picker_kind() == Some(PickerKind::Connection) {
                ui.close_picker()?;
            }
        }
        if question.is_none() {
            ui.dismiss_question()?;
        }
        if let Some((spec, true)) = &question {
            #[cfg(unix)]
            if spec["local_retry"] != true
                && let Some(host) = &shared
                && (!allow_all
                    || lifecycle
                        .current()
                        .and_then(|r| r.draft.as_ref())
                        .is_some_and(Task::requires_share_gate))
            {
                // An interrupt or shutdown must not slip between admission and publication.
                let mut state = host.state()?;
                if state.remote_questions() {
                    state.ask(spec)?;
                }
            }
            ui.present_question(spec, &crate::labels::PICKER.waiting)?;
        }
        if ui.is_interactive() {
            let pending = approval.load(Ordering::Acquire);
            if let Some(task) = lifecycle.current()
                && meters.borrow_mut().observe(task, false)
            {
                update_footer(&mut ui, &backend, &current_session, footer::Event::Meter)?;
            }
            activity::Activity {
                loading_models: connections.loading_models(),
                running: lifecycle.current(),
                pending,
                backing_off,
                session_elapsed,
                last_turn,
                choice: question.is_some()
                    || (!lifecycle.active()
                        && (connections.awaits_choice() || !resume_choices.is_empty())),
                goal: goal_running,
                goal_timer,
                goal_offset,
                count: terminals.count(),
                feedback: &queue.feedback,
            }
            .present(&mut ui, &layout.borrow())?;
        }
        #[cfg(unix)]
        if let Some((spec, _)) = &question
            && spec["local_retry"] != true
            && let Some(host) = &shared
            && let Some(task) = lifecycle.current_mut()
        {
            let (response, stopping) = {
                let mut state = host.state()?;
                (state.take_reply(), state.stopping())
            };
            if let Some(response) = response {
                dialogue::submit(task, &mut ui, spec, dialogue::Reply::Shared(response), Ok)?;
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
        // A closed input channel cannot resolve a pending asynchronous decision.
        let interrupt = interrupt
            || ((lifecycle.eof || lifecycle.exiting)
                && lifecycle.current().is_some_and(|task| {
                    task.signals.waiting_answers.load(Ordering::Acquire)
                        && task.signals.questions.lock().unwrap().requires_answer()
                }));
        #[cfg(unix)]
        let switchable = !lifecycle.exiting
            && !lifecycle.eof
            && !queue.has_held()
            && !approval.load(Ordering::Acquire)
            && !connections.working()
            && !connections.awaits_choice()
            && terminals.count() == 0
            && bridge.access().is_none()
            && memory_draft.is_empty()
            && ui.upgrade_idle();
        #[cfg(unix)]
        if switchable && upgrade.as_mut().is_some_and(upgrade::Watch::poll) {
            ui.note("[CLI updated · Ctrl+G to switch at the next safe turn boundary]")?;
        }
        let (event, local_escape) = events::WakePolicy {
            active: lifecycle.active(),
            backing_off,
            pending_io: connections.working() || usage.working() || prompt.working(),
        }
        .next(&mut ui, interrupt || approval_failed, goal_running)?;
        let event = match event {
            Some(Input::Picked(PickerKind::Goal, value)) if value == "/goal pause" => {
                ui.close_picker()?;
                if !goal_running || approval.load(Ordering::Acquire) || question.is_some() {
                    continue;
                }
                ui.record_command_pick(&value);
                Some(Input::Escape)
            }
            other => other,
        };
        let mut accept_draft = false;
        let mut review_ids = Vec::new();
        let mut line = match event {
            Some(Input::GoalTasks) => {
                if question.is_none()
                    && !approval.load(Ordering::Acquire)
                    && !connections.awaits_choice()
                    && !connections.working()
                    && memory_choices.is_empty()
                    && resume_choices.is_empty()
                    && !lifecycle.exiting
                {
                    match goal::saved(&store, &current_session) {
                        Ok(Some(g)) => {
                            let mut body = g.checklist.display();
                            if body.is_empty() {
                                body = if crate::labels::UI.timing.goal.starts_with('目') {
                                    "尚未生成任务清单"
                                } else {
                                    "No tasks yet"
                                }
                                .into();
                            }
                            if g.checklist.archived() > 0 {
                                body.push_str(&format!(
                                    "\n/goal archive · {}",
                                    g.checklist.archived()
                                ));
                            }
                            ui.inspect(&crate::labels::UI.timing.goal, body.trim_start())?;
                        }
                        Ok(None) => (),
                        Err(error) => ui.note(&format!("[goal: {error:#}]"))?,
                    }
                }
                continue;
            }
            Some(Input::Footer(field)) => {
                use statusline::Bottom::*;
                if question.is_some()
                    || approval.load(Ordering::Acquire)
                    || connections.awaits_choice()
                    || connections.working()
                    || !memory_choices.is_empty()
                    || !resume_choices.is_empty()
                    || lifecycle.exiting
                {
                    continue;
                }
                match field {
                    Model => "/model",
                    Context | Images | Compression => "/context",
                    Quota => "/usage",
                    Cache | Requests | Cost | Pricing | Budget | Summary => "/meter",
                    Session => "/resume",
                    Approval => {
                        ui.open_picker(
                            PickerKind::Approval,
                            vec![
                                ("Ask · confirm tool calls".into(), "/approval ask".into()),
                                (
                                    "Auto · tools may run without asking".into(),
                                    "/approval auto".into(),
                                ),
                            ],
                            usize::from(approval::mode(&mode)? == "auto"),
                        )?;
                        continue;
                    }
                    Project | Git => {
                        let branch = git::branch(&workspace).unwrap_or_else(|| "--".into());
                        ui.inspect(
                            "Workspace",
                            &format!("Path: {}\nGit: {branch}", workspace.display()),
                        )?;
                        continue;
                    }
                }
                .to_owned()
            }
            Some(Input::Improve) => {
                // The prompt editor previews a separate draft, never steers the active task.
                if !connections.working()
                    && !connections.awaits_choice()
                    && !approval.load(Ordering::Acquire)
                    && question.is_none()
                    && prompt
                        .action(&mut ui, &paths, &backend, &current_session, &binary, "open")
                        .is_err()
                {
                    prompt.cancel();
                    ui.inspect(
                        &crate::labels::PROMPT["improve"],
                        &crate::labels::PROMPT["error"],
                    )?;
                }
                continue;
            }
            Some(Input::Upgrade) => {
                #[cfg(unix)]
                if switchable
                    && ui.upgrade_idle()
                    && let Some(watch) = upgrade.as_mut().filter(|w| w.confirmed())
                {
                    watch.scheduled = !watch.scheduled;
                    if !watch.scheduled {
                        ui.note("[Upgrade cancelled · Ctrl+G to reschedule]")?;
                    } else if lifecycle.active() || queue.busy() || usage.working() {
                        ui.note("[Upgrade scheduled · finishing current work · Ctrl+G to cancel]")?;
                    }
                    continue;
                }
                ui.note("[no confirmed update or console busy; keep this session open]")?;
                continue;
            }
            Some(Input::Reviewed(line, ids)) => {
                repeat.stop(&mut ui)?;
                review_ids = ids;
                line
            }
            Some(Input::Line(line)) => {
                if line.split_whitespace().next() == Some("/continue") {
                    let blocked = !ui.is_interactive()
                        || lifecycle.exiting
                        || lifecycle.eof
                        || goal_running
                        || queue.busy()
                        || question.is_some()
                        || approval.load(Ordering::Acquire)
                        || !memory_draft.is_empty()
                        || connections.awaits_choice()
                        || connections.working();
                    repeat.command(
                        &mut ui,
                        line.trim_start()["/continue".len()..].trim(),
                        blocked,
                    )?;
                    continue;
                }
                if !line.trim().is_empty() {
                    repeat.stop(&mut ui)?;
                }
                line
            }
            Some(Input::Picked(kind, value)) => {
                ui.close_picker()?;
                match kind {
                    PickerKind::Improve | PickerKind::Preview | PickerKind::Config
                        if kind != PickerKind::Config
                            || value == "prompt-model"
                            || value.starts_with("prompt:") =>
                    {
                        let key = if kind == PickerKind::Config {
                            settings.enter_prompt();
                            prompt.scope = settings.scope;
                            value.as_str()
                        } else {
                            &value
                        };
                        if prompt
                            .action(&mut ui, &paths, &backend, &current_session, &binary, key)
                            .is_err()
                        {
                            prompt.cancel();
                            if kind == PickerKind::Config {
                                ui.note(&crate::labels::PROMPT["error"])?;
                                settings.root(&mut ui, &layout.borrow())?;
                                continue;
                            }
                            ui.inspect(
                                &crate::labels::PROMPT["improve"],
                                &crate::labels::PROMPT["error"],
                            )?;
                        }
                        continue;
                    }
                    PickerKind::Config => {
                        if settings.select(
                            &mut ui,
                            &paths,
                            &mut backend,
                            &current_session,
                            &layout,
                            &value,
                        )? {
                            refresh_footer(&mut ui, &backend, &current_session)?;
                        }
                        continue;
                    }
                    PickerKind::Inspect | PickerKind::Usage => continue,
                    PickerKind::Approval
                        if question.is_none() && !approval.load(Ordering::Acquire) =>
                    {
                        ui.record_command_pick(&value);
                        value
                    }
                    PickerKind::Goal if question.is_none() && !approval.load(Ordering::Acquire) => {
                        match value.as_str() {
                            "confirm-clear" => {
                                ui.open_picker(
                                    PickerKind::Goal,
                                    vec![
                                        (
                                            (if crate::labels::UI.timing.goal.starts_with('目') {
                                                "取消"
                                            } else {
                                                "Cancel"
                                            })
                                            .into(),
                                            "cancel".into(),
                                        ),
                                        (
                                            (if crate::labels::UI.timing.goal.starts_with('目') {
                                                "确认清除目标？"
                                            } else {
                                                "Clear goal?"
                                            })
                                            .into(),
                                            "/goal clear".into(),
                                        ),
                                    ],
                                    0,
                                )?;
                                continue;
                            }
                            "cancel" => continue,
                            "new" | "edit-draft" => {
                                if ui.draft_text().is_empty() {
                                    let text = if value == "new" {
                                        ""
                                    } else {
                                        goal_draft.as_deref().unwrap_or_default()
                                    };
                                    ui.apply_draft(&format!("/goal {text}"))?;
                                }
                                continue;
                            }
                            "append-draft" => {
                                if ui.draft_text().is_empty()
                                    && !lifecycle.active()
                                    && let Some(text) = goal_draft
                                        .as_deref()
                                        .and_then(i_protocol::goal_input::proposal_objective)
                                {
                                    ui.apply_draft(&format!("/goal append-doc {text}"))?;
                                    goal_draft = None;
                                }
                                continue;
                            }
                            "discard-draft" => {
                                goal_draft = None;
                                continue;
                            }
                            "start-draft" => {
                                accept_draft = true;
                                "/goal".into()
                            }
                            _ => {
                                ui.record_command_pick(&value);
                                value
                            }
                        }
                    }
                    PickerKind::Tool => value,
                    PickerKind::AsyncQuestion(id) => {
                        let key = &id.simple().to_string()[..8];
                        if value == "/skip" {
                            format!("/skip {key}")
                        } else {
                            format!("/reply {key} {value}")
                        }
                    }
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
                match ui.paste_image(super::clipboard::read_png) {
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
                repeat.stop(&mut ui)?;
                let staged = if lifecycle.exiting || approval.load(Ordering::Acquire) {
                    Err(anyhow::anyhow!(
                        "attachments are not approval answers; send after the pending approval"
                    ))
                } else {
                    resume_choices.clear();
                    ui.close_picker()?;
                    image_task(&line, &images, &markers, &backend)
                };
                match staged {
                    Ok(mut task) => {
                        if !lifecycle.active() && !queue.ready() && !memory_draft.is_empty() {
                            match memory_draft.take(&paths, &backend, &mut ui) {
                                Ok(ids) => task.memory = ids,
                                Err(_) => {
                                    queue.restore_unsent(&mut ui, task)?;
                                    continue;
                                }
                            }
                            ui.note("[private memory attached to this task only]")?;
                        }
                        if lifecycle.active() {
                            ui.mark_tool_input(&task.text, true)?;
                        }
                        queue.push(task);
                        ui.note("[image message queued; sent after the current task]")?;
                    }
                    Err(error) => {
                        let draft = Task {
                            unstaged_images: images,
                            image_markers: markers,
                            ..Task::from(line)
                        };
                        queue.keep_unsent(
                            &mut ui,
                            draft,
                            &format!("image message rejected: {error:#}"),
                        )?;
                    }
                }
                continue;
            }
            Some(Input::Cancel) => {
                if let Some(task) = lifecycle.current() {
                    remember_turn(
                        &store,
                        &current_session,
                        &mut session_elapsed,
                        task.timing(),
                    );
                }
                let resume = (current_session.parent() == Some(sessions.as_path()))
                    .then(|| console_sessions::name(&current_session))
                    .flatten()
                    .map(str::to_owned);
                let interactive = ui.is_interactive();
                drop(lifecycle);
                drop(ui);
                if interactive && let Some(name) = resume {
                    let permission = if allow_all { " --allow-all" } else { "" };
                    let ask = if !matches!(approval::mode(&mode).as_deref(), Ok("auto")) {
                        " --ask"
                    } else {
                        ""
                    };
                    println!(
                        "Resume in this workspace:\n  i resume {}{permission}{ask}\nPreviously interrupted work is not automatically replayed.",
                        short_session(&name)
                    );
                }
                return Ok(130);
            }
            Some(Input::Escape) => {
                if local_escape && ui.picker_kind() == Some(PickerKind::Config) {
                    ui.disarm_escape();
                    ui.close_picker()?;
                    if settings.in_section() {
                        settings.root(&mut ui, &layout.borrow())?;
                    }
                    continue;
                }
                if repeat.stop(&mut ui)? && local_escape {
                    ui.disarm_escape();
                    continue;
                }
                if local_escape && connections.switching_model() {
                    connections.cancel_model_switch();
                    ui.close_picker()?;
                    ui.clear_program_choice()?;
                    ui.disarm_escape();
                    continue;
                }
                let picker = ui.picker_kind();
                if local_escape && matches!(picker, Some(PickerKind::Improve | PickerKind::Preview))
                {
                    prompt.cancel();
                    ui.close_picker()?;
                    ui.disarm_escape();
                    continue;
                }
                if local_escape && picker.is_none() && ui.close_saved_tools()? {
                    ui.disarm_escape();
                    continue;
                }
                let dismissing = local_escape
                    && (picker.is_some_and(|kind| kind != PickerKind::Question)
                        || (!lifecycle.active()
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
                if !lifecycle.active() && (connections.awaits_choice() || connections.working()) {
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
                    ui.note("[Session selection cancelled]")?;
                }
                if dismissing {
                    continue;
                }
                if local_escape && !lifecycle.active() {
                    break;
                }
                if let Some(task) = lifecycle.retire(130) {
                    if let Err(error) = steering::publish(
                        &inbox,
                        i_protocol::harness::HarnessEvent::CancellationRequested,
                    ) {
                        ui.note(&format!("[Cancellation event not saved: {error}]"))?;
                    }
                    #[cfg(target_os = "macos")]
                    drop(login_ticket.take());
                    #[cfg(unix)]
                    if let Some(watch) = &mut upgrade {
                        watch.scheduled = false;
                    }
                    usage.turn_finished();
                    task.show_tools(&mut ui)?;
                    ui.interrupt_tools();
                    let completed = remember_turn(
                        &store,
                        &current_session,
                        &mut session_elapsed,
                        task.timing(),
                    );
                    last_turn = Some(completed);
                    let goal_delta = completed
                        .elapsed
                        .saturating_sub(std::mem::take(&mut goal_offset));
                    if goal_running {
                        goal_timer.get_or_insert_default().advance(goal_delta);
                    }
                    let goal_resources = *task.signals.resources.lock().unwrap();
                    drop(task);

                    #[cfg(unix)]
                    if let Some(host) = &shared {
                        host.session().finish(lifecycle.status, &inbox)?;
                    }
                    queue.interrupt(&inbox, &current_session)?;
                    approval.store(false, Ordering::Release);
                    ui.approval_pending(false)?;
                    ui.drain()?;
                    ui.task_status(
                        None,
                        timing::with_goal(
                            &layout.borrow(),
                            idle_labels(session_elapsed, last_turn),
                            goal_timer,
                        ),
                        false,
                    )?;
                    ui.report_program_status(ProgramStatus::Idle)?;
                    let delivery_failed = std::mem::take(&mut approval_failed);
                    if std::mem::take(&mut goal_running) {
                        if let Err(e) = goal::pause(
                            &store,
                            &current_session,
                            &workspace,
                            if delivery_failed {
                                "approval delivery failed"
                            } else {
                                "interrupted by user"
                            },
                            goal_delta,
                            goal_resources,
                        ) {
                            ui.note(&format!("[goal: {e:#}]"))?;
                        }
                        goal_timer = goal::timer(&store, &current_session);
                        ui.note(&crate::labels::GOAL.paused)?;
                    } else if !delivery_failed {
                        ui.note("[Turn interrupted by Esc]")?;
                    }
                    let _ = console_sessions::remember_title(&store, &current_session);
                    refresh_footer(&mut ui, &backend, &current_session)?;
                    if let Err(error) = queue.restore(&mut ui) {
                        ui.note(&format!(
                            "[could not restore all queued work; it remains held: {error:#}]"
                        ))?;
                    }
                    if delivery_failed {
                        ui.note(
                            "[approval delivery failed; task interrupted, review before retrying]",
                        )?;
                    }
                }
                continue;
            }
            Some(Input::Eof) => {
                #[cfg(unix)]
                if super::share::commands::background() {
                    continue;
                }
                lifecycle.eof = true;
                if let Some(task) = lifecycle.current_mut() {
                    task.child.inner().stdin.take();
                }
                continue;
            }
            None => continue,
        };
        if line.trim().is_empty() {
            continue;
        }
        if ui.picker_kind() == Some(PickerKind::Tool)
            && !crate::console_editor::slash_command(line.trim_start())
        {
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
        let work = |queue, lifecycle| commands::work::Work {
            workspace: &workspace,
            current_session: &current_session,
            store: &store,
            inbox: &inbox,
            lifecycle,
            queue,
            #[cfg(unix)]
            shared: &shared,
        };
        if line.split_whitespace().next() == Some("/events") {
            work(&mut queue, &lifecycle)
                .events(&mut ui, line.trim_start()["/events".len()..].trim())?;
            continue;
        }
        if line.split_whitespace().next() == Some("/agent") {
            #[cfg(unix)]
            let sharing = bridge.access().is_some();
            #[cfg(not(unix))]
            let sharing = false;
            ui.note(&commands::work::agent_preference(
                &current_session,
                &line.split_whitespace().skip(1).collect::<Vec<_>>(),
                sharing,
            ))?;
            continue;
        }
        if line.split_whitespace().next() == Some("/agents") {
            work(&mut queue, &lifecycle).agents(
                &mut ui,
                &paths.config_dir,
                &line.split_whitespace().skip(1).collect::<Vec<_>>(),
            )?;
            continue;
        }
        if line.split_whitespace().next() == Some("/fleet") {
            let name = line.trim_start()["/fleet".len()..].trim();
            match i_services::fleet::graph::Graph::summary(&store,name) {
                Ok(text)=>ui.inspect("Agent threads",&text)?,
                Err(_)=>ui.note("[Fleet unavailable · /fleet NAME · use i --fleet init NAME PLAN to create a graph]")?,
            }
            continue;
        }
        if line.trim() == "/jobs" {
            work(&mut queue, &lifecycle).jobs(
                &mut ui,
                &mut terminals,
                &approval,
                session_elapsed,
                last_turn,
            )?;
            continue;
        }
        if matches!(
            line.split_whitespace().next(),
            Some("/questions" | "/reply" | "/skip" | "/supplement")
        ) {
            if !lifecycle.active()
                && !lifecycle.exiting
                && !queue.ready()
                && !line.trim_start().starts_with("/supplement")
                && current_session.is_file()
            {
                #[cfg(unix)]
                if bridge.access().is_some() {
                    ui.note("[Stop Share before answering recovered questions]")?;
                    continue;
                }
                match questions::recovered_reply(
                    line.trim(),
                    &current_session,
                    &workspace,
                    &inbox,
                    &mut queue,
                ) {
                    Ok(message) => ui.note(&message)?,
                    Err(error) if line.trim() != "/questions" => {
                        queue.rejected_live_input(&mut ui, &line, review_ids, error)?;
                    }
                    Err(error) => ui.note(&format!("[Recovery input not submitted: {error}]"))?,
                }
                continue;
            }
            let Some(task) = lifecycle.current().filter(|task| {
                !lifecycle.exiting && task.draft.as_ref().is_some_and(|t| t.live_input)
            }) else {
                ui.note("[No active non-private task]")?;
                continue;
            };
            let command = line.trim();
            if command == "/questions" {
                let questions = task.signals.questions.lock().unwrap();
                if question.is_none()
                    && !approval.load(Ordering::Acquire)
                    && ui.picker_kind().is_none()
                {
                    questions.open(&mut ui)?;
                } else {
                    ui.note(&questions.list())?;
                }
                continue;
            }
            let result = if let Some(text) = command.strip_prefix("/supplement ") {
                let id = uuid::Uuid::new_v4();
                steering::supplement_with_id(&inbox, text, id)
                    .map(|_| (id.simple().to_string(), None))
            } else if command.starts_with("/supplement") {
                ui.note("[usage: /supplement TEXT]")?;
                continue;
            } else {
                task.signals
                    .questions
                    .lock()
                    .unwrap()
                    .reply(command, &inbox)
                    .map(|(id, reply)| (id, Some(reply)))
            };
            match result {
                Ok((id, reply)) => {
                    queue.feedback.queued(id);
                    if let Some(reply) = reply {
                        ui.choice_note(&reply)?;
                    } else {
                        ui.note("[Queued for the next model step · current tools continue]")?;
                    }
                }
                Err(error) => queue.rejected_live_input(&mut ui, &line, review_ids, error)?,
            }
            continue;
        }
        if let Some((spec, _)) = &question
            && let Some(task) = lifecycle.current_mut()
            && !matches!(line.trim(), "/share stop" | "/share revoke")
        {
            dialogue::submit(
                task,
                &mut ui,
                spec,
                dialogue::Reply::Local(&line),
                |candidate| {
                    #[cfg(unix)]
                    if spec["local_retry"] != true
                        && let Some(host) = &shared
                    {
                        return Ok(host.state()?.local_reply(candidate));
                    }
                    Ok(candidate)
                },
            )?;
            continue;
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
                ui.note("[Session selection cancelled]")?;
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
            if line.split_whitespace().eq(["/model", "fleet"]) {
                let preview = i_services::fleet::settings::Settings::preview(
                    &paths.config_dir,
                    &workspace,
                    &current_session,
                    option(&backend, "--fleet-task").as_deref(),
                );
                ui.note(preview.as_deref().unwrap_or(
                    "[fleet configuration unavailable; check fleet.json and --fleet-task]",
                ))?;
                continue;
            }
            let session_selection = match line.split_whitespace().next() {
                Some("/model") => !matches!(
                    line.split_whitespace().nth(1),
                    Some("capabilities" | "check" | "test" | "history" | "feedback")
                ),
                Some(word) if !word.starts_with('/') => connections.switching_model(),
                _ => false,
            };
            match connections.handle(
                &line,
                &paths,
                &mut backend,
                (!session_selection
                    && (lifecycle.active()
                        || queue.ready()
                        || !steering::pending(&inbox)?.is_empty()))
                    || approval.load(Ordering::Acquire)
                    || lifecycle.exiting,
            ) {
                Ok(Some(message)) => {
                    usage.reset(&quota);
                    if !memory_draft.is_empty() {
                        memory_draft.clear();
                        ui.note("[private memory selection cleared; reselect for the current connection]")?;
                    }
                    show_connection_message(&mut ui, &connections, &paths, &backend, &message)?;
                    refresh_footer(&mut ui, &backend, &current_session)?;
                    continue;
                }
                Err(error) => {
                    if let Some(message) = plugin_failure(&error) {
                        ui.note(message)?;
                    } else {
                        ui.note(&format!(
                            "[plugin operation failed: {error:#}; current connection preserved]"
                        ))?;
                    }
                    continue;
                }
                Ok(None) => {}
            }
        }
        if line.split_whitespace().next() == Some("/reflect") {
            let busy = lifecycle.active()
                || queue.ready()
                || approval.load(Ordering::Acquire)
                || lifecycle.exiting
                || !steering::pending(&inbox)?.is_empty();
            match reflection_when_idle(&line, busy) {
                Ok(Some(_)) => {
                    ui.begin_tool_turn()?;
                    if meters.borrow_mut().clear() {
                        refresh_footer(&mut ui, &backend, &current_session)?;
                    }
                    ui.note("[reflection makes an additional model request; report only, conversation history is unchanged]")?;
                    let closed = lifecycle.eof;
                    lifecycle.launch(|| {
                        launcher.start(
                            launcher.lease()?,
                            &backend,
                            line.into(),
                            closed,
                            &ui,
                            inspection.capture(&current_session),
                        )
                    })?;
                }
                Err(error) => ui.note(&format!("[reflection rejected: {error:#}]"))?,
                Ok(None) => unreachable!(),
            }
            continue;
        }
        if line.trim() == "/queue" || line.starts_with("/queue --") {
            match queue.manage(line.trim_start().strip_prefix("/queue").unwrap().trim()) {
                Ok(detail) => ui.inspect("Local follow-ups", &detail)?,
                Err(error) if error.is::<steering::UnconfirmedInput>() => {
                    queue.rejected_live_input(&mut ui, &line, review_ids, error)?;
                }
                Err(error) => ui.note(&format!("[queue unchanged: {error}]"))?,
            }
            continue;
        }
        if line.trim() == "/steer" {
            ui.note("[usage: /steer TEXT]")?;
            continue;
        }
        if goal_running
            && lifecycle.active()
            && !lifecycle.exiting
            && ui.is_interactive()
            && !accept_draft
            && !approval.load(Ordering::Acquire)
            && question.is_none()
            && memory_draft.is_empty()
            && ui.draft_text().is_empty()
            && !line.trim_start().starts_with(['/', '!'])
        {
            use events::LiveInput;
            match events::live_input(&line) {
                LiveInput::Progress => line = "/goal progress".into(),
                intent @ (LiveInput::Amendment | LiveInput::FollowUp) => {
                    let (prefix, hint) = if intent == LiveInput::Amendment {
                        ("/goal append-doc ", "目标补充待确认 · 未写入")
                    } else {
                        ("/queue ", "独立任务待确认 · 未排队")
                    };
                    if line.len() + prefix.len() > crate::console_editor::LIMIT {
                        ui.note("[内容过长，请分段确认 · 未提交]")?;
                        ui.apply_draft(&line)?;
                    } else {
                        ui.note(&format!("[{hint} · 编辑后回车确认，Ctrl+C 清空]"))?;
                        ui.apply_draft(&format!("{prefix}{line}"))?;
                    }
                    continue;
                }
                LiveInput::Guide => {}
            }
        }
        let command: Vec<_> = line.split_whitespace().collect();
        if command.first().is_some_and(|name| {
            [
                "/help", "/approve", "/deny", "/exit", "/restore", "/recover",
            ]
            .contains(name)
        }) && command.len() != 1
            && command != ["/restore", "--discard"]
        {
            ui.note("[invalid slash command arguments; type /help]")?;
            continue;
        }
        if command.first() == Some(&"/help") {
            commands::help(&mut ui, &approval)?;
            continue;
        }
        if command.first() == Some(&"/recover") {
            if lifecycle.active() || queue.ready() {
                ui.note("[wait for the active turn before reviewing recovery]")?;
            } else if !current_session.exists() {
                ui.note("[no saved checkpoint]")?;
            } else {
                match questions::review(&current_session, &workspace, &queue, None) {
                    Ok((Some(message), _)) => ui.note(&message)?,
                    Ok((None, _)) => ui.note("[no interrupted tool batch in the last checkpoint; model submission and billing are not checked]")?,
                    Err(error) => ui.note(&format!("[recovery unavailable: {error:#}]"))?,
                }
                if goal::is_open(&store, &current_session) {
                    ui.note("[open goal: review /goal and /history before explicitly using /goal resume]")?;
                }
            }
            continue;
        }
        if command.first() == Some(&"/restore") {
            if lifecycle.active() || queue.ready() {
                ui.note("[stop or finish the current task before restoring queued work]")?;
            } else if command == ["/restore", "--discard"] {
                let count = steering::discard_reviewed(&inbox)?;
                queue.settle(&inbox, &current_session, false)?;
                ui.note(&format!("[Discarded {count} previously restored draft(s)]"))?;
            } else if let Err(error) = queue.settle(&inbox, &current_session, false) {
                ui.note(&format!("[Recovery unavailable: {error:#}]"))?;
            } else if !queue.has_held() {
                ui.note("[no held queued work]")?;
            } else if let Err(error) = queue.restore(&mut ui) {
                ui.note(&format!(
                    "[could not restore all queued work; it remains held: {error:#}]"
                ))?;
            }
            continue;
        }
        let command_name = command.first().copied();
        let session_commands = commands::SessionCommands {
            current_session: &current_session,
            workspace: &workspace,
            binary: &binary,
            active: lifecycle.active(),
            queued: queue.busy(),
            busy: lifecycle.active() || queue.busy() || lifecycle.exiting,
        };
        // Older consoles displayed `/goal · review draft`. Neither spelling is an
        // objective, even if the draft has expired or the menu is unavailable.
        let review_draft = matches!(
            command.as_slice(),
            ["/goal", "review", "draft"] | ["/goal", "·", "review", "draft"]
        );
        if review_draft && goal_draft.is_none() {
            ui.note("[no goal draft to review]")?;
            continue;
        }
        if (command == ["/goal"] || review_draft)
            && !accept_draft
            && ui.is_interactive()
            && !approval.load(Ordering::Acquire)
            && question.is_none()
        {
            match goal::saved(&store, &current_session) {
                Ok(saved) => goal::menu(
                    &mut ui,
                    saved.as_ref(),
                    goal_running,
                    lifecycle.active() || queue.busy(),
                    goal_draft.as_deref(),
                )?,
                Err(e) => ui.note(&format!("[goal: {e:#}]"))?,
            }
            continue;
        }
        if review_draft {
            ui.note("[open /goal in an idle interactive terminal to review the draft]")?;
            continue;
        }
        if (command == ["/goal", "edit"] || command == ["/goal", "append"]) && ui.is_interactive() {
            match goal::saved(&store, &current_session) {
                Ok(Some(g))
                    if !g.done
                        && g.verification.is_none()
                        && !lifecycle.active()
                        && ui.draft_text().is_empty() =>
                {
                    if command[1] == "append" {
                        ui.apply_draft("/goal append ")?
                    } else {
                        ui.apply_draft(&format!("/goal edit {}", g.objective))?
                    }
                }
                _ => ui.note("[pause an editable goal and clear the input first]")?,
            }
            continue;
        }
        let promotion = if accept_draft {
            if lifecycle.active() || goal_draft.is_none() {
                continue;
            }
            goal_draft.as_deref()
        } else {
            i_protocol::goal_input::promotion(&line)
        };
        if promotion.is_some() || matches!(command_name, Some("/goal" | "/bg")) {
            let revising = goal_running
                && promotion.is_none()
                && matches!(command.as_slice(), ["/goal", "append" | "append-doc", ..])
                && lifecycle.current().is_some_and(|task| {
                    task.draft.as_ref().is_some_and(|draft| draft.live_input)
                        && task.signals.local_approval.lock().unwrap().is_some()
                });
            if lifecycle.exiting || (approval.load(Ordering::Acquire) && !revising) {
                ui.note("[finish approval or exit first]")?;
            } else if command_name == Some("/bg") {
                work(&mut queue, &lifecycle).background(
                    &mut ui,
                    &line,
                    &mut terminals,
                    #[cfg(unix)]
                    &bridge,
                )?;
            } else {
                use commands::work::GoalEffect;
                match work(&mut queue, &lifecycle).goal(
                    &mut ui,
                    &line,
                    &command,
                    promotion,
                    !memory_draft.is_empty(),
                    goal_running,
                )? {
                    GoalEffect::KeepDraft => {}
                    GoalEffect::DiscardDraft => goal_draft = None,
                    GoalEffect::Started => {
                        goal_draft = None;
                        goal_running = true;
                        goal_offset = lifecycle
                            .current()
                            .map_or(Duration::ZERO, |r| r.timing().elapsed);
                    }
                }
            }
            goal_timer = goal::timer(&store, &current_session);
            continue;
        }
        #[cfg(unix)]
        if command_name == Some("/share") {
            work(&mut queue, &lifecycle).share(
                &mut ui,
                &command,
                &mut bridge,
                &policy,
                &mode,
                &mut terminals,
            )?;
            refresh_footer(&mut ui, &backend, &current_session)?;
            continue;
        }
        let is_command = crate::console_editor::slash_command(&line);
        if is_command
            && (line.contains(['\n', '\r'])
                || command_name
                    .and_then(crate::command_catalog::console)
                    .is_none())
        {
            ui.note("[unknown or multiline slash command; type /help]")?;
            continue;
        }
        if matches!(command_name, Some("/net" | "/debug" | "/network")) {
            inspection.command(
                &mut ui,
                &command,
                &current_session,
                meters.borrow().detail(),
            )?;
            continue;
        }
        if matches!(command_name, Some("/meter" | "/cache")) {
            if command.len() == 1 {
                let mut detail = super::session_meter::Totals::read(&current_session)
                    .map(|totals| totals.detail())
                    .unwrap_or_default();
                if !detail.is_empty() {
                    detail.push('\n');
                }
                detail.push_str(&meters.borrow().detail());
                ui.inspect("Usage and cache", &detail)?;
            } else {
                ui.note("[usage: /meter or /cache]")?;
            }
            continue;
        }
        if command_name == Some("/config") {
            if ui.is_interactive() {
                settings.select(
                    &mut ui,
                    &paths,
                    &mut backend,
                    &current_session,
                    &layout,
                    "open",
                )?;
            } else {
                ui.note("[config requires an interactive terminal]")?;
            }
            continue;
        }
        if command_name == Some("/reload") {
            if command.len() != 1 {
                ui.note("[usage: /reload]")?;
                continue;
            }
            if lifecycle.active()
                || queue.ready()
                || approval.load(Ordering::Acquire)
                || connections.working()
                || connections.awaits_choice()
                || lifecycle.exiting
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
                    usage.reset(&quota);
                    refresh_footer(&mut ui, &backend, &current_session)?;
                    ui.note("[plugins reloaded for next task; private memory selection cleared]")?;
                }
                Err(error) => ui.note(&format!(
                    "[reload failed; previous plugins retained: {error:#}]"
                ))?,
            }
            continue;
        }
        if session_commands.dispatch(&mut ui, &command, &line, &inbox)? {
            continue;
        }
        if command_name == Some("/usage") {
            if command.len() != 1 {
                ui.note("[usage: /usage]")?;
            } else {
                usage.show(
                    &mut ui,
                    &current_session,
                    &quota,
                    &paths,
                    &backend,
                    connections.awaits_choice() || connections.working(),
                )?;
                refresh_footer(&mut ui, &backend, &current_session)?;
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
            if lifecycle.active()
                || queue.busy()
                || lifecycle.exiting
                || connections.awaits_choice()
                || connections.working()
            {
                ui.note("[private memory can only be selected for a new task while idle]")?;
                continue;
            }
            commands::select_memory(
                &mut ui,
                &command,
                &workspace,
                &paths,
                &backend,
                &mut memory_choices,
                &mut memory_draft,
            )?;
            continue;
        }
        if matches!(command_name, Some("/context" | "/rewind")) {
            if session_commands.context(
                &mut ui,
                &command,
                &backend,
                &meters,
                &mut rewind_preview,
                allow_all && approval::mode(&mode)? == "auto",
            )? {
                refresh_footer(&mut ui, &backend, &current_session)?;
            }
            continue;
        }
        if let Some(action @ ("/new" | "/resume" | "/fork")) = command_name {
            let menu = sessions::SessionMenu {
                store: &store,
                sessions: &sessions,
                current_session: &current_session,
                workspace: &workspace,
                binary: &binary,
            };
            let Some(path) = menu.select(
                &mut ui,
                action,
                &command[1..],
                || {
                    if lifecycle.active() || lifecycle.exiting {
                        return Ok(true);
                    }
                    if action == "/resume" {
                        return Ok(!queue.can_resume(&inbox)?);
                    }
                    Ok(queue.busy() || !steering::pending(&inbox)?.is_empty())
                },
                &mut resume_choices,
            )?
            else {
                continue;
            };

            let next_mode = policy.mode(&store, &sessions, &path);
            #[cfg(unix)]
            if path != current_session
                && ui.is_interactive()
                && !menu.switch(&mut ui, &path, &mut shared, &mut bridge, &cancelled)?
            {
                continue;
            }
            let next_inbox = steering::session_path(&store, &path)?;
            if next_inbox != inbox {
                let owner = steering::claim(&next_inbox)?;
                launch::rebind_inbox(&directory.path().join("plugins.json"), &inbox, &next_inbox)?;
                _inbox_owner = owner;
                inbox = next_inbox;
                launcher.inbox.clone_from(&inbox);
                launcher.session.clone_from(&path);
                queue.recover(&mut ui, &inbox, &path)?;
            }
            ui.reset_tools()?;
            memory_draft.clear();
            rewind_preview = None;
            backend = without(&without(&backend, "--session"), "--session-name");
            backend.extend(["--session".into(), path.to_string_lossy().into_owned()]);
            terminals.disable_model();
            #[cfg(unix)]
            local_tickets.clear();
            #[cfg(unix)]
            if let Some(watch) = &mut upgrade
                && watch.scheduled
            {
                watch.scheduled = false;
                ui.note("[Session changed · Ctrl+G to reschedule upgrade]")?;
            }
            current_session = path;
            goal_timer = goal::timer(&store, &current_session);
            goal_offset = Duration::ZERO;
            goal_draft = None;
            ui.notification_session(&current_session);
            approval::set_mode(&mode, &next_mode)?;
            ui.session_title(console_sessions::terminal_title(&store, &current_session))?;
            session_elapsed = console_sessions::elapsed(&store, &current_session);
            last_turn = None;
            meters.borrow_mut().clear();
            queue.feedback = Default::default();
            ui.restore_transcript(&current_session, &workspace)?;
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
                if let Some(line) = super::session_meter::Totals::last_recorded(&current_session) {
                    ui.note(&line)?;
                }
                match questions::review(
                    &current_session,
                    &workspace,
                    &queue,
                    (!allow_all).then_some(&mode),
                ) {
                    Ok((Some(notice), _)) => {
                        ui.note(&notice)?;
                        if goal::is_open(&store, &current_session) {
                            ui.note("[Open goal · review /goal and /history before /goal resume]")?;
                        }
                    }
                    Ok((None, _)) if goal::is_open(&store, &current_session) => {
                        if ui.is_interactive() && !queue.busy() && !queue.has_held() {
                            goal::menu(
                                &mut ui,
                                goal::saved(&store, &current_session)?.as_ref(),
                                false,
                                false,
                                None,
                            )?;
                        } else {
                            ui.note(&crate::labels::GOAL.switched)?;
                        }
                    }
                    Ok((None, _)) => {}
                    Err(_) => {
                        ui.note("[could not read session recovery status; no work was replayed]")?
                    }
                }
            }
            refresh_footer(&mut ui, &backend, &current_session)?;
            continue;
        }
        if command_name == Some("/rename") {
            let title = line.trim_start().strip_prefix("/rename").unwrap().trim();
            if title.is_empty() {
                ui.note("[usage: /rename TITLE]")?;
            } else {
                match console_sessions::rename(&store, &current_session, title) {
                    Ok(title) => {
                        ui.note(&format!("[Session renamed: {title}]"))?;
                        ui.session_title(Some(title))?;
                        refresh_footer(&mut ui, &backend, &current_session)?;
                    }
                    Err(error) => ui.note(&format!("[Session unchanged: {error:#}]"))?,
                }
            }
            continue;
        }
        if command_name == Some("/approval") {
            let menu = policy::ApprovalMenu {
                store: &store,
                current_session: &current_session,
                sessions: &sessions,
                mode: &mode,
                #[cfg(unix)]
                shared: &shared,
                #[cfg(unix)]
                requires_ask: policy.needs_gate(bridge.access()),
            };
            if menu.handle(&mut ui, &command, approval.load(Ordering::Acquire))? {
                refresh_footer(&mut ui, &backend, &current_session)?;
            }
            continue;
        }
        #[cfg(unix)]
        if bridge.access().is_some()
            && !lifecycle.exiting
            && !approval.load(Ordering::Acquire)
            && memory_draft.is_empty()
            && (!is_command || line.starts_with("/queue "))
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
            } else {
                if allow_all {
                    local_tickets.insert(id);
                }
                if lifecycle.active() {
                    ui.mark_tool_input(line.strip_prefix("/queue ").unwrap_or(&line), true)?;
                }
            }
            continue;
        }

        use events::Intent;
        match events::route(
            &line,
            approval.load(Ordering::Acquire),
            lifecycle.exiting,
            lifecycle.active(),
        ) {
            Intent::Decide(allow) => {
                if approval.swap(false, Ordering::AcqRel) {
                    if let Some(task) = lifecycle.current_mut()
                        && let Some(input) = task.child.inner().stdin.as_mut()
                    {
                        #[cfg(unix)]
                        let allow = if let Some(host) = &shared
                            && task.signals.local_approval.lock().unwrap().is_none()
                        {
                            host.state()?.local_approval(allow)
                        } else {
                            allow
                        };
                        use i_protocol::approval::Decision;
                        let decision = if allow {
                            Decision::Allow
                        } else {
                            Decision::Deny
                        };
                        approval_failed = task.signals.reply_approval(input, decision).is_err();
                    }
                } else {
                    ui.note("[no pending approval]")?;
                }
            }
            Intent::Exit => {
                if let Err(error) = queue.discard_ready(&inbox) {
                    ui.note(&format!("[exit cancelled; queue unchanged: {error:#}]"))?;
                    continue;
                }
                lifecycle.exiting = true;
                ui.note("[exit requested; queued follow-ups discarded, current task will finish]")?;
            }
            Intent::Closing => ui.note("[exiting; only approvals are accepted]")?,
            Intent::Invalid => ui.note("[invalid slash command arguments; type /help]")?,
            Intent::FollowUp(text) => {
                let local = memory_draft.is_empty()
                    && !lifecycle
                        .current()
                        .and_then(|task| task.draft.as_ref())
                        .is_some_and(|task| !task.memory.is_empty());
                #[cfg(unix)]
                let local = local
                    && bridge.access().is_none()
                    && lifecycle
                        .current()
                        .and_then(|task| task.draft.as_ref())
                        .is_none_or(|task| task.submission.is_none());
                if let Err(error) = queue.followup(text, local.then_some(&inbox)) {
                    queue.rejected_live_input(&mut ui, &line, review_ids, error)?;
                    continue;
                }
                if !local {
                    ui.note("[Private or shared context · follow-up queued in memory only]")?;
                }
                if lifecycle.active() {
                    ui.mark_tool_input(text, true)?;
                }
            }
            Intent::Steer(text) => {
                if lifecycle.current().is_some_and(|task| {
                    task.draft
                        .as_ref()
                        .is_some_and(|draft| !draft.memory.is_empty())
                }) {
                    ui.note("[private task; steering not saved or sent, finish it first]")?;
                    continue;
                }
                if let Err(error) = queue.steer(&inbox, text, lifecycle.active()) {
                    queue.rejected_live_input(&mut ui, &line, review_ids, error)?;
                    continue;
                }
                if goal_running {
                    ui.note("[指导已排队 · 不新增需求条目 · 正式补充用 /goal append]")?;
                }
                if lifecycle.active() {
                    ui.mark_tool_input(text, false)?;
                }
                #[cfg(unix)]
                if let Some(host) = &shared {
                    host.state()?
                        .emit(crate::share::HostEvent::User { user: line })?;
                }
            }
            Intent::Submit => {
                let mut task = Task::from(line);
                if memory_draft.is_empty() {
                    task.review_ids = review_ids;
                }
                match memory_draft.take(&paths, &backend, &mut ui) {
                    Ok(ids) => task.memory = ids,
                    Err(_) => {
                        queue.restore_unsent(&mut ui, task)?;
                        continue;
                    }
                }

                queue.push(task);
            }
        }
    }
    Ok(lifecycle.status)
}

#[cfg(test)]
mod composer_tests;
#[cfg(all(test, unix))]
pub(crate) mod flow_tests;
