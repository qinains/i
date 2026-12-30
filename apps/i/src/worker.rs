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
    pub fn provider_refusal(&self) -> bool {
        matches!(
            self.kind,
            "subscription_sharing_user_unavailable" | "rate_limit_exceeded"
        )
    }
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

// The caller must also match a retryable code. Older helpers omitted the
// phase for connection, authorization and pre-header transport errors only.
// A contradictory phase or a mixed result is never permission to replay.
fn retry_frame(reply: &Value, phase: &str) -> bool {
    let Some(fields) = reply.as_object() else {
        return false;
    };
    if !reply["id"].is_u64() || !reply["error"].is_string() {
        return false;
    }
    match fields.get("diagnostic_phase") {
        Some(actual) if actual == phase => {}
        None if matches!(phase, "connector" | "authorization" | "response_transport") => {}
        _ => return false,
    }
    fields.keys().all(|key| match key.as_str() {
        "id" | "error" | "error_kind" | "diagnostic_phase" => true,
        "retry_after_seconds" => {
            phase == "http_rejection" || reply["error_kind"] == "auth_refresh_not_applied"
        }
        _ => false,
    })
}

// Only display fixed guidance for an unambiguous error. A hint is never a
// retry capability, a provider-supplied command or a history repair signal.
fn recovery_advice(reply: &Value, phase: &str) -> Option<String> {
    let hint = reply.get("recovery_hint")?.as_str()?;
    if reply.as_object()?.len() != 4
        || !reply["id"].is_u64()
        || !reply["error"].is_string()
        || reply["diagnostic_phase"] != phase
    {
        return None;
    }
    let zh = prefers_chinese();
    let reason = match (phase, hint) {
        ("http_rejection", "astra_persistent") => return Some(if zh {
            "当前连接可能不支持持续推理或托管时钟。可用 /model gpt-6.3-astra auto 退出持续推理，再用 /model status 确认。未自动切换或重发。"
        } else {
            "This connection may not support persistent reasoning or hosted clock. Use /model gpt-6.3-astra auto to exit persistent mode, then /model status to verify. No automatic switch or replay."
        }.to_owned()),
        ("response_body", "tool_stream_interrupted") => if zh {
            "收到工具调用后响应流中断，未收到完成事件。"
        } else {
            "The stream stopped after a tool call without a completion event. "
        },
        ("response_body", "tool_stream_partial_frame") => if zh {
            "收到工具调用后响应流中断，末尾有未收完整的事件，无法确认回复已完成。"
        } else {
            "The stream stopped after a tool call with an incomplete trailing event. Completion could not be verified. "
        },
        ("response_body", "tool_stream_after_completion") => if zh {
            "已收到完成事件，但随后读取响应体失败，无法确认整批工具调用。"
        } else {
            "A completion event was received, but the HTTP body then failed. The tool batch could not be verified. "
        },
        _ => return None,
    };
    // The console handles :invalid-response and adds the billing warning
    // and /recover. Standalone commands have no parent to do that.
    let console =
        env::var_os("I_APPROVAL_TOKEN").is_some() && env::var_os("I_CONSOLE_CANCEL_FILE").is_some();
    let advice = match (zh, console) {
        (true, true) => {
            "本次待处理的工具未执行，原因尚不确定。可查看 /events network 和 /history。"
        }
        (true, false) => {
            "本次待处理的工具未执行，原因尚不确定。请求可能已计费，请先核对厂商用量和已有修改，再查看 /events network、/history 和 /recover。"
        }
        (false, true) => {
            "Pending tools were not executed. The cause is unknown. See /events network and /history."
        }
        (false, false) => {
            "Pending tools were not executed. The cause is unknown. The request may have been billed. Check provider usage and existing changes, then /events network, /history and /recover."
        }
    };
    Some(format!("{reason}{advice}"))
}

fn interrupted_response(reply: &Value) -> Option<anyhow::Error> {
    // Only a typed, error-only interruption can enter the host's separately
    // budgeted uncertain-retry path. Old hosts ignore the new body code.
    let body = match reply["error_kind"].as_str()? {
        "response_transport_uncertain" if retry_frame(reply, "response_transport") => false,
        "response_body_interrupted" | "function_arguments_interrupted"
            if retry_frame(reply, "response_body") =>
        {
            true
        }
        _ => return None,
    };
    let arguments = reply["error_kind"] == "function_arguments_interrupted";
    let mut failure = RetryableConnect::new(
        if arguments {
            "function_arguments_interrupted"
        } else {
            "response_transport_uncertain"
        },
        if arguments {
            "tool arguments interrupted; partial call discarded, duplicate model charges possible"
        } else if body {
            "response body interrupted; request may have been billed, duplicate model charges possible"
        } else {
            "response transport interrupted; request may have been submitted, duplicate model charges possible"
        },
    );
    failure.uncertain = true;
    let mut error = anyhow::Error::new(failure);
    if arguments {
        error = error.context(format!(
            "worker: {}",
            clip(&reply["error"].to_string(), 1000)
        ));
    }
    Some(if body {
        error.context(WorkerDiagnosticPhase("response_body"))
    } else {
        error
    })
}

#[test]
fn mixed_recovery_hints_cannot_grant_retry_or_suggest_a_model_change() {
    let mut frame = json!({"id":1,"error":"fixture","diagnostic_phase":"http_rejection",
        "recovery_hint":"astra_persistent"});
    for key in [
        "result",
        "history_rejection",
        "error_kind",
        "retry_after_seconds",
    ] {
        let mut mixed = frame.clone();
        mixed[key] = json!("connect_timeout");
        assert_eq!(recovery_advice(&mixed, "http_rejection"), None);
        assert!(!retry_frame(&mixed, "http_rejection"));
    }
    frame["diagnostic_phase"] = json!("response_body");
    assert_eq!(recovery_advice(&frame, "http_rejection"), None);
    let mut mixed = frame.clone();
    mixed["recovery_hint"] = json!("tool_stream_partial_frame");
    mixed["error_kind"] = json!("function_arguments_interrupted");
    assert_eq!(recovery_advice(&mixed, "response_body"), None);
    assert!(interrupted_response(&mixed).is_none());
    frame["diagnostic_phase"] = json!("http_rejection");
    frame["error"] = Value::Null;
    assert_eq!(recovery_advice(&frame, "http_rejection"), None);
    frame["error"] = json!("fixture");
    frame["id"] = Value::Null;
    assert_eq!(recovery_advice(&frame, "http_rejection"), None);
}

#[test]
fn body_interruption_preserves_phase_and_never_grants_a_safe_retry() {
    let frame = json!({"id":1,"error":"fixture","diagnostic_phase":"response_body",
        "error_kind":"response_body_interrupted"});
    let failure = interrupted_response(&frame).unwrap();
    let connect = failure.downcast_ref::<RetryableConnect>().unwrap();
    assert!(connect.uncertain && !connect.refresh && !connect.provider_refusal());
    assert_eq!(diagnostic_phase(&failure), Some("response_body"));
    assert_eq!(
        completion_failure_kind(&failure, true),
        blockers::Kind::SubmissionUnknown
    );
    let legacy = interrupted_response(&json!({"id":1,"error":"fixture",
        "error_kind":"response_transport_uncertain"}))
    .unwrap();
    assert_eq!(diagnostic_phase(&legacy), Some("response_transport"));
    assert!(legacy.downcast_ref::<RetryableConnect>().unwrap().uncertain);
    for (key, value) in [
        ("diagnostic_phase", json!("response_stream_error")),
        ("error_kind", Value::Null),
        ("error", json!({})),
        ("data", json!({})),
        ("history_rejection", json!("transcript")),
        ("retry_after_seconds", json!(1)),
    ] {
        let mut invalid = frame.clone();
        invalid[key] = value;
        assert!(interrupted_response(&invalid).is_none());
    }
}

#[test]
fn retry_frame_requires_a_numeric_id_and_an_unambiguous_failure() {
    let legacy = json!({"id":1,"error_kind":"connect_unreachable","error":"fixture"});
    assert!(retry_frame(&legacy, "connector"));
    assert!(!retry_frame(&json!([&legacy]), "connector"));
    for id in [Value::Null, json!(-1), json!("1")] {
        let mut frame = legacy.clone();
        frame["id"] = id;
        assert!(!retry_frame(&frame, "connector"));
    }
    let mut rejected = json!({"id":1,"error_kind":"rate_limit_exceeded","error":"fixture",
        "retry_after_seconds":5});
    assert!(!retry_frame(&rejected, "http_rejection"));
    rejected["diagnostic_phase"] = json!("http_rejection");
    assert!(retry_frame(&rejected, "http_rejection"));
    rejected["data"] = json!({"text":"partial"});
    assert!(!retry_frame(&rejected, "http_rejection"));
}

#[test]
fn ambiguous_transport_error_does_not_grant_an_uncertain_retry() {
    let mut frame = json!({"id":2,"error":"fixture","error_kind":"response_transport_uncertain",
        "diagnostic_phase":"response_transport"});
    assert!(interrupted_response(&frame).is_some());
    for (key, extra) in [
        ("diagnostic_phase", json!("http_rejection")),
        ("diagnostic_phase", Value::Null),
        ("history_rejection", json!("transcript")),
        ("retry_after_seconds", json!(0)),
        ("data", json!({})),
        ("error", json!(false)),
    ] {
        let mut invalid = frame.clone();
        invalid[key] = extra;
        assert!(interrupted_response(&invalid).is_none(), "{key}");
    }
    frame.as_object_mut().unwrap().remove("id");
    assert!(interrupted_response(&frame).is_none());
}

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
    if let Some(phase) = error.downcast_ref::<WorkerDiagnosticPhase>() {
        return Some(phase.0);
    }
    if let Some(failure) = error.downcast_ref::<RetryableConnect>() {
        return Some(if failure.provider_refusal() {
            "http_rejection"
        } else if failure.uncertain {
            "response_transport"
        } else if failure.kind.starts_with("auth_") {
            "authorization"
        } else {
            "connector"
        });
    }
    None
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
fn malformed_inspection_frames_cannot_complete_a_request_or_authorize_replay() {
    let req = json!({"id":9,"event":"provider_complete","debug_body":true,
                     "debug_response":true,"stream_progress":true});
    let body = json!({"id":9,"debug_body":"{}"});
    let progress = json!({"id":9,"writing_chars":12});
    let response = json!({"id":9,"debug_response":"fixture","status":200});
    let reject = |req: &Value, frames: &[Value]| {
        let mut wire = Vec::new();
        for frame in frames {
            writeln!(wire, "{frame}").unwrap();
        }
        // A subsequent valid-looking completion must never mask a protocol error.
        let success = b"{\"id\":9,\"data\":42}\n";
        wire.extend_from_slice(success);
        let mut remaining = wire.as_slice();
        let err = read_reply(&mut remaining, req, |_| panic!("invalid progress")).unwrap_err();
        assert_eq!(remaining, success);
        assert!(!err.is::<RetryableConnect>());
        let mut record = json!({});
        record_failure(&mut record, "stage", &err, true);
        assert_eq!(
            record,
            json!({"stage":"submission_unknown","diagnostic_phase":"worker_protocol"})
        );
    };
    for key in ["debug_body", "writing_chars"] {
        let mut other = req.clone();
        other["event"] = json!("inspect");
        let frame = if key == "debug_body" {
            &body
        } else {
            &progress
        };
        reject(&other, std::slice::from_ref(frame));
        let mut bad = req.clone();
        bad["id"] = json!("9");
        let mut mismatched = frame.clone();
        mismatched["id"] = bad["id"].clone();
        reject(&bad, &[mismatched]);
    }
    reject(&req, &[json!({"id":9,"debug_body":false})]);
    reject(&req, &[json!({"id":9,"debug_body":"{}","data":42})]);
    for invalid in [
        json!({"id":8,"debug_response":"fixture","status":200}),
        json!({"id":9,"debug_response":"fixture","status":200,"data":42}),
        json!({"id":9,"debug_response":null,"status":200}),
        json!({"id":9,"debug_response":"fixture","status":99}),
        json!({"id":9,"debug_response":"fixture","status":600}),
    ] {
        reject(&req, &[body.clone(), invalid]);
    }
    reject(&req, &[body, response.clone(), response]);
}

#[test]
fn interrupted_worker_after_progress_keeps_only_confirmed_counts() {
    let req = json!({"id":4,"event":"provider_complete","stream_progress":true});
    for (suffix, phase) in [
        ("", "worker_ipc"),
        ("{\"id\":4,\"data\":42}", "worker_protocol"),
        ("{\"id\":4,\"data\":\n", "worker_protocol"),
        ("{\"id\":4,\"writing_chars\":13}\n", "worker_protocol"),
    ] {
        let input = format!("{{\"id\":4,\"writing_chars\":14}}\n{suffix}");
        let mut counts = vec![];
        let error = read_reply(input.as_bytes(), &req, |n| counts.push(n)).unwrap_err();
        assert_eq!(counts, [14]);
        assert_eq!(diagnostic_phase(&error), Some(phase));
        assert_eq!(
            io_failure_kind(&error),
            suffix.is_empty().then_some("unexpected_eof")
        );
        assert_eq!(
            completion_failure_kind(&error, true),
            blockers::Kind::SubmissionUnknown
        );
        assert!(!error.is::<RetryableConnect>());
    }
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

#[cfg(all(test, unix))]
async fn fixture_operation(dir: &Path, pool: &Arc<ConnectionWorker>, op: &str) -> Result<Value> {
    let script = r#"import fcntl, json, os, sys, time
lease = open('lease', 'a')
fcntl.flock(lease, fcntl.LOCK_EX | fcntl.LOCK_NB)
for line in sys.stdin:
    request = json.loads(line)
    op, serial = request['op'], request['id']
    with open('effects', 'a') as log:
        print(serial, op, file=log)
    if op == 'exit':
        # Keep stdout open until the worker has exited, not just closed its pipes.
        parent = os.getpid()
        if os.fork():
            os._exit(23)
        for _ in range(500):
            if os.getppid() != parent:
                break
            time.sleep(0.005)
        os._exit(0)
    if op == 'eof':
        os.close(1)
        sys.stdin.read()
        os._exit(0)
    print(json.dumps({'id':serial + int(op == 'wrong-id'), 'data':{'serial':serial}}), flush=True)
"#;
    tokio::time::timeout(
        Duration::from_secs(5),
        Worker::complete(
            json!(["python3", "-I", "-S", "-c", script]),
            dir.into(),
            24000,
            None,
            Some(pool.clone()),
            json!({"event":"provider_complete","op":op}),
        ),
    )
    .await?
}

#[cfg(unix)]
#[test]
fn closed_reply_channel_stops_the_worker_before_another_dispatch() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let script = r#"import json, sys
for line in sys.stdin:
    req = json.loads(line)
    with open('effects', 'a') as log:
        print(req['id'], file=log)
    print(json.dumps({'id':req['id'], 'data':'late reply'}), flush=True)
"#;
    let mut worker = Worker::start(
        &json!(["python3", "-I", "-S", "-c", script]),
        dir.path(),
        24000,
    )?;
    // Close the real reply channel while keeping the sender and process alive.
    // If the bridge waits for another request instead of stopping, stdin never closes.
    worker.receive = mpsc::channel().1;
    let deadline = Instant::now() + Duration::from_secs(5);
    worker.send.send((json!({"id":1}), deadline))?;
    let status = loop {
        if let Some(status) = worker.child.try_wait()? {
            break status;
        }
        ensure!(Instant::now() < deadline, "worker did not receive EOF");
        thread::sleep(Duration::from_millis(5));
    };
    assert!(status.success());
    assert!(worker.send.send((json!({"id":2}), deadline)).is_err());
    assert_eq!(fs::read_to_string(dir.path().join("effects"))?, "1\n");
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn worker_exit_after_dispatch_preserves_diagnostics_without_replay() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let pool = Arc::new(ConnectionWorker::default());
    let call = |op: &'static str| fixture_operation(dir.path(), &pool, op);
    let error = call("exit").await.unwrap_err();
    assert!(!error.is::<RetryableConnect>());
    let mut report = json!({});
    record_failure(&mut report, "stage", &error, true);
    assert_eq!(
        report,
        json!({
            "stage":"submission_unknown", "diagnostic_phase":"worker_ipc",
            "worker_io_kind":"unexpected_eof", "worker_exit":{"code":23,"signal":null}
        })
    );
    assert!(pool.idle.lock().unwrap().is_none());
    assert_eq!(call("next").await?["serial"], 1);
    assert_eq!(
        fs::read_to_string(dir.path().join("effects"))?,
        "1 exit\n1 next\n"
    );
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn invalid_reply_or_eof_releases_the_live_worker_before_returning() -> Result<()> {
    for (op, phase) in [("wrong-id", "worker_protocol"), ("eof", "worker_ipc")] {
        let dir = tempfile::tempdir()?;
        let pool = Arc::new(ConnectionWorker::default());
        let call = |op: &'static str| fixture_operation(dir.path(), &pool, op);
        assert_eq!(call("warm").await?["serial"], 1);
        let lease = fs::File::open(dir.path().join("lease"))?;
        assert!(matches!(
            lease.try_lock(),
            Err(fs::TryLockError::WouldBlock)
        ));
        let error = call(op).await.unwrap_err();
        assert_eq!(diagnostic_phase(&error), Some(phase));
        assert_eq!(
            completion_failure_kind(&error, true),
            blockers::Kind::SubmissionUnknown
        );
        assert!(!error.is::<RetryableConnect>() && exit_details(&error).is_none());
        assert!(pool.idle.lock().unwrap().is_none());
        lease.try_lock()?;
        lease.unlock()?;
        assert_eq!(call("next").await?["serial"], 1);
        assert_eq!(
            fs::read_to_string(dir.path().join("effects"))?,
            format!("1 warm\n2 {op}\n1 next\n")
        );
    }
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn dead_idle_worker_is_replaced_before_the_next_dispatch() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let pool = Arc::new(ConnectionWorker::default());
    let call = |op: &'static str| fixture_operation(dir.path(), &pool, op);
    assert_eq!(call("warm").await?["serial"], 1);
    {
        let mut idle = pool.idle.lock().unwrap();
        let child = &mut idle.as_mut().unwrap().1.child;
        child.kill()?;
        child.wait()?;
    }
    assert_eq!(call("next").await?["serial"], 1);
    assert_eq!(
        fs::read_to_string(dir.path().join("effects"))?,
        "1 warm\n1 next\n"
    );
    Ok(())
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
            if let Some(error) = interrupted_response(&reply) {
                return Err(error);
            }
            match reply["error_kind"].as_str() {
                Some("connect_timeout") if retry_frame(&reply, "connector") => {
                    return Err(
                        RetryableConnect::new("connect_timeout", "connection timeout").into(),
                    );
                }
                Some("connect_interrupted") if retry_frame(&reply, "connector") => {
                    return Err(RetryableConnect::new(
                        "connect_interrupted",
                        "connection interrupted during TLS/proxy setup",
                    )
                    .into());
                }
                Some("connect_unreachable") if retry_frame(&reply, "connector") => {
                    return Err(RetryableConnect::new(
                        "connect_unreachable",
                        "proxy or remote host unreachable",
                    )
                    .into());
                }
                Some("auth_signing_keys_unavailable") if retry_frame(&reply, "authorization") => {
                    return Err(RetryableConnect::new(
                        "auth_signing_keys_unavailable",
                        "signing keys temporarily unavailable (before token refresh)",
                    )
                    .into());
                }
                Some(code @ ("subscription_sharing_user_unavailable" | "rate_limit_exceeded"))
                    if retry_frame(&reply, "http_rejection")
                        && let Some(seconds @ 0..=300) = reply["retry_after_seconds"].as_u64() =>
                {
                    let mut failure = if code == "rate_limit_exceeded" {
                        RetryableConnect::new(
                            "rate_limit_exceeded",
                            "HTTP 429: rate limit exceeded",
                        )
                    } else {
                        RetryableConnect::new(
                            "subscription_sharing_user_unavailable",
                            "HTTP 503: subscription_sharing_user_unavailable; credentials preserved",
                        )
                    };
                    failure.retry_after = Duration::from_secs(seconds);
                    return Err(failure.into());
                }
                Some("auth_refresh_not_applied")
                    if retry_frame(&reply, "authorization")
                        && let Some(seconds @ 0..=300) = reply["retry_after_seconds"].as_u64() =>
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
            // A phase alone can describe the failure but cannot grant a retry.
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
            if let Some(advice) = recovery_advice(&reply, phase) {
                return Err(error.context(advice));
            }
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
