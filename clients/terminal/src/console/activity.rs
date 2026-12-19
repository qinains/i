use super::{Duration, Instant, Running};
use crate::labels::ACTIVITY;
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
            labels.push(ACTIVITY.queued.clone());
        } else if self
            .included_at
            .is_some_and(|at| at.elapsed() < Duration::from_secs(4))
        {
            labels.push(ACTIVITY.included.clone());
        }
        if self
            .followup_at
            .is_some_and(|at| at.elapsed() < Duration::from_secs(4))
        {
            labels.push(ACTIVITY.followup.clone());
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
    assert_eq!(labels, [ACTIVITY.queued.as_str()]);
    queue.include("2");
    labels.clear();
    queue.append_labels(&mut labels);
    assert_eq!(labels, [ACTIVITY.included.as_str()]);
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
pub(super) fn context_breakdown(bytes: [u64; 5]) -> String {
    let tokens = bytes.map(|n| n.div_ceil(4));
    let total = tokens.iter().sum::<u64>();
    let names = &crate::labels::CONTEXT[1..6];
    names
        .iter()
        .zip(bytes)
        .zip(tokens)
        .map(|((name, n), t)| {
            let percent = 100.0 * t as f64 / total.max(1) as f64;
            format!("{name}: ~{t}t ({percent:.1}%) · {n} B")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn context_shares_handle_empty_and_unicode_byte_estimates() {
    assert!(
        context_breakdown([0; 5])
            .lines()
            .all(|l| l.ends_with("~0t (0.0%) · 0 B"))
    );
    assert!(
        context_breakdown([4, 7, 0, 0, 4])
            .lines()
            .nth(1)
            .unwrap()
            .ends_with("~2t (50.0%) · 7 B")
    );
}

impl Meters {
    pub fn detail(&self) -> String {
        let mut detail = statusline::detail(self.context, self.resources);
        let [_, _, _, _, _, _, changes, freed, restored] = &*crate::labels::CONTEXT;
        if let Some(s) = self.context.and_then(|m| m.text_sizes) {
            detail.push('\n');
            detail.push_str(&context_breakdown([
                s.system,
                s.user,
                s.assistant,
                s.tool_arguments,
                s.tool,
            ]));
        }
        if let Some((count, removed, added)) = self.resources.and_then(|r| r.fold_totals()) {
            detail.push_str(&format!("\n{changes} {count}"));
            if let (Some(a), Some(b)) = (removed, added) {
                detail.push_str(&format!(" · {freed} ~{a}t · {restored} ~{b}t"));
            }
        }
        if let Some((before, after)) = self.resources.and_then(|r| r.provider_input_pair()) {
            let label = crate::labels::UI
                .config
                .get("Provider input pair")
                .map_or("Provider input (including new messages)", String::as_str);
            detail.push_str(&format!(
                "\n{label}: {before} → {after} ({:+}t)",
                i128::from(after) - i128::from(before)
            ));
        }
        detail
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
            let (status, model_wait, keep_status) = task.status(pending);
            #[cfg(unix)]
            let (status, keep_status) =
                if pending && task.draft.as_ref().is_some_and(Task::requires_share_gate) {
                    (format!("{status} · {}", ACTIVITY.share), true)
                } else {
                    (status, keep_status)
                };
            let mut labels = timing.live_labels(session_elapsed, model_wait);
            labels[2] = task.phase_label(pending, timing, model_wait);
            let compact = layout.top.contains(&statusline::Top::Tool) && !keep_status;
            let step = ui.active_step();
            if compact && step > 0 {
                if layout.top.contains(&statusline::Top::Turn) {
                    labels[1] = format!(
                        "{}({step}) {}",
                        crate::labels::UI.timing.turn,
                        super::elapsed_label(timing.elapsed.as_secs())
                    );
                } else {
                    labels[2].push_str(&format!(" · {} {step}", crate::labels::UI.timing.step));
                }
            }
            (
                (!compact).then(|| timing.live_status(status, &layout.top, model_wait)),
                labels,
            )
        } else {
            (None, idle_labels(session_elapsed, last_turn))
        };

        let mut labels = status.into_iter().collect::<Vec<_>>();
        if loading_models {
            labels.insert(0, format!("[{}]", ACTIVITY.loading));
        }
        feedback.append_labels(&mut labels);
        let mut timings = layout.timings(timings);
        if running.is_none()
            && let Some(lines) = &mut timings
        {
            lines.retain(|line| !line.starts_with(&format!("{} ", crate::labels::UI.timing.tool)));
        }
        if ui.escape_armed() {
            if running.is_some() {
                labels.insert(0, format!("[{}]", ACTIVITY.stop));
            } else {
                // Keep the clickable history rows stationary while confirming.
                timings
                    .get_or_insert_default()
                    .insert(0, format!("[{}]", ACTIVITY.exit));
            }
        }
        if let Some(label) = goal {
            labels.push(label.to_owned());
        }
        if count > 0 {
            labels.push(format!("{}: {count} · /bg", ACTIVITY.background));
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
