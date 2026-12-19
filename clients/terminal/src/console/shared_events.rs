use super::{
    AtomicBool, Ordering, Path, Result, Task, Ui, Write, approval, image_task,
    lifecycle::Lifecycle, queue::Queue,
};
use crate::share::{commands::Bridge, local::LocalHost};
use std::collections::HashSet;

pub(super) struct SharedEvents<'a> {
    pub shared: &'a Option<LocalHost>,
    pub bridge: &'a mut Bridge,
    pub mode: &'a Path,
    pub inbox: &'a Path,
    pub approval: &'a AtomicBool,
    pub local_tickets: &'a mut HashSet<uuid::Uuid>,
}

impl SharedEvents<'_> {
    pub fn poll(
        self,
        ui: &mut Ui,
        lifecycle: &mut Lifecycle,
        queue: &mut Queue,
        backend: &[String],
    ) -> Result<bool> {
        let Self {
            shared,
            bridge,
            mode,
            inbox,
            approval,
            local_tickets,
        } = self;
        if let Some(notice) = bridge.next_notice() {
            ui.note(&notice)?;
        }
        if let Some(notice) = bridge.exit_notice() {
            approval::set_mode(mode, &approval::mode(mode)?)?;
            bridge.stop();
            if let Some(host) = shared {
                host.state()?.foreground_share(None);
            }
            ui.note(notice)?;
        }
        if let Some(host) = shared
            && (crate::share::commands::background()
                || bridge.access() == Some(crate::share::Access::Control))
        {
            let mut state = host.state()?;
            if crate::share::commands::background()
                && state.idle_expired(lifecycle.active(), queue.ready())
            {
                return Ok(true);
            }
            if approval.load(Ordering::Acquire)
                && let Some(task) = lifecycle.current_mut()
                && task.draft.as_ref().is_some_and(Task::requires_share_gate)
            {
                let description = if state.can_offer_approval() {
                    task.signals.gate.lock().unwrap().take()
                } else {
                    None
                };
                if let Some(allow) = state.approval(description) {
                    drop(state);
                    approval.store(false, Ordering::Release);
                    if let Some(input) = task.child.inner().stdin.as_mut() {
                        input.write_all(if allow { b"y\n" } else { b"n\n" })?;
                        input.flush()?;
                    }
                    if !allow {
                        host.state()?.emit(crate::share::HostEvent::Notice {
                            notice: "Approval denied or expired.".into(),
                        })?;
                    }
                }
            }
        }
        if let Some(host) = shared
            && !lifecycle.exiting
            && !lifecycle.eof
            && (lifecycle.active() || !queue.ready())
        {
            if lifecycle.active() {
                for input in host.session().deliver_steering(inbox)? {
                    ui.note(&format!("[shared queue] {}", input.text))?;
                    ui.mark_tool_input(&input.text, false)?;
                }
            } else if let Some(input) = host.session().claim_followup()? {
                ui.note(&format!("[shared queue] {}", input.text))?;
                let mut task = if let Some(data) = input.png {
                    use base64::Engine;
                    let png = base64::engine::general_purpose::STANDARD.decode(data)?;
                    image_task(input.text, vec![png], vec![], backend)?
                } else {
                    input.text.into()
                };
                task.submission = Some(input.id);
                task.local_ticket = local_tickets.remove(&input.id);
                task.model = input.model;
                queue.push(task);
            }
        }

        Ok(false)
    }
}

pub(super) fn begin(
    task: &Task,
    task_args: &mut Vec<String>,
    shared: &Option<LocalHost>,
    bridge: &Bridge,
    mode: &Path,
    allow_all: bool,
) -> Result<()> {
    if allow_all && let Some(id) = task.submission {
        let granted = match shared {
            Some(host) => {
                host.state()?.take_control_task(id)
                    && bridge.access() == Some(crate::share::Access::Control)
            }
            None => false,
        };
        approval::bind_submission(mode, &id.to_string(), granted)?;
    }

    if let Some(host) = shared {
        match host
            .session()
            .begin(&task.text, !task.memory.is_empty(), task.submission)
        {
            Ok(Some(key)) => task_args.extend(["--completion-key".into(), key.to_string()]),
            Ok(None) => {}
            Err(error) => {
                // Only an uncommitted turn can stay queued for the storage gate.
                if i_session::state::storage::full(&error) && !host.state()?.can_retry_begin() {
                    anyhow::bail!(
                        "Share journal commit uncertain; reopen the session before continuing: {error:#}"
                    );
                }
                return Err(error);
            }
        }
    }

    Ok(())
}
