use super::super::{
    AppPaths, MemoryDraft, Path, PickerKind, Result, Ui, env, memory_connection, option,
};
pub(in crate::console) fn select(
    ui: &mut Ui,
    command: &[&str],
    workspace: &Path,
    paths: &AppPaths,
    backend: &[String],
    memory_choices: &mut Vec<String>,
    memory_draft: &mut MemoryDraft,
) -> Result<()> {
    match &command[1..] {
        [] => match crate::personal_memory::list(workspace) {
            Ok(notes) if notes.is_empty() => {
                ui.note("[no private memories; use i --memory add to save one]")?
            }
            Ok(notes) => {
                let labels = notes
                    .iter()
                    .map(|note| note.title.clone())
                    .collect::<Vec<_>>();
                *memory_choices = notes.into_iter().map(|note| note.id).collect();
                ui.note("[choose a private memory for the next task; Esc clears]")?;
                if ui.is_interactive() {
                    ui.open_numbered_picker(PickerKind::Memory, labels)?;
                } else {
                    for (index, label) in labels.iter().enumerate() {
                        ui.note(&format!("  {}. {label}", index + 1))?;
                    }
                }
            }
            Err(error) => ui.note(&format!("[memory unavailable: {error:#}]"))?,
        },
        ["clear"] => {
            memory_draft.clear();
            ui.note("[private memory selection cleared]")?;
        }
        ["use", ids @ ..] if !ids.is_empty() => {
            let ids = ids.iter().map(|id| (*id).to_owned()).collect::<Vec<_>>();
            match crate::personal_memory::select(workspace, &ids) {
                Ok(notes) => {
                    let (cfg, connection) = memory_connection(paths, backend)?;
                    let endpoint = option(backend, "--base-url")
                        .or_else(|| cfg["base_url"].as_str().map(str::to_owned))
                        .or_else(|| env::var("API_BASE_URL").ok());
                    let host = endpoint
                        .as_deref()
                        .and_then(|value| url::Url::parse(value).ok())
                        .and_then(|url| url.host_str().map(str::to_owned));
                    let provider = cfg["provider"]["managed_connection"]
                        .as_str()
                        .or(host.as_deref())
                        .or_else(|| cfg["protocol"].as_str())
                        .unwrap_or("configured provider");
                    let model = crate::model_settings::selection(paths, backend)?.0;
                    let label = notes
                        .iter()
                        .map(|note| note.title.as_str())
                        .collect::<Vec<_>>()
                        .join(", ");
                    ui.note(&format!("[private memory attached: {label} | next task sends contents to {provider} / {model}; /memory clear removes]"))?;
                    *memory_draft = MemoryDraft {
                        ids,
                        connection: Some(connection),
                    };
                }
                Err(error) => ui.note(&format!("[memory not attached: {error:#}]"))?,
            }
        }
        _ => ui.note("[usage: /memory | /memory use ID [ID ...] | /memory clear]")?,
    }

    Ok(())
}
