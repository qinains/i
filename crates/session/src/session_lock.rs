use anyhow::{Context, Result, bail, ensure};
use std::{
    fs::{self, File, OpenOptions, TryLockError},
    path::{Path, PathBuf},
};

pub struct SessionLock {
    path: PathBuf,
    guard: File,
}

impl SessionLock {
    pub fn is_busy(path: &Path) -> Result<bool> {
        crate::session_log::is_busy(path)
    }

    pub fn acquire(path: &Path) -> Result<Self> {
        let path = if path.try_exists()? {
            dunce::canonicalize(path)?
        } else {
            let name = path.file_name().context("session path needs a file name")?;
            let parent = path
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or(Path::new("."));
            fs::create_dir_all(parent)?;
            dunce::canonicalize(parent)?.join(name)
        };
        let name = path.file_name().context("session path needs a file name")?;
        let parent = path.parent().context("session path needs a parent")?;
        ensure!(
            !parent
                .file_name()
                .is_some_and(|name| name.eq_ignore_ascii_case(".i-session-locks")),
            "session path cannot point to the lock directory"
        );
        let directory = parent.join(".i-session-locks");
        fs::create_dir_all(&directory)?;
        // The session file is replaced at each checkpoint; the lock file must keep its identity.
        let guard = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(directory.join(name))?;
        match guard.try_lock() {
            Ok(()) => Ok(Self { path, guard }),
            Err(TryLockError::WouldBlock) => {
                bail!("session is in use by another process: {}", path.display())
            }
            Err(TryLockError::Error(error)) => Err(error).context("lock session"),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for SessionLock {
    fn drop(&mut self) {
        // A concurrently forked child may briefly retain a descriptor even
        // with close-on-exec. Release the lock rather than relying on close.
        let _ = self.guard.unlock();
    }
}
