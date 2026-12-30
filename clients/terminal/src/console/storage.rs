use super::{AppPaths, Duration, Instant, Path, Result, Ui};
use crate::labels::{ACTIVITY, PHASES};
use i_session::state::storage::{MIN_FREE, full, release};
use std::io::IsTerminal;

fn low(path: &Path) -> bool {
    path.ancestors()
        .find(|p| p.exists())
        .is_some_and(|p| i_services::available_space(p).is_ok_and(|bytes| bytes < MIN_FREE))
}

fn ready(paths: &AppPaths, store: &Path) -> bool {
    let check = || !low(&paths.runtime_dir) && !low(store);
    check() || (release(&paths.cache_dir) && check())
}

pub(super) fn startup(paths: &AppPaths) {
    if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
        return;
    }
    let mut delay = 1;
    while !ready(paths, &paths.data_dir) {
        if delay == 1 {
            eprintln!("[{} · ≥16 MiB · {} · Ctrl+C]", ACTIVITY.storage, PHASES[4]);
        }
        std::thread::sleep(Duration::from_secs(delay));
        delay = (delay * 2).min(10);
    }
}

#[derive(Default)]
pub(super) struct Gate {
    next: Option<Instant>,
}

impl Gate {
    pub(super) fn acquire<T>(
        &mut self,
        paths: &AppPaths,
        store: &Path,
        ui: &mut Ui,
        lease: impl FnOnce() -> Result<T>,
    ) -> Result<Option<T>> {
        if !ui.is_interactive() {
            return lease().map(Some);
        }
        let waiting = self.next.is_some();
        let result = self.poll(Instant::now(), || ready(paths, store), lease)?;
        if !waiting && result.is_none() {
            ui.note(&format!(
                "[{} · ≥16 MiB · {} 3s · /exit]",
                ACTIVITY.storage, PHASES[4]
            ))?;
        }
        Ok(result)
    }

    fn poll<T>(
        &mut self,
        now: Instant,
        ready: impl FnOnce() -> bool,
        lease: impl FnOnce() -> Result<T>,
    ) -> Result<Option<T>> {
        if self.next.is_some_and(|next| now < next) {
            return Ok(None);
        }
        if ready() {
            match lease() {
                Ok(owner) => {
                    self.next = None;
                    return Ok(Some(owner));
                }
                Err(e) if full(&e) => {}
                Err(e) => return Err(e),
            }
        }
        self.next = Some(now + Duration::from_secs(3));
        Ok(None)
    }
}

#[cfg(test)]
pub(super) fn fixture_paths(root: &Path) -> AppPaths {
    AppPaths {
        config_dir: root.join("config"),
        data_dir: root.join("data"),
        cache_dir: root.join("cache"),
        runtime_dir: root.join("runtime"),
    }
}

#[test]
fn missing_workspace_uses_parent_space_and_noninteractive_errors_do_not_retry() -> Result<()> {
    use std::io::{Error, ErrorKind};
    let dir = tempfile::tempdir()?;
    let paths = fixture_paths(dir.path());
    let store = paths.data_dir.join("workspace");
    assert_eq!(
        ready(&paths, &store),
        i_services::available_space(dir.path())? >= MIN_FREE
    );
    assert!(!paths.runtime_dir.exists() && !paths.data_dir.exists());

    let mut ui = crate::console_ui::tests::decoder();
    let mut gate = Gate::default();
    let failed = gate.acquire(&paths, &store, &mut ui, || -> Result<u8> {
        Err(Error::from(ErrorKind::StorageFull).into())
    });
    assert!(full(&failed.unwrap_err()));
    assert!(gate.next.is_none());
    assert_eq!(gate.acquire(&paths, &store, &mut ui, || Ok(7))?, Some(7));
    Ok(())
}

#[test]
fn disk_wait_preserves_queued_input_until_a_lease_exists() {
    use std::io::{Error, ErrorKind};
    let now = Instant::now();
    let mut gate = Gate::default();
    let fail = || -> Result<u8> { Err(Error::from(ErrorKind::StorageFull).into()) };
    assert!(
        gate.poll(now, || false, || -> Result<u8> { panic!() })
            .unwrap()
            .is_none()
    );
    assert!(gate.poll(now, || panic!(), fail).unwrap().is_none());
    assert!(
        gate.poll(now + Duration::from_secs(3), || true, fail)
            .unwrap()
            .is_none()
    );
    assert_eq!(
        gate.poll(now + Duration::from_secs(6), || true, || Ok(1))
            .unwrap(),
        Some(1)
    );
    assert!(gate.next.is_none());
    assert!(
        gate.poll(
            now,
            || true,
            || -> Result<u8> { Err(Error::from(ErrorKind::PermissionDenied).into()) }
        )
        .is_err()
    );
}

#[cfg(all(test, unix))]
#[test]
fn interactive_disk_pressure_warns_once_and_does_not_spend_the_next_lease() -> Result<()> {
    use std::io::{Error, ErrorKind};
    super::flow_tests::isolated(
        None,
        || {
            let paths = AppPaths::desktop()?;
            let store = &paths.data_dir;
            let mut ui = Ui::new(crate::statusline::ScreenMode::Fullscreen)?;
            assert!(ui.is_interactive());
            let mut gate = Gate::default();
            let attempts = std::cell::Cell::new(0);
            let full = || -> Result<u8> {
                attempts.set(attempts.get() + 1);
                Err(Error::from(ErrorKind::StorageFull).into())
            };
            assert_eq!(gate.acquire(&paths, store, &mut ui, full)?, None);
            let retry = gate.next.expect("retry scheduled");
            assert_eq!(gate.acquire(&paths, store, &mut ui, full)?, None);
            assert_eq!(attempts.get(), 1);
            assert_eq!(gate.next, Some(retry));
            gate.next = Some(Instant::now());
            assert_eq!(gate.acquire(&paths, store, &mut ui, full)?, None);
            assert_eq!(attempts.get(), 2);
            gate.next = Some(Instant::now());
            assert_eq!(gate.acquire(&paths, store, &mut ui, || Ok(7))?, Some(7));
            assert!(gate.next.is_none());
            Ok(())
        },
        |output| {
            // The alternate screen is painted live, then replayed on exit.
            let (_, history) = output.rsplit_once("\x1b[?1049l").expect("restored screen");
            assert_eq!(history.matches("3s · /exit").count(), 1, "{history}");
        },
    )
}
