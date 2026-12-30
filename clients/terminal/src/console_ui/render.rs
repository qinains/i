use super::*;
use crate::console_editor::padded_command_icon;

fn command_row(name: &str, description: &str, emoji: bool) -> String {
    let command = name.split_whitespace().next().unwrap_or("");
    let icon = if emoji {
        padded_command_icon(command)
    } else {
        String::new()
    };
    if command == "/goal" {
        return format!(
            "{icon}{}",
            crate::command_catalog::goal_row(name, description)
        );
    }
    format!("{icon}{name}  {description}")
}

// The whole goal label is a single click target. Never clip a status or clock.
fn fit_goal(label: &str, name: &str, columns: usize) -> String {
    use unicode_width::UnicodeWidthStr;
    if label.width() < columns {
        return label.to_owned();
    }
    if let Some((group, _)) = label.split_once(") ") {
        if group.width() + 1 < columns {
            return format!("{group})");
        }
        if let Some((_, status)) = group.split_once(' ') {
            let short = format!("{name}({status})");
            if short.width() < columns {
                return short;
            }
        }
    }
    if name.width() < columns {
        name.to_owned()
    } else {
        String::new()
    }
}

fn append_prompt_hint(lines: &mut Vec<String>, columns: usize, capacity: usize, label: &str) {
    use unicode_width::UnicodeWidthStr;
    let hint = format!("Ctrl+P {label}");
    if let Some(line) = lines.last_mut()
        && line.width() + 3 + hint.width() < columns
    {
        line.push_str(" · ");
        line.push_str(&hint);
    } else if lines.len() < capacity && hint.width() < columns {
        lines.push(hint);
    } else if let Some(line) = lines.last_mut()
        && line.width() + " · Ctrl+P".width() < columns
    {
        line.push_str(" · Ctrl+P");
    } else if lines.len() < capacity && "Ctrl+P".width() < columns {
        lines.push("Ctrl+P".to_owned());
    }
}

struct ReturnHint {
    label: String,
    columns: std::ops::RangeInclusive<usize>,
    merged: bool,
}

fn return_hint(columns: usize, status: Option<&str>) -> ReturnHint {
    use unicode_width::UnicodeWidthStr;
    let text = clip_row("↓ Back to bottom · Ctrl+End / Esc", columns);
    let width = text.width();
    let left = columns.saturating_sub(width) / 2;
    let used = status.map_or(0, UnicodeWidthStr::width);
    let merged = status.is_some() && used + 2 <= left;
    let gap = if merged { left - used } else { left };
    ReturnHint {
        label: format!("{}{text}", " ".repeat(gap)),
        columns: left + 1..=left + width,
        merged,
    }
}

pub(super) struct Selection {
    start: (usize, usize),
    end: (usize, usize),
    rows: Vec<String>,
    original: Vec<Vec<u8>>,
    hint_row: Option<usize>,
}

pub(crate) fn plain(line: &str) -> String {
    let mut chars = line.chars();
    let mut out = String::new();
    while let Some(c) = chars.next() {
        if c == '\x1b' && chars.next() == Some('[') {
            chars.find(|c| ('@'..='~').contains(c));
        } else if !c.is_control() {
            out.push(c);
        }
    }
    out
}

impl Selection {
    fn portions(&self, from: usize, through: usize) -> impl Iterator<Item = (usize, usize, &str)> {
        use unicode_width::UnicodeWidthStr;
        let (first, last) = (self.start.min(self.end), self.start.max(self.end));
        self.rows
            .iter()
            .enumerate()
            .take(last.0.min(through))
            .skip(first.0.max(from).saturating_sub(1))
            .map(move |(i, line)| {
                let left = if i + 1 == first.0 { first.1 } else { 1 };
                let right = if i + 1 == last.0 { last.1 } else { usize::MAX };
                let (mut col, mut start, mut end, mut x) = (1, None, 0, 1);
                for (offset, g) in line.grapheme_indices(true) {
                    if col > right {
                        break;
                    }
                    let next = col + g.width();
                    if next > left {
                        if start.is_none() {
                            start = Some(offset);
                            x = col;
                        }
                        end = offset + g.len();
                    }
                    col = next;
                }
                (i + 1, x, &line[start.unwrap_or(0)..end])
            })
    }

    fn restore(&self, row: usize, out: &mut impl Write) -> io::Result<()> {
        write!(out, "\x1b[{row};1H\x1b[2K")?;
        out.write_all(&self.original[row - 1])
    }

    fn highlight(
        &mut self,
        end: (usize, usize),
        columns: usize,
        out: &mut impl Write,
    ) -> io::Result<()> {
        // Only the moving endpoint and the rows it crossed changed.
        let from = self.end.0.min(end.0).max(1);
        let through = self.end.0.max(end.0).min(self.original.len());
        for row in from..=through {
            self.restore(row, out)?;
        }
        self.end = end;
        for (row, x, text) in self.portions(from, through) {
            write!(out, "\x1b[{row};{x}H\x1b[7m{text}\x1b[0m")?;
        }
        let bottom = self.original.len();
        let next = if self.start.0.max(end.0) < bottom {
            Some(bottom)
        } else if self.start.0.min(end.0) > 1 && bottom > 0 {
            Some(1)
        } else {
            None
        };
        if next != self.hint_row {
            if let Some(row) = self.hint_row
                && !(from..=through).contains(&row)
            {
                self.restore(row, out)?;
            }
            if let Some(row) = next {
                let hint = clip_row(&crate::labels::PICKER.selection, columns);
                write!(out, "\x1b[{row};1H\x1b[2K\x1b[7m{hint}\x1b[0m")?;
            }
            self.hint_row = next;
        }
        Ok(())
    }

    fn text(&self) -> String {
        self.portions(1, self.rows.len())
            .map(|(_, _, s)| s.trim_end())
            .collect::<Vec<_>>()
            .join("\n")
    }
}

#[derive(Default)]
pub(super) struct Frame {
    size: (usize, usize),
    lines: Vec<Vec<u8>>,
}

// Keep history and composer in one synchronized update, without enclosing
// layout or any asynchronous work. Leave clock ticks and cursor moves alone.
fn write_screen_update(writer: &mut impl Write, mut bytes: Vec<u8>) -> io::Result<()> {
    const BEGIN: &[u8] = b"\x1b[?2026h";
    const END: &[u8] = b"\x1b[?2026l";
    if bytes
        .windows(4)
        .filter(|s| *s == b"\x1b[2K")
        .nth(1)
        .is_some()
    {
        bytes.splice(..0, BEGIN.iter().copied());
        bytes.extend_from_slice(END);
    }
    writer.write_all(&bytes)
}

#[test]
fn synchronized_output_covers_multiline_repaint_only() {
    let mut out = Vec::new();
    write_screen_update(&mut out, b"\x1b[2Kclock".to_vec()).unwrap();
    assert_eq!(out, b"\x1b[2Kclock");
    out.clear();
    write_screen_update(&mut out, b"\x1b[2Kold\x1b[2Kdraft\x1b[3;4H".to_vec()).unwrap();
    assert_eq!(
        out,
        b"\x1b[?2026h\x1b[2Kold\x1b[2Kdraft\x1b[3;4H\x1b[?2026l"
    );
}

impl Frame {
    fn patch(
        &mut self,
        writer: &mut impl Write,
        size: (usize, usize),
        lines: Vec<Vec<u8>>,
        row: usize,
        column: usize,
    ) -> io::Result<()> {
        let top = size.1.saturating_sub(lines.len()).saturating_add(1);
        let invalidate = self.size != size || self.lines.len() != lines.len();
        let mut bytes = Vec::new();
        for (i, line) in lines.iter().enumerate() {
            if invalidate || self.lines[i] != *line {
                write!(bytes, "\x1b[{};1H\x1b[2K", top + i)?;
                bytes.extend_from_slice(line);
            }
        }
        write!(bytes, "\x1b[{};{}H", top + row, column + 1)?;
        writer.write_all(&bytes)?;
        self.size = size;
        self.lines = lines;
        Ok(())
    }
}

impl Ui {
    pub(super) fn dismiss_selection(&mut self) -> bool {
        self.tools.press = None;
        self.tools.pressed_link = None;
        if self.tools.selection.take().is_none() {
            return false;
        }
        if let Some(history) = &mut self.history {
            history.invalidate();
        }
        if let Some(dock) = &mut self.dock {
            dock.frame.lines.clear();
        }
        true
    }

    pub(super) fn select_to(&mut self, end: (usize, usize), release: bool) -> io::Result<bool> {
        let (Some(start), Some(history), Some(dock)) =
            (self.tools.press, &self.history, &self.dock)
        else {
            return Ok(false);
        };
        if release {
            self.tools.press = None;
        }
        if start == end && self.tools.selection.is_none() {
            return Ok(!release);
        }
        if self.tools.selection.is_none() {
            let mut original = Vec::new();
            for row in &history.screen {
                let mut bytes = Vec::new();
                history.write_themed(&mut bytes, row)?;
                original.push(bytes);
            }
            original.extend_from_slice(&dock.frame.lines);
            let rows = original
                .iter()
                .map(|line| plain(&String::from_utf8_lossy(line)))
                .collect();
            self.tools.selection = Some(Selection {
                start,
                end: start,
                rows,
                original,
                hint_row: None,
            });
        }
        let selection = self.tools.selection.as_mut().unwrap();
        if release {
            selection.end = end;
            let text = selection.text();
            self.dismiss_selection();
            self.draw()?;
            if !text.is_empty() && crate::clipboard::write_markdown(&text).is_err() {
                io::stderr().write_all(b"\x07")?;
            }
            return Ok(true);
        }
        if selection.end == end {
            return Ok(true);
        }
        let mut bytes = Vec::new();
        selection.highlight(end, self.size.0, &mut bytes)?;
        let top = dock.frame_top.unwrap_or(1);
        write!(
            bytes,
            "\x1b[{};{}H",
            top + self.drawn.row,
            self.drawn.column + 1
        )?;
        io::stderr().write_all(&bytes)?;
        Ok(true)
    }

    pub(super) fn clear(&mut self) -> io::Result<()> {
        if self.mode.is_none() || self.history.is_some() {
            return Ok(());
        }
        let (columns, rows) = editor_size();
        let mut resize_gap = None;
        if let Some(dock) = &mut self.dock {
            let Some(top) = dock.frame_top.take() else {
                return Ok(());
            };
            if (columns, rows) == self.size {
                write!(
                    io::stderr(),
                    "\x1b[{top};1H\x1b[0J\x1b[{};1H",
                    dock.output_row
                )?;
                self.drawn = View::default();
                return Ok(());
            }
            resize_gap = Some(top.saturating_sub(dock.output_row).min(rows - 1));
        }
        let up = if columns != self.size.0 {
            reflow_cursor_row(&self.drawn, columns)
        } else {
            self.drawn.row
        }
        .min(rows.saturating_sub(1));
        if up > 0 {
            write!(io::stderr(), "\x1b[{up}A")?;
        }
        io::stderr().write_all(b"\r\x1b[0J")?;
        if let Some(gap) = resize_gap {
            if gap > 0 {
                write!(io::stderr(), "\x1b[{gap}A")?;
            }
            self.size = (columns, rows);
            self.tools.awaiting = None;
            self.dock = self.report_cursor_row()?.map(|output_row| Dock {
                output_row,
                frame_top: None,
                frame: Default::default(),
            });
        }
        self.drawn = View::default();
        Ok(())
    }
    pub(crate) fn draw(&mut self) -> io::Result<()> {
        if self.mode.is_none() {
            return Ok(());
        }
        self.tools.draw_generation = self.tools.draw_generation.wrapping_add(1);
        let size = editor_size();
        if self.size != size {
            self.dismiss_selection();
        }
        // Keep the screen paired with the original copy buffer until dismissal.
        if self.tools.selection.is_some() {
            return Ok(());
        }
        self.size = size;
        let (columns, rows) = self.size;
        let choice_status = (self.program_status == ProgramStatus::Choice).then(|| {
            if self.program_title.current == Some(ATTENTION_TITLES[1]) {
                "[. Action Required]"
            } else {
                "[! Action Required]"
            }
        });
        let status = self
            .task_status
            .as_deref()
            .or(choice_status)
            .filter(|_| rows >= 3 && columns > 1);
        let footer = self.footer.as_deref().filter(|_| rows >= 4 && columns > 1);
        let notes = self.notes.open;
        let picker = self.picker.as_ref().filter(|_| !notes);
        let finished =
            (self.task_finished || self.inline_changes.is_some()) && rows >= 5 && columns > 1;
        let show_bottom = self
            .history
            .as_ref()
            .is_some_and(|history| history.is_scrolled())
            && self.picker.is_none()
            && rows >= 7
            && columns >= 20;
        let status_line = status.map(|value| clip_row(value, columns));
        let return_button = show_bottom.then(|| return_hint(columns, status_line.as_deref()));
        let extras_without_timing = usize::from(status.is_some())
            + usize::from(footer.is_some())
            + usize::from(finished)
            + usize::from(return_button.as_ref().is_some_and(|button| !button.merged));
        let mut goal_span = None;
        let mut timing_rows: Vec<String> = Vec::new();
        if columns > 1
            && let Some(timings) = &self.timings
        {
            let mut used = 0;
            for label in timings {
                let name = &crate::labels::UI.timing.goal;
                let is_goal = label
                    .strip_prefix(name)
                    .is_some_and(|tail| tail.starts_with(['(', ' ']));
                let fitted;
                let label = if is_goal {
                    fitted = fit_goal(label, name, columns);
                    if fitted.is_empty() {
                        continue;
                    }
                    &fitted
                } else {
                    label
                };
                let width = unicode_width::UnicodeWidthStr::width(label.as_str());
                if let Some(line) = timing_rows.last_mut()
                    && used + 3 + width < columns
                {
                    line.push_str(" \u{b7} ");
                    line.push_str(label);
                    used += 3 + width;
                } else {
                    timing_rows.push(label.clone());
                    used = width;
                }
                if is_goal {
                    goal_span = Some((timing_rows.len() - 1, used - width, label.clone()));
                }
            }
            timing_rows.truncate(rows.saturating_sub(2 + extras_without_timing));
        }
        if notes {
            timing_rows.clear();
            goal_span = None;
            if rows > 2 + extras_without_timing {
                timing_rows.push(self.notes.hint());
            }
        }
        if !notes
            && picker.is_none()
            && (self.editor.history_pending || self.editor.paste_at_cursor().is_some())
        {
            use unicode_width::UnicodeWidthStr;
            let labels = &*crate::labels::UI;
            let hint = if self.editor.history_pending {
                labels.older.as_str()
            } else if columns > labels.edit.width() {
                labels.edit.as_str()
            } else {
                labels.short.as_str()
            };
            if let Some(line) = timing_rows.last_mut()
                && line.width() + 3 + hint.width() < columns
            {
                line.push_str(" · ");
                line.push_str(hint);
            } else if rows > 2 + extras_without_timing {
                timing_rows.truncate(rows - 3 - extras_without_timing);
                timing_rows.push(hint.to_owned());
            }
        }
        if !notes
            && picker.is_none()
            && !show_bottom
            && !self.editor.approval_pending
            && !matches!(
                self.program_status,
                ProgramStatus::Choice | ProgramStatus::Approval
            )
            && !self.editor.text.trim_start().starts_with(['/', '!'])
        {
            let capacity = rows.saturating_sub(2 + extras_without_timing);
            if self.editor.text.is_empty() && self.images.is_empty() && self.media.is_none() {
                append_prompt_hint(
                    &mut timing_rows,
                    columns,
                    capacity,
                    notebook::label("打开笔记", "Open notes"),
                );
            } else {
                append_prompt_hint(
                    &mut timing_rows,
                    columns,
                    capacity,
                    &format!(
                        "{} / {}",
                        crate::labels::PROMPT["improve"],
                        notebook::label("加入笔记", "Add to notes")
                    ),
                );
            }
        }
        let base_extras = extras_without_timing + timing_rows.len();
        let tool_budget = if !notes && picker.is_none() && columns >= 24 {
            let available = rows.saturating_sub(base_extras);
            // Leave room for the editor, but don't strand an expanded group
            // below its four-row minimum in short terminal panes.
            available
                .saturating_sub(7)
                .max(available.saturating_sub(2).min(4))
                .min((rows.saturating_mul(3) / 4).clamp(1, 18))
        } else {
            0
        };
        let mut tool_rows =
            if self.history.is_some() && self.saved_tools.is_none() && !self.tools.open {
                Vec::new()
            } else {
                self.saved_tools.as_ref().map_or_else(
                    || self.tools.rows(columns, tool_budget),
                    |(_, panel)| panel.rows(columns, tool_budget),
                )
            };
        if let Some(history) = &mut self.history {
            let live = self.live_tool_group;
            if let Some(id) = live
                && let Some(label) = self.tools.group_label(false)
            {
                history.update_group(id, label);
            }
            let active = self
                .saved_tools
                .as_ref()
                .map(|(id, _)| *id)
                .or_else(|| live.filter(|_| self.tools.open));
            history.set_inline(
                active.map(|id| (id, std::mem::take(&mut tool_rows))),
                self.markdown,
            );
            tool_rows.clear();
        }
        let bar = picker.and_then(|p| p.page_bar.as_ref());
        let pagination = bar.is_some();
        let hint = !pagination && picker.is_some() && rows >= 4 + base_extras;
        let extras_below = extras_without_timing + usize::from(hint);
        let reserved = 2 + extras_below + timing_rows.len() + tool_rows.len();
        let menu_limit = if picker.is_some_and(|p| {
            matches!(
                p.kind,
                PickerKind::Config | PickerKind::Inspect | PickerKind::Usage | PickerKind::Preview
            )
        }) {
            24
        } else {
            8
        };
        let limit = rows.saturating_sub(reserved).min(menu_limit);
        let (menu, selected): (Vec<String>, usize) = if notes {
            self.notes.menu(limit)
        } else if let Some(label) = bar {
            (std::iter::once(label.clone()).take(limit).collect(), 0)
        } else if let Some(picker) = picker {
            (
                picker
                    .options
                    .iter()
                    .skip(picker.selected.saturating_sub(limit.saturating_sub(1)))
                    .take(limit)
                    .map(|(label, _)| {
                        if self.emoji
                            && picker.kind == PickerKind::Goal
                            && label.starts_with("/goal ")
                        {
                            format!("{}{label}", padded_command_icon("/goal"))
                        } else {
                            label.clone()
                        }
                    })
                    .collect(),
                picker.selected.min(limit.saturating_sub(1)),
            )
        } else {
            let suggestions = self.editor.suggestions();
            let selected = self.editor.completion_index(suggestions.len());
            let start = selected.saturating_sub(limit.saturating_sub(1));
            (
                suggestions
                    .iter()
                    .skip(start)
                    .take(limit)
                    .map(|(name, description)| command_row(name, description, self.emoji))
                    .collect(),
                selected - start,
            )
        };
        let menu_rows = menu.len();
        let menu_style = |index: usize| {
            if index == selected {
                return SELECTED_PANEL;
            }
            if let Some(p) = picker.filter(|p| p.kind == PickerKind::Config) {
                let (label, key) = &p.options[p.selected - selected + index];
                return match key.as_str() {
                    "scope" => "\x1b[1;36m",
                    "clear" => "\x1b[33m",
                    key if key == "back"
                        || (key.starts_with("reset_") && key != "reset_context") =>
                    {
                        "\x1b[36m"
                    }
                    _ if label.starts_with("[ ]") => DIM,
                    _ if label.starts_with('[') => "\x1b[32m",
                    _ => WORKING,
                };
            }
            DIM
        };
        // A paste hint can replace the last timing row on short screens.
        let goal_hit = goal_span.and_then(|(offset, start, label)| {
            let visible = timing_rows.get(offset)?;
            let text = clip_row(&label, columns.saturating_sub(start));
            let width = unicode_width::UnicodeWidthStr::width(text.as_str());
            (width > 0 && visible.contains(label.as_str()))
                .then_some((offset, start + 1..=start + width))
        });
        let mouse_enabled = self.tools.mouse_mode.enabled(
            pagination
                || self.history.is_some()
                || goal_hit.is_some()
                || !tool_rows.is_empty()
                || self.inline_changes.is_some()
                || footer.is_some(),
        );
        (self.drawn, self.tools.editor_hits) = view_with_hits(
            if notes {
                &self.notes.editor
            } else {
                &self.editor
            },
            if notes { "" } else { &self.tail },
            columns,
            rows.saturating_sub(menu_rows + reserved).clamp(1, 6),
            mouse_enabled && picker.is_none(),
        );
        let mut header = tool_rows
            .iter()
            .map(|row| clip_row(&row.text, columns))
            .collect::<Vec<_>>();
        self.tools.hits = tool_rows
            .iter()
            .zip(&header)
            .map(|(row, text)| {
                (
                    row.hit,
                    text.graphemes(true).map(|cluster| glyph(cluster).1).sum(),
                )
            })
            .collect();
        self.inline_changes_hit = None;
        if finished {
            use unicode_width::UnicodeWidthStr;
            let mut line = if self.task_finished {
                format!("[{}] · /copy", crate::labels::WORK[4])
            } else {
                String::new()
            };
            if let Some((title, _)) = &self.inline_changes {
                let start = line.width() + 1;
                line.push_str(title);
                let end = clip_row(&line, columns).width();
                if end >= start {
                    self.inline_changes_hit = Some((header.len(), start..=end));
                }
            }
            header.push(clip_row(&line, columns));
        }
        if let Some(line) = status_line {
            header.push(line);
        }
        self.back_to_bottom_row = return_button.map(|button| {
            if button.merged {
                header.last_mut().unwrap().push_str(&button.label);
            } else {
                header.push(button.label);
            }
            (header.len() - 1, button.columns)
        });
        let menu_start = header.len();
        if self.dock.is_some() {
            header.extend(menu.iter().enumerate().map(|(index, name)| {
                clip_row(
                    &format!(
                        "{} {name}",
                        if !pagination && index == selected {
                            ">"
                        } else {
                            " "
                        }
                    ),
                    columns,
                )
            }));
            if let Some(picker) = picker.filter(|_| hint) {
                header.push(clip_row(picker.hint(), columns));
            }
        }
        let menu_end = header.len();
        header.extend(timing_rows.iter().map(|row| clip_row(row, columns)));
        self.goal_hit = goal_hit.map(|(offset, columns)| (menu_end + offset, columns));
        let header_count = header.len();
        self.tools.editor_start = header_count;
        if header_count > 0 {
            self.drawn.row += header_count;
            let mut header = header.join("\n");
            header.push('\n');
            header.push_str(&self.drawn.text);
            self.drawn.text = header;
        }
        let attention =
            self.editor.approval_pending || self.program_status == ProgramStatus::Choice;
        let mut stderr = io::stderr().lock();
        let clickable = picker.filter(|p| {
            matches!(
                p.kind,
                PickerKind::Connection | PickerKind::Session | PickerKind::Approval
            ) || pagination
        });
        let tracking = mouse_enabled
            && (self.history.is_some() || picker.is_none() || clickable.is_some())
            && columns > 1
            && std::env::var_os("I_NO_MOUSE").is_none();
        if tracking != self.tools.tracking {
            stderr.write_all(if tracking {
                b"\x1b[?1002h\x1b[?1006h"
            } else {
                b"\x1b[?1006l\x1b[?1002l\x1b[?1000l"
            })?;
            self.tools.tracking = tracking;
            if !tracking {
                self.tools.awaiting = None;
            }
        }
        let mut update = Vec::new();
        let mut fixed = self
            .history
            .as_ref()
            .and(self.dock.as_ref())
            .map(|_| Vec::new());
        self.tools.search_rows.clear();
        if let Some(dock) = &mut self.dock {
            let height = self.drawn.text.split('\n').count() + usize::from(footer.is_some());
            let top = rows.saturating_sub(height - 1).max(1);
            if let Some(p) = picker.filter(|p| p.kind == PickerKind::Search) {
                for (i, label) in menu.iter().enumerate() {
                    let url = &p.options[p.selected - selected + i].1;
                    if !url.is_empty() {
                        self.tools.search_rows.push((
                            top + menu_start + i,
                            2 + unicode_width::UnicodeWidthStr::width(label.as_str()),
                            Arc::from(url.as_str()),
                        ));
                    }
                }
            }
            if let Some(history) = &mut self.history {
                history.paint(&mut update, columns, top - 1)?;
            } else {
                let overlap = dock.output_row.saturating_sub(top);
                if overlap > 0 {
                    write!(stderr, "\x1b[{rows};1H")?;
                    for _ in 0..overlap {
                        stderr.write_all(b"\r\n")?;
                    }
                    dock.output_row -= overlap;
                }
                write!(stderr, "\x1b[{top};1H")?;
            }
            dock.frame_top = Some(top);
        }
        let mut last_row = 0;
        for (index, line) in self.drawn.text.split('\n').enumerate() {
            let style = if !self.markdown {
                ""
            } else if let Some(row) = tool_rows.get(index) {
                row.color
            } else if status.is_some() && index == tool_rows.len() + usize::from(finished) {
                if attention { ATTENTION } else { WORKING }
            } else if (menu_start..menu_end).contains(&index) && index - menu_start < menu_rows {
                menu_style(index - menu_start)
            } else if index < header_count {
                DIM
            } else {
                self.panel.as_deref().unwrap_or(USER_PANEL)
            };
            let fill = index >= header_count || style == SELECTED_PANEL;
            let highlighted = if style.is_empty() {
                None
            } else {
                ToolRow::highlight(&tool_rows, index, line)
            };
            let line = highlighted.as_deref().unwrap_or(line);
            if let Some(lines) = &mut fixed {
                let mut bytes = Vec::new();
                paint_row(&mut bytes, line, style, fill)?;
                lines.push(bytes);
            } else {
                stderr.write_all(if index == 0 { b"\r" } else { b"\r\n" })?;
                paint_row(&mut stderr, line, style, fill)?;
            }
            last_row = index;
        }
        self.menu_hits = clickable.map(|p| {
            let start = if self.dock.is_some() {
                menu_start
            } else {
                last_row + 1 + usize::from(footer.is_some())
            };
            (start..start + menu_rows, p.selected - selected)
        });
        if let Some(footer) = footer {
            let label = footer_row(
                footer,
                columns,
                last_row + 1,
                &mut self.footer_hits,
                self.markdown,
            );
            let style = if self.markdown { DIM } else { "" };
            if let Some(lines) = &mut fixed {
                let mut bytes = Vec::new();
                paint_row(&mut bytes, &label, style, false)?;
                lines.push(bytes);
            } else {
                stderr.write_all(b"\r\n")?;
                paint_row(&mut stderr, &label, style, false)?;
            }
        } else {
            self.footer_hits = Default::default();
        }
        if let Some(lines) = fixed {
            self.dock.as_mut().unwrap().frame.patch(
                &mut update,
                self.size,
                lines,
                self.drawn.row,
                self.drawn.column,
            )?;
            write_screen_update(&mut stderr, update)?;
            return stderr.flush();
        }
        for (index, name) in menu.iter().enumerate().filter(|_| self.dock.is_none()) {
            let label = clip_row(
                &format!(
                    "{} {name}",
                    if !pagination && index == selected {
                        ">"
                    } else {
                        " "
                    }
                ),
                columns,
            );
            stderr.write_all(b"\r\n")?;
            let style = if !self.markdown {
                ""
            } else {
                menu_style(index)
            };
            paint_row(&mut stderr, &label, style, index == selected)?;
        }
        if let Some(picker) = picker.filter(|_| hint && self.dock.is_none()) {
            let label = clip_row(picker.hint(), columns);
            stderr.write_all(b"\r\n")?;
            paint_row(
                &mut stderr,
                &label,
                if self.markdown { DIM } else { "" },
                false,
            )?;
        }
        let inline_menu = if self.dock.is_none() {
            menu_rows + usize::from(hint)
        } else {
            0
        };
        let up = last_row + inline_menu + usize::from(footer.is_some()) - self.drawn.row;
        if up > 0 {
            write!(stderr, "\x1b[{up}A")?;
        }
        write!(stderr, "\x1b[{}G", self.drawn.column + 1)?;
        stderr.flush()
    }
}

#[test]
fn prompt_hint_respects_cell_width_and_never_wraps() {
    let mut lines = vec!["Turn --".to_owned()];
    append_prompt_hint(&mut lines, 16, 1, "完善提示词");
    assert_eq!(lines, ["Turn --"]);
    append_prompt_hint(&mut lines, 17, 1, "完善提示词");
    assert_eq!(lines, ["Turn -- · Ctrl+P"]);
    let mut lines = vec!["Turn --".to_owned()];
    append_prompt_hint(&mut lines, 28, 1, "完善提示词");
    assert_eq!(lines, ["Turn -- · Ctrl+P 完善提示词"]);
    append_prompt_hint(&mut lines, 28, 2, "打开笔记");
    assert_eq!(lines[1], "Ctrl+P 打开笔记");
    let mut lines = Vec::new();
    append_prompt_hint(&mut lines, 80, 0, "Open notes");
    assert!(lines.is_empty());
    append_prompt_hint(&mut lines, 16, 1, "打开笔记");
    assert_eq!(lines, ["Ctrl+P 打开笔记"]);
    lines.clear();
    append_prompt_hint(&mut lines, 7, 1, "Open notes");
    assert_eq!(lines, ["Ctrl+P"]);
}

#[test]
fn return_hint_shares_space_without_moving_the_click_target() {
    use unicode_width::UnicodeWidthStr;
    let status = "[⏳ 02:15/09:00 · #234 shell · Esc ×2]";
    for columns in [20, 64, 80, 120, 180] {
        let standalone = return_hint(columns, None);
        for label in [status, "等待模型"] {
            let hint = return_hint(columns, Some(label));
            assert_eq!(hint.columns, standalone.columns);
            let prefix = if hint.merged { label } else { "" };
            assert_eq!(prefix.width() + hint.label.width(), *hint.columns.end());
            assert!(!hint.columns.contains(&prefix.width()));
        }
    }
    assert!(return_hint(120, Some(status)).merged);
    assert!(!return_hint(80, Some(status)).merged);
}

#[test]
fn drag_repaints_only_crossed_rows_and_moves_hint_outside_selection() {
    let rows = (1..=40).map(|n| format!("row-{n}")).collect::<Vec<_>>();
    let mut selection = Selection {
        start: (2, 1),
        end: (2, 1),
        original: rows.iter().map(|s| s.as_bytes().to_vec()).collect(),
        rows,
        hint_row: None,
    };
    let mut drag = |end| {
        let mut out = Vec::new();
        selection.highlight(end, 80, &mut out).unwrap();
        String::from_utf8(out).unwrap()
    };
    let hint = &crate::labels::PICKER.selection;
    let bottom = format!("\x1b[40;1H\x1b[2K\x1b[7m{hint}");
    assert!(drag((38, 2)).contains(&bottom));
    let delta = drag((38, 4));
    assert_eq!(delta.matches("\x1b[2K").count(), 1);
    assert!(!delta.contains(hint));
    assert!(drag((40, 3)).contains(&format!("\x1b[1;1H\x1b[2K\x1b[7m{hint}")));
    let back = drag((39, 3));
    assert!(back.contains("\x1b[1;1H\x1b[2Krow-1"));
    assert!(back.contains(&bottom));
    assert_eq!(selection.text().lines().count(), 38);
    assert!(!selection.text().contains(hint));
}

#[test]
fn shrinking_selection_restores_original_rows() {
    let mut selection = Selection {
        start: (1, 1),
        end: (2, 1),
        rows: vec!["A".into(), "B".into()],
        original: vec![b"A".to_vec(), b"\x1b[1mB\x1b[0m".to_vec()],
        hint_row: None,
    };
    let mut out = Vec::new();
    selection.highlight((1, 1), 80, &mut out).unwrap();
    assert!(String::from_utf8(out).unwrap().contains("\x1b[1mB\x1b[0m"));
    assert_eq!(selection.text(), "A");
}

#[test]
fn drag_selection_handles_styles_reverse_ranges_and_wide_cells() {
    let selection = Selection {
        original: Vec::new(),
        hint_row: None,
        start: (2, 2),
        end: (1, 3),
        rows: vec![plain("x\x1b[1m中文\x1b[0m "), "abcd".into()],
    };
    assert_eq!(selection.text(), "中文\nab");
}

#[test]
fn clock_repaint_only_emits_changed_line_and_cursor() {
    let mut frame = Frame::default();
    let make = |n| {
        vec![
            vec![b'x'; 90],
            format!("Turn {n}s").into_bytes(),
            b"> draft".to_vec(),
            b"Cache".to_vec(),
        ]
    };
    let mut first = Vec::new();
    frame.patch(&mut first, (100, 24), make(1), 2, 7).unwrap();
    let mut tick = Vec::new();
    frame.patch(&mut tick, (100, 24), make(2), 2, 7).unwrap();
    assert_eq!(tick, b"\x1b[22;1H\x1b[2KTurn 2s\x1b[23;8H");
    let mut resize = Vec::new();
    frame.patch(&mut resize, (101, 24), make(2), 2, 7).unwrap();
    assert_eq!(resize.len(), first.len());
    println!("full={} tick={}", first.len(), tick.len());
}

#[test]
fn goal_timer_never_clips_inside_status() {
    use unicode_width::UnicodeWidthStr;
    assert_eq!(fit_goal("目标(17/27) 01:23", "目标", 12), "目标(17/27)");
    assert_eq!(fit_goal("目标(17/27) 01:23", "目标", 11), "目标");
    assert_eq!(fit_goal("目标 01:23", "目标", 9), "目标");
    for (name, state) in [
        ("目标", "等待处理"),
        ("目标", "已暂停"),
        ("目标", "预算耗尽"),
        ("目标", "执行中"),
        ("Goal", "blocked"),
    ] {
        for progress in ["17/27 ", ""] {
            let group = format!("{name}({progress}{state})");
            let compact = format!("{name}({state})");
            let full = format!("{group} 12:12:35");
            for columns in 1..=90 {
                let expected = [&*full, &*group, &*compact, name, ""]
                    .into_iter()
                    .find(|s| s.width() < columns)
                    .unwrap();
                assert_eq!(
                    fit_goal(&full, name, columns),
                    expected,
                    "{columns} columns"
                );
            }
        }
    }
}

#[test]
fn goal_rows_follow_the_command_icon_preference() {
    for name in ["/goal", "/goal resume", "/goal history", "/model status"] {
        let plain = command_row(name, "hint", false);
        assert!(plain.starts_with(name) && plain.ends_with("  hint"));
        let icon = if name.starts_with("/goal") {
            "🎯"
        } else {
            "🤖"
        };
        assert_eq!(command_row(name, "hint", true), format!("{icon} {plain}"));
    }
}

#[cfg(unix)]
#[test]
fn isolated_ui_config_styles_and_search_targets_follow_the_visible_picker() -> anyhow::Result<()> {
    isolated_screen(|ui| {
        let options = [
            ("session", "scope", QUESTION),
            ("clear", "clear", "\x1b[33m"),
            ("back", "back", "\x1b[36m"),
            ("default", "reset_model", "\x1b[36m"),
            ("[ ] low", "low", DIM),
            ("[x] high", "high", "\x1b[32m"),
            ("reset", "reset_context", WORKING),
            ("selected", "chosen", SELECTED_PANEL),
        ];
        ui.program_status = ProgramStatus::Choice;
        ui.open_picker(
            PickerKind::Config,
            options
                .iter()
                .map(|(k, v, _)| ((*k).into(), (*v).into()))
                .collect(),
            options.len() - 1,
        )?;
        let lines = &ui.dock.as_ref().unwrap().frame.lines;
        assert!(lines[0].starts_with(ATTENTION.as_bytes()));
        for ((label, _, style), line) in options.iter().zip(&lines[1..]) {
            let painted = std::str::from_utf8(line)?;
            assert!(
                painted.starts_with(*style) && plain(painted).ends_with(*label),
                "{painted:?}"
            );
        }
        assert!(ui.menu_hits.is_none());
        ui.open_picker(
            PickerKind::Search,
            vec![
                ("heading".into(), String::new()),
                ("file".into(), "fixture:local".into()),
            ],
            0,
        )?;
        let top = ui.dock.as_ref().unwrap().frame_top.unwrap();
        assert_eq!(
            ui.tools.search_rows,
            [(top + 2, 6, Arc::<str>::from("fixture:local"))]
        );
        ui.close_picker()?;
        assert!(ui.tools.search_rows.is_empty());
        Ok(())
    })
}

#[cfg(unix)]
#[test]
fn isolated_ui_inline_resize_preserves_input_interleaved_with_cursor_reports() -> anyhow::Result<()>
{
    isolated_screen(|ui| {
        ui.history = None;
        ui.editor.replace_draft("draft\nsecond line");
        ui.footer = Some(vec![(crate::statusline::Bottom::Approval, "ask".into())]);
        ui.open_numbered_picker(PickerKind::Session, vec!["first".into(), "second".into()])?;
        let docked = ui.menu_hits.clone().unwrap().0;
        assert_eq!(docked, 0..2);
        ui.clear()?;
        assert!(ui.dock.as_ref().unwrap().frame_top.is_none());
        ui.clear()?;
        ui.draw()?;
        let (tx, rx) = mpsc::channel();
        ui.input = rx;
        tx.send(RawInput::Bytes(b"a\x1b[7;".to_vec())).unwrap();
        tx.send(RawInput::Bytes(b"1Rb".to_vec())).unwrap();
        ui.size.0 -= 1;
        ui.clear()?;
        assert_eq!(ui.dock.as_ref().unwrap().output_row, 7);
        assert_eq!(ui.draft_text(), "draft\nsecond line");
        ui.dock = None;
        assert!(ui.next(Duration::ZERO)?.is_none());
        assert_eq!(ui.draft_text(), "draft\nsecond lineab");
        assert_eq!(ui.menu_hits.as_ref().unwrap().0, 3..5);
        ui.markdown = false;
        ui.draw()?;
        tx.send(RawInput::Eof).unwrap();
        assert!(ui.report_cursor_row()?.is_none());
        assert!(matches!(ui.next(Duration::ZERO)?, Some(Input::Eof)));
        assert!(ui.next(Duration::ZERO)?.is_none());
        Ok(())
    })
}

#[cfg(unix)]
#[test]
fn isolated_ui_goal_hit_tracks_visible_rows_when_paste_hints_replace_timing() -> anyhow::Result<()>
{
    isolated_screen(|ui| {
        let goal = format!("{}(1/2) 2s", crate::labels::UI.timing.goal);
        ui.timings = Some(vec!["Turn".into(), goal.clone()]);
        ui.draw()?;
        let (row, cells) = ui.goal_hit.clone().unwrap();
        assert_eq!(row, 0);
        assert_eq!(*cells.start(), 8);
        assert_eq!(
            cells.count(),
            unicode_width::UnicodeWidthStr::width(goal.as_str())
        );
        assert!(ui.editor.paste(&"x".repeat(650)));
        ui.editor.cursor = 0;
        ui.draw()?;
        assert!(ui.drawn.text.contains(&crate::labels::UI.edit));
        let mut timings = vec!["t".repeat(ui.size.0 - 1); ui.size.1 - 3];
        timings.push(goal.clone() + &" ".repeat(ui.size.0 - 1 - goal.len()));
        ui.timings = Some(timings);
        ui.editor.history_pending = true;
        ui.draw()?;
        assert!(ui.goal_hit.is_none());
        assert!(!ui.drawn.text.contains(&goal));
        assert!(ui.drawn.text.contains(&crate::labels::UI.older));
        ui.notes.open = true;
        ui.draw()?;
        assert!(ui.goal_hit.is_none() && !ui.drawn.text.contains(&crate::labels::UI.older));
        Ok(())
    })
}
