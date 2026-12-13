use super::*;

impl Ui {
    pub fn open_numbered_picker(
        &mut self,
        kind: PickerKind,
        labels: Vec<String>,
    ) -> io::Result<()> {
        self.open_picker(
            kind,
            labels
                .into_iter()
                .enumerate()
                .map(|(index, label)| (label, (index + 1).to_string()))
                .collect(),
            0,
        )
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
                kind,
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
        if self.picker.is_some() {
            self.clear()?;
            self.picker = None;
            self.draw()?;
        }
        Ok(())
    }
}
