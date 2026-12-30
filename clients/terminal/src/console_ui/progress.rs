use super::*;

impl ProgramStatus {
    fn transition(self, running: bool, approval: bool, choice: bool) -> Self {
        match (running, approval, choice) {
            (true, true, _) => Self::Approval,
            (_, _, true) => Self::Choice,
            (true, _, _) => Self::Working,
            _ if matches!(self, Self::Done | Self::Failed) => self,
            _ => Self::Idle,
        }
    }
}
#[test]
fn completion_persists_until_ack_but_question_clears() {
    use ProgramStatus::*;
    assert_eq!(Done.transition(false, false, false), Done);
    assert_eq!(Choice.transition(false, false, false), Idle);
    assert_eq!(Working.transition(true, true, false), Approval);
    assert_eq!(Approval.transition(true, false, true), Choice);
    assert_eq!(Failed.transition(true, false, false), Working);
}

impl Ui {
    pub fn sync_activity(&mut self, running: bool, approval: bool, choice: bool) -> io::Result<()> {
        self.report_program_status(self.program_status.transition(running, approval, choice))
    }
    pub fn turn_outcome(&mut self, success: bool) -> io::Result<()> {
        self.report_program_status(if success {
            ProgramStatus::Done
        } else {
            ProgramStatus::Failed
        })
    }
    pub fn apply_appearance(&mut self, layout: &crate::statusline::Layout) -> io::Result<()> {
        self.emoji = layout.emoji;
        self.editor.usage.by_name = layout.commands_by_name;
        self.program_title.hide_status = !layout.title_status;
        self.program_title.stop_animation = !layout.title_animation;
        self.alerts.background_bell = layout.background_bell;
        self.alerts.notifications = layout.notifications;
        self.program_title.current = None;
        self.refresh_program_title(false)
    }

    pub(super) fn report_terminal_progress(&mut self, working: bool) -> io::Result<()> {
        if self.mode.is_some() && (working || self.terminal_progress) {
            self.terminal_progress = working;
            self.last_progress_tick = working.then(Instant::now);
            let mut stderr = io::stderr().lock();
            stderr.write_all(if working {
                TERMINAL_PROGRESS_ACTIVE
            } else {
                TERMINAL_PROGRESS_CLEAR
            })?;
            stderr.flush()?;
        }
        Ok(())
    }
    pub fn goal_outcome(&mut self, complete: bool) -> io::Result<()> {
        self.report_status(
            if complete {
                ProgramStatus::Done
            } else {
                ProgramStatus::Failed
            },
            true,
        )
    }
    pub fn report_program_status(&mut self, status: ProgramStatus) -> io::Result<()> {
        self.report_status(status, false)
    }
    fn report_status(&mut self, status: ProgramStatus, goal: bool) -> io::Result<()> {
        if self.mode.is_none() || self.program_status == status {
            return Ok(());
        }
        self.program_status = status;
        let fields = match status {
            ProgramStatus::Idle => "state=idle:app=i",
            ProgramStatus::Working => "state=working:app=i",
            ProgramStatus::Approval => "state=blocked:kind=permission:app=i",
            ProgramStatus::Choice => "state=blocked:kind=question:app=i",
            ProgramStatus::Done => "state=done:app=i",
            ProgramStatus::Failed => "state=idle:app=i",
        };
        if self.unfocused {
            self.alerts
                .notify(status, self.program_title.session.as_deref(), goal)?;
        }
        write!(io::stderr(), "\x1b]7501;{fields}\x1b\\")?;
        io::stderr().flush()
    }
    pub fn session_title(&mut self, title: Option<String>) -> io::Result<()> {
        if self.program_title.session == title {
            return Ok(());
        }
        self.program_title.session = title;
        self.program_title.current = None;
        self.refresh_program_title(false)
    }
    pub fn refresh_program_title(&mut self, animate: bool) -> io::Result<()> {
        let prior = self.program_title.status;
        if self.mode.is_some()
            && let Some(title) = self.program_title.update(
                self.program_status,
                animate && !self.unfocused && self.program_status == ProgramStatus::Working,
                Instant::now(),
            )
        {
            let mut stderr = io::stderr().lock();
            let prefix = match (
                self.program_title.hide_status,
                self.emoji,
                self.program_status,
            ) {
                (true, _, _) | (_, _, ProgramStatus::Idle) => "",
                (_, true, ProgramStatus::Approval) => "🔐 ",
                (_, true, ProgramStatus::Choice) => "❓ ",
                (_, true, ProgramStatus::Done) => "✅ ",
                (_, true, ProgramStatus::Failed) => "❌ ",
                (_, false, ProgramStatus::Choice) => "? ",
                (_, false, ProgramStatus::Approval) => "! ",
                _ => title.strip_suffix('i').unwrap_or(title),
            };
            let name = self.program_title.session.as_deref().unwrap_or("i");
            write!(stderr, "\x1b]0;{prefix}{name}\x07")?;
            stderr.flush()?;
            drop(stderr);
            if matches!(prior, ProgramStatus::Choice)
                || matches!(self.program_status, ProgramStatus::Choice)
            {
                self.clear()?;
                self.draw()?;
            }
        }
        Ok(())
    }
    pub fn clear_program_choice(&mut self) -> io::Result<()> {
        if self.program_status == ProgramStatus::Choice {
            self.report_program_status(ProgramStatus::Idle)?;
        }
        Ok(())
    }
    pub(super) fn acknowledge_completion(&mut self) -> io::Result<()> {
        if matches!(
            self.program_status,
            ProgramStatus::Done | ProgramStatus::Failed
        ) {
            self.report_program_status(ProgramStatus::Idle)?;
        }
        Ok(())
    }
    pub fn approval_pending(&mut self, pending: bool) -> io::Result<()> {
        if self.editor.approval_pending != pending {
            self.clear()?;
            self.editor.approval_pending = pending;
            self.draw()?;
        }
        Ok(())
    }
}

#[test]
fn appearance_change_invalidates_title_but_keeps_session() -> io::Result<()> {
    use crate::statusline::{Layout, Notifications};
    let mut ui = crate::console_ui::tests::decoder();
    ui.session_title(Some("fixture".into()))?;
    ui.program_title.current = Some("i");
    ui.session_title(Some("fixture".into()))?;
    assert_eq!(ui.program_title.current, Some("i"));
    ui.apply_appearance(&Layout {
        emoji: false,
        commands_by_name: true,
        title_animation: false,
        notifications: Notifications {
            question: false,
            ..Default::default()
        },
        ..Default::default()
    })?;
    assert_eq!(ui.program_title.session.as_deref(), Some("fixture"));
    assert!(ui.program_title.current.is_none());
    assert!(ui.program_title.stop_animation && !ui.program_title.hide_status);
    assert!(!ui.emoji && ui.editor.usage.by_name);
    assert!(ui.alerts.background_bell && !ui.alerts.notifications.question);
    ui.apply_appearance(&Layout::default())?;
    assert!(!ui.program_title.stop_animation && ui.alerts.notifications.question);
    assert!(ui.emoji && !ui.editor.usage.by_name);
    Ok(())
}

#[test]
fn noninteractive_activity_keeps_approval_separate_from_progress() -> io::Result<()> {
    let mut ui = crate::console_ui::tests::decoder();
    ui.editor.replace_draft("next task");
    ui.approval_pending(true)?;
    ui.sync_activity(true, true, true)?;
    ui.report_terminal_progress(true)?;
    assert_eq!(ui.program_status, ProgramStatus::Idle);
    assert!(!ui.terminal_progress && ui.last_progress_tick.is_none());
    for success in [false, true] {
        ui.turn_outcome(success)?;
        ui.goal_outcome(success)?;
        assert_eq!(ui.program_status, ProgramStatus::Idle);
        assert!(ui.editor.approval_pending);
    }
    ui.approval_pending(false)?;
    assert!(!ui.editor.approval_pending);
    assert_eq!(ui.draft_text(), "next task");
    Ok(())
}
