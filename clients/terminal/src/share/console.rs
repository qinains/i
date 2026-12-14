use super::{
    Events, GoalAction, GoalStatus, Input, Intent, Request, Response,
    local::{LocalClient, LocalHost},
};
use crate::console_ui::{Input as Key, Ui};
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

pub(crate) fn bind(ui: &mut Ui, store: &Path, session: &Path) -> Result<Option<LocalHost>> {
    ui.publisher = Default::default();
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
    ui.publisher = host.publisher();
    Ok(Some(host))
}

fn show_question(prompt: Option<serde_json::Value>, ui: &mut Ui) -> Result<Option<uuid::Uuid>> {
    let Some(q) = prompt else {
        return Ok(None);
    };
    let mut label = format!("? {}", q["spec"]["question"].as_str().unwrap_or_default());
    if let Some(items) = q["spec"]["options"].as_array() {
        for (i, item) in items.iter().enumerate() {
            label.push_str(&format!(
                "\n  {}. {}",
                (b'A' + i as u8) as char,
                item.as_str().unwrap_or_default()
            ));
        }
    }
    ui.choice_note(&format!("{label}\n/answer B: details · /answer TEXT"))?;
    Ok(Some(serde_json::from_value(q["id"].clone())?))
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
    ui: &mut Ui,
    session: &Path,
    workspace: &Path,
    cancelled: &AtomicBool,
) -> Result<()> {
    let Response::Status {
        mut cursor,
        mut active_turn,
        question: prompt,
    } = client.request(Request::Status)?
    else {
        bail!("host unavailable")
    };
    ui.reset_tools()?;
    ui.restore_transcript(session, workspace)?;
    ui.note("[Local · shared session · text or /queue TEXT · Esc or /leave detaches]")?;
    let mut question = show_question(prompt, ui)?;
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
            Ok(response) => Some(response?),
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
                    question = show_question(prompt, ui)?;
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
                                question = show_question(prompt, ui)?
                            }
                            HostEvent::Started { start, text } => {
                                active_turn = Some(start);
                                ui.begin_tool_turn()?;
                                ui.note(&format!("> {}", text.replace('\x1b', "")))?;
                            }
                            HostEvent::User { user } => {
                                ui.note(&format!("> {}", user.replace('\x1b', "")))?
                            }
                            HostEvent::Output { stdout } => ui.remote_output(Some(&stdout))?,
                            HostEvent::OutputEnd => ui.remote_output(None)?,
                            HostEvent::Tool { tool } => ui.tool_events([tool].into())?,
                            HostEvent::Finished { finished } => {
                                active_turn = None;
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
            ui.task_status(
                Some(
                    match super::Phase::of(active_turn, question.is_some(), false) {
                        super::Phase::Idle => "[Local · idle]".into(),
                        super::Phase::Question => "[Local · waiting for your answer]".into(),
                        _ => format!("[Local · Turn {} · running]", active_turn.unwrap()),
                    },
                ),
                None,
                false,
            )?;
            resume.send(Request::Wait { cursor })?;
        }
        // The event reader wakes the UI; the timeout only covers resize/signals.
        match ui.next(Duration::from_secs(1))? {
            Some(Key::Escape | Key::Cancel | Key::Eof) => break,
            Some(Key::Line(line)) => {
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
                if let Some(text) = line.strip_prefix("/answer ") {
                    if let Some(id) = question {
                        match client.request(Request::Answer {
                            id,
                            text: text.into(),
                        }) {
                            Ok(Response::AnswerAccepted) => ui.note("[answer accepted]")?,
                            Ok(_) => ui.note("[invalid or stale answer]")?,
                            Err(_) => ui.note("[answer delivery unknown; not retried]")?,
                        }
                    } else {
                        ui.note("[no pending question]")?;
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
}
