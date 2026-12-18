use super::*;

use crate::statusline::Bottom;

#[derive(Default)]
pub(super) struct FooterHits {
    row: usize,
    spans: Vec<(std::ops::RangeInclusive<usize>, Bottom)>,
}

impl FooterHits {
    pub fn at(&self, row: usize, column: usize) -> Option<Bottom> {
        if self.row != row {
            return None;
        }
        self.spans
            .iter()
            .find(|(span, _)| span.contains(&column))
            .map(|(_, field)| *field)
    }
}

fn footer_warning(kind: Bottom, field: &str) -> &'static str {
    let percent = field
        .split_whitespace()
        .find_map(|s| s.strip_suffix('%')?.parse::<u32>().ok());
    match (kind, percent) {
        (Bottom::Context, Some(95..)) | (Bottom::Quota, Some(0..=5)) => "\x1b[0;31m",
        (Bottom::Context, Some(85..)) | (Bottom::Quota, Some(6..=15)) => "\x1b[0;33m",
        _ => "",
    }
}

pub(super) fn footer_row(
    fields: &[(Bottom, String)],
    columns: usize,
    row: usize,
    hits: &mut FooterHits,
    styled: bool,
) -> String {
    hits.row = row;
    hits.spans.clear();
    use Bottom::*;
    let cells = |s: &str| s.graphemes(true).map(|g| glyph(g).1).sum::<usize>();
    let mut visible: Vec<_> = fields
        .iter()
        .map(|(k, s)| (*k, std::borrow::Cow::Borrowed(s.as_str()), cells(s)))
        .collect();
    let width = |fields: &[(Bottom, std::borrow::Cow<'_, str>, usize)]| {
        let mut previous = None;
        fields
            .iter()
            .map(|(k, _, w)| {
                let sep = crate::statusline::separator(previous, *k);
                previous = Some(*k);
                w + sep.chars().count()
            })
            .sum::<usize>()
    };
    if width(&visible) >= columns {
        for (k, s, w) in &mut visible {
            if matches!(k, Project | Git | Session) && *w > 12 {
                *s = format!("{}…", clip_row(s, 12)).into();
                *w = cells(s);
            }
        }
    }
    while visible.len() > 1 && width(&visible) >= columns {
        let index = visible
            .iter()
            .enumerate()
            .min_by_key(|(_, (k, _, _))| match k {
                Approval => 10,
                Model => 9,
                Context => 8,
                Quota => 7,
                Cache => 6,
                Cost => 5,
                Session => 4,
                Git => 3,
                Project => 2,
                _ => 1,
            })
            .unwrap()
            .0;
        if visible.len() == 2 && visible[index].0 == Model {
            let space = columns.saturating_sub(visible[1 - index].2 + 4);
            if space >= 4 {
                let (_, label, w) = &mut visible[index];
                let suffix = if label.contains(" → ") {
                    "…→"
                } else {
                    "…"
                };
                *label = format!("{}{}", clip_row(label, space + 1 - cells(suffix)), suffix).into();
                *w = cells(label);
                break;
            }
        }
        visible.remove(index);
    }
    let mut line = String::new();
    let mut used = 0;
    for (kind, field, width) in visible {
        let separator =
            crate::statusline::separator(hits.spans.last().map(|(_, kind)| *kind), kind);
        used += cells(separator);
        if used + width >= columns {
            let clipped = clip_row(&field, columns);
            hits.spans.push((1..=cells(&clipped), kind));
            return clipped;
        }
        line.push_str(separator);
        let warning = if styled {
            footer_warning(kind, &field)
        } else {
            ""
        };
        line.push_str(warning);
        line.push_str(&field);
        if !warning.is_empty() {
            line.push_str(RESET);
            line.push_str(DIM);
        }
        hits.spans.push((used + 1..=used + width, kind));
        used += width;
    }
    line
}

#[test]
fn footer_hit_targets_follow_visible_cells_and_reordering() {
    let mut hits = FooterHits::default();
    let fields = [
        (Bottom::Session, "甲乙".into()),
        (Bottom::Model, "Model:X".into()),
    ];
    assert_eq!(
        footer_row(&fields, 20, 2, &mut hits, false),
        "甲乙 · Model:X"
    );
    assert!(matches!(hits.at(2, 4), Some(Bottom::Session)));
    assert!(hits.at(2, 5).is_none());
    assert!(matches!(hits.at(2, 8), Some(Bottom::Model)));
    assert!(matches!(hits.at(2, 14), Some(Bottom::Model)));
    assert!(hits.at(1, 6).is_none());
    assert_eq!(footer_row(&fields, 10, 2, &mut hits, false), "Model:X");
    assert!(matches!(hits.at(2, 6), Some(Bottom::Model)));
    assert_eq!(footer_row(&fields[1..], 5, 3, &mut hits, false), "Mode");
    assert!(matches!(hits.at(3, 4), Some(Bottom::Model)));
    assert!(hits.at(3, 5).is_none());
}

#[test]
fn approval_survives_resizing_with_unicode_and_reordered_fields() {
    let mut hits = FooterHits::default();
    let mut fields = [
        (Bottom::Model, "GPT-6.3-Astra medium → next".into()),
        (Bottom::Git, "主题👩‍💻分支长名称123456".into()),
        (Bottom::Approval, "[auto]".into()),
    ];
    for _ in 0..2 {
        for columns in 7..100 {
            let row = footer_row(&fields, columns, 1, &mut hits, false);
            let (before, _) = row.split_once("[auto]").unwrap();
            let width = |s: &str| s.graphemes(true).map(|g| glyph(g).1).sum::<usize>();
            assert!(width(&row) < columns);
            assert!(matches!(
                hits.at(1, width(before) + 1),
                Some(Bottom::Approval)
            ));
        }
        fields.reverse();
    }
}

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
