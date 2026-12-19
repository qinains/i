use super::*;

fn inspection_rows(body: &str, columns: usize) -> Vec<String> {
    let columns = columns.saturating_sub(5).max(1);
    let mut output = Vec::new();
    for line in body.lines() {
        let mut row = String::new();
        let mut used = 0;
        for cluster in line.graphemes(true) {
            let (display, width) = glyph(cluster);
            if used > 0 && used + width > columns {
                output.push(std::mem::take(&mut row));
                used = 0;
            }
            row.push_str(&display);
            used += width;
        }
        output.push(row);
    }
    output
}

#[cfg(test)]
#[test]
fn inspection_wraps_without_interpreting_terminal_control_sequences() {
    let rows = inspection_rows("abcdef\n\x1b[2Jmalicious", 9);
    assert!(rows.len() > 2);
    assert!(rows.iter().all(|row| !row.contains('\x1b')));
    assert!(rows.join("").contains("malicious"));
}

impl Ui {
    pub fn draft_text(&self) -> String {
        self.editor.draft_text()
    }
    pub fn apply_draft(&mut self, text: &str) -> io::Result<()> {
        self.clear()?;
        self.editor.replace_draft(text);
        self.draw()
    }
    pub fn preview_draft(&mut self, text: &str) -> io::Result<()> {
        let rows = inspection_rows(text, self.size.0)
            .into_iter()
            .map(|line| (line, "apply".into()))
            .collect();
        self.open_picker(PickerKind::Preview, rows, 0)
    }

    pub fn inspect(&mut self, title: &str, body: &str) -> io::Result<()> {
        self.inspect_kind(PickerKind::Inspect, title, body)
    }

    pub fn inspect_usage(&mut self, body: &str) -> io::Result<()> {
        self.inspect_kind(PickerKind::Usage, "Codex usage", body)
    }

    fn inspect_kind(&mut self, kind: PickerKind, title: &str, body: &str) -> io::Result<()> {
        if !self.is_interactive() {
            return self.note(body);
        }
        if self
            .picker_kind()
            .is_some_and(|active| !matches!(active, PickerKind::Inspect | PickerKind::Usage))
        {
            return self.note(body);
        }
        let rows = std::iter::once((title.to_owned(), String::new()))
            .chain(
                inspection_rows(body, self.size.0)
                    .into_iter()
                    .map(|line| (line, String::new())),
            )
            .collect();
        self.open_picker(kind, rows, 0)
    }
    // An unanswered remote prompt must not become a task when another client replies.
    #[cfg(unix)]
    pub fn swap_editor(&mut self, editor: &mut Editor) {
        std::mem::swap(&mut self.editor, editor);
    }

    pub fn present_question(&mut self, spec: &serde_json::Value, hint: &str) -> io::Result<()> {
        let mut label = format!("? {}", spec["question"].as_str().unwrap_or_default());
        let options = spec["options"]
            .as_array()
            .into_iter()
            .flatten()
            .enumerate()
            .map(|(index, item)| {
                format!(
                    "{}. {}",
                    (b'A' + index as u8) as char,
                    item.as_str().unwrap_or_default()
                )
            })
            .collect::<Vec<_>>();
        if self.is_interactive() && !options.is_empty() {
            self.choice_note(&label)?;
            self.open_numbered_picker(PickerKind::Question, options)?;
        } else {
            for option in options {
                label.push_str(&format!("\n  {option}"));
            }
            label.push('\n');
            label.push_str(hint);
            self.choice_note(&label)?;
        }

        Ok(())
    }
    pub fn dismiss_question(&mut self) -> io::Result<()> {
        if self.picker_kind() == Some(PickerKind::Question) {
            self.close_picker()?;
        }
        Ok(())
    }
    pub fn open_numbered_picker(
        &mut self,
        kind: PickerKind,
        labels: Vec<String>,
    ) -> io::Result<()> {
        let mut options: Vec<_> = labels
            .into_iter()
            .enumerate()
            .map(|(index, label)| (label, (index + 1).to_string()))
            .collect();
        if kind == PickerKind::Question {
            options.push((
                format!("   {}…", crate::labels::PICKER.manual),
                String::new(),
            ));
        }
        self.open_picker(kind, options, 0)
    }
    pub fn open_picker(
        &mut self,
        kind: PickerKind,
        options: Vec<(String, String)>,
        selected: usize,
    ) -> io::Result<()> {
        if self.mode.is_some() && !options.is_empty() {
            self.clear()?;
            self.picker = Some(ChoicePicker {
                protect_draft: kind != PickerKind::Question && !self.editor.text.is_empty(),
                kind,
                saved_editor: None,
                selected: selected.min(options.len() - 1),
                options,
            });
            self.draw()?;
        }
        Ok(())
    }
    pub fn picker_kind(&self) -> Option<PickerKind> {
        self.picker.as_ref().map(|picker| picker.kind)
    }
    pub fn close_picker(&mut self) -> io::Result<()> {
        self.local_shell = None;
        self.search = None;
        if self.picker.is_some() {
            self.clear()?;
            if let Some(editor) = self.picker.as_mut().and_then(|p| p.saved_editor.take()) {
                self.editor = editor;
            }
            self.picker = None;
            self.draw()?;
        }
        Ok(())
    }
}
