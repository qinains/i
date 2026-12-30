use super::{Duration, Path, console_sessions, statusline};
use crate::labels::UI;

pub(super) fn elapsed_label(seconds: u64) -> String {
    match (
        seconds / 86400,
        seconds / 3600 % 24,
        seconds / 60 % 60,
        seconds % 60,
    ) {
        (0, 0, m, s) => format!("{m:02}:{s:02}"),
        (0, h, m, s) => format!("{h:02}:{m:02}:{s:02}"),
        (d, h, m, s) => format!("{d}{} {h:02}:{m:02}:{s:02}", UI.timing.day),
    }
}
#[derive(Clone, Copy, Default)]
pub(super) struct GoalTimer {
    pub elapsed: Duration,
    pub counts: Option<(usize, usize)>,
    pub status: Option<&'static str>,
}
impl GoalTimer {
    pub fn advance(&mut self, delta: Duration) {
        self.status = None;
        self.elapsed = self.elapsed.saturating_add(delta);
    }
}

pub(super) fn with_goal(
    layout: &statusline::Layout,
    labels: [String; 3],
    timer: Option<GoalTimer>,
) -> Option<Vec<String>> {
    let mut lines = layout.timings(labels)?;
    if let Some(timer) = timer {
        let state = timer.status.unwrap_or_else(super::goal::running_label);
        let counts = match timer.counts {
            Some((done, total)) => format!("({done}/{total} {state})"),
            None => format!("({state})"),
        };
        let position = layout
            .top
            .iter()
            .position(|k| *k == statusline::Top::Session)
            .map_or(0, |i| i + 1);
        lines.insert(
            position,
            format!(
                "{}{counts} {}",
                UI.timing.goal,
                elapsed_label(timer.elapsed.as_secs())
            ),
        );
    }
    Some(lines)
}

pub(super) fn idle_labels(saved: Duration, last: Option<TurnTiming>) -> [String; 3] {
    last.map_or_else(
        || {
            [
                format!("{} {}", UI.scope_session, elapsed_label(saved.as_secs())),
                format!("{} --", UI.timing.turn),
                format!("{} --", UI.timing.tool),
            ]
        },
        |timing| timing.labels(saved),
    )
}

#[derive(Clone, Copy)]
pub(super) struct TurnTiming {
    pub(super) elapsed: Duration,
    pub(super) tool: Option<Duration>,
    pub(super) tool_running: bool,
}
impl TurnTiming {
    pub(super) fn live_labels(self, saved: Duration, model_wait: Option<Duration>) -> [String; 3] {
        let elapsed = self.elapsed.as_secs();
        let session = saved.saturating_add(Duration::from_secs(elapsed / 30 * 30));
        self.phase_labels(session, model_wait)
    }

    pub(super) fn phase_labels(
        self,
        session: Duration,
        model_wait: Option<Duration>,
    ) -> [String; 3] {
        let mut labels = self.labels(session);
        if let Some(wait) = model_wait {
            labels[2] = format!("{} {}", UI.timing.model, elapsed_label(wait.as_secs()));
        }
        labels
    }

    pub(super) fn live_status(
        self,
        status: String,
        top: &[statusline::Top],
        model_wait: Option<Duration>,
    ) -> String {
        if top.contains(&statusline::Top::Turn)
            || ((self.tool_running || model_wait.is_some()) && top.contains(&statusline::Top::Tool))
        {
            status
        } else {
            format!(
                "{status} · {} {}",
                UI.timing.turn,
                elapsed_label(self.elapsed.as_secs())
            )
        }
    }
    pub(super) fn labels(self, session: Duration) -> [String; 3] {
        let tool = self.tool.map_or_else(
            || "--".into(),
            |duration| {
                if !self.tool_running && duration.as_secs() == 0 {
                    format!("{}{}", duration.as_millis(), UI.timing.millisecond)
                } else {
                    elapsed_label(duration.as_secs())
                }
            },
        );
        [
            format!("{} {}", UI.scope_session, elapsed_label(session.as_secs())),
            format!(
                "{} {}",
                UI.timing.turn,
                elapsed_label(self.elapsed.as_secs())
            ),
            format!("{} {tool}", UI.timing.tool),
        ]
    }
}
pub(super) fn remember_turn(
    store: &Path,
    session: &Path,
    total: &mut Duration,
    timing: TurnTiming,
) -> TurnTiming {
    *total = console_sessions::add_elapsed(store, session, timing.elapsed)
        .unwrap_or_else(|_| total.saturating_add(timing.elapsed));
    TurnTiming {
        tool_running: false,
        ..timing
    }
}

#[test]
fn goal_timer_follows_session_and_respects_hidden_header() {
    let mut layout = statusline::Layout::default();
    let labels = ["session".to_owned(), "turn".to_owned(), "phase".to_owned()];
    assert_eq!(with_goal(&layout, labels.clone(), None).unwrap(), labels);
    let active = if UI.timing.goal.starts_with('目') {
        "进行中"
    } else {
        "running"
    };
    let elapsed = Some(GoalTimer {
        elapsed: Duration::from_secs(1299),
        counts: Some((8, 14)),
        status: None,
    });
    assert_eq!(
        with_goal(&layout, labels.clone(), elapsed).unwrap(),
        [
            "session",
            &format!("{}(8/14 {active}) 21:39", UI.timing.goal),
            "turn",
            "phase"
        ]
    );
    for (counts, status, expected) in [
        (Some((1, 14)), Some("已暂停"), "(1/14 已暂停)"),
        (Some((17, 27)), Some("执行受阻"), "(17/27 执行受阻)"),
        (None, Some("执行受阻"), "(执行受阻)"),
        (None, Some("paused"), "(paused)"),
        (Some((0, 3)), Some("预算耗尽"), "(0/3 预算耗尽)"),
        (
            None,
            None,
            if active == "running" {
                "(running)"
            } else {
                "(进行中)"
            },
        ),
    ] {
        let mut timer = GoalTimer {
            elapsed: Duration::from_secs(33207),
            counts,
            status,
        };
        let row = with_goal(&layout, labels.clone(), Some(timer)).unwrap();
        assert_eq!(
            row,
            [
                "session",
                &format!("{}{expected} 09:13:27", UI.timing.goal),
                "turn",
                "phase"
            ]
        );
        timer.advance(Duration::from_secs(1));
        let resumed = with_goal(&layout, labels.clone(), Some(timer)).unwrap();
        assert!(resumed[1].contains(active));
        assert!(resumed[1].ends_with(" 09:13:28"));
        assert!(!resumed[1].contains(status.unwrap_or("()")));
    }
    layout.top.clear();
    assert!(with_goal(&layout, labels, elapsed).is_none());
}
