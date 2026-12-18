use super::super::{Command, Path, Result, Stdio, Ui, console_sessions, report_local, steering};

pub(super) fn export(
    ui: &mut Ui,
    command: &[&str],
    binary: &str,
    workspace: &Path,
    current_session: &Path,
    active: bool,
) -> Result<()> {
    if active {
        ui.note("[finish the current task before exporting]")?;
        return Ok(());
    }
    let mut child = Command::new(binary);
    child
        .arg("--dir")
        .arg(workspace)
        .arg("--session")
        .arg(current_session)
        .arg("--session-export");
    let evidence = match command {
        ["/export"] => &command[1..],
        ["/export", "preview", rest @ ..] => rest,
        ["/export", "save", path, rest @ ..] => {
            child.arg("--export-to").arg(path);
            rest
        }
        _ => {
            ui.note(
                "[usage: /export preview [OUTPUT_ID ...] or /export save PATH [OUTPUT_ID ...]]",
            )?;
            return Ok(());
        }
    };
    for id in evidence {
        child.arg(format!("--export-evidence={id}"));
    }
    report_local(ui, &mut child)?;

    Ok(())
}
pub(super) fn task_card(
    ui: &mut Ui,
    line: &str,
    binary: &str,
    workspace: &Path,
    current_session: &Path,
    busy: bool,
    inbox: &Path,
) -> Result<()> {
    let argument = line.trim().strip_prefix("/task").unwrap_or_default().trim();
    let mutation = match argument {
        "" | "show" => {
            match console_sessions::task_brief(current_session, workspace) {
                Ok(Some(brief)) => ui.inspect("Task", &brief)?,
                Ok(None) => ui.inspect("Task", "[no active task card; use /task set FILE]")?,
                Err(_) => ui.inspect("Task", "[could not read this session's task card]")?,
            }
            return Ok(());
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
        return Ok(());
    };
    if busy || !steering::pending(inbox)?.is_empty() {
        ui.note("[finish the current task and resolve queued work before changing its task card]")?;
        return Ok(());
    }
    let mut command = Command::new(binary);
    command
        .args(["--task-card", action, "--dir"])
        .arg(workspace)
        .arg("--session")
        .arg(current_session)
        .current_dir(workspace);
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
            if let Ok(Some(brief)) = console_sessions::task_brief(current_session, workspace) {
                ui.note(&brief)?;
            }
        }
        _ => ui.note("[task card not changed; check the session lock, file and JSON schema]")?,
    }

    Ok(())
}

pub(super) fn markdown(
    ui: &mut Ui,
    command: &[&str],
    workspace: &Path,
    current_session: &Path,
) -> Result<()> {
    let number = match command {
        [_] => Some(1),
        [_, n] => n.parse::<usize>().ok().filter(|n| *n > 0),
        _ => None,
    };
    if !ui.is_interactive() {
        ui.note("[requires a local interactive terminal]")?;
    } else if let Some(n) = number {
        match console_sessions::raw_reply(current_session, workspace, n) {
            Ok(text) if command.first() == Some(&"/copy") => {
                match crate::clipboard::write_markdown(&text) {
                    Ok(()) => ui.note(&format!("[copied Markdown · reply {n}]"))?,
                    Err(error) => ui.note(&format!("[copy failed: {error}; try /raw {n}]"))?,
                }
            }
            Ok(text) => ui.inspect("Raw Markdown", &text.replace('\x1b', "\\x1b"))?,
            Err(error) => ui.note(&format!("[Markdown unavailable: {error}]"))?,
        }
    } else {
        ui.note("[usage: /copy [N] or /raw [N]; 1 = latest saved assistant reply]")?;
    }

    Ok(())
}
