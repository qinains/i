use super::{Duration, Instant, Running};
use std::collections::HashSet;

#[derive(Default)]
pub(super) struct QueueFeedback {
    queued_inputs: HashSet<String>,
    included_at: Option<Instant>,
    followup_at: Option<Instant>,
}
impl QueueFeedback {
    pub fn queued(&mut self, id: String) {
        self.queued_inputs.insert(id);
    }
    pub fn followup(&mut self) {
        self.followup_at = Some(Instant::now());
    }
    pub fn finished(&mut self) {
        self.followup_at = None;
    }
    pub fn acknowledge(&mut self, task: &Running) {
        let ids = std::mem::take(&mut *task.signals.included.lock().unwrap());
        for id in ids {
            self.include(&id);
        }
    }
    fn include(&mut self, id: &str) {
        if self.queued_inputs.remove(id) {
            self.included_at = Some(Instant::now());
        }
    }
    pub fn append_labels(&self, labels: &mut Vec<String>) {
        if !self.queued_inputs.is_empty() {
            labels.push("Queued for next model request".into());
        } else if self
            .included_at
            .is_some_and(|at| at.elapsed() < Duration::from_secs(4))
        {
            labels.push("Included in context".into());
        }
        if self
            .followup_at
            .is_some_and(|at| at.elapsed() < Duration::from_secs(4))
        {
            labels.push("Queued as a separate turn".into());
        }
    }
}
#[test]
fn included_only_after_all_matching_acks() {
    let mut queue = QueueFeedback::default();
    queue.queued("1".into());
    queue.queued("2".into());
    queue.include("1");
    queue.include("unknown");
    let mut labels = Vec::new();
    queue.append_labels(&mut labels);
    assert_eq!(labels, ["Queued for next model request"]);
    queue.include("2");
    labels.clear();
    queue.append_labels(&mut labels);
    assert_eq!(labels, ["Included in context"]);
}

#[cfg(unix)]
use super::Task;
use super::{Result, TurnTiming, Ui, idle_labels, statusline};

#[derive(Default)]
pub(super) struct Meters {
    pub slots: Vec<statusline::Slot>,
    pub context: Option<statusline::ContextMeter>,
    pub resources: Option<statusline::Resources>,
}
impl Meters {
    pub fn detail(&self) -> String {
        statusline::detail(self.context, self.resources)
    }
    pub fn clear(&mut self) -> bool {
        let old = std::mem::take(self);
        !old.slots.is_empty() || old.context.is_some() || old.resources.is_some()
    }
    pub fn observe(&mut self, task: &Running, finished: bool) -> bool {
        let changed_slots = {
            let report = task.signals.slots.lock().unwrap();
            let changed = (finished || !report.is_empty()) && *report != self.slots;
            if changed {
                self.slots.clone_from(&report);
            }
            changed
        };
        let context = *task.signals.context.lock().unwrap();
        let resources = *task.signals.resources.lock().unwrap();
        let changed = changed_slots || context != self.context || resources != self.resources;
        self.context = context;
        self.resources = resources;
        changed
    }
}

pub(super) struct Activity<'a> {
    pub running: Option<&'a Running>,
    pub pending: bool,
    pub choice: bool,
    pub backing_off: bool,
    pub session_elapsed: Duration,
    pub last_turn: Option<TurnTiming>,
    pub feedback: &'a QueueFeedback,
    pub goal: Option<&'a str>,
    pub count: usize,
    pub loading_models: bool,
}
impl Activity<'_> {
    pub fn present(self, ui: &mut Ui, layout: &statusline::Layout) -> Result<()> {
        let Self {
            running,
            pending,
            choice,
            backing_off,
            session_elapsed,
            last_turn,
            feedback,
            goal,
            count,
            loading_models,
        } = self;
        let (status, timings) = if let Some(task) = running {
            let timing = task.timing();
            let (status, model_wait) = task.status(pending);
            #[cfg(unix)]
            let status = if pending && task.draft.as_ref().is_some_and(Task::requires_share_gate) {
                format!("{status} · Share requires ask")
            } else {
                status
            };
            (
                Some(timing.live_status(status, &layout.top, model_wait)),
                timing.live_labels(session_elapsed, model_wait),
            )
        } else {
            (None, idle_labels(session_elapsed, last_turn))
        };

        let mut labels = status.into_iter().collect::<Vec<_>>();
        if loading_models {
            labels.insert(0, "[Loading models… Esc cancels]".into());
        }
        feedback.append_labels(&mut labels);
        let mut timings = layout.timings(timings);
        if ui.escape_armed() {
            if running.is_some() {
                labels.insert(0, "[Esc again to stop]".into());
            } else {
                // Keep the clickable history rows stationary while confirming.
                timings
                    .get_or_insert_default()
                    .insert(0, "[Esc again to exit]".into());
            }
        }
        if let Some(label) = goal {
            labels.push(label.to_owned());
        }
        if count > 0 {
            labels.push(format!(
                "{count} background terminal{} running · /bg",
                if count == 1 { "" } else { "s" }
            ));
        }
        ui.task_status(
            (!labels.is_empty()).then(|| labels.join(" · ")),
            timings,
            running.is_some() && !pending && !backing_off && !choice,
        )?;
        ui.sync_activity(running.is_some(), pending, choice)?;
        ui.refresh_program_title(!backing_off)?;

        Ok(())
    }
}
