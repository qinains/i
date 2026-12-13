use super::*;

pub(super) fn editor_size() -> (usize, usize) {
    let (columns, rows) = terminal_mode::size();
    (columns.clamp(1, 4096), rows.max(1))
}
pub(super) fn panel_for_background([r, g, b]: [u8; 3]) -> String {
    let luma = 2126 * u32::from(r) + 7152 * u32::from(g) + 722 * u32::from(b);
    let target = if luma < 1_280_000 { 255 } else { 0 };
    let tint = |component: u8| (u32::from(component) * 88 + target * 12) / 100;
    format!("\x1b[39;48;2;{};{};{}m", tint(r), tint(g), tint(b))
}
pub(super) fn visible_output(text: &str) -> std::borrow::Cow<'_, str> {
    if !text.contains('\x1b') {
        return text.into();
    }
    // The local Markdown and console renderers emit only CSI styling/erase sequences.
    let mut visible = String::new();
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c == '\x1b' && chars.next() == Some('[') {
            for c in chars.by_ref() {
                if ('@'..='~').contains(&c) {
                    break;
                }
            }
        } else {
            visible.push(c);
        }
    }
    visible.into()
}

pub(super) fn reflow_cursor_row(view: &View, columns: usize) -> usize {
    view.text
        .split('\n')
        .enumerate()
        .take(view.row + 1)
        .map(|(row, line)| {
            if row == view.row {
                reflow_rows(line, view.column, columns)
            } else {
                1 + reflow_rows(line, usize::MAX, columns)
            }
        })
        .sum()
}

pub(super) fn reflow_rows(text: &str, cursor: usize, columns: usize) -> usize {
    let (mut row, mut column, mut cells) = (0, 0, 0);
    for cluster in text.graphemes(true) {
        if cells >= cursor {
            break;
        }
        let width = glyph(cluster).1;
        if column + width > columns {
            row += 1;
            column = 0;
        }
        column += width;
        cells += width;
    }
    row
}
