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

#[cfg(all(test, unix))]
mod tests {
    use super::super::SessionCommands;
    use super::*;
    use crate::{console::activity::Meters, console_ui::tests::decoder, statusline::ContextMeter};
    use std::{cell::RefCell, fs, os::unix::fs::PermissionsExt};

    fn recorder<'a>(binary: &'a Path, session: &'a Path) -> Result<SessionCommands<'a>> {
        fs::write(
            binary,
            "#!/bin/sh\nprintf '%s\\n' \"$@\" >> \"$0.args\"\ntest ! -f \"$0.fail\"\n",
        )?;
        fs::set_permissions(binary, fs::Permissions::from_mode(0o700))?;
        Ok(SessionCommands {
            current_session: session,
            workspace: binary.parent().unwrap(),
            binary: binary.to_str().unwrap(),
            active: false,
            queued: false,
            busy: false,
        })
    }

    #[test]
    fn session_dispatch_respects_inbox_and_keeps_paths_and_evidence_literal() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let session = root.join("current.json");
        let inbox = root.join("inbox.json");
        let binary = root.join("backend");
        let log = binary.with_extension("args");
        let mut commands = recorder(&binary, &session)?;
        let mut ui = decoder();
        let mut send = |cmd: &SessionCommands<'_>, line: &str| {
            let words: Vec<_> = line.split_whitespace().collect();
            cmd.dispatch(&mut ui, &words, line, &inbox)
        };

        assert!(!send(&commands, "/other")?);
        assert!(send(&commands, "/export save")?);
        assert!(send(&commands, "/task set")?);
        commands.active = true;
        commands.busy = true;
        assert!(send(&commands, "/export save result")?);
        assert!(send(&commands, "/task clear")?);
        commands.active = false;
        commands.busy = false;
        steering::enqueue(&inbox, "keep queued")?;
        let original = fs::read(&inbox)?;
        assert!(send(&commands, "/task clear")?);
        assert_eq!(fs::read(&inbox)?, original);
        fs::write(&inbox, b"broken")?;
        assert!(send(&commands, "/task set card").is_err());
        assert_eq!(fs::read(&inbox)?, b"broken");
        assert!(!log.exists());

        fs::remove_file(&inbox)?;
        assert!(send(&commands, "/task set --draft card.json")?);
        let card = root.join("--draft card.json");
        let (root, current, card) = (root.display(), session.display(), card.display());
        let target = format!("--dir\n{root}\n--session\n{current}\n");
        let set = format!("--task-card\nset\n{target}--task-card-file\n{card}\n");
        assert_eq!(fs::read_to_string(&log)?, set);
        assert!(send(&commands, "/export save out.md ref --option")?);
        let export = format!("{target}--session-export\n--export-to\nout.md\n");
        let evidence = "--export-evidence=ref\n--export-evidence=--option\n";
        assert_eq!(fs::read_to_string(log)?, format!("{set}{export}{evidence}"));
        assert!(!session.exists());
        Ok(())
    }

    #[test]
    fn undo_uses_current_session_and_invalidates_meter_only_on_success() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let binary = dir.path().join("backend");
        let session = dir.path().join("current.json");
        let mut commands = recorder(&binary, &session)?;
        let backend = ["--session", "other", "--session-name=old", "--ask"].map(String::from);
        let meter = ContextMeter::parse(br#"{"used":2,"capacity":10}"#).unwrap();
        let meters = RefCell::new(Meters::default());
        meters.borrow_mut().context = Some(meter);
        let mut ui = decoder();
        let args = ["/context", "undo"];
        let mut undo = |cmd: &SessionCommands<'_>| {
            cmd.context(&mut ui, &args, &backend, &meters, &mut None, true)
        };
        commands.busy = true;
        assert!(!undo(&commands)?);
        assert!(!binary.with_extension("args").exists());
        commands.busy = false;
        fs::write(binary.with_extension("fail"), "")?;
        assert!(!undo(&commands)?);
        assert_eq!(meters.borrow().context, Some(meter));
        fs::remove_file(binary.with_extension("fail"))?;
        assert!(undo(&commands)?);
        assert_eq!(meters.borrow().context, None);
        let expected = format!(
            "--ask\n--session\n{}\n--session-context\nundo\n",
            session.display()
        );
        assert_eq!(
            fs::read_to_string(binary.with_extension("args"))?,
            expected.repeat(2)
        );
        Ok(())
    }

    #[test]
    fn rewind_requires_matching_preview_and_spends_it_even_on_failure() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let binary = dir.path().join("backend");
        let session = dir.path().join("current.json");
        let mut commands = recorder(&binary, &session)?;
        let log = binary.with_extension("args");
        let mut ui = decoder();
        let meters = RefCell::new(Meters::default());
        let args = ["/rewind", "apply", "a"];
        let mut apply = |cmd: &SessionCommands<'_>, preview: &mut _| {
            cmd.context(&mut ui, &args, &[], &meters, preview, false)
        };
        for entry in [
            (dir.path().join("other.json"), "a".into()),
            (session.clone(), "b".into()),
        ] {
            let mut preview = Some(entry.clone());
            assert!(!apply(&commands, &mut preview)?);
            assert_eq!(preview, Some(entry));
        }
        let mut preview = Some((session.clone(), "a".into()));
        commands.busy = true;
        assert!(!apply(&commands, &mut preview)?);
        assert!(preview.is_some());
        assert!(!log.exists());
        commands.busy = false;
        fs::write(binary.with_extension("fail"), "")?;
        assert!(!apply(&commands, &mut preview)?);
        assert!(preview.is_none());
        fs::remove_file(binary.with_extension("fail"))?;
        assert!(!apply(&commands, &mut preview)?);
        assert_eq!(
            fs::read_to_string(log)?,
            format!(
                "--dir\n{}\n--session\n{}\n--file-rewind\napply\n--rewind-id=a\n",
                dir.path().display(),
                session.display()
            )
        );
        Ok(())
    }
}
