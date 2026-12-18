use super::{Duration, Path, console_sessions, statusline};
use crate::labels::UI;

pub(super) fn elapsed_label(seconds: u64) -> String {
    match (
        seconds / 86400,
        seconds / 3600 % 24,
        seconds / 60 % 60,
        seconds % 60,
    ) {
        (0, 0, 0, s) => format!("{s}{}", UI.timing.second),
        (0, 0, m, s) => format!("{m:02}:{s:02}"),
        (0, h, m, s) => format!("{h:02}:{m:02}:{s:02}"),
        (d, h, m, s) => format!("{d}{} {h:02}:{m:02}:{s:02}", UI.timing.day),
    }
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
