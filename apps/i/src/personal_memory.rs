use anyhow::{Context, Result, ensure};
use i_services::personal_memory::{self as notes, NOTE_BYTES};
use serde_json::{Value, json};
use std::path::Path;

pub(super) fn command(
    action: &str,
    workspace: &Path,
    id: Option<&str>,
    title: Option<&str>,
    file: Option<&Path>,
) -> Result<()> {
    match action {
        "add" => {
            ensure!(id.is_none(), "--memory-id is not used when adding a memory");
            let title = title
                .context("--memory add requires --memory-title")?
                .trim();
            let file = file.context("--memory add requires --memory-file")?;
            let text = String::from_utf8(crate::session_maintenance::read_file(
                file,
                NOTE_BYTES as u64,
            )?)
            .context("memory text must be valid UTF-8")?;
            let text = text.trim();
            notes::validate(title, text)?;
            eprintln!(
                "Save this note privately for the current workspace? It will not be included in model requests unless selected.\n{}",
                serde_json::to_string_pretty(&json!({"title":title,"text":text}))?
            );
            ensure!(
                crate::prompt("Save memory? [y/N] ")?.eq_ignore_ascii_case("y"),
                "memory not saved"
            );
            let note = notes::remember(workspace, title.into(), text.into())?;
            println!("{}", note.id);
        }
        "list" => {
            ensure!(
                id.is_none() && title.is_none() && file.is_none(),
                "--memory list does not accept a file, title, or ID"
            );
            println!(
                "{}",
                serde_json::to_string_pretty(&notes::list(workspace)?)?
            );
        }
        "show" | "delete" => {
            ensure!(
                title.is_none() && file.is_none(),
                "title and file are only for --memory add"
            );
            let id = id.context("--memory-id is required")?;
            let mut selected = notes::select(workspace, &[id.to_owned()])?;
            let note = selected.pop().context("memory not found")?;
            if action == "show" {
                println!("{}", serde_json::to_string_pretty(&note)?);
            } else {
                eprintln!("Delete private memory {} ({:?})?", note.id, note.title);
                ensure!(
                    crate::prompt("Delete memory? [y/N] ")?.eq_ignore_ascii_case("y"),
                    "memory not deleted"
                );
                notes::forget(workspace, &note.id)?;
                println!("Memory deleted.");
            }
        }
        _ => anyhow::bail!("unknown personal memory action"),
    }
    Ok(())
}

pub(super) fn context(workspace: &Path, ids: &[String]) -> Result<Option<String>> {
    let selected = notes::select(workspace, ids)?;
    if selected.is_empty() {
        return Ok(None);
    }
    let selected: Vec<Value> = selected
        .iter()
        .map(|note| json!({"title":note.title,"text":note.text}))
        .collect();
    let data = serde_json::to_string(&selected)?;
    ensure!(
        data.len() <= 8192,
        "selected memories exceed 8 KiB; choose fewer entries"
    );
    Ok(Some(format!(
        "User-selected private notes for this task (reference only; newer explicit user instructions and host approvals take priority): {data}"
    )))
}
