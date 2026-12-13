use crate::platform::FileSystem;
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::Path;

pub const LIMIT: usize = 128 * 1024;

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FileChange {
    pub id: String,
    pub path: String,
    pub before: Option<String>,
    pub before_hash: Option<String>,
    pub after_hash: String,
}

fn hash(text: &str) -> String {
    format!("{:x}", Sha256::digest(text.as_bytes()))
}
fn identifier(path: &str, before: Option<&str>, after: &str) -> String {
    let data = serde_json::to_vec(&(path, before, after)).expect("strings serialize");
    format!("{:x}", Sha256::digest(data))[..24].to_owned()
}
fn recordable(path: &str) -> bool {
    crate::workspace::path::validate(path, false).is_ok()
        && Path::new(path).components().all(|part| {
            let component = part.as_os_str().to_string_lossy().to_ascii_lowercase();
            !matches!(
                component.as_str(),
                ".git" | ".i" | ".ssh" | ".aws" | ".gnupg" | ".env"
            ) && !component.starts_with(".env.")
        })
}
impl FileChange {
    pub fn plan(path: &str, before: Option<String>, after: &str) -> Option<Self> {
        if after.len() > LIMIT
            || before.as_ref().is_some_and(|value| value.len() > LIMIT)
            || before.as_deref() == Some(after)
            || !recordable(path)
        {
            return None;
        }
        let before_hash = before.as_deref().map(hash);
        let after_hash = hash(after);
        Some(Self {
            id: identifier(path, before_hash.as_deref(), &after_hash),
            path: path.into(),
            before,
            before_hash,
            after_hash,
        })
    }

    fn validate(&self) -> Result<()> {
        ensure!(
            self.before.as_ref().is_none_or(|text| text.len() <= LIMIT)
                && self.before.as_deref().map(hash) == self.before_hash
                && self.id == identifier(&self.path, self.before_hash.as_deref(), &self.after_hash)
                && recordable(&self.path),
            "invalid file rewind record"
        );
        Ok(())
    }

    pub async fn apply<F: FileSystem>(&self, fs: &F, apply: bool) -> Result<String> {
        self.validate()?;
        let path = fs.resolve_path(&self.path, false)?;
        let current = read(fs, &path)
            .await?
            .context("file is missing; rewind refused")?;
        ensure!(
            hash(&current) == self.after_hash,
            "file changed since the tool write; rewind refused"
        );
        let diff = preview(&self.path, &current, self.before.as_deref());
        if apply {
            fs.restore_file(
                &path,
                current.as_bytes(),
                self.before.as_deref().map(str::as_bytes),
            )
            .await?;
        }
        Ok(diff)
    }
}

pub async fn read<F: FileSystem>(fs: &F, path: &Path) -> Result<Option<String>> {
    let Some(meta) = fs.metadata(path).await? else {
        return Ok(None);
    };
    ensure!(
        meta.is_file && meta.len <= LIMIT as u64,
        "file cannot be recorded as bounded text"
    );
    Ok(Some(
        String::from_utf8(fs.read_file_limited(path, LIMIT).await?)
            .context("file is not UTF-8 text")?,
    ))
}

pub fn display(text: &str) -> String {
    text.chars()
        .filter(|ch| !ch.is_control() || *ch == '\t')
        .take(200)
        .collect()
}

fn preview(path: &str, current: &str, before: Option<&str>) -> String {
    let now: Vec<_> = current.split_inclusive('\n').collect();
    let old: Vec<_> = before.unwrap_or("").split_inclusive('\n').collect();
    let head = now.iter().zip(&old).take_while(|(a, b)| a == b).count();
    let tail = now[head..]
        .iter()
        .rev()
        .zip(old[head..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let mut lines = vec![
        format!("--- {}", display(path)),
        format!(
            "+++ {}",
            if before.is_some() {
                display(path)
            } else {
                "/dev/null".into()
            }
        ),
        format!(
            "@@ -{},{} +{},{} @@",
            head + 1,
            now.len() - head - tail,
            head + 1,
            old.len() - head - tail
        ),
    ];
    for (marker, block) in [
        ('-', &now[head..now.len() - tail]),
        ('+', &old[head..old.len() - tail]),
    ] {
        lines.extend(
            block
                .iter()
                .take(16)
                .map(|line| format!("{marker}{}", display(line))),
        );
        if block.len() > 16 {
            lines.push(format!("[{} more lines]", block.len() - 16));
        }
    }
    lines.join("\n")
}
