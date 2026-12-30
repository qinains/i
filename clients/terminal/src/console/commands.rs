use super::*;

pub(super) fn inspect(
    ui: &mut Ui,
    current_session: &Path,
    workspace: &Path,
    paths: &AppPaths,
    line: &str,
    command: &[&str],
) -> Result<bool> {
    let command_name = command.first().copied();
    if command_name == Some("/history") {
        if line.contains(['\n', '\r']) {
            ui.note("[usage: /history [QUERY]]")?;
            return Ok(true);
        }
        let mut query = line.trim().strip_prefix("/history").unwrap().trim();
        let mut role = "user";
        for (flag, selected) in [("--assistant", "assistant"), ("--tool", "tool")] {
            if let Some(rest) = query
                .strip_prefix(flag)
                .filter(|rest| rest.is_empty() || rest.starts_with(char::is_whitespace))
            {
                query = rest.trim();
                role = selected;
                break;
            }
        }
        match console_sessions::search_inputs(current_session, workspace, query, role) {
            Ok(items) if items.is_empty() => {
                ui.inspect("History", "[no matching messages in this session]")?
            }
            Ok(items) => {
                let mut lines = vec!["History (up to 20 results, newest first):".to_owned()];
                lines.extend(
                    items
                        .into_iter()
                        .enumerate()
                        .map(|(i, item)| format!("  {}. {item}", i + 1)),
                );
                ui.inspect("History", &lines.join("\n"))?;
            }
            Err(error) => ui.inspect("History", &format!("[history unavailable: {error:#}]"))?,
        }
        return Ok(true);
    }
    if command_name == Some("/outputs") {
        match console_sessions::archived_outputs(current_session, &command[1..]) {
            Ok(output) => ui.inspect("Outputs", &output)?,
            Err(error) => ui.inspect("Outputs", &format!("[outputs unavailable: {error:#}]"))?,
        }
        return Ok(true);
    }
    if command_name == Some("/skills") {
        let query = line.trim().strip_prefix("/skills").unwrap().trim();
        let all = query
            .strip_prefix("--all")
            .filter(|rest| rest.is_empty() || rest.starts_with(char::is_whitespace));
        match console_sessions::list_skills(
            workspace,
            paths,
            all.unwrap_or(query).trim(),
            all.is_some(),
        ) {
            Ok(output) => ui.inspect("Skills", &output)?,
            Err(error) => ui.inspect("Skills", &format!("[skills unavailable: {error:#}]"))?,
        }
        return Ok(true);
    }

    Ok(false)
}

pub(super) fn tools(ui: &mut Ui, args: &[&str], occupied: bool) -> Result<()> {
    match args {
        [] => {
            let items = ui.tool_log().list();
            if items.is_empty() {
                ui.note("[no tool calls captured by this console for this session]")?;
            } else if ui.is_interactive() {
                if occupied {
                    ui.note("[resolve the current selection before opening the tool list]")?;
                } else {
                    ui.choice_note("Choose a recent tool call to inspect")?;
                    ui.open_picker(
                        PickerKind::Tool,
                        items
                            .into_iter()
                            .map(|(number, label)| (label, format!("/tools {number}")))
                            .collect(),
                        0,
                    )?;
                }
            } else {
                let titles = items
                    .into_iter()
                    .map(|(_, label)| label)
                    .collect::<Vec<_>>();
                ui.note(&titles.join("\n"))?;
            }
        }
        ["saved", number] => {
            if let Some(group) = number.parse::<usize>().ok().and_then(|n| n.checked_sub(1)) {
                if !ui.open_saved_tools(group)? {
                    ui.note("[saved tool batch not found]")?;
                }
            } else {
                ui.note("[usage: /tools saved NUMBER]")?;
            }
        }
        [number] => {
            if let Some(details) = number
                .trim_start_matches('#')
                .parse::<usize>()
                .ok()
                .and_then(|number| ui.tool_log().details(number, ui.color_enabled()))
            {
                ui.note(&details)?;
            } else {
                ui.note("[tool call not found; use /tools]")?;
            }
        }
        _ => ui.note("[usage: /tools [NUMBER | saved NUMBER]]")?,
    }

    Ok(())
}

mod context;
mod memory;
mod session;

pub(super) struct SessionCommands<'a> {
    pub current_session: &'a Path,
    pub workspace: &'a Path,
    pub binary: &'a str,
    pub active: bool,
    pub queued: bool,
    pub busy: bool,
}
impl SessionCommands<'_> {
    pub fn dispatch(
        &self,
        ui: &mut Ui,
        command: &[&str],
        line: &str,
        inbox: &Path,
    ) -> Result<bool> {
        let Self {
            current_session,
            workspace,
            binary,
            active,
            busy,
            ..
        } = *self;
        match command.first().copied() {
            Some("/export") => {
                session::export(ui, command, binary, workspace, current_session, active)?
            }
            Some("/task") => {
                session::task_card(ui, line, binary, workspace, current_session, busy, inbox)?
            }
            Some("/copy" | "/raw") => session::markdown(ui, command, workspace, current_session)?,
            _ => return Ok(false),
        }
        Ok(true)
    }
}
pub(super) fn help(ui: &mut Ui, approval: &AtomicBool) -> Result<()> {
    let help = crate::command_catalog::visible(approval.load(Ordering::Acquire))
        .map(|entry| format!("{}  {}", entry.name, entry.description))
        .collect::<Vec<_>>()
        .join("\n");
    ui.inspect("Help", &format!(
        "Ctrl-V  Paste image · Esc twice  Stop or exit · Ctrl-C  Clear draft, exit if empty\nWhile busy: type to steer, /queue TEXT for a separate turn.\nApproval prompts: y/n · /approval ask restores prompts.\n\n{help}"
    ))?;

    Ok(())
}
pub(super) use memory::select as select_memory;

pub(super) mod work;

pub(super) mod usage;
