use super::*;

impl Ui {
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
    pub fn report_program_status(&mut self, status: ProgramStatus) -> io::Result<()> {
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
        };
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
            && let Some(title) =
                self.program_title
                    .update(self.program_status, animate, Instant::now())
        {
            let mut stderr = io::stderr().lock();
            let prefix = title.strip_suffix('i').unwrap_or(title);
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
        if self.program_status == ProgramStatus::Done {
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
