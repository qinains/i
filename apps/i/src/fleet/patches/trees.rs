use super::*;
use std::process::Output;

pub(super) fn path_string(path: &Path) -> Result<&str> {
    path.to_str().context("non-UTF8 path")
}

pub(super) fn regular(path: &Path, max: usize) -> Result<Vec<u8>> {
    ensure!(path.symlink_metadata()?.is_file(), "expected regular file");
    state::read_bounded(path, max)
}

pub(in crate::fleet) fn safe_path(path: &str) -> Result<()> {
    ensure!(
        path.len() <= 256
            && path.split('/').all(|part| {
                !part.is_empty()
                    && !part.starts_with('.')
                    && !part.ends_with('.')
                    && part
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
            }),
        "invalid patch target"
    );
    Ok(())
}

fn regular_target(root: &Path, file: &str) -> Result<PathBuf> {
    let mut path = root.to_path_buf();
    for part in file.split('/') {
        path.push(part);
        ensure!(!path.is_symlink(), "linked path component");
    }
    ensure!(
        path.symlink_metadata()?.is_file(),
        "target not a regular file"
    );
    Ok(path)
}

pub(super) fn target(root: &Path, file: &str) -> Result<PathBuf> {
    let path = regular_target(root, file)?;
    let entry = git(root, &["ls-tree", "-z", "HEAD", "--", file])?;
    ensure!(
        (entry.starts_with(b"100644 blob ") || entry.starts_with(b"100755 blob "))
            && entry.ends_with(format!("\t{file}\0").as_bytes()),
        "target not a tracked regular file"
    );
    Ok(path)
}

#[cfg(test)]
thread_local! {
    pub(super) static GIT_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn execute(cwd: &Path, args: &[&str]) -> Result<Output> {
    #[cfg(test)]
    GIT_CALLS.set(GIT_CALLS.get() + 1);
    Ok(Command::new("git")
        .current_dir(cwd)
        .env_clear()
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            if cfg!(windows) { "NUL" } else { "/dev/null" },
        )
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_LITERAL_PATHSPECS", "1")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .env("LC_ALL", "C")
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "protocol.allow=never",
            "-c",
            "core.autocrlf=false",
            "-c",
            "submodule.recurse=false",
            "-c",
            "color.ui=false",
        ])
        .args(args)
        .stdin(Stdio::null())
        .output()?)
}

pub(super) fn git(cwd: &Path, args: &[&str]) -> Result<Vec<u8>> {
    let output = execute(cwd, args)?;
    ensure!(
        output.status.success(),
        "git {} failed: {}",
        args[0],
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(output.stdout)
}

fn line(cwd: &Path, args: &[&str]) -> Result<String> {
    Ok(String::from_utf8(git(cwd, args)?)?
        .trim_end_matches(['\r', '\n'])
        .to_owned())
}

fn repository(root: &Path, base: Option<&str>) -> Result<()> {
    let top = if let Some(base) = base {
        let report = line(root, &["rev-parse", "--show-toplevel", "--verify", "HEAD"])?;
        let (top, head) = report.rsplit_once('\n').context("missing Git revision")?;
        ensure!(head == base, "base commit changed");
        top.trim_end_matches('\r').to_owned()
    } else {
        line(root, &["rev-parse", "--show-toplevel"])?
    };
    ensure!(Path::new(&top) == root, "wrong repository");
    // Disabling global config alone is not enough: local filters can execute on checkout.
    let filters = execute(
        root,
        &["config", "--name-only", "--get-regexp", r"^filter\."],
    )?;
    ensure!(
        filters.status.code() == Some(1),
        "repository filters not supported"
    );
    Ok(())
}

pub(super) fn baseline(root: &Path, base: &str) -> Result<()> {
    repository(root, Some(base))
}

fn registered_worktree(list: &[u8], path: &str, separator: char) -> bool {
    // Git uses '/' even on Windows. Backslashes are literal on Unix.
    let lookup = format!("worktree {}", path.replace(separator, "/"));
    list.split(|b| *b == 0)
        .any(|line| line == lookup.as_bytes())
}

pub(super) struct Tree<'a> {
    root: &'a Path,
    base: &'a str,
    dir: PathBuf,
    marker: PathBuf,
}

impl<'a> Tree<'a> {
    pub(super) fn new(root: &'a Path, home: &Path, role: &str, base: &'a str) -> Self {
        Self {
            root,
            base,
            dir: home.join(role),
            marker: home.join(format!("{role}.json")),
        }
    }

    pub(super) fn create(&self) -> Result<()> {
        ensure!(
            !self.dir.is_symlink() && !self.dir.try_exists()? && !self.marker.try_exists()?,
            "worktree already allocated"
        );
        let p = path_string(&self.dir)?;
        state::atomic(&self.marker, &json!({"creating":p}))?;
        git(
            self.root,
            &["worktree", "add", "--quiet", "--detach", "--", p, self.base],
        )?;
        let identity = self.identity()?;
        state::atomic(&self.marker, &identity)?;
        ensure!(self.diff(false)?.is_empty(), "new worktree not clean");
        Ok(())
    }

    fn identity(&self) -> Result<Value> {
        ensure!(
            !self.dir.is_symlink() && self.dir.is_dir(),
            "unexpected worktree directory"
        );
        let pointer = regular(&self.dir.join(".git"), 4096)?;
        baseline(&self.dir, self.base)?;
        ensure!(
            execute(&self.dir, &["symbolic-ref", "-q", "HEAD"])?
                .status
                .code()
                == Some(1),
            "worktree must be detached"
        );
        let added = git(self.root, &["worktree", "list", "--porcelain", "-z"])?;
        ensure!(
            registered_worktree(&added, path_string(&self.dir)?, std::path::MAIN_SEPARATOR),
            "unregistered worktree"
        );
        #[cfg(unix)]
        let file_id = {
            use std::os::unix::fs::MetadataExt;
            let info = self.dir.symlink_metadata()?;
            json!([info.dev(), info.ino()])
        };
        #[cfg(not(unix))]
        let file_id = Value::Null;
        Ok(json!({"path":self.dir,"base":self.base,"pointer":sha(&pointer),"file_id":file_id}))
    }

    pub(super) fn replace(&self, file: &str, text: &str) -> Result<()> {
        let path = target(&self.dir, file)?;
        let mut next = tempfile::NamedTempFile::new_in(path.parent().unwrap())?;
        next.as_file()
            .set_permissions(path.metadata()?.permissions())?;
        next.write_all(text.as_bytes())?;
        state::commit_temp(next, &path)
    }

    pub(super) fn proposal(&self, proposal: &Proposal) -> Result<Vec<u8>> {
        let mut diff = self.diff(true)?;
        // --patch-with-raw -z emits (metadata NUL path NUL)* NUL patch.
        // Validate tracked modes and paths from the very diff we seal.
        let end = diff
            .windows(2)
            .position(|w| w == [0, 0])
            .context("proposal paths changed or empty edit")?;
        let mut fields = diff[..end].split(|b| *b == 0);
        for (file, text) in &proposal.files {
            let meta = fields.next().context("missing proposal file")?;
            ensure!(
                (meta.starts_with(b":100644 ") || meta.starts_with(b":100755 "))
                    && meta.ends_with(b" M")
                    && fields.next() == Some(file.as_bytes()),
                "proposal paths or file types changed"
            );
            ensure!(
                regular(&regular_target(&self.dir, file)?, MAX_FILE)? == text.as_bytes(),
                "proposal bytes changed"
            );
        }
        ensure!(fields.next().is_none(), "unexpected proposal file");
        diff.drain(..end + 2);
        Ok(diff)
    }

    fn diff(&self, with_metadata: bool) -> Result<Vec<u8>> {
        ensure!(read(&self.marker)? == self.identity()?, "unowned worktree");
        ensure!(
            git(&self.dir, &["ls-files", "--others", "-z"])?.is_empty()
                && git(&self.dir, &["diff", "--cached", "--name-only", "HEAD"])?.is_empty(),
            "untracked or staged changes; review manually"
        );
        git(
            &self.dir,
            &[
                "diff",
                if with_metadata {
                    "--patch-with-raw"
                } else {
                    "--patch"
                },
                "-z",
                "--binary",
                "--full-index",
                "--no-ext-diff",
                "--no-textconv",
                "--src-prefix=a/",
                "--dst-prefix=b/",
                "HEAD",
                "--",
            ],
        )
    }

    pub(super) fn apply(&self, patch: &Path) -> Result<()> {
        git(
            &self.dir,
            &["apply", "--whitespace=nowarn", "--", path_string(patch)?],
        )?;
        Ok(())
    }

    pub(super) fn checks(&self, checks: &[Check]) -> Result<(bool, Vec<Value>)> {
        let mut receipts = Vec::new();
        let mut passed = true;
        let mut run = |args: &[&str], expected: i32| -> Result<()> {
            let out = execute(&self.dir, args)?;
            let ok = out.status.code() == Some(expected);
            passed &= ok;
            receipts.push(json!({"command":"git","args":args,"exit":out.status.code(),
                "expected":expected,"passed":ok,"stdout_sha256":sha(&out.stdout),"stderr_sha256":sha(&out.stderr)}));
            Ok(())
        };
        run(
            &[
                "diff",
                "--check",
                "--no-ext-diff",
                "--no-textconv",
                "HEAD",
                "--",
            ],
            0,
        )?;
        for check in checks {
            target(&self.dir, &check.path)?;
            run(
                &["grep", "-F", "-q", "-e", &check.contains, "--", &check.path],
                i32::from(check.absent),
            )?;
        }
        Ok((passed, receipts))
    }

    pub(super) fn clean(&self) -> Result<()> {
        if !self.dir.try_exists()? {
            return Ok(());
        }
        repository(self.root, None)?;
        let diff = self.diff(false)?;
        if !diff.is_empty() {
            let patch = self.dir.with_file_name("change.patch");
            ensure!(
                diff == regular(&patch, MAX)?
                    && read(&self.dir.with_file_name("seal.json"))?["patch"] == sha(&diff),
                "unknown edits; retain worktree"
            );
            git(
                &self.dir,
                &[
                    "apply",
                    "--reverse",
                    "--whitespace=nowarn",
                    "--",
                    path_string(&patch)?,
                ],
            )?;
        }
        ensure!(self.diff(false)?.is_empty(), "not clean; retain worktree");
        git(
            self.root,
            &["worktree", "remove", "--", path_string(&self.dir)?],
        )?;
        Ok(())
    }
}

#[test]
fn worktree_registration_only_translates_native_separators() {
    let list = b"worktree C:/home\0HEAD abc\0\0worktree C:/a b/job\0detached\0\0";
    assert!(registered_worktree(list, r"C:\a b\job", '\\'));
    assert!(registered_worktree(list, "C:/a b/job", '/'));
    assert!(!registered_worktree(list, r"C:\a b\job", '/'));
    for other in [r"C:\a b\jo", r"C:\a b\job2", r"C:\a b\.\job", r"D:\a b\job"] {
        assert!(!registered_worktree(list, other, '\\'));
    }
}
