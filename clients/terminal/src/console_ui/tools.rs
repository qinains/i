use super::*;

impl ToolPanel {
    pub(super) fn hit(&mut self, hit: ToolHit, column: usize) {
        match hit {
            ToolHit::CopyShell(id) => {
                if let Some(command) = self.log.command(id) {
                    self.copy_status =
                        Some((id, crate::clipboard::write_markdown(&command).is_ok()));
                }
            }
            ToolHit::Group => {
                self.open = !self.open;
                if self.open {
                    self.list_page = usize::MAX;
                    self.selected = None;
                }
            }
            ToolHit::Item(id) => {
                self.copy_status = None;
                self.selected = (self.selected != Some(id)).then_some(id);
                self.detail_page = 0;
            }
            ToolHit::Page(current, pages) => {
                self.scroll(current, pages, if column <= 11 { -1 } else { 1 });
            }
        }
    }
    pub(super) fn scroll(&mut self, current: usize, pages: usize, delta: i8) {
        let page = if self.selected.is_some() {
            &mut self.detail_page
        } else {
            &mut self.list_page
        };
        *page = current
            .saturating_add_signed(isize::from(delta))
            .min(pages.saturating_sub(1));
    }
}

impl Ui {
    pub fn mark_tool_input(&mut self, text: &str, queued: bool) -> io::Result<()> {
        let last = self.tools.log.last_number();
        let count = last.saturating_sub(self.tools.previous_turn);
        if count == 0 || self.mode.is_none() && self.history.is_none() {
            return Ok(());
        }
        self.clear()?;
        let labels = &*crate::labels::UI;
        let label = if queued {
            &labels.queued_input
        } else {
            &labels.user_input
        };
        let noun = if count == 1 { "call" } else { "calls" };
        if let Some(id) = self.live_tool_group.take()
            && let Some(history) = &mut self.history
        {
            let mut log = self.tools.log.snapshot_since(self.tools.previous_turn);
            let mut preview = String::new();
            for (index, part) in text.trim().graphemes(true).enumerate() {
                if preview.len() + part.len() > 240 || index >= 60 {
                    preview.push('…');
                    break;
                }
                if part.contains(char::is_control) {
                    preview.push(' ');
                } else {
                    preview.push_str(part);
                }
            }
            log.input_note = Some((label, preview));
            history.update_group(id, format!("  ▸ {count} tool {noun} · ↳ {label}"));
            history.remember_group(id, log);
        } else {
            self.text(&format!("  {count} tool {noun} · ↳ {label}\n"))?;
        }
        // Split the display only: keep step numbering and pending calls intact.
        self.reset_group_view();
        self.draw()
    }

    pub fn tool_events(&mut self, events: VecDeque<serde_json::Value>) -> io::Result<()> {
        if events.is_empty() {
            return Ok(());
        }
        // Keep recording and forwarding events; focus-in draws the latest state.
        let redraw = !self.unfocused && events.iter().any(|e| e["type"] != "lifecycle");
        if redraw {
            self.clear()?;
        }
        for mut event in events {
            if event["type"] == "tool" {
                event["step"] = serde_json::Value::from(self.tools.current_step);
            }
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
                        // Steps label individual calls, not transcript boundaries.
                        self.tools.current_step = step;
                    }
                }
                Some("tool") => {
                    if self.live_tool_group.is_none() && self.history.is_some() {
                        self.finish_tail()?;
                        self.live_tool_group = self.history.as_mut().map(History::new_group);
                    }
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
            .or_else(|| self.inline_saved.as_ref()?.group_log(group))
        else {
            return Ok(false);
        };
        let Ok(log) = log else {
            self.note("[Saved tool details unavailable. Resume to refresh.]")?;
            return Ok(true);
        };
        let panel = ToolPanel {
            log,
            open: true,
            archived: true,
            list_page: usize::MAX,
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
            return self.note("[Turn finished]");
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
            self.text("[Turn finished]\n")?;
        }
        Ok(())
    }
    pub(super) fn reset_tool_view(&mut self) {
        self.archive_live_group();
        self.saved_tools = None;
        self.tools.current_step = 0;
        self.tools.awaiting = None;
        self.reset_group_view();
    }

    fn reset_group_view(&mut self) {
        self.tools.previous_turn = self.tools.log.last_number();
        self.tools.copy_status = None;
        self.tools.open = false;
        self.tools.selected = None;
        self.tools.list_page = 0;
        self.tools.detail_page = 0;
    }

    pub(super) fn archive_live_group(&mut self) {
        if let Some(id) = self.live_tool_group.take()
            && let Some(history) = &mut self.history
        {
            if let Some(label) = self.tools.group_label(false) {
                history.update_group(id, label);
            }
            history.remember_group(id, self.tools.log.snapshot_since(self.tools.previous_turn));
        }
    }
}
