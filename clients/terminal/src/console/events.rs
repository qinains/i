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
// Local suggestions only. Never authorize a write or a second task from a guess.
#[derive(Debug, PartialEq)]
pub(super) enum LiveInput {
    Progress,
    Amendment,
    FollowUp,
    Guide,
}

pub(super) fn live_input(line: &str) -> LiveInput {
    let text = line.trim().trim_end_matches(['?', '？', '。']).trim_end();
    let lower = text.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "进度"
            | "进度如何"
            | "现在进度如何"
            | "目前进度如何"
            | "目前进度"
            | "当前进度"
            | "现在进度"
            | "做到哪了"
            | "做到哪一步了"
            | "还差哪些功能"
            | "目前还差哪些功能"
            | "进度怎么样"
            | "goal status"
            | "progress"
            | "what's the progress"
    ) {
        return LiveInput::Progress;
    }
    if [
        "另一个任务：",
        "新任务：",
        "顺便问一下：",
        "单独任务：",
        "separate task:",
        "new task:",
    ]
    .iter()
    .any(|key| lower.starts_with(key))
    {
        return LiveInput::FollowUp;
    }
    if i_protocol::goal_input::amendment_candidate(line)
        || [
            "补充需求",
            "追加需求",
            "新增需求",
            "修改需求",
            "变更需求",
            "另外也要",
            "另外还要",
            "还要支持",
            "也要支持",
            "同时支持",
            "also support ",
            "additional requirement:",
        ]
        .iter()
        .any(|key| lower.starts_with(key))
        || (text.starts_with("其他") && (text.ends_with("都类似") || text.ends_with("也一样")))
    {
        return LiveInput::Amendment;
    }
    LiveInput::Guide
}

#[test]
fn live_input_is_conservative_about_commands_and_mixed_questions() {
    use LiveInput::*;
    for input in ["现在进度如何？", " Progress? ", "做到哪一步了"] {
        assert_eq!(live_input(input), Progress);
    }
    for input in [
        "其他terminal都类似",
        "其他终端也一样",
        "另外也要支持 iTerm2",
        "修改需求：改为只读",
        "请把测试加入当前目标",
    ] {
        assert_eq!(live_input(input), Amendment);
    }
    for input in ["新任务：跑测试", "Separate task: review"] {
        assert_eq!(live_input(input), FollowUp);
    }
    for input in [
        "现在进度如何？先停止写入",
        "不要增加功能",
        "改用离线测试",
        "其他要求",
        "先停下",
    ] {
        assert_eq!(live_input(input), Guide);
    }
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
