use super::{Duration, Instant, Running};
use crate::labels::ACTIVITY;
use std::collections::VecDeque;

#[derive(Clone, Copy, PartialEq, Eq)]
enum InputState {
    Queued,
    Included,
    Responded,
}

impl InputState {
    fn label(self) -> &'static str {
        match self {
            Self::Queued => &ACTIVITY.queued,
            Self::Included => &ACTIVITY.included,
            Self::Responded => &ACTIVITY.responded,
        }
    }
}

#[derive(Default)]
pub(super) struct QueueFeedback {
    inputs: VecDeque<(String, InputState)>,
    included_at: Option<Instant>,
    followup_at: Option<Instant>,
    pub revision: Option<i64>,
}
impl QueueFeedback {
    pub fn queued(&mut self, id: String) {
        self.inputs.push_back((id, InputState::Queued));
        if self.inputs.len() > 32 {
            self.inputs.pop_front();
        }
    }
    pub fn input_summary(&self, lines: &mut Vec<String>) {
        for (id, state) in &self.inputs {
            lines.push(format!(
                "  @{} · {}",
                id.get(..8).unwrap_or(id),
                state.label()
            ));
        }
    }
    pub fn followup(&mut self) {
        self.followup_at = Some(Instant::now());
    }
    pub fn finished(&mut self) {
        self.followup_at = None;
        self.revision = None;
    }
    pub fn acknowledge(&mut self, task: &Running) {
        let events = std::mem::take(&mut *task.signals.input_events.lock().unwrap());
        for (id, responded) in events {
            self.advance(&id, responded);
        }
    }
    fn advance(&mut self, id: &str, responded: bool) {
        if let Some((_, state)) = self.inputs.iter_mut().find(|(key, _)| key == id)
            && matches!(
                (*state, responded),
                (InputState::Queued, false) | (InputState::Included, true)
            )
        {
            *state = if responded {
                InputState::Responded
            } else {
                InputState::Included
            };
            self.included_at = Some(Instant::now());
        }
    }
    pub fn append_labels(&self, labels: &mut Vec<String>) {
        if let Some(version) = self.revision {
            labels.push(format!("/goal v{version}"));
        }
        let queued = self
            .inputs
            .iter()
            .filter(|(_, s)| *s == InputState::Queued)
            .count();
        if queued > 1 {
            labels.push(format!("{}: {queued}", ACTIVITY.queued));
        } else if queued == 1 {
            labels.push(ACTIVITY.queued.clone());
        } else if self
            .included_at
            .is_some_and(|at| at.elapsed() < Duration::from_secs(4))
            && let Some((_, state)) = self.inputs.back()
        {
            labels.push(state.label().to_owned());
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
    queue.advance("1", false);
    queue.advance("unknown", false);
    let mut labels = Vec::new();
    queue.append_labels(&mut labels);
    assert_eq!(labels, [ACTIVITY.queued.as_str()]);
    queue.advance("2", true);
    queue.advance("2", false);
    labels.clear();
    queue.append_labels(&mut labels);
    assert_eq!(labels, [ACTIVITY.included.as_str()]);
    queue.advance("2", true);
    queue.advance("2", false);
    labels.clear();
    queue.input_summary(&mut labels);
    assert!(labels[0].ends_with(&ACTIVITY.included) && labels[1].ends_with(&ACTIVITY.responded));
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
    pub goal: bool,
    pub goal_timer: Option<super::timing::GoalTimer>,
    pub goal_offset: Duration,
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
            mut goal_timer,
            goal_offset,
            count,
            loading_models,
        } = self;
        let (status, timings) = if let Some(task) = running {
            let timing = task.timing();
            let (status, model_wait, keep_status) = task.status(pending, ui.tool_log());
            #[cfg(unix)]
            let (status, keep_status) =
                if pending && task.draft.as_ref().is_some_and(Task::requires_share_gate) {
                    (format!("{status} · {}", ACTIVITY.share), true)
                } else {
                    (status, keep_status)
                };
            // A live goal ticks every second. Keep its parent session on the same
            // clock so the goal cannot appear longer than the entire session.
            let mut labels = if goal {
                timing.phase_labels(session_elapsed.saturating_add(timing.elapsed), model_wait)
            } else {
                timing.live_labels(session_elapsed, model_wait)
            };
            let (phase, label) = task.phase_label(pending, timing, model_wait);
            labels[2] = label;
            if goal {
                let timer = goal_timer.get_or_insert_default();
                timer.advance(timing.elapsed.saturating_sub(goal_offset));
                timer.status = Some(super::goal::live_label(phase));
            }
            let compact = layout.top.contains(&statusline::Top::Tool) && !keep_status;
            let step = ui.active_step();
            if compact && step > 0 && layout.top.contains(&statusline::Top::Turn) {
                labels[1] = format!(
                    "{}({step}) {}",
                    crate::labels::UI.timing.turn,
                    super::elapsed_label(timing.elapsed.as_secs())
                );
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
        let questions = running.map_or(0, |task| task.signals.questions.lock().unwrap().count());
        ui.pending_question = questions > 0;
        if ui.pending_question {
            labels.insert(
                0,
                format!("? {questions} · Ctrl+O / Shift+Enter · /questions"),
            );
        }
        let mut timings = super::timing::with_goal(layout, timings, goal_timer);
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

#[test]
fn expired_or_evicted_acknowledgements_do_not_revive_goal_notifications() {
    let mut feedback = QueueFeedback::default();
    for i in 0..33 {
        feedback.queued(format!("{i:08}-fixture"));
    }
    feedback.revision = Some(7);
    feedback.followup();
    feedback.advance("00000000-fixture", false);
    assert!(feedback.included_at.is_none());
    let mut lines = Vec::new();
    feedback.input_summary(&mut lines);
    assert_eq!(lines.len(), 32);
    assert_eq!(lines[0], format!("  @00000001 · {}", ACTIVITY.queued));
    lines.clear();
    feedback.append_labels(&mut lines);
    assert_eq!(
        lines,
        [
            "/goal v7".to_owned(),
            format!("{}: 32", ACTIVITY.queued),
            ACTIVITY.followup.clone()
        ]
    );
    for i in 1..=32 {
        feedback.advance(&format!("{i:08}-fixture"), false);
    }
    feedback.advance("00000032-fixture", true);
    feedback.finished();
    lines.clear();
    feedback.append_labels(&mut lines);
    assert_eq!(lines, [ACTIVITY.responded.as_str()]);
    feedback.included_at = Instant::now().checked_sub(Duration::from_secs(5));
    feedback.advance("00000032-fixture", false);
    feedback.advance("00000032-fixture", true);
    lines.clear();
    feedback.append_labels(&mut lines);
    assert!(lines.is_empty());
}

#[cfg(unix)]
#[test]
fn worker_updates_meters_and_wait_states_without_consuming_the_next_draft() -> Result<()> {
    use super::process::{Launcher, Phase};
    use serde_json::json;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    let dir = tempfile::tempdir()?;
    let mut ui = crate::console_ui::tests::decoder();
    ui.apply_draft("next draft")?;
    let approval = Arc::new(AtomicBool::new(false));
    // No model or shell: exercise the real worker handle with a no-op executable.
    let launcher = Launcher {
        binary: if std::path::Path::new("/usr/bin/true").is_file() {
            "/usr/bin/true"
        } else {
            "/bin/true"
        },
        runtime: dir.path(),
        inbox: dir.path().join("inbox.json"),
        session: dir.path().join("session.json"),
        goal: None,
        share: None,
        approval: &approval,
    };
    let mut draft = Task::from("fixture");
    draft.submission = Some(uuid::Uuid::new_v4());
    let task = launcher.start(launcher.lease()?, &[], draft, true, &ui, None)?;
    let signals = &task.signals;
    let mut feedback = QueueFeedback::default();
    feedback.queued("current".into());
    signals.input_events.lock().unwrap().extend([
        ("obsolete".into(), true),
        ("current".into(), false),
        ("current".into(), true),
    ]);
    feedback.acknowledge(&task);
    assert!(signals.input_events.lock().unwrap().is_empty());
    let mut summary = Vec::new();
    feedback.input_summary(&mut summary);
    assert_eq!(summary, [format!("  @current · {}", ACTIVITY.responded)]);

    let mut meters = Meters::default();
    *signals.slots.lock().unwrap() = serde_json::from_value(json!([
        {"label":"cache","paired":1,"responses":1,"bps":5000}
    ]))?;
    *signals.context.lock().unwrap() = Some(serde_json::from_value(json!({
        "used":140,"capacity":1000,"text_sizes":{"system":4,"user":7}
    }))?);
    *signals.resources.lock().unwrap() = Some(serde_json::from_value(json!({
        "requests":2,"priced_responses":1,
        "fold_stats":{"changes":2,"estimated_reduced":145,"estimated_restored":5,"provider_input_pair":[280,140]}
    }))?);
    assert!(meters.observe(&task, false));
    let details = meters.detail();
    assert!(details.contains("~2t (66.7%) · 7 B"));
    assert!(details.contains("~145t"));
    assert!(details.contains("~5t"));
    assert!(details.contains("280 → 140 (-140t)"));
    signals.slots.lock().unwrap().clear();
    assert!(!meters.observe(&task, false));
    assert_eq!(meters.slots.len(), 1);
    assert!(meters.observe(&task, true));
    assert!(meters.slots.is_empty());
    assert!(meters.clear());
    assert!(!meters.clear());

    signals.questions.lock().unwrap().publish(json!({
        "id":i_session::dialogue::question_id(), "question":"Continue?"
    }));
    signals.waiting_answers.store(true, Ordering::Release);
    let render = |ui: &mut Ui, running: Option<&Running>, pending| {
        Activity {
            running,
            pending,
            choice: false,
            backing_off: false,
            session_elapsed: Duration::from_secs(12),
            last_turn: None,
            feedback: &feedback,
            goal: running.is_some(),
            goal_timer: None,
            goal_offset: Duration::ZERO,
            count: 1,
            loading_models: running.is_none(),
        }
        .present(ui, &statusline::Layout::default())
    };
    for (pending, phase) in [(true, Phase::Approval), (false, Phase::Waiting)] {
        render(&mut ui, Some(&task), pending)?;
        assert_eq!(signals.phase_clock.lock().unwrap().unwrap().0, phase);
    }
    assert_eq!(signals.questions.lock().unwrap().count(), 1);
    drop(task);
    assert!(!ui.confirm_escape());
    render(&mut ui, None, false)?;
    assert_eq!(ui.draft_text(), "next draft");
    Ok(())
}
