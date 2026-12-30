use super::{
    AtomicBool, Ordering, Path, Result, Task, Ui, Write, approval, image_task,
    lifecycle::Lifecycle, queue::Queue,
};
use crate::share::{commands::Bridge, local::LocalHost};
use std::collections::HashSet;

fn deny_unattended(
    signals: &super::process::RunSignals,
    input: Option<&mut impl Write>,
) -> Result<()> {
    if let Some(input) = input {
        signals.reply_approval(input, i_protocol::approval::Decision::Deny)?;
    }
    Ok(())
}

#[test]
fn owner_approval_never_survives_a_closed_or_failing_channel() -> Result<()> {
    let signals = super::process::RunSignals::default();
    deny_unattended(&signals, None::<&mut Vec<u8>>)?;
    let mut pipe = Vec::new();
    deny_unattended(&signals, Some(&mut pipe))?;
    assert_eq!(pipe, b"n\n");
    *signals.local_approval.lock().unwrap() = Some(17);
    let mut closed = &mut [][..];
    assert!(deny_unattended(&signals, Some(&mut closed)).is_err());
    assert!(signals.local_approval.lock().unwrap().is_none());
    Ok(())
}

fn deliver_steering(host: &i_session::share::SessionHost, ui: &mut Ui, inbox: &Path) -> Result<()> {
    let inputs = match host.deliver_steering(inbox) {
        Ok(inputs) => inputs,
        // The Share journal still owns this claim. finish_turn marks it interrupted.
        Err(error) if error.is::<super::steering::TurnFinishing>() => {
            ui.note(
                "[Turn finishing · Share input not delivered; check its receipt before resending]",
            )?;
            return Ok(());
        }
        Err(error) => return Err(error),
    };
    for input in inputs {
        ui.note(&format!("[shared queue] {}", input.text))?;
        ui.mark_tool_input(&input.text, false)?;
    }
    Ok(())
}

#[test]
fn late_share_input_stays_in_the_remote_journal_without_becoming_a_draft() -> Result<()> {
    use super::steering;
    use i_session::share::{Delivery, Input, Intent, SessionHost};
    let dir = tempfile::tempdir()?;
    let inbox = dir.path().join("inbox.json");
    let host = SessionHost::open(dir.path(), None)?;
    let (_, link) = host.begin_linked("local work", false, None)?.unwrap();
    steering::begin_shared_task(&inbox, false, None, None, Some(&link))?;
    super::queue::seal_inbox(&inbox)?;
    let input = Input {
        id: uuid::Uuid::new_v4(),
        intent: Intent::Steer { turn: 1 },
        text: "remote input".into(),
        model: None,
        png: None,
    };
    assert_eq!(
        host.state()?.submit(input.clone())?.delivery,
        Delivery::Queued
    );
    let mut ui = crate::console_ui::tests::decoder();
    ui.apply_draft("unchanged")?;
    deliver_steering(&host, &mut ui, &inbox)?;
    assert_eq!(ui.draft_text(), "unchanged");
    assert!(!steering::has_pending(&inbox)?);
    host.finish(0, &inbox)?;
    assert_eq!(host.state()?.submit(input)?.delivery, Delivery::Interrupted);
    let (_, link) = host.begin_linked("next", false, None)?.unwrap();
    steering::begin_shared_task(&inbox, false, None, None, Some(&link))?;
    let next = Input {
        id: uuid::Uuid::new_v4(),
        intent: Intent::Steer { turn: 2 },
        text: "new correction".into(),
        model: None,
        png: None,
    };
    host.state()?.submit(next.clone())?;
    deliver_steering(&host, &mut ui, &inbox)?;
    assert_eq!(
        host.state()?.submit(next)?.delivery,
        Delivery::Applied { turn: 2 }
    );
    assert_eq!(steering::pending(&inbox)?[0]["text"], "new correction");
    Ok(())
}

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
            // An owner launch is not a shared submission. Never forward a
            // local approval to a controller or leave it waiting on /dev/null.
            if crate::share::commands::background()
                && approval.load(Ordering::Acquire)
                && let Some(task) = lifecycle.current_mut()
                && !task.draft.as_ref().is_some_and(Task::requires_share_gate)
            {
                approval.store(false, Ordering::Release);
                deny_unattended(&task.signals, task.child.inner().stdin.as_mut())?;
                state.emit(crate::share::HostEvent::Notice {
                    notice: "Unattended owner approval denied.".into(),
                })?;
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
                deliver_steering(host.session(), ui, inbox)?;
            } else if let Some(input) = host.session().claim_followup()? {
                ui.note(&format!("[shared queue] {}", input.text))?;
                let mut task = if let Some(data) = input.png {
                    use base64::Engine;
                    let png = base64::engine::general_purpose::STANDARD.decode(data)?;
                    image_task(&input.text, &[png], &[], backend)?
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
) -> Result<Option<i_session::share::HarnessTurn>> {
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
            .begin_linked(&task.text, !task.memory.is_empty(), task.submission)
        {
            Ok(Some((key, share))) => {
                task_args.extend(["--completion-key".into(), key.to_string()]);
                return Ok(Some(share));
            }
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

    Ok(None)
}

#[test]
fn followup_waits_for_the_local_queue_and_consumes_only_its_own_ticket() -> Result<()> {
    use i_session::share::{Delivery, Input, Intent};

    let dir = tempfile::tempdir()?;
    let root = dunce::canonicalize(dir.path())?;
    let shared = Some(LocalHost::bind(&root.join("share"))?);
    let host = shared.as_ref().unwrap();
    let input = Input {
        id: uuid::Uuid::new_v4(),
        intent: Intent::FollowUp,
        text: "queued locally".into(),
        model: None,
        png: None,
    };
    let receipt = || -> Result<_> { Ok(host.state()?.submit(input.clone())?.delivery) };
    assert_eq!(receipt()?, Delivery::Queued);
    let other = uuid::Uuid::new_v4();
    let mut tickets = HashSet::from([input.id, other]);
    let mut ui = crate::console_ui::tests::decoder();
    ui.apply_draft("unsent")?;
    let mut lifecycle = Lifecycle::new();
    let mut queue = Queue::new(Some("local first".into()));
    let mut poll = |life: &mut Lifecycle, queue: &mut Queue, tickets: &mut HashSet<_>| {
        SharedEvents {
            shared: &shared,
            bridge: &mut Bridge::default(),
            mode: &root.join("mode.json"),
            inbox: &root.join("inbox.json"),
            approval: &AtomicBool::new(false),
            local_tickets: tickets,
        }
        .poll(&mut ui, life, queue, &[])
    };
    assert!(!poll(&mut lifecycle, &mut queue, &mut tickets)?);
    assert_eq!(queue.next().unwrap().text, "local first");
    for (exit, eof) in [(true, false), (false, true)] {
        lifecycle.exiting = exit;
        lifecycle.eof = eof;
        assert!(!poll(&mut lifecycle, &mut queue, &mut tickets)?);
        assert!(!queue.ready());
        assert_eq!(receipt()?, Delivery::Queued);
        assert!(tickets.contains(&input.id));
    }
    lifecycle.eof = false;
    assert!(!poll(&mut lifecycle, &mut queue, &mut tickets)?);
    let task = queue.next().unwrap();
    assert_eq!(task.submission, Some(input.id));
    assert_eq!(task.text, input.text);
    assert!(!task.requires_share_gate());
    assert_eq!(tickets, HashSet::from([other]));
    assert_eq!(receipt()?, Delivery::Claimed);
    assert!(!poll(&mut lifecycle, &mut queue, &mut tickets)?);
    assert!(!queue.ready());
    assert_eq!(ui.draft_text(), "unsent");
    Ok(())
}

#[test]
fn lost_control_at_launch_revokes_approval_and_never_replays_a_completed_submission() -> Result<()>
{
    use crate::share::{Access, Input, Intent, Request, Response};
    use i_session::share::Delivery;

    let dir = tempfile::tempdir()?;
    let root = dunce::canonicalize(dir.path())?;
    let mode = root.join("mode.json");
    let inbox = root.join("inbox.json");
    let shared = Some(LocalHost::bind(&root.join("share"))?);
    let host = shared.as_ref().unwrap();
    host.state()?.foreground_share(Some(Access::Control));
    let input = Input {
        id: uuid::Uuid::new_v4(),
        intent: Intent::FollowUp,
        text: "shared task".into(),
        model: None,
        png: None,
    };
    let response = host.session().dispatch(
        Access::Control,
        Request::Submit {
            input: input.clone(),
        },
    )?;
    assert!(matches!(response, Response::Receipt { .. }));
    let mut task = Task::from(input.text.clone());
    task.submission = Some(host.session().claim_followup()?.unwrap().id);
    assert!(task.requires_share_gate());
    let id = input.id.to_string();
    let ask = || approval::requires_ask(Some(&mode), Some(id.as_ref()), true);
    approval::set_mode(&mode, "auto")?;
    approval::bind_submission(&mode, &id, true)?;
    assert!(!ask());
    let bridge = Bridge::default();
    let mut args = Vec::new();
    let link = begin(&task, &mut args, &shared, &bridge, &mode, true)?.unwrap();
    assert!(ask());
    assert!(!host.state()?.take_control_task(input.id));
    assert_eq!(args.len(), 2);
    assert_eq!(args[0], "--completion-key");
    assert!(uuid::Uuid::parse_str(&args[1]).is_ok());
    super::steering::begin_shared_task(&inbox, false, None, None, Some(&link))?;
    host.session().finish(0, &inbox)?;
    let mut retry = Vec::new();
    assert!(begin(&task, &mut retry, &shared, &bridge, &mode, true).is_err());
    assert!(retry.is_empty());
    assert!(ask());
    assert_eq!(
        host.state()?.submit(input)?.delivery,
        Delivery::Completed { turn: 1, status: 0 }
    );
    assert!(host.session().claim_followup()?.is_none());
    Ok(())
}
