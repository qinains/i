use std::{fs, path::Path};

fn metadata_line(path: &Path) -> Option<String> {
    let meta = fs::symlink_metadata(path).ok()?;
    if !meta.is_file() || meta.len() > 4096 {
        return None;
    }
    let value = fs::read_to_string(path).ok()?;
    let line = value.trim_end_matches(['\r', '\n']);
    (!line.chars().any(char::is_control)).then(|| line.to_owned())
}

// Read only HEAD on footer updates. Never launch Git or run repository hooks.
pub(super) fn branch(workspace: &Path) -> Option<String> {
    let root = workspace
        .ancestors()
        .find(|p| p.join(".git").try_exists().unwrap_or(false))?;
    let dot = root.join(".git");
    let dir = if fs::symlink_metadata(&dot).ok()?.is_dir() {
        dot
    } else {
        root.join(metadata_line(&dot)?.strip_prefix("gitdir: ")?)
    };
    let head = metadata_line(&dir.join("HEAD"))?;
    if let Some(name) = head.strip_prefix("ref: refs/heads/") {
        return (!name.is_empty() && !name.chars().any(char::is_whitespace))
            .then(|| name.to_owned());
    }
    (matches!(head.len(), 40 | 64) && head.bytes().all(|b| b.is_ascii_hexdigit()))
        .then(|| format!("@{}", &head[..8]))
}

#[test]
fn subdirectories_worktrees_and_detached_heads() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let dir = root.join(".git");
    let sub = root.join("sub");
    fs::create_dir(&dir).unwrap();
    fs::create_dir(&sub).unwrap();
    assert_eq!(branch(&sub), None);
    fs::write(dir.join("HEAD"), "ref: refs/heads/topic/one\n").unwrap();
    assert_eq!(branch(&sub).as_deref(), Some("topic/one"));
    fs::write(sub.join(".git"), "gitdir: ../.git\n").unwrap();
    fs::write(dir.join("HEAD"), "ab".repeat(20)).unwrap();
    assert_eq!(branch(&sub).as_deref(), Some("@abababab"));
    fs::write(dir.join("HEAD"), "ref: refs/heads/ab\x1b[2J").unwrap();
    assert_eq!(branch(&sub), None);
}
