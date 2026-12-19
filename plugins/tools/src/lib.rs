#![allow(async_fn_in_trait)]
pub mod platform;
use crate as workspace;

#[derive(Default)]
pub struct WorkspaceTools;
impl WorkspaceTools {
    pub fn schemas(&self, capabilities: Capabilities) -> Value {
        tool_schemas(capabilities)
    }
    pub async fn execute<F: FileSystem>(
        &self,
        workspace: &Workspace<F>,
        name: &str,
        args: &Value,
    ) -> Result<Value> {
        workspace.execute(name, args).await
    }
}
pub mod archive;
mod change_preview;
pub use change_preview::preview as file_preview;
mod inspect;
pub mod path;
#[cfg(any(feature = "native", feature = "wasm"))]
mod preview;
pub mod rewind;
pub mod text;

use crate::platform::{Capabilities, FileSystem};
use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};

#[derive(Clone, Copy)]
pub struct Limits {
    pub file_bytes: usize,
    pub write_bytes: usize,
    pub output_bytes: usize,
}
impl Limits {
    pub fn browser() -> Self {
        Self {
            file_bytes: 8 * 1024 * 1024,
            write_bytes: 8 * 1024 * 1024,
            output_bytes: 1024 * 1024,
        }
    }
}
pub use inspect::ReadVersions;
pub struct Workspace<F> {
    pub fs: F,
    pub limits: Limits,
    pub exclude_downloads: bool,
    pub read_versions: inspect::ReadVersions,
}
impl<F: FileSystem> Workspace<F> {
    pub fn new(fs: F, limits: Limits) -> Self {
        Self {
            fs,
            limits,
            exclude_downloads: false,
            read_versions: Default::default(),
        }
    }
    pub async fn execute(&self, name: &str, args: &Value) -> Result<Value> {
        self.execute_recorded(
            name,
            args,
            None::<fn(rewind::FileChange) -> std::future::Ready<Result<()>>>,
        )
        .await
    }
    pub async fn execute_recorded<C, Fut>(
        &self,
        name: &str,
        args: &Value,
        mut record: Option<C>,
    ) -> Result<Value>
    where
        C: FnOnce(rewind::FileChange) -> Fut,
        Fut: std::future::Future<Output = Result<()>>,
    {
        ensure!(args.is_object(), "tool arguments must be an object");
        match name {
            "list" => self.list_page(args).await,
            "glob" => self.glob(args).await,
            "search" => self.search(args).await,
            "read" => {
                fields(args, &["files", "max_bytes"])?;
                self.read_batch(args).await
            }
            "write" | "edit" | "view_image" => {
                if name == "edit" {
                    fields(args, &["path", "edits"])?;
                }
                let path = self.fs.resolve_path(field(args, "path")?, false)?;
                let relative = path.to_str().context("expected a UTF-8 path")?;
                #[cfg(windows)]
                let normalized = relative.replace('\\', "/");
                #[cfg(windows)]
                let relative = normalized.as_str();
                if name == "write" {
                    let content = field(args, "content")?;
                    ensure!(
                        content.len() <= self.limits.write_bytes,
                        "file exceeds byte limit"
                    );
                    let original = match self.fs.metadata(&path).await? {
                        None => None,
                        Some(meta) => {
                            ensure!(meta.is_file, "expected regular file");
                            Some(
                                self.fs
                                    .read_file_limited(&path, self.limits.file_bytes)
                                    .await
                                    .context("cannot verify original file; overwrite refused")?,
                            )
                        }
                    };
                    self.read_versions.check(&path, original.as_deref())?;
                    let previous = original.as_deref().map(std::str::from_utf8).transpose();
                    if let Some(record) = record.take()
                        && let Ok(previous) = &previous
                        && previous.is_none_or(|s| s.len() <= rewind::LIMIT)
                        && let Some(change) =
                            rewind::FileChange::plan(relative, previous.map(str::to_owned), content)
                    {
                        record(change).await?;
                    }
                    self.fs
                        .write_checked(&path, original.as_deref(), content.as_bytes())
                        .await?;
                    self.read_versions.observe(&path, content.as_bytes());
                    Ok(json!({
                        "output":text::clip(&format!("Wrote {} bytes to {}", content.len(), path.display()), self.limits.output_bytes),
                        "_i_diff": if let Ok(previous) = previous && previous.is_none_or(|s| s.len() <= rewind::LIMIT) {
                            change_preview::preview(relative, previous, content)
                        } else {
                            change_preview::unavailable(relative)
                        },
                    }))
                } else {
                    let bytes = self
                        .fs
                        .read_file_limited(&path, self.limits.file_bytes)
                        .await?;
                    if name == "view_image" {
                        fields(args, &["path", "max_side", "crop"])?;
                        ensure!(bytes.len() <= 8 * 1024 * 1024, "image exceeds 8 MiB");
                        #[cfg(any(feature = "native", feature = "wasm"))]
                        let bytes = preview::render(bytes, args)?;
                        let mime = text::image_mime(&bytes)?;
                        return Ok(
                            json!({"output":"Image attached.","images":[{"type":"image_url","image_url":{
                            "url":format!("data:{mime};base64,{}", STANDARD.encode(bytes))}}]}),
                        );
                    }
                    let original = String::from_utf8(bytes).context("expected UTF-8 text")?;
                    self.read_versions.check(&path, Some(original.as_bytes()))?;
                    let edits = args["edits"].as_array().context("edits must be an array")?;
                    ensure!(
                        (1..=64).contains(&edits.len()),
                        "edit accepts 1..64 replacements"
                    );
                    let mut updated = original.clone();
                    for (index, edit) in edits.iter().enumerate() {
                        updated = (|| {
                            fields(edit, &["old", "new", "line_number"])?;
                            let line = edit
                                .get("line_number")
                                .map(|_| number(edit, "line_number", 0))
                                .transpose()?;
                            let next = text::replace_once(
                                &updated, field(edit, "old")?, field(edit, "new")?, line,
                            )?;
                            ensure!(next.len() <= self.limits.write_bytes, "file exceeds byte limit");
                            Ok(next)
                        })()
                        .with_context(|| format!("edit {}/{} failed; no changes written (line numbers for this edit include earlier edits in the batch)", index + 1, edits.len()))?;
                    }
                    if let Some(record) = record.take()
                        && original.len() <= rewind::LIMIT
                        && let Some(change) =
                            rewind::FileChange::plan(relative, Some(original.clone()), &updated)
                    {
                        record(change).await?;
                    }
                    self.fs
                        .write_checked(&path, Some(original.as_bytes()), updated.as_bytes())
                        .await?;
                    self.read_versions.observe(&path, updated.as_bytes());
                    Ok(json!({
                        "output":text::clip(&format!("Edited {}", path.display()), self.limits.output_bytes),
                        "_i_diff":change_preview::preview(relative, Some(&original), &updated),
                    }))
                }
            }
            _ => bail!("unsupported tool: {name}"),
        }
    }
}
fn fields(value: &Value, allowed: &[&str]) -> Result<()> {
    let object = value
        .as_object()
        .context("tool arguments must be an object")?;
    for key in object.keys() {
        ensure!(
            allowed.contains(&key.as_str()),
            "unsupported argument: {key}"
        );
    }
    Ok(())
}
pub use i_protocol::field;
pub fn number(value: &Value, key: &str, default: usize) -> Result<usize> {
    match value.get(key) {
        None => Ok(default),
        Some(v) => usize::try_from(v.as_u64().with_context(|| format!("invalid {key}"))?)
            .context("number too large"),
    }
}
pub fn tool_schemas(cap: Capabilities) -> Value {
    let mut tools: Vec<Value> =
        serde_json::from_str(include_str!("../tools.json")).expect("valid schemas");
    tools.retain(|t| match t["function"]["name"].as_str().unwrap_or("") {
        "shell" => cap.processes,
        "download" => cap.download && cap.files,
        _ => cap.files,
    });
    json!(tools)
}
