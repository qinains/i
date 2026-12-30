use super::{
    console_editor::continuation,
    console_tools::ToolLog,
    console_ui::{ToolHit, ToolRow, clip_row},
};
use std::sync::Arc;
use std::{
    collections::VecDeque,
    io::{self, Write},
};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;
mod links;
use links::Row;

const MAX_LINES: usize = 4096;
const MAX_BYTES: usize = 512 * 1024;
const UNAVAILABLE: &str = "[Older history unavailable. Resume to refresh.]";
const RESET: &str = "\x1b[0m";
pub(super) const USER_PANEL: &str = "\x1b[38;5;254;48;5;238m";

pub(super) use i_session::dialogue::SavedMessage;

type ArchiveRow = (Row, Option<usize>);
struct Line {
    progress_call: Option<usize>,
    text: String,
    rows: Vec<Row>,
    group: Option<usize>,
    paste: Option<Box<Paste>>,
}

struct Paste {
    target: Arc<str>,
    body: String,
    open: bool,
    color: bool,
}

impl Paste {
    fn rows(&self, summary: &str, columns: usize) -> Vec<Row> {
        let label = if self.open {
            format!("▾ {}", crate::labels::UI.collapse)
        } else {
            format!("▸ {}", crate::labels::UI.expand)
        };
        let mut rows = Vec::new();
        for line in format!("> {label} · {summary}").split('\n') {
            for text in wrap_panel(line, columns, self.color) {
                let mut row = Row::from(text);
                row.links.push(links::Hit {
                    cells: 1..crate::console_ui::plain(&row.text).width() + 1,
                    url: self.target.clone(),
                });
                rows.push(row);
            }
        }
        if self.open {
            for line in self.body.split('\n') {
                rows.extend(
                    wrap_panel(&format!("  {line}"), columns, self.color)
                        .into_iter()
                        .map(Row::from),
                );
            }
        }
        rows
    }
}

// Width-independent Markdown survives a resize. Table layout is width-dependent.
struct StyledMessage {
    key: (usize, usize),
    width_dependent: bool,
    text: Arc<str>,
    copies: std::collections::HashMap<usize, Arc<str>>,
}

#[derive(Default)]
struct StyledCache(VecDeque<StyledMessage>);

impl StyledCache {
    fn get(&mut self, key: (usize, usize), raw: &str, columns: usize) -> &StyledMessage {
        let message = if let Some(i) = self.0.iter().position(|m| m.key == key) {
            self.0.remove(i).unwrap()
        } else {
            let mut copies = std::collections::HashMap::new();
            let text = super::markdown::render_with_copies(
                raw,
                super::markdown::Style { color: true },
                columns,
                &mut copies,
            );
            StyledMessage {
                key,
                width_dependent: raw.contains('|'),
                text: text.into(),
                copies,
            }
        };
        self.0.push_back(message);
        while self.0.len() > 1
            && (self.0.len() > 32
                || self.0.iter().map(|m| m.text.len()).sum::<usize>() > 256 * 1024)
        {
            self.0.pop_front();
        }
        self.0.back().unwrap()
    }
}

// The initial page and in-memory transcripts have no prior cursor. For older
// pages retain the cursor and the original tool IDs, not the decoded text.
enum Page {
    Fixed(Vec<SavedMessage>),
    Indexed {
        cursor: super::console_sessions::DialogueReader,
        groups: std::ops::Range<usize>,
    },
}

impl Page {
    fn contains_group(&self, group: usize) -> bool {
        match self {
            Self::Fixed(messages) => messages.iter().any(|m| m.group == Some(group)),
            Self::Indexed { groups, .. } => groups.contains(&group),
        }
    }
}

#[derive(Default)]
pub(super) struct Archive {
    older: Option<super::console_sessions::DialogueReader>,
    pages: Vec<Page>,
    color: bool,
    // Cumulative wrapped rows from newest to oldest. Equal ends are empty pages.
    ends: Vec<usize>,
    cached: VecDeque<(usize, Vec<ArchiveRow>)>,
    styled: StyledCache,
    tools: Vec<super::console_sessions::SavedGroup>,
    rows: usize,
}

#[test]
fn deep_archive_lookup_skips_empty_pages_and_handles_end() {
    let mut archive = Archive::default();
    assert_eq!(archive.page_start(archive.page_for(0)), 0);
    archive.ends = (1..=100_000).map(|p| p / 2 * 10).collect();
    for (offset, page) in [
        (0, 1),
        (9, 1),
        (10, 3),
        (499_999, 99_999),
        (500_000, 100_000),
    ] {
        assert_eq!(archive.page_for(offset), page);
        assert_eq!(archive.page_start(page), offset / 10 * 10);
    }
}

impl Archive {
    fn page_start(&self, page: usize) -> usize {
        if page == 0 { 0 } else { self.ends[page - 1] }
    }

    fn page_for(&self, below: usize) -> usize {
        self.ends.partition_point(|&end| end <= below)
    }

    pub fn inline(saved: super::console_sessions::SavedDialogue, color: bool) -> Self {
        Self {
            older: saved.older,
            pages: saved.pages.into_iter().map(Page::Fixed).collect(),
            tools: saved.tools,
            color,
            ..Self::default()
        }
    }

    pub fn group_log(&self, group: usize) -> Option<anyhow::Result<ToolLog>> {
        self.tools
            .get(group)
            .map(|saved| saved.events().map(|events| ToolLog::from_archive(&events)))
    }

    pub fn inline_page(&mut self, columns: usize, panel: Option<&str>) -> Option<String> {
        if !self.load_older(columns) {
            return None;
        }
        let page = self.ends.len() - 1;
        let mut output = String::new();
        for (row, group) in self.page_rows(page, columns) {
            if let Some(text) = row.text.strip_prefix(USER_PANEL) {
                output.push_str(panel.unwrap_or(USER_PANEL));
                output.push_str(text);
            } else {
                output.push_str(&row.text);
            }
            if let Some(id) = group {
                output.push_str(&format!(" · /tools saved {}", id + 1));
            }
            output.push('\n');
        }
        // The native terminal owns rows once printed. Retain only tool references.
        self.pages.clear();
        self.styled.0.clear();
        self.cached.clear();
        self.ends.clear();
        self.rows = 0;
        Some(output)
    }

    fn page_rows(&mut self, page: usize, columns: usize) -> &[ArchiveRow] {
        let cached = self.cached.iter().position(|(id, _)| *id == page);
        let entry = if let Some(index) = cached {
            self.cached.remove(index).unwrap()
        } else {
            let color = self.color;
            let restored;
            let messages = match &self.pages[page] {
                Page::Fixed(messages) => messages,
                Page::Indexed { cursor, groups } => {
                    let mut local = Vec::new();
                    let Ok(mut messages) = cursor.clone().next_page(&mut local) else {
                        return self.unavailable_page(page, columns);
                    };
                    if local.len() != groups.len() || messages.is_empty() {
                        return self.unavailable_page(page, columns);
                    }
                    for message in &mut messages {
                        if let Some(id) = &mut message.group {
                            *id += groups.start;
                        }
                    }
                    restored = messages;
                    &restored
                }
            };
            let rows = messages
                .iter()
                .enumerate()
                .flat_map(|(id, message)| {
                    let styled = (!message.is_user && color && message.group.is_none())
                        .then(|| self.styled.get((page, id), &message.text, columns));
                    let text = styled.map_or(message.text.as_str(), |m| m.text.as_ref());
                    text.split('\n')
                        .enumerate()
                        .flat_map(move |(index, line)| {
                            let line = line.replace('\t', "    ");
                            let mut rows = if message.is_user {
                                let indent = if index > 0 { continuation(columns) } else { "" };
                                wrap_panel(&format!("{indent}{line}"), columns, color)
                                    .into_iter()
                                    .map(Row::from)
                                    .collect()
                            } else {
                                let mut rows = links::rows(&line, wrap(&line, columns));
                                if let Some(row) = rows.first_mut() {
                                    row.copy = styled.and_then(|m| m.copies.get(&index)).cloned();
                                }
                                rows
                            };
                            for row in rows.iter_mut().skip(1) {
                                row.continuation = true;
                            }
                            rows
                        })
                        .enumerate()
                        .map(|(index, row)| (row, if index == 0 { message.group } else { None }))
                        .chain(std::iter::once((Row::default(), None)))
                        .collect::<Vec<_>>()
                })
                .collect();
            (page, rows)
        };
        self.cache_page(entry)
    }

    fn unavailable_page(&mut self, page: usize, columns: usize) -> &[ArchiveRow] {
        let mut rows = vec![(Row::from(clip_row(UNAVAILABLE, columns)), None)];
        rows.resize_with(
            self.ends
                .get(page)
                .map_or(1, |end| end - self.page_start(page)),
            Default::default,
        );
        self.cache_page((page, rows))
    }

    fn cache_page(&mut self, entry: (usize, Vec<ArchiveRow>)) -> &[ArchiveRow] {
        self.cached.push_back(entry);
        if self.cached.len() > 2 {
            self.cached.pop_front();
        }
        &self.cached.back().unwrap().1
    }

    fn load_older(&mut self, columns: usize) -> bool {
        let page = self.ends.len();
        let mut bookmark = None;
        if page == self.pages.len() {
            let Some(reader) = self.older.as_mut() else {
                return false;
            };
            let cursor = reader.clone();
            let start = self.tools.len();
            match reader.next_page(&mut self.tools) {
                Ok(messages) if !messages.is_empty() => {
                    bookmark = Some(Page::Indexed {
                        cursor,
                        groups: start..self.tools.len(),
                    });
                    self.pages.push(Page::Fixed(messages));
                }
                Ok(_) => {
                    self.older = None;
                    return false;
                }
                Err(_) => {
                    self.tools.truncate(start);
                    self.older = None;
                    self.pages.push(Page::Fixed(vec![SavedMessage {
                        text: UNAVAILABLE.into(),
                        is_user: false,
                        group: None,
                    }]));
                }
            }
        }
        let size = self.page_rows(page, columns).len();
        if let Some(cursor) = bookmark {
            self.pages[page] = cursor;
        }
        self.rows += size;
        self.ends.push(self.rows);
        true
    }

    fn resize(&mut self, columns: usize, needed: usize) {
        self.cached.clear();
        self.styled.0.retain(|m| !m.width_dependent);
        self.ends.clear();
        self.rows = 0;
        while self.rows < needed && self.load_older(columns) {}
    }

    fn anchor(&mut self, below: usize, columns: usize) -> Option<(usize, usize, usize)> {
        let page = self.page_for(below);
        let len = self.ends.get(page)? - below;
        let prefix = self.page_rows(page, columns).get(..len)?;
        let start = prefix.iter().rposition(|(row, _)| !row.continuation)?;
        let line = prefix[..start]
            .iter()
            .filter(|(row, _)| !row.continuation)
            .count();
        Some((page, line, prefix.len() - start - 1))
    }

    fn locate(&mut self, page: usize, line: usize, wrap: usize, columns: usize) -> Option<usize> {
        while self.ends.len() <= page {
            if !self.load_older(columns) {
                return None;
            }
        }
        let end = self.ends[page];
        let rows = self.page_rows(page, columns);
        let (start, _) = rows
            .iter()
            .enumerate()
            .filter(|(_, (row, _))| !row.continuation)
            .nth(line)?;
        let extra = rows[start + 1..]
            .iter()
            .take(wrap)
            .take_while(|(row, _)| row.continuation)
            .count();
        Some(end - start - extra)
    }

    fn visible(&mut self, mut skip: usize, limit: usize, columns: usize) -> Vec<ArchiveRow> {
        let mut visible = Vec::new();
        if limit == 0 {
            return visible;
        }
        let first = self.page_for(skip);
        skip -= self.page_start(first);
        for page in first..self.ends.len() {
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
    pub screen: Vec<String>,
    copies: Vec<(usize, Arc<str>)>,
    copied: Option<(std::sync::Weak<str>, std::time::Instant)>,
    links: Vec<(usize, links::Hit)>,
    lines: VecDeque<Line>,
    pub assistant_output: bool,
    progress_lines: usize,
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
            screen: Vec::new(),
            copies: Vec::new(),
            copied: None,
            links: Vec::new(),
            lines: VecDeque::new(),
            assistant_output: false,
            progress_lines: 0,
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
        tools: Vec<super::console_sessions::SavedGroup>,
        color: bool,
    ) {
        let panel = self.panel.take();
        *self = Self::new(self.columns);
        self.panel = panel;
        self.archive.pages = pages.into_iter().map(Page::Fixed).collect();
        self.archive.tools = tools;
        self.archive.color = color;
        self.archive.load_older(self.columns);
    }

    pub fn link_at(&self, row: usize, column: usize) -> Option<Arc<str>> {
        self.links
            .iter()
            .find(|(r, h)| *r == row && h.cells.contains(&column))
            .map(|(_, h)| h.url.clone())
    }
    pub fn code_at(&self, row: usize, column: usize) -> Option<Arc<str>> {
        self.copies
            .iter()
            .find(|(r, _)| *r == row && (4..=9).contains(&column))
            .map(|(_, code)| code.clone())
    }
    pub fn copied(&mut self, code: &Arc<str>) {
        self.copied = Some((Arc::downgrade(code), std::time::Instant::now()));
        self.dirty = true;
    }

    pub fn expire_copy(&mut self) -> bool {
        if self
            .copied
            .as_ref()
            .is_some_and(|(_, at)| at.elapsed().as_millis() >= 1500)
        {
            self.copied = None;
            self.dirty = true;
            return true;
        }
        false
    }

    pub fn mark_copy(&mut self, code: Arc<str>) {
        if let Some(row) = self.lines.back_mut().and_then(|l| l.rows.first_mut()) {
            row.copy = Some(code);
        }
    }

    pub fn tool_group_at(&self, row: usize, column: usize) -> Option<(usize, ToolHit)> {
        self.hits.iter().find_map(|&(r, width, group, hit)| {
            (r == row && column <= width).then_some((group, hit))
        })
    }

    pub fn group_log(&self, group: usize) -> Option<anyhow::Result<ToolLog>> {
        self.archive.group_log(group).or_else(|| {
            self.live_logs
                .iter()
                .find(|(id, _)| *id == group)
                .map(|(_, log)| Ok(log.clone()))
        })
    }

    pub fn new_group(&mut self) -> usize {
        let id = self.next_group;
        self.next_group -= 1;
        // Keep spacing outside the clickable marker and its inline replacement.
        if self.lines.back().is_some_and(|line| !line.text.is_empty()) {
            self.push(String::new());
        }
        self.push_text_line(String::new());
        self.lines.back_mut().unwrap().group = Some(id);
        self.push_text_line(String::new());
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
            line.rows = vec![clip_row(&line.text, self.columns).into()];
            self.dirty = true;
        }
    }

    pub fn remember_group(&mut self, group: usize, log: ToolLog) {
        self.live_logs.retain(|(id, _)| *id != group);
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
            .position(|page| page.contains_group(group))?;
        while self.archive.ends.len() <= page {
            self.archive.load_older(self.columns);
        }
        below += self.archive.page_start(page);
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

    fn base_visible(&mut self, skip: usize, limit: usize) -> Vec<(Row, Option<(usize, ToolHit)>)> {
        if limit == 0 {
            return Vec::new();
        }
        let mut rows = if skip >= self.total_rows {
            Vec::new()
        } else {
            self.lines
                .iter()
                .rev()
                .flat_map(|line| line.rows.iter().rev().map(|row| (row, line.group)))
                .skip(skip)
                .take(limit)
                .map(|(row, group)| (row.clone(), group.map(|id| (id, ToolHit::Group))))
                .collect::<Vec<_>>()
        };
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
        self.invalidate();
    }

    pub fn push(&mut self, text: String) {
        // Reuse the gap below a group when the following message starts with a newline.
        if text.is_empty()
            && self
                .lines
                .back()
                .is_some_and(|line| line.group.is_none() && line.text.is_empty())
            && self
                .lines
                .iter()
                .rev()
                .nth(1)
                .is_some_and(|line| line.group.is_some())
        {
            return;
        }
        self.push_text_line(text);
    }

    fn push_text_line(&mut self, text: String) {
        let rows = links::rows(&text, wrap_live(&text, self.columns));
        self.push_line(Line {
            progress_call: None,
            text,
            rows,
            group: None,
            paste: None,
        });
    }

    pub fn push_paste(&mut self, summary: &str, body: &str, color: bool) {
        let text = summary.replace('\t', "    ");
        let paste = Box::new(Paste {
            target: format!("paste:{}", self.next_group).into(),
            body: body.replace('\t', "    "),
            open: false,
            color,
        });
        self.next_group -= 1;
        let rows = paste.rows(&text, self.columns);
        self.push_line(Line {
            progress_call: None,
            text,
            rows,
            group: None,
            paste: Some(paste),
        });
    }

    pub fn toggle_paste(&mut self, target: &str) {
        for line in self.lines.iter_mut().rev() {
            let Some(paste) = &mut line.paste else {
                continue;
            };
            if paste.target.as_ref() != target {
                continue;
            }
            paste.open = !paste.open;
            let old = line.rows.len();
            line.rows = paste.rows(&line.text, self.columns);
            self.total_rows = self.total_rows - old + line.rows.len();
            self.offset = (self.offset + line.rows.len()).saturating_sub(old);
            self.dirty = true;
            break;
        }
        self.clamp_offset();
    }

    pub fn discard_progress_marker(&mut self) {
        self.progress_lines = 0;
    }

    // Only a subsequent call establishes that the trailing assistant text
    // was progress, not the final answer. Never move interactive content.
    pub fn mark_progress(&mut self, call: usize) -> Option<Arc<str>> {
        let count = std::mem::take(&mut self.progress_lines);
        if count == 0 || self.is_scrolled() || count > 64 || count > self.lines.len() {
            return None;
        }
        let start = self.lines.len() - count;
        let mut text = String::new();
        for line in self.lines.range(start..) {
            if line.group.is_some()
                || line.paste.is_some()
                || line.rows.iter().any(|r| !r.links.is_empty())
                || text.len() + line.text.len() > 8192
                || line.text.contains(['?', '？'])
            {
                return None;
            }
            text.push_str(&super::console_ui::plain(&line.text));
            text.push('\n');
        }
        if text.trim().is_empty() {
            return None;
        }
        for line in self.lines.range_mut(start..) {
            line.progress_call = Some(call);
        }
        Some(text.trim().into())
    }

    pub fn fold_progress(&mut self, first: usize, last: usize) {
        if self.is_scrolled() {
            return;
        }
        self.lines.retain(|line| {
            if line
                .progress_call
                .is_some_and(|call| (first..=last).contains(&call))
            {
                self.bytes -= line.text.len();
                self.total_rows -= line.rows.len();
                self.dirty = true;
                false
            } else {
                true
            }
        });
    }

    fn push_line(&mut self, line: Line) {
        self.progress_lines = if self.assistant_output {
            self.progress_lines + 1
        } else {
            0
        };
        self.bytes += line.text.len() + line.paste.as_ref().map_or(0, |p| p.body.len());
        self.total_rows += line.rows.len();
        if self.offset > 0 {
            self.offset += line.rows.len();
        } else {
            self.dirty = true;
        }
        self.lines.push_back(line);
        while self.lines.len() > MAX_LINES || self.bytes > MAX_BYTES {
            let line = self.lines.pop_front().unwrap();
            self.bytes -= line.text.len() + line.paste.as_ref().map_or(0, |p| p.body.len());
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

    pub fn is_scrolled(&self) -> bool {
        self.offset > 0
    }

    fn clamp_offset(&mut self) {
        let max = (self.total_rows + self.archive.rows + self.extra_rows())
            .saturating_sub(self.height.max(1));
        if self.offset > max {
            self.offset = max;
            self.dirty = true;
        }
    }

    pub fn invalidate(&mut self) {
        self.screen.clear();
        self.dirty = true;
    }

    fn layout(&mut self, columns: usize, height: usize) {
        if self.columns == columns && self.height == height {
            return;
        }
        self.invalidate();
        let mut top = (self.offset > 0).then_some(self.offset + self.height);
        if self.columns != columns {
            // Anchor at the logical line, not the number of wrapped rows below it.
            let anchor = top.filter(|_| self.inline.is_none() && self.height > 0);
            let saved = anchor
                .and_then(|n| n.checked_sub(self.total_rows + 1))
                .and_then(|below| self.archive.anchor(below, self.columns));
            let mut live = anchor.and_then(|n| self.total_rows.checked_sub(n));
            let scale = |wrap: usize| {
                wrap * self.columns.saturating_sub(1) / columns.saturating_sub(1).max(1)
            };
            let mut from_start = None;
            self.total_rows = 0;
            for line in &mut self.lines {
                let old_len = line.rows.len();
                let copy = line.rows.first_mut().and_then(|r| r.copy.take());
                line.rows = if let Some(paste) = &line.paste {
                    paste.rows(&line.text, columns)
                } else if line.group.is_some() {
                    vec![clip_row(&line.text, columns).into()]
                } else {
                    links::rows(&line.text, wrap_live(&line.text, columns))
                };
                if let Some(row) = line.rows.first_mut() {
                    row.copy = copy;
                }
                if let Some(skip) = live {
                    live = skip.checked_sub(old_len);
                    if live.is_none() {
                        from_start = Some(self.total_rows + scale(skip).min(line.rows.len() - 1));
                    }
                }
                self.total_rows += line.rows.len();
            }
            if let Some(start) = from_start {
                top = Some(self.total_rows - start);
            }
            // Don't read more pages just because a narrower old view had more rows.
            let needed = if saved.is_some() {
                height
            } else {
                top.unwrap_or(height).max(height)
            };
            self.archive
                .resize(columns, needed.saturating_sub(self.total_rows).max(1));
            if let Some((page, line, wrap)) = saved
                && let Some(n) = self.archive.locate(page, line, scale(wrap), columns)
            {
                top = Some(self.total_rows + n);
            }
            self.columns = columns;
        }
        if let Some(top) = top {
            self.offset = top.saturating_sub(height);
        }
        self.height = height;
    }

    pub fn paint(
        &mut self,
        writer: &mut impl Write,
        columns: usize,
        height: usize,
    ) -> io::Result<()> {
        self.layout(columns, height);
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
            drawn.extend(panel.iter().enumerate().rev().skip(first).take(count).map(
                |(index, row)| {
                    let label = clip_row(&row.text, columns);
                    let label = if self.inline_color && row.color == super::console_ui::SHELL_STYLE
                    {
                        super::console_ui::shell_row(&label)
                    } else if self.inline_color && row.hit.is_none() && !row.color.is_empty() {
                        let label = ToolRow::highlight(panel, index, &label).unwrap_or(label);
                        format!("{}{label}{RESET}", row.color)
                    } else {
                        label
                    };
                    (label.into(), row.hit.map(|hit| (*id, hit)))
                },
            ));
            let older = start.max(after);
            drawn
                .extend(self.base_visible(older - (after - marker - 1), end.saturating_sub(older)));
        } else {
            drawn = self.base_visible(start, height);
        }
        self.hits.clear();
        self.links.clear();
        self.copies.clear();
        // Keep the latest transcript adjacent to the fixed composer even when
        // the transcript is shorter than its viewport.
        let padding = height.saturating_sub(drawn.len());
        for i in 0..padding {
            if self.screen.get(i).is_some_and(String::is_empty) {
                continue;
            }
            write!(writer, "\x1b[{};1H\x1b[2K", i + 1)?;
        }
        for (i, (row, hit)) in drawn.iter_mut().rev().enumerate() {
            let screen_row = padding + i + 1;
            if let Some(code) = &row.copy
                && let Some((copied, _)) = &self.copied
                && copied.ptr_eq(&Arc::downgrade(code))
            {
                row.text = row.text.replacen("[Copy]", "[Done]", 1);
            }
            if self.screen.get(screen_row - 1) != Some(&row.text) {
                write!(writer, "\x1b[{screen_row};1H\x1b[2K")?;
                self.write_themed(writer, &row.text)?;
            }
            if let Some(code) = &row.copy {
                self.copies.push((screen_row, code.clone()));
            }
            if hit.is_none() {
                self.links
                    .extend(row.links.iter().cloned().map(|link| (screen_row, link)));
            }
            let row = &row.text;
            if let Some((group, hit)) = hit {
                let width = row.strip_suffix(RESET).unwrap_or(row).width();
                self.hits.push((screen_row, width, *group, *hit));
            }
        }
        self.screen.clear();
        self.screen.resize(padding, String::new());
        self.screen
            .extend(drawn.into_iter().rev().map(|(row, _)| row.text));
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

    pub(super) fn write_themed(&self, writer: &mut impl Write, row: &str) -> io::Result<()> {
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
    fn inline_restore_releases_rows_without_reassigning_tool_ids_on_archive_damage()
    -> anyhow::Result<()> {
        use serde_json::json;
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("session.json");
        let mut messages = Vec::new();
        for n in 0..12 {
            messages.extend([
                json!({"role":"user","content":format!("question {n}\nsecond line")}),
                json!({"role":"assistant","tool_calls":[{"id":format!("call-{n}"),"function":{"name":"read","arguments":"{}"}}]}),
                json!({"role":"tool","tool_call_id":format!("call-{n}"),"content":format!("answer {n}")}),
            ]);
        }
        let snapshot = json!({"workspace":dir.path(),"version":1,"messages":messages}).to_string();
        std::fs::write(&path, &snapshot)?;
        let saved = crate::console_sessions::saved_dialogue(&path, dir.path())?;
        let mut archive = Archive::inline(saved, true);
        let first = archive.inline_page(100, Some("panel:")).unwrap();
        assert!(first.contains("panel:") && !first.contains(USER_PANEL));
        assert!(first.contains("/tools saved 1") && first.contains("/tools saved 4"));
        assert!(archive.pages.is_empty() && archive.cached.is_empty());
        let second = archive.inline_page(80, None).unwrap();
        assert!(second.contains(USER_PANEL) && second.contains("/tools saved 5"));
        assert!(
            archive
                .group_log(4)
                .unwrap()?
                .details(1, false)
                .unwrap()
                .contains("answer 7")
        );
        std::fs::write(&path, snapshot.replace("question 3", "question x"))?;
        let damaged = archive.inline_page(80, None).unwrap();
        assert!(damaged.contains(UNAVAILABLE) && !damaged.contains("/tools saved"));
        assert!(archive.group_log(8).is_none());
        assert!(archive.inline_page(80, None).is_none());
        Ok(())
    }

    #[test]
    fn inline_panel_targets_survive_reflow_but_expire_with_their_group() -> io::Result<()> {
        let mut history = History::new(80);
        history.push("before".into());
        let group = history.new_group();
        history.update_group(group, "calls".into());
        history.remember_group(group, ToolLog::default());
        history.paint(&mut Vec::new(), 80, 6)?;
        history.focus_group(group);
        let panel = vec![
            ToolRow {
                text: "calls".into(),
                hit: Some(ToolHit::Group),
                color: "",
            },
            ToolRow {
                text: "check".into(),
                hit: Some(ToolHit::Item(3)),
                color: "",
            },
            ToolRow {
                text: "echo test".into(),
                hit: None,
                color: crate::console_ui::SHELL_STYLE,
            },
            ToolRow {
                text: "+ diff".into(),
                hit: None,
                color: "\x1b[32m",
            },
        ];
        history.set_inline(Some((group, panel)), true);
        for columns in [80, 38] {
            history.paint(&mut Vec::new(), columns, 8)?;
            let row = history
                .screen
                .iter()
                .position(|s| s.starts_with("check"))
                .unwrap()
                + 1;
            assert!(history.tool_group_at(row, 1) == Some((group, ToolHit::Item(3))));
            assert!(history.tool_group_at(row, 20).is_none());
            assert!(history.tool_group_at(row + 1, 1).is_none());
            history.pin_visible_group(group);
        }
        history.set_inline(None, false);
        history.paint(&mut Vec::new(), 38, 8)?;
        assert!(!history.screen.iter().any(|s| s.contains("diff")));
        assert_eq!(history.hits.len(), 1);
        history.set_inline(
            Some((
                group,
                vec![
                    ToolRow {
                        text: "old".into(),
                        hit: Some(ToolHit::Group),
                        color: "",
                    },
                    ToolRow {
                        text: "detail".into(),
                        hit: None,
                        color: "",
                    },
                ],
            )),
            false,
        );
        history.push_paste("large", &"x".repeat(MAX_BYTES), false);
        history.paint(&mut Vec::new(), 38, 8)?;
        assert!(history.group_log(group).is_none() && history.inline.is_none());
        assert!(history.hits.is_empty());
        assert_eq!((history.bytes, history.total_rows), (0, 0));
        Ok(())
    }

    #[test]
    fn progress_folding_preserves_interactive_entries_copy_targets_and_scroll_position()
    -> io::Result<()> {
        let mut history = History::new(80);
        history.assistant_output = true;
        history.push("preparing".into());
        assert!(history.mark_progress(1).is_some());
        history.push_paste("first", "first body", false);
        let target = history
            .lines
            .back()
            .unwrap()
            .paste
            .as_ref()
            .unwrap()
            .target
            .clone();
        history.push_paste("second", "second body", false);
        assert!(history.mark_progress(2).is_none());
        history.push("[Copy]".into());
        history.mark_copy("literal code".into());
        history.toggle_paste(&target);
        history.follow();
        history.paint(&mut Vec::new(), 80, 8)?;
        let screen = history.screen.join("\n");
        assert!(screen.contains("first body") && !screen.contains("second body"));
        assert_eq!(history.code_at(8, 4).as_deref(), Some("literal code"));
        history.paint(&mut Vec::new(), 80, 2)?;
        history.scroll(1);
        history.fold_progress(1, 2);
        assert_eq!(history.lines.front().unwrap().text, "preparing");
        history.follow();
        history.fold_progress(1, 2);
        assert!(history.lines.front().unwrap().paste.is_some());
        history.set_panel("custom:".into());
        history.push(format!("{USER_PANEL}\x1b[2Kuser{RESET}"));
        let mut replay = Vec::new();
        history.replay(&mut replay)?;
        let replay = String::from_utf8(replay).unwrap();
        assert!(replay.contains("custom:") && !replay.contains(USER_PANEL));
        assert!(!replay.contains("first body"));
        Ok(())
    }

    #[test]
    fn tool_summary_has_one_clear_row_on_each_side() {
        for existing_gap in [false, true] {
            let mut history = History::new(80);
            history.push("> hello".into());
            if existing_gap {
                history.push(String::new());
            }
            let id = history.new_group();
            history.update_group(id, "  ▸ 2 calls".into());
            history.paint(&mut Vec::new(), 80, 4).unwrap();
            let plain = |h: &History| {
                h.screen
                    .iter()
                    .map(|s| s.trim_end_matches(RESET).to_owned())
                    .collect::<Vec<_>>()
            };
            assert_eq!(plain(&history), ["> hello", "", "  ▸ 2 calls", ""]);
            assert_eq!(history.hits.len(), 1);
            assert_eq!(history.hits[0].0, 3);
            if existing_gap {
                history.push(String::new());
            }
            history.push("reply".into());
            history.paint(&mut Vec::new(), 40, 5).unwrap();
            assert_eq!(plain(&history), ["> hello", "", "  ▸ 2 calls", "", "reply"]);
            assert_eq!(history.marker_offset(id), Some(2));
        }
    }

    #[test]
    fn consecutive_groups_share_a_gap_but_keep_distinct_targets() {
        let mut history = History::new(80);
        let a = history.new_group();
        history.update_group(a, "  ▸ first".into());
        let b = history.new_group();
        history.update_group(b, "  ▸ second".into());
        history.paint(&mut Vec::new(), 80, 5).unwrap();
        assert_eq!(history.marker_offset(a), Some(3));
        assert_eq!(history.marker_offset(b), Some(1));
        assert_eq!(history.hits.len(), 2);
    }

    #[test]
    fn restored_markdown_matches_live_rendering_without_touching_user_text() {
        let mut archive = Archive {
            color: true,
            ..Default::default()
        };
        let raw = "- **bold** [docs](https://example.org)";
        archive.pages.push(Page::Fixed(vec![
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
        ]));
        let rows = archive.page_rows(0, 100);
        assert!(rows[0].0.text.contains("**user**"));
        let live =
            crate::markdown::render_line(raw, &mut None, crate::markdown::Style { color: true });
        assert!(live.contains("\x1b[1mbold") && live.contains("\x1b[4;36mdocs"));
        assert_eq!(rows[2].0.text, wrap(&live, 100)[0]);
        assert!(rows[4].0.text.contains("**literal**"));
        assert_eq!(rows[6].0.text, rows[2].0.text);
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
    fn only_move_progress_before_work_not_a_question_or_user_input() {
        let mut history = History::new(80);
        history.push("> user".into());
        history.assistant_output = true;
        history.push("Looking".into());
        assert_eq!(history.mark_progress(1).as_deref(), Some("Looking"));
        assert_eq!(history.total_rows, 2);
        history.fold_progress(1, 1);
        assert_eq!(history.bytes, 6);
        assert_eq!(history.total_rows, 1);
        history.push("Continue?".into());
        assert!(history.mark_progress(2).is_none());
        history.push("Final".into());
        history.discard_progress_marker();
        assert!(history.mark_progress(2).is_none());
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
    fn reflow_keeps_the_top_line_with_live_and_restored_output_below_it() {
        let mut history = History::new(80);
        let message = |text: &str| SavedMessage {
            text: text.into(),
            group: None,
            is_user: false,
        };
        history.restore(
            vec![
                vec![message(&"界".repeat(30))],
                vec![message("earlier\nsaved anchor\nlater")],
            ],
            vec![],
            false,
        );
        history.push("live anchor".into());
        history.push("x".repeat(70));
        history.push("tail".into());
        let mut out = Vec::new();
        history.paint(&mut out, 80, 2).unwrap();
        history.scroll(1);
        for (width, height) in [(80, 2), (16, 3), (80, 2)] {
            history.paint(&mut out, width, height).unwrap();
            assert!(
                history.screen[0].starts_with("live anchor"),
                "{:?}",
                history.screen
            );
        }
        history.scroll(5);
        for (width, height) in [(80, 2), (16, 3), (80, 2)] {
            history.paint(&mut out, width, height).unwrap();
            assert!(
                history.screen[0].starts_with("saved anchor"),
                "{:?}",
                history.screen
            );
        }
        history.follow();
        history.paint(&mut out, 16, 3).unwrap();
        assert!(history.screen.last().unwrap().starts_with("tail"));
    }

    #[test]
    fn reflow_keeps_a_soft_wrapped_saved_line_and_its_link_target() {
        let mut history = History::new(11);
        let url = "https://example.org/abcdefghijklmnop";
        history.restore(
            vec![vec![SavedMessage {
                text: format!("before\n{url}\nafter"),
                group: None,
                is_user: false,
            }]],
            vec![],
            false,
        );
        let mut out = Vec::new();
        history.paint(&mut out, 11, 2).unwrap();
        history.scroll(2);
        for width in [11, 6, 11] {
            history.paint(&mut out, width, 2).unwrap();
            assert!(
                history.screen[0].starts_with("abcde"),
                "{:?}",
                history.screen
            );
            assert_eq!(history.link_at(1, 1).as_deref(), Some(url));
            out.clear();
            history.paint(&mut out, width, 2).unwrap();
            assert!(out.is_empty());
        }
    }

    #[test]
    fn short_transcript_is_painted_next_to_the_composer() {
        let mut history = History::new(80);
        history.push("latest".into());
        let mut out = Vec::new();
        history.paint(&mut out, 80, 8).unwrap();
        let frame = String::from_utf8(out).unwrap();
        assert!(frame.contains("\x1b[8;1H\x1b[2Klatest"));
        assert!(!frame.contains("\x1b[1;1H\x1b[2Klatest"));
    }

    #[test]
    fn code_copy_keeps_raw_tabs_and_unchanged_rows_are_not_repainted() {
        let mut history = History::new(40);
        history.restore(
            vec![vec![SavedMessage {
                text: "```sh\n\techo 'hi'\n```".into(),
                is_user: false,
                group: None,
            }]],
            vec![],
            true,
        );
        let mut out = Vec::new();
        history.paint(&mut out, 40, 4).unwrap();
        assert_eq!(history.code_at(3, 5).as_deref(), Some("\techo 'hi'\n"));
        let code = history.code_at(3, 5).unwrap();
        history.copied(&code);
        history.paint(&mut out, 40, 4).unwrap();
        assert!(history.screen[2].contains("[Done]"));
        history.copied.as_mut().unwrap().1 -= std::time::Duration::from_secs(2);
        assert!(history.expire_copy());
        history.paint(&mut out, 40, 4).unwrap();
        assert!(history.screen[2].contains("[Copy]"));
        history.dirty = true;
        out.clear();
        history.paint(&mut out, 40, 4).unwrap();
        assert!(out.is_empty());
        history.invalidate();
        history.paint(&mut out, 40, 4).unwrap();
        assert!(!out.is_empty());
    }
    #[test]
    fn resize_reuses_prose_but_reflows_tables() {
        let mut archive = Archive {
            color: true,
            ..Archive::default()
        };
        archive.pages.push(Page::Fixed(
            ["**body**", "| a | b |\n|---|---|\n| long text | 1 |"]
                .into_iter()
                .map(|s| SavedMessage {
                    text: s.into(),
                    is_user: false,
                    group: None,
                })
                .collect(),
        ));
        archive.load_older(80);
        let prose = archive.styled.0[0].text.clone();
        let table = archive.styled.0[1].text.clone();
        archive.resize(16, 1);
        assert!(Arc::ptr_eq(&prose, &archive.styled.0[0].text));
        assert!(!Arc::ptr_eq(&table, &archive.styled.0[1].text));
    }

    #[test]
    fn evicted_page_rejects_modified_source_without_shifting_tool_targets() -> anyhow::Result<()> {
        use serde_json::json;
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("session.json");
        let messages = (0..16)
            .map(|i| json!({"role":"user","content":format!("p{i}")}))
            .collect::<Vec<_>>();
        let snapshot = json!({"workspace":dir.path(),"version":1,"messages":messages}).to_string();
        std::fs::write(&path, &snapshot)?;
        let saved = super::super::console_sessions::saved_dialogue(&path, dir.path())?;
        let mut archive = Archive::inline(saved, true);
        while archive.load_older(80) {}
        let height = archive.ends[1] - archive.page_start(1);
        std::fs::write(&path, snapshot.replace("p10", "bad"))?;
        let page = archive.page_rows(1, 80);
        assert_eq!(page.len(), height);
        assert!(page[0].0.text.contains("unavailable"));
        assert!(
            page.iter()
                .all(|(row, id)| id.is_none() && row.copy.is_none())
        );
        assert!(
            archive
                .page_rows(2, 80)
                .iter()
                .any(|(row, _)| row.text.contains("p5"))
        );
        Ok(())
    }

    #[test]
    fn indexed_pages_release_raw_text_and_keep_tool_ids_on_revisit() -> anyhow::Result<()> {
        use serde_json::{Value, json};
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("session.json");
        let mut writer = crate::session_log::Writer::open(&path, dir.path())?;
        let mut messages = Vec::new();
        for n in 0..48 {
            messages.extend([
                json!({"role":"user","content":format!("prompt {n}")}),
                json!({"role":"assistant","tool_calls":[{"id":format!("c{n}"),"function":{"name":"read","arguments":"{}"}}]}),
                json!({"role":"tool","tool_call_id":format!("c{n}"),"content":format!("result {n}")}),
                json!({"role":"assistant","content":format!("```\nreply {n}\n```")}),
            ]);
        }
        writer.commit(&messages, &Value::Null)?;
        let saved = super::super::console_sessions::saved_dialogue(&path, dir.path())?;
        let mut history = History::new(80);
        history.restore_saved(saved, true);
        let archive = &mut history.archive;
        while archive.load_older(80) {}
        assert_eq!(archive.pages.len(), 12);
        assert!(
            archive.pages[1..]
                .iter()
                .all(|p| matches!(p, Page::Indexed { .. }))
        );
        assert_eq!(archive.cached.len(), 2);
        assert_eq!(archive.tools.len(), 48);
        for width in [80, 36, 100] {
            history.columns = width;
            history.archive.resize(width, 1);
            for id in [7, 47, 16, 4] {
                let offset = history.marker_offset(id).unwrap();
                let rows = history.archive.visible(offset, 1, width);
                assert_eq!(rows[0].1, Some(id));
                let events = history.archive.tools[id].events()?;
                assert!(
                    json!(events)
                        .to_string()
                        .contains(&format!("result {}", 47 - id))
                );
            }
            assert_eq!(history.archive.tools.len(), 48);
            assert!(history.archive.page_rows(1, width).iter().any(|(row, _)| {
                row.copy
                    .as_deref()
                    .is_some_and(|text| text.trim() == "reply 40")
            }));
        }
        Ok(())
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
        assert_eq!(history.archive.ends.len(), 1);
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
