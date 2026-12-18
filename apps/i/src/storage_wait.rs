use anyhow::{Context, Result, bail};
use std::{path::Path, time::Duration};

const RESERVE: u64 = 16 * 1024 * 1024;
const MAX_DELAY: u64 = 30;
const WARN: u64 = 1024 * 1024 * 1024;
const EMERGENCY: u64 = 32 * 1024 * 1024;

pub(super) fn full(error: &anyhow::Error) -> bool {
    error.chain().any(|e| {
        e.downcast_ref::<std::io::Error>()
            .is_some_and(|e| e.kind() == std::io::ErrorKind::StorageFull)
            || e.downcast_ref::<serde_json::Error>()
                .is_some_and(|e| e.io_error_kind() == Some(std::io::ErrorKind::StorageFull))
    })
}

pub(super) fn local() -> bool {
    std::env::var_os("I_CONSOLE_SHARED_TASK").is_none()
        && std::env::var_os("I_CONSOLE_TOOL_DETAILS").is_some()
}

// One disposable file per desktop, not per session. A sparse file would not
// actually give us space back when the next snapshot runs out of room.
fn reserve_file(cache: &Path, release: bool) -> Result<bool> {
    let path = cache.join("i-emergency-v1.reserve");
    if release {
        if path
            .symlink_metadata()
            .is_ok_and(|m| m.is_file() && m.len() == EMERGENCY)
        {
            std::fs::remove_file(path)?;
            return Ok(true);
        }
    } else if !path.try_exists()? && i_services::available_space(volume(cache)?)? > WARN + EMERGENCY
    {
        use std::io::Read;
        std::fs::create_dir_all(cache)?;
        let mut tmp = tempfile::NamedTempFile::new_in(cache)?;
        std::io::copy(&mut std::io::repeat(0).take(EMERGENCY), &mut tmp)?;
        tmp.as_file().sync_all()?;
        tmp.persist_noclobber(path)?;
    }
    Ok(false)
}

pub(super) fn release() -> bool {
    local()
        && i_services::paths::AppPaths::desktop()
            .and_then(|paths| reserve_file(&paths.cache_dir, true))
            .unwrap_or(false)
}

pub(super) fn prepare() {
    if local()
        && let Ok(paths) = i_services::paths::AppPaths::desktop()
    {
        let _ = reserve_file(&paths.cache_dir, false);
    }
}

pub(super) fn warning(
    workspace: &Path,
    session: Option<&Path>,
    failed: bool,
) -> Option<&'static str> {
    if !local() {
        return None;
    }
    let low = |p: &Path| {
        volume(p)
            .ok()
            .and_then(|v| i_services::available_space(v).ok())
            .is_some_and(|n| n <= WARN)
    };
    let reason = if failed {
        "Local storage: No space left on device (ENOSPC) during a write. Tool results may only have previews. The working transcript may be stale; do not edit it until storage recovers."
    } else if low(workspace) || session.is_some_and(low) {
        "Local storage: 1 GiB or less available on workspace or session volume."
    } else {
        return None;
    };
    Some(reason)
}

pub(super) fn notice(reason: &str) -> serde_json::Value {
    serde_json::json!({"role":"user","content":format!("[Runtime diagnostic, not new authorization] {reason} Check free space first. Within existing permissions, reclaim only disposable temporary outputs you created in this task. Ask before any other deletion. Preserve user files, sessions and active builds. Verify free space, then continue pending work without repeating completed actions.")})
}

fn volume(path: &Path) -> Result<&Path> {
    for candidate in path.ancestors() {
        let candidate = if candidate.as_os_str().is_empty() {
            Path::new(".")
        } else {
            candidate
        };
        if candidate.try_exists()? {
            return Ok(candidate);
        }
    }
    bail!("cannot identify storage volume for {}", path.display());
}

// Rotation writes a new snapshot before releasing the old one.
fn session_reserve(session: &Path) -> u64 {
    RESERVE
        + std::fs::symlink_metadata(session)
            .ok()
            .filter(|m| m.is_file())
            .map_or(0, |m| m.len().min(64 * 1024 * 1024))
}

fn check(workspace: &Path, session: Option<&Path>) -> Result<Option<&'static str>> {
    let available =
        |path| i_services::available_space(volume(path)?).context("check free disk space");
    if available(workspace)? < RESERVE {
        return Ok(Some("workspace volume"));
    }
    if let Some(path) = session
        && let Some(parent) = path.parent()
        && available(parent)? < session_reserve(path)
    {
        return Ok(Some("session volume"));
    }
    Ok(None)
}

fn delay(attempt: u32) -> u64 {
    (1 << attempt.min(5)).min(MAX_DELAY)
}

pub(super) async fn wait(
    workspace: &Path,
    session: Option<&Path>,
    cancel: Option<&Path>,
) -> Result<()> {
    wait_until(
        || {
            let state = check(workspace, session)?;
            if state.is_some() && release() {
                return check(workspace, session);
            }
            Ok(state)
        },
        cancel,
        |attempt| Duration::from_secs(delay(attempt)),
    )
    .await
}

async fn wait_until(
    mut check: impl FnMut() -> Result<Option<&'static str>>,
    cancel: Option<&Path>,
    interval: impl Fn(u32) -> Duration,
) -> Result<()> {
    let mut attempt: u32 = 0;
    loop {
        let state = check();
        if attempt > 0 && (state.is_err() || cancel.is_some_and(super::console_cancelled)) {
            super::console_frame(":retry-done");
            if state.is_ok() {
                bail!(i::agent::blockers::Kind::Cancelled);
            }
        }
        let Some(volume) = state? else {
            if attempt > 0 {
                super::console_frame(":retry-done");
            }
            return Ok(());
        };
        if cancel.is_none() {
            bail!(
                "Low disk space on {volume}; free 16 MiB plus room for a session snapshot and resume. No task was automatically replayed."
            );
        }
        let duration = interval(attempt);
        let seconds = duration.as_secs();
        attempt = attempt.saturating_add(1);
        super::console_frame(&format!(":retry:{seconds}:storage_full:{attempt}"));
        tokio::select! {
            biased;
            _ = super::wait_for_console_cancel(cancel) => {
                super::console_frame(":retry-done");
                bail!(i::agent::blockers::Kind::Cancelled);
            }
            _ = tokio::time::sleep(duration) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn emergency_reclaims_only_owned_reserve() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let other = dir.path().join("keep");
        std::fs::write(&other, "keep")?;
        let reserve = dir.path().join("i-emergency-v1.reserve");
        std::fs::write(&reserve, "wrong size")?;
        assert!(!reserve_file(dir.path(), true)?);
        std::fs::File::create(&reserve)?.set_len(EMERGENCY)?;
        assert!(reserve_file(dir.path(), true)?);
        assert!(!reserve_file(dir.path(), true)?);
        assert_eq!(std::fs::read(other)?, b"keep");
        let err = anyhow::Error::from(std::io::Error::from(std::io::ErrorKind::StorageFull))
            .context("snapshot");
        assert!(full(&err));
        assert!(!full(&anyhow::anyhow!("No space left on device")));
        assert!(
            notice("ENOSPC")["content"]
                .as_str()
                .unwrap()
                .contains("ENOSPC")
        );
        Ok(())
    }
    #[test]
    fn polling_is_capped_and_places_missing_session_parents_on_the_correct_volume() {
        assert_eq!(
            (0..8).map(delay).collect::<Vec<_>>(),
            [1, 2, 4, 8, 16, 30, 30, 30]
        );
        let root = tempfile::tempdir().unwrap();
        let session = root.path().join("session.json");
        assert_eq!(session_reserve(&session), RESERVE);
        std::fs::write(&session, b"{}").unwrap();
        assert_eq!(session_reserve(&session), RESERVE + 2);
        assert_eq!(
            volume(&root.path().join("not-created/session.json")).unwrap(),
            root.path()
        );
    }

    #[tokio::test]
    async fn cancellation_wins_when_space_returns_during_a_recheck() {
        let temp = tempfile::tempdir().unwrap();
        let cancel = temp.path().join("cancel");
        let mut probes = 0;
        let result = wait_until(
            || {
                probes += 1;
                if probes <= 100 {
                    return Ok(Some("session volume"));
                }
                std::fs::write(&cancel, [])?;
                Ok(None)
            },
            Some(&cancel),
            |_| Duration::ZERO,
        )
        .await;
        assert_eq!(probes, 101);
        assert!(result.unwrap_err().is::<i::agent::blockers::Kind>());
    }

    #[tokio::test]
    async fn waiting_rechecks_until_ready_and_can_be_cancelled() {
        let temp = tempfile::tempdir().unwrap();
        let cancel = temp.path().join("cancel");
        let mut probes = 0;
        wait_until(
            || {
                probes += 1;
                Ok((probes == 1).then_some("session volume"))
            },
            Some(&cancel),
            |_| Duration::ZERO,
        )
        .await
        .unwrap();
        assert_eq!(probes, 2);
        std::fs::write(&cancel, []).unwrap();
        assert!(
            wait_until(
                || Ok(Some("session volume")),
                Some(&cancel),
                |_| Duration::ZERO
            )
            .await
            .unwrap_err()
            .is::<i::agent::blockers::Kind>()
        );
    }
}
