use crate::platform::FileSystem;
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::Path;

pub const LIMIT: usize = 128 * 1024;
pub mod plan;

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

#[test]
fn group_rewind_requires_contiguous_edits_and_omits_net_zero() {
    let change = |a: &str, b: &str| FileChange::plan("x", Some(a.to_owned()), b).unwrap();
    let first = change("original", "intermediate");
    let last = change("intermediate", "final");
    let combined = FileChange::combine(vec![first.clone(), last.clone()]).unwrap();
    assert_eq!(combined[0].id, change("original", "final").id);
    assert!(
        FileChange::combine(vec![first.clone(), change("intermediate", "original")])
            .unwrap()
            .is_empty()
    );
    assert!(FileChange::combine(vec![first, change("external", "final")]).is_err());
}
fn identifier(path: &str, before: Option<&str>, after: &str) -> String {
    let data = serde_json::to_vec(&(path, before, after)).expect("strings serialize");
    format!("{:x}", Sha256::digest(data))[..24].to_owned()
}
fn recordable(path: &str) -> bool {
    (crate::workspace::path::validate(path, false).is_ok()
        || (cfg!(feature = "native")
            && Path::new(path).is_absolute()
            && !Path::new(path)
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir))))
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
        Self::snapshot(path, before, Some(after))
    }

    pub fn snapshot(path: &str, before: Option<String>, after: Option<&str>) -> Option<Self> {
        if after.is_some_and(|s| s.len() > LIMIT)
            || before.as_ref().is_some_and(|value| value.len() > LIMIT)
            || before.as_deref() == after
            || !recordable(path)
        {
            return None;
        }
        let before_hash = before.as_deref().map(hash);
        // Distinct from the SHA-256 digest of an empty file.
        let after_hash = after.map(hash).unwrap_or_else(|| "deleted".to_owned());
        Some(Self {
            id: identifier(path, before_hash.as_deref(), &after_hash),
            path: path.into(),
            before,
            before_hash,
            after_hash,
        })
    }

    /// Collapse successive edits only when every intermediate file state
    /// agrees. Otherwise a group undo might remove another writer's work.
    pub fn combine(changes: Vec<Self>) -> Result<Vec<Self>> {
        let mut files = std::collections::BTreeMap::<String, Self>::new();
        for change in changes {
            change.validate()?;
            if let Some(first) = files.get_mut(&change.path) {
                ensure!(
                    first.after_hash == change.before_hash.as_deref().unwrap_or("deleted"),
                    "file changed between operations; group rewind refused"
                );
                first.after_hash = change.after_hash;
                first.id = identifier(&first.path, first.before_hash.as_deref(), &first.after_hash);
            } else {
                files.insert(change.path.clone(), change);
            }
        }
        Ok(files
            .into_values()
            .filter(|change| {
                change.before_hash.as_deref().unwrap_or("deleted") != change.after_hash
            })
            .collect())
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
        Ok(self.checked_page(fs, apply, 1).await?.0)
    }

    pub async fn preview_page<F: FileSystem>(
        &self,
        fs: &F,
        page: usize,
    ) -> Result<(String, usize)> {
        ensure!(page > 0, "invalid page");
        self.checked_page(fs, false, page).await
    }

    async fn checked_page<F: FileSystem>(
        &self,
        fs: &F,
        apply: bool,
        page: usize,
    ) -> Result<(String, usize)> {
        self.validate()?;
        let path = fs.resolve_path(&self.path, false)?;
        if self.after_hash == "deleted" {
            let before = self.before.as_deref().context("missing original content")?;
            ensure!(
                fs.metadata(&path).await?.is_none(),
                "file recreated; rewind refused"
            );
            let (diff, pages) = preview(&self.path, "", Some(before), page);
            let diff = diff.replacen(&format!("--- {}", display(&self.path)), "--- /dev/null", 1);
            if apply {
                fs.restore_missing(&path, before.as_bytes()).await?;
            }
            return Ok((diff, pages));
        }
        let current = read(fs, &path)
            .await?
            .context("file is missing; rewind refused")?;
        ensure!(
            hash(&current) == self.after_hash,
            "file changed since the tool write; rewind refused"
        );
        let diff = preview(&self.path, &current, self.before.as_deref(), page);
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

fn preview(path: &str, current: &str, before: Option<&str>, page: usize) -> (String, usize) {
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
    let pages = (now.len().max(old.len()) - head - tail).div_ceil(16).max(1);
    if page > pages {
        return (String::new(), pages);
    }
    let offset = (page - 1) * 16;
    for (marker, block) in [
        ('-', &now[head..now.len() - tail]),
        ('+', &old[head..old.len() - tail]),
    ] {
        lines.extend(
            block
                .iter()
                .skip(offset)
                .take(16)
                .map(|line| format!("{marker}{}", display(line))),
        );
        if block.len() > offset + 16 {
            lines.push(format!("[{} more lines]", block.len() - offset - 16));
        }
    }
    (lines.join("\n"), pages)
}

#[test]
fn preview_pages_cover_both_sides_without_repeating_the_first_page() {
    let current = (0..35).map(|i| format!("now{i}\n")).collect::<String>();
    let old = (0..20).map(|i| format!("old{i}\n")).collect::<String>();
    let (page, count) = preview("demo", &current, Some(&old), 2);
    assert_eq!(count, 3);
    assert!(page.contains("-now16") && page.contains("+old19") && !page.contains("-now15"));
    let last = preview("demo", &current, Some(&old), 3).0;
    assert!(last.contains("-now34") && !last.contains("+old"));
    assert!(
        preview("demo", &current, Some(&old), usize::MAX)
            .0
            .is_empty()
    );
}
