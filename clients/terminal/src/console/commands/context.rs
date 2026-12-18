use super::super::{Command, PathBuf, RefCell, Result, Stdio, Ui, activity::Meters, without};
use super::SessionCommands;
impl SessionCommands<'_> {
    pub(in crate::console) fn context(
        &self,
        ui: &mut Ui,
        command: &[&str],
        backend: &[String],
        meters: &RefCell<Meters>,
        rewind_preview: &mut Option<(PathBuf, String)>,
    ) -> Result<bool> {
        let action = command[0];
        let Self {
            current_session,
            workspace,
            binary,
            active,
            busy,
            ..
        } = *self;
        let context_read =
            action == "/context" && (command.len() == 1 || command == ["/context", "show"]);
        let rewind_read = action == "/rewind"
            && matches!(command, ["/rewind"] | ["/rewind", _])
            && command.get(1) != Some(&"apply");
        if context_read && (active || self.queued) {
            let detail = meters.borrow().detail();
            ui.inspect("Context — latest available snapshot, may be stale", &detail)?;
            return Ok(false);
        }
        if busy {
            if rewind_read || context_read {
                ui.inspect(
                    "File changes",
                    "[finish the task and resolve queued work first]",
                )?;
            } else {
                ui.note("[finish the task and resolve queued work first]")?;
            }
            return Ok(false);
        }
        let args = &command[1..];
        let mut task = Command::new(binary);
        if action == "/context" && args == ["undo"] {
            task.args(without(&without(backend, "--session"), "--session-name"));
            task.current_dir(workspace);
        } else {
            task.args(["--dir"]).arg(workspace);
        }
        task.arg("--session").arg(current_session);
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
                    .is_some_and(|(session, shown)| session == current_session && shown == id)
                {
                    ui.note("[preview this change with /rewind ID before applying it]")?;
                    return Ok(false);
                }
                *rewind_preview = None;
                task.args(["--file-rewind", "apply"])
                    .arg(format!("--rewind-id={id}"));
            }
            _ => {
                ui.note("[usage: /context [show|undo] or /rewind [list|ID|apply ID]]")?;
                return Ok(false);
            }
        }
        match task.stdin(Stdio::null()).output() {
            Ok(output) if output.status.success() => {
                if args == ["undo"] {
                    meters.borrow_mut().context.take();
                }
                if let ("/rewind", [id]) = (action, args)
                    && *id != "list"
                {
                    *rewind_preview = Some((current_session.to_owned(), (*id).to_owned()));
                }
                let output = String::from_utf8_lossy(&output.stdout);
                if context_read {
                    ui.inspect("Context", output.trim_end())?;
                } else if rewind_read {
                    ui.inspect("File changes", output.trim_end())?;
                } else {
                    ui.note(output.trim_end())?;
                }
                return Ok(true);
            }
            Ok(output) => {
                let message = format!(
                    "[unchanged: {}]",
                    String::from_utf8_lossy(&output.stderr).trim()
                );
                if context_read || rewind_read {
                    ui.inspect("Inspect", &message)?;
                } else {
                    ui.note(&message)?;
                }
            }
            Err(error) => {
                let message = format!("[unchanged: {error}]");
                if context_read || rewind_read {
                    ui.inspect("Inspect", &message)?;
                } else {
                    ui.note(&message)?;
                }
            }
        }

        Ok(false)
    }
}
