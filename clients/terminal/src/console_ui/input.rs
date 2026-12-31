use super::*;

impl Ui {
    pub fn next(&mut self, timeout: Duration) -> io::Result<Option<Input>> {
        self.poll_local()?;
        self.poll_search()?;
        self.poll_media()?;
        if self.history.as_mut().is_some_and(|h| h.expire_copy()) {
            self.draw()?;
        }
        let timeout = if self.keys.escape_pending()
            || self.tools.awaiting.is_some()
            || self.media.is_some()
        {
            timeout.min(Duration::from_millis(50))
        } else {
            timeout
        };
        if self.mode.is_some() && self.markdown && !self.unfocused && !self.theme_probed {
            let mut stderr = io::stderr().lock();
            stderr.write_all(b"\x1b]11;?\x07")?;
            stderr.flush()?;
            self.theme_probed = true;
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
                    // A missed cursor report invalidates one click, not mouse mode.
                    self.tools.awaiting = None;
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
            RawInput::Line(line) if line.starts_with('!') => {
                self.note("[! commands require a local interactive terminal; nothing sent]")?;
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
                    if self.notes.open
                        && matches!(key, Key::Upgrade | Key::Mouse { .. } | Key::ToggleToolMouse)
                    {
                        continue;
                    }
                    match key {
                        Key::Upgrade if keys.is_empty() && decoded.is_empty() && bytes == [7] => {
                            return Ok(Some(Input::Upgrade));
                        }
                        Key::Upgrade => {}
                        Key::Improve if self.picker.is_none() && !self.editor.approval_pending => {
                            if self.notes.open {
                                keys.push(key);
                                continue;
                            }
                            if self.editor.text.is_empty()
                                && self.images.is_empty()
                                && self.media.is_none()
                                && keys.is_empty()
                            {
                                keys.push(key);
                            } else if bytes == [16] {
                                return Ok(Some(Input::Improve));
                            }
                        }
                        Key::Improve => {}
                        Key::ToggleToolMouse if self.mode.is_some() => {
                            self.dismiss_selection();
                            if std::env::var_os("I_NO_MOUSE").is_none() {
                                self.clear()?;
                                self.tools.mouse_mode = if self.tools.mouse_mode != MouseMode::Auto
                                {
                                    MouseMode::Auto
                                } else if self.tools.tracking {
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
                            match action {
                                PointerAction::Press => {
                                    if self.dismiss_selection() {
                                        self.draw()?;
                                    }
                                    self.tools.press = Some((row, column));
                                    self.tools.pressed_link = self.link_at(row, column);
                                    continue;
                                }
                                PointerAction::Drag => {
                                    self.tools.pressed_link = None;
                                    if matches!(
                                        decoded.front(),
                                        Some(Key::Mouse {
                                            action: PointerAction::Drag,
                                            ..
                                        })
                                    ) {
                                        continue;
                                    }
                                    self.select_to((row, column), false)?;
                                    continue;
                                }
                                PointerAction::Click => {
                                    if self.history.is_none()
                                        && self
                                            .tools
                                            .press
                                            .take()
                                            .is_some_and(|p| p != (row, column))
                                    {
                                        continue;
                                    }
                                    if self.select_to((row, column), true)? {
                                        continue;
                                    }
                                    if let Some(url) = self.tools.pressed_link.take() {
                                        if self.link_at(row, column).as_ref() == Some(&url) {
                                            if url.starts_with("paste:") {
                                                if let Some(history) = &mut self.history {
                                                    history.toggle_paste(&url);
                                                    self.draw()?;
                                                }
                                            } else if let Some(name) = url.strip_prefix("local:") {
                                                let file =
                                                    self.editor.workspace.as_deref().and_then(
                                                        |root| {
                                                            crate::file_link::resolve(root, name)
                                                        },
                                                    );
                                                if !file.is_some_and(|uri| {
                                                    crate::console::open_url(&uri).is_ok()
                                                }) {
                                                    self.inspect("File", "Cannot open file. Check that it exists inside this workspace.")?;
                                                }
                                            } else if crate::console::open_url(&url).is_err() {
                                                self.inspect(
                                                    "Link",
                                                    "Could not open the default browser.",
                                                )?;
                                            }
                                        }
                                        continue;
                                    }
                                }
                                PointerAction::Scroll(_) => {
                                    if self.dismiss_selection() {
                                        self.draw()?;
                                    }
                                }
                            }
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
                                if let Some(top) =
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
                        Key::Background(rgb) if self.theme_probed => {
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
                                    && pointer.draw_generation == self.tools.draw_generation
                                    && let Some(y) = index
                                    && !self.editor.approval_pending
                                    && self.local_shell.is_none()
                                    && self.search.is_none()
                                {
                                    if self.picker.is_none()
                                        && self.inline_changes_hit.as_ref().is_some_and(
                                            |(row, columns)| {
                                                *row == y && columns.contains(&pointer.column)
                                            },
                                        )
                                    {
                                        self.toggle_inline_changes()?;
                                        continue;
                                    }
                                    let action = if let Some(picker) = &self.picker {
                                        if picker.page_bar.is_some() {
                                            self.menu_hits
                                                .as_ref()
                                                .filter(|(rows, _)| rows.contains(&y))
                                                .and_then(|_| picker.page_click(pointer.column))
                                        } else {
                                            self.menu_hits
                                                .as_ref()
                                                .filter(|(rows, _)| rows.contains(&y))
                                                .and_then(|(rows, first)| {
                                                    picker.options.get(first + (y - rows.start))
                                                })
                                                .filter(|(label, _)| {
                                                    pointer.column
                                                        <= 2 + label
                                                            .graphemes(true)
                                                            .map(|c| glyph(c).1)
                                                            .sum::<usize>()
                                                })
                                                .map(|(_, value)| {
                                                    Input::Picked(picker.kind, value.clone())
                                                })
                                        }
                                    } else if self.goal_hit.as_ref().is_some_and(
                                        |(row, columns)| {
                                            *row == y && columns.contains(&pointer.column)
                                        },
                                    ) {
                                        Some(Input::GoalTasks)
                                    } else {
                                        self.footer_hits.at(y, pointer.column).map(Input::Footer)
                                    };
                                    if let Some(action) = action {
                                        self.pending.push_back(action);
                                        continue;
                                    }
                                }
                                if pointer.action == PointerAction::Click
                                    && row.is_none()
                                    && self.picker.is_none()
                                    && pointer.draw_generation == self.tools.draw_generation
                                    && let Some(code) = self
                                        .history
                                        .as_ref()
                                        .and_then(|h| h.code_at(pointer.row, pointer.column))
                                {
                                    if crate::clipboard::write_markdown(&code).is_err() {
                                        self.note("[clipboard unavailable]")?;
                                    } else if let Some(history) = &mut self.history {
                                        history.copied(&code);
                                        self.draw()?;
                                    }
                                    continue;
                                }
                                if pointer.action == PointerAction::Click
                                    && self.back_to_bottom_row.as_ref().is_some_and(
                                        |(row, columns)| {
                                            Some(*row) == index && columns.contains(&pointer.column)
                                        },
                                    )
                                    && pointer.draw_generation == self.tools.draw_generation
                                    && let Some(history) = &mut self.history
                                {
                                    history.follow();
                                    self.draw()?;
                                    continue;
                                }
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
                                    self.editor.place_cursor(offset, &self.images);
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
                                    // Native scrollback is an explicit Ctrl+T choice.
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
                    // Legacy terminals send CR for both Enter and Shift+Enter. Never
                    // steal a draft submission, an approval, or a picker confirmation.
                    let empty_enter = key == Key::Enter
                        && self.pending_question
                        && !self.local_question
                        && self.editor.text.is_empty()
                        && self.images.is_empty()
                        && self.media.is_none();
                    if (key == Key::Questions || empty_enter)
                        && !self.notes.open
                        && self.picker.is_none()
                        && !self.editor.approval_pending
                    {
                        self.pending.push_back(Input::Line("/questions".into()));
                        self.deferred_keys.extend(keys);
                        break;
                    }
                    if key == Key::Questions {
                        continue;
                    }
                    if let Key::Focus(focused) = key {
                        // Mouse-up may be delivered to a different window.
                        self.dismiss_selection();
                        self.unfocused = !focused;
                        if focused {
                            // A terminal or multiplexer can forget reporting across focus changes.
                            self.tools.tracking = false;
                            self.tools.awaiting = None;
                            self.theme_probed = false;
                            self.acknowledge_completion()?;
                        }
                        continue;
                    }
                    if self.notes.open {
                        self.note_key(key);
                        if !self.notes.open {
                            break;
                        }
                        continue;
                    }
                    if key == Key::Improve {
                        self.dismiss_selection();
                        self.note_from_draft();
                        continue;
                    }
                    if self.dismiss_selection() && key == Key::Escape {
                        self.disarm_escape();
                        continue;
                    }
                    if key == Key::Escape && self.tools.mouse_mode == MouseMode::Selection {
                        self.tools.mouse_mode = MouseMode::Auto;
                        self.disarm_escape();
                        continue;
                    }
                    if key != Key::Escape {
                        self.disarm_escape();
                    }
                    if key == Key::PageUp && self.picker.is_none() && self.inline_saved.is_some() {
                        self.show_inline_page()?;
                        continue;
                    }
                    if matches!(key, Key::PageUp | Key::PageDown)
                        && self.picker.is_none()
                        && let Some(history) = &mut self.history
                    {
                        history.page(if key == Key::PageUp { 1 } else { -1 });
                        continue;
                    }
                    if key == Key::Escape
                        && matches!(
                            self.picker_kind(),
                            Some(PickerKind::Inspect | PickerKind::Search | PickerKind::Approval)
                        )
                    {
                        self.close_picker()?;
                        self.disarm_escape();
                        continue;
                    }
                    if (key == Key::HistoryBottom && self.picker.is_none()
                        || key == Key::Escape
                            && self.picker.is_none()
                            // Opening saved details may itself scroll the viewport.
                            // Let the console close that panel before jumping to live output.
                            && self.saved_tools.is_none()
                            && self
                                .history
                                .as_ref()
                                .is_some_and(|history| history.is_scrolled()))
                        && let Some(history) = &mut self.history
                    {
                        history.follow();
                        self.disarm_escape();
                        self.draw()?;
                        continue;
                    }
                    self.acknowledge_completion()?;
                    if let Some(picker) = &mut self.picker {
                        let writing = picker.saved_editor.is_some();
                        match key {
                            Key::Left
                            | Key::Right
                            | Key::Previous
                            | Key::Next
                            | Key::PageUp
                            | Key::PageDown
                                if picker.page_bar.is_some() =>
                            {
                                if let Some(action) = picker.page_action(matches!(
                                    key,
                                    Key::Right | Key::Next | Key::PageDown
                                )) {
                                    self.pending.push_back(action);
                                    self.deferred_keys.extend(keys);
                                    break;
                                }
                                continue;
                            }
                            Key::Tab if picker.kind == PickerKind::Config => continue,
                            Key::Left | Key::Right if picker.kind == PickerKind::Config => {
                                let action = if key == Key::Left {
                                    "scope:prev"
                                } else {
                                    "scope"
                                };
                                self.pending
                                    .push_back(Input::Picked(PickerKind::Config, action.into()));
                                self.deferred_keys.extend(keys);
                                break;
                            }
                            Key::Tab if picker.kind == PickerKind::Preview => {
                                self.pending
                                    .push_back(Input::Picked(PickerKind::Preview, "retry".into()));
                                break;
                            }
                            Key::Escape if writing => {
                                self.editor = picker.saved_editor.take().unwrap();
                                self.disarm_escape();
                                continue;
                            }
                            Key::Previous | Key::Next | Key::PageUp | Key::PageDown if writing => {
                                continue;
                            }
                            Key::Clipboard if writing => continue,
                            Key::Enter if writing => {
                                if let Some(literal) = self.editor.literal_reply() {
                                    self.pending.push_back(Input::Picked(picker.kind, literal));
                                    self.deferred_keys.extend(keys);
                                    break;
                                }
                                self.note("[enter a single-line reply, 1–2048 bytes]")?;
                                continue;
                            }
                            Key::Enter if picker.begin_reply(&mut self.editor) => continue,
                            Key::Previous => {
                                picker.selected = picker.selected.saturating_sub(1);
                                continue;
                            }
                            Key::Next => {
                                picker.selected =
                                    (picker.selected + 1).min(picker.options.len() - 1);
                                continue;
                            }
                            Key::PageUp | Key::PageDown => {
                                picker.selected = if key == Key::PageUp {
                                    picker.selected.saturating_sub(7)
                                } else {
                                    (picker.selected + 7).min(picker.options.len() - 1)
                                };
                                continue;
                            }
                            Key::Enter if self.editor.text.is_empty() || picker.protect_draft => {
                                if picker.kind == PickerKind::Search {
                                    let url = &picker.options[picker.selected].1;
                                    if !url.is_empty() && crate::console::open_url(url).is_err() {
                                        io::stderr().write_all(b"\x07")?;
                                    }
                                    continue;
                                }
                                self.pending.push_back(Input::Picked(
                                    picker.kind,
                                    picker.options[picker.selected].1.clone(),
                                ));
                                break;
                            }
                            _ if matches!(
                                picker.kind,
                                PickerKind::Preview | PickerKind::Improve
                            ) && !matches!(key, Key::Escape | Key::Cancel | Key::Eof) =>
                            {
                                continue;
                            }
                            _ => {}
                        }
                    }
                    if key == Key::Enter && self.picker.is_none() {
                        match self.editor.expand_paste(&self.images) {
                            Ok(true) => continue,
                            Err(message) => {
                                self.note(message)?;
                                continue;
                            }
                            Ok(false) => {}
                        }
                    }
                    if key == Key::Escape && self.media.take().is_some() {
                        self.note("[Capture cancelled]")?;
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
                    if key == Key::Enter
                        && self.picker.is_none()
                        && self.editor.text.starts_with('/')
                        && !self.editor.hidden_local_command()
                        && self.images.is_empty()
                    {
                        self.editor.usage.record(&self.editor.text);
                    }
                    match key {
                        Key::Cancel if !self.editor.text.is_empty() || !self.images.is_empty() => {
                            self.editor.replace_draft("");
                            if !self
                                .picker
                                .as_ref()
                                .is_some_and(|p| p.saved_editor.is_some())
                            {
                                self.images.clear();
                                self.media = None;
                            }
                            self.disarm_escape();
                        }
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
                        Key::Enter if self.editor.hidden_local_command() => {
                            self.note("[local command contains collapsed text; enter a visible single line instead]")?;
                        }
                        Key::Enter if self.editor.text.starts_with('!') => self.run_local()?,
                        Key::Enter
                            if matches!(
                                self.editor.text.split_whitespace().next(),
                                Some("/video" | "/camera")
                            ) && self.picker.is_none() =>
                        {
                            self.start_media()?
                        }
                        Key::Enter
                            if self.editor.text.split_whitespace().next() == Some("/search") =>
                        {
                            self.search_public()?
                        }
                        Key::Enter => {
                            let transient = self.picker_kind() != Some(PickerKind::Question)
                                && !self.editor.approval_pending
                                && self.images.is_empty()
                                && super::transient_command(&self.editor.text);
                            if !transient
                                && matches!(
                                    self.picker_kind(),
                                    Some(
                                        PickerKind::Inspect
                                            | PickerKind::Usage
                                            | PickerKind::Search
                                    )
                                )
                            {
                                self.close_picker()?;
                            }
                            if !transient && let Some(history) = &mut self.history {
                                history.follow();
                            }
                            let visible = self.editor.text.clone();
                            let folded = self.editor.has_folded_paste();
                            let tokens = self
                                .images
                                .iter()
                                .map(|(token, _)| token.as_str())
                                .collect::<Vec<_>>();
                            let mut ids = std::mem::take(&mut self.editor.review_ids);
                            let (caption, positions) = self.editor.submit_with_images(&tokens);
                            if self.local_question
                                || !positions.is_empty()
                                || caption.trim_start().starts_with(['/', '!'])
                            {
                                ids.clear();
                            }
                            if !transient && !self.local_question {
                                self.echo_submission(
                                    &visible,
                                    folded.then_some(caption.as_str()),
                                    &ids,
                                )?;
                            }
                            let mut staged = self
                                .images
                                .drain(..)
                                .map(|(_, bytes)| Some(bytes))
                                .collect::<Vec<_>>();
                            let (images, markers): (Vec<_>, Vec<_>) = positions
                                .into_iter()
                                .map(|(index, marker)| (staged[index].take().unwrap(), marker))
                                .unzip();
                            self.pending.push_back(if !ids.is_empty() {
                                Input::Reviewed(caption, ids)
                            } else if images.is_empty() {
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
                            self.text(&format!("[{}]\n", *crate::labels::INPUT_LIMIT))?;
                        }
                        Key::Text(text) => {
                            if !self.editor.insert(&text) {
                                self.finish_tail()?;
                                self.text(&format!("[{}]\n", *crate::labels::INPUT_LIMIT))?;
                            }
                        }
                        Key::Paste(text) => {
                            #[cfg(target_os = "macos")]
                            if self.picker.is_none()
                                && !self.editor.approval_pending
                                && !self.editor.text.trim_start().starts_with(['/', '!'])
                                && let Some(read) = crate::clipboard::pasted_image(&text)
                            {
                                if let Err(error) = self.paste_image(read) {
                                    self.note(&format!(
                                        "[image paste failed: {error}; copy again or use Ctrl-V]"
                                    ))?;
                                }
                                continue;
                            }
                            if !self.editor.paste(&text) {
                                self.finish_tail()?;
                                self.text(&format!("[{}]\n", *crate::labels::INPUT_LIMIT))?;
                            }
                        }
                        Key::Previous => {
                            if let Err(error) = self.editor.extend_history() {
                                self.note(&format!("[input history unavailable: {error:#}]"))?;
                            }
                            self.editor.edit(Key::Previous);
                        }
                        key => self.editor.edit_with_images(key, &self.images),
                    }
                }
                self.draw()?;
            }
        }
        Ok(self.pending.pop_front())
    }
}

#[test]
fn ctrl_p_draft_keeps_improvement_available_during_work() {
    for status in [ProgramStatus::Working, ProgramStatus::Idle] {
        let mut ui = super::tests::decoder();
        ui.program_status = status;
        let (tx, rx) = mpsc::channel();
        ui.input = rx;
        ui.editor.replace_draft("draft");
        let press = |ui: &mut Ui| {
            tx.send(RawInput::Bytes(vec![16])).unwrap();
            ui.next(Duration::ZERO).unwrap()
        };
        assert!(matches!(press(&mut ui), Some(Input::Improve)));
        assert!(!ui.notes.open);
        assert_eq!(ui.draft_text(), "draft");
        ui.editor.approval_pending = true;
        assert!(press(&mut ui).is_none());
        ui.editor.approval_pending = false;
        let root = tempfile::tempdir().unwrap();
        ui.set_notes_roots(root.path(), root.path());
        ui.editor.replace_draft("");
        assert!(press(&mut ui).is_none());
        assert!(ui.notes.open);
    }
}

#[test]
fn timeout_expires_one_click_and_defers_only_a_standalone_escape() -> io::Result<()> {
    let mut ui = super::tests::decoder();
    ui.tools.tracking = true;
    ui.tools.awaiting = Some(ToolPointer {
        action: PointerAction::Click,
        column: 1,
        row: 1,
        requested: Instant::now() - MOUSE_REPORT_TIMEOUT - Duration::from_millis(1),
        size: ui.size,
        caret_offset: 0,
        hits: vec![(Some(ToolHit::Group), 8)],
        draw_generation: 0,
    });
    assert!(ui.next(Duration::ZERO)?.is_none());
    assert!(ui.tools.awaiting.is_none() && ui.tools.tracking);
    let mut partial = super::tests::decoder();
    assert!(partial.keys.feed(b"\x1b[").is_empty());
    assert!(ui.keys.feed(b"\x1b").is_empty());
    // The decoder timestamps the last byte internally. Expire both prefixes together.
    thread::sleep(Duration::from_millis(105));
    assert!(partial.next(Duration::ZERO)?.is_none());
    assert!(!partial.keys.escape_pending() && partial.deferred_keys.is_empty());
    assert!(ui.next(Duration::ZERO)?.is_none());
    assert_eq!(ui.deferred_keys, [Key::Escape]);
    assert!(matches!(ui.next(Duration::ZERO)?, Some(Input::Escape)));
    assert!(ui.next(Duration::ZERO)?.is_none());
    Ok(())
}

#[test]
fn pending_then_deferred_keys_precede_wake_and_eof_is_delivered_once() -> io::Result<()> {
    let mut ui = super::tests::decoder();
    ui.pending.push_back(Input::GoalTasks);
    ui.deferred_keys = ui.keys.feed(b"\x1b[13;2u\x04");
    ui.wake.signal();
    assert!(matches!(ui.next(Duration::ZERO)?, Some(Input::GoalTasks)));
    assert!(matches!(ui.next(Duration::ZERO)?, Some(Input::Line(s)) if s == "/questions"));
    assert!(matches!(ui.next(Duration::ZERO)?, Some(Input::Eof)));
    assert!(ui.closed && ui.wake.queued.load(Ordering::Acquire));
    assert!(ui.next(Duration::ZERO)?.is_none());
    assert!(!ui.wake.queued.load(Ordering::Acquire));

    let mut disconnected = super::tests::decoder();
    disconnected.input = mpsc::channel().1;
    assert!(matches!(
        disconnected.next(Duration::ZERO)?,
        Some(Input::Eof)
    ));
    assert!(disconnected.next(Duration::ZERO)?.is_none());
    Ok(())
}

#[test]
fn upgrade_requires_a_standalone_key_outside_the_notebook() -> io::Result<()> {
    let mut ui = super::tests::decoder();
    let (tx, rx) = mpsc::channel();
    ui.input = rx;
    for bytes in [b"a\x07b".as_slice(), &[7], &[7]] {
        tx.send(RawInput::Bytes(bytes.to_vec())).unwrap();
    }
    assert!(ui.next(Duration::ZERO)?.is_none());
    assert_eq!(ui.draft_text(), "ab");
    ui.notes.open = true;
    assert!(ui.next(Duration::ZERO)?.is_none());
    ui.notes.open = false;
    assert!(matches!(ui.next(Duration::ZERO)?, Some(Input::Upgrade)));
    assert_eq!(ui.draft_text(), "ab");
    Ok(())
}

#[test]
fn picker_navigation_and_cancel_do_not_steer_or_overwrite_the_main_draft() -> io::Result<()> {
    let mut ui = super::tests::decoder();
    ui.editor.replace_draft("task");
    let picker = |kind| ChoicePicker {
        kind,
        page_bar: None,
        heading: None,
        protect_draft: true,
        selected: 0,
        options: vec![
            ("First".into(), "1".into()),
            ("Other".into(), String::new()),
        ],
        saved_editor: None,
    };
    ui.picker = Some(picker(PickerKind::AsyncQuestion(uuid::Uuid::nil())));
    ui.deferred_keys = vec![
        Key::Questions,
        Key::PageDown,
        Key::Enter,
        Key::Text("reply".into()),
    ];
    assert!(ui.next(Duration::ZERO)?.is_none());
    assert_eq!(ui.draft_text(), "reply");
    ui.deferred_keys = vec![Key::Previous, Key::Escape];
    assert!(ui.next(Duration::ZERO)?.is_none());
    assert_eq!(ui.picker.as_ref().unwrap().selected, 1);
    assert_eq!(ui.draft_text(), "task");
    ui.close_picker()?;
    ui.picker = Some(picker(PickerKind::Config));
    ui.deferred_keys = vec![Key::Tab, Key::Left, Key::Right];
    for expected in ["scope:prev", "scope"] {
        assert!(
            matches!(ui.next(Duration::ZERO)?, Some(Input::Picked(PickerKind::Config, s)) if s == expected)
        );
    }
    ui.close_picker()?;
    ui.picker = Some(picker(PickerKind::Approval));
    ui.deferred_keys = vec![Key::Escape];
    assert!(ui.next(Duration::ZERO)?.is_none());
    assert!(ui.picker.is_none());
    assert_eq!(ui.draft_text(), "task");
    Ok(())
}

#[cfg(all(test, unix))]
fn click(ui: &mut Ui, row: usize, column: usize) -> io::Result<Option<Input>> {
    let row = ui.dock.as_ref().unwrap().frame_top.unwrap() + row;
    ui.deferred_keys.push(Key::Mouse {
        action: PointerAction::Click,
        row,
        column,
    });
    assert!(ui.next(Duration::ZERO)?.is_none());
    Ok(ui.pending.pop_front())
}

#[cfg(unix)]
#[test]
fn isolated_ui_goal_paging_respects_target_boundaries_and_pending_approvals() -> anyhow::Result<()>
{
    use unicode_width::UnicodeWidthStr;
    isolated_screen(|ui| {
        ui.editor.replace_draft("keep");
        ui.open_goal_page(
            vec![("<".into(), "prev".into()), (">".into(), "next".into())],
            1,
            3,
        )?;
        let row = ui.menu_hits.as_ref().unwrap().0.start;
        let divider = 8 + crate::labels::DIFF[0].as_str().width();
        for (column, expected) in [
            (4, None),
            (5, Some("prev")),
            (divider - 1, None),
            (divider, None),
            (divider + 2, Some("next")),
            (100, None),
        ] {
            let hit = match click(ui, row, column)? {
                Some(Input::Picked(PickerKind::Goal, value)) => Some(value),
                None => None,
                _ => panic!("unexpected page action"),
            };
            assert_eq!(hit.as_deref(), expected);
        }
        ui.editor.approval_pending = true;
        assert!(click(ui, row, 5)?.is_none());
        ui.deferred_keys = vec![Key::Questions, Key::Improve];
        assert!(ui.next(Duration::ZERO)?.is_none());
        ui.editor.approval_pending = false;
        ui.deferred_keys = vec![Key::PageUp, Key::Right, Key::Previous, Key::PageDown];
        for expected in ["prev", "next", "prev", "next"] {
            assert!(
                matches!(ui.next(Duration::ZERO)?, Some(Input::Picked(PickerKind::Goal, v)) if v == expected)
            );
        }
        ui.open_goal_page(vec![(">".into(), "next".into())], 0, 2)?;
        ui.deferred_keys.push(Key::Left);
        assert!(ui.next(Duration::ZERO)?.is_none());
        assert_eq!(ui.draft_text(), "keep");
        Ok(())
    })
}

#[cfg(unix)]
#[test]
fn isolated_ui_manual_reply_and_preview_cannot_replace_a_reviewed_image_draft() -> anyhow::Result<()>
{
    isolated_screen(|ui| {
        ui.editor.replace_draft("caption");
        ui.stage_image(b"\x89PNG\r\n\x1a\n".to_vec())?;
        ui.bind_review(&["original".into()]);
        let draft = ui.draft_text();
        let id = uuid::Uuid::nil();
        ui.open_async_question(id, "Which?", "Skip".into())?;
        ui.deferred_keys = vec![Key::Enter, Key::Paste("one\ntwo".into()), Key::Enter];
        assert!(ui.next(Duration::ZERO)?.is_none());
        assert_eq!(ui.draft_text(), "one\ntwo");
        ui.deferred_keys = vec![
            Key::Cancel,
            Key::Clipboard,
            Key::Text(" /approve ".into()),
            Key::Enter,
        ];
        assert!(
            matches!(ui.next(Duration::ZERO)?, Some(Input::Picked(PickerKind::AsyncQuestion(q), v)) if q == id && v == "/answer /approve")
        );
        ui.close_picker()?;
        ui.preview_draft("proposed")?;
        ui.deferred_keys = vec![Key::Text("ignored".into()), Key::Tab];
        assert!(
            matches!(ui.next(Duration::ZERO)?, Some(Input::Picked(PickerKind::Preview, v)) if v == "retry")
        );
        ui.close_picker()?;
        assert_eq!(ui.draft_text(), draft);
        assert_eq!(ui.images.len(), 1);
        assert_eq!(ui.editor.review_ids, ["original"]);
        Ok(())
    })
}

#[cfg(unix)]
#[test]
fn isolated_ui_scrollback_and_wide_cell_clicks_preserve_the_multiline_cursor() -> anyhow::Result<()>
{
    isolated_screen(|ui| {
        for i in 0..80 {
            ui.history.as_mut().unwrap().push(format!("line {i}"));
        }
        ui.editor.replace_draft("A\n界b");
        ui.draw()?;
        let row = ui.tools.editor_start + 1;
        let column = continuation(ui.size.0).len() + 3;
        assert!(click(ui, row, column)?.is_none());
        assert_eq!(ui.editor.cursor, "A\n界".len());
        for key in [Key::HistoryBottom, Key::Escape, Key::PageDown] {
            ui.deferred_keys.push(Key::PageUp);
            assert!(ui.next(Duration::ZERO)?.is_none());
            assert!(ui.back_to_bottom_row.is_some());
            ui.deferred_keys.push(key);
            assert!(ui.next(Duration::ZERO)?.is_none());
            assert!(!ui.history.as_ref().unwrap().is_scrolled());
        }
        ui.deferred_keys.push(Key::PageUp);
        assert!(ui.next(Duration::ZERO)?.is_none());
        let (y, range) = ui.back_to_bottom_row.clone().unwrap();
        assert!(click(ui, y, *range.start() - 1)?.is_none());
        assert!(ui.history.as_ref().unwrap().is_scrolled());
        assert!(click(ui, y, *range.start())?.is_none());
        assert!(ui.back_to_bottom_row.is_none());
        ui.deferred_keys.push(Key::Text("!".into()));
        assert!(ui.next(Duration::ZERO)?.is_none());
        assert_eq!(ui.draft_text(), "A\n界!b");
        Ok(())
    })
}

#[cfg(unix)]
#[test]
fn isolated_ui_inline_diff_clicks_and_wheel_stay_with_the_visible_panel() -> anyhow::Result<()> {
    isolated_screen(|ui| {
        ui.history = None;
        ui.editor.replace_draft("keep");
        for n in 1..=35 {
            ui.turn_changes.record(
                n,
                &serde_json::json!({
                    "path":format!("{n:02}.rs"),"rows":[{"kind":"add","new":1,"text":"change"}]
                }),
            );
        }
        ui.finish_tool_changes()?;
        let (row, columns) = ui.inline_changes_hit.clone().unwrap();
        assert!(click(ui, row, columns.end() + 1)?.is_none());
        assert!(ui.saved_tools.is_none());
        assert!(click(ui, row, *columns.start())?.is_none());
        assert!(ui.drawn.text.contains("01.rs"));
        for (delta, expected) in [(-1, 0), (0, 0), (1, 1), (-1, 0)] {
            ui.deferred_keys.push(Key::Mouse {
                action: PointerAction::Scroll(delta),
                row: ui.dock.as_ref().unwrap().frame_top.unwrap(),
                column: 1,
            });
            assert!(ui.next(Duration::ZERO)?.is_none());
            assert_eq!(ui.saved_tools.as_ref().unwrap().1.list_page, expected);
            assert_eq!(ui.drawn.text.contains("01.rs"), expected == 0);
        }
        let (row, columns) = ui.inline_changes_hit.clone().unwrap();
        assert!(click(ui, row, *columns.end())?.is_none());
        assert!(ui.saved_tools.is_none());
        ui.deferred_keys.push(Key::ToggleToolMouse);
        assert!(ui.next(Duration::ZERO)?.is_none());
        assert!(!ui.tools.tracking);
        assert!(click(ui, row, *columns.end())?.is_none());
        assert!(ui.saved_tools.is_none());
        ui.deferred_keys.push(Key::Escape);
        assert!(ui.next(Duration::ZERO)?.is_none());
        assert!(ui.tools.tracking);
        assert_eq!(ui.draft_text(), "keep");
        Ok(())
    })
}
