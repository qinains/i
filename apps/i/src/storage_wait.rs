use anyhow::{Context, Result, bail};
use std::{path::Path, time::Duration};

const RESERVE: u64 = 16 * 1024 * 1024;
const MAX_DELAY: u64 = 30;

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
        || check(workspace, session),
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
        if attempt > 0 && (state.is_err() || cancel.is_some_and(Path::exists)) {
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
