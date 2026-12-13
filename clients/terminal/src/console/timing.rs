use super::{Duration, Path, console_sessions, statusline};

pub(super) fn elapsed_label(seconds: u64) -> String {
    match (seconds / 3600, seconds / 60 % 60, seconds % 60) {
        (0, 0, s) => format!("{s}s"),
        (0, m, s) => format!("{m}m {s:02}s"),
        (h, m, s) => format!("{h}h {m:02}m {s:02}s"),
    }
}
pub(super) fn idle_labels(saved: Duration, last: Option<TurnTiming>) -> [String; 3] {
    last.map_or_else(
        || {
            [
                format!("Session {}", elapsed_label(saved.as_secs())),
                "Turn --".into(),
                "Tool --".into(),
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
            labels[2] = format!("Model {}", elapsed_label(wait.as_secs()));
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
            format!("{status} · Turn {}", elapsed_label(self.elapsed.as_secs()))
        }
    }
    pub(super) fn labels(self, session: Duration) -> [String; 3] {
        let tool = self.tool.map_or_else(
            || "--".into(),
            |duration| {
                if !self.tool_running && duration.as_secs() == 0 {
                    format!("{}ms", duration.as_millis())
                } else {
                    elapsed_label(duration.as_secs())
                }
            },
        );
        [
            format!("Session {}", elapsed_label(session.as_secs())),
            format!("Turn {}", elapsed_label(self.elapsed.as_secs())),
            format!("Tool {tool}"),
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
