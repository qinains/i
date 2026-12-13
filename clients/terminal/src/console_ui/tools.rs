use super::*;

impl Ui {
    pub fn tool_events(&mut self, events: VecDeque<serde_json::Value>) -> io::Result<()> {
        if events.is_empty() {
            return Ok(());
        }
        let redraw = events.iter().any(|e| e["type"] != "lifecycle");
        if redraw {
            self.clear()?;
        }
        for mut event in events {
            #[cfg(unix)]
            if let Some(host) = self.publisher.upgrade()
                && let Ok(mut state) = host.lock()
            {
                let _ = state.emit(crate::share::HostEvent::Tool {
                    tool: event.clone(),
                });
            }
            match event["type"].as_str() {
                Some("lifecycle") => continue,
                Some("step") => {
                    if let Some(step) = event["step"].as_u64() {
                        self.tools.current_step = step;
                    }
                }
                Some("tool") => {
                    if self.live_tool_group.is_none() && self.history.is_some() {
                        self.finish_tail()?;
                        self.live_tool_group = self.history.as_mut().map(History::new_group);
                    }
                    event["step"] = serde_json::Value::from(self.tools.current_step);
                    self.tools.log.apply(event);
                }
                _ => {
                    self.tools.log.apply(event);
                }
            }
        }
        if redraw { self.draw() } else { Ok(()) }
    }
    pub fn tool_log(&self) -> &ToolLog {
        &self.tools.log
    }

    pub fn open_saved_tools(&mut self, group: usize) -> io::Result<bool> {
        let Some(log) = self
            .history
            .as_ref()
            .and_then(|history| history.group_log(group))
        else {
            return Ok(false);
        };
        let panel = ToolPanel {
            log,
            open: true,
            archived: true,
            ..ToolPanel::default()
        };
        self.clear()?;
        self.tools.open = false;
        if let Some(history) = &mut self.history {
            history.focus_group(group);
        }
        self.saved_tools = Some((group, panel));
        self.draw()?;
        Ok(true)
    }

    pub fn close_saved_tools(&mut self) -> io::Result<bool> {
        let Some((id, _)) = self.saved_tools.take() else {
            return Ok(false);
        };
        if let Some(history) = &mut self.history {
            history.pin_visible_group(id);
        }
        self.clear()?;
        self.draw()?;
        Ok(true)
    }

    pub(super) fn displayed_tools(&mut self) -> &mut ToolPanel {
        self.saved_tools
            .as_mut()
            .map_or(&mut self.tools, |(_, panel)| panel)
    }
    pub fn interrupt_tools(&mut self) {
        self.tools.log.interrupt_pending();
    }
    pub fn reset_tools(&mut self) -> io::Result<()> {
        self.clear()?;
        self.archive_turn_end()?;
        self.archive_live_group();
        self.tools.log = ToolLog::default();
        self.reset_tool_view();
        self.draw()
    }
    pub fn begin_tool_turn(&mut self) -> io::Result<()> {
        self.clear()?;
        self.archive_turn_end()?;
        self.reset_tool_view();
        self.draw()
    }
    pub fn finish_tool_turn(&mut self) -> io::Result<()> {
        if self.mode.is_none() {
            return self.note("[task finished]");
        }
        self.clear()?;
        self.task_finished = true;
        self.draw()
    }
    pub(super) fn archive_turn_end(&mut self) -> io::Result<()> {
        if std::mem::take(&mut self.task_finished) {
            self.finish_tail()?;
            let count = self
                .tools
                .log
                .last_number()
                .saturating_sub(self.tools.previous_turn);
            if count > 0 && self.live_tool_group.is_none() {
                self.text(&format!(
                    "  {count} tool {}\n",
                    if count == 1 { "call" } else { "calls" }
                ))?;
            }
            self.text("[task finished]\n")?;
        }
        Ok(())
    }
    pub(super) fn reset_tool_view(&mut self) {
        self.archive_live_group();
        self.saved_tools = None;
        self.tools.previous_turn = self.tools.log.last_number();
        self.tools.current_step = 0;
        self.tools.open = false;
        self.tools.selected = None;
        self.tools.list_page = 0;
        self.tools.detail_page = 0;
        self.tools.awaiting = None;
    }

    pub(super) fn archive_live_group(&mut self) {
        if let Some(id) = self.live_tool_group.take()
            && let Some(history) = &mut self.history
        {
            history.remember_group(id, self.tools.log.snapshot_since(self.tools.previous_turn));
        }
    }
    pub(super) fn pause_tool_mouse(&mut self, mode: MouseMode) -> io::Result<()> {
        self.clear()?;
        self.tools.mouse_mode = mode;
        self.draw()
    }
}
