use super::{
    console_editor::continuation,
    console_tools::ToolLog,
    console_ui::{ToolHit, ToolRow, clip_row},
};
use std::{
    collections::VecDeque,
    io::{self, Write},
};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

const MAX_LINES: usize = 4096;
const MAX_BYTES: usize = 512 * 1024;
const RESET: &str = "\x1b[0m";
pub(super) const USER_PANEL: &str = "\x1b[38;5;254;48;5;238m";

pub(super) use i_session::dialogue::SavedMessage;

type ArchiveRow = (String, Option<usize>);
struct Line {
    text: String,
    rows: Vec<String>,
    group: Option<usize>,
}

// Page counts stay cheap to retain. Rewrap evicted pages only if the viewport revisits them.
#[derive(Default)]
struct Archive {
    older: Option<super::console_sessions::DialogueReader>,
    pages: Vec<Vec<SavedMessage>>,
    color: bool,
    sizes: Vec<usize>,
    cached: VecDeque<(usize, Vec<ArchiveRow>)>,
    tools: Vec<Vec<serde_json::Value>>,
    rows: usize,
}

impl Archive {
    fn page_rows(&mut self, page: usize, columns: usize) -> &[ArchiveRow] {
        let cached = self.cached.iter().position(|(id, _)| *id == page);
        let entry = if let Some(index) = cached {
            self.cached.remove(index).unwrap()
        } else {
            let color = self.color;
            let rows = self.pages[page]
                .iter()
                .flat_map(|message| {
                    let mut fence = None;
                    message
                        .text
                        .split('\n')
                        .enumerate()
                        .flat_map(move |(index, line)| {
                            let line = line.replace('\t', "    ");
                            if message.is_user {
                                let indent = if index > 0 { continuation(columns) } else { "" };
                                wrap_panel(&format!("{indent}{line}"), columns, color)
                            } else if color && message.group.is_none() {
                                let rendered = super::markdown::render_line(
                                    &line,
                                    &mut fence,
                                    super::markdown::Style { color },
                                );
                                wrap(&rendered, columns)
                            } else {
                                wrap(&line, columns)
                            }
                        })
                        .enumerate()
                        .map(|(index, row)| (row, if index == 0 { message.group } else { None }))
                        .chain(std::iter::once((String::new(), None)))
                })
                .collect();
            (page, rows)
        };
        self.cached.push_back(entry);
        if self.cached.len() > 2 {
            self.cached.pop_front();
        }
        &self.cached.back().unwrap().1
    }

    fn load_older(&mut self, columns: usize) -> bool {
        let page = self.sizes.len();
        if page == self.pages.len() {
            let Some(reader) = self.older.as_mut() else {
                return false;
            };
            match reader.next_page(&mut self.tools) {
                Ok(messages) if !messages.is_empty() => self.pages.push(messages),
                Ok(_) => {
                    self.older = None;
                    return false;
                }
                Err(_) => {
                    self.older = None;
                    self.pages.push(vec![SavedMessage {
                        text: "[Older history unavailable. Resume to refresh.]".into(),
                        is_user: false,
                        group: None,
                    }]);
                }
            }
        }
        let size = self.page_rows(page, columns).len();
        self.sizes.push(size);
        self.rows += size;
        true
    }

    fn resize(&mut self, columns: usize, needed: usize) {
        self.cached.clear();
        self.sizes.clear();
        self.rows = 0;
        while self.rows < needed && self.load_older(columns) {}
    }

    fn visible(&mut self, mut skip: usize, limit: usize, columns: usize) -> Vec<ArchiveRow> {
        let mut visible = Vec::new();
        if limit == 0 {
            return visible;
        }
        for page in 0..self.sizes.len() {
            let size = self.sizes[page];
            if skip >= size {
                skip -= size;
                continue;
            }
            visible.extend(
                self.page_rows(page, columns)
                    .iter()
                    .rev()
                    .skip(skip)
                    .take(limit - visible.len())
                    .cloned(),
            );
            if visible.len() == limit {
                break;
            }
            skip = 0;
        }
        visible
    }
}

pub(super) struct History {
    lines: VecDeque<Line>,
    archive: Archive,
    bytes: usize,
    columns: usize,
    total_rows: usize,
    offset: usize,
    height: usize,
    dirty: bool,
    panel: Option<String>,
    hits: Vec<(usize, usize, usize, ToolHit)>,
    inline: Option<(usize, Vec<ToolRow>)>,
    inline_color: bool,
    focus: Option<(usize, usize)>,
    next_group: usize,
    live_logs: VecDeque<(usize, ToolLog)>,
}

impl History {
    pub fn new(columns: usize) -> Self {
        Self {
            lines: VecDeque::new(),
            archive: Archive::default(),
            bytes: 0,
            columns,
            total_rows: 0,
            offset: 0,
            height: 0,
            dirty: true,
            panel: None,
            hits: Vec::new(),
            inline: None,
            inline_color: false,
            focus: None,
            next_group: usize::MAX,
            live_logs: VecDeque::new(),
        }
    }

    pub fn restore_saved(&mut self, saved: super::console_sessions::SavedDialogue, color: bool) {
        self.restore(saved.pages, saved.tools, color);
        self.archive.older = saved.older;
    }

    pub fn restore(
        &mut self,
        pages: Vec<Vec<SavedMessage>>,
        tools: Vec<Vec<serde_json::Value>>,
        color: bool,
    ) {
        let panel = self.panel.take();
        *self = Self::new(self.columns);
        self.panel = panel;
        self.archive.pages = pages;
        self.archive.tools = tools;
        self.archive.color = color;
        self.archive.load_older(self.columns);
    }

    pub fn tool_group_at(&self, row: usize, column: usize) -> Option<(usize, ToolHit)> {
        self.hits.iter().find_map(|&(r, width, group, hit)| {
            (r == row && column <= width).then_some((group, hit))
        })
    }

    pub fn group_log(&self, group: usize) -> Option<ToolLog> {
        self.archive
            .tools
            .get(group)
            .map(|events| ToolLog::from_archive(events))
            .or_else(|| {
                self.live_logs
                    .iter()
                    .find(|(id, _)| *id == group)
                    .map(|(_, log)| log.clone())
            })
    }

    pub fn new_group(&mut self) -> usize {
        let id = self.next_group;
        self.next_group -= 1;
        self.push(String::new());
        self.lines.back_mut().unwrap().group = Some(id);
        id
    }

    pub fn update_group(&mut self, id: usize, label: String) {
        if let Some(line) = self
            .lines
            .iter_mut()
            .rev()
            .find(|line| line.group == Some(id))
            && line.text != label
        {
            self.bytes = self.bytes - line.text.len() + label.len();
            line.text = label;
            line.rows = vec![clip_row(&line.text, self.columns)];
            self.dirty = true;
        }
    }

    pub fn remember_group(&mut self, group: usize, log: ToolLog) {
        self.live_logs.push_back((group, log));
        if self.live_logs.len() > 48 {
            self.live_logs.pop_front();
        }
    }

    pub fn focus_group(&mut self, group: usize) {
        let row = self
            .hits
            .iter()
            .find_map(|&(row, _, id, hit)| (id == group && hit == ToolHit::Group).then_some(row));
        self.focus = Some((group, row.unwrap_or(1)));
        self.dirty = true;
    }

    pub fn pin_visible_group(&mut self, group: usize) {
        if self
            .hits
            .iter()
            .any(|&(_, _, id, hit)| id == group && hit == ToolHit::Group)
        {
            self.focus_group(group);
        }
    }

    pub fn set_inline(&mut self, inline: Option<(usize, Vec<ToolRow>)>, color: bool) {
        let inline = inline.filter(|(_, rows)| rows.len() > 1);
        if self.inline != inline || self.inline_color != color {
            self.inline = inline;
            self.inline_color = color;
            self.dirty = true;
        }
    }

    fn marker_offset(&mut self, group: usize) -> Option<usize> {
        let mut below = 0;
        for line in self.lines.iter().rev() {
            if line.group == Some(group) {
                return Some(below);
            }
            below += line.rows.len();
        }
        let page = self
            .archive
            .pages
            .iter()
            .position(|page| page.iter().any(|message| message.group == Some(group)))?;
        while self.archive.sizes.len() <= page {
            self.archive.load_older(self.columns);
        }
        below += self.archive.sizes[..page].iter().sum::<usize>();
        below += self
            .archive
            .page_rows(page, self.columns)
            .iter()
            .rev()
            .position(|(_, id)| *id == Some(group))?;
        Some(below)
    }

    fn extra_rows(&self) -> usize {
        self.inline
            .as_ref()
            .map_or(0, |(_, rows)| rows.len().saturating_sub(1))
    }

    fn base_visible(
        &mut self,
        skip: usize,
        limit: usize,
    ) -> Vec<(String, Option<(usize, ToolHit)>)> {
        if limit == 0 {
            return Vec::new();
        }
        let mut rows = self
            .lines
            .iter()
            .rev()
            .flat_map(|line| line.rows.iter().rev().map(|row| (row, line.group)))
            .skip(skip)
            .take(limit)
            .map(|(row, group)| (row.clone(), group.map(|id| (id, ToolHit::Group))))
            .collect::<Vec<_>>();
        rows.extend(
            self.archive
                .visible(
                    skip.saturating_sub(self.total_rows),
                    limit - rows.len(),
                    self.columns,
                )
                .into_iter()
                .map(|(row, group)| (row, group.map(|id| (id, ToolHit::Group)))),
        );
        rows
    }

    pub fn set_panel(&mut self, panel: String) {
        self.panel = Some(panel);
        self.dirty = true;
    }

    pub fn push(&mut self, text: String) {
        let rows = wrap_live(&text, self.columns);
        self.bytes += text.len();
        self.total_rows += rows.len();
        if self.offset > 0 {
            self.offset += rows.len();
        } else {
            self.dirty = true;
        }
        self.lines.push_back(Line {
            text,
            rows,
            group: None,
        });
        while self.lines.len() > MAX_LINES || self.bytes > MAX_BYTES {
            let line = self.lines.pop_front().unwrap();
            self.bytes -= line.text.len();
            self.total_rows -= line.rows.len();
            if let Some(id) = line.group {
                self.live_logs.retain(|(group, _)| *group != id);
                if self.inline.as_ref().is_some_and(|(group, _)| *group == id) {
                    self.inline = None;
                    self.dirty = true;
                }
            }
        }
        self.clamp_offset();
    }

    pub fn scroll(&mut self, delta: isize) {
        let old = self.offset;
        self.offset = self.offset.saturating_add_signed(delta);
        if delta > 0
            && self.offset.saturating_add(self.height.max(1))
                >= self.total_rows + self.archive.rows + self.extra_rows()
        {
            self.dirty |= self.archive.load_older(self.columns);
        }
        self.clamp_offset();
        self.dirty |= old != self.offset;
    }

    pub fn page(&mut self, direction: isize) {
        self.scroll(direction * self.height.saturating_sub(1).max(1) as isize);
    }

    pub fn follow(&mut self) {
        self.dirty |= self.offset != 0;
        self.offset = 0;
    }

    fn clamp_offset(&mut self) {
        let max = (self.total_rows + self.archive.rows + self.extra_rows())
            .saturating_sub(self.height.max(1));
        if self.offset > max {
            self.offset = max;
            self.dirty = true;
        }
    }

    pub fn paint(
        &mut self,
        writer: &mut impl Write,
        columns: usize,
        height: usize,
    ) -> io::Result<()> {
        if self.columns != columns {
            self.columns = columns;
            self.total_rows = 0;
            for line in &mut self.lines {
                line.rows = if line.group.is_some() {
                    vec![clip_row(&line.text, columns)]
                } else {
                    wrap_live(&line.text, columns)
                };
                self.total_rows += line.rows.len();
            }
            self.archive.resize(
                columns,
                (self.offset + height)
                    .saturating_sub(self.total_rows)
                    .max(1),
            );
            self.dirty = true;
        }
        if self.height != height {
            if self.offset > 0 {
                // Preserve the top while browsing history, without leaving unused rows at the end.
                self.offset = (self.offset + self.height).saturating_sub(height);
            }
            self.height = height;
            self.dirty = true;
        }
        if !self.dirty {
            return Ok(());
        }
        let insertion = self
            .inline
            .as_ref()
            .map(|(id, _)| *id)
            .and_then(|id| self.marker_offset(id));
        if let Some((id, row)) = self.focus.take()
            && let Some(marker) = self.marker_offset(id)
        {
            let extra = if self
                .inline
                .as_ref()
                .is_some_and(|(active, _)| *active == id)
            {
                self.extra_rows()
            } else {
                0
            };
            // If a group is near the bottom, leave enough room to actually see its children.
            let row = row.min(height.saturating_sub(extra.min(height / 2)).max(1));
            self.offset = (marker + extra).saturating_sub(height.saturating_sub(row));
        }
        self.clamp_offset();
        let start = self.offset;
        let end = start + height;
        let mut drawn;
        if let Some(marker) = insertion {
            drawn = self.base_visible(start, end.min(marker).saturating_sub(start));
            let (id, panel) = self.inline.as_ref().unwrap();
            let after = marker + panel.len();
            let first = start.saturating_sub(marker);
            let count = end.min(after).saturating_sub(start.max(marker));
            drawn.extend(panel.iter().rev().skip(first).take(count).map(|row| {
                let label = clip_row(&row.text, columns);
                let label = if self.inline_color && row.hit.is_none() && !row.color.is_empty() {
                    format!("{}{label}{RESET}", row.color)
                } else {
                    label
                };
                (label, row.hit.map(|hit| (*id, hit)))
            }));
            let older = start.max(after);
            drawn
                .extend(self.base_visible(older - (after - marker - 1), end.saturating_sub(older)));
        } else {
            drawn = self.base_visible(start, height);
        }
        self.hits.clear();
        for (i, (row, hit)) in drawn.iter().rev().enumerate() {
            write!(writer, "\x1b[{};1H\x1b[2K", i + 1)?;
            self.write_themed(writer, row)?;
            if let Some((group, hit)) = hit {
                let width = row.strip_suffix(RESET).unwrap_or(row).width();
                self.hits.push((i + 1, width, *group, *hit));
            }
        }
        let visible = drawn.len();
        for i in visible..height {
            write!(writer, "\x1b[{};1H\x1b[2K", i + 1)?;
        }
        self.dirty = false;
        Ok(())
    }

    pub fn replay(&self, writer: &mut impl Write) -> io::Result<()> {
        for line in &self.lines {
            self.write_themed(writer, &line.text)?;
            writer.write_all(b"\r\n")?;
        }
        Ok(())
    }

    fn write_themed(&self, writer: &mut impl Write, row: &str) -> io::Result<()> {
        if let Some(panel) = &self.panel
            && let Some(text) = row.strip_prefix(USER_PANEL)
        {
            write!(writer, "{panel}{text}")
        } else {
            writer.write_all(row.as_bytes())
        }
    }
}

fn wrap_live(text: &str, columns: usize) -> Vec<String> {
    if let Some(text) = text
        .strip_prefix(USER_PANEL)
        .and_then(|line| line.strip_prefix("\x1b[2K"))
        .and_then(|line| line.strip_suffix(RESET))
    {
        return wrap_panel(text, columns, true);
    }
    wrap(text, columns)
}

fn wrap_panel(text: &str, columns: usize, color: bool) -> Vec<String> {
    let rows = wrap_indented(text, columns, continuation(columns));
    if !color {
        return rows;
    }
    rows.into_iter()
        .map(|row| {
            format!(
                "{USER_PANEL}{}\x1b[K{RESET}",
                row.strip_suffix(RESET).unwrap_or(&row)
            )
        })
        .collect()
}

fn wrap(text: &str, columns: usize) -> Vec<String> {
    wrap_indented(text, columns, "")
}

fn wrap_indented(text: &str, columns: usize, indent: &str) -> Vec<String> {
    let columns = columns.saturating_sub(1).max(1);
    let mut rows = vec![String::new()];
    let mut styles = String::new();
    let mut used = 0;
    let mut remaining = text;
    loop {
        let (plain, escape) = remaining.split_once('\x1b').unwrap_or((remaining, ""));
        for cluster in plain.graphemes(true) {
            let width = cluster.width();
            if width > columns {
                continue;
            }
            if used + width > columns {
                rows.last_mut().unwrap().push_str(RESET);
                let padding = if indent.len() + width <= columns {
                    indent
                } else {
                    ""
                };
                rows.push(format!("{styles}{padding}"));
                used = padding.len();
            }
            rows.last_mut().unwrap().push_str(cluster);
            used += width;
        }
        let Some(csi) = escape.strip_prefix('[') else {
            break;
        };
        let Some((end, kind)) = csi.char_indices().find(|(_, c)| ('@'..='~').contains(c)) else {
            break;
        };
        let params = &csi[..end];
        if kind == 'm' && params.bytes().all(|b| b.is_ascii_digit() || b == b';') {
            let sgr = format!("\x1b[{params}m");
            if matches!(params, "" | "0") {
                styles.clear();
            } else if styles.len() + sgr.len() <= 256 {
                styles.push_str(&sgr);
            }
            rows.last_mut().unwrap().push_str(&sgr);
        }
        remaining = &csi[end + 1..];
    }
    rows.last_mut().unwrap().push_str(RESET);
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restored_markdown_matches_live_rendering_without_touching_user_text() {
        let mut archive = Archive {
            color: true,
            ..Default::default()
        };
        let raw = "- **bold** [docs](https://example.org)";
        archive.pages.push(vec![
            SavedMessage {
                text: "> **user**".into(),
                is_user: true,
                group: None,
            },
            SavedMessage {
                text: format!("{raw}\n\x60\x60\x60\n**literal**"),
                is_user: false,
                group: None,
            },
            SavedMessage {
                text: raw.into(),
                is_user: false,
                group: None,
            },
        ]);
        let rows = archive.page_rows(0, 100);
        assert!(rows[0].0.contains("**user**"));
        let live =
            crate::markdown::render_line(raw, &mut None, crate::markdown::Style { color: true });
        assert!(live.contains("\x1b[1mbold") && live.contains("\x1b[4;36mdocs"));
        assert_eq!(rows[2].0, wrap(&live, 100)[0]);
        assert!(rows[4].0.contains("**literal**"));
        assert_eq!(rows[6].0, rows[2].0);
    }

    #[test]
    fn wrapping_keeps_style_and_cjk_width() {
        let rows = wrap("\x1b[31m甲乙a\x1b[0m", 5);
        assert_eq!(rows, ["\x1b[31m甲乙\x1b[0m", "\x1b[31ma\x1b[0m\x1b[0m"]);
    }

    #[test]
    fn user_panel_fills_every_wrapped_row() {
        let rows = wrap_live(&format!("{USER_PANEL}\x1b[2K> 中文{RESET}"), 5);
        assert_eq!(
            rows,
            [
                format!("{USER_PANEL}> 中\x1b[K{RESET}"),
                format!("{USER_PANEL}  文\x1b[K{RESET}"),
            ]
        );
    }

    #[test]
    fn scrollback_keeps_its_position_when_output_arrives() {
        let mut history = History::new(80);
        for line in ["one", "two", "three"] {
            history.push(line.into());
        }
        let mut out = Vec::new();
        history.paint(&mut out, 80, 2).unwrap();
        history.scroll(1);
        history.push("four".into());
        out.clear();
        history.paint(&mut out, 80, 2).unwrap();
        let frame = String::from_utf8(out).unwrap();
        assert!(frame.contains("one") && frame.contains("two") && !frame.contains("four"));
    }

    #[test]
    fn archived_pages_are_opened_progressively_and_can_be_revisited() {
        let mut history = History::new(80);
        history.restore(
            (1..=4)
                .rev()
                .map(|n| {
                    vec![SavedMessage {
                        text: format!("turn {n}"),
                        is_user: false,
                        group: None,
                    }]
                })
                .collect(),
            Vec::new(),
            false,
        );
        let mut out = Vec::new();
        history.paint(&mut out, 80, 2).unwrap();
        assert_eq!(history.archive.sizes.len(), 1);
        for expected in [3, 2, 1] {
            history.scroll(2);
            out.clear();
            history.paint(&mut out, 80, 2).unwrap();
            assert!(String::from_utf8_lossy(&out).contains(&format!("turn {expected}")));
        }
        assert_eq!(history.archive.cached.len(), 2);
        history.follow();
        out.clear();
        history.paint(&mut out, 80, 2).unwrap();
        assert!(String::from_utf8_lossy(&out).contains("turn 4"));
        history.push("live".into());
        out.clear();
        history.paint(&mut out, 80, 3).unwrap();
        let frame = String::from_utf8_lossy(&out);
        assert!(frame.find("turn 4").unwrap() < frame.find("live").unwrap());
    }

    #[test]
    fn collapsing_the_panel_fills_the_gap_and_keeps_a_scrolled_anchor() {
        let mut history = History::new(80);
        for n in 1..=8 {
            history.push(format!("line {n}"));
        }
        let mut out = Vec::new();
        history.paint(&mut out, 80, 3).unwrap();
        out.clear();
        history.paint(&mut out, 80, 5).unwrap();
        let frame = String::from_utf8_lossy(&out);
        assert!(frame.starts_with("\x1b[1;1H\x1b[2Kline 4"));
        assert!(frame.contains("\x1b[5;1H\x1b[2Kline 8"));
        history.scroll(2);
        out.clear();
        history.paint(&mut out, 80, 3).unwrap();
        let anchor = "\x1b[1;1H\x1b[2Kline 2";
        assert!(String::from_utf8_lossy(&out).starts_with(anchor));
        out.clear();
        history.paint(&mut out, 80, 4).unwrap();
        assert!(String::from_utf8_lossy(&out).starts_with(anchor));
    }
}
