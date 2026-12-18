use super::{Duration, Input, Result, Ui};

#[derive(Default)]
pub(super) struct WakePolicy {
    pub active: bool,
    pub backing_off: bool,
    pub pending_io: bool,
}

impl WakePolicy {
    fn interval(&self, interactive: bool, unfocused: bool) -> Duration {
        Duration::from_millis(
            if interactive && (!self.active || unfocused || self.backing_off) && !self.pending_io {
                1000
            } else if interactive {
                250
            } else if self.backing_off {
                1000
            } else {
                2000
            },
        )
    }
    pub fn next(&self, ui: &mut Ui, interrupt: bool, goal: bool) -> Result<(Option<Input>, bool)> {
        if interrupt {
            return Ok((Some(Input::Escape), false));
        }
        let event = ui.next(self.interval(ui.is_interactive(), ui.unfocused()))?;
        Ok(match event {
            Some(Input::Line(line)) if goal && line.trim() == "/goal pause" => {
                (Some(Input::Escape), false)
            }
            Some(Input::Escape) => (Some(Input::Escape), true),
            other => (other, false),
        })
    }
}
#[test]
fn foreground_work_and_idle_ticks_are_distinct() {
    let mut policy = WakePolicy::default();
    assert_eq!(policy.interval(true, false), Duration::from_secs(1));
    policy.active = true;
    assert_eq!(policy.interval(true, false), Duration::from_millis(250));
    assert_eq!(policy.interval(true, true), Duration::from_secs(1));
}

#[derive(Debug, PartialEq)]
pub(super) enum Intent<'a> {
    Decide(bool),
    Exit,
    Closing,
    FollowUp(&'a str),
    Steer(&'a str),
    Submit,
    Invalid,
}
pub(super) fn route(line: &str, pending: bool, exiting: bool, active: bool) -> Intent<'_> {
    match line {
        "/approve" => Intent::Decide(true),
        "/deny" => Intent::Decide(false),
        "y" | "Y" | "n" | "N" if pending => Intent::Decide(line.eq_ignore_ascii_case("y")),
        "/exit" => Intent::Exit,
        _ if exiting => Intent::Closing,
        _ => {
            if let Some(text) = line.strip_prefix("/queue ") {
                Intent::FollowUp(text)
            } else if let Some(text) = line.strip_prefix("/steer ") {
                Intent::Steer(text)
            } else if crate::console_editor::slash_command(line) {
                Intent::Invalid
            } else if active {
                Intent::Steer(line)
            } else {
                Intent::Submit
            }
        }
    }
}

#[test]
fn commands_do_not_turn_into_conversation_or_implicit_grants() {
    use Intent::*;
    assert_eq!(route("y", false, false, false), Submit);
    assert_eq!(route("y", true, true, true), Decide(true));
    assert_eq!(route("/deny", false, false, false), Decide(false));
    assert_eq!(route("/queue hello", false, false, true), FollowUp("hello"));
    assert_eq!(route("/steer now", false, false, false), Steer("now"));
    assert_eq!(route("now", false, false, true), Steer("now"));
    assert_eq!(route("/bad", false, false, true), Invalid);
    for path in [
        "/Users/test/repos/example.com/检查这个目录？",
        "/Users/test/My Project/\ncheck this",
        "/tmp/file.rs",
    ] {
        assert_eq!(route(path, false, false, false), Submit);
        assert_eq!(route(path, false, false, true), Steer(path));
    }
    assert_eq!(route("/bad /tmp/file", false, false, false), Invalid);
    assert_eq!(route("/bad\n/tmp/file", false, false, false), Invalid);
    assert_eq!(route("/queue later", false, true, true), Closing);
}
