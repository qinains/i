use super::*;
use std::os::unix::{fs::MetadataExt, process::CommandExt};

#[derive(PartialEq, Eq, Clone, Copy)]
struct Revision(u64, u64, u32);

fn revision(path: &Path) -> Option<Revision> {
    let file = path.symlink_metadata().ok()?;
    (file.is_file() && file.mode() & 0o111 != 0 && file.mode() & 0o6022 == 0)
        .then(|| Revision(file.dev(), file.ino(), file.uid()))
}

pub(super) struct Watch {
    path: PathBuf,
    original: Revision,
    offered: Option<Revision>,
    next: Instant,
    pub scheduled: bool,
}

impl Watch {
    pub fn new() -> Option<Self> {
        let path = env::current_exe().ok()?;
        if path.file_name()? != "i" || !i_services::bundled_host() {
            return None;
        }
        Some(Self {
            original: revision(&path)?,
            path,
            offered: None,
            next: Instant::now(),
            scheduled: false,
        })
    }

    fn replacement(&self) -> Option<Revision> {
        revision(&self.path).filter(|r| *r != self.original && r.2 == self.original.2)
    }

    pub fn poll(&mut self) -> bool {
        if Instant::now() < self.next {
            return false;
        }
        self.next = Instant::now() + Duration::from_secs(5);
        let next = self.replacement();
        let changed = next != self.offered;
        if changed {
            self.scheduled = false;
        }
        self.offered = next;
        changed && next.is_some()
    }

    pub fn confirmed(&self) -> bool {
        self.offered.is_some() && self.replacement() == self.offered
    }

    pub fn restart(self, args: Vec<String>) -> Result<i32> {
        ensure!(
            self.confirmed(),
            "CLI changed again; reopen the session manually"
        );
        let error = Command::new(&self.path)
            .args(["--runtime", "console"])
            .args(args)
            .exec();
        Err(error).context("could not switch CLI; session remains on disk")
    }
}

pub fn resume(
    args: &[String],
    backend: &[String],
    session: &Path,
    ask: bool,
) -> Result<Vec<String>> {
    let mut out = without(
        &without(&without(args, "--task"), "--session-name"),
        "--session",
    );
    out.retain(|a| a != "--ask");
    // /model clears launch overrides after saving the live selection.
    if option(backend, "--model").is_none() && option(backend, "-m").is_none() {
        out = without(&without(&out, "--model"), "-m");
    }
    if option(backend, "--effort").is_none() {
        out = without(&out, "--effort");
    }
    if ask {
        out.push("--ask".into());
    }
    out.push(format!(
        "--session={}",
        session.to_str().context("invalid session path")?
    ));
    Ok(out)
}

#[test]
fn reload_never_replays_launch_task() -> Result<()> {
    let args = [
        "--allow-all",
        "--task",
        "first",
        "--session-name=old",
        "--model=old",
    ]
    .map(String::from);
    assert_eq!(
        resume(&args, &[], Path::new("/new.json"), true)?,
        ["--allow-all", "--ask", "--session=/new.json"]
    );
    Ok(())
}
