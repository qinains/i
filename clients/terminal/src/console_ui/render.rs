use super::*;

#[derive(Default)]
pub(super) struct Frame {
    size: (usize, usize),
    lines: Vec<Vec<u8>>,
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
    pub(super) fn draw(&mut self) -> io::Result<()> {
        if self.mode.is_none() {
            return Ok(());
        }
        self.tools.draw_generation = self.tools.draw_generation.wrapping_add(1);
        self.size = editor_size();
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
        let picker = self.picker.as_ref();
        let finished = self.task_finished && rows >= 5 && columns > 1;
        let extras_without_timing =
            usize::from(status.is_some()) + usize::from(footer.is_some()) + usize::from(finished);
        let mut timing_rows: Vec<String> = Vec::new();
        if columns > 1
            && let Some(timings) = &self.timings
        {
            let mut used = 0;
            for label in timings {
                let width = label.len();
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
            }
            timing_rows.truncate(rows.saturating_sub(2 + extras_without_timing));
        }
        let base_extras = extras_without_timing + timing_rows.len();
        let tool_budget = if picker.is_none() && columns >= 24 {
            rows.saturating_sub(base_extras + 7)
                .min((rows.saturating_mul(3) / 4).clamp(1, 18))
        } else {
            0
        };
        let mut tool_rows = self.saved_tools.as_ref().map_or_else(
            || self.tools.rows(columns, tool_budget),
            |(_, panel)| panel.rows(columns, tool_budget),
        );
        if let Some(history) = &mut self.history {
            let live = self.live_tool_group;
            if let Some(id) = live {
                let live_rows = self.tools.rows(columns.max(24), tool_budget.max(1));
                if let Some(first) = live_rows.first() {
                    let label = first.text.replacen("▼", "▸", 1);
                    history.update_group(id, label);
                }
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
        let hint = picker.is_some() && rows >= 4 + base_extras;
        let extras_below = extras_without_timing + usize::from(hint);
        let reserved = 2 + extras_below + timing_rows.len() + tool_rows.len();
        let limit = rows.saturating_sub(reserved).min(8);
        let (menu, selected): (Vec<String>, usize) = if let Some(picker) = picker {
            (
                picker
                    .options
                    .iter()
                    .skip(picker.selected.saturating_sub(limit.saturating_sub(1)))
                    .take(limit)
                    .map(|(label, _)| label.clone())
                    .collect(),
                picker.selected.min(limit.saturating_sub(1)),
            )
        } else {
            let selected = self.editor.completion_index();
            let start = selected.saturating_sub(limit.saturating_sub(1));
            (
                self.editor
                    .suggestions()
                    .iter()
                    .skip(start)
                    .take(limit)
                    .map(|(name, description)| format!("{name}  {description}"))
                    .collect(),
                selected - start,
            )
        };
        let menu_rows = menu.len();
        let mouse_enabled = self
            .tools
            .mouse_mode
            .enabled(self.history.is_some() || !tool_rows.is_empty());
        (self.drawn, self.tools.editor_hits) = view_with_hits(
            &self.editor,
            &self.tail,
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
        if finished {
            header.push(clip_row("[task finished]", columns));
        }
        if let Some(status) = status {
            header.push(
                if self.tools.current_step > 0 && self.task_status.is_some() {
                    clip_row(
                        &format!("{status} · Step {}", self.tools.current_step),
                        columns,
                    )
                } else {
                    clip_row(status, columns)
                },
            );
        }
        let menu_start = header.len();
        if self.dock.is_some() {
            header.extend(menu.iter().enumerate().map(|(index, name)| {
                clip_row(
                    &format!("{} {name}", if index == selected { ">" } else { " " }),
                    columns,
                )
            }));
            if let Some(picker) = picker.filter(|_| hint) {
                header.push(clip_row(picker.kind.hint(), columns));
            }
        }
        let menu_end = header.len();
        header.extend(timing_rows.iter().map(|row| clip_row(row, columns)));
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
        let tracking = mouse_enabled
            && (self.history.is_some() || picker.is_none())
            && columns > 1
            && std::env::var_os("I_NO_MOUSE").is_none();
        if tracking != self.tools.tracking {
            stderr.write_all(if tracking {
                b"\x1b[?1000h\x1b[?1006h"
            } else {
                b"\x1b[?1006l\x1b[?1000l"
            })?;
            self.tools.tracking = tracking;
            if !tracking {
                self.tools.awaiting = None;
            }
        }
        let mut fixed = self
            .history
            .as_ref()
            .and(self.dock.as_ref())
            .map(|_| Vec::new());
        if let Some(dock) = &mut self.dock {
            let height = self.drawn.text.split('\n').count() + usize::from(footer.is_some());
            let top = rows.saturating_sub(height - 1).max(1);
            if let Some(history) = &mut self.history {
                history.paint(&mut stderr, columns, top - 1)?;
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
            } else if (menu_start..menu_end).contains(&index)
                && index - menu_start == selected
                && selected < menu_rows
            {
                SELECTED_PANEL
            } else if index < header_count {
                DIM
            } else {
                self.panel.as_deref().unwrap_or(USER_PANEL)
            };
            let fill = index >= header_count || style == SELECTED_PANEL;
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
        if let Some(footer) = footer {
            let label = footer_row(footer, columns);
            let style = if self.markdown { DIM } else { "" };
            if let Some(lines) = &mut fixed {
                let mut bytes = Vec::new();
                paint_row(&mut bytes, &label, style, false)?;
                lines.push(bytes);
            } else {
                stderr.write_all(b"\r\n")?;
                paint_row(&mut stderr, &label, style, false)?;
            }
        }
        if let Some(lines) = fixed {
            self.dock.as_mut().unwrap().frame.patch(
                &mut stderr,
                self.size,
                lines,
                self.drawn.row,
                self.drawn.column,
            )?;
            return stderr.flush();
        }
        for (index, name) in menu.iter().enumerate().filter(|_| self.dock.is_none()) {
            let label = clip_row(
                &format!("{} {name}", if index == selected { ">" } else { " " }),
                columns,
            );
            stderr.write_all(b"\r\n")?;
            let style = if !self.markdown {
                ""
            } else if index == selected {
                SELECTED_PANEL
            } else {
                DIM
            };
            paint_row(&mut stderr, &label, style, index == selected)?;
        }
        if let Some(picker) = picker.filter(|_| hint && self.dock.is_none()) {
            let label = clip_row(picker.kind.hint(), columns);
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
