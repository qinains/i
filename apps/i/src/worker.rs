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
    pub uncertain: bool,
    pub retry_after: Duration,
}
impl RetryableConnect {
    fn new(kind: &'static str, message: &'static str) -> Self {
        Self {
            kind,
            message,
            refresh: false,
            uncertain: false,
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

#[test]
fn failure_stages_are_consistent_without_granting_retry() {
    use blockers::Kind::*;
    for (phase, kind, stage) in [
        ("authorization", BeforeSubmission, "before_model_submission"),
        (
            "request_preparation",
            BeforeSubmission,
            "before_model_submission",
        ),
        (
            "response_transport",
            SubmissionUnknown,
            "submission_unknown",
        ),
        ("http_rejection", ProviderHttpError, "provider_rejected"),
        (
            "response_body",
            ProviderInvalidResponse,
            "response_incomplete_or_invalid",
        ),
        (
            "response_decode",
            ProviderInvalidResponse,
            "response_incomplete_or_invalid",
        ),
        (
            "response_stream_error",
            ProviderInvalidResponse,
            "response_incomplete_or_invalid",
        ),
    ] {
        let err = anyhow::anyhow!("fixture").context(WorkerDiagnosticPhase(phase));
        assert_eq!(completion_failure_kind(&err, true), kind);
        assert_eq!(completion_failure_kind(&err, false), SubmissionUnknown);
        assert!(!err.is::<RetryableConnect>());
        let mut record = json!({});
        record_failure(&mut record, "stage", &err, true);
        assert_eq!(record["stage"], stage);
    }
}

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

// Diagnostic labels are not evidence that a worker request is safe to replay.
pub(super) fn record_failure(
    record: &mut Value,
    stage_key: &str,
    error: &anyhow::Error,
    managed_chatgpt: bool,
) {
    if diagnostic_phase(error).is_some()
        || error.is::<WorkerExit>()
        || error.is::<ContextRejection>()
        || matches!(
            blockers::terminal(error),
            blockers::Kind::BeforeSubmission
                | blockers::Kind::SubmissionUnknown
                | blockers::Kind::ProviderHttpError
                | blockers::Kind::ProviderInvalidResponse
        )
    {
        record[stage_key] = json!(submission_stage(completion_failure_kind(
            error,
            managed_chatgpt
        )));
    }
    if let Some(failure) = error.downcast_ref::<RetryableConnect>() {
        record["failure_kind"] = json!(failure.kind);
    }
    if let Some(phase) = diagnostic_phase(error) {
        record["diagnostic_phase"] = json!(phase);
    }
    if let Some(exit) = exit_details(error) {
        record["worker_exit"] = exit;
    }
    if (diagnostic_phase(error).is_some() || error.is::<WorkerExit>())
        && let Some(kind) = io_failure_kind(error)
    {
        record["worker_io_kind"] = json!(kind);
    }
}

pub(super) fn diagnostic_phase(error: &anyhow::Error) -> Option<&'static str> {
    if let Some(failure) = error.downcast_ref::<RetryableConnect>() {
        return Some(if failure.uncertain {
            "response_transport"
        } else if failure.kind.starts_with("auth_") {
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
    send: mpsc::Sender<(Value, Instant)>,
    receive: mpsc::Receiver<Result<Value>>,
    serial: u64,
}

type Environment = Vec<(OsString, Option<OsString>)>;

#[derive(PartialEq, Eq)]
struct LaunchKey {
    exec: Value,
    dir: PathBuf,
    managed: Option<String>,
    limit: usize,
    environment: Environment,
}

#[derive(Default)]
pub(super) struct ConnectionWorker {
    idle: Mutex<Option<(LaunchKey, Worker)>>,
}

fn read_reply(
    mut output: impl io::BufRead,
    request: &Value,
    mut progress: impl FnMut(u64),
) -> Result<Value> {
    let mut previous = 0;
    let mut debug_pending = request["debug_body"] == true;
    let mut response_pending = debug_pending && request["debug_response"] == true;
    for _ in 0..=8192 + usize::from(debug_pending) + usize::from(response_pending) {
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
        let reply: Value = serde_json::from_slice(&bytes)
            .context("invalid worker JSON")
            .context(WorkerDiagnosticPhase("worker_protocol"))?;
        if let Some(body) = reply.get("debug_body") {
            if !debug_pending
                || request["event"] != "provider_complete"
                || reply["id"] != request["id"]
                || reply["id"].as_u64().is_none()
                || reply.as_object().is_none_or(|o| o.len() != 2)
            {
                break;
            }
            let Some(raw) = body.as_str() else { break };
            debug_pending = false;
            wire_sample(raw.as_bytes());
            continue;
        }
        if let Some(body) = reply.get("debug_response") {
            if !response_pending
                || debug_pending
                || reply["id"] != request["id"]
                || reply.as_object().is_none_or(|o| o.len() != 3)
            {
                break;
            }
            let Some(status @ 100..=599) = reply["status"].as_u64() else {
                break;
            };
            let Some(raw) = body.as_str() else { break };
            response_pending = false;
            wire_response(status as u16, raw.as_bytes());
            continue;
        }
        if reply.get("writing_chars").is_none() {
            return Ok(reply);
        }
        let count = reply["writing_chars"].as_u64().unwrap_or_default();
        if request["stream_progress"] != true
            || request["event"] != "provider_complete"
            || reply["id"] != request["id"]
            || reply["id"].as_u64().is_none()
            || reply.as_object().is_none_or(|o| o.len() != 2)
            || count <= previous
            || count > 48 * 1024 * 1024
        {
            break;
        }
        previous = count;
        progress(count);
    }
    Err(anyhow::anyhow!("invalid worker progress"))
        .context(WorkerDiagnosticPhase("worker_protocol"))
}

#[test]
fn debug_body_is_negotiated_and_bound_to_one_request() {
    let req = json!({"id":4,"event":"provider_complete","debug_body":true});
    let frame = json!({"id":4,"debug_body":"{}"}).to_string() + "\n";
    let input = format!("{frame}{{\"id\":4,\"data\":42}}\n");
    let response =
        json!({"id":4,"debug_response":"data: test\n\n","status":200}).to_string() + "\n";
    let mut both = req.clone();
    both["debug_response"] = json!(true);
    let exchange = format!("{frame}{response}{{\"id\":4,\"data\":42}}\n");
    assert_eq!(
        read_reply(exchange.as_bytes(), &both, |_| panic!()).unwrap()["data"],
        42
    );
    assert!(read_reply(exchange.as_bytes(), &req, |_| panic!()).is_err());
    assert!(read_reply(format!("{response}{input}").as_bytes(), &both, |_| panic!()).is_err());
    assert_eq!(
        read_reply(input.as_bytes(), &req, |_| panic!()).unwrap()["data"],
        42
    );
    for bad in [
        json!({"id":4,"event":"provider_complete"}),
        json!({"id":3,"event":"provider_complete","debug_body":true}),
    ] {
        assert!(read_reply(input.as_bytes(), &bad, |_| panic!()).is_err());
    }
    assert!(read_reply(format!("{frame}{input}").as_bytes(), &req, |_| panic!()).is_err());
}

#[test]
fn worker_progress_requires_negotiated_matching_monotonic_counts() {
    let req = json!({"id":4,"event":"provider_complete","stream_progress":true});
    let line = "{\"id\":4,\"writing_chars\":15}\n";
    let mut counts = vec![];
    let input = format!("{line}{{\"id\":4,\"data\":42}}\n");
    assert_eq!(
        read_reply(input.as_bytes(), &req, |n| counts.push(n)).unwrap()["data"],
        42
    );
    assert_eq!(counts, [15]);
    for invalid in [
        line.replace(":4", ":5"),
        line.replace(":15", ":0"),
        line.replace(":15", ":999999999"),
        line.replace(":15", ":15,\"data\":42"),
    ] {
        assert!(read_reply(invalid.as_bytes(), &req, |_| panic!()).is_err());
    }
    assert!(read_reply(input.as_bytes(), &json!({"id":4}), |_| panic!()).is_err());
    assert!(read_reply(line.repeat(2).as_bytes(), &req, |_| {}).is_err());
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
        let (send, requests) = mpsc::channel::<(Value, Instant)>();
        let (results, receive) = mpsc::channel();
        let errors = results.clone();
        thread::spawn(move || {
            // Only the lifetime byte count matters. Do not retain plugin logs.
            let result = drain_stderr(error, limit).context(WorkerDiagnosticPhase("worker_stderr"));
            if let Err(error) = result {
                let _ = errors.send(Err(error));
            }
        });
        thread::spawn(move || {
            for (request, deadline) in requests {
                let result = (|| -> Result<Value> {
                    let bytes = encode_request(&request, deadline)
                        .context(WorkerDiagnosticPhase("worker_preflight"))?;
                    input
                        .write_all(&bytes)
                        .context(WorkerDiagnosticPhase("worker_ipc"))?;
                    input
                        .write_all(b"\n")
                        .context(WorkerDiagnosticPhase("worker_ipc"))?;
                    input.flush().context(WorkerDiagnosticPhase("worker_ipc"))?;
                    read_reply(&mut output, &request, |n| {
                        console_frame(&format!(":writing:{n}"))
                    })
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
    #[cfg(test)]
    pub(super) fn call(&mut self, request: Value, timeout: Duration) -> Result<Value> {
        self.call_inner(request, timeout, None)
    }
    pub(super) fn call_inner(
        &mut self,
        mut request: Value,
        timeout: Duration,
        cancelled: Option<&dyn Fn() -> bool>,
    ) -> Result<Value> {
        let deadline = Instant::now() + timeout;
        ensure!(!cancelled.is_some_and(|check| check()), "worker cancelled");
        self.ready(deadline)
            .context(WorkerDiagnosticPhase("worker_preflight"))?;
        self.serial += 1;
        request["id"] = json!(self.serial);
        self.send
            .send((request, deadline))
            .context(WorkerDiagnosticPhase("worker_preflight"))?;
        let mut reply = loop {
            ensure!(!cancelled.is_some_and(|check| check()), "worker cancelled");
            let remaining = deadline
                .checked_duration_since(Instant::now())
                .context("worker timeout")
                .context(WorkerDiagnosticPhase("worker_wait"))?;
            let wait = if cancelled.is_some() {
                remaining.min(Duration::from_millis(50))
            } else {
                remaining
            };
            match self.receive.recv_timeout(wait) {
                Ok(reply) => break reply?,
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(error) => {
                    return Err(error)
                        .context("worker disconnected")
                        .context(WorkerDiagnosticPhase("worker_ipc"));
                }
            }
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
                Some("response_transport_uncertain") => {
                    return Err(RetryableConnect {
                        kind: "response_transport_uncertain",
                        message: "response transport interrupted; request may have been submitted, duplicate model charges possible",
                        refresh: false,
                        uncertain: true,
                        retry_after: Duration::ZERO,
                    }.into());
                }
                Some("auth_refresh_not_applied")
                    if let Some(seconds @ 0..=300) = reply["retry_after_seconds"].as_u64() =>
                {
                    return Err(RetryableConnect {
                        kind: "auth_refresh_not_applied",
                        message: "session refresh temporarily unavailable (no inference submitted)",
                        refresh: true,
                        uncertain: false,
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
            let error = error.context(WorkerDiagnosticPhase(phase));
            if matches!(
                phase,
                "http_rejection" | "response_stream_error" | "response_decode"
            ) && let Some(kind) = reply.get("history_rejection")
                && let Ok(kind) =
                    serde_json::from_value::<i_context_budget::rejection::Rejection>(kind.clone())
            {
                let detail = serde_json::from_value::<i_context_budget::rejection::Detail>(
                    reply["history_detail"].take(),
                )
                .ok()
                .filter(|d| d.kind == kind)
                .unwrap_or_else(|| kind.into());
                return Err(error.context(detail));
            }
            return Err(error);
        }
        if !reply["data"].is_object() {
            return Err(anyhow::anyhow!("worker data must be an object"))
                .context(WorkerDiagnosticPhase("worker_protocol"));
        }
        Ok(reply["data"].take())
    }
    fn ready(&mut self, deadline: Instant) -> Result<()> {
        ensure!(
            Instant::now() < deadline,
            "worker timeout; request not sent"
        );
        ensure!(
            self.child.try_wait()?.is_none(),
            "worker exited; request not sent"
        );
        match self.receive.try_recv() {
            Err(mpsc::TryRecvError::Empty) => Ok(()),
            Err(mpsc::TryRecvError::Disconnected) => bail!("worker disconnected; request not sent"),
            Ok(Err(error)) => Err(error),
            Ok(Ok(_)) => bail!("unsolicited worker output; request not sent"),
        }
    }
    pub(super) async fn complete(
        exec: Value,
        dir: PathBuf,
        limit: usize,
        managed: Option<String>,
        reuse: Option<Arc<ConnectionWorker>>,
        request: Value,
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
            let command = Worker::command(&exec, &dir, managed.as_deref())
                .context(WorkerDiagnosticPhase("worker_preflight"))?;
            // A /proxy change applies to the next request, even inside a multi-step task.
            let key = reuse.as_ref().map(|_| {
                let mut environment: Environment = command
                    .get_envs()
                    .map(|(key, value)| (key.to_owned(), value.map(OsString::from)))
                    .collect();
                environment.sort_unstable();
                LaunchKey {
                    exec,
                    dir,
                    managed,
                    limit,
                    environment,
                }
            });
            let idle = reuse
                .as_ref()
                .and_then(|reuse| reuse.idle.lock().unwrap().take());
            let mut worker = match idle {
                Some((previous, mut worker)) if key.as_ref() == Some(&previous) => {
                    if worker
                        .child
                        .try_wait()
                        .context(WorkerDiagnosticPhase("worker_preflight"))?
                        .is_none()
                    {
                        worker
                    } else {
                        Worker::launch(command, limit)?
                    }
                }
                _ => Worker::launch(command, limit)?,
            };
            let mut result = worker.call_inner(
                request,
                Duration::from_secs(1800),
                Some(&|| worker_cancel.load(Ordering::Acquire)),
            );
            if result.is_err()
                && let Ok(Some(status)) = worker.child.try_wait()
            {
                result = result.context(WorkerExit(status));
            }
            if result.is_ok()
                && !worker_cancel.load(Ordering::Acquire)
                && let (Some(reuse), Some(key)) = (reuse, key)
            {
                // Reap a displaced process outside the pool lock.
                let displaced = reuse.idle.lock().unwrap().replace((key, worker));
                drop(displaced);
            }
            result
        })
        .await?
    }
}
fn drain_stderr(error: impl Read, limit: usize) -> Result<()> {
    let mut reader = error.take((limit as u64).saturating_add(1));
    let bytes = io::copy(&mut reader, &mut io::sink())?;
    ensure!(bytes <= limit as u64, "worker stderr limit exceeded");
    Ok(())
}

fn encode_request(request: &Value, deadline: Instant) -> Result<Vec<u8>> {
    let bytes = serde_json::to_vec(request)?;
    ensure!(bytes.len() < 48 * 1024 * 1024, "worker input limit");
    // Serialization and queueing are part of the deadline. Once write_all
    // starts even a broken pipe is not proof that no bytes were delivered.
    ensure!(
        Instant::now() < deadline,
        "worker timeout; request not sent"
    );
    Ok(bytes)
}

impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
