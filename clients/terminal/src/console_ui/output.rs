use super::*;

impl Ui {
    pub(super) fn finish_tail(&mut self) -> io::Result<()> {
        if !self.tail.is_empty() {
            if let Some(history) = &mut self.history {
                history.push(std::mem::take(&mut self.tail));
                return Ok(());
            }
            write!(io::stderr(), "{}\r\n", self.tail)?;
            self.advance_output_row();
            self.tail.clear();
        }
        Ok(())
    }
    pub(super) fn text(&mut self, text: &str) -> io::Result<()> {
        self.terminal_text(text, false)
    }
    pub(super) fn terminal_text(&mut self, text: &str, diagnostic: bool) -> io::Result<()> {
        for c in text.chars() {
            match c {
                '\n' => {
                    let style = if diagnostic && self.markdown && self.tail.starts_with("tool: ") {
                        DIM
                    } else {
                        ""
                    };
                    if let Some(history) = &mut self.history {
                        let text = std::mem::take(&mut self.tail);
                        history.push(if style.is_empty() {
                            text
                        } else {
                            format!("{style}{text}{RESET}")
                        });
                        continue;
                    }
                    let mut stderr = io::stderr().lock();
                    paint_row(&mut stderr, &self.tail, style, false)?;
                    stderr.write_all(b"\r\n")?;
                    self.advance_output_row();
                    self.tail.clear();
                }
                '\r' => {}
                '\t' => self.tail.push_str("    "),
                '\x1b' => self.tail.push('\x1b'),
                c if c.is_control() => self.tail.push_str(&format!("\\u{{{:x}}}", c as u32)),
                c => self.tail.push(c),
            }
            if self.tail.len() >= 8192 {
                self.finish_tail()?;
            }
        }
        Ok(())
    }
    pub(super) fn advance_output_row(&mut self) {
        if let Some(dock) = &mut self.dock {
            let (columns, rows) = self.size;
            let line = visible_output(&self.tail);
            dock.output_row =
                (dock.output_row + 1 + reflow_rows(&line, usize::MAX, columns)).min(rows);
        }
    }
    /// stdout is assistant text: buffer complete lines and render them as Markdown.
    pub(super) fn write_markdown(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.markdown_line.extend_from_slice(bytes);
        while let Some(index) = self.markdown_line.iter().position(|byte| *byte == b'\n') {
            let line = String::from_utf8_lossy(&self.markdown_line[..index]).into_owned();
            self.markdown_line.drain(..=index);
            let line = line.strip_suffix('\r').unwrap_or(&line);
            if self.markdown_fence.is_none() && markdown::table_row(line).is_some() {
                self.markdown_table.push(line.to_owned());
                if self.markdown_table.iter().map(String::len).sum::<usize>() > 1_000_000 {
                    self.flush_markdown_table()?;
                }
                continue;
            }
            self.flush_markdown_table()?;
            self.markdown_row(line, true)?;
        }
        if self.markdown_line.len() > 1_000_000 {
            self.flush_markdown_line()?;
        }
        Ok(())
    }
    pub(super) fn flush_markdown_line(&mut self) -> io::Result<()> {
        if self.markdown_line.is_empty() {
            return Ok(());
        }
        let line = String::from_utf8_lossy(&self.markdown_line).into_owned();
        self.markdown_line.clear();
        if self.markdown_fence.is_none() && markdown::table_row(&line).is_some() {
            self.markdown_table.push(line);
            return Ok(());
        }
        self.flush_markdown_table()?;
        self.markdown_row(&line, false)
    }
    fn markdown_row(&mut self, line: &str, newline: bool) -> io::Result<()> {
        let inside = self.markdown_fence.is_some();
        let mut rendered =
            markdown::render_line(line, &mut self.markdown_fence, self.markdown_style);
        let mut copy = None;
        if self.history.is_some() {
            if !inside && self.markdown_fence.is_some() {
                self.markdown_code = Some(String::new());
            } else if inside && self.markdown_fence.is_none() {
                copy = self.markdown_code.take().filter(|s| !s.is_empty());
                if copy.is_some() {
                    rendered.push_str(" [Copy]");
                }
            } else if let Some(code) = &mut self.markdown_code {
                code.push_str(line);
                code.push('\n');
                if code.len() > 512 * 1024 {
                    self.markdown_code = None;
                }
            }
        }
        if self.mode.is_some() {
            self.text(&rendered)?;
            if newline {
                self.text("\n")?;
            } else {
                self.finish_tail()?;
            }
            if let (Some(history), Some(code)) = (&mut self.history, copy) {
                history.mark_copy(code.into());
            }
        } else {
            writeln!(io::stdout(), "{rendered}")?;
        }
        Ok(())
    }
    pub(super) fn end_markdown(&mut self) -> io::Result<()> {
        self.flush_markdown_line()?;
        self.flush_markdown_table()?;
        self.markdown_fence = None;
        self.markdown_code = None;
        Ok(())
    }
    fn flush_markdown_table(&mut self) -> io::Result<()> {
        if self.markdown_table.is_empty() {
            return Ok(());
        }
        let text = std::mem::take(&mut self.markdown_table).join("\n");
        let rendered = markdown::render_width(&text, self.markdown_style, self.size.0);
        if self.mode.is_some() {
            self.text(&rendered)?;
            self.text("\n")?;
        } else {
            writeln!(io::stdout(), "{rendered}")?;
        }
        Ok(())
    }
    pub(super) fn decode(&mut self, stream: usize, bytes: &[u8], end: bool) -> io::Result<()> {
        if stream == 0 && self.markdown {
            self.utf8[0].extend_from_slice(bytes);
            let (valid, skip) = match std::str::from_utf8(&self.utf8[0]) {
                Ok(_) => (self.utf8[0].len(), 0),
                Err(error) => (
                    error.valid_up_to(),
                    error.error_len().unwrap_or(if end {
                        self.utf8[0].len() - error.valid_up_to()
                    } else {
                        0
                    }),
                ),
            };
            let text = String::from_utf8_lossy(&self.utf8[0][..valid]).replace('\x1b', "\\u{1b}");
            self.utf8[0].drain(..valid + skip);
            return self.write_markdown(text.as_bytes());
        }
        self.utf8[stream].extend_from_slice(bytes);
        loop {
            let (valid, skip) = match std::str::from_utf8(&self.utf8[stream]) {
                Ok(_) => (self.utf8[stream].len(), 0),
                Err(error) => (
                    error.valid_up_to(),
                    error.error_len().unwrap_or(if end {
                        self.utf8[stream].len() - error.valid_up_to()
                    } else {
                        0
                    }),
                ),
            };
            let text =
                String::from_utf8_lossy(&self.utf8[stream][..valid]).replace('\x1b', "\\u{1b}");
            self.terminal_text(&text, stream == 1)?;
            if skip > 0 {
                self.text("\u{fffd}")?;
            }
            self.utf8[stream].drain(..valid + skip);
            if skip == 0 {
                break;
            }
        }
        Ok(())
    }
    pub fn drain(&mut self) -> io::Result<()> {
        let events: Vec<_> = self.output.try_iter().take(128).collect();
        if events.is_empty() {
            return Ok(());
        }
        self.clear()?;
        for event in events {
            #[cfg(unix)]
            if let Some(host) = self.publisher.upgrade()
                && let Ok(mut state) = host.lock()
            {
                match &event {
                    Output::Bytes(0, bytes) => {
                        let _ = state.emit(crate::share::HostEvent::output(bytes));
                    }
                    Output::End(0) => {
                        let _ = state.emit(crate::share::HostEvent::OutputEnd);
                    }
                    _ => {}
                }
            }
            if let Some(history) = &mut self.history {
                history.assistant_output =
                    self.markdown && matches!(&event, Output::Bytes(0, _) | Output::End(0));
            }
            match event {
                Output::Bytes(stream, bytes) if self.mode.is_some() => {
                    self.decode(stream, &bytes, false)?
                }
                Output::End(stream) if self.mode.is_some() => {
                    self.decode(stream, &[], true)?;
                    self.finish_tail()?;
                    if stream == 0 && self.markdown {
                        self.end_markdown()?;
                    }
                }
                Output::Bytes(0, bytes) => {
                    io::stdout().write_all(&bytes)?;
                    io::stdout().flush()?;
                }
                Output::Bytes(_, bytes) => {
                    io::stderr().write_all(&bytes)?;
                    io::stderr().flush()?;
                }
                _ => {}
            }
            if let Some(history) = &mut self.history {
                history.assistant_output = false;
            }
        }
        self.draw()
    }
    pub fn note(&mut self, text: &str) -> io::Result<()> {
        if self.mode.is_none() {
            return writeln!(io::stderr(), "{text}");
        }
        self.clear()?;
        self.finish_tail()?;
        self.text(text)?;
        if !text.ends_with('\n') {
            self.text("\n")?;
        }
        self.draw()
    }
    pub fn color_enabled(&self) -> bool {
        self.markdown
    }
}

#[test]
fn streamed_table_keeps_split_utf8_separate_from_diagnostics() -> io::Result<()> {
    let mut ui = crate::console_ui::tests::decoder();
    ui.history = Some(History::new(80));
    ui.markdown = true;
    ui.decode(0, b"| key | value |\r\n| --- | --- |\r\n| a | \xe4", false)?;
    ui.decode(1, b"tool: read\t\x07\r\npending", false)?;
    ui.decode(0, b"\xbd\xa0\x1b[2J |", true)?;
    ui.flush_markdown_line()?;
    assert_eq!(
        ui.markdown_table,
        [
            "| key | value |",
            "| --- | --- |",
            "| a | \u{4f60}\\u{1b}[2J |"
        ]
    );
    assert!(ui.markdown_line.is_empty() && ui.utf8[0].is_empty());
    assert_eq!(ui.tail, "pending");
    ui.finish_tail()?;
    let mut transcript = Vec::new();
    ui.history.as_ref().unwrap().replay(&mut transcript)?;
    assert_eq!(
        transcript,
        format!("{DIM}tool: read    \\u{{7}}{RESET}\r\npending\r\n").as_bytes()
    );
    Ok(())
}

#[test]
fn long_output_flushes_only_after_a_complete_character() -> io::Result<()> {
    let mut ui = crate::console_ui::tests::decoder();
    ui.history = Some(History::new(80));
    let prefix = "x".repeat(8191);
    ui.decode(0, prefix.as_bytes(), false)?;
    ui.decode(0, b"\xc3", false)?;
    assert_eq!(ui.tail, prefix);
    ui.decode(0, b"\xa9end", true)?;
    assert_eq!(ui.tail, "end");
    ui.finish_tail()?;
    let mut transcript = Vec::new();
    ui.history.as_ref().unwrap().replay(&mut transcript)?;
    assert_eq!(transcript, format!("{prefix}\u{e9}\r\nend\r\n").as_bytes());
    Ok(())
}
