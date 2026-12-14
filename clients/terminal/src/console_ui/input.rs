use super::*;

impl Ui {
    pub fn next(&mut self, timeout: Duration) -> io::Result<Option<Input>> {
        let timeout = if self.keys.escape_pending() || self.tools.awaiting.is_some() {
            timeout.min(Duration::from_millis(50))
        } else {
            timeout
        };
        if self.mode.is_some()
            && self.markdown
            && !self.unfocused
            && self
                .last_theme_probe
                .is_none_or(|last| self.panel.is_some() && last.elapsed() >= Duration::from_secs(2))
        {
            let mut stderr = io::stderr().lock();
            stderr.write_all(b"\x1b]11;?\x07")?;
            stderr.flush()?;
            self.last_theme_probe = Some(Instant::now());
        }
        if let Some(input) = self.pending.pop_front() {
            return Ok(Some(input));
        }
        if self.closed {
            if matches!(self.input.recv_timeout(timeout), Ok(RawInput::Wake)) {
                self.wake.queued.store(false, Ordering::Release);
            }
            return Ok(None);
        }
        let input = match if self.deferred_keys.is_empty() {
            self.input.recv_timeout(timeout)
        } else {
            Ok(RawInput::Bytes(Vec::new()))
        } {
            Ok(input) => input,
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                self.closed = true;
                return Ok(Some(Input::Eof));
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if self
                    .tools
                    .awaiting
                    .as_ref()
                    .is_some_and(|pointer| pointer.requested.elapsed() > MOUSE_REPORT_TIMEOUT)
                {
                    self.pause_tool_mouse(MouseMode::Selection)?;
                }
                if self.keys.expire_escape() {
                    self.deferred_keys.push(Key::Escape);
                    return Ok(None);
                }
                if self.mode.is_some() && editor_size() != self.size {
                    self.clear()?;
                    self.draw()?;
                }
                return Ok(None);
            }
        };
        match input {
            RawInput::Wake => {
                self.wake.queued.store(false, Ordering::Release);
                return Ok(None);
            }
            RawInput::Line(line) => return Ok(Some(Input::Line(line))),
            RawInput::Eof => {
                self.closed = true;
                return Ok(Some(Input::Eof));
            }
            RawInput::Bytes(bytes) => {
                let mut keys = Vec::new();
                let mut decoded = VecDeque::from(std::mem::take(&mut self.deferred_keys));
                decoded.extend(self.keys.feed(&bytes));
                while let Some(key) = decoded.pop_front() {
                    if matches!(key, Key::ToggleToolMouse | Key::Mouse { .. }) {
                        self.disarm_escape();
                    }
                    match key {
                        Key::ToggleToolMouse if self.mode.is_some() => {
                            if std::env::var_os("I_NO_MOUSE").is_none() {
                                self.clear()?;
                                self.tools.mouse_mode = if self.tools.tracking {
                                    MouseMode::Selection
                                } else {
                                    MouseMode::Interactive
                                };
                                self.draw()?;
                            }
                        }
                        Key::Mouse {
                            column,
                            row,
                            action,
                        } if self.tools.tracking
                            && column > 0
                            && row > 0
                            && editor_size() == self.size =>
                        {
                            if self.tools.awaiting.as_ref().is_none_or(|pointer| {
                                pointer.requested.elapsed() > MOUSE_REPORT_TIMEOUT
                            }) {
                                // A reply describes this draw, even if a later streamed redraw
                                // arrives before we process the terminal's response.
                                self.tools.awaiting = Some(ToolPointer {
                                    action,
                                    column,
                                    row,
                                    requested: Instant::now(),
                                    size: self.size,
                                    caret_offset: self.drawn.row,
                                    hits: self.tools.hits.clone(),
                                    draw_generation: self.tools.draw_generation,
                                });
                                if self.history.is_some()
                                    && let Some(top) =
                                        self.dock.as_ref().and_then(|dock| dock.frame_top)
                                {
                                    decoded.push_front(Key::CursorRow(top + self.drawn.row));
                                } else {
                                    let mut stderr = io::stderr().lock();
                                    stderr.write_all(b"\x1b[6n")?;
                                    stderr.flush()?;
                                }
                            } else if let Some(pointer) = &mut self.tools.awaiting {
                                pointer.merge(self.tools.draw_generation, action, column, row);
                            }
                        }
                        Key::Background(rgb) if self.last_theme_probe.is_some() => {
                            let panel = panel_for_background(rgb);
                            if self.panel.as_ref() != Some(&panel) {
                                self.clear()?;
                                if let Some(history) = &mut self.history {
                                    history.set_panel(panel.clone());
                                }
                                self.panel = Some(panel);
                                self.draw()?;
                            }
                        }
                        Key::Background(_) => {}
                        Key::CursorRow(cursor) => {
                            if let Some(pointer) = self.tools.awaiting.take()
                                && pointer.requested.elapsed() <= MOUSE_REPORT_TIMEOUT
                                && cursor <= pointer.size.1
                                && editor_size() == pointer.size
                            {
                                let index = cursor
                                    .checked_sub(pointer.caret_offset)
                                    .and_then(|first| pointer.row.checked_sub(first));
                                let row = index.and_then(|index| pointer.hits.get(index)).copied();
                                if pointer.action == PointerAction::Click
                                    && row.is_none()
                                    && self.picker.is_none()
                                    && pointer.draw_generation == self.tools.draw_generation
                                    && let Some((group, hit)) = self
                                        .history
                                        .as_ref()
                                        .and_then(|h| h.tool_group_at(pointer.row, pointer.column))
                                {
                                    if let Some(history) = &mut self.history {
                                        history.focus_group(group);
                                    }
                                    if self.live_tool_group == Some(group) {
                                        self.saved_tools = None;
                                        self.tools.hit(hit, pointer.column);
                                        self.draw()?;
                                    } else if self
                                        .saved_tools
                                        .as_ref()
                                        .is_some_and(|(active, _)| *active == group)
                                    {
                                        if matches!(hit, ToolHit::Group) {
                                            self.close_saved_tools()?;
                                        } else {
                                            self.displayed_tools().hit(hit, pointer.column);
                                            self.draw()?;
                                        }
                                    } else if matches!(hit, ToolHit::Group) {
                                        self.open_saved_tools(group)?;
                                    }
                                    continue;
                                }
                                if pointer.action == PointerAction::Click
                                    && row.is_none()
                                    && pointer.draw_generation == self.tools.draw_generation
                                    && let Some(edit_row) = index
                                        .and_then(|index| {
                                            index.checked_sub(self.tools.editor_start)
                                        })
                                        .and_then(|index| self.tools.editor_hits.get(index))
                                    && let Some(offset) =
                                        clicked_offset(edit_row, pointer.column - 1)
                                {
                                    self.clear()?;
                                    self.editor.cursor = offset;
                                    self.editor.align_cursor();
                                    self.draw()?;
                                    continue;
                                }
                                if let PointerAction::Scroll(delta) = pointer.action
                                    && (row.is_none() || !self.displayed_tools().open)
                                {
                                    if let Some(history) = &mut self.history {
                                        history.scroll(-isize::from(delta) * 3);
                                        self.draw()?;
                                        continue;
                                    }
                                    // Mouse reporting is global in a terminal. Give subsequent
                                    // wheel events back to the terminal's own scrollback.
                                    self.pause_tool_mouse(MouseMode::Scrollback)?;
                                    continue;
                                }
                                let Some((hit, width)) = row else {
                                    continue;
                                };
                                match pointer.action {
                                    PointerAction::Click if pointer.column <= width => {
                                        if let Some(hit) = hit {
                                            self.clear()?;
                                            if matches!(hit, ToolHit::Group)
                                                && self.close_saved_tools()?
                                            {
                                                continue;
                                            }
                                            self.displayed_tools().hit(hit, pointer.column);
                                            self.draw()?;
                                        }
                                    }
                                    PointerAction::Scroll(delta)
                                        if delta != 0 && self.displayed_tools().open =>
                                    {
                                        if let Some(ToolHit::Page(current, pages)) =
                                            pointer.hits.iter().find_map(|(hit, _)| {
                                                hit.filter(|hit| matches!(hit, ToolHit::Page(..)))
                                            })
                                        {
                                            let target = current
                                                .saturating_add_signed(isize::from(delta))
                                                .min(pages - 1);
                                            if target != current {
                                                self.clear()?;
                                                self.displayed_tools()
                                                    .scroll(current, pages, delta);
                                                self.draw()?;
                                            }
                                        }
                                    }
                                    _ => {}
                                }
                            }
                        }
                        Key::Mouse { .. } => {}
                        key => keys.push(key),
                    }
                }
                if keys.is_empty() {
                    return Ok(None);
                }
                self.clear()?;
                let mut keys = keys.into_iter();
                while let Some(key) = keys.next() {
                    if let Key::Focus(focused) = key {
                        self.unfocused = !focused;
                        if focused {
                            self.last_theme_probe = None;
                            self.acknowledge_completion()?;
                        }
                        continue;
                    }
                    if key != Key::Escape {
                        self.disarm_escape();
                        if self.tools.mouse_mode != MouseMode::Interactive {
                            self.tools.mouse_mode = MouseMode::Selection;
                        }
                    }
                    if matches!(key, Key::PageUp | Key::PageDown)
                        && let Some(history) = &mut self.history
                    {
                        history.page(if key == Key::PageUp { 1 } else { -1 });
                        continue;
                    }
                    self.acknowledge_completion()?;
                    if let Some(picker) = &mut self.picker {
                        match key {
                            Key::Previous => {
                                picker.selected = picker.selected.saturating_sub(1);
                                continue;
                            }
                            Key::Next => {
                                picker.selected =
                                    (picker.selected + 1).min(picker.options.len() - 1);
                                continue;
                            }
                            Key::Enter if self.editor.text.is_empty() => {
                                self.pending.push_back(Input::Picked(
                                    picker.kind,
                                    picker.options[picker.selected].1.clone(),
                                ));
                                break;
                            }
                            _ => {}
                        }
                    }
                    if matches!(key, Key::Backspace | Key::Delete)
                        && let Some((start, end)) = self
                            .images
                            .iter()
                            .filter_map(|(token, _)| {
                                self.editor
                                    .text
                                    .match_indices(token)
                                    .find_map(|(start, _)| {
                                        let end = start + token.len();
                                        ((matches!(key, Key::Backspace)
                                            && end == self.editor.cursor)
                                            || (matches!(key, Key::Delete)
                                                && start == self.editor.cursor))
                                            .then_some((start, end))
                                    })
                            })
                            .next()
                    {
                        self.editor.text.replace_range(start..end, "");
                        self.editor.cursor = start;
                        self.editor.align_cursor();
                        continue;
                    }
                    if key == Key::Escape {
                        self.tools.mouse_mode = MouseMode::Auto;
                        let completing =
                            self.picker.is_none() && !self.editor.suggestions().is_empty();
                        self.editor.completion_key(&key);
                        if completing {
                            self.disarm_escape();
                            continue;
                        }
                        self.pending.push_back(Input::Escape);
                        self.deferred_keys.extend(keys);
                        break;
                    }
                    if self.picker.is_none() && self.editor.completion_key(&key) {
                        continue;
                    }
                    match key {
                        Key::Cancel => {
                            self.pending.clear();
                            self.pending.push_back(Input::Cancel);
                            break;
                        }
                        Key::Eof if self.editor.text.is_empty() => {
                            self.closed = true;
                            self.pending.push_back(Input::Eof);
                            break;
                        }
                        Key::Enter => {
                            if let Some(history) = &mut self.history {
                                history.follow();
                            }
                            let visible = self.editor.text.clone();
                            let tokens = self
                                .images
                                .iter()
                                .map(|(token, _)| token.as_str())
                                .collect::<Vec<_>>();
                            let (caption, positions) = self.editor.submit_with_images(&tokens);
                            self.echo_submission(&visible)?;
                            let mut staged = self
                                .images
                                .drain(..)
                                .map(|(_, bytes)| Some(bytes))
                                .collect::<Vec<_>>();
                            let (images, markers): (Vec<_>, Vec<_>) = positions
                                .into_iter()
                                .map(|(index, marker)| (staged[index].take().unwrap(), marker))
                                .unzip();
                            self.pending.push_back(if images.is_empty() {
                                Input::Line(caption)
                            } else {
                                Input::Attachments {
                                    line: caption,
                                    images,
                                    markers,
                                }
                            });
                        }
                        Key::Clipboard => self.pending.push_back(Input::Clipboard),
                        Key::TooLong => {
                            self.finish_tail()?;
                            self.text("[input exceeds 64 KiB; paste rejected]\n")?;
                        }
                        Key::Text(text) => {
                            if !self.editor.insert(&text) {
                                self.finish_tail()?;
                                self.text("[input exceeds 64 KiB; insertion rejected]\n")?;
                            }
                        }
                        Key::Paste(text) => {
                            if !self.editor.paste(&text) {
                                self.finish_tail()?;
                                self.text("[input exceeds 64 KiB; paste rejected]\n")?;
                            }
                        }
                        key => self.editor.edit(key),
                    }
                }
                self.draw()?;
            }
        }
        Ok(self.pending.pop_front())
    }
}
