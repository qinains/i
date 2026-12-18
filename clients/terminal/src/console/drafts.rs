use super::*;
pub(super) struct Task {
    pub(super) followup_id: Option<u64>,
    pub(super) goal_budget: Option<uuid::Uuid>,
    pub(super) verification: Option<tempfile::NamedTempFile>,
    pub(super) terminal: bool,
    pub(super) model: Option<String>,
    #[cfg(unix)]
    pub(super) submission: Option<uuid::Uuid>,
    #[cfg(unix)]
    pub(super) local_ticket: bool,
    pub(super) text: String,
    pub(super) images: Vec<(tempfile::NamedTempFile, String)>,
    pub(super) image_markers: Vec<Marker>,
    pub(super) memory: Vec<String>,
}
#[cfg(unix)]
impl Task {
    pub(super) fn requires_share_gate(&self) -> bool {
        self.submission.is_some() && !self.local_ticket
    }
}

#[derive(Default)]
pub(super) struct MemoryDraft {
    pub(super) ids: Vec<String>,
    pub(super) connection: Option<[u8; 32]>,
}

pub(super) fn memory_connection(paths: &AppPaths, args: &[String]) -> Result<(Value, [u8; 32])> {
    use sha2::{Digest, Sha256};
    let config = crate::model_settings::current(paths, args)?;
    let digest = Sha256::digest(serde_json::to_vec(&config)?).into();
    Ok((config, digest))
}

impl MemoryDraft {
    pub(super) fn is_empty(&self) -> bool {
        self.ids.is_empty()
    }

    pub(super) fn clear(&mut self) {
        *self = Self::default();
    }

    pub(super) fn take(
        &mut self,
        paths: &AppPaths,
        args: &[String],
        ui: &mut Ui,
    ) -> Result<Vec<String>> {
        let draft = std::mem::take(self);
        if draft.is_empty() {
            return Ok(Vec::new());
        }
        if !memory_connection(paths, args).is_ok_and(|(_, digest)| draft.connection == Some(digest))
        {
            ui.note("[model configuration changed; private memory was not attached. Reselect it before sending.]")?;
            anyhow::bail!("private memory target changed");
        }
        Ok(draft.ids)
    }
}
impl From<String> for Task {
    fn from(text: String) -> Self {
        Self {
            followup_id: None,
            goal_budget: None,
            verification: None,
            terminal: false,
            text,
            images: Vec::new(),
            image_markers: Vec::new(),
            memory: Vec::new(),
            #[cfg(unix)]
            submission: None,
            #[cfg(unix)]
            local_ticket: false,
            model: None,
        }
    }
}
impl From<&str> for Task {
    fn from(text: &str) -> Self {
        text.to_owned().into()
    }
}
pub(super) fn restore_drafts(ui: &mut Ui, held: &mut VecDeque<Task>) -> Result<()> {
    let before = held.len();
    while let Some(task) = held.front() {
        let images = task
            .images
            .iter()
            .map(|(file, _)| {
                let mut image = Vec::new();
                file.reopen()?
                    .take(8 * 1024 * 1024 + 1)
                    .read_to_end(&mut image)?;
                Ok(image)
            })
            .collect::<io::Result<Vec<_>>>()?;
        if !ui.restore_draft(&task.text, images, &task.image_markers)? {
            break;
        }
        held.pop_front();
    }
    if held.len() < before {
        ui.note(&format!(
            "[{} queued item(s) restored to draft; Enter sends]",
            before - held.len()
        ))?;
    }
    if !held.is_empty() {
        ui.note(&format!(
            "[{} queued item(s) held; use /restore after making room in the draft]",
            held.len()
        ))?;
    }
    Ok(())
}
pub(super) fn image_task(
    text: String,
    images: Vec<Vec<u8>>,
    markers: Vec<Marker>,
    args: &[String],
) -> Result<Task> {
    ensure!(
        !crate::console_editor::slash_command(text.trim_start()),
        "Attachments cannot be sent with slash commands"
    );
    ensure!(
        images.len() <= 8 && images.iter().map(Vec::len).sum::<usize>() <= 16 * 1024 * 1024,
        "Image limits exceeded"
    );
    let root = dunce::canonicalize(
        option(args, "-C")
            .or_else(|| option(args, "--dir"))
            .unwrap_or_else(|| ".".into()),
    )?;
    let directory = state::inside(&root, Path::new(".i/attachments"))?;
    fs::create_dir_all(&directory)?;
    ensure!(
        dunce::canonicalize(&directory)?.starts_with(&root),
        "Attachment directory escapes workspace"
    );
    let mut files = Vec::new();
    for image in images {
        ensure!(
            image.len() <= 8 * 1024 * 1024 && image.starts_with(&[137, 80, 78, 71, 13, 10, 26, 10]),
            "Invalid clipboard PNG"
        );
        let mut file = tempfile::Builder::new()
            .prefix("paste-")
            .suffix(".png")
            .tempfile_in(&directory)?;
        file.write_all(&image)?;
        file.as_file().sync_all()?;
        let relative = file
            .path()
            .strip_prefix(&root)?
            .to_str()
            .context("Attachment path must be UTF-8")?
            .to_owned();
        files.push((file, relative));
    }
    Ok(Task {
        followup_id: None,
        goal_budget: None,
        verification: None,
        terminal: false,
        text,
        images: files,
        image_markers: markers,
        memory: Vec::new(),
        #[cfg(unix)]
        submission: None,
        #[cfg(unix)]
        local_ticket: false,
        model: None,
    })
}
