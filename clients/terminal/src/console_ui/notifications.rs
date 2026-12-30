use super::*;
use std::{
    env,
    path::Path,
    process::{Command, Stdio},
};

impl Ui {
    pub fn notification_session(&mut self, path: &Path) {
        self.session = Some(path.to_owned());
        let id = path
            .file_stem()
            .and_then(|v| v.to_str())
            .unwrap_or("session");
        self.alerts.notification_session = match id.strip_prefix("console-") {
            Some(id) => format!("Session {}", id.chars().take(8).collect::<String>()),
            None => id.into(),
        };
    }
}

fn event(
    settings: crate::statusline::Notifications,
    status: ProgramStatus,
) -> Option<&'static str> {
    match status {
        ProgramStatus::Done if settings.done => Some("本轮已完成"),
        ProgramStatus::Failed if settings.failed => Some("本轮执行失败"),
        ProgramStatus::Approval if settings.approval => Some("等待操作审批"),
        ProgramStatus::Choice if settings.question => Some("等待你的回答"),
        _ => None,
    }
}

fn message(
    settings: crate::statusline::Notifications,
    status: ProgramStatus,
    goal: bool,
) -> Option<&'static str> {
    let normal = event(settings, status)?;
    if !goal {
        return Some(normal);
    }
    let zh = crate::labels::UI.timing.goal.starts_with('目');
    Some(match (status, zh) {
        (ProgramStatus::Done, true) => "目标已完成",
        (ProgramStatus::Done, false) => "Goal complete",
        (ProgramStatus::Failed, true) => "目标已暂停，请查看 /goal",
        (ProgramStatus::Failed, false) => "Goal paused; check /goal",
        _ => normal,
    })
}

fn title(session: &str) -> String {
    let name: String = session
        .chars()
        .filter(|c| !c.is_control())
        .take(72)
        .collect();
    if name.starts_with("i · ") || name.starts_with("i #") {
        name
    } else {
        format!("i · {name}")
    }
}

fn terminal_notice(program: &str, term: &str, title: &str, message: &str) -> Option<String> {
    if program == "zed" {
        // Zed associates BEL with the originating terminal thread, unlike osascript.
        Some("\x07".into())
    } else if term == "xterm-kitty" || program == "kitty" {
        Some(format!("\x1b]99;a=focus;{title} · {message}\x1b\\"))
    } else if matches!(program, "iterm.app" | "iterm2" | "wezterm" | "ghostty")
        || term == "xterm-ghostty"
    {
        Some(format!("\x1b]9;{title} · {message}\x1b\\"))
    } else {
        None
    }
}

fn host_bell(program: &str, term: &str) -> bool {
    matches!(
        program,
        "apple_terminal"
            | "vscode"
            | "cursor"
            | "windsurf"
            | "warpterminal"
            | "alacritty"
            | "jetbrains-jediterm"
            | "windows_terminal"
            | "tmux"
            | "zellij"
    ) || matches!(term, "alacritty" | "alacritty-direct")
        || term.starts_with("screen")
        || term.starts_with("tmux")
}

#[derive(Default)]
pub(super) struct Alerts {
    pub(super) background_bell: bool,
    pub(super) notifications: crate::statusline::Notifications,
    pub(super) notification_session: String,
}
impl Alerts {
    pub(super) fn notify(
        &self,
        status: ProgramStatus,
        session: Option<&str>,
        goal: bool,
    ) -> io::Result<()> {
        let Some(message) = message(self.notifications, status, goal) else {
            return Ok(());
        };
        if self.notifications.desktop && env::var_os("I_NO_DESKTOP_NOTIFICATIONS").is_none() {
            let title = title(session.unwrap_or(&self.notification_session));
            let program = env::var("TERM_PROGRAM")
                .unwrap_or_default()
                .to_ascii_lowercase();
            let term = env::var("TERM").unwrap_or_default();
            let multiplexed = env::var_os("TMUX").is_some()
                || env::var_os("ZELLIJ").is_some()
                || term.starts_with("screen")
                || term.starts_with("tmux");
            if !multiplexed
                && let Some(sequence) = terminal_notice(&program, &term, &title, message)
            {
                return io::stderr().write_all(sequence.as_bytes());
            }
            if !multiplexed
                && !host_bell(&program, &term)
                && env::var_os("WT_SESSION").is_none()
                && env::var_os("SSH_CONNECTION").is_none()
                && let Some(command) = native(&title, message)
                && send(command, self.background_bell)
            {
                return Ok(());
            }
        }
        if self.background_bell {
            io::stderr().write_all(b"\x07")?;
        }
        Ok(())
    }
}

// Keep desktop services off the input thread. Never pass model text as code.
fn send(mut command: Command, bell: bool) -> bool {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    thread::Builder::new()
        .name("i-notify".into())
        .spawn(move || {
            if let Ok(mut child) = command.spawn() {
                let start = Instant::now();
                loop {
                    match child.try_wait() {
                        Ok(Some(status)) if status.success() => return,
                        Ok(Some(_)) => break,
                        Ok(None) if start.elapsed() < Duration::from_secs(5) => {
                            thread::sleep(Duration::from_millis(100))
                        }
                        _ => {
                            let _ = child.kill();
                            let _ = child.wait();
                            return;
                        }
                    }
                }
            }
            if bell {
                let _ = io::stderr().write_all(b"\x07");
            }
        })
        .is_ok()
}

#[cfg(target_os = "linux")]
fn native(title: &str, message: &str) -> Option<Command> {
    let mut command = Command::new("/usr/bin/notify-send");
    command.args(["--app-name=i", "--", title, message]);
    Some(command)
}

#[cfg(windows)]
fn native(title: &str, message: &str) -> Option<Command> {
    use std::os::windows::process::CommandExt;
    let mut command = Command::new(
        Path::new(&env::var_os("SystemRoot")?)
            .join(r"System32\WindowsPowerShell\v1.0\powershell.exe"),
    );
    command.creation_flags(0x08000000).env("I_ALERT_TITLE",title).env("I_ALERT_BODY",message)
        .args(["-NoProfile","-NonInteractive","-Command", r#"
$ErrorActionPreference='Stop'
$manager=[Windows.UI.Notifications.ToastNotificationManager,Windows.UI.Notifications,ContentType=WindowsRuntime]
$xml=$manager::GetTemplateContent([Windows.UI.Notifications.ToastTemplateType]::ToastText02)
$text=$xml.GetElementsByTagName('text')
$text.Item(0).InnerText=$env:I_ALERT_TITLE
$text.Item(1).InnerText=$env:I_ALERT_BODY
$toast=[Windows.UI.Notifications.ToastNotification,Windows.UI.Notifications,ContentType=WindowsRuntime]::new($xml)
$manager::CreateToastNotifier('{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}\WindowsPowerShell\v1.0\powershell.exe').Show($toast)
"#]);
    Some(command)
}

#[cfg(not(any(target_os = "linux", windows)))]
fn native(_: &str, _: &str) -> Option<Command> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn goal_notifications_follow_preferences_and_leave_approvals_alone() {
        let mut settings = crate::statusline::Notifications::default();
        use ProgramStatus::*;
        assert_eq!(message(settings, Working, true), None);
        assert_ne!(
            message(settings, Done, true),
            message(settings, Done, false)
        );
        assert!(message(settings, Failed, true).unwrap().contains("/goal"));
        assert_eq!(message(settings, Approval, true), event(settings, Approval));
        settings.done = false;
        settings.failed = false;
        assert_eq!(message(settings, Done, true), None);
        assert_eq!(message(settings, Failed, true), None);
    }
    #[test]
    fn terminal_owned_notifications() {
        for program in [
            "apple_terminal",
            "vscode",
            "cursor",
            "warpterminal",
            "alacritty",
            "windows_terminal",
            "jetbrains-jediterm",
            "windsurf",
            "tmux",
            "zellij",
        ] {
            assert!(host_bell(program, "xterm-256color"));
        }
        for program in ["iterm.app", "iterm2", "ghostty", "wezterm"] {
            assert_eq!(
                terminal_notice(program, "", "i", "done").as_deref(),
                Some("\x1b]9;i · done\x1b\\")
            );
        }
        assert!(host_bell("", "screen-256color"));
        #[cfg(target_os = "macos")]
        assert!(native("i", "done").is_none());
    }
    #[test]
    fn notifications_filter_events_and_strip_control_characters() {
        let mut settings = crate::statusline::Notifications::default();
        assert!(event(settings, ProgramStatus::Working).is_none());
        assert!(event(settings, ProgramStatus::Idle).is_none());
        settings.done = false;
        assert!(event(settings, ProgramStatus::Done).is_none());
        assert!(event(settings, ProgramStatus::Failed).is_some());
        let name = title("test\x07\x1b]52;\n");
        assert_eq!(name, "i · test]52;");
        assert_eq!(title("i · notify"), "i · notify");
        assert_eq!(title("i #abc12345"), "i #abc12345");
        assert!(
            terminal_notice("kitty", "", &name, "ok")
                .unwrap()
                .contains("99;a=focus;")
        );
        assert!(
            terminal_notice("wezterm", "", &name, "ok")
                .unwrap()
                .starts_with("\x1b]9;i · ")
        );
        assert!(terminal_notice("other", "", &name, "ok").is_none());
        assert_eq!(
            terminal_notice("zed", "xterm-256color", &name, "ok").as_deref(),
            Some("\x07")
        );
    }
}
