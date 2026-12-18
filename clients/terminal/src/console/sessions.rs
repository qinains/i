use super::{PickerKind, Ui, console_sessions, new_session, report_local};
use anyhow::{Context, Result, ensure};
use std::{
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

pub(super) struct SessionMenu<'a> {
    pub store: &'a Path,
    pub sessions: &'a Path,
    pub current_session: &'a Path,
    pub workspace: &'a Path,
    pub binary: &'a str,
}
impl SessionMenu<'_> {
    pub fn select(
        &self,
        ui: &mut Ui,
        action: &str,
        args: &[&str],
        busy: impl FnOnce() -> Result<bool>,
        resume_choices: &mut Vec<String>,
    ) -> Result<Option<PathBuf>> {
        let Self {
            store,
            sessions,
            current_session,
            workspace,
            binary,
        } = *self;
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
            return Ok(None);
        }
        if busy()? {
            ui.note("[finish the current task and resolve queued work before switching sessions]")?;
            return Ok(None);
        }
        if let Some(name) = worktree {
            report_local(
                ui,
                Command::new(binary)
                    .arg("--dir")
                    .arg(workspace)
                    .arg("--session")
                    .arg(current_session)
                    .arg(format!("--fork-worktree={name}")),
            )?;
            return Ok(None);
        }
        if action == "/resume" && args.is_empty() {
            match console_sessions::listing(store, sessions, current_session) {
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
                    *resume_choices = list.ids;
                }
                Err(error) => ui.note(&format!("[could not list sessions: {error:#}]"))?,
            }
            return Ok(None);
        }
        let selected = if action == "/new" {
            new_session(store)
        } else if action == "/fork" {
            new_session(store).and_then(|destination| {
                let mut task = Command::new(binary);
                task.arg("--dir")
                    .arg(workspace)
                    .arg("--session")
                    .arg(current_session)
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
                    store,
                    &destination,
                    &format!(
                        "{} (branch)",
                        console_sessions::title(store, current_session)
                    ),
                );
                Ok(destination)
            })
        } else {
            super::resume_session(store, args[0])
        };

        match selected {
            Ok(path) => Ok(Some(path)),
            Err(error) => {
                ui.note(&format!("[Session unchanged: {error:#}]"))?;
                Ok(None)
            }
        }
    }
}

#[cfg(unix)]
impl SessionMenu<'_> {
    pub fn switch(
        &self,
        ui: &mut Ui,
        path: &Path,
        shared: &mut Option<crate::share::local::LocalHost>,
        bridge: &mut crate::share::commands::Bridge,
        cancelled: &std::sync::atomic::AtomicBool,
    ) -> Result<bool> {
        use crate::{
            console_ui::ProgramStatus,
            share::console::{self, Destination},
        };
        let Self {
            store,
            workspace,
            current_session,
            ..
        } = *self;
        let destination = match console::prepare(ui, store, path, workspace, true) {
            Ok(next) => next,
            Err(error) => {
                ui.note(&format!("[Session unchanged: {error:#}]"))?;
                return Ok(false);
            }
        };
        if let Some(host) = shared.as_ref() {
            host.state()?.foreground_share(None);
        }
        bridge.stop();
        match destination {
            Destination::Owner(next) => {
                ui.publisher = next.as_ref().map(|h| h.publisher()).unwrap_or_default();
                *shared = next;
                Ok(true)
            }
            Destination::Guest(client, status) => {
                let publisher = std::mem::take(&mut ui.publisher);
                ui.notification_session(path);
                ui.session_title(console_sessions::explicit_title(store, path))?;
                let outcome = console::attach(client, status, ui, path, workspace, cancelled);

                ui.report_program_status(ProgramStatus::Idle)?;
                ui.notification_session(current_session);
                ui.session_title(console_sessions::explicit_title(store, current_session))?;
                ui.task_status(None, None, false)?;
                ui.reset_tools()?;
                ui.restore_transcript(current_session, workspace)?;
                ui.publisher = publisher;
                match outcome {
                    Ok(()) => ui.note("[left shared session]")?,
                    Err(error) => ui.note(&format!("[shared session disconnected: {error:#}]"))?,
                }

                Ok(false)
            }
        }
    }
}
