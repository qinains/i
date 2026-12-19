use super::*;
use crate::labels::{ACTIVITY, PHASES};

#[derive(Clone, Copy)]
pub(crate) enum RunProgress {
    Shell {
        started: Instant,
        timeout: u64,
        quiet: bool,
    },
    Retry {
        started: Instant,
        delay: u64,
        stage: &'static str,
        attempt: Option<u32>,
    },
}

#[derive(Default)]
pub(crate) struct RunSignals {
    pub(super) completed_tools: std::sync::atomic::AtomicUsize,
    pub(super) included: Mutex<Vec<String>>,
    pub(crate) progress: Mutex<Option<RunProgress>>,
    pub(crate) slots: Mutex<Vec<statusline::Slot>>,
    pub(crate) context: Mutex<Option<statusline::ContextMeter>>,
    pub(crate) resources: Mutex<Option<statusline::Resources>>,
    pub(crate) tool: Mutex<Option<ToolClock>>,
    pub(super) tool_name: Mutex<Option<String>>,
    pub(super) gate: Mutex<Option<String>>,
    pub(super) model_started: Mutex<Option<Instant>>,
    pub(super) compacting: AtomicBool,
    pub(super) writing: AtomicBool,
    pub(super) written: std::sync::atomic::AtomicUsize,
    pub(super) phase_clock: Mutex<Option<(Phase, Instant)>>,
    pub(super) question: Mutex<super::dialogue::Pending>,
    pub(super) terminal: Mutex<Option<Value>>,
    pub(super) tool_views: Mutex<VecDeque<Value>>,
    pub(super) net: Option<super::dashboard::Samples>,
    pub(super) draft_context_limit: AtomicBool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Phase {
    Thinking,
    Writing,
    Running,
    Compacting,
    Retrying,
    Approval,
    Waiting,
    Reading,
    Editing,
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
                                approval.store(true, Ordering::Release);
                            } else if let Some(signals) = signals {
                                if let Some(raw) = event.strip_prefix(b":gate:") {
                                    *signals.gate.lock().unwrap() =
                                        serde_json::from_slice(raw).ok();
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
                                    signals.writing.store(false, Ordering::Release);
                                    signals.written.store(0, Ordering::Release);
                                    *signals.model_started.lock().unwrap() =
                                        (event == b":model").then(Instant::now);
                                } else if matches!(event, b":shell-done" | b":retry-done") {
                                    *signals.progress.lock().unwrap() = None;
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
                                    .and_then(retry_progress)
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
                                } else if event == b":question-done" {
                                    *signals.question.lock().unwrap() = Default::default();
                                } else if let Some(question) = event
                                    .strip_prefix(b":question:")
                                    .and_then(|data| serde_json::from_slice::<Value>(data).ok())
                                {
                                    signals.question.lock().unwrap().publish(question);
                                } else if let Some(id) = event
                                    .strip_prefix(b":included:")
                                    .and_then(|s| std::str::from_utf8(s).ok())
                                {
                                    signals.included.lock().unwrap().push(id.into());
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
                                    let mut views = signals.tool_views.lock().unwrap();
                                    if views.len() < console_tools::LIMIT * 2 {
                                        views.push_back(view);
                                    }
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
    fn phase(&self, approval: bool, tool_running: bool) -> Phase {
        if approval {
            Phase::Approval
        } else if self.question.lock().unwrap().waiting() {
            Phase::Waiting
        } else if matches!(
            *self.progress.lock().unwrap(),
            Some(RunProgress::Retry { .. })
        ) {
            Phase::Retrying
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
    assert!(matches!(send("compacting"), Phase::Compacting));
    assert!(matches!(signals.phase(true, true), Phase::Approval));
    send("compacting-done");
    assert!(matches!(send("model"), Phase::Thinking));
}

impl Running {
    pub(super) fn phase_label(
        &self,
        approval: bool,
        timing: TurnTiming,
        wait: Option<Duration>,
    ) -> String {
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
        if phase == Phase::Writing && written > 0 {
            format!("{label} · {written} {}", crate::labels::UI.chars)
        } else {
            label
        }
    }
    pub(super) fn show_tools(&self, ui: &mut Ui) -> Result<()> {
        let events = std::mem::take(&mut *self.signals.tool_views.lock().unwrap());
        Ok(ui.tool_events(events)?)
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
    pub(super) fn status(&self, approval_pending: bool) -> (String, Option<Duration>, bool) {
        let mut keep_status = false;
        let status = if approval_pending {
            format!("[{}]", crate::labels::PICKER.approval)
        } else if self.signals.question.lock().unwrap().waiting() {
            format!("[{}]", crate::labels::PICKER.waiting)
        } else {
            let progress = *self.signals.progress.lock().unwrap();
            match progress {
                Some(RunProgress::Shell { timeout, quiet, .. }) => {
                    let limit = if timeout == 0 {
                        ACTIVITY.unlimited.clone()
                    } else {
                        elapsed_label(timeout)
                    };
                    if quiet {
                        keep_status = true;
                        format!(
                            "[Shell · {} | {limit} · Esc ×2]",
                            crate::labels::UI.shell_quiet
                        )
                    } else {
                        format!("[Shell · {} | {limit}]", PHASES[Phase::Running as usize])
                    }
                }
                Some(RunProgress::Retry {
                    started,
                    delay,
                    stage,
                    attempt,
                }) => {
                    keep_status = true;
                    let attempt = attempt.map_or_else(String::new, |n| format!(" #{n}"));
                    format!(
                        "[{stage} · {}{attempt} {}{} | Esc ×2]",
                        PHASES[Phase::Retrying as usize],
                        delay.saturating_sub(started.elapsed().as_secs()),
                        crate::labels::UI.timing.second
                    )
                }
                None => {
                    let running = matches!(
                        *self.signals.tool.lock().unwrap(),
                        Some(ToolClock::Running(_))
                    );
                    if running {
                        self.signals
                            .tool_name
                            .lock()
                            .unwrap()
                            .as_deref()
                            .map_or_else(
                                || format!("[{}]", PHASES[Phase::Running as usize]),
                                |name| format!("[{}: {name}]", tool_phase_label(name)),
                            )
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
fn retry_preserves_duplicate_charge_warning_in_current_language() {
    let Some(RunProgress::Retry {
        stage,
        delay,
        attempt,
        ..
    }) = retry_progress("8:response_transport_uncertain:4")
    else {
        panic!("missing retry frame")
    };
    assert_eq!(stage, ACTIVITY.uncertain);
    assert_eq!((delay, attempt), (8, Some(4)));
    assert!(retry_progress("8:unrecognized:4").is_none());
}

fn retry_progress(text: &str) -> Option<RunProgress> {
    let mut parts = text.split(':');
    let delay = parts.next()?.parse().ok()?;
    let stage = match parts.next() {
        None => &ACTIVITY.network,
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
    Some(RunProgress::Retry {
        started: Instant::now(),
        delay,
        stage,
        attempt,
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
pub(super) struct Launcher<'a> {
    pub binary: &'a str,
    pub runtime: &'a Path,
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
        task: Task,
        eof: bool,
        ui: &Ui,
        net: Option<super::dashboard::Samples>,
    ) -> Result<Running> {
        let Self {
            binary,
            runtime,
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
        let mut child = command
            .env_remove("I_SHARE_BACKGROUND")
            .env("I_APPROVAL_TOKEN", &token)
            .env("I_CONSOLE_CANCEL_FILE", &cancel_file)
            .env(steering::INBOX_ENV, runtime.join("inbox.json"))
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
