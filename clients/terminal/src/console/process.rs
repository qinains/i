use super::*;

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
    pub(super) question: Mutex<super::dialogue::Pending>,
    pub(super) terminal: Mutex<Option<Value>>,
    pub(super) tool_views: Mutex<VecDeque<Value>>,
    pub(super) net: Option<super::dashboard::Samples>,
    pub(super) draft_context_limit: AtomicBool,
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
                                } else if matches!(event, b":model" | b":model-done") {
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
impl Running {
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
    pub(super) fn status(&self, approval_pending: bool) -> (String, Option<Duration>) {
        let status = if approval_pending {
            "[Waiting for approval]".into()
        } else if self.signals.question.lock().unwrap().waiting() {
            "[Waiting for your answer | Esc twice stops]".into()
        } else {
            let progress = *self.signals.progress.lock().unwrap();
            match progress {
                Some(RunProgress::Shell { timeout, quiet, .. }) => {
                    let limit = if timeout == 0 {
                        "no limit".into()
                    } else {
                        elapsed_label(timeout)
                    };
                    if quiet {
                        format!(
                            "[Shell · {} | {limit} · Esc ×2]",
                            crate::labels::UI.shell_quiet
                        )
                    } else {
                        format!("[Shell running | {limit}]")
                    }
                }
                Some(RunProgress::Retry {
                    started,
                    delay,
                    stage,
                    attempt,
                }) => {
                    let attempt = attempt.map_or_else(String::new, |n| format!(" #{n}"));
                    format!(
                        "[{stage} retry{attempt} in {} | Esc twice cancels]",
                        elapsed_label(delay.saturating_sub(started.elapsed().as_secs()))
                    )
                }
                None => match *self.signals.tool.lock().unwrap() {
                    Some(ToolClock::Running(_)) => self
                        .signals
                        .tool_name
                        .lock()
                        .unwrap()
                        .as_deref()
                        .map_or_else(
                            || "[Tool running]".into(),
                            |name| format!("[Tool running: {name}]"),
                        ),
                    _ => {
                        if let Some(started) = *self.signals.model_started.lock().unwrap() {
                            return ("[Waiting for model]".into(), Some(started.elapsed()));
                        }
                        "[Working]".into()
                    }
                },
            }
        };
        (status, None)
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

fn retry_progress(text: &str) -> Option<RunProgress> {
    let mut parts = text.split(':');
    let delay = parts.next()?.parse().ok()?;
    let stage = match parts.next() {
        None => "Network",
        Some("connection_setup") => "Connection setup",
        Some("connect_timeout") => "Connect timeout",
        Some("connect_interrupted") => "TLS/proxy interrupted",
        Some("connect_unreachable") => "Connection unreachable",
        Some("auth_signing_keys_unavailable") => "Signing keys unavailable",
        Some("auth_refresh_not_applied") => "Session refresh",
        Some("response_transport_uncertain") => {
            "Model transport interrupted (possible duplicate charge)"
        }
        Some("storage_full") => "Low disk space",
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
        command.arg("--").arg(&task.text);
    }
    Ok(command)
}
pub(super) struct Launcher<'a> {
    pub binary: &'a str,
    pub runtime: &'a Path,
    pub approval: &'a Arc<AtomicBool>,
}
impl Launcher<'_> {
    pub fn start(
        &self,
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
        // The kernel releases this per-turn lease even if Drop never runs.
        let owner = tempfile::NamedTempFile::new_in(runtime)?;
        owner.as_file().try_lock()?;
        command.env("I_CONSOLE_OWNER_LEASE", owner.path());
        command.env_remove("I_CONSOLE_NET");
        if net.is_some() {
            command.env("I_CONSOLE_NET", "1");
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
            .stdin(if eof { Stdio::null() } else { Stdio::piped() })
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
