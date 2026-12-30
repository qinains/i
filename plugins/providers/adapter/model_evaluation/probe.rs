//! Run the embedded synthetic checks outside the workspace and the provider worker.
use anyhow::{Context, Result, ensure};
use serde_json::Value;
use std::{
    io::{Read, Seek, Write},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};

const SOURCE: &str = include_str!("../../../model-evaluation/probe.mjs");
const MAX_REPLY: usize = 8192;
const POLL: Duration = Duration::from_millis(50);

fn node() -> Result<PathBuf> {
    // Neither PATH nor the current project may choose the recipient of the API key.
    #[cfg(windows)]
    const LOCATIONS: &[&str] = &[
        r"C:\Program Files\nodejs\node.exe",
        r"C:\Program Files (x86)\nodejs\node.exe",
    ];
    #[cfg(not(windows))]
    const LOCATIONS: &[&str] = &[
        "/usr/bin/node",
        "/opt/homebrew/bin/node",
        "/usr/local/bin/node",
    ];
    LOCATIONS
        .iter()
        .find_map(|location| {
            let path = dunce::canonicalize(location).ok()?;
            if !path.is_file() || !trusted_location(Path::new(location), &path) {
                return None;
            }
            Some(path)
        })
        .context("model evaluation requires Node 22.2+ in a trusted system location")
}

#[cfg(not(unix))]
fn trusted_location(candidate: &Path, path: &Path) -> bool {
    candidate == path
}

#[cfg(unix)]
fn trusted_location(candidate: &Path, path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    let brew = ["/opt/homebrew/Cellar/node", "/usr/local/Cellar/node"]
        .iter()
        .any(|base| path.starts_with(base) && path.ends_with("bin/node"));
    (candidate == path || brew)
        && path.ancestors().all(|p| {
            p.metadata()
                .is_ok_and(|m| m.permissions().mode() & 0o002 == 0)
        })
}

struct Managed(Child);

impl Drop for Managed {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

pub(super) fn run(
    model: &str,
    key: &str,
    effort: &str,
    flag: Option<&str>,
    cancelled: &AtomicBool,
    proxy: Option<&str>,
) -> Result<Value> {
    // Up to four 15-second requests, plus startup and cleanup.
    let level = format!("--effort={effort}");
    let flags: Vec<_> = flag.into_iter().chain([level.as_str()]).collect();
    execute(
        SOURCE,
        model,
        key,
        &flags,
        cancelled,
        proxy,
        Duration::from_secs(65),
    )
}

pub(super) fn proxy_url(proxy: &str) -> Result<url::Url> {
    url::Url::parse(proxy)
        .ok()
        .filter(|url| {
            matches!(url.scheme(), "http" | "https")
                && url.has_host()
                && url.username().is_empty()
                && url.password().is_none()
                && url.path() == "/"
                && url.port() != Some(0)
                && url.query().is_none()
                && url.fragment().is_none()
        })
        .context("model evaluation requires an HTTP(S) proxy without credentials")
}

fn execute(
    source: &str,
    model: &str,
    key: &str,
    flags: &[&str],
    cancelled: &AtomicBool,
    proxy: Option<&str>,
    timeout: Duration,
) -> Result<Value> {
    let start = Instant::now();
    let check = || -> Result<()> {
        ensure!(
            !cancelled.load(Ordering::Acquire),
            "model evaluation cancelled"
        );
        ensure!(start.elapsed() < timeout, "model evaluation timed out");
        Ok(())
    };
    check()?;
    ensure!(
        model.len() <= 128
            && model
                .as_bytes()
                .first()
                .is_some_and(u8::is_ascii_alphanumeric)
            && model
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
            && (1..=2048).contains(&key.len())
            && key.bytes().all(|b| b.is_ascii_graphic())
            && key != model,
        "invalid model evaluation parameters"
    );
    let mut command = Command::new(node()?);
    let mut temp = tempfile::Builder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        temp.permissions(std::fs::Permissions::from_mode(0o700));
    }
    let dir = temp.prefix("i-probe-").tempdir()?;
    let mut input = tempfile::tempfile_in(dir.path())?;
    input.write_all(source.as_bytes())?;
    input.rewind()?;
    command
        .env_clear()
        .env("API_KEY", key)
        .current_dir(dir.path())
        .stdin(input)
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    if let Some(root) = std::env::var_os("SystemRoot") {
        command.env("SystemRoot", root);
    }
    if let Some(proxy) = proxy {
        let url = proxy_url(proxy)?;
        // Unsupported Node versions reject the flag before evaluating the script.
        command
            .arg("--use-env-proxy")
            .env("HTTPS_PROXY", url.as_str());
    }
    command.args(["--input-type=module", "-", "--model", model, "--run"]);
    command.args(flags);
    check()?;
    let mut child = Managed(command.spawn().context("cannot start model evaluation")?);
    drop(command);
    let stdout = child
        .0
        .stdout
        .take()
        .context("model evaluation pipe unavailable")?;
    let reader = thread::Builder::new().spawn(move || {
        let mut bytes = Vec::new();
        stdout.take(MAX_REPLY as u64 + 1).read_to_end(&mut bytes)?;
        Ok::<_, std::io::Error>(bytes)
    })?;
    while !reader.is_finished() {
        check()?;
        thread::sleep(POLL);
    }
    let bytes = reader
        .join()
        .map_err(|_| anyhow::anyhow!("model evaluation read failed"))??;
    ensure!(
        bytes.len() <= MAX_REPLY,
        "model evaluation report too large"
    );
    loop {
        check()?;
        if let Some(status) = child.0.try_wait()? {
            ensure!(
                status.success(),
                "model evaluation failed; use Node 22.2+ with --use-env-proxy support when proxied"
            );
            break;
        }
        thread::sleep(POLL);
    }
    serde_json::from_slice(&bytes).map_err(|_| anyhow::anyhow!("invalid model evaluation report"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancelled_probe_never_dispatches() {
        let error = run(
            "fixture",
            "never-send",
            "none",
            None,
            &AtomicBool::new(true),
            None,
        )
        .unwrap_err();
        assert!(error.to_string().contains("cancelled"));
    }

    #[test]
    fn isolated_node_receives_only_fixture_arguments_and_bounded_io() -> Result<()> {
        if node().is_err() {
            return Ok(());
        }
        let invoke = |source, timeout| {
            execute(
                source,
                "fixture",
                "private-fixture",
                &["--images"],
                &AtomicBool::new(false),
                None,
                timeout,
            )
        };
        let script = r#"
            console.log(JSON.stringify({
                args:process.argv.slice(2),
                isolated:!!process.env.API_KEY && !process.env.PATH && !process.env.NODE_OPTIONS && !process.env.HOME
            }));
        "#;
        // Windows CI may spend several seconds starting a cold Node process.
        let startup = Duration::from_secs(if cfg!(windows) { 20 } else { 5 });
        let result = invoke(script, startup)?;
        assert_eq!(
            result["args"],
            serde_json::json!(["--model", "fixture", "--run", "--images"])
        );
        assert_eq!(result["isolated"], true);
        for invalid in [
            "socks5://127.0.0.1:3067",
            "http://u:secret@localhost",
            "http://localhost/?secret",
        ] {
            let error = execute(
                script,
                "fixture",
                "private-fixture",
                &["--images"],
                &AtomicBool::new(false),
                Some(invalid),
                Duration::from_secs(2),
            )
            .unwrap_err();
            assert!(error.to_string().contains("HTTP(S) proxy"));
            assert!(!error.to_string().contains("secret"));
        }
        if invoke(
            "console.log(process.allowedNodeEnvironmentFlags.has('--use-env-proxy'))",
            startup,
        )? == true
        {
            let routed = execute(
                "console.log(JSON.stringify([process.env.HTTPS_PROXY,process.execArgv.includes('--use-env-proxy'),process.env.NO_PROXY]))",
                "fixture",
                "private-fixture",
                &[],
                &AtomicBool::new(false),
                Some("http://127.0.0.1:3067"),
                startup,
            )?;
            assert_eq!(
                routed,
                serde_json::json!(["http://127.0.0.1:3067/", true, null])
            );
        }
        let error = invoke("console.log('x'.repeat(9000))", startup).unwrap_err();
        assert!(error.to_string().contains("too large"));
        // EOF and a complete JSON report do not establish successful completion.
        let failed = invoke(
            r#"
                import { writeSync, closeSync } from 'node:fs';
                writeSync(1, '{"ok":true}');
                closeSync(1);
                setTimeout(() => process.exit(7), 150);
            "#,
            startup,
        )
        .unwrap_err();
        assert!(failed.to_string().contains("model evaluation failed"));
        let error = invoke("setInterval(()=>{},1000)", Duration::from_millis(150)).unwrap_err();
        assert!(error.to_string().contains("timed out"));
        Ok(())
    }
}
