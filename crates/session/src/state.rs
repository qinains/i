use anyhow::{Context, Result, ensure};
use serde_json::Value;
mod snapshot;
pub mod storage;
pub use snapshot::{replace_snapshot, replace_snapshot_checked, try_replace_cloned};
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Component, Path, PathBuf},
};

pub fn read_bounded(path: &Path, limit: usize) -> Result<Vec<u8>> {
    ensure!(
        fs::metadata(path)?.is_file(),
        "expected a regular file: {}",
        path.display()
    );
    let mut bytes = Vec::new();
    File::open(path)?
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= limit, "file too large: {}", path.display());
    Ok(bytes)
}
pub fn inside(root: &Path, relative: &Path) -> Result<PathBuf> {
    ensure!(
        !relative.is_absolute()
            && relative
                .components()
                .all(|c| matches!(c, Component::Normal(_) | Component::CurDir)),
        "path must be workspace-relative without '..'"
    );
    let root = dunce::canonicalize(root)?;
    let path = root.join(relative);
    let mut ancestor = path.as_path();
    loop {
        match fs::symlink_metadata(ancestor) {
            Ok(_) => break,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                ancestor = ancestor.parent().context("missing ancestor")?;
            }
            Err(error) => return Err(error.into()),
        }
    }
    let resolved = dunce::canonicalize(ancestor)?;
    ensure!(resolved.starts_with(&root), "path escapes workspace");
    // Windows can report NotFound for a child of a regular file. Only a
    // directory can contain a missing suffix; an existing leaf may be a file.
    if ancestor != path {
        ensure!(
            fs::metadata(resolved)?.is_dir(),
            "expected a state directory"
        );
    }
    Ok(path)
}
// The host supplies the workspace-specific state root, independent of project files.
pub fn workspace_state(root: &Path, relative: &str) -> Result<PathBuf> {
    inside(root, Path::new(relative))
}
pub struct Lock(File);
impl Lock {
    pub fn acquire(path: &Path) -> Result<Self> {
        ensure!(!path.is_symlink(), "lock cannot be a symlink");
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true).truncate(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let file = options.open(path)?;
        fs2::FileExt::lock_exclusive(&file)?;
        Ok(Self(file))
    }
}
impl Drop for Lock {
    fn drop(&mut self) {
        let _ = fs2::FileExt::unlock(&self.0);
    }
}
pub fn atomic(path: &Path, value: &Value) -> Result<()> {
    storage::stage(|| {
        let mut temp = tempfile::NamedTempFile::new_in(path.parent().context("missing parent")?)?;
        write_json(&mut temp, value)?;
        commit_temp(temp, path)
    })
}

fn write_json(output: impl Write, value: &Value) -> Result<()> {
    let mut buffer = std::io::BufWriter::with_capacity(16 * 1024, output);
    serde_json::to_writer_pretty(&mut buffer, value)?;
    // Drop ignores late write errors; report them before syncing or publishing.
    buffer.flush()?;
    Ok(())
}

pub fn commit_temp(mut temp: tempfile::NamedTempFile, path: &Path) -> Result<()> {
    temp.flush()?;
    temp.as_file().sync_all()?;
    persist_atomic(temp, path)
        .with_context(|| format!("replace state file: {}", path.display()))?;
    Ok(())
}

/// Publish an already flushed and synced file without replaying the write.
#[cfg(not(windows))]
pub(crate) fn persist_atomic(temp: tempfile::NamedTempFile, path: &Path) -> std::io::Result<()> {
    temp.persist(path).map(|_| ()).map_err(|error| error.error)
}

#[cfg(windows)]
pub(crate) fn persist_atomic(temp: tempfile::NamedTempFile, path: &Path) -> std::io::Result<()> {
    use std::time::{Duration, Instant};
    let deadline = Instant::now() + Duration::from_secs(1);
    let mut delay = Duration::from_millis(10);
    persist_on_contention(temp, path, || {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return false;
        }
        std::thread::sleep(delay.min(remaining));
        delay = (delay * 2).min(Duration::from_millis(80));
        true
    })
}

#[cfg(windows)]
fn persist_on_contention(
    temp: tempfile::NamedTempFile,
    path: &Path,
    mut wait: impl FnMut() -> bool,
) -> std::io::Result<()> {
    // A foreign handle may temporarily deny replacement. Retry only the rename
    // of the same synced file; do not delete the old file or replay the update.
    const ACCESS_DENIED: i32 = 5;
    const SHARING_VIOLATION: i32 = 32;
    const LOCK_VIOLATION: i32 = 33;
    // keep() clears FILE_ATTRIBUTE_TEMPORARY. Unlike tempfile's MoveFileExW,
    // std::fs::rename also tries FileRenameInfoEx for delete-sharing readers.
    let (_file, staged) = temp.keep().map_err(|error| error.error)?;
    let mut staged = tempfile::TempPath::try_from_path(staged)?;
    loop {
        match fs::rename(&staged, path) {
            Ok(()) => {
                staged.disable_cleanup(true);
                return Ok(());
            }
            Err(error)
                if matches!(
                    error.raw_os_error(),
                    Some(ACCESS_DENIED | SHARING_VIOLATION | LOCK_VIOLATION)
                ) && wait() => {}
            Err(error) => return Err(error),
        }
    }
}

#[cfg(test)]
mod state_tests {
    use super::*;
    use std::io;

    #[test]
    fn rejects_non_files_and_invalid_state_paths() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        fs::write(root.join("file"), b"old")?;
        assert!(read_bounded(root, 1024).is_err());
        assert!(inside(root, root).is_err());
        assert!(inside(root, Path::new("file/missing")).is_err());
        assert!(inside(root, Path::new("file/sub/missing")).is_err());
        assert_eq!(fs::read(inside(root, Path::new("file"))?)?, b"old");
        let pending = inside(root, Path::new("new/sub/missing"))?;
        assert_eq!(pending, dunce::canonicalize(root)?.join("new/sub/missing"));
        assert!(!root.join("new").try_exists()?);
        Ok(())
    }

    #[derive(Default)]
    struct Sink {
        writes: usize,
        bytes: Vec<u8>,
        full: bool,
    }

    impl Write for Sink {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.writes += 1;
            if self.full {
                return Err(io::ErrorKind::StorageFull.into());
            }
            self.bytes.write(buf)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn batches_timing_rows_without_changing_snapshot_bytes() -> Result<()> {
        let row = serde_json::json!({"route": "a".repeat(64), "ms": 168, "ok": true});
        let value = Value::Array(vec![row; 128]);
        let expected = serde_json::to_vec_pretty(&value)?;
        let mut sink = Sink::default();
        write_json(&mut sink, &value)?;
        assert_eq!(sink.bytes, expected);
        assert!(sink.writes <= 2, "{} writes for 128 rows", sink.writes);
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("state.json");
        fs::write(&path, b"old")?;
        atomic(&path, &value)?;
        assert_eq!(fs::read(&path)?, expected);
        Ok(())
    }

    #[test]
    fn disk_full_is_detected_during_streaming_and_final_flush() {
        for value in [Value::Null, Value::String("x".repeat(32 * 1024))] {
            let mut sink = Sink {
                full: true,
                ..Sink::default()
            };
            assert!(storage::full(&write_json(&mut sink, &value).unwrap_err()));
            assert!(sink.bytes.is_empty());
        }
    }

    #[test]
    fn rejected_replacement_preserves_destination_and_cleans_staging() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let target = dir.path().join("occupied");
        fs::create_dir(&target)?;
        let path = target.join("state.json");
        fs::write(&path, b"old")?;
        assert!(atomic(&target, &Value::Null).is_err());
        assert_eq!(fs::read(&path)?, b"old");
        assert_eq!(fs::read_dir(dir.path())?.count(), 1);
        Ok(())
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use std::os::windows::fs::OpenOptionsExt;

    #[test]
    fn state_replacement_keeps_old_data_until_the_sharing_conflict_is_gone() {
        const SHARE_READ: u32 = 1;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("memory.json");
        fs::write(&path, "old").unwrap();
        let mut reader = Some(
            OpenOptions::new()
                .read(true)
                .share_mode(SHARE_READ)
                .open(&path)
                .unwrap(),
        );
        let staged = || {
            let mut temp = tempfile::NamedTempFile::new_in(dir.path()).unwrap();
            temp.write_all(b"new").unwrap();
            temp.as_file().sync_all().unwrap();
            temp
        };

        let mut blocked = false;
        assert!(
            persist_on_contention(staged(), &path, || {
                blocked = true;
                false
            })
            .is_err()
        );
        assert!(blocked, "expected a recognized Windows sharing error");
        assert_eq!(fs::read(&path).unwrap(), b"old");

        let mut attempts = 0;
        persist_on_contention(staged(), &path, || {
            assert_eq!(fs::read(&path).unwrap(), b"old");
            drop(reader.take());
            attempts += 1;
            std::thread::sleep(std::time::Duration::from_millis(10));
            attempts < 100
        })
        .unwrap();
        assert!(reader.is_none());
        assert!(attempts > 0);
        assert_eq!(fs::read(&path).unwrap(), b"new");
    }
}
