use super::super::{
    AtomicBool, Duration, Ordering, Path, Result, TurnTiming, Ui, Write, background, goal,
    lifecycle::Lifecycle, queue::Queue, steering,
};
#[cfg(unix)]
use super::super::{Context, approval, policy::LaunchPolicy, share_requires_ask};
#[cfg(unix)]
use crate::share::{commands::Bridge, local::LocalHost};

pub(in crate::console) fn poll_terminals(
    ui: &mut Ui,
    terminals: &mut background::Terminals,
    lifecycle: &mut Lifecycle,
    workspace: &Path,
) -> Result<()> {
    for event in terminals.poll()? {
        ui.note(&event)?;
    }
    let request = lifecycle.current().and_then(|task| {
        task.signals
            .terminal
            .lock()
            .unwrap()
            .take_if(|args| lifecycle.exiting || !terminals.model_waiting(args))
    });
    let exiting = lifecycle.exiting;
    if let Some(args) = request
        && let Some(task) = lifecycle.current_mut()
        && let Some(stdin) = task.child.inner().stdin.as_mut()
    {
        let reply = if task.draft.as_ref().is_some_and(|t| t.terminal) && !exiting {
            terminals
                .model_request(workspace, &args)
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

    Ok(())
}

pub(in crate::console) struct Work<'a> {
    pub workspace: &'a Path,
    pub current_session: &'a Path,
    pub store: &'a Path,
    pub inbox: &'a Path,
    pub lifecycle: &'a Lifecycle,
    pub queue: &'a mut Queue,
    #[cfg(unix)]
    pub shared: &'a Option<LocalHost>,
}
impl Work<'_> {
    pub fn jobs(
        &self,
        ui: &mut Ui,
        terminals: &mut background::Terminals,
        approval: &AtomicBool,
        session_elapsed: Duration,
        last_turn: Option<TurnTiming>,
    ) -> Result<()> {
        let Self {
            lifecycle,
            inbox,
            workspace,
            current_session,
            queue,
            ..
        } = self;
        let mut lines = Vec::new();
        let (queued_count, held_count) = queue.counts(inbox)?;
        if terminals.count() > 0 {
            lines.push(terminals.command(workspace, "list")?);
        }
        if let Some(task) = lifecycle.current() {
            let pending = approval.load(Ordering::Acquire);
            let (status, model_wait, _) = task.status(pending);
            let timing = task.timing();
            let mut timings = timing.phase_labels(session_elapsed, model_wait);
            timings[2] = task.phase_label(pending, timing, model_wait);
            lines.push(format!(
                "{} · {} · {} queued · {} held",
                status,
                timings.join(" · "),
                queued_count,
                held_count
            ));
        } else {
            let interrupted = crate::session_log::inspect(current_session)
                .is_ok_and(|state| !state["journal"].is_null());
            lines.push(
                if interrupted {
                    "[No live job; interrupted checkpoint exists. Execution is not reattached.]"
                } else if last_turn.is_some() && lifecycle.status != 0 {
                    "[No live job; last task stopped or failed.]"
                } else if last_turn.is_some() {
                    "[No live job; last task finished.]"
                } else {
                    "[No live job.]"
                }
                .to_owned(),
            );
            if let Some(timing) = last_turn {
                lines.push(timing.labels(session_elapsed).join(" · "));
            }
        }
        ui.inspect("Jobs", &lines.join("\n"))?;

        Ok(())
    }

    pub fn background(
        &self,
        ui: &mut Ui,
        line: &str,
        terminals: &mut background::Terminals,
        #[cfg(unix)] bridge: &Bridge,
    ) -> Result<()> {
        let Self {
            lifecycle,
            workspace,
            queue,
            #[cfg(unix)]
            shared,
            ..
        } = self;
        let arg = line.trim_start()["/bg".len()..].trim();
        if !ui.is_interactive() {
            ui.note("[background commands require a local interactive terminal]")?;
        } else {
            if arg == "model off" {
                terminals.disable_model();
                ui.note("[model terminals disabled; existing jobs remain local]")?;
                return Ok(());
            }
            if arg == "model on" {
                #[cfg(unix)]
                if bridge.access().is_some() {
                    ui.note("[stop writable sharing before enabling model terminals]")?;
                    return Ok(());
                }
                if lifecycle.active() || queue.ready() {
                    ui.note("[enable model terminals only while idle]")?;
                } else {
                    terminals.enable_model();
                    ui.note("[model terminals enabled for local tasks: unsandboxed, shell policy applies; /bg model off revokes access]")?;
                }
                return Ok(());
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
                return Ok(());
            }
            match terminals.command(workspace, arg) {
                Ok(message) => ui.note(&message)?,
                Err(error) => ui.note(&format!("[background: {error:#}]"))?,
            }
        }

        Ok(())
    }

    pub fn goal(
        &mut self,
        ui: &mut Ui,
        line: &str,
        command: &[&str],
        promotion: Option<&str>,
        private: bool,
    ) -> Result<Option<String>> {
        let Self {
            lifecycle,
            workspace,
            current_session,
            store,
            queue,
            inbox,
            #[cfg(unix)]
            shared,
        } = self;
        let mut label = None;
        if promotion.is_some() && (private || queue.busy() || steering::has_pending(inbox)?) {
            ui.note("[goal: resolve queued work or private attachments before promoting a task]")?;
        } else {
            let bounded = promotion.is_some() && i_protocol::goal_input::until_done(line);
            let draft = lifecycle
                .current()
                .and_then(|r| r.draft.as_ref().map(|task| (task, &r.cancel_file)));
            let request = match (promotion, draft) {
                (Some(""), Some((task, cancel))) => goal::Request::Adopt(task, cancel, bounded),
                (Some(text), _) => goal::Request::Promote(text, bounded),
                (None, _) => goal::Request::Command(line.trim_start()["/goal".len()..].trim()),
            };
            #[cfg(unix)]
            let resolved;
            #[cfg(unix)]
            let request = if let ["/goal", action @ ("accept" | "reject"), rest @ ..] = command {
                if lifecycle.active() || queue.busy() || private || steering::has_pending(inbox)? {
                    ui.note("[goal: resolve active and pending work first]")?;
                    return Ok(None);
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
                        return Ok(None);
                    }
                    Err(error) => {
                        ui.note(&format!("[goal: {error:#}]"))?;
                        return Ok(None);
                    }
                }
            } else {
                request
            };
            match goal::command(
                store,
                current_session,
                workspace,
                request,
                lifecycle.active() || queue.ready(),
            ) {
                Ok((message, task)) => {
                    if promotion.is_none() && matches!(command, ["/goal"] | ["/goal", "status"]) {
                        ui.inspect("Goal", &message)?;
                    } else {
                        ui.note(&message)?;
                    }
                    if promotion.is_some() || task.is_some() {
                        label = Some(
                            goal::label(store, current_session).unwrap_or_else(|_| "Goal".into()),
                        );
                    }
                    if let Some(task) = task {
                        queue.push(task);
                    }
                }
                Err(error) => ui.note(&format!("[goal: {error:#}]"))?,
            }
        }

        Ok(label)
    }

    #[cfg(unix)]
    pub fn share(
        &self,
        ui: &mut Ui,
        command: &[&str],
        bridge: &mut Bridge,
        policy: &LaunchPolicy,
        mode: &Path,
        terminals: &mut background::Terminals,
    ) -> Result<()> {
        let Self {
            shared,
            store,
            current_session,
            ..
        } = self;
        let allow_all = policy.allow_all;
        let Some(host) = shared.as_ref() else {
            ui.note("[Share requires an interactive workspace session]")?;
            return Ok(());
        };
        let args = &command[1..];
        let requested = match args {
            [] => Some(crate::share::Access::Control),
            _ => None,
        };
        if policy.needs_gate(requested) {
            approval::set_mode(mode, "ask")?;
            ui.note("[Share switched to ask mode. Shell commands require approval.]")?;
        }
        if matches!(args, [] | ["view" | "stop"] | ["revoke" | "untrust", ..]) {
            approval::set_mode(mode, &approval::mode(mode)?)?;
            host.state()?.revoke_control_tasks();
        }
        let previous = bridge.access();
        let result = bridge.control(store, current_session, args);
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
            } else if bridge.access().is_none() && approval::mode(mode)? == "ask" {
                ui.note(
                    "[Approval stays in ask mode. Review queued work before using /approval auto.]",
                )?;
            }
        }
        ui.note(&result.unwrap_or_else(|e| format!("[share: {e:#}]")))?;

        Ok(())
    }
}
