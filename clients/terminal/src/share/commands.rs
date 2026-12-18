use super::{Request, Response, console::directory, local::LocalClient};
use anyhow::{Context, Result, bail, ensure};
use std::{
    collections::{BTreeMap, VecDeque},
    env,
    io::{BufRead, BufReader, Write},
    os::unix::process::CommandExt,
    path::Path,
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

pub(crate) fn background() -> bool {
    env::var_os("I_SHARE_BACKGROUND").is_some()
        && env::args().nth(1).as_deref() == Some("--runtime")
}

fn plugin() -> Result<Command> {
    let path = match env::var_os("I_SHARE_PLUGIN") {
        Some(path) => std::path::PathBuf::from(path),
        None => crate::paths::AppPaths::desktop()?
            .config_dir
            .join("share/main.mjs"),
    };
    ensure!(
        path.is_absolute() && path.is_file(),
        "install the Share plugin or set I_SHARE_PLUGIN to its absolute main.mjs path"
    );
    let mut cmd = Command::new("node");
    cmd.arg(path)
        .env_remove("NODE_OPTIONS")
        .env_remove("NODE_PATH");
    Ok(cmd)
}

fn serve(dir: &Path, mode: &str, interactive: bool) -> Result<Command> {
    let quick = mode == "quick";
    let mode = if quick { "write" } else { mode };
    let client = LocalClient::discover(dir)?;
    let info = client.request(Request::HostInfo)?;
    ensure!(
        matches!(mode, "view" | "write" | "control"),
        "expected view, write or control"
    );
    ensure!(
        interactive
            || mode == "view"
            || matches!(
                info,
                Response::HostInfo {
                    background: true,
                    stopping: false
                }
            ),
        "write invites require an isolated i host NAME"
    );
    if mode == "control" {
        eprintln!(
            "Control link: grants history, tool details, task submission, interruption and one-time approvals. Only share with trusted operators."
        );
    }
    let mut command = plugin()?;
    command
        .arg(if quick { "serve-quick" } else { "serve-paired" })
        .arg(dir)
        .arg(mode);
    Ok(command)
}

#[derive(Default)]
struct Presence {
    online: usize,
    notices: VecDeque<String>,
    trusted: Vec<String>,
    recent: VecDeque<(Instant, usize)>,
}

struct Link {
    child: Child,
    presence: Arc<Mutex<Presence>>,
}

impl Drop for Link {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Link {
    fn open(mut command: Command) -> Result<(Self, String)> {
        let child = command
            .env("I_SHARE_PIPE", "1")
            .env("I_SHARE_PRESENCE", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let mut link = Self {
            child,
            presence: Arc::default(),
        };
        let mut output = BufReader::new(link.child.stdout.take().context("missing share output")?);
        let mut line = String::new();
        output.read_line(&mut line)?;
        // Never echo plugin output: it may contain an invitation or credentials.
        match line.trim() {
            "startup-error:host" => {
                bail!("Share host unavailable; check the local session and host protocol")
            }
            "startup-error:origin" => bail!(
                "invalid Share URL; use https://i.lninl.com/s/ in I_SHARE_URL or share-origin"
            ),
            "startup-error:invite" => {
                bail!("Share invite setup failed; check saved invite origin and file permissions")
            }
            "startup-error:gateway" => {
                bail!("Share gateway connection failed; check network, proxy and WebSocket access")
            }
            _ => {}
        }
        ensure!(
            line.starts_with("https://") || line.starts_with("http://"),
            "unable to start Share; check I_SHARE_URL, saved invite origin and plugin version"
        );
        let presence = link.presence.clone();
        writeln!(
            link.child.stdin.as_mut().context("missing Share pipe")?,
            "/share devices"
        )?;
        std::thread::Builder::new().spawn(move || {
            for event in output.lines().map_while(Result::ok) {
                let Ok(mut state) = presence.lock() else {
                    break;
                };
                if let Some((kind @ ("join" | "rename"), name)) = event.split_once(':') {
                    if !name.trim().is_empty()
                        && name.chars().count() <= 24
                        && !name.contains(char::is_control)
                    {
                        if state.notices.len() >= 16 {
                            state.notices.pop_front();
                        }
                        state.notices.push_back(if kind == "join" {
                            format!("[Share] {name} joined")
                        } else {
                            format!("[Share] Display name changed to {name}")
                        });
                    }
                    continue;
                }
                if let Some(keys) = event.strip_prefix("trusted:") {
                    state.trusted = keys
                        .split(',')
                        .take(32)
                        .filter(|s| s.len() == 20 && s.bytes().all(|b| b.is_ascii_hexdigit()))
                        .map(str::to_owned)
                        .collect();
                    continue;
                }
                let n = match event.as_str() {
                    "+" => state.online + 1,
                    "-" => state.online.saturating_sub(1),
                    _ => continue,
                };
                state.online = n;
                if state.recent.len() == 8 {
                    state.recent.pop_front();
                }
                state.recent.push_back((Instant::now(), n));
            }
        })?;
        Ok((link, line.trim().to_owned()))
    }
}

#[derive(Default)]
pub(crate) struct Bridge {
    links: BTreeMap<String, Link>,
    access: Option<super::Access>,
}
impl Bridge {
    pub fn next_notice(&self) -> Option<String> {
        self.links
            .values()
            .find_map(|link| link.presence.lock().ok()?.notices.pop_front())
    }
    pub fn access(&self) -> Option<super::Access> {
        self.access
    }
    pub fn exit_notice(&mut self) -> Option<&'static str> {
        if self.links.is_empty() {
            return None;
        }
        let mut storage_failure = false;
        self.links.retain(|_, link| match link.child.try_wait() {
            Ok(None) => true,
            Ok(Some(status)) => {
                storage_failure |= status.code() == Some(74);
                false
            }
            Err(_) => false,
        });
        if storage_failure {
            Some(
                "[Share stopped: device trust change not confirmed. Use /share revoke before restarting.]",
            )
        } else {
            (!self.links.contains_key("primary")).then_some("[Share bridge closed]")
        }
    }
    pub fn stop(&mut self) {
        self.access = None;
        self.links.clear();
    }
    pub fn control(&mut self, store: &Path, path: &Path, args: &[&str]) -> Result<String> {
        if args == ["stop"] {
            self.stop();
            return Ok("[sharing stopped]".into());
        }
        let dir = directory(store, path).context("only workspace sessions can be shared")?;
        if let [action @ ("trust" | "untrust"), code] = args {
            ensure!(
                code.len() == 20 && code.bytes().all(|b| b.is_ascii_hexdigit()),
                "compare the 20-character fingerprint on the guest device first"
            );
            ensure!(!self.links.is_empty(), "start /share first");
            for link in self.links.values_mut() {
                let pipe = link.child.stdin.as_mut().context("missing Share pipe")?;
                writeln!(pipe, "/share {action} {}", code.to_ascii_lowercase())?;
            }
            return Ok(format!(
                "[{action} sent to active links; verify on device. Unmatched or expired codes are ignored]"
            ));
        }
        if args == ["devices"] {
            let mut rows = vec!["Share links (online connections; recent counts)".to_owned()];
            for (name, link) in &self.links {
                let p = link
                    .presence
                    .lock()
                    .map_err(|_| anyhow::anyhow!("presence unavailable"))?;
                let recent = p
                    .recent
                    .iter()
                    .map(|(at, n)| format!("{}s ago: {n}", at.elapsed().as_secs()))
                    .collect::<Vec<_>>()
                    .join(", ");
                rows.push(format!("{name}: {} online  {recent}", p.online));
                for code in &p.trusted {
                    rows.push(format!("  trusted {code} · /share untrust {code}"));
                }
            }
            return Ok(rows.join("\n"));
        }
        if let ["revoke", name] = args {
            ensure!(
                *name != "primary" && self.links.remove(*name).is_some(),
                "unknown device; use /share devices"
            );
            return Ok(format!("[revoked {name}]"));
        }
        if let ["device", name] = args {
            ensure!(self.links.contains_key("primary"), "start /share first");
            ensure!(
                !name.is_empty()
                    && name.len() <= 32
                    && name
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')),
                "use 1-32 letters, digits, - or _"
            );
            ensure!(!self.links.contains_key(*name), "device already exists");
            ensure!(self.links.len() < 3, "two secondary links already active");
            let mode = match self.access {
                Some(super::Access::Control) => "control",
                Some(super::Access::Submit) => "write",
                _ => "view",
            };
            let (link, url) = Link::open(serve(&dir, mode, true)?)?;
            self.links.insert(name.to_string(), link);
            return Ok(format!(
                "[Share {mode} · {name} · 1h · /share revoke {name}]\n{url}\n[Compare the device fingerprint, then /share trust CODE]"
            ));
        }
        if args == ["revoke"] {
            self.stop();
            for mode in ["write", "view", "control", "quick"] {
                match std::fs::remove_file(dir.join(format!("invite-{mode}"))) {
                    Ok(()) => (),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
                    Err(e) => return Err(e.into()),
                }
            }
            return Ok("[sharing stopped; all saved invitations for this session revoked]".into());
        }
        let (mode, access, warning) = match args {
            ["view"] => ("view", None, "read-only"),
            [] => (
                "control",
                Some(super::Access::Control),
                "any link holder can read history, submit tasks and approve actions",
            ),
            _ => bail!(
                "usage: /share [view|stop|devices|device NAME|trust CODE|untrust CODE|revoke [NAME]]"
            ),
        };
        let mut command = serve(&dir, mode, true)?;
        command.arg("--link");
        self.stop();
        let (link, line) = Link::open(command)?;
        self.links.insert("primary".into(), link);
        self.access = access;
        Ok(format!(
            "[Share {mode} · {warning} · no pairing · up to 7 days · /share stop invalidates this link]\n{line}"
        ))
    }
}
impl Drop for Bridge {
    fn drop(&mut self) {
        self.stop();
    }
}

pub fn run(args: &[String]) -> Result<i32> {
    if args[0] == "join" {
        ensure!(args.len() <= 2, "usage: i join [URL]");
        let mut cmd = plugin()?;
        cmd.arg("join");
        if let Some(link) = args.get(1) {
            cmd.env("I_SHARE_INVITE", link);
        }
        return Err(cmd.exec().into());
    }
    ensure!(
        (2..=3).contains(&args.len())
            || (args[0] == "host" && args.get(2).is_some_and(|action| action == "bg"))
            || (args[0] == "share"
                && args.len() == 4
                && matches!(args[3].as_str(), "--persistent" | "--revoke")),
        "usage: i host NAME [status|wait|stop] or i share NAME [view|write|control] [--persistent|--revoke]"
    );
    let name = &args[1];
    let path = i_services::workspace_session(&env::current_dir()?, name)?;
    let store = path
        .parent()
        .and_then(Path::parent)
        .context("invalid session path")?;
    let dir = directory(store, &path).context("invalid session name")?;
    let action = args.get(2).map(String::as_str);
    if args[0] == "share" {
        let mode = action.unwrap_or("view");
        if args.get(3).is_some_and(|s| s == "--revoke") {
            ensure!(
                matches!(mode, "view" | "write" | "control" | "quick"),
                "invalid permission"
            );
            std::fs::remove_file(dir.join(format!("invite-{mode}")))
                .context("no saved invitation")?;
            println!("Persistent invitation revoked.");
            return Ok(0);
        }
        let mut cmd = serve(&dir, mode, false)?;
        if mode == "quick" {
            ensure!(
                args.len() == 3,
                "quick links expire after 7 days; do not use --persistent"
            );
            eprintln!(
                "Quick link: anyone with this link can read history and submit tasks for 7 days from creation. No device pairing or approvals."
            );
        }
        if args.len() == 4 {
            cmd.arg("--persistent");
        }
        return Err(cmd.exec().into());
    }
    if let Some(action) = action {
        if action == "bg" {
            let client = LocalClient::discover(&dir)?;
            if matches!(args.get(3).map(String::as_str), Some("pty" | "run")) {
                ensure!(
                    args.len() == 5,
                    "pass the entire shell command as one quoted argument"
                );
            }
            let command = args[3..].join(" ");
            match client
                .request(Request::OwnerTerminal { command })
                .context("terminal response unknown; check bg list before retrying")?
            {
                Response::OwnerTerminal { text } => println!("{text}"),
                Response::Rejected { reason } => bail!("{reason}"),
                _ => bail!("unexpected terminal response"),
            }
            return Ok(0);
        }
        if action == "wait" {
            let client = LocalClient::discover(&dir)?;
            let Response::Status { active_turn, .. } = client.request(Request::Status)? else {
                bail!("host unavailable")
            };
            let Some(turn) = active_turn else {
                println!("idle");
                return Ok(0);
            };
            loop {
                match client.request(Request::WaitTurn { turn })? {
                    Response::Turn { status: None } => continue,
                    Response::Turn {
                        status: Some(status),
                    } => {
                        println!("turn {turn} finished: {status}");
                        return Ok(if status == 0 { 0 } else { 1 });
                    }
                    _ => bail!("turn unavailable; check task status"),
                }
            }
        }
        let request = match action {
            "status" => Request::HostInfo,
            "stop" => Request::StopHost,
            _ => bail!("usage: i host NAME [status|wait|stop]"),
        };
        let result = LocalClient::discover(&dir)?.request(request)?;
        if let Response::Rejected { reason } = result {
            bail!("{reason}");
        }
        println!("{}", serde_json::to_string(&result)?);
        return Ok(0);
    }
    ensure!(
        LocalClient::discover(&dir)
            .and_then(|c| c.request(Request::Status))
            .is_err(),
        "session already hosted"
    );
    let mut child = Command::new(env::current_exe()?)
        .args([
            "--runtime",
            "console",
            "--ask",
            "--no-logo",
            "--session-name",
            name,
        ])
        .env("I_SHARE_BACKGROUND", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()?;
    let deadline = Instant::now() + Duration::from_secs(8);
    while Instant::now() < deadline {
        ensure!(
            child.try_wait()?.is_none(),
            "host stopped during startup; check configuration and session ownership"
        );
        if matches!(
            LocalClient::discover(&dir).and_then(|c| c.request(Request::HostInfo)),
            Ok(Response::HostInfo {
                background: true,
                ..
            })
        ) {
            println!(
                "Host {name} ready. Attach with i start --session-name {name}. Unattended approvals are denied."
            );
            return Ok(0);
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let _ = child.kill();
    let _ = child.wait();
    bail!("host startup timed out")
}

#[test]
fn failed_device_change_warns_before_restarting_share() {
    let mut cmd = Command::new("sh");
    cmd.args(["-c", "echo http://localhost/; read line; exit 74"]);
    let mut link = Link::open(cmd).unwrap().0;
    link.child.wait().unwrap();
    let mut bridge = Bridge::default();
    bridge.links.insert("primary".into(), link);
    assert!(bridge.exit_notice().unwrap().contains("/share revoke"));
    assert!(bridge.links.is_empty());
}

#[test]
fn secondary_link_stops_without_stopping_primary() {
    fn fixture() -> Link {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "echo http://localhost/; echo +; exec cat"]);
        Link::open(cmd).unwrap().0
    }
    let mut bridge = Bridge::default();
    bridge.links.insert("primary".into(), fixture());
    bridge.links.insert("tablet".into(), fixture());
    let deadline = Instant::now() + Duration::from_secs(2);
    while bridge.links["tablet"].presence.lock().unwrap().online == 0 {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    }
    let store = tempfile::tempdir().unwrap();
    let path = store.path().join("sessions/demo.json");
    assert!(
        bridge
            .control(store.path(), &path, &["devices"])
            .unwrap()
            .contains("tablet: 1 online")
    );
    bridge
        .control(store.path(), &path, &["revoke", "tablet"])
        .unwrap();
    assert_eq!(bridge.links.len(), 1);
    assert!(bridge.exit_notice().is_none());
    bridge.stop();
    assert!(bridge.links.is_empty());
}
