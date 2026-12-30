use super::{
    Events, GoalAction, GoalStatus, Input, Intent, Request, Response,
    local::{LocalClient, LocalHost},
};
use crate::console_ui::{Input as Key, PickerKind, Ui};
use anyhow::{Result, bail};
use std::{
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

pub(crate) fn directory(store: &Path, session: &Path) -> Option<PathBuf> {
    let name = crate::console_sessions::name(session)?;
    (session == store.join("sessions").join(format!("{name}.json")))
        .then(|| store.join(format!(".share-{name}")))
}

pub(crate) enum Destination {
    Owner(Option<LocalHost>),
    Guest(LocalClient, Response),
}

// Discovery and binding must finish before changing the current publisher or bridge.
pub(crate) fn prepare(
    ui: &Ui,
    store: &Path,
    session: &Path,
    workspace: &Path,
    allow_attach: bool,
) -> Result<Destination> {
    let path = (ui.is_interactive() && allow_attach)
        .then(|| directory(store, session))
        .flatten();
    let next = discover_or_bind(path.as_deref(), || bind(ui, store, session))?;
    if let Destination::Owner(Some(host)) = &next {
        host.state()?
            .attach_history(session.to_owned(), workspace.to_owned());
    }
    Ok(next)
}

fn discover_or_bind(
    path: Option<&Path>,
    bind: impl FnOnce() -> Result<Option<LocalHost>>,
) -> Result<Destination> {
    let Some(path) = path else {
        return bind().map(Destination::Owner);
    };
    let discover = || {
        let client = LocalClient::discover(path).ok()?;
        let status @ Response::Status { .. } = client.request(Request::Status).ok()? else {
            return None;
        };
        Some(Destination::Guest(client, status))
    };
    let started = std::time::Instant::now();
    if let Some(guest) = discover() {
        return Ok(guest);
    }
    match bind() {
        Err(error) if error.is::<super::HostBusy>() => {
            // A concurrent owner takes its lease before publishing the socket.
            // Retry only discovery, never ownership or a task submission.
            for ms in [0, 10, 20, 40, 80, 160, 200] {
                if started.elapsed() + Duration::from_millis(ms) > Duration::from_millis(600) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(ms));
                if let Some(guest) = discover() {
                    return Ok(guest);
                }
            }
            Err(error)
        }
        result => result.map(Destination::Owner),
    }
}

#[test]
fn concurrent_session_open_discovers_owner_without_replaying_input() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("share");
    let endpoint = path.join("endpoint.json");
    let pending = path.join("pending");
    let _host = LocalHost::bind(&path)?;
    std::fs::rename(&endpoint, &pending)?;
    let (send, receive) = std::sync::mpsc::channel();
    std::thread::scope(|scope| -> Result<()> {
        let clients: Vec<_> = (0..3)
            .map(|_| {
                let ready = send.clone();
                let path = &path;
                scope.spawn(move || -> Result<()> {
                    let destination = discover_or_bind(Some(path), || {
                        let result = LocalHost::bind(path);
                        ready.send(())?;
                        result.map(Some)
                    })?;
                    assert!(matches!(
                        destination,
                        Destination::Guest(
                            _,
                            Response::Status {
                                active_turn: None,
                                ..
                            }
                        )
                    ));
                    Ok(())
                })
            })
            .collect();
        for _ in &clients {
            receive.recv_timeout(Duration::from_secs(3))?;
        }
        std::fs::rename(&pending, &endpoint)?;
        for client in clients {
            client.join().unwrap()?;
        }
        Ok(())
    })?;
    assert!(!path.join("submissions.json").exists());
    // A launch carrying a task must not silently become a guest.
    assert!(
        matches!(discover_or_bind(None, || LocalHost::bind(&path).map(Some)),
        Err(error) if error.is::<super::HostBusy>())
    );
    Ok(())
}

fn bind(ui: &Ui, store: &Path, session: &Path) -> Result<Option<LocalHost>> {
    let background = super::commands::background();
    if !ui.is_interactive() && !background {
        return Ok(None);
    }
    let Some(path) = directory(store, session) else {
        return Ok(None);
    };
    let host =
        LocalHost::bind_session(&path, Some(session), Some(crate::connections::share_models))?;
    host.state()?.on_wake(background, ui.waker());
    let (store, session) = (store.to_owned(), session.to_owned());
    host.state()?
        .goal_reader(move || crate::console::goal::shared_status(&store, &session));
    Ok(Some(host))
}

#[derive(Default)]
struct Questions {
    id: Option<uuid::Uuid>,
    draft: crate::console_editor::Editor,
}

impl Questions {
    fn update(&mut self, prompt: Option<serde_json::Value>, ui: &mut Ui) -> Result<()> {
        let id = prompt
            .as_ref()
            .map(|q| serde_json::from_value(q["id"].clone()))
            .transpose()?;
        if self.id == id {
            return Ok(());
        }
        ui.dismiss_question()?;
        if self.id.is_some() {
            ui.swap_editor(&mut self.draft);
            self.draft = Default::default();
        }
        self.id = id;
        if let Some(q) = prompt {
            ui.swap_editor(&mut self.draft);
            ui.present_question(&q["spec"], &crate::labels::PICKER.answer)?;
        }
        Ok(())
    }

    fn answer(
        &mut self,
        ui: &mut Ui,
        text: String,
        send: impl FnOnce(Request) -> Result<Response>,
    ) -> Result<()> {
        let Some(id) = self.id else {
            ui.note(&format!("[{}]", crate::labels::PICKER.pending))?;
            return Ok(());
        };
        match send(Request::Answer { id, text }) {
            Ok(Response::AnswerAccepted) => {
                self.update(None, ui)?;
                ui.note(&format!("[{}]", crate::labels::PICKER.accepted))?;
            }
            Ok(_) => ui.note("[invalid or stale answer]")?,
            Err(_) => ui.note("[answer delivery unknown; not retried]")?,
        }
        Ok(())
    }
}

fn display_activity(ui: &mut Ui, active_turn: Option<u64>, waiting: bool) -> Result<()> {
    ui.sync_activity(active_turn.is_some(), false, waiting)?;
    ui.refresh_program_title(true)?;
    ui.task_status(
        Some(match super::Phase::of(active_turn, waiting, false) {
            super::Phase::Idle => "[Local · idle]".into(),
            super::Phase::Question => "[Local · waiting for your answer]".into(),
            _ => format!("[Local · Turn {} · running]", active_turn.unwrap()),
        }),
        None,
        false,
    )?;

    Ok(())
}

fn submit_once(
    input: Input,
    mut send: impl FnMut(Request) -> Result<Response>,
) -> Result<Response> {
    let id = input.id;
    match send(Request::Submit { input }) {
        Ok(reply @ (Response::Receipt { .. } | Response::Rejected { .. })) => Ok(reply),
        _ => match send(Request::Lookup { id })? {
            reply @ Response::Receipt { .. } => Ok(reply),
            // Missing receipts do not prove the host never received a submission.
            _ => bail!("unconfirmed submission"),
        },
    }
}

fn goal_label(goal: GoalStatus) -> String {
    let phase = if goal.done {
        "done"
    } else if goal.running {
        "running"
    } else if goal.blocked {
        "blocked"
    } else {
        "open"
    };
    let mut parts = vec![
        phase.to_owned(),
        format!("{} progress records", goal.progress),
    ];
    if goal.checked {
        parts.push("verification required".into());
    }
    if goal.max_turns > 0 {
        parts.push(format!("turn {}/{}", goal.turn, goal.max_turns));
    }
    parts.extend(goal.budget);
    if goal.ticket.is_some() {
        parts.push(if goal.running {
            "/goal pause".into()
        } else {
            "/goal edit TEXT or /goal resume (host confirmation required)".into()
        });
    }
    format!("[goal: {}]", parts.join(" · "))
}

pub(crate) fn attach(
    client: LocalClient,
    status: Response,
    ui: &mut Ui,
    session: &Path,
    workspace: &Path,
    cancelled: &AtomicBool,
) -> Result<()> {
    let mut previous = Default::default();
    ui.swap_editor(&mut previous);
    let result = attach_inner(client, status, ui, session, workspace, cancelled);
    let cleanup = ui.dismiss_question();
    ui.swap_editor(&mut previous);
    cleanup?;
    result
}

fn attach_inner(
    client: LocalClient,
    status: Response,
    ui: &mut Ui,
    session: &Path,
    workspace: &Path,
    cancelled: &AtomicBool,
) -> Result<()> {
    let Response::Status {
        mut cursor,
        mut active_turn,
        question: prompt,
    } = status
    else {
        bail!("host unavailable")
    };
    ui.reset_tools()?;
    ui.restore_transcript(session, workspace)?;
    ui.note("[Local · shared session · text or /queue TEXT · Esc or /leave detaches]")?;
    let mut questions = Questions::default();
    questions.update(prompt, ui)?;
    display_activity(ui, active_turn, questions.id.is_some())?;
    let mut goal_ticket = None;
    let (resume, requests) = std::sync::mpsc::channel();
    let (reply, pages) = std::sync::mpsc::channel();
    let wake = ui.waker();
    let reader = client.clone();
    // At most one outstanding wait. The foreground owns cursor advancement,
    // including the replacement cursor after a snapshot gap.
    std::thread::Builder::new()
        .name("i-share-events".into())
        .spawn(move || {
            while let Ok(request) = requests.recv() {
                if reply.send(reader.request(request)).is_err() {
                    break;
                }
                wake();
            }
        })?;
    resume.send(Request::Events { cursor })?;
    while !cancelled.load(Ordering::Acquire) {
        let response = match pages.try_recv() {
            Ok(Ok(Response::HostInfo { stopping: true, .. })) => {
                ui.note("[Local session host closed]")?;
                break;
            }
            Ok(Err(error)) => {
                ui.note("[Local session disconnected; check history before resending]")?;
                return Err(error);
            }
            Ok(Ok(response)) => Some(response),
            Err(std::sync::mpsc::TryRecvError::Disconnected) => bail!("share event reader stopped"),
            Err(std::sync::mpsc::TryRecvError::Empty) => None,
        };
        if let Some(response) = response {
            let Response::Events { page } = response else {
                bail!("invalid host response")
            };
            match page {
                Events::SnapshotRequired { .. } => {
                    let Response::Status {
                        cursor: latest,
                        active_turn: turn,
                        question: prompt,
                    } = client.request(Request::Status)?
                    else {
                        bail!("host unavailable")
                    };
                    cursor = latest;
                    active_turn = turn;
                    ui.reset_tools()?;
                    ui.restore_transcript(session, workspace)?;
                    questions.update(prompt, ui)?;
                }
                Events::Page {
                    events,
                    cursor: end,
                } => {
                    for event in events {
                        use super::HostEvent;
                        match std::sync::Arc::unwrap_or_clone(event.payload) {
                            HostEvent::ApprovalChanged | HostEvent::Meter { .. } => {}
                            HostEvent::Question { question: prompt } => {
                                questions.update(prompt, ui)?
                            }
                            HostEvent::Started { start, text } => {
                                active_turn = Some(start);
                                ui.begin_tool_turn()?;
                                ui.note(&format!("> {}", text.replace('\x1b', "")))?;
                            }
                            HostEvent::User { user } => {
                                ui.note(&format!("> {}", user.replace('\x1b', "")))?;
                                ui.mark_tool_input(&user, false)?;
                            }
                            HostEvent::Output { stdout } => ui.remote_output(Some(&stdout))?,
                            HostEvent::OutputEnd => ui.remote_output(None)?,
                            HostEvent::Tool { tool } => ui.tool_events([tool].into())?,
                            HostEvent::Finished { finished } => {
                                active_turn = None;
                                questions.update(None, ui)?;
                                ui.turn_outcome(finished == 0)?;
                                if finished == 0 {
                                    ui.finish_tool_turn()?;
                                } else {
                                    ui.note(&format!("[shared task stopped: {finished}]"))?;
                                }
                            }
                            HostEvent::Notice { notice } => ui.note(&notice.replace('\x1b', ""))?,
                            HostEvent::Receipt { receipt }
                                if receipt.delivery == super::Delivery::Interrupted =>
                            {
                                ui.note(&format!("[submission #{} interrupted]", receipt.sequence))?
                            }
                            HostEvent::Receipt { .. } => {}
                        }
                    }
                    cursor = end;
                }
            }
            display_activity(ui, active_turn, questions.id.is_some())?;
            resume.send(Request::Wait { cursor })?;
        }
        // The event reader wakes the UI; the timeout only covers resize/signals.
        match ui.next(Duration::from_secs(1))? {
            Some(Key::Escape | Key::Cancel | Key::Eof) => break,
            Some(Key::Picked(PickerKind::Question, value)) => {
                questions.answer(ui, value, |request| client.request(request))?;
            }
            Some(Key::Line(line)) => {
                if let Some(text) = line.strip_prefix("/answer ") {
                    questions.answer(ui, text.into(), |request| client.request(request))?;
                    continue;
                }
                if line.trim() == "/answer" {
                    ui.note("[usage: /answer TEXT]")?;
                    continue;
                }
                if questions.id.is_some() && !line.trim_start().starts_with('/') {
                    questions.answer(ui, line, |request| client.request(request))?;
                    continue;
                }
                if matches!(line.trim(), "/leave" | "/exit") {
                    break;
                }
                let command = line.split_whitespace().next();
                if command == Some("/context") {
                    if !matches!(line.trim(), "/context" | "/context show") {
                        ui.note("[change context on the host console; nothing sent]")?;
                    } else if let Ok(Response::ContextStatus { stats }) =
                        client.request(Request::ContextStatus)
                    {
                        ui.note(&serde_json::to_string_pretty(&stats)?)?;
                    } else {
                        ui.note("[context unavailable]")?;
                    }
                    continue;
                }
                if command == Some("/goal") {
                    let arg = line.trim_start()["/goal".len()..].trim();
                    if !matches!(arg, "" | "status") {
                        let action = match arg {
                            "pause" => GoalAction::Pause,
                            "resume" => GoalAction::Resume,
                            text if text.starts_with("edit ") => {
                                GoalAction::Edit(text[5..].trim().into())
                            }
                            _ => {
                                ui.note("[manage goals on the host console; nothing sent]")?;
                                continue;
                            }
                        };
                        let Some(ticket) = goal_ticket.take() else {
                            ui.note("[inspect /goal first; nothing sent]")?;
                            continue;
                        };
                        match client.request(Request::GoalAction { ticket, action }) {
                            Ok(Response::Accepted) if arg == "pause" => {
                                ui.note("[goal pause requested]")?
                            }
                            Ok(Response::Accepted) => {
                                ui.note("[goal request awaiting host confirmation; not executed]")?
                            }
                            Ok(_) => ui.note("[stale or unavailable action; check /goal]")?,
                            Err(_) => ui.note("[unknown delivery; check the host, not retried]")?,
                        }
                        continue;
                    }
                    goal_ticket = None;
                    match client.request(Request::GoalStatus) {
                        Ok(Response::GoalStatus { goal: Some(goal) }) => {
                            goal_ticket = goal.ticket;
                            ui.note(&goal_label(goal))?
                        }
                        Ok(Response::GoalStatus { goal: None }) => ui.note("[no saved goal]")?,
                        _ => ui.note("[goal unavailable]")?,
                    }
                    continue;
                }
                if command == Some("/bg") {
                    let command = line.trim_start()[3..].trim_start().to_owned();
                    match client.request(Request::OwnerTerminal { command }) {
                        Ok(Response::OwnerTerminal { text }) => ui.note(&text)?,
                        Ok(Response::Rejected { reason }) => ui.note(&reason)?,
                        _ => ui.note("[terminal response unknown; inspect /bg before retrying]")?,
                    }
                    continue;
                }
                let (intent, text) = match line.strip_prefix("/queue ") {
                    Some(text) => (Intent::FollowUp, text),
                    None => (
                        active_turn.map_or(Intent::FollowUp, |turn| Intent::Steer { turn }),
                        line.strip_prefix("/steer ").unwrap_or(&line),
                    ),
                };
                let input = Input {
                    id: uuid::Uuid::new_v4(),
                    intent,
                    png: None,
                    model: None,
                    text: text.into(),
                };
                match submit_once(input, |request| client.request(request)) {
                    Ok(Response::Receipt { receipt }) => {
                        use super::Delivery;
                        let label = match receipt.delivery {
                            Delivery::Queued => "queued",
                            Delivery::Claimed | Delivery::Applied { .. } => "running",
                            Delivery::Completed { status: 0, .. } => "finished",
                            Delivery::Completed { .. } => "stopped",
                            Delivery::Interrupted => "interrupted",
                        };
                        ui.note(&format!("[{label} #{}]", receipt.sequence))?
                    }
                    Ok(Response::Rejected { reason }) => {
                        ui.note(&format!("[not queued: {reason}]"))?;
                        ui.restore_draft(&line, vec![], &[])?;
                    }
                    _ => {
                        ui.restore_draft(&line, vec![], &[])?;
                        ui.note("[submission outcome unknown; not retried; check history before resending]")?;
                    }
                }
            }
            Some(_) => ui.note("[shared client accepts text only]")?,
            None => {}
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::share::{Delivery, Receipt};

    #[test]
    fn question_snapshot_preserves_draft_and_never_resubmits_stale_answers() {
        let mut ui = crate::console_ui::tests::decoder();
        let mut questions = Questions::default();
        let id = uuid::Uuid::new_v4();
        let prompt = serde_json::json!({"id":id,"spec":{"question":"Choose","options":["A","B"]}});
        let mut editor = crate::console_editor::Editor::default();
        editor.text = "original".into();
        ui.swap_editor(&mut editor);
        questions.update(Some(prompt.clone()), &mut ui).unwrap();
        editor.text = "partial reply".into();
        ui.swap_editor(&mut editor);
        questions.update(Some(prompt), &mut ui).unwrap();
        ui.swap_editor(&mut editor);
        assert_eq!(editor.text, "partial reply");
        questions
            .answer(&mut ui, "/answer B".into(), |req| {
                assert!(
                    matches!(req,Request::Answer{id:target,text} if target==id && text=="/answer B")
                );
                Ok(Response::AnswerAccepted)
            })
            .unwrap();
        questions
            .answer(&mut ui, "2".into(), |_| panic!("stale answer sent"))
            .unwrap();
        ui.swap_editor(&mut editor);
        assert_eq!(editor.text, "original");
    }

    #[test]
    fn lost_ack_only_checks_the_original_id() {
        for found in [false, true] {
            let id = uuid::Uuid::new_v4();
            let input = Input {
                id,
                text: "once".into(),
                intent: Intent::FollowUp,
                png: None,
                model: None,
            };
            let mut calls = 0;
            let result = submit_once(input, |req| {
                calls += 1;
                match (calls, req) {
                    (1, Request::Submit { input }) if input.id == id => {
                        bail!("lost acknowledgment")
                    }
                    (2, Request::Lookup { id: lookup }) if lookup == id => {
                        if found {
                            Ok(Response::Receipt {
                                receipt: Receipt {
                                    sequence: 1,
                                    delivery: Delivery::Interrupted,
                                },
                            })
                        } else {
                            Ok(Response::Rejected {
                                reason: "missing".into(),
                            })
                        }
                    }
                    _ => panic!("unexpected request"),
                }
            });
            assert_eq!(calls, 2);
            assert_eq!(result.is_ok(), found);
        }
    }

    #[test]
    fn restart_after_lost_ack_reconciles_the_receipt_without_requeueing() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("share");
        let mut owner = Some(LocalHost::bind(&path)?);
        let old = LocalClient::discover(&path)?;
        let mut input = Input {
            id: uuid::Uuid::new_v4(),
            text: "once".into(),
            intent: Intent::FollowUp,
            png: None,
            model: None,
        };
        let Response::Receipt { receipt } = submit_once(input.clone(), |request| match request {
            Request::Submit { .. } => {
                assert!(matches!(old.request(request)?, Response::Receipt { .. }));
                drop(owner.take());
                owner = Some(LocalHost::bind(&path)?);
                bail!("ack lost at restart")
            }
            Request::Lookup { id } if id == input.id => {
                LocalClient::discover(&path)?.request(request)
            }
            _ => panic!("unexpected retry"),
        })?
        else {
            bail!("missing receipt")
        };
        assert_eq!(receipt.delivery, Delivery::Interrupted);
        assert!(old.request(Request::Status).is_err());
        let Destination::Guest(client, _) =
            discover_or_bind(Some(&path), || panic!("duplicate owner"))?
        else {
            panic!("expected reattachment")
        };
        let owner = owner.unwrap();
        let cursor = owner.state()?.cursor();
        assert!(matches!(submit_once(input.clone(), |r| client.request(r))?,
            Response::Receipt { receipt: replay } if replay == receipt));
        input.text = "different".into();
        assert!(matches!(
            submit_once(input, |r| client.request(r))?,
            Response::Rejected { .. }
        ));
        assert_eq!(owner.state()?.cursor(), cursor);
        assert!(owner.session().claim_followup()?.is_none());
        Ok(())
    }

    #[test]
    fn attach_restores_local_editor_after_bad_event_or_disconnect() -> Result<()> {
        use crate::share::{Access, HostEvent};
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("share");
        let owner = LocalHost::bind(&path)?;
        let client = LocalClient::discover(&path)?;
        let status = client.request(Request::Status)?;
        owner.state()?.foreground_share(Some(Access::Control));
        owner.session().begin("work", false, None)?;
        owner.state()?.emit(HostEvent::User {
            user: "correction".into(),
        })?;
        owner.state()?.emit(HostEvent::output(b"partial"))?;
        owner.state()?.emit(HostEvent::OutputEnd)?;
        owner.session().finish(0, &dir.path().join("inbox.json"))?;
        owner.session().begin("next", false, None)?;
        owner
            .state()?
            .ask(&serde_json::json!({"question":"Choose","options":["A","B"]}))?;
        owner.state()?.emit(HostEvent::Question {
            question: Some(serde_json::json!({"id":null})),
        })?;
        let mut ui = crate::console_ui::tests::decoder();
        ui.apply_draft("unsent")?;
        let workspace = dir.path();
        let path = workspace.join("session.json");
        let stop = AtomicBool::new(false);
        let mut run = |status| {
            let result = attach(client.clone(), status, &mut ui, &path, workspace, &stop);
            assert_eq!(ui.draft_text(), "unsent");
            result.unwrap_err()
        };
        assert!(run(status).is::<serde_json::Error>());
        assert!(owner.state()?.take_reply().is_none());
        let waiting = client.request(Request::Status)?;
        drop(owner);
        assert!(run(waiting).is::<std::io::Error>());
        Ok(())
    }

    #[test]
    fn goal_actions_require_a_fresh_ticket_when_the_turn_changes() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("share");
        let owner = LocalHost::bind(&path)?;
        owner.state()?.goal_reader(|| {
            Ok(Some(GoalStatus {
                done: false,
                checked: true,
                turn: 2,
                max_turns: 4,
                budget: Some("fixture budget".into()),
                progress: 1,
                blocked: true,
                running: false,
                ticket: None,
                revision: "private".into(),
            }))
        });
        let client = LocalClient::discover(&path)?;
        let read = || -> Result<_> {
            let Response::GoalStatus { goal: Some(goal) } = client.request(Request::GoalStatus)?
            else {
                bail!("missing goal")
            };
            assert!(goal.revision.is_empty());
            Ok((goal.ticket.unwrap(), goal_label(goal)))
        };
        let (old, blocked) = read()?;
        assert!(blocked.contains("blocked"));
        assert!(blocked.contains("turn 2/4"));
        assert!(blocked.contains("host confirmation required"));
        owner.session().begin("continue", false, None)?;
        owner.state()?.set_goal_running(true);
        let (fresh, running) = read()?;
        assert!(running.contains("/goal pause"));
        let pause = |ticket| {
            client.request(Request::GoalAction {
                ticket,
                action: GoalAction::Pause,
            })
        };
        assert!(matches!(pause(old)?, Response::Rejected { .. }));
        assert!(!owner.state()?.take_interrupt());
        assert!(matches!(pause(fresh)?, Response::Accepted));
        assert!(owner.state()?.take_interrupt());
        assert!(matches!(pause(fresh)?, Response::Rejected { .. }));
        assert!(!owner.state()?.take_interrupt());
        Ok(())
    }
}
