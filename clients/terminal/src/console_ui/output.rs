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
            let rendered = markdown::render_line(
                line.strip_suffix('\r').unwrap_or(&line),
                &mut self.markdown_fence,
                self.markdown_style,
            );
            if self.mode.is_some() {
                self.text(&rendered)?;
                self.text("\n")?;
            } else {
                writeln!(io::stdout(), "{rendered}")?;
            }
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
        let rendered = markdown::render_line(&line, &mut self.markdown_fence, self.markdown_style);
        if self.mode.is_some() {
            self.text(&rendered)?;
            self.finish_tail()?;
        } else {
            writeln!(io::stdout(), "{rendered}")?;
        }
        Ok(())
    }
    pub(super) fn end_markdown(&mut self) -> io::Result<()> {
        self.flush_markdown_line()?;
        self.markdown_fence = None;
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
