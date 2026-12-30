use super::*;

// Keep the snapshot alive until the process group has exited. No write-back:
// persistent changes go through the separately approved native file tools.
pub(super) struct Snapshot(tempfile::TempDir);

pub(super) fn shared() -> bool {
    env::var_os("I_CONSOLE_SHARED_TASK").is_some()
}

impl Snapshot {
    fn stage(root: &Path, files: &[PathBuf]) -> Result<Self> {
        ensure!(files.len() <= 128, "too many Share sandbox files");
        let source = i::platform::native::NativeFs::new(root.to_owned())?.restricted();
        let dir = tempfile::tempdir()?;
        let mut remaining = 16 * 1024 * 1024;
        for path in files {
            let input = source.path(path)?;
            ensure!(input.is_file(), "Share sandbox requires regular files");
            let dest = dir.path().join(path);
            fs::create_dir_all(dest.parent().context("missing snapshot parent")?)?;
            let mut out = fs::File::create_new(dest)?;
            let mut reader = fs::File::open(input)?.take(remaining + 1);
            let size = io::copy(&mut reader, &mut out)?;
            ensure!(size <= remaining, "Share sandbox snapshot exceeds 16 MiB");
            remaining -= size;
        }
        Ok(Self(dir))
    }

    fn command(&self, program: &str) -> Result<Command> {
        isolated(self.0.path(), program)
    }
}

pub(super) fn isolated(snapshot: &Path, program: &str) -> Result<Command> {
    ensure!(
        !program.is_empty() && !program.starts_with('-'),
        "invalid Share program"
    );
    let path = dunce::canonicalize(snapshot)?;
    let mut cmd = platform(&path)?;
    cmd.current_dir(path)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("LC_ALL", "C")
        .arg(program);
    Ok(cmd)
}

#[test]
fn local_commands_do_not_inherit_the_worker_binding() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let (cmd, _) = command(temp.path(), "fixture")?;
    for key in [
        i_session::steering::INBOX_ENV,
        i_session::steering::TURN_ENV,
        i_session::steering::EPOCH_ENV,
    ] {
        assert!(
            cmd.get_envs()
                .any(|(name, value)| name == key && value.is_none()),
            "{key}"
        );
    }
    Ok(())
}

pub(super) fn command(root: &Path, program: &str) -> Result<(Command, Option<Snapshot>)> {
    if !shared() {
        let mut cmd = Command::new(program);
        // Shell and pinned verifiers are not console workers.
        cmd.current_dir(root)
            .env_remove("I_APPROVAL_TOKEN")
            .env_remove("I_CONSOLE_CANCEL_FILE")
            .env_remove("I_CONSOLE_OWNER_LEASE")
            .env_remove(i_session::steering::INBOX_ENV)
            .env_remove(i_session::steering::TURN_ENV)
            .env_remove(i_session::steering::EPOCH_ENV);
        return Ok((cmd, None));
    }
    let files: Vec<PathBuf> = env::var_os("I_SHARE_SANDBOX_FILES")
        .map(|s| env::split_paths(&s).collect())
        .unwrap_or_default();
    let snapshot = Snapshot::stage(root, &files)?;
    Ok((snapshot.command(program)?, Some(snapshot)))
}

pub(super) fn tool(dir: &Path, argv: &[String]) -> Result<(Command, Snapshot)> {
    let program = argv.first().context("empty Share tool command")?;
    // Only copy an explicitly declared relative script, never the manifest
    // directory, which can also contain connection and credential state.
    let script = argv
        .get(1)
        .filter(|s| !s.starts_with('-') && Path::new(s).is_relative());
    let files: Vec<_> = script.into_iter().map(PathBuf::from).collect();
    let snapshot = Snapshot::stage(dir, &files)?;
    let mut cmd = snapshot.command(program)?;
    cmd.args(&argv[1..])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    Ok((cmd, snapshot))
}

#[cfg(target_os = "macos")]
fn platform(path: &Path) -> Result<Command> {
    let mut cmd = Command::new("/usr/bin/sandbox-exec");
    let mut parameter = std::ffi::OsString::from("WORK=");
    parameter.push(path);
    cmd.arg("-D").arg(parameter).arg("-p").arg(
        r#"
        (version 1)
        (deny default)
        (import "dyld-support.sb")
        (allow process-fork sysctl-read)
        (allow process-exec (subpath "/bin") (subpath "/usr/bin"))
        (allow file-read* (subpath "/bin") (subpath "/usr/bin")
            (subpath "/usr/lib") (subpath "/System/Library")
            (literal "/private/var/select/sh") (literal "/dev/null")
            (subpath (param "WORK")))
        (allow file-read-metadata (literal "/") (literal "/usr")
            (path-ancestors (param "WORK")))
    "#,
    );
    Ok(cmd)
}

#[cfg(target_os = "linux")]
fn platform(path: &Path) -> Result<Command> {
    let mut cmd = Command::new("/usr/bin/bwrap");
    cmd.args(["--unshare-all", "--die-with-parent", "--cap-drop", "ALL"]);
    for dir in [
        "/bin",
        "/usr/bin",
        "/lib",
        "/lib64",
        "/usr/lib",
        "/usr/lib64",
    ] {
        if Path::new(dir).is_dir() {
            cmd.args(["--ro-bind", dir, dir]);
        }
    }
    cmd.arg("--ro-bind")
        .arg(path)
        .args(["/work", "--chdir", "/work", "--remount-ro", "/", "--"]);
    Ok(cmd)
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn platform(_: &Path) -> Result<Command> {
    bail!("Share process isolation unavailable on this platform")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stage_rejects_private_or_outside_files() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join(".env"), "private").unwrap();
        for path in [".env", "../outside", "."] {
            assert!(Snapshot::stage(dir.path(), &[path.into()]).is_err());
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "requires a runner denying private loopback setup"]
    fn restricted_runner_does_not_execute_the_requested_program() {
        let dir = tempfile::tempdir().unwrap();
        let snapshot = Snapshot::stage(dir.path(), &[]).unwrap();
        let output = snapshot
            .command("/bin/sh")
            .unwrap()
            .args(["-c", "echo executed"])
            .output()
            .unwrap();
        assert!(
            !output.status.success() && output.stdout.is_empty(),
            "{output:?}"
        );
        assert_eq!(
            String::from_utf8_lossy(&output.stderr).trim(),
            "bwrap: loopback: Failed RTM_NEWADDR: Operation not permitted"
        );
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[cfg_attr(
        target_os = "linux",
        ignore = "requires bubblewrap, user namespaces and netcat"
    )]
    #[test]
    fn isolated_shell_reads_only_staged_data_and_cannot_connect() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("input"), "visible").unwrap();
        fs::write(dir.path().join("hidden"), "private").unwrap();
        let snapshot = Snapshot::stage(dir.path(), &["input".into()]).unwrap();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let output = snapshot
            .command("/bin/sh")
            .unwrap()
            .args([
                "-c",
                r#"
                test -z "$HOME" || exit 1
                cat input || exit 2
                if cat "$1"; then exit 3; fi
                if (echo changed > input); then exit 4; fi
                if (echo changed > "$1"); then exit 5; fi
                test -x "$3" || exit 6
                if "$3" -nz -w 1 127.0.0.1 "$2"; then exit 7; fi
                exit 0
            "#,
                "probe",
            ])
            .arg(dir.path().join("hidden"))
            .arg(listener.local_addr().unwrap().port().to_string())
            .arg(if cfg!(target_os = "linux") {
                "/bin/nc.openbsd"
            } else {
                "/usr/bin/nc"
            })
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        assert_eq!(output.stdout, b"visible");
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        assert_eq!(fs::read(dir.path().join("hidden")).unwrap(), b"private");
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[cfg_attr(
        target_os = "linux",
        ignore = "requires bubblewrap and user namespaces"
    )]
    #[test]
    fn isolated_worker_uses_the_same_restricted_channel_for_repeated_calls() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join("worker.sh"),
            r#"
            for id in 1 2; do
                read -r line || exit 1
                test -z "$HOME" || exit 2
                printf '{"id":%s,"data":{"ok":true}}\n' "$id"
            done
        "#,
        )
        .unwrap();
        let mut worker =
            Worker::isolated_tool(&json!(["/bin/sh", "worker.sh"]), dir.path(), 4096).unwrap();
        for _ in 0..2 {
            let reply = worker.call(json!({}), Duration::from_secs(3)).unwrap();
            assert_eq!(reply["ok"], true);
        }
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[cfg_attr(
        target_os = "linux",
        ignore = "requires bubblewrap and user namespaces"
    )]
    #[test]
    fn isolated_tool_runs_relative_script_without_manifest_or_secrets() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join("probe.sh"),
            "test -z \"$HOME\" && test ! -f manifest && echo ok",
        )
        .unwrap();
        fs::write(dir.path().join("manifest"), "not staged").unwrap();
        let (mut cmd, _stage) = tool(dir.path(), &["/bin/sh".into(), "probe.sh".into()]).unwrap();
        let output = cmd.output().unwrap();
        assert!(output.status.success(), "{output:?}");
        assert_eq!(output.stdout, b"ok\n");
    }
}
