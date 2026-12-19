use super::commit_temp;
use anyhow::{Context, Result};
use std::io::Write;
#[cfg(any(target_os = "linux", target_os = "macos", test))]
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use tempfile::NamedTempFile;

// Clone the old inode into a private staging file. Never patch a live file:
// an editor can have it open, and crash recovery requires a complete JSON value.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn clone_snapshot(path: &Path) -> Result<NamedTempFile> {
    use rustix::fs::{Mode, OFlags, open};
    let src = open(
        path,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )?;
    let src = std::fs::File::from(src);
    anyhow::ensure!(src.metadata()?.is_file(), "not a regular snapshot");
    let dir = path.parent().context("missing snapshot directory")?;
    #[cfg(target_os = "linux")]
    {
        let tmp = NamedTempFile::new_in(dir)?;
        rustix::fs::ioctl_ficlone(tmp.as_file(), &src)?;
        Ok(tmp)
    }
    #[cfg(target_os = "macos")]
    {
        use rustix::fs::{CWD, CloneFlags, fclonefileat};
        use std::os::unix::fs::PermissionsExt;
        anyhow::ensure!(
            src.metadata()?.permissions().mode() & 0o7777 == 0o600,
            "not a private file"
        );
        let target = dir.join(format!(".snapshot-{}", uuid::Uuid::new_v4()));
        fclonefileat(&src, CWD, &target, CloneFlags::empty())?;
        let temp = tempfile::TempPath::try_from_path(target)?;
        let fd = open(
            &*temp,
            OFlags::RDWR | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )?;
        Ok(NamedTempFile::from_parts(fd.into(), temp))
    }
}

/// Atomically replace a snapshot. Returns payload bytes written, excluding
/// filesystem metadata. Non-reflink volumes fall back to a normal atomic save.
pub fn replace_snapshot(path: &Path, bytes: &[u8]) -> Result<usize> {
    replace_snapshot_checked(path, bytes, || Ok(()))
}

/// Revalidate external edits after staging. Cooperating writers must still
/// hold their session lock; a filesystem rename is not compare-and-swap.
pub fn replace_snapshot_checked(
    path: &Path,
    bytes: &[u8],
    check: impl FnOnce() -> Result<()>,
) -> Result<usize> {
    if let Some((tmp, written)) = stage_clone(path, bytes)? {
        check()?;
        commit_temp(tmp, path)?;
        return Ok(written);
    }
    let mut tmp = NamedTempFile::new_in(path.parent().context("missing snapshot directory")?)?;
    tmp.write_all(bytes)?;
    check()?;
    commit_temp(tmp, path)?;
    Ok(bytes.len())
}

/// None means staging a clone is unavailable; no commit took place.
pub fn try_replace_cloned(path: &Path, bytes: &[u8]) -> Result<Option<usize>> {
    let Some((tmp, written)) = stage_clone(path, bytes)? else {
        return Ok(None);
    };
    commit_temp(tmp, path)?;
    Ok(Some(written))
}

fn stage_clone(path: &Path, bytes: &[u8]) -> Result<Option<(NamedTempFile, usize)>> {
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    let _ = (path, bytes);
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    if bytes.len() >= 64 * 1024
        && let Ok(mut tmp) = clone_snapshot(path)
    {
        let written = update_tail(tmp.as_file_mut(), bytes)?;
        return Ok(Some((tmp, written)));
    }
    Ok(None)
}

#[cfg(any(target_os = "linux", target_os = "macos", test))]
fn update_tail(file: &mut std::fs::File, bytes: &[u8]) -> Result<usize> {
    let common = file.metadata()?.len().min(bytes.len() as u64) as usize;
    let mut buf = vec![0; 64 * 1024];
    let mut written = 0;
    file.rewind()?;
    // A changed field near the head (for example a fold) must not dirty
    // every following block when the remainder is still byte-identical.
    for (block, chunk) in bytes[..common].chunks(buf.len()).enumerate() {
        file.read_exact(&mut buf[..chunk.len()])?;
        let old = &buf[..chunk.len()];
        if old != chunk {
            let first = chunk.iter().zip(old).position(|(a, b)| a != b).unwrap();
            let end = chunk.iter().zip(old).rposition(|(a, b)| a != b).unwrap() + 1;
            let offset = block * buf.len();
            file.seek(SeekFrom::Start((offset + first) as u64))?;
            file.write_all(&chunk[first..end])?;
            written += end - first;
            if end != chunk.len() {
                file.seek(SeekFrom::Start((offset + chunk.len()) as u64))?;
            }
        }
    }
    file.write_all(&bytes[common..])?;
    file.set_len(bytes.len() as u64)?;
    Ok(written + bytes.len() - common)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sparse_edits_do_not_rewrite_the_unchanged_middle() -> Result<()> {
        let mut f = tempfile::tempfile()?;
        let mut bytes = vec![b'a'; 1024 * 1024 + 15];
        f.write_all(&bytes)?;
        let mut written = 0;
        for i in 1..=32 {
            bytes[3] = i;
            bytes[65536] = i;
            bytes[1024 * 1024 + 4] = i;
            bytes.extend_from_slice(&[i; 64]);
            written += update_tail(&mut f, &bytes)?;
        }
        assert_eq!(written, 32 * (64 + 3));
        f.rewind()?;
        let mut actual = Vec::new();
        f.read_to_end(&mut actual)?;
        assert_eq!(actual, bytes);
        Ok(())
    }

    #[test]
    fn growth_replacement_and_truncation_are_exact() -> Result<()> {
        let mut f = tempfile::tempfile()?;
        for (len, changed) in [(131072, 131072), (131073, 1), (65536, 0), (0, 0)] {
            let bytes = vec![b'a'; len];
            assert_eq!(update_tail(&mut f, &bytes)?, changed);
            f.rewind()?;
            let mut actual = vec![];
            f.read_to_end(&mut actual)?;
            assert_eq!(actual, bytes);
        }
        Ok(())
    }

    #[test]
    fn repeated_appends_leave_open_readers_undisturbed() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("transcript.json");
        let mut content = vec![b'a'; 1024 * 1024];
        replace_snapshot(&path, &content)?;
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        let supported = clone_snapshot(&path).is_ok();
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        let supported = false;
        let mut old = std::fs::File::open(&path)?;
        let mut written = 0;
        for i in 0..32 {
            content.extend([i; 1024]);
            written += replace_snapshot(&path, &content)?;
        }
        eprintln!("reflink={supported}, payload={written} bytes for 32 x 1 KiB appends");
        if supported {
            assert_eq!(written, 32 * 1024);
        }
        assert_eq!(std::fs::read(&path)?, content);
        let mut original = Vec::new();
        old.read_to_end(&mut original)?;
        assert_eq!(original, &content[..1024 * 1024]);
        content[65535] = b'z';
        replace_snapshot(&path, &content)?;
        assert_eq!(std::fs::read(&path)?, content);
        Ok(())
    }
}
