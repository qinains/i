use anyhow::{Context, Result, bail};
use std::{path::Path, time::Duration};

pub(super) use i_session::state::storage::full;
use i_session::state::storage::{self, EMERGENCY, MIN_FREE as RESERVE};
const MAX_DELAY: u64 = 30;
const WARN: u64 = 2 * 1024 * 1024 * 1024;

// Keep the runtime diagnostic independent of the UI locale and workspace files.
#[derive(serde::Deserialize)]
struct Messages {
    low: String,
    full: String,
    notifying: String,
    omitted: String,
    compact: String,
    deferred: String,
    workspace: String,
    session: String,
    stop: String,
}
static MESSAGES: std::sync::LazyLock<Messages> = std::sync::LazyLock::new(|| {
    let lang =
        i_services::paths::preferred_language().unwrap_or_else(i::i18n::detect_system_language);
    messages(&lang)
});
fn messages(lang: &str) -> Messages {
    let mut all: std::collections::HashMap<String, Messages> =
        serde_json::from_str(include_str!("storage_messages.json")).expect("storage messages");
    i_protocol::locale_codes(lang)
        .iter()
        .find_map(|key| all.remove(key))
        .expect("English storage messages")
}
impl Messages {
    fn diagnostic(&self, failed: bool, sent: bool) -> String {
        let reason = if failed { &self.full } else { &self.low };
        let action = if sent { &self.notifying } else { &self.omitted };
        format!("[{reason} {action}]")
    }
}
pub(super) fn diagnostic(failed: bool, sent: bool) -> String {
    MESSAGES.diagnostic(failed, sent)
}
pub(super) fn skipped_compaction() -> &'static str {
    &MESSAGES.compact
}
pub(super) fn deferred_save() -> &'static str {
    &MESSAGES.deferred
}

pub(super) fn local() -> bool {
    std::env::var_os("I_CONSOLE_SHARED_TASK").is_none()
        && std::env::var_os("I_CONSOLE_TOOL_DETAILS").is_some()
}

// One disposable file per desktop, not per session. A sparse file would not
// actually give us space back when the next snapshot runs out of room.
fn reserve_file(cache: &Path, release: bool) -> Result<bool> {
    let path = cache.join(storage::FILE);
    if release {
        return Ok(storage::release(cache));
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
    warning_with(workspace, session, failed, |path| {
        i_services::available_space(volume(path).ok()?).ok()
    })
}

fn warning_with(
    workspace: &Path,
    session: Option<&Path>,
    failed: bool,
    available: impl Fn(&Path) -> Option<u64>,
) -> Option<&'static str> {
    let low = |path: &Path| available(path).is_some_and(|bytes| bytes <= WARN);
    let reason = if failed {
        "Local storage: No space left on device (ENOSPC) during a write. Tool results may only have previews. The working transcript may be stale; do not edit it until storage recovers."
    } else if low(workspace) || session.is_some_and(low) {
        "Local storage: 2 GiB or less available on workspace or session volume."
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
            .map_or(0, |m| {
                m.len().min(i_session::session_log::SNAPSHOT_MAX as u64)
            })
}

fn check(workspace: &Path, session: Option<&Path>) -> Result<Option<&'static str>> {
    let available =
        |path| i_services::available_space(volume(path)?).context("check free disk space");
    if available(workspace)? < RESERVE {
        return Ok(Some(&MESSAGES.workspace));
    }
    if let Some(path) = session
        && let Some(parent) = path.parent()
        && available(parent)? < session_reserve(path)
    {
        return Ok(Some(&MESSAGES.session));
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
            bail!("{}", MESSAGES.stop.replace("{volume}", volume));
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
    fn warning_checks_both_volumes_without_treating_unknown_space_as_full() {
        let workspace = Path::new("project");
        let session = Path::new("session");
        let threshold = 2 * 1024 * 1024 * 1024;
        let check = |project, saved| {
            warning_with(workspace, Some(session), false, |path| match path {
                p if p == workspace => project,
                p if p == session => saved,
                _ => panic!("unexpected path"),
            })
        };
        let enough = Some(threshold + 1);
        assert_eq!(check(enough, enough), None);
        assert_eq!(check(None, None), None);
        let warning = check(Some(threshold), enough).unwrap();
        assert!(warning.contains("2 GiB or less"));
        assert_eq!(check(enough, Some(threshold)), Some(warning));
        assert_eq!(check(None, Some(threshold - 1)), Some(warning));
        let failed = warning_with(workspace, None, true, |_| {
            panic!("write failure takes precedence")
        });
        assert!(failed.unwrap().contains("ENOSPC"));
    }

    #[test]
    fn storage_locales_and_diagnostic_branches() {
        assert!(diagnostic(true, false).contains("ENOSPC"));
        assert!(diagnostic(false, true).contains("2 GiB"));
        assert!(!skipped_compaction().is_empty());
        assert_ne!(skipped_compaction(), deferred_save());
        let cn = messages("zh_CN.UTF-8");
        assert_eq!(
            cn.diagnostic(false, true),
            "[工作区或会话所在磁盘的可用空间不超过 2 GiB，请及时清理空间。 正在通知模型。]"
        );
        assert!(cn.diagnostic(true, false).contains("未通知模型"));
        assert_eq!(messages("zh-Hant-HK").workspace, "工作區");
        assert_eq!(messages("unknown").low, messages("en").low);
        assert_eq!(messages("pt-BR").session, "sessão");
        let all: serde_json::Value =
            serde_json::from_str(include_str!("storage_messages.json")).unwrap();
        assert_eq!(all.as_object().unwrap().len(), 17);
        for (lang, row) in all.as_object().unwrap() {
            let m = messages(lang);
            assert_eq!(row["low"], m.low);
            assert!(m.low.contains("2 GiB") && m.full.contains("ENOSPC"));
            assert!(m.stop.contains("16 MiB") && m.stop.matches("{volume}").count() == 1);
            assert_ne!(m.notifying, m.omitted);
        }
        assert!(
            notice("ENOSPC")["content"]
                .as_str()
                .unwrap()
                .contains("not new authorization")
        );
    }
    #[test]
    fn only_the_local_console_can_reclaim_the_desktop_reserve() -> Result<()> {
        // Exercise the actual process environment without changing other tests' cache paths.
        const MODE: &str = "I_TEST_DESKTOP_RESERVE_MODE";
        if let Ok(mode) = std::env::var(MODE) {
            let cache = i_services::paths::AppPaths::desktop()?.cache_dir;
            std::fs::create_dir(&cache)?;
            let reserve = cache.join(storage::FILE);
            let draft = cache.join("draft");
            std::fs::write(&draft, "keep")?;
            std::fs::write(&reserve, "not a reserve")?;
            prepare();
            assert!(!release());
            assert_eq!(std::fs::read(&reserve)?, b"not a reserve");
            std::fs::File::create(&reserve)?.set_len(EMERGENCY)?;
            assert_eq!(release(), mode == "local");
            assert_eq!(reserve.try_exists()?, mode != "local");
            assert!(!release());
            assert_eq!(std::fs::read(draft)?, b"keep");
            return Ok(());
        }
        for mode in ["shared", "headless", "local"] {
            let dir = tempfile::tempdir()?;
            let mut child = std::process::Command::new(std::env::current_exe()?);
            child
                .arg("only_the_local_console_can_reclaim_the_desktop_reserve")
                .env(MODE, mode)
                .env("HOME", dir.path())
                .env("USERPROFILE", dir.path())
                .env("I_CACHE_DIR", dir.path().join("cache"))
                .env_remove("I_CONFIG_DIR")
                .env_remove("I_DATA_DIR")
                .env_remove("I_RUNTIME_DIR")
                .env_remove("I_CONSOLE_SHARED_TASK")
                .env_remove("I_CONSOLE_TOOL_DETAILS");
            if mode != "headless" {
                child.env("I_CONSOLE_TOOL_DETAILS", "1");
            }
            if mode == "shared" {
                child.env("I_CONSOLE_SHARED_TASK", "1");
            }
            assert!(child.status()?.success(), "{mode}");
            assert_eq!(std::fs::read(dir.path().join("cache/draft"))?, b"keep");
        }
        Ok(())
    }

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
                    return Ok(Some(&MESSAGES.session));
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
    async fn failed_recheck_stops_waiting_without_claiming_recovery_or_cancellation() -> Result<()>
    {
        let temp = tempfile::tempdir()?;
        let cancel = temp.path().join("cancel");
        let mut probes = 0;
        let waits = std::cell::Cell::new(0);
        let error = wait_until(
            || {
                probes += 1;
                match probes {
                    1 => Ok(Some(&MESSAGES.workspace)),
                    2 => Ok(Some(&MESSAGES.session)),
                    3 => Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied).into()),
                    _ => panic!("a failed volume probe must stop automatic polling"),
                }
            },
            Some(&cancel),
            |attempt| {
                assert_eq!(attempt, waits.get());
                waits.set(attempt + 1);
                Duration::ZERO
            },
        )
        .await
        .unwrap_err();
        assert_eq!(
            error.downcast_ref::<std::io::Error>().unwrap().kind(),
            std::io::ErrorKind::PermissionDenied
        );
        assert_eq!(probes, 3);
        assert_eq!(waits.get(), 2);
        assert!(!cancel.try_exists()?);
        Ok(())
    }

    #[tokio::test]
    async fn waiting_rechecks_until_ready_and_can_be_cancelled() {
        let reason = wait_until(|| Ok(Some("session volume")), None, |_| Duration::ZERO)
            .await
            .unwrap_err();
        assert!(reason.to_string().contains("session volume"));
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
