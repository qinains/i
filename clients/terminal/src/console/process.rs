use super::*;
use crate::labels::{ACTIVITY, PHASES};
use i_protocol::approval::{self as scoped_approval, Decision, Reply};

#[derive(Default, Clone, Copy)]
pub(crate) struct RetryWindow {
    reconnecting: Option<Instant>,
    uncertain: bool,
}

impl RetryWindow {
    fn status(self, stage: &str, phase: Phase, attempt: Option<u32>, remaining: u64) -> String {
        let attempt = attempt.map_or_else(String::new, |n| format!(" #{n}"));
        let elapsed = self.reconnecting.map_or_else(String::new, |since| {
            format!(" · ⏳ {}", elapsed_label(since.elapsed().as_secs()))
        });
        let warning = if self.uncertain && stage != ACTIVITY.uncertain {
            format!("{} · ", ACTIVITY.uncertain)
        } else {
            String::new()
        };
        let label = if phase == Phase::RateLimited {
            Phase::Retrying
        } else {
            phase
        };
        format!(
            "[{warning}{stage} · {}{attempt} {remaining}{}{elapsed} | Esc ×2]",
            PHASES[label as usize],
            crate::labels::UI.timing.second
        )
    }
}

#[derive(Clone, Copy)]
pub(crate) enum RunProgress {
    Reads {
        done: u8,
        total: u8,
    },
    Shell {
        started: Instant,
        timeout: u64,
        quiet: bool,
    },
    Retry {
        started: Instant,
        delay: u64,
        phase: Phase,
        stage: &'static str,
        attempt: Option<u32>,
        window: RetryWindow,
    },
}

#[derive(Default)]
pub(crate) struct RunSignals {
    pub(super) completed_tools: std::sync::atomic::AtomicUsize,
    pub(super) input_events: Mutex<Vec<(String, bool)>>,
    pub(crate) progress: Mutex<Option<RunProgress>>,
    pub(crate) slots: Mutex<Vec<statusline::Slot>>,
    pub(crate) context: Mutex<Option<statusline::ContextMeter>>,
    pub(crate) resources: Mutex<Option<statusline::Resources>>,
    pub(super) network: Mutex<Option<i_protocol::NetworkSummary>>,
    pub(crate) tool: Mutex<Option<ToolClock>>,
    pub(super) tool_name: Mutex<Option<String>>,
    pub(super) gate: Mutex<Option<String>>,
    pub(super) local_approval: Mutex<Option<u64>>,
    pub(super) model_started: Mutex<Option<Instant>>,
    pub(super) verifying: AtomicBool,
    pub(super) compacting: AtomicBool,
    pub(super) writing: AtomicBool,
    pub(super) written: std::sync::atomic::AtomicUsize,
    pub(super) phase_clock: Mutex<Option<(Phase, Instant)>>,
    pub(super) question: Mutex<super::dialogue::Pending>,
    pub(super) questions: Mutex<super::questions::Questions>,
    pub(super) waiting_answers: AtomicBool,
    pub(super) terminal: Mutex<Option<Value>>,
    pub(super) goal_draft: Mutex<Option<String>>,
    pub(super) goal_revised: AtomicBool,
    pub(super) step_limit: AtomicBool,
    pub(super) tool_views: Mutex<console_tools::ToolViews>,
    pub(super) net: Option<super::dashboard::Samples>,
    pub(super) draft_context_limit: AtomicBool,
    pub(super) submission_unknown: AtomicBool,
    pub(super) invalid_response: AtomicBool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Phase {
    Thinking,
    Writing,
    Running,
    Compacting,
    Retrying,
    Approval,
    Waiting,
    Reading,
    Editing,
    Verifying,
    Reconnecting,
    RateLimited,
}

fn tool_phase(name: &str) -> Phase {
    match name {
        "read" | "list" | "glob" | "search" | "view_image" | "read_tool_output" => Phase::Reading,
        "write" | "edit" => Phase::Editing,
        _ => Phase::Running,
    }
}

pub(crate) fn tool_phase_label(name: &str) -> &'static str {
    &crate::labels::PHASES[tool_phase(name) as usize]
}

#[derive(Clone, Copy)]
pub(crate) enum ToolClock {
    Running(Instant),
    Finished(Duration),
}

pub(crate) fn relay(
    mut input: impl Read,
    mut output: impl Write,
    approval: &AtomicBool,
    token: Option<&str>,
    signals: Option<&RunSignals>,
) -> io::Result<()> {
    let debug = signals
        .and_then(|s| s.net.as_ref())
        .is_some_and(|net| net.lock().unwrap().debug);
    let mut frame: Option<Vec<u8>> = None;
    let mut discard_frame = false;
    let mut retries = RetryWindow::default();
    let mut bytes = [0; 8192];
    loop {
        let n = input.read(&mut bytes)?;
        if n == 0 {
            break;
        }
        let mut visible = Vec::with_capacity(n);
        for &byte in &bytes[..n] {
            if discard_frame {
                if byte == 0x1e {
                    discard_frame = false;
                }
                continue;
            }
            if token.is_some() && byte == 0x1e {
                match frame.take() {
                    Some(frame) => {
                        if let Some(event) =
                            token.and_then(|key| frame.strip_prefix(key.as_bytes()))
                        {
                            if event.is_empty() {
                                if let Some(signals) = signals {
                                    signals.local_approval.lock().unwrap().take();
                                }
                                approval.store(true, Ordering::Release);
                            } else if let Some(signals) = signals {
                                if let Some(id) = event
                                    .strip_prefix(scoped_approval::FRAME.as_bytes())
                                    .and_then(|bytes| std::str::from_utf8(bytes).ok())
                                    .and_then(|value| value.parse::<u64>().ok())
                                    .filter(|id| *id != 0)
                                {
                                    *signals.local_approval.lock().unwrap() = Some(id);
                                    approval.store(true, Ordering::Release);
                                } else if let Some(raw) = event.strip_prefix(b":gate:") {
                                    *signals.gate.lock().unwrap() =
                                        serde_json::from_slice(raw).ok();
                                } else if matches!(event, b":verifying" | b":verifying-done") {
                                    signals
                                        .verifying
                                        .store(event == b":verifying", Ordering::Release);
                                } else if matches!(event, b":compacting" | b":compacting-done") {
                                    signals
                                        .compacting
                                        .store(event == b":compacting", Ordering::Release);
                                } else if let Some(chars) = event
                                    .strip_prefix(b":writing:")
                                    .and_then(|b| std::str::from_utf8(b).ok())
                                    .and_then(|s| s.parse::<usize>().ok())
                                    .filter(|n| *n <= 48 * 1024 * 1024)
                                {
                                    signals.written.store(chars, Ordering::Release);
                                    signals.writing.store(true, Ordering::Release);
                                } else if event == b":writing" {
                                    signals.writing.store(true, Ordering::Release);
                                } else if matches!(event, b":model" | b":model-done") {
                                    retries = RetryWindow::default();
                                    signals.writing.store(false, Ordering::Release);
                                    signals.written.store(0, Ordering::Release);
                                    *signals.model_started.lock().unwrap() =
                                        (event == b":model").then(Instant::now);
                                } else if matches!(
                                    event,
                                    b":shell-done" | b":retry-done" | b":reads-done"
                                ) {
                                    *signals.progress.lock().unwrap() = None;
                                } else if let Some([done, total]) = event
                                    .strip_prefix(b":reads:")
                                    .and_then(|b| serde_json::from_slice::<[u8; 2]>(b).ok())
                                    .filter(|[done, total]| {
                                        (2..=4).contains(total) && done <= total
                                    })
                                {
                                    *signals.progress.lock().unwrap() =
                                        Some(RunProgress::Reads { done, total });
                                } else if matches!(event, b":shell-quiet" | b":shell-active") {
                                    if let Some(RunProgress::Shell { quiet, .. }) =
                                        signals.progress.lock().unwrap().as_mut()
                                    {
                                        *quiet = event == b":shell-quiet";
                                    }
                                } else if let Some(timeout) = event
                                    .strip_prefix(b":shell:")
                                    .and_then(|bytes| std::str::from_utf8(bytes).ok())
                                    .and_then(|text| text.parse::<u64>().ok())
                                {
                                    *signals.progress.lock().unwrap() = Some(RunProgress::Shell {
                                        started: Instant::now(),
                                        timeout,
                                        quiet: false,
                                    });
                                } else if let Some(progress) = event
                                    .strip_prefix(b":retry:")
                                    .and_then(|bytes| std::str::from_utf8(bytes).ok())
                                    .and_then(|text| retry_progress(text, &mut retries))
                                {
                                    *signals.progress.lock().unwrap() = Some(progress);
                                } else if event == b":tool" || event.starts_with(b":tool-name:") {
                                    signals.writing.store(false, Ordering::Release);
                                    *signals.tool.lock().unwrap() =
                                        Some(ToolClock::Running(Instant::now()));
                                    *signals.tool_name.lock().unwrap() = event
                                        .strip_prefix(b":tool-name:")
                                        .and_then(|name| std::str::from_utf8(name).ok())
                                        .filter(|name| valid_session_name(name))
                                        .map(str::to_owned);
                                } else if let Some(payload) = event.strip_prefix(b":terminal:") {
                                    *signals.terminal.lock().unwrap() =
                                        Some(serde_json::from_slice(payload).unwrap_or_default());
                                } else if let Some(text) = event
                                    .strip_prefix(b":goal-draft:")
                                    .and_then(|data| serde_json::from_slice::<String>(data).ok())
                                {
                                    if let Some(text) =
                                        i_protocol::goal_input::proposal_objective(&text)
                                    {
                                        signals
                                            .goal_draft
                                            .lock()
                                            .unwrap()
                                            .get_or_insert_with(|| text.to_owned());
                                    }
                                } else if let Some(spec) = event
                                    .strip_prefix(b":async-question:")
                                    .and_then(|bytes| serde_json::from_slice(bytes).ok())
                                {
                                    signals.questions.lock().unwrap().publish(spec);
                                } else if let Some((id, choice)) = event
                                    .strip_prefix(b":async-choice:")
                                    .and_then(|bytes| std::str::from_utf8(bytes).ok())
                                    .and_then(|text| text.split_once(':'))
                                    && let (Ok(id), Ok(choice)) = (id.parse(), choice.parse())
                                {
                                    signals.questions.lock().unwrap().included(id, choice);
                                } else if matches!(event, b":await-answers" | b":answers-ready") {
                                    signals
                                        .waiting_answers
                                        .store(event == b":await-answers", Ordering::Release);
                                } else if event == b":question-done" {
                                    *signals.question.lock().unwrap() = Default::default();
                                } else if let Some(question) = event
                                    .strip_prefix(b":question:")
                                    .and_then(|data| serde_json::from_slice::<Value>(data).ok())
                                {
                                    signals.question.lock().unwrap().publish(question);
                                } else if let Some(id) = event
                                    .strip_prefix(b":included:")
                                    .or_else(|| event.strip_prefix(b":responded:"))
                                    .and_then(|s| std::str::from_utf8(s).ok())
                                    .filter(|s| {
                                        s.len() == 32 && s.bytes().all(|c| c.is_ascii_hexdigit())
                                    })
                                {
                                    signals
                                        .input_events
                                        .lock()
                                        .unwrap()
                                        .push((id.into(), event.starts_with(b":responded:")));
                                } else if event == b":goal-revised" {
                                    signals.goal_revised.store(true, Ordering::Release);
                                } else if event == b":step-limit" {
                                    signals.step_limit.store(true, Ordering::Release);
                                } else if event == b":invalid-response" {
                                    signals.invalid_response.store(true, Ordering::Release);
                                } else if event == b":submission-unknown" {
                                    signals.submission_unknown.store(true, Ordering::Release);
                                } else if event == b":draft-context-limit" {
                                    signals.draft_context_limit.store(true, Ordering::Release);
                                } else if let Some(mut sample) = event
                                    .strip_prefix(b":net:")
                                    .and_then(|bytes| serde_json::from_slice::<Value>(bytes).ok())
                                {
                                    if let Some(net) = &signals.net {
                                        static SEQ: std::sync::atomic::AtomicU64 =
                                            std::sync::atomic::AtomicU64::new(1);
                                        let Some(fields) = sample.as_object_mut() else {
                                            continue;
                                        };
                                        fields.insert(
                                            "sequence".into(),
                                            Value::from(SEQ.fetch_add(1, Ordering::Relaxed)),
                                        );
                                        let mut net = net.lock().unwrap();
                                        net.push(sample);
                                    }
                                } else if let Some(view) = event
                                    .strip_prefix(b":tool-view:")
                                    .and_then(|data| serde_json::from_slice::<Value>(data).ok())
                                {
                                    if view["type"] == "tool_result" {
                                        signals.completed_tools.fetch_add(1, Ordering::Relaxed);
                                    }
                                    signals.tool_views.lock().unwrap().push(view);
                                } else if let Some(ms) = event
                                    .strip_prefix(b":tool-done:")
                                    .and_then(|bytes| std::str::from_utf8(bytes).ok())
                                    .and_then(|text| text.parse::<u64>().ok())
                                {
                                    *signals.tool.lock().unwrap() =
                                        Some(ToolClock::Finished(Duration::from_millis(ms)));
                                } else if let Some(slots) =
                                    event.strip_prefix(b":slots:").and_then(statusline::parse)
                                {
                                    *signals.slots.lock().unwrap() = slots;
                                } else if let Some(payload) = event.strip_prefix(b":context:") {
                                    *signals.context.lock().unwrap() =
                                        statusline::ContextMeter::parse(payload);
                                } else if let Some(payload) = event.strip_prefix(b":network:") {
                                    *signals.network.lock().unwrap() =
                                        serde_json::from_slice(payload).ok();
                                } else if let Some(payload) = event.strip_prefix(b":resources:") {
                                    *signals.resources.lock().unwrap() =
                                        statusline::Resources::parse(payload);
                                }
                            }
                        }
                    }
                    None => frame = Some(Vec::new()),
                }
            } else if let Some(buffer) = &mut frame {
                buffer.push(byte);
                let cap = match token.and_then(|key| buffer.strip_prefix(key.as_bytes())) {
                    Some(suffix) if suffix.starts_with(b":tool-view:") => {
                        console_tools::FRAME_LIMIT
                    }
                    Some(suffix) if suffix.starts_with(b":gate:") => 100 * 1024,
                    Some(suffix) if suffix.starts_with(b":question:") => 4096,
                    Some(suffix) if suffix.starts_with(b":async-question:") => 8192,
                    Some(suffix) if suffix.starts_with(b":goal-draft:") => 18 * 1024,
                    Some(suffix) if suffix.starts_with(b":terminal:") => 16384,
                    Some(suffix) if suffix.starts_with(b":resources:") => 16 * 1024,
                    Some(suffix) if suffix.starts_with(b":net:") && debug => 34 * 1024 * 1024,
                    Some(suffix) if suffix.starts_with(b":net:") => 49 * 1024,
                    _ => 1024,
                };
                if buffer.len() > cap {
                    frame = None;
                    discard_frame = true;
                }
            } else {
                visible.push(byte);
            }
        }
        output.write_all(&visible)?;
        output.flush()?;
    }
    Ok(())
}
pub(super) struct Running {
    pub(super) child: GroupChild,
    _owner: tempfile::NamedTempFile,
    readers: Vec<thread::JoinHandle<()>>,
    exited: Option<(i32, Instant)>,
    started: Instant,
    pub(super) signals: Arc<RunSignals>,
    pub(super) cancel_file: PathBuf,
    pub(super) draft: Option<Task>,
}
impl RunSignals {
    fn show_tools(&self, ui: &mut Ui) -> Result<()> {
        let views = std::mem::take(&mut *self.tool_views.lock().unwrap());
        Ok(ui.show_tool_views(views)?)
    }

    pub(super) fn supersede_approval(
        &self,
        pending: &AtomicBool,
        inbox: &Path,
        input: &mut impl Write,
    ) -> Result<bool> {
        if !pending.load(Ordering::Acquire)
            || self.local_approval.lock().unwrap().is_none()
            || !steering::has_interrupting(inbox)?
            || !pending.swap(false, Ordering::AcqRel)
        {
            return Ok(false);
        }
        self.reply_approval(input, Decision::Superseded)?;
        Ok(true)
    }

    pub(super) fn reply_approval(&self, input: &mut impl Write, decision: Decision) -> Result<()> {
        let id = self.local_approval.lock().unwrap().take();
        if let Some(id) = id {
            writeln!(input, "{}", serde_json::to_string(&Reply { id, decision })?)?;
        } else {
            ensure!(
                decision != Decision::Superseded,
                "no local approval to supersede"
            );
            input.write_all(if decision == Decision::Allow {
                b"y\n"
            } else {
                b"n\n"
            })?;
        }
        input.flush()?;
        Ok(())
    }

    fn phase(&self, approval: bool, tool_running: bool) -> Phase {
        let progress = *self.progress.lock().unwrap();
        if approval {
            Phase::Approval
        } else if self.question.lock().unwrap().waiting()
            || self.waiting_answers.load(Ordering::Acquire)
        {
            Phase::Waiting
        } else if let Some(RunProgress::Retry { phase, .. }) = progress {
            phase
        } else if matches!(progress, Some(RunProgress::Reads { .. })) {
            Phase::Reading
        } else if self.verifying.load(Ordering::Acquire) {
            Phase::Verifying
        } else if self.compacting.load(Ordering::Acquire) {
            Phase::Compacting
        } else if tool_running {
            tool_phase(
                self.tool_name
                    .lock()
                    .unwrap()
                    .as_deref()
                    .unwrap_or_default(),
            )
        } else if self.writing.load(Ordering::Acquire) {
            Phase::Writing
        } else {
            Phase::Thinking
        }
    }
}

#[test]
fn relay_separates_drafts_tool_views_and_approval_from_stale_or_malformed_frames() -> Result<()> {
    let signals = RunSignals::default();
    let approval = AtomicBool::new(false);
    let mut input = String::from("before\x1eold:tool-approval:17\x1e");
    for event in [
        "gate:\"review\"",
        "terminal:{\"action\":\"list\"}",
        "goal-draft:\"/goal clear\"",
        "goal-draft:\"inspect locally\"",
        "goal-draft:\"replacement\"",
        "context:{\"used\":20,\"capacity\":100}",
        "step-limit",
        "tool-view:{\"type\":\"tool_call\"}",
        "async-choice:invalid:2",
        "included:zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz",
        "responded:short",
        "shell-quiet",
    ] {
        input.push_str(&format!("\x1ek:{event}\x1e"));
    }
    let tool = "\x1ek:tool-view:{\"type\":\"tool_result\"}\x1e";
    input.push_str(&tool.repeat(console_tools::LIMIT * 2));
    input.push_str("after");
    let mut visible = Vec::new();
    relay(
        input.as_bytes(),
        &mut visible,
        &approval,
        Some("k"),
        Some(&signals),
    )?;
    assert_eq!(visible, b"beforeafter");
    assert!(!approval.load(Ordering::Acquire));
    assert_eq!(signals.gate.lock().unwrap().as_deref(), Some("review"));
    assert_eq!(
        signals.goal_draft.lock().unwrap().as_deref(),
        Some("inspect locally")
    );
    assert_eq!(
        signals.terminal.lock().unwrap().take(),
        Some(json!({"action":"list"}))
    );
    assert!(signals.context.lock().unwrap().is_some());
    assert!(signals.step_limit.load(Ordering::Acquire));
    assert!(signals.input_events.lock().unwrap().is_empty());
    assert_eq!(
        signals.completed_tools.load(Ordering::Relaxed),
        console_tools::LIMIT * 2
    );
    assert_eq!(
        signals.tool_views.lock().unwrap().frames.len(),
        console_tools::LIMIT * 2
    );
    let mut reply = Vec::new();
    assert!(
        signals
            .reply_approval(&mut reply, Decision::Superseded)
            .is_err()
    );
    assert!(reply.is_empty());
    signals.reply_approval(&mut reply, Decision::Allow)?;
    signals.reply_approval(&mut reply, Decision::Deny)?;
    assert_eq!(reply, b"y\nn\n");
    Ok(())
}

#[test]
fn detached_relay_never_downgrades_scoped_approval_or_prints_network_samples() -> Result<()> {
    let signals = RunSignals::default();
    let pending = AtomicBool::new(false);
    let mut visible = Vec::new();
    relay(
        b"a\x1ek:tool-approval:17\x1eb\x1ek:net:{\"detail\":\"private\"}\x1e".as_slice(),
        &mut visible,
        &pending,
        Some("k"),
        None,
    )?;
    assert_eq!(visible, b"ab");
    assert!(!pending.load(Ordering::Acquire));
    relay(
        b"\x1ek:net:{\"detail\":\"private\"}\x1ec\x1ek:tool-approval:18\x1e".as_slice(),
        &mut visible,
        &pending,
        Some("k"),
        Some(&signals),
    )?;
    assert_eq!(visible, b"abc");
    assert!(pending.load(Ordering::Acquire));
    assert_eq!(*signals.local_approval.lock().unwrap(), Some(18));
    let mut reply = Vec::new();
    signals.reply_approval(&mut reply, Decision::Deny)?;
    let denied: Reply = serde_json::from_slice(&reply)?;
    assert_eq!(denied.id, 18);
    assert_eq!(denied.decision, Decision::Deny);
    assert!(signals.local_approval.lock().unwrap().is_none());
    Ok(())
}

#[test]
fn relay_keeps_the_latest_calls_and_scoped_approval_when_the_ui_falls_behind() -> Result<()> {
    let signals = RunSignals::default();
    let pending = AtomicBool::new(false);
    let mut ui = crate::console_ui::tests::decoder();
    let send = |input: &str| {
        let mut visible = Vec::new();
        relay(
            input.as_bytes(),
            &mut visible,
            &pending,
            Some("k"),
            Some(&signals),
        )?;
        assert!(visible.is_empty());
        Ok::<_, anyhow::Error>(())
    };
    let pair = |n: usize| {
        let id = n.to_string();
        let call = json!({"type":"tool","id":id,"name":"shell","arguments":"{}"});
        let result = json!({"type":"tool_result","id":id,"display":{"output":"ok"}});
        format!("\x1ek:tool-view:{call}\x1e\x1ek:tool-view:{result}\x1e")
    };
    send(&pair(1))?;
    signals.show_tools(&mut ui)?;
    // As in the live-selection PTY check, let the backend finish before the next draw.
    let mut burst = String::from("\x1ek:tool-view:{\"type\":\"step\",\"step\":7}\x1e");
    for n in 2..=60 {
        burst.push_str(&pair(n));
    }
    burst.push_str("\x1ek:tool-approval:42\x1e");
    send(&burst)?;
    assert!(pending.swap(false, Ordering::AcqRel));
    let mut reply = Vec::new();
    signals.reply_approval(&mut reply, Decision::Deny)?;
    assert_eq!(
        serde_json::from_slice::<Reply>(&reply)?,
        Reply {
            id: 42,
            decision: Decision::Deny
        }
    );
    assert_eq!(signals.completed_tools.load(Ordering::Relaxed), 60);
    signals.show_tools(&mut ui)?;
    let log = ui.tool_log();
    assert_eq!(log.last_number(), 60);
    assert_eq!(log.list_since(0).len(), console_tools::LIMIT);
    for (n, (number, step, _)) in (13..=60).zip(log.list_since(0).rev()) {
        assert_eq!((number, step), (n, 7));
        assert!(log.settled_success(n));
    }
    send(&pair(61))?;
    signals.show_tools(&mut ui)?;
    assert_eq!(ui.tool_log().last_number(), 61);
    assert!(ui.tool_log().settled_success(61));
    Ok(())
}

#[test]
fn relay_bounds_network_frames_without_losing_the_next_control_event() -> Result<()> {
    for debug in [false, true] {
        let net = super::dashboard::Samples::default();
        net.lock().unwrap().debug = debug;
        let signals = RunSignals {
            net: Some(net.clone()),
            ..Default::default()
        };
        let extra = "x".repeat(50 * 1024);
        let input = format!(
            "a\x1ek:net:[]\x1e\x1ek:net:{{\"sequence\":0,\"raw_body\":\"{extra}\"}}\x1e\
             b\x1ek:net:{{\"sequence\":0,\"stage\":\"request\"}}\x1e\x1ek:goal-revised\x1ec"
        );
        let mut visible = Vec::new();
        relay(
            input.as_bytes(),
            &mut visible,
            &AtomicBool::new(false),
            Some("k"),
            Some(&signals),
        )?;
        assert_eq!(visible, b"abc");
        assert!(signals.goal_revised.load(Ordering::Acquire));
        let samples = net.lock().unwrap();
        assert_eq!(samples.rows.len(), 1 + usize::from(debug));
        if debug {
            assert_eq!(samples.rows[0]["raw_bytes"], extra.len());
        }
        let last = samples.rows.back().unwrap();
        assert_eq!(last["stage"], "request");
        assert!(last["sequence"].as_u64().unwrap() > 0);
        assert!(samples.rows.iter().all(|r| r.get("raw_body").is_none()));
    }
    Ok(())
}

#[test]
fn only_interrupting_input_can_retire_a_scoped_local_approval() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let inbox = dir.path().join("inbox.json");
    let signals = RunSignals::default();
    let pending = AtomicBool::new(false);
    let gate = |event: &str| {
        relay(
            format!("\x1e{event}\x1e").as_bytes(),
            &mut Vec::new(),
            &pending,
            Some("key"),
            Some(&signals),
        )
    };
    let mut pipe = Vec::new();
    gate("wrong:tool-approval:1")?;
    gate("key:tool-approval:0")?;
    gate("key:tool-approval:bad")?;
    assert!(!pending.load(Ordering::Acquire));
    for (n, revision) in [(1, false), (2, true)] {
        steering::start_turn(&inbox, false)?;
        gate(&format!("key:tool-approval:{n}"))?;
        steering::supplement(&inbox, "additional context")?;
        assert!(!signals.supersede_approval(&pending, &inbox, &mut pipe)?);
        assert!(pending.load(Ordering::Acquire) && pipe.is_empty());
        if revision {
            steering::mark_revision(&inbox)?;
        } else {
            steering::enqueue_local(&inbox, "skip old work")?;
        }
        assert!(signals.supersede_approval(&pending, &inbox, &mut pipe)?);
        assert!(!signals.supersede_approval(&pending, &inbox, &mut pipe)?);
        assert_eq!(
            serde_json::from_slice::<Reply>(&pipe)?,
            Reply {
                id: n,
                decision: Decision::Superseded
            }
        );
        pipe.clear();
        steering::settle(&inbox, &dir.path().join("session.json"), false)?;
    }
    for (n, decision) in [(3, Decision::Allow), (4, Decision::Deny)] {
        gate(&format!("key:tool-approval:{n}"))?;
        assert!(pending.swap(false, Ordering::AcqRel));
        signals.reply_approval(&mut pipe, decision)?;
        assert_eq!(
            serde_json::from_slice::<Reply>(&pipe)?,
            Reply { id: n, decision }
        );
        pipe.clear();
    }
    gate("key")?;
    steering::enqueue_local(&inbox, "do not send a typed reply to legacy clients")?;
    assert!(!signals.supersede_approval(&pending, &inbox, &mut pipe)?);
    assert!(pending.swap(false, Ordering::AcqRel));
    signals.reply_approval(&mut pipe, Decision::Deny)?;
    assert_eq!(pipe, b"n\n");
    pipe.clear();
    assert!(
        signals
            .reply_approval(&mut pipe, Decision::Superseded)
            .is_err()
    );
    assert!(pipe.is_empty());
    gate("key")?;
    assert!(pending.swap(false, Ordering::AcqRel));
    signals.reply_approval(&mut pipe, Decision::Allow)?;
    assert_eq!(pipe, b"y\n");
    Ok(())
}

#[test]
fn unreadable_steering_cannot_consume_or_allow_a_waiting_tool() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let inbox = dir.path().join("inbox.json");
    steering::start_turn(&inbox, false)?;
    steering::enqueue_local(&inbox, "change direction")?;
    let saved = fs::read(&inbox)?;
    fs::write(&inbox, b"{")?;
    let signals = RunSignals::default();
    let pending = AtomicBool::new(false);
    let mut pipe = Vec::new();
    relay(
        b"\x1ekey:tool-approval:9\x1e".as_slice(),
        &mut pipe,
        &pending,
        Some("key"),
        Some(&signals),
    )?;
    assert!(
        signals
            .supersede_approval(&pending, &inbox, &mut pipe)
            .is_err()
    );
    assert!(pending.load(Ordering::Acquire));
    assert!(pipe.is_empty());
    assert_eq!(fs::read(&inbox)?, b"{");
    fs::write(&inbox, &saved)?;
    assert!(signals.supersede_approval(&pending, &inbox, &mut pipe)?);
    assert!(!signals.supersede_approval(&pending, &inbox, &mut pipe)?);
    assert_eq!(
        serde_json::from_slice::<Reply>(&pipe)?,
        Reply {
            id: 9,
            decision: Decision::Superseded
        }
    );
    assert_eq!(fs::read(inbox)?, saved);
    Ok(())
}

#[test]
fn frames_drive_localized_footer_without_printing_control_bytes() {
    let signals = RunSignals::default();
    let send = |tag: &str| {
        let mut out = Vec::new();
        relay(
            format!("\x1ekey:{tag}\x1e").as_bytes(),
            &mut out,
            &AtomicBool::new(false),
            Some("key"),
            Some(&signals),
        )
        .unwrap();
        assert!(out.is_empty());
        signals.phase(false, false)
    };
    assert!(matches!(send("model"), Phase::Thinking));
    assert!(matches!(send("writing"), Phase::Writing));
    assert!(matches!(send("writing:42"), Phase::Writing));
    assert_eq!(signals.written.load(Ordering::Acquire), 42);
    assert!(matches!(send("model"), Phase::Thinking));
    assert_eq!(signals.written.load(Ordering::Acquire), 0);
    assert!(matches!(signals.phase(false, true), Phase::Running));
    let contract: std::collections::BTreeMap<String, String> =
        serde_json::from_str(include_str!("../tool-phases.json")).unwrap();
    for (name, phase) in contract {
        send(&format!("tool-name:{name}"));
        assert_eq!(format!("{:?}", signals.phase(false, true)), phase);
    }
    assert_eq!(send("verifying"), Phase::Verifying);
    assert_eq!(signals.phase(false, true), Phase::Verifying);
    assert_eq!(send("retry:3:connection_setup:1"), Phase::Reconnecting);
    assert_eq!(send("retry-done"), Phase::Verifying);
    assert_eq!(send("retry:9:rate_limit:2"), Phase::RateLimited);
    assert_eq!(signals.phase(true, true), Phase::Approval);
    assert_eq!(send("retry-done"), Phase::Verifying);
    assert_eq!(send("verifying-done"), Phase::Thinking);
    assert_eq!(send("reads:[0,4]"), Phase::Reading);
    assert_eq!(send("reads:[2,4]"), Phase::Reading);
    assert_eq!(send("tool-done:100"), Phase::Reading);
    assert_eq!(signals.phase(true, true), Phase::Approval);
    for invalid in ["reads:[5,4]", "reads:[0,1]", "reads:[1,5]", "reads:[1]"] {
        send(invalid);
    }
    assert!(matches!(
        *signals.progress.lock().unwrap(),
        Some(RunProgress::Reads { done: 2, total: 4 })
    ));
    assert_eq!(signals.completed_tools.load(Ordering::Relaxed), 0);
    assert!(signals.tool_views.lock().unwrap().frames.is_empty());
    assert_eq!(send("reads-done"), Phase::Thinking);
    assert!(matches!(send("compacting"), Phase::Compacting));
    assert!(matches!(signals.phase(true, true), Phase::Approval));
    send("compacting-done");
    assert!(matches!(send("model"), Phase::Thinking));
    relay(
        b"\x1eother:goal-revised\x1e".as_slice(),
        &mut Vec::new(),
        &AtomicBool::new(false),
        Some("key"),
        Some(&signals),
    )
    .unwrap();
    assert!(!signals.goal_revised.load(Ordering::Acquire));
    send("goal-revised");
    assert!(signals.goal_revised.load(Ordering::Acquire));
    let id = uuid::Uuid::new_v4().simple().to_string();
    send(&format!("included:{id}"));
    send(&format!("responded:{id}"));
    assert_eq!(
        *signals.input_events.lock().unwrap(),
        [(id.clone(), false), (id, true)]
    );
}

fn tool_status(status: String, elapsed: Duration, keep: bool) -> (String, Option<Duration>, bool) {
    if elapsed.as_secs() < 5 {
        return (status, None, keep);
    }
    // Put the ticking clock first so narrow terminals never clip the heartbeat.
    let detail = status.trim_start_matches('[');
    (
        format!("[⏳ {} · {detail}", elapsed_label(elapsed.as_secs())),
        None,
        true,
    )
}

#[test]
fn long_tool_status_forces_a_visible_clock_only_after_five_seconds() {
    let status = "[Running: build]".to_owned();
    for keep in [false, true] {
        assert_eq!(
            tool_status(status.clone(), Duration::from_millis(4999), keep),
            (status.clone(), None, keep)
        );
    }
    assert_eq!(
        tool_status(status, Duration::from_secs(5), false),
        ("[⏳ 00:05 · Running: build]".into(), None, true)
    );
}

fn shell_status(
    elapsed: Duration,
    timeout: u64,
    quiet: bool,
    log: &console_tools::ToolLog,
) -> (String, Option<Duration>, bool) {
    let limit = if timeout == 0 {
        ACTIVITY.unlimited.clone()
    } else {
        elapsed_label(timeout)
    };
    let number = log
        .pending_shell_number()
        .map_or_else(String::new, |n| format!("#{n} "));
    if elapsed.as_secs() < 5 && !quiet {
        return (format!("[{number}shell · {limit}]"), None, false);
    }
    let elapsed = elapsed_label(elapsed.as_secs());
    (
        format!("[⏳ {elapsed}/{limit} · {number}shell · Esc ×2]"),
        None,
        true,
    )
}

#[test]
fn shell_clock_pairs_elapsed_with_limit() {
    let mut log = console_tools::ToolLog::default();
    let call = |id, name| serde_json::json!({"type":"tool","id":id,"name":name,"arguments":"{}"});
    let done = |id| serde_json::json!({"type":"tool_result","id":id,"text":"ok"});
    for id in 1..234 {
        log.apply(call(id, "read"));
        log.apply(done(id));
    }
    log.apply(call(234, "shell"));
    log.apply(call(235, "read"));
    let status =
        |log: &console_tools::ToolLog| shell_status(Duration::from_secs(135), 540, true, log);
    assert_eq!(
        status(&log),
        ("[⏳ 02:15/09:00 · #234 shell · Esc ×2]".into(), None, true)
    );
    log.apply(call(236, "shell"));
    assert_eq!(status(&log).0, "[⏳ 02:15/09:00 · shell · Esc ×2]");
    log.apply(done(236));
    assert_eq!(
        shell_status(Duration::from_secs(5), 0, false, &log).0,
        format!("[⏳ 00:05/{} · #234 shell · Esc ×2]", ACTIVITY.unlimited)
    );
    log.apply(done(234));
    assert_eq!(status(&log).0, "[⏳ 02:15/09:00 · shell · Esc ×2]");
    assert!(!shell_status(Duration::from_millis(4999), 540, false, &log).2);
}

impl Running {
    pub(super) fn phase_label(
        &self,
        approval: bool,
        timing: TurnTiming,
        wait: Option<Duration>,
    ) -> (Phase, String) {
        let s = &self.signals;
        let phase = s.phase(approval, timing.tool_running);
        let mut clock = s.phase_clock.lock().unwrap();
        if clock.is_none_or(|(prev, _)| prev != phase) {
            *clock = Some((phase, Instant::now()));
        }
        let elapsed = match phase {
            Phase::Running | Phase::Reading | Phase::Editing => timing.tool,
            Phase::Thinking => wait,
            _ => None,
        }
        .unwrap_or_else(|| clock.unwrap().1.elapsed());
        let label = format!(
            "{} {}",
            crate::labels::PHASES[phase as usize],
            elapsed_label(elapsed.as_secs())
        );
        let written = s.written.load(Ordering::Acquire);
        let label = if phase == Phase::Writing && written > 0 {
            format!("{label} · {written} {}", crate::labels::UI.chars)
        } else {
            label
        };
        (phase, label)
    }
    pub(super) fn show_tools(&self, ui: &mut Ui) -> Result<()> {
        self.signals.show_tools(ui)
    }
    pub(super) fn timing(&self) -> TurnTiming {
        let now = self.exited.map_or_else(Instant::now, |(_, exit)| exit);
        let (tool, tool_running) = match *self.signals.tool.lock().unwrap() {
            Some(ToolClock::Running(started)) => {
                (Some(now.saturating_duration_since(started)), true)
            }
            Some(ToolClock::Finished(duration)) => (Some(duration), false),
            None => match *self.signals.progress.lock().unwrap() {
                Some(RunProgress::Shell { started, .. }) => {
                    (Some(now.saturating_duration_since(started)), true)
                }
                _ => (None, false),
            },
        };
        TurnTiming {
            elapsed: now.saturating_duration_since(self.started),
            tool,
            tool_running,
        }
    }
    pub(super) fn status(
        &self,
        approval_pending: bool,
        log: &console_tools::ToolLog,
    ) -> (String, Option<Duration>, bool) {
        let mut keep_status = false;
        let status = if approval_pending {
            format!("[{}]", crate::labels::PICKER.approval)
        } else if self.signals.question.lock().unwrap().waiting()
            || self.signals.waiting_answers.load(Ordering::Acquire)
        {
            format!("[{}]", crate::labels::PICKER.waiting)
        } else {
            let progress = *self.signals.progress.lock().unwrap();
            match progress {
                Some(RunProgress::Reads { done, total }) => {
                    return (
                        format!("[{} {done}/{total}]", PHASES[Phase::Reading as usize]),
                        None,
                        true,
                    );
                }
                Some(RunProgress::Shell {
                    timeout,
                    quiet,
                    started,
                }) => {
                    return shell_status(started.elapsed(), timeout, quiet, log);
                }
                Some(RunProgress::Retry {
                    started,
                    delay,
                    phase,
                    stage,
                    attempt,
                    window,
                }) => {
                    keep_status = true;
                    window.status(
                        stage,
                        phase,
                        attempt,
                        delay.saturating_sub(started.elapsed().as_secs()),
                    )
                }
                None if self.signals.verifying.load(Ordering::Acquire) => {
                    format!("[{}]", PHASES[Phase::Verifying as usize])
                }
                None => {
                    let clock = *self.signals.tool.lock().unwrap();
                    if let Some(ToolClock::Running(started)) = clock {
                        let label = self
                            .signals
                            .tool_name
                            .lock()
                            .unwrap()
                            .as_deref()
                            .map_or_else(
                                || format!("[{}]", PHASES[Phase::Running as usize]),
                                |name| format!("[{}: {name}]", tool_phase_label(name)),
                            );
                        return tool_status(label, started.elapsed(), false);
                    } else {
                        let phase = self.signals.phase(false, false);
                        let wait = self
                            .signals
                            .model_started
                            .lock()
                            .unwrap()
                            .map(|started| started.elapsed());
                        return (format!("[{}]", PHASES[phase as usize]), wait, false);
                    }
                }
            }
        };
        (status, None, keep_status)
    }
    pub(super) fn backing_off(&self) -> bool {
        matches!(
            *self.signals.progress.lock().unwrap(),
            Some(RunProgress::Retry { .. })
        )
    }
    pub(super) fn poll(&mut self) -> Result<Option<i32>> {
        if self.exited.is_none()
            && let Some(exit) = self.child.try_wait()?
        {
            self.exited = Some((exit.code().unwrap_or(1), Instant::now()));
            let _ = self.child.kill();
        }
        Ok(self
            .exited
            .filter(|(_, time)| {
                self.readers.iter().all(|r| r.is_finished())
                    || time.elapsed() >= Duration::from_secs(2)
            })
            .map(|(code, _)| code))
    }
}

#[test]
fn retry_notice_spans_one_request_and_distinguishes_rate_limiting() {
    let signals = RunSignals::default();
    let report = |frames: &str| {
        relay(
            frames.as_bytes(),
            &mut Vec::new(),
            &AtomicBool::new(false),
            Some("k"),
            Some(&signals),
        )
        .unwrap();
        let Some(RunProgress::Retry {
            stage,
            phase,
            attempt,
            delay,
            window,
            ..
        }) = *signals.progress.lock().unwrap()
        else {
            panic!("no retry status")
        };
        window.status(stage, phase, attempt, delay)
    };
    let continued = report(
        "\x1ek:retry:4:response_transport_uncertain:1\x1e\x1ek:retry-done\x1e\x1ek:retry:12:connect_timeout:2\x1e",
    );
    assert!(continued.contains(&ACTIVITY.uncertain) && continued.contains(&ACTIVITY.timeout));
    assert!(continued.contains("#2 12") && continued.contains("⏳ "));
    let fresh = report(
        "\x1ek:retry:4:response_transport_uncertain:1\x1e\x1ek:model-done\x1e\x1ek:model\x1e\x1ek:retry:9:rate_limit:1\x1e",
    );
    assert!(!fresh.contains(&ACTIVITY.uncertain) && !fresh.contains("⏳"));
    assert!(fresh.contains(&PHASES[Phase::RateLimited as usize]) && fresh.contains("#1 9"));
    let mut retries = RetryWindow::default();
    retry_progress("8:connect_interrupted:1", &mut retries);
    let since = retries.reconnecting.unwrap();
    retry_progress("20:connect_timeout:2", &mut retries);
    assert_eq!(retries.reconnecting, Some(since));
    assert!(!retries.uncertain);
}

#[test]
fn retry_preserves_duplicate_charge_warning_in_current_language() {
    let mut retries = RetryWindow::default();
    let mut retry_progress = |text| retry_progress(text, &mut retries);
    let Some(RunProgress::Retry {
        stage,
        delay,
        attempt,
        phase: Phase::Reconnecting,
        ..
    }) = retry_progress("8:response_transport_uncertain:4")
    else {
        panic!("missing retry frame")
    };
    assert_eq!(stage, ACTIVITY.uncertain);
    assert_eq!((delay, attempt), (8, Some(4)));
    assert!(retry_progress("8:unrecognized:4").is_none());
    assert!(matches!(
        retry_progress("12:rate_limit_exceeded:2"),
        Some(RunProgress::Retry {
            phase: Phase::RateLimited,
            delay: 12,
            ..
        })
    ));
    assert!(matches!(
        retry_progress("2:subscription_sharing_user_unavailable:2"),
        Some(RunProgress::Retry {
            phase: Phase::Retrying,
            attempt: Some(2),
            ..
        })
    ));
}

fn retry_progress(text: &str, retries: &mut RetryWindow) -> Option<RunProgress> {
    let mut parts = text.split(':');
    let delay = parts.next()?.parse().ok()?;
    let reason = parts.next();
    let phase = match reason {
        Some(
            "connection_setup"
            | "connect_timeout"
            | "connect_interrupted"
            | "connect_unreachable"
            | "response_transport_uncertain",
        ) => Phase::Reconnecting,
        Some("rate_limit" | "rate_limit_exceeded") => Phase::RateLimited,
        _ => Phase::Retrying,
    };
    let stage = match reason {
        Some("rate_limit" | "rate_limit_exceeded") => &PHASES[Phase::RateLimited as usize],
        None | Some("subscription_sharing_user_unavailable") => &ACTIVITY.network,
        Some("connection_setup") => &ACTIVITY.connecting,
        Some("connect_timeout") => &ACTIVITY.timeout,
        Some("connect_interrupted") => &ACTIVITY.interrupted,
        Some("connect_unreachable") => &ACTIVITY.unreachable,
        Some("auth_signing_keys_unavailable") => &ACTIVITY.keys,
        Some("auth_refresh_not_applied") => &ACTIVITY.refresh,
        Some("response_transport_uncertain") => &ACTIVITY.uncertain,
        Some("storage_full") => &ACTIVITY.storage,
        _ => return None,
    };
    let attempt = parts.next().map(str::parse).transpose().ok()?;
    if parts.next().is_some() {
        return None;
    }
    let started = Instant::now();
    // :retry-done only ends one backoff. Keep the clock and any duplicate
    // charge warning across attempts of this model request.
    if phase == Phase::Reconnecting {
        retries.reconnecting.get_or_insert(started);
    } else {
        retries.reconnecting = None;
    }
    retries.uncertain |= reason == Some("response_transport_uncertain");
    Some(RunProgress::Retry {
        phase,
        started,
        delay,
        stage,
        attempt,
        window: *retries,
    })
}
impl Drop for Running {
    fn drop(&mut self) {
        if self.exited.is_none() && fs::write(&self.cancel_file, b"").is_ok() {
            let deadline = Instant::now() + Duration::from_millis(500);
            while Instant::now() < deadline {
                if !matches!(self.child.try_wait(), Ok(None)) {
                    break;
                }
                thread::sleep(Duration::from_millis(10));
            }
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = fs::remove_file(self.cancel_file.with_extension("goal"));
        let deadline =
            self.exited.map_or_else(Instant::now, |(_, time)| time) + Duration::from_secs(2);
        while self.readers.iter().any(|reader| !reader.is_finished()) && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        for reader in self.readers.drain(..).filter(|reader| reader.is_finished()) {
            let _ = reader.join();
        }
    }
}
// Leave space for options and quoting on Windows as well as Unix.
const INLINE_TASK_BYTES: usize = 8 * 1024;

pub(super) fn task_command(binary: &str, args: &[String], task: &Task) -> Result<Command> {
    let mut command = Command::new(binary);
    command.args(args);
    if let Some(plan) = &task.verification {
        command.arg("--verify").arg(plan.path());
    }
    if let Some(id) = &task.model {
        command.arg("--model").arg(id);
    }
    if let Some(flags) = reflection_args(&task.text)? {
        ensure!(
            task.images.is_empty(),
            "Attachments cannot be sent with reflection commands"
        );
        command.args(flags);
    } else {
        // Snapshot before spawning: /agent edits affect the next task only.
        let local = task.memory.is_empty();
        #[cfg(unix)]
        let local = local && !task.requires_share_gate();
        if local && let Some(path) = option(args, "--session") {
            let mode = i_services::fleet::mode::Preference::load(Some(Path::new(&path)))?;
            command.arg(format!("--agent-mode={}", mode.as_str()));
        }
        for id in &task.memory {
            command.arg("--use-memory").arg(id);
        }
        for (_, path) in &task.images {
            command.arg("--image").arg(path);
        }
        if task.text.len() > INLINE_TASK_BYTES {
            ensure!(
                task.text.len() <= i_protocol::CONSOLE_TASK_BYTES,
                "console draft exceeds 1 MiB"
            );
            command
                .arg(format!("--console-input-bytes={}", task.text.len()))
                .args(["--", i_protocol::CONSOLE_TASK_MARKER]);
        } else {
            command.arg("--").arg(&task.text);
        }
    }
    Ok(command)
}
pub(super) fn goal_draft_allowed(task: &Task) -> bool {
    #[cfg(unix)]
    if task.requires_share_gate() {
        return false;
    }
    !task.goal_tools
        && task.memory.is_empty()
        && i_protocol::goal_input::proposal_candidate(&task.text)
}

pub(super) struct Launcher<'a> {
    pub binary: &'a str,
    pub runtime: &'a Path,
    pub inbox: PathBuf,
    pub session: PathBuf,
    pub goal: Option<(String, i64)>,
    pub share: Option<i_session::share::HarnessTurn>,
    pub approval: &'a Arc<AtomicBool>,
}
impl Launcher<'_> {
    // Take the lease before removing the draft from the queue or publishing
    // a Share turn. A failed allocation must not leave a phantom active turn.
    pub fn lease(&self) -> Result<tempfile::NamedTempFile> {
        super::state::storage::stage(|| {
            let owner = tempfile::NamedTempFile::new_in(self.runtime)?;
            owner.as_file().try_lock()?;
            Ok(owner)
        })
    }
    pub fn start(
        &self,
        owner: tempfile::NamedTempFile,
        args: &[String],
        mut task: Task,
        eof: bool,
        ui: &Ui,
        net: Option<super::dashboard::Samples>,
    ) -> Result<Running> {
        let Self {
            binary,
            runtime,
            ref inbox,
            ref session,
            ref goal,
            ref share,
            approval,
        } = *self;
        let approval = approval.clone();
        let token = uuid::Uuid::new_v4().simple().to_string();
        let cancel_file = runtime.join(format!("cancel-{token}"));
        let mut command = task_command(binary, args, &task)?;
        let send_frame =
            task.text.len() > INLINE_TASK_BYTES && reflection_args(&task.text)?.is_none();
        // The kernel releases this per-turn lease even if Drop never runs.
        command.env("I_CONSOLE_OWNER_LEASE", owner.path());
        command.env_remove("I_CONSOLE_NET");
        if let Some(samples) = &net {
            let local = task.memory.is_empty();
            #[cfg(unix)]
            let local = local && !task.requires_share_gate();
            let debug = local && samples.lock().unwrap().debug;
            command.env("I_CONSOLE_NET", if debug { "debug" } else { "1" });
        }
        // A durable submission can outlive the bridge or be recovered on restart.
        command.env_remove("I_CONSOLE_GATE");
        command.env_remove(i_services::goal_budget::ENV);
        if let Some(id) = task.goal_budget {
            command.env(i_services::goal_budget::ENV, id.to_string());
        }
        command.env_remove(i_services::terminal::ENV);
        if task.terminal && ui.is_interactive() && !eof && task.memory.is_empty() {
            command.env(i_services::terminal::ENV, "1");
        }
        #[cfg(unix)]
        if let Some(id) = task.submission.filter(|_| task.requires_share_gate()) {
            command
                .env("I_CONSOLE_SHARED_TASK", id.to_string())
                .env("I_CONSOLE_GATE", "1");
        }
        command.env(
            "I_CONSOLE_APPROVAL_MODE_FILE",
            runtime.join("approval-mode.json"),
        );
        command.env_remove("I_CONSOLE_QUESTIONS");
        command.env_remove(i_session::dialogue::ASYNC_CHANNEL);
        command.env_remove(scoped_approval::CHANNEL);
        if task.live_input {
            command.env(i_session::dialogue::ASYNC_CHANNEL, "1");
            command.env(scoped_approval::CHANNEL, "1");
        }
        command.env_remove("I_CONSOLE_TOOL_DETAILS");
        command.env_remove("I_CONSOLE_LIVE_RETRY");
        if ui.is_interactive() {
            command.env("I_CONSOLE_LIVE_RETRY", "1");
        }
        command.env_remove(image_markers::ENV);
        if image_markers::valid(&task.text, task.images.len(), &task.image_markers) {
            command.env(
                image_markers::ENV,
                serde_json::to_string(&task.image_markers)?,
            );
        }
        if ui.is_interactive() || env::var_os("I_SHARE_BACKGROUND").is_some() {
            command.env("I_CONSOLE_TOOL_DETAILS", "1");
        }
        if (ui.is_interactive() || env::var_os("I_SHARE_BACKGROUND").is_some()) && !eof {
            command.env("I_CONSOLE_QUESTIONS", "1");
        }
        command.env_remove(i_protocol::goal_input::GOAL_ENV);
        if task.goal_tools && task.memory.is_empty() {
            command.env(i_protocol::goal_input::GOAL_ENV, "1");
        }
        command.env_remove(i_protocol::goal_input::PROPOSAL_ENV);
        if ui.is_interactive() && !eof && goal_draft_allowed(&task) {
            command.env(i_protocol::goal_input::PROPOSAL_ENV, "1");
        }
        let binding = if task.goal_tools { goal.clone() } else { None };
        // Never rebuild an attachment or private task from just its caption.
        let queued = task.followup_id.is_some() && task.held_input.is_some();
        let draft = ((queued
            || (task.live_input && task.followup_id.is_none() && !task.text.starts_with('/')))
            && !task.continue_steering
            && !task.goal_tools
            && task.images.is_empty()
            && task.memory.is_empty())
        .then_some((session.as_path(), task.text.as_str()));
        let (turn, admission, epoch) = steering::begin_worker(
            inbox,
            task.continue_steering,
            binding,
            draft,
            share.as_ref(),
            &task.review_ids,
        )?;
        if let Some(id) = admission {
            task.held_input = Some((inbox.to_owned(), id));
        }
        command.env_remove(steering::TURN_ENV);
        command.env_remove(steering::EPOCH_ENV);
        if task.memory.is_empty() {
            command.env(steering::TURN_ENV, turn);
            command.env(steering::EPOCH_ENV, epoch.to_string());
        }
        let mut child = command
            .env_remove("I_SHARE_BACKGROUND")
            .env("I_APPROVAL_TOKEN", &token)
            .env("I_CONSOLE_CANCEL_FILE", &cancel_file)
            .env(steering::INBOX_ENV, inbox)
            .stdin(if eof && !send_frame {
                Stdio::null()
            } else {
                Stdio::piped()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .group_spawn()
            .context("start i; build it or use --bin")?;
        let stdout = child.inner().stdout.take().context("missing stdout")?;
        let stderr = child.inner().stderr.take().context("missing stderr")?;
        let out_approval = approval.clone();
        let (out, err) = (ui.sink(false), ui.sink(true));
        let signals = Arc::new(RunSignals {
            net,
            ..RunSignals::default()
        });
        let child_signals = signals.clone();
        let readers = vec![
            thread::spawn(move || {
                let _ = relay(stdout, out, &out_approval, None, None);
            }),
            thread::spawn(move || {
                let _ = relay(stderr, err, &approval, Some(&token), Some(&child_signals));
            }),
        ];
        if send_frame {
            // A custom --bin may never read stdin. Bound the handoff, keep
            // stdout/stderr draining, and never retry an ambiguous submission.
            let mut input = child
                .inner()
                .stdin
                .take()
                .context("missing console task pipe")?;
            let payload = task.text.clone();
            let (send, recv) = std::sync::mpsc::sync_channel(1);
            thread::spawn(move || {
                let result = input.write_all(payload.as_bytes()).map(|()| input);
                let _ = send.send(result);
            });
            let result = recv
                .recv_timeout(Duration::from_secs(10))
                .context("console task pipe unavailable")
                .and_then(|write| write.context("writing console task"));
            if result.is_err() {
                let _ = child.kill();
                let _ = child.wait();
            }
            let input = result?;
            if !eof {
                child.inner().stdin = Some(input);
            }
        }
        Ok(Running {
            child,
            _owner: owner,
            readers,
            exited: None,
            started: Instant::now(),
            signals,
            cancel_file,
            draft: Some(task),
        })
    }
}

#[cfg(all(test, unix))]
mod worker_tests {
    use super::*;

    fn start(root: &Path, ui: &Ui, script: &str, text: String, eof: bool) -> Result<Running> {
        let launcher = Launcher {
            binary: "/bin/sh",
            runtime: root,
            inbox: root.join("inbox.json"),
            session: root.join("session.json"),
            goal: None,
            share: None,
            approval: &Arc::new(AtomicBool::new(false)),
        };
        let args = ["-c".to_owned(), script.to_owned()];
        launcher.start(launcher.lease()?, &args, text.into(), eof, ui, None)
    }

    #[test]
    fn local_worker_features_do_not_carry_over_to_private_or_shared_tasks() -> Result<()> {
        crate::console::flow_tests::isolated(
            None,
            || {
                let root = env::current_dir()?;
                let ui = Ui::new(statusline::ScreenMode::Fullscreen)?;
                let samples = crate::console::dashboard::Samples::default();
                samples.lock().unwrap().debug = true;
                for mode in [
                    "local",
                    "private",
                    "shared",
                    "eof",
                    "private-goal",
                    "command",
                ] {
                    let mut task = Task::from("create a goal to check the result");
                    task.terminal = mode != "shared";
                    task.live_input = true;
                    task.model = Some("fixture".into());
                    let script = match mode {
                        "local" => {
                            task.verification = Some(tempfile::NamedTempFile::new_in(&root)?);
                            let image = tempfile::NamedTempFile::new_in(&root)?;
                            task.images.push((image, "sample.png".into()));
                            task.image_markers.push(Marker {
                                offset: 0,
                                number: 1,
                            });
                            r#"
                                test "$0" = --verify && test -f "$1" || exit 21
                                test "$2:$3:$4:$5" = "--model:fixture:--image:sample.png" || exit 22
                                test "$I_CONSOLE_NET" = debug && test "$I_CONSOLE_BACKGROUND_TERMINAL" = 1 || exit 23
                                test "$I_CONSOLE_GOAL_PROPOSAL" = 1 && test -n "$I_CONSOLE_IMAGE_MARKERS" || exit 24
                                test -n "$I_HARNESS_WORKER_EPOCH" && test -z "$I_CONSOLE_GATE"
                            "#
                        }
                        "eof" => {
                            task.live_input = false;
                            r#"
                                test -z "$I_CONSOLE_BACKGROUND_TERMINAL$I_CONSOLE_QUESTIONS$I_CONSOLE_GOAL_PROPOSAL" || exit 27
                                test "$I_CONSOLE_TOOL_DETAILS" = 1 || exit 28
                                if IFS= read -r line; then exit 29; fi
                            "#
                        }
                        "command" => {
                            task.text = "/status".into();
                            r#"
                                test "$I_CONSOLE_QUESTIONS" = 1 && test -z "$I_CONSOLE_GOAL_PROPOSAL$I_CONSOLE_GOAL_TOOLS"
                            "#
                        }
                        "private" | "private-goal" => {
                            task.goal_tools = mode == "private-goal";
                            task.memory.push("fixture".into());
                            r#"
                                test "$I_CONSOLE_NET" = 1 && test -z "$I_CONSOLE_BACKGROUND_TERMINAL" || exit 25
                                test -z "$I_CONSOLE_GOAL_TOOLS$I_CONSOLE_GOAL_PROPOSAL$I_CONSOLE_IMAGE_MARKERS$I_HARNESS_WORKER_EPOCH"
                            "#
                        }
                        _ => {
                            task.submission = Some(uuid::Uuid::new_v4());
                            task.live_input = false;
                            r#"
                                test "$I_CONSOLE_NET" = 1 && test "$I_CONSOLE_GATE" = 1 || exit 26
                                test -n "$I_CONSOLE_SHARED_TASK" && test -z "$I_CONSOLE_GOAL_PROPOSAL$I_CONSOLE_BACKGROUND_TERMINAL"
                            "#
                        }
                    };
                    let launcher = Launcher {
                        binary: "/bin/sh",
                        runtime: &root,
                        inbox: root.join(format!("{mode}.json")),
                        session: root.join("session.json"),
                        goal: None,
                        share: None,
                        approval: &Arc::new(AtomicBool::new(false)),
                    };
                    let args = ["-c".into(), script.into()];
                    let mut running = launcher.start(
                        launcher.lease()?,
                        &args,
                        task,
                        mode == "eof",
                        &ui,
                        Some(samples.clone()),
                    )?;
                    let deadline = Instant::now() + Duration::from_secs(5);
                    while running.poll()?.is_none() {
                        assert!(Instant::now() < deadline);
                        thread::sleep(Duration::from_millis(5));
                    }
                    assert_eq!(running.poll()?, Some(0), "{mode}");
                    assert!(
                        steering::recover_inputs(&launcher.inbox, &launcher.session)?.is_empty()
                    );
                }
                Ok(())
            },
            |_| {},
        )
    }

    #[test]
    fn failed_framed_submission_releases_lease_and_holds_one_unsent_draft() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let ui = crate::console_ui::tests::decoder();
        let launcher = Launcher {
            binary: "/bin/sh",
            runtime: root,
            inbox: root.join("inbox.json"),
            session: root.join("session.json"),
            goal: None,
            share: None,
            approval: &Arc::new(AtomicBool::new(false)),
        };
        let mut task = Task::from("x".repeat(i_protocol::CONSOLE_TASK_BYTES));
        task.live_input = true;
        let owner = launcher.lease()?;
        let path = owner.path().to_owned();
        let args = ["-c".into(), "exec 0<&-; exit 17".into()];
        let err = launcher
            .start(owner, &args, task, false, &ui, None)
            .err()
            .unwrap();
        assert!(err.to_string().contains("writing console task"), "{err:#}");
        assert!(!path.exists() && !launcher.session.exists());
        let recover = || steering::recover_inputs(&launcher.inbox, &launcher.session);
        let held = recover()?;
        assert_eq!(held.len(), 1);
        assert_eq!(
            held[0]["text"].as_str().unwrap().len(),
            i_protocol::CONSOLE_TASK_BYTES
        );
        assert_eq!(recover()?, held);
        assert!(!steering::has_pending(&launcher.inbox)?);
        Ok(())
    }

    #[test]
    fn terminal_requests_are_rechecked_before_delivering_each_reply() -> Result<()> {
        use crate::console::{commands::work::poll_terminals, lifecycle::Lifecycle};
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let mut ui = crate::console_ui::tests::decoder();
        let script = r#"
            IFS= read -r denied && IFS= read -r listed && IFS= read -r invalid && IFS= read -r stopped || exit 21
            test "$denied" = '"ERROR: terminal not enabled for this task"' || exit 22
            test "$listed" = '"Terminals: "' || exit 23
            test "$invalid" = '"ERROR: unknown model terminal"' || exit 24
            test "$stopped" = "$denied" || exit 25
        "#;
        let mut run = Lifecycle::new();
        run.launch(|| start(root, &ui, script, "task".into(), false))?;
        let mut jobs = background::Terminals::default();
        jobs.enable_model();
        let signals = run.current().unwrap().signals.clone();
        let request = |args| {
            *signals.terminal.lock().unwrap() = Some(args);
        };
        let forbidden = json!({"action":"start","command":"echo unexpected > rejected"});
        request(forbidden.clone());
        poll_terminals(&mut ui, &mut jobs, &mut run, root)?;
        run.current_mut().unwrap().draft.as_mut().unwrap().terminal = true;
        request(json!({"action":"list"}));
        poll_terminals(&mut ui, &mut jobs, &mut run, root)?;
        request(json!({"action":"stop","job":1}));
        poll_terminals(&mut ui, &mut jobs, &mut run, root)?;
        run.exiting = true;
        request(forbidden);
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            poll_terminals(&mut ui, &mut jobs, &mut run, root)?;
            if run.poll()?.is_some() {
                break;
            }
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(run.status, 0);
        assert!(signals.terminal.lock().unwrap().is_none());
        assert_eq!(jobs.count(), 0);
        assert!(!root.join("rejected").exists());
        Ok(())
    }

    #[test]
    fn reconnect_preserves_backoff_under_prompts_and_cancellation_releases_lease() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let ui = crate::console_ui::tests::decoder();
        let mut run = start(dir.path(), &ui, "read -r line", "task".into(), false)?;
        let log = console_tools::ToolLog::default();
        let approval = AtomicBool::new(false);
        let send = |events: &str| -> io::Result<_> {
            let frames = format!("\x1ek:{}\x1e", events.replace('|', "\x1e\x1ek:"));
            let mut out = Vec::new();
            relay(
                frames.as_bytes(),
                &mut out,
                &approval,
                Some("k"),
                Some(&run.signals),
            )?;
            assert!(out.is_empty());
            Ok(run.status(false, &log))
        };
        let (label, wait, keep) = send(
            "model|retry:2:response_transport_uncertain:1|retry-done|retry:8:connect_unreachable:2",
        )?;
        assert!(keep && wait.is_none() && run.backing_off());
        assert!(label.contains(&ACTIVITY.uncertain) && label.contains(&ACTIVITY.unreachable));
        assert!(
            send("await-answers")?
                .0
                .contains(&crate::labels::PICKER.waiting)
        );
        assert!(
            run.status(true, &log)
                .0
                .contains(&crate::labels::PICKER.approval)
        );
        let resumed = send("answers-ready|retry:1:rate_limit:1:extra")?;
        assert!(resumed.0.contains("#2") && resumed.0.contains(&ACTIVITY.uncertain));
        assert!(send("retry-done|retry-done")?.1.is_some());
        assert!(!run.backing_off());
        assert!(send("model-done|reads:[1,3]")?.0.contains("1/3"));
        let shell = send("reads-done|shell:90|shell-quiet")?;
        assert!(shell.2 && shell.0.contains("/01:30") && run.timing().tool_running);
        assert!(send("shell-done|tool-name:edit")?.0.contains("edit"));
        assert!(
            send("tool-done:17|verifying")?
                .0
                .contains(&PHASES[Phase::Verifying as usize])
        );
        assert_eq!(run.timing().tool, Some(Duration::from_millis(17)));
        assert_eq!(run.signals.completed_tools.load(Ordering::Relaxed), 0);

        let cancel = run.cancel_file.clone();
        let goal = cancel.with_extension("goal");
        let owner = run._owner.path().to_owned();
        fs::write(&goal, "active")?;
        assert!(owner.exists() && !cancel.exists());
        drop(run.child.inner().stdin.take());
        drop(run);
        assert!(cancel.exists() && !goal.exists() && !owner.exists());
        Ok(())
    }

    #[test]
    fn stalled_reader_cannot_hide_worker_exit_or_hold_the_lease_forever() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let ui = crate::console_ui::tests::decoder();
        let mut run = start(dir.path(), &ui, "exit 17", "task".into(), true)?;
        let owner = run._owner.path().to_owned();
        let cancel = run.cancel_file.clone();
        let (release, reader) = std::sync::mpsc::channel();
        run.readers.push(thread::spawn(move || {
            let _ = reader.recv_timeout(Duration::from_secs(10));
        }));
        let deadline = Instant::now() + Duration::from_secs(5);
        while run.exited.is_none() {
            assert_eq!(run.poll()?, None);
            assert!(Instant::now() < deadline, "worker did not exit");
            thread::sleep(Duration::from_millis(5));
        }
        assert!(owner.exists());
        // Advance only the drain clock, keeping the reader blocked.
        run.exited.as_mut().unwrap().1 -= Duration::from_secs(3);
        assert_eq!(run.poll()?, Some(17));
        drop(run);
        assert!(!owner.exists() && !cancel.exists());
        release.send(())?;
        Ok(())
    }

    #[test]
    fn framed_draft_arrives_once_and_old_or_duplicate_answers_do_not_settle_again() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let ui = crate::console_ui::tests::decoder();
        let script = r#"
            IFS= read -r line || exit 21
            test "$0" = "--console-input-bytes=$((${#line}+1))" || exit 22
            if IFS= read -r extra; then exit 23; fi
            emit() { printf '\036%s:%s\036' "$I_APPROVAL_TOKEN" "$1" >&2; }
            id=11111111111111111111111111111111
            q='async-question:{"id":"11111111111111111111111111111111","question":"Choose","options":["one","two"]}'
            emit "$q"
            emit "$q"
            printf '\036old:async-choice:%s:1\036' "$id" >&2
            emit "async-choice:$id:2"
            emit "async-choice:$id:1"
            emit submission-unknown
        "#;
        let text = "x".repeat(INLINE_TASK_BYTES) + "\n";
        let mut run = start(dir.path(), &ui, script, text, true)?;
        let deadline = Instant::now() + Duration::from_secs(5);
        let code = loop {
            if let Some(code) = run.poll()? {
                break code;
            }
            assert!(Instant::now() < deadline, "worker did not drain");
            thread::sleep(Duration::from_millis(5));
        };
        assert_eq!(code, 0);
        assert!(run.signals.submission_unknown.load(Ordering::Acquire));
        {
            let mut questions = run.signals.questions.lock().unwrap();
            assert_eq!(questions.count(), 0);
            let notice = questions.notice().unwrap();
            assert_eq!(notice.matches("Re: Choose").count(), 1);
            assert!(notice.ends_with("two") && questions.notice().is_none());
        }
        let cancel = run.cancel_file.clone();
        drop(run);
        assert!(!cancel.exists());
        Ok(())
    }
}
