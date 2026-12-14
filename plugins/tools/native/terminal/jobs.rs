use super::Action;
use anyhow::{Context, Result, ensure};
use command_group::{CommandGroup, GroupChild};
use portable_pty::{CommandBuilder, MasterPty, PtySize, native_pty_system};
use serde_json::Value;
use std::sync::mpsc::{SyncSender, sync_channel};
use std::{
    collections::VecDeque,
    io::{Read, Write},
    path::Path,
    process::{Command, Stdio},
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

const TAIL: usize = 16384;

#[cfg(unix)]
pub struct Detached {
    pub workspace: std::path::PathBuf,
    pub jobs: Terminals,
}

#[cfg(unix)]
impl i_session::share::DetachedJobs for Detached {
    fn running(&mut self) -> bool {
        self.jobs.poll().is_err() || self.jobs.count() != 0
    }

    fn command(&mut self, host: &mut i_session::share::Host, command: &str) -> Result<String> {
        self.jobs.poll()?;
        if let Some(grant) = command.strip_prefix("share ") {
            return self.jobs.share(host, grant);
        }
        ensure!(
            !matches!(
                command.split_whitespace().next(),
                Some("follow" | "unfollow" | "model")
            ),
            "detached jobs use tail ID; model and follow are local-only"
        );
        self.jobs.command(&self.workspace, command)
    }
}

#[cfg(all(test, unix))]
#[test]
fn model_grants_never_adopt_local_or_revoked_jobs() -> Result<()> {
    use serde_json::json;
    let dir = tempfile::tempdir()?;
    let path = dir.path();
    let mut jobs = Terminals::default();
    jobs.command(path, "pty echo local")?;
    let start = json!({"action":"start","command":"echo model"});
    assert!(jobs.model_request(path, &start).is_err());
    jobs.enable_model();
    jobs.model_request(path, &start)?;
    let tail = |job: u64| json!({"action":"tail","job":job});
    assert!(jobs.model_request(path, &tail(1)).is_err());
    jobs.model_request(path, &tail(2))?;
    jobs.disable_model();
    jobs.enable_model();
    assert!(jobs.model_request(path, &tail(2)).is_err());
    Ok(())
}

#[cfg(all(test, unix))]
#[test]
fn shared_pty_input_is_granted_to_one_job_and_revocable() -> Result<()> {
    use i_session::share::{Access, Request, Response, SessionHost};
    let dir = tempfile::tempdir()?;
    let mut jobs = Terminals::default();
    let path = dir.path();
    let owner = SessionHost::open(path, None)?;
    owner.state()?.foreground_share(Some(Access::Control));
    jobs.command(path, "pty read -r line && echo seen:$line")?;
    jobs.share(&mut *owner.state()?, "1 input")?;
    let dispatch = |req| owner.dispatch(Access::Control, req);
    let Response::Terminal {
        job: 1,
        ticket: Some(ticket),
        ..
    } = dispatch(Request::TerminalTail)?
    else {
        panic!()
    };
    assert_eq!(
        dispatch(Request::TerminalInput {
            ticket,
            line: "hello".into()
        })?,
        Response::Accepted
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let Response::Terminal { text, .. } = dispatch(Request::TerminalTail)? else {
            panic!()
        };
        if text.contains("seen:hello") {
            break;
        }
        ensure!(Instant::now() < deadline, "missing PTY output");
        thread::sleep(Duration::from_millis(10));
    }
    jobs.share(&mut *owner.state()?, "off")?;
    assert!(matches!(
        dispatch(Request::TerminalTail)?,
        Response::Rejected { .. }
    ));
    Ok(())
}

#[cfg(all(test, any(unix, windows)))]
#[test]
fn pty_receives_input_resize_and_one_exit_event() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut jobs = Terminals::default();
    let path = dir.path();
    #[cfg(unix)]
    let (script, expected, blocked) = (
        "pty test -t 0 && test -t 1 && read -r line && stty size && echo result:$line",
        "result:hello world",
        "pty sleep 60",
    );
    #[cfg(windows)]
    let (script, expected, blocked) = (
        "pty set /p I_PTY_TEST= && set I_PTY_TEST",
        "I_PTY_TEST=hello world",
        "pty set /p I_PTY_TEST=",
    );
    jobs.command(path, script)?;
    assert!(jobs.command(path, "send 1 bad\nline").is_err());
    assert!(jobs.command(path, "resize 1 0 0").is_err());
    jobs.command(path, "resize 1 100 30")?;
    jobs.command(path, "send 1 hello world")?;
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut exits = Vec::new();
    loop {
        exits.extend(jobs.poll()?);
        let output = jobs.command(path, "tail 1")?;
        if jobs.count() == 0 && output.contains(expected) {
            #[cfg(unix)]
            assert!(output.contains("30 100"));
            break;
        }
        ensure!(Instant::now() < deadline, "PTY timeout: {output}");
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(exits.len(), 1);
    assert!(jobs.poll()?.is_empty());
    assert!(jobs.command(path, "send 1 stale").is_err());
    jobs.command(path, blocked)?;
    assert!(jobs.command(path, "stop 2")?.contains("stopped"));
    assert_eq!(jobs.count(), 0);
    Ok(())
}
const HELP: &str = "/bg run COMMAND | pty COMMAND | list | tail ID | follow ID | unfollow ID | send ID [TEXT] | resize ID COLS ROWS | stop ID | model on|off | share ID read|input | share off";

enum Process {
    Pipe(GroupChild),
    Pty {
        child: Box<dyn portable_pty::Child + Send + Sync>,
        master: Box<dyn MasterPty + Send>,
        input: Arc<SyncSender<Vec<u8>>>,
    },
}

impl Process {
    fn poll(&mut self) -> Result<Option<String>> {
        Ok(match self {
            Self::Pipe(child) => child.try_wait()?.map(|s| s.to_string()),
            Self::Pty { child, .. } => child.try_wait()?.map(|s| s.to_string()),
        })
    }

    fn stop(&mut self) -> Result<()> {
        if self.poll()?.is_some() {
            return Ok(());
        }
        match self {
            Self::Pipe(child) => {
                child.kill()?;
                child.wait()?;
            }
            Self::Pty { child, .. } => {
                #[cfg(unix)]
                {
                    use nix::{
                        sys::signal::{Signal, killpg},
                        unistd::Pid,
                    };
                    // The PTY child calls setsid before exec and leads its own group.
                    let pid = i32::try_from(child.process_id().context("missing PTY pid")?)?;
                    ensure!(pid > 1, "invalid PTY pid");
                    if let Err(err) = killpg(Pid::from_raw(pid), Signal::SIGKILL)
                        && err != nix::errno::Errno::ESRCH
                    {
                        return Err(err.into());
                    }
                }
                #[cfg(not(unix))]
                child.kill()?;
                child.wait()?;
            }
        }
        Ok(())
    }
}

#[derive(Default)]
pub struct Terminals {
    jobs: VecDeque<Job>,
    next: u64,
    model_enabled: bool,
}

struct Job {
    model_owned: bool,
    id: u64,
    label: String,
    child: Option<Process>,
    status: String,
    tail: Arc<Mutex<Log>>,
    follow: Option<(u64, Instant)>,
}

#[derive(Default)]
struct Log {
    bytes: VecDeque<u8>,
    end: u64,
}

impl Log {
    fn append(&mut self, data: &[u8]) {
        let trim = (self.bytes.len() + data.len()).saturating_sub(TAIL);
        self.bytes.drain(..trim);
        self.bytes.extend(data);
        self.end += data.len() as u64;
    }

    fn since(&mut self, cursor: &mut u64, finished: bool) -> String {
        let unread = self.end.saturating_sub(*cursor);
        let skipped = unread.saturating_sub(self.bytes.len() as u64);
        let start = self.bytes.len().saturating_sub(unread as usize);
        let bytes = &self.bytes.make_contiguous()[start..];
        let len = match std::str::from_utf8(bytes) {
            Err(error) if !finished && error.error_len().is_none() => error.valid_up_to(),
            _ => bytes.len(),
        };
        *cursor = self.end - (bytes.len() - len) as u64;
        let text = printable(&String::from_utf8_lossy(&bytes[..len]));
        if skipped > 0 {
            format!("[{skipped} bytes skipped]\n{text}")
        } else {
            text
        }
    }
}

impl Job {
    fn start_pty(&mut self, workspace: &Path, script: &str) -> Result<()> {
        let pair = native_pty_system().openpty(PtySize {
            rows: 24,
            cols: 80,
            ..Default::default()
        })?;
        let mut cmd = CommandBuilder::new(if cfg!(windows) { "cmd.exe" } else { "/bin/sh" });
        if cfg!(windows) {
            cmd.args(["/D", "/S", "/C", script]);
        } else {
            cmd.args(["-c", script]);
        }
        cmd.cwd(workspace);
        cmd.env("TERM", "dumb");
        let reader = pair.master.try_clone_reader()?;
        let mut writer = pair.master.take_writer()?;
        let (input, rx) = sync_channel::<Vec<u8>>(8);
        let child = pair.slave.spawn_command(cmd)?;
        drop(pair.slave);
        self.child = Some(Process::Pty {
            child,
            master: pair.master,
            input: Arc::new(input),
        });
        capture(reader, self.tail.clone())?;
        thread::Builder::new().spawn(move || {
            // portable-pty opens ConPTY with INHERIT_CURSOR. Supply the origin
            // before any queued input, or ConPTY waits for a terminal's DSR reply.
            #[cfg(windows)]
            if writer.write_all(b"\x1b[1;1R").is_err() {
                return;
            }
            while let Ok(bytes) = rx.recv() {
                if writer
                    .write_all(&bytes)
                    .and_then(|_| writer.flush())
                    .is_err()
                {
                    break;
                }
            }
        })?;
        Ok(())
    }

    fn stop(&mut self) -> Result<()> {
        let child = self.child.as_mut().context("already exited")?;
        child.stop()?;
        self.child = None;
        self.status = "stopped".into();
        Ok(())
    }

    fn describe(&self) -> String {
        format!("#{} {} · {}", self.id, self.status, self.label)
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

fn capture(mut pipe: impl Read + Send + 'static, tail: Arc<Mutex<Log>>) -> Result<()> {
    thread::Builder::new().spawn(move || {
        let mut bytes = [0; 4096];
        while let Ok(n) = pipe.read(&mut bytes) {
            if n == 0 {
                break;
            }
            tail.lock().unwrap().append(&bytes[..n]);
        }
    })?;
    Ok(())
}

fn printable(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_control() || *c == '\n')
        .collect()
}

impl Terminals {
    pub fn model_enabled(&self) -> bool {
        self.model_enabled
    }
    pub fn enable_model(&mut self) {
        self.model_enabled = true;
    }
    pub fn disable_model(&mut self) {
        self.model_enabled = false;
        for job in &mut self.jobs {
            job.model_owned = false;
        }
    }

    // Keep the worker's single pending tool request open, not the UI thread.
    // Revocation and cancellation must immediately release this wait.
    pub fn model_waiting(&self, args: &Value) -> bool {
        self.model_enabled
            && args["action"] == "wait"
            && self.jobs.iter().any(|job| {
                job.model_owned && job.child.is_some() && Some(job.id) == args["job"].as_u64()
            })
    }

    pub fn model_request(&mut self, workspace: &Path, args: &Value) -> Result<String> {
        ensure!(self.model_enabled, "terminal disabled");
        let action = Action::parse(args)?;
        let owned = |id| self.jobs.iter().any(|j| j.id == id && j.model_owned);
        match action {
            Action::Start { command } => {
                let result = self.command(workspace, &format!("pty {command}"))?;
                self.jobs
                    .back_mut()
                    .context("missing terminal")?
                    .model_owned = true;
                Ok(result)
            }
            Action::List {} => Ok(format!(
                "Terminals: {}",
                self.jobs
                    .iter()
                    .filter(|j| j.model_owned)
                    .map(Job::describe)
                    .collect::<Vec<_>>()
                    .join("\n")
            )),
            Action::Send { job, line } if owned(job) => {
                self.command(workspace, &format!("send {job} {line}"))
            }
            Action::Tail { job } | Action::Wait { job } if owned(job) => {
                self.command(workspace, &format!("tail {job}"))
            }
            Action::Stop { job } if owned(job) => self.command(workspace, &format!("stop {job}")),
            _ => anyhow::bail!("unknown model terminal"),
        }
    }
    #[cfg(unix)]
    pub fn share(&self, host: &mut i_session::share::Host, arg: &str) -> Result<String> {
        if arg == "off" {
            host.revoke_terminal();
            return Ok("Terminal sharing disabled".into());
        }
        let (id, mode) = arg
            .split_once(' ')
            .context("/bg share ID read|input or /bg share off")?;
        let id = id.parse::<u64>()?;
        let job = self
            .jobs
            .iter()
            .find(|job| job.id == id)
            .context("unknown terminal")?;
        let input: Option<i_session::share::TerminalInput> = match mode {
            "read" => None,
            "input" => {
                let Some(Process::Pty { input, .. }) = &job.child else {
                    anyhow::bail!("requires a running PTY")
                };
                let weak = Arc::downgrade(input);
                Some(Box::new(move |line| {
                    weak.upgrade()
                        .is_some_and(|tx| tx.try_send(format!("{line}\r").into_bytes()).is_ok())
                }))
            }
            _ => anyhow::bail!("expected read or input"),
        };
        let weak = Arc::downgrade(&job.tail);
        host.grant_terminal(
            id,
            move || {
                let log = weak.upgrade()?;
                let mut log = log.lock().ok()?;
                Some(printable(&String::from_utf8_lossy(
                    log.bytes.make_contiguous(),
                )))
            },
            input,
        )?;
        Ok(format!(
            "Terminal #{id}: {mode} granted to paired controllers; /bg share off to revoke"
        ))
    }

    pub fn count(&self) -> usize {
        self.jobs.iter().filter(|job| job.child.is_some()).count()
    }

    pub fn poll(&mut self) -> Result<Vec<String>> {
        let mut events = Vec::new();
        for job in &mut self.jobs {
            if let Some((cursor, last)) = &mut job.follow
                && last.elapsed() >= Duration::from_millis(250)
            {
                let text = job.tail.lock().unwrap().since(cursor, job.child.is_none());
                if !text.is_empty() {
                    events.push(format!(
                        "[background #{} output]\n{}",
                        job.id,
                        text.trim_end()
                    ));
                }
                *last = Instant::now();
            }
            if let Some(child) = &mut job.child
                && let Some(exit) = child.poll()?
            {
                job.child = None;
                job.status = exit;
                events.push(format!("[background {}]", job.describe()));
            }
        }
        Ok(events)
    }

    pub fn command(&mut self, workspace: &Path, arg: &str) -> Result<String> {
        if matches!(arg, "" | "list") {
            return Ok(if self.jobs.is_empty() {
                format!("No background terminals. {HELP} (local, unsandboxed)")
            } else {
                self.jobs
                    .iter()
                    .map(Job::describe)
                    .collect::<Vec<_>>()
                    .join("\n")
            });
        }
        if let Some(script) = arg
            .strip_prefix("run ")
            .or_else(|| arg.strip_prefix("pty "))
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            ensure!(
                self.count() < 8,
                "eight background terminals already running"
            );
            self.next += 1;
            let mut job = Job {
                model_owned: false,
                id: self.next,
                label: printable(script.lines().next().unwrap())
                    .chars()
                    .take(100)
                    .collect(),
                child: None,
                status: "running".into(),
                tail: Default::default(),
                follow: None,
            };
            if arg.starts_with("pty ") {
                job.start_pty(workspace, script)?;
            } else {
                #[cfg(windows)]
                let mut cmd = Command::new("cmd.exe");
                #[cfg(windows)]
                {
                    use std::os::windows::process::CommandExt;
                    cmd.args(["/D", "/S", "/C"])
                        .raw_arg(format!("\"{script}\""));
                }
                #[cfg(not(windows))]
                let mut cmd = Command::new("/bin/sh");
                #[cfg(not(windows))]
                cmd.args(["-c", script]);
                let mut child = cmd
                    .current_dir(workspace)
                    .stdin(Stdio::null())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .group_spawn()?;
                let stdout = child.inner().stdout.take().unwrap();
                let stderr = child.inner().stderr.take().unwrap();
                job.child = Some(Process::Pipe(child));
                capture(stdout, job.tail.clone())?;
                capture(stderr, job.tail.clone())?;
            }
            if self.jobs.len() >= 16 {
                let index = self
                    .jobs
                    .iter()
                    .position(|job| job.child.is_none())
                    .unwrap();
                self.jobs.remove(index);
            }
            let description = job.describe();
            self.jobs.push_back(job);
            return Ok(description);
        }
        let (action, id) = arg.split_once(' ').context(HELP)?;
        let (id, rest) = id.split_once(' ').unwrap_or((id, ""));
        ensure!(rest.is_empty() || matches!(action, "send" | "resize"), HELP);
        let id = id.trim().trim_start_matches('#').parse::<u64>()?;
        let job = self
            .jobs
            .iter_mut()
            .find(|job| job.id == id)
            .context("unknown terminal")?;
        match action {
            "follow" | "unfollow" => {
                job.follow =
                    (action == "follow").then(|| (job.tail.lock().unwrap().end, Instant::now()));
                Ok(format!("#{id} {action}"))
            }
            "send" => {
                let Some(Process::Pty { input, .. }) = &job.child else {
                    anyhow::bail!("requires a running PTY");
                };
                ensure!(
                    rest.len() <= 4096 && !rest.chars().any(char::is_control),
                    "expected a single line up to 4096 bytes"
                );
                input
                    .try_send(format!("{rest}\r").into_bytes())
                    .map_err(|_| anyhow::anyhow!("terminal input full or closed"))?;
                Ok(format!("#{id} input queued"))
            }
            "resize" => {
                let Some(Process::Pty { master, .. }) = &job.child else {
                    anyhow::bail!("requires a running PTY");
                };
                let (cols, rows) = rest.split_once(' ').context(HELP)?;
                let (cols, rows) = (cols.parse::<u16>()?, rows.parse::<u16>()?);
                ensure!(
                    (1..=512).contains(&cols) && (1..=256).contains(&rows),
                    "invalid terminal size"
                );
                master.resize(PtySize {
                    rows,
                    cols,
                    ..Default::default()
                })?;
                Ok(format!("#{id} {cols}x{rows}"))
            }
            "tail" => {
                let mut tail = job.tail.lock().unwrap();
                Ok(format!(
                    "{}\n{}",
                    job.describe(),
                    printable(&String::from_utf8_lossy(tail.bytes.make_contiguous()))
                ))
            }
            "stop" => {
                job.stop()?;
                Ok(job.describe())
            }
            _ => anyhow::bail!(HELP),
        }
    }
}

#[test]
fn log_handles_utf8_boundaries_and_slow_consumers() {
    let mut log = Log::default();
    let mut cursor = 0;
    log.append(&[0xe4, 0xb8]);
    assert_eq!(log.since(&mut cursor, false), "");
    log.append(&[0xad, 0x1b]);
    assert_eq!(log.since(&mut cursor, false), "中");
    for _ in 0..5 {
        log.append(&[b'x'; 4096]);
    }
    assert!(
        log.since(&mut cursor, false)
            .starts_with("[4096 bytes skipped]")
    );
    assert!(log.since(&mut cursor, false).is_empty());
}
