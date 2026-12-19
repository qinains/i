//! A single disposable reserve shared by the console and its local workers.
use anyhow::Result;
use std::{
    cell::RefCell,
    io,
    path::{Path, PathBuf},
};

pub const EMERGENCY: u64 = 32 * 1024 * 1024;
pub const MIN_FREE: u64 = 16 * 1024 * 1024;
pub const FILE: &str = "i-emergency-v1.reserve";

pub fn full(error: &anyhow::Error) -> bool {
    error.chain().any(|e| {
        e.downcast_ref::<io::Error>()
            .is_some_and(|e| e.kind() == io::ErrorKind::StorageFull)
            || e.downcast_ref::<serde_json::Error>()
                .is_some_and(|e| e.io_error_kind() == Some(io::ErrorKind::StorageFull))
    })
}

pub fn release(cache: &Path) -> bool {
    let path = cache.join(FILE);
    path.symlink_metadata()
        .is_ok_and(|m| m.is_file() && m.len() == EMERGENCY)
        && std::fs::remove_file(path).is_ok()
}

thread_local! {
    static CACHE: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
}

// Only the console owner thread may spend its desktop reserve. Do not
// implicitly enable this in guest handlers or arbitrary session consumers.
pub fn with_reserve<T>(cache: &Path, run: impl FnOnce() -> T) -> T {
    struct Restore(Option<PathBuf>);
    impl Drop for Restore {
        fn drop(&mut self) {
            CACHE.set(self.0.take());
        }
    }
    let _restore = Restore(CACHE.replace(Some(cache.to_owned())));
    run()
}

/// Only for restartable local writes, never a submission or an entire append.
pub fn stage<T>(mut write: impl FnMut() -> Result<T>) -> Result<T> {
    let result = write();
    if result.as_ref().is_err_and(full) && CACHE.with_borrow(|p| p.as_deref().is_some_and(release))
    {
        return write();
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_retries_real_enospc_once_inside_owner_scope() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join(FILE);
        std::fs::File::create(&path)?.set_len(EMERGENCY)?;
        let mut calls = 0;
        let mut fail = || -> Result<()> {
            calls += 1;
            Err(io::Error::from(io::ErrorKind::StorageFull).into())
        };
        assert!(stage(&mut fail).is_err());
        with_reserve(dir.path(), || {
            assert!(
                stage::<()>(|| Err(io::Error::from(io::ErrorKind::PermissionDenied).into()))
                    .is_err()
            );
            assert!(path.exists());
            assert!(stage(&mut fail).is_err());
            assert!(!path.exists());
        });
        assert_eq!(calls, 3);
        Ok(())
    }
}
