use super::*;
use std::{
    ffi::OsString,
    sync::atomic::{AtomicBool, Ordering},
};
#[derive(Debug)]
pub(super) struct RetryableConnect {
    message: &'static str,
    pub kind: &'static str,
    pub refresh: bool,
    pub retry_after: Duration,
}
impl RetryableConnect {
    fn new(kind: &'static str, message: &'static str) -> Self {
        Self {
            kind,
            message,
            refresh: false,
            retry_after: Duration::ZERO,
        }
    }
}
impl std::fmt::Display for RetryableConnect {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message)
    }
}
impl std::error::Error for RetryableConnect {}

#[derive(Debug)]
struct WorkerDiagnosticPhase(&'static str);

#[derive(Debug)]
struct WorkerExit(ExitStatus);

impl std::fmt::Display for WorkerExit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "worker process exited ({})", self.0)
    }
}

pub(super) fn exit_details(error: &anyhow::Error) -> Option<Value> {
    let status = error.downcast_ref::<WorkerExit>()?.0;
    #[cfg(unix)]
    let signal = std::os::unix::process::ExitStatusExt::signal(&status);
    #[cfg(not(unix))]
    let signal: Option<i32> = None;
    Some(json!({"code":status.code(),"signal":signal}))
}

pub(super) fn io_failure_kind(error: &anyhow::Error) -> Option<&'static str> {
    let kind = error
        .chain()
        .find_map(|cause| cause.downcast_ref::<io::Error>())?
        .kind();
    Some(match kind {
        io::ErrorKind::BrokenPipe => "broken_pipe",
        io::ErrorKind::ConnectionReset => "connection_reset",
        io::ErrorKind::ConnectionAborted => "connection_aborted",
        io::ErrorKind::ConnectionRefused => "connection_refused",
        io::ErrorKind::PermissionDenied => "permission_denied",
        io::ErrorKind::NotFound => "not_found",
        io::ErrorKind::UnexpectedEof => "unexpected_eof",
        io::ErrorKind::TimedOut => "timeout",
        _ => return None,
    })
}

impl std::fmt::Display for WorkerDiagnosticPhase {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "worker diagnostic phase: {}", self.0)
    }
}

pub(super) fn diagnostic_phase(error: &anyhow::Error) -> Option<&'static str> {
    if let Some(failure) = error.downcast_ref::<RetryableConnect>() {
        return Some(if failure.kind.starts_with("auth_") {
            "authorization"
        } else {
            "connector"
        });
    }
    Some(error.downcast_ref::<WorkerDiagnosticPhase>()?.0)
}

#[derive(Debug)]
pub(super) struct ContextRejection;
impl std::fmt::Display for ContextRejection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("provider rejected the input context")
    }
}
impl std::error::Error for ContextRejection {}

pub(super) struct Worker {
    snapshot: Option<share_sandbox::Snapshot>,
    child: GroupChild,
    send: mpsc::Sender<Value>,
    receive: mpsc::Receiver<Result<Value>>,
    serial: u64,
}

type Environment = Vec<(OsString, Option<OsString>)>;

#[derive(Default)]
pub(super) struct ConnectionWorker {
    idle: Mutex<Option<(Environment, Worker)>>,
}

impl Worker {
    pub(super) fn isolated_tool(exec: &Value, dir: &Path, limit: usize) -> Result<Self> {
        let argv: Vec<String> = serde_json::from_value(exec.clone())?;
        let (cmd, snapshot) = share_sandbox::tool(dir, &argv)?;
        let mut worker = Self::launch(cmd, limit)?;
        worker.snapshot = Some(snapshot);
        Ok(worker)
    }
    pub(super) fn start(exec: &Value, dir: &Path, limit: usize) -> Result<Self> {
        Self::launch(Self::command(exec, dir, None)?, limit)
    }
    fn command(exec: &Value, dir: &Path, managed: Option<&str>) -> Result<Command> {
        let argv: Vec<String> =
            serde_json::from_value(exec.clone()).context("exec must be string array")?;
        let program = argv.first().context("empty exec")?;
        let program = if Path::new(program).components().count() > 1 {
            dir.join(program)
        } else {
            program.into()
        };
        let mut command = Command::new(program);
        command
            .args(&argv[1..])
            .current_dir(dir)
            .env_clear()
            .env("PATH", env::var_os("PATH").unwrap_or_default())
            .env("PYTHONUTF8", "1")
            .envs(
                "SystemRoot TEMP TMP HOME USERPROFILE I_CONFIG_DIR I_DATA_DIR I_CACHE_DIR I_RUNTIME_DIR"
                    .split_whitespace()
                    .filter_map(|key| env::var_os(key).map(|value| (key, value))),
            )
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(id) = managed {
            i_services::apply_connection_proxy(&mut command, id)?;
        }
        Ok(command)
    }
    fn launch(mut command: Command, limit: usize) -> Result<Self> {
        let mut child = command
            .group_spawn()
            .context(WorkerDiagnosticPhase("worker_start"))?;
        let mut input = child.inner().stdin.take().context("missing stdin")?;
        let mut output = io::BufReader::new(child.inner().stdout.take().context("missing stdout")?);
        let error = child.inner().stderr.take().context("missing stderr")?;
        let (send, requests) = mpsc::channel::<Value>();
        let (results, receive) = mpsc::channel();
        let errors = results.clone();
        thread::spawn(move || {
            let mut bytes = Vec::new();
            let result = error
                .take(limit as u64 + 1)
                .read_to_end(&mut bytes)
                .context(WorkerDiagnosticPhase("worker_stderr"));
            if let Err(error) = result {
                let _ = errors.send(Err(error));
            } else if bytes.len() > limit {
                let _ = errors.send(
                    Err(anyhow::anyhow!("worker stderr limit exceeded"))
                        .context(WorkerDiagnosticPhase("worker_stderr")),
                );
            }
        });
        thread::spawn(move || {
            for request in requests {
                let result = (|| -> Result<Value> {
                    let bytes = serde_json::to_vec(&request)?;
                    ensure!(bytes.len() < 48 * 1024 * 1024, "worker input limit");
                    input
                        .write_all(&bytes)
                        .context(WorkerDiagnosticPhase("worker_ipc"))?;
                    input
                        .write_all(b"\n")
                        .context(WorkerDiagnosticPhase("worker_ipc"))?;
                    input.flush().context(WorkerDiagnosticPhase("worker_ipc"))?;
                    let mut bytes = Vec::new();
                    output
                        .by_ref()
                        .take(48 * 1024 * 1024 + 1)
                        .read_until(b'\n', &mut bytes)
                        .context(WorkerDiagnosticPhase("worker_ipc"))?;
                    if bytes.is_empty() {
                        return Err(io::Error::new(
                            io::ErrorKind::UnexpectedEof,
                            "worker stdout closed",
                        ))
                        .context(WorkerDiagnosticPhase("worker_ipc"));
                    }
                    if bytes.len() > 48 * 1024 * 1024 || bytes.last() != Some(&b'\n') {
                        return Err(anyhow::anyhow!("invalid worker frame"))
                            .context(WorkerDiagnosticPhase("worker_protocol"));
                    }
                    serde_json::from_slice(&bytes)
                        .context("invalid worker JSON")
                        .context(WorkerDiagnosticPhase("worker_protocol"))
                })();
                if results.send(result).is_err() {
                    break;
                }
            }
        });
        Ok(Self {
            snapshot: None,
            child,
            send,
            receive,
            serial: 0,
        })
    }
    pub(super) fn call(&mut self, mut request: Value, timeout: Duration) -> Result<Value> {
        self.call_inner(&mut request, timeout, None)
    }
    fn call_inner(
        &mut self,
        request: &mut Value,
        timeout: Duration,
        cancelled: Option<&AtomicBool>,
    ) -> Result<Value> {
        ensure!(
            self.child.try_wait()?.is_none(),
            "worker exited; request not sent"
        );
        ensure!(
            self.receive.try_recv().is_err(),
            "unsolicited worker output/error"
        );
        ensure!(
            !cancelled.is_some_and(|flag| flag.load(Ordering::Acquire)),
            "worker cancelled"
        );
        self.serial += 1;
        request["id"] = json!(self.serial);
        self.send
            .send(request.take())
            .context(WorkerDiagnosticPhase("worker_ipc"))?;
        let mut reply = if let Some(flag) = cancelled {
            let start = Instant::now();
            loop {
                ensure!(!flag.load(Ordering::Acquire), "worker cancelled");
                let remaining = timeout
                    .checked_sub(start.elapsed())
                    .context("worker timeout")
                    .context(WorkerDiagnosticPhase("worker_wait"))?;
                match self
                    .receive
                    .recv_timeout(remaining.min(Duration::from_millis(50)))
                {
                    Ok(reply) => break reply?,
                    Err(mpsc::RecvTimeoutError::Timeout) => continue,
                    Err(error) => {
                        return Err(error)
                            .context("worker disconnected")
                            .context(WorkerDiagnosticPhase("worker_ipc"));
                    }
                }
            }
        } else {
            self.receive
                .recv_timeout(timeout)
                .context("worker timeout/disconnected")??
        };
        if reply["id"] != self.serial {
            return Err(anyhow::anyhow!("worker response ID mismatch"))
                .context(WorkerDiagnosticPhase("worker_protocol"));
        }
        if reply.get("error").is_some() {
            match reply["error_kind"].as_str() {
                Some("connect_timeout") => {
                    return Err(
                        RetryableConnect::new("connect_timeout", "connection timeout").into(),
                    );
                }
                Some("connect_interrupted") => {
                    return Err(RetryableConnect::new(
                        "connect_interrupted",
                        "connection interrupted during TLS/proxy setup",
                    )
                    .into());
                }
                Some("connect_unreachable") => {
                    return Err(RetryableConnect::new(
                        "connect_unreachable",
                        "proxy or remote host unreachable",
                    )
                    .into());
                }
                Some("auth_signing_keys_unavailable") => {
                    return Err(RetryableConnect::new(
                        "auth_signing_keys_unavailable",
                        "signing keys temporarily unavailable (before token refresh)",
                    )
                    .into());
                }
                Some("auth_refresh_not_applied")
                    if let Some(seconds @ 0..=300) = reply["retry_after_seconds"].as_u64() =>
                {
                    return Err(RetryableConnect {
                        kind: "auth_refresh_not_applied",
                        message: "session refresh temporarily unavailable (no inference submitted)",
                        refresh: true,
                        retry_after: Duration::from_secs(seconds),
                    }
                    .into());
                }
                _ => {}
            }
        }
        if reply.get("error").is_some() {
            let error = anyhow::anyhow!("worker: {}", clip(&reply["error"].to_string(), 1000));
            // Diagnostic phases are display data, never replay eligibility.
            let phase = match reply["diagnostic_phase"].as_str() {
                Some("connector") => "connector",
                Some("authorization") => "authorization",
                Some("request_preparation") => "request_preparation",
                Some("response_transport") => "response_transport",
                Some("http_rejection") => "http_rejection",
                Some("context_rejection") => "context_rejection",
                Some("response_body") => "response_body",
                Some("response_decode")
                    if reply["error"].as_str().is_some_and(|text| {
                        text.starts_with("ChatGPT response decoding failed (")
                            && text.contains("): ChatGPT stream event=")
                            && text.ends_with("pending tools were not executed")
                    }) =>
                {
                    // Legacy ChatGPT helpers wrapped declared SSE errors as decoding failures.
                    "response_stream_error"
                }
                Some("response_decode") => "response_decode",
                Some("response_stream_error") => "response_stream_error",
                _ => return Err(error),
            };
            if phase == "context_rejection" && reply["error_kind"] == "context_length_exceeded" {
                return Err(error
                    .context(WorkerDiagnosticPhase(phase))
                    .context(ContextRejection));
            }
            return Err(error.context(WorkerDiagnosticPhase(phase)));
        }
        if !reply["data"].is_object() {
            return Err(anyhow::anyhow!("worker data must be an object"))
                .context(WorkerDiagnosticPhase("worker_protocol"));
        }
        Ok(reply["data"].take())
    }
    pub(super) async fn complete(
        exec: Value,
        dir: PathBuf,
        limit: usize,
        managed: Option<String>,
        reuse: Option<Arc<ConnectionWorker>>,
        mut request: Value,
    ) -> Result<Value> {
        struct CancelOnDrop(Arc<AtomicBool>);
        impl Drop for CancelOnDrop {
            fn drop(&mut self) {
                self.0.store(true, Ordering::Release);
            }
        }
        let cancel = CancelOnDrop(Arc::new(AtomicBool::new(false)));
        let worker_cancel = Arc::clone(&cancel.0);
        tokio::task::spawn_blocking(move || {
            ensure!(!worker_cancel.load(Ordering::Acquire), "worker cancelled");
            let command = Worker::command(&exec, &dir, managed.as_deref())?;
            // A /proxy change applies to the next request, even inside a multi-step task.
            let environment = reuse.as_ref().map(|_| {
                let mut environment: Environment = command
                    .get_envs()
                    .map(|(key, value)| (key.to_owned(), value.map(OsString::from)))
                    .collect();
                environment.sort_unstable();
                environment
            });
            let idle = reuse
                .as_ref()
                .and_then(|reuse| reuse.idle.lock().unwrap().take());
            let mut worker = match idle {
                Some((previous, mut worker)) if environment.as_ref() == Some(&previous) => {
                    if worker.child.try_wait()?.is_none() {
                        worker
                    } else {
                        Worker::launch(command, limit)?
                    }
                }
                _ => Worker::launch(command, limit)?,
            };
            let mut result = worker.call_inner(
                &mut request,
                Duration::from_secs(1800),
                Some(&worker_cancel),
            );
            if result.is_err()
                && let Ok(Some(status)) = worker.child.try_wait()
            {
                result = result.context(WorkerExit(status));
            }
            if result.is_ok()
                && !worker_cancel.load(Ordering::Acquire)
                && let (Some(reuse), Some(environment)) = (reuse, environment)
            {
                *reuse.idle.lock().unwrap() = Some((environment, worker));
            }
            result
        })
        .await?
    }
}
impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
