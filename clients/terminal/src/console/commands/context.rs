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
        external: bool,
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
        let diff = action == "/context"
            && matches!(&command[1..], ["diff"] | ["diff", "1" | "2" | "3" | "4"]);
        let context_read =
            action == "/context" && (command.len() == 1 || command == ["/context", "show"]);
        let rewind_read = action == "/rewind"
            && matches!(command, ["/rewind"] | ["/rewind", _])
            && command.get(1) != Some(&"apply");
        if context_read && (active || self.queued) {
            let detail = meters.borrow().detail();
            ui.inspect(&format!("{} · ≈", crate::labels::CONTEXT[0]), &detail)?;
            return Ok(false);
        }
        if busy {
            if rewind_read || context_read || diff {
                ui.inspect(
                    if diff || context_read {
                        &crate::labels::CONTEXT[0]
                    } else {
                        &crate::labels::WORK[1]
                    },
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
        if action == "/rewind" && external {
            task.arg("--allow-all");
        }
        match (action, args) {
            ("/context", [] | ["show"]) => {
                task.args(["--session-context", "show"]);
            }
            ("/context", _) if diff => {
                task.arg("--session-context").arg(args.concat());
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
                ui.note("[usage: /context [show|diff [1-4]|undo] or /rewind [list|ID|apply ID]]")?;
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
                    let base = id.split_once('@').map_or(*id, |(base, _)| base);
                    *rewind_preview = Some((current_session.to_owned(), base.to_owned()));
                }
                let output = String::from_utf8_lossy(&output.stdout);
                if diff {
                    ui.inspect(&crate::labels::CONTEXT[6], output.trim_end())?;
                } else if context_read {
                    let [title, _, _, _, _, _, _, freed, _] = &*crate::labels::CONTEXT;
                    let mut detail = String::new();
                    if let Ok(report) = serde_json::from_str::<serde_json::Value>(&output) {
                        let sealed = &report["sealed_working_copy"];
                        let sizes = sealed
                            .get("by_role")
                            .unwrap_or(&report["text_bytes"]["projected_by_role"]);
                        detail.push_str(&super::super::activity::context_breakdown(
                            ["system", "user", "assistant", "tool_arguments", "tool"]
                                .map(|key| sizes[key].as_u64().unwrap_or_default()),
                        ));
                        detail.push('\n');
                        let removed = sealed["text_bytes"]
                            .as_u64()
                            .map(|n| {
                                report["text_bytes"]["original"]
                                    .as_u64()
                                    .unwrap_or_default()
                                    .saturating_sub(n)
                            })
                            .or_else(|| report["text_bytes_removed"].as_u64())
                            .unwrap_or_default();
                        detail.push_str(&format!("{freed}: {removed} B\n\n"));
                    }
                    detail.push_str(output.trim_end());
                    ui.inspect(title, &detail)?;
                } else if rewind_read {
                    ui.inspect(&crate::labels::WORK[1], output.trim_end())?;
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
                if context_read || rewind_read || diff {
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
