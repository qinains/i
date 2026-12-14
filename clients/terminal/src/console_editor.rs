//! Terminal editor: UTF-8 byte offsets at user-visible grapheme boundaries.
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};
use unicode_segmentation::{GraphemeCursor, UnicodeSegmentation};
use unicode_width::UnicodeWidthStr;
pub(super) const LIMIT: usize = 64 * 1024;
pub(super) const HISTORY_LIMIT: usize = 50;
pub(super) const PROMPT: &str = "> ";
pub(super) fn continuation(columns: usize) -> &'static str {
    if columns >= 5 { "  " } else { "" }
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum PointerAction {
    Click,
    Scroll(i8),
}
#[derive(Debug, PartialEq)]
pub(super) enum Key {
    Text(String),
    Paste(String),
    Clipboard,
    ToggleToolMouse,
    Tab,
    Escape,
    Focus(bool),
    Mouse {
        column: usize,
        row: usize,
        action: PointerAction,
    },
    CursorRow(usize),
    Background([u8; 3]),
    Left,
    Right,
    Home,
    End,
    Backspace,
    Delete,
    Clear,
    Kill,
    Previous,
    Next,
    PageUp,
    PageDown,
    Enter,
    Eof,
    Cancel,
    TooLong,
}
#[derive(Default)]
pub(super) struct Keys {
    bytes: Vec<u8>,
    paste: Option<Vec<u8>>,
    overflow: bool,
    escape_at: Option<Instant>,
    left_button_down: bool,
}
impl Keys {
    pub fn feed(&mut self, input: &[u8]) -> Vec<Key> {
        let mut keys = Vec::new();
        if self.expire_escape() {
            keys.push(Key::Escape);
        }
        for &byte in input {
            if let Some(paste) = &mut self.paste {
                paste.push(byte);
                if paste.ends_with(b"\x1b[201~") {
                    if self.overflow {
                        keys.push(Key::TooLong);
                    } else {
                        keys.push(Key::Paste(
                            String::from_utf8_lossy(&paste[..paste.len() - 6])
                                .replace("\r\n", "\n")
                                .replace('\r', "\n"),
                        ));
                    }
                    self.paste = None;
                    self.overflow = false;
                } else if paste.len() > LIMIT + 6 || self.overflow {
                    self.overflow = true;
                    let length = paste.len();
                    paste.drain(..length.saturating_sub(6));
                }
                continue;
            }
            if byte == 27 && self.bytes == [27] {
                keys.push(Key::Escape);
                self.bytes.clear();
            }
            self.bytes.push(byte);
            if self.bytes[0] == 27 {
                self.escape_at = Some(Instant::now());
                if self.bytes.len() == 1 {
                    continue;
                }
                if self.bytes.starts_with(b"\x1b]") {
                    if let Some(payload) = self
                        .bytes
                        .strip_suffix(b"\x07")
                        .or_else(|| self.bytes.strip_suffix(b"\x1b\\"))
                    {
                        keys.extend(background_report(&payload[2..]).map(Key::Background));
                    } else if self.bytes.len() < 64 {
                        continue;
                    }
                    self.bytes.clear();
                    self.escape_at = None;
                    continue;
                }
                if self.bytes.len() == 2 && matches!(byte, b'[' | b'O') {
                    continue;
                }
                if self.bytes.len() >= 3 && !(0x40..=0x7e).contains(&byte) && self.bytes.len() < 32
                {
                    continue;
                }
                let key = match self.bytes.as_slice() {
                    b"\x1b[D" | b"\x1bOD" => Some(Key::Left),
                    b"\x1b[C" | b"\x1bOC" => Some(Key::Right),
                    b"\x1b[H" | b"\x1bOH" | b"\x1b[1~" | b"\x1b[7~" => Some(Key::Home),
                    b"\x1b[F" | b"\x1bOF" | b"\x1b[4~" | b"\x1b[8~" => Some(Key::End),
                    b"\x1b[3~" => Some(Key::Delete),
                    b"\x1b[A" => Some(Key::Previous),
                    b"\x1b[B" => Some(Key::Next),
                    b"\x1b[5~" => Some(Key::PageUp),
                    b"\x1b[6~" => Some(Key::PageDown),
                    b"\x1b[I" => Some(Key::Focus(true)),
                    b"\x1b[O" => Some(Key::Focus(false)),
                    b"\x1b[200~" => {
                        self.paste = Some(Vec::new());
                        None
                    }
                    bytes => pointer_key(bytes, &mut self.left_button_down),
                };
                keys.extend(key);
                self.bytes.clear();
                self.escape_at = None;
                continue;
            }
            if self.bytes.len() == 1 && byte < 128 {
                let key = match byte {
                    3 => Some(Key::Cancel),
                    4 => Some(Key::Eof),
                    10 | 13 => Some(Key::Enter),
                    8 | 127 => Some(Key::Backspace),
                    9 => Some(Key::Tab),
                    1 => Some(Key::Home),
                    5 => Some(Key::End),
                    2 => Some(Key::Left),
                    6 => Some(Key::Right),
                    21 => Some(Key::Clear),
                    20 => Some(Key::ToggleToolMouse),
                    22 => Some(Key::Clipboard),
                    11 => Some(Key::Kill),
                    32..=126 => Some(Key::Text(char::from(byte).to_string())),
                    _ => None,
                };
                keys.extend(key);
                self.bytes.clear();
                continue;
            }
            match std::str::from_utf8(&self.bytes) {
                Ok(text) => {
                    keys.push(Key::Text(text.into()));
                    self.bytes.clear();
                }
                Err(error) if error.error_len().is_some() => {
                    keys.push(Key::Text("\u{fffd}".into()));
                    self.bytes.clear();
                }
                Err(_) => {}
            }
        }
        keys
    }
    pub fn escape_pending(&self) -> bool {
        self.escape_at.is_some()
    }
    pub fn expire_escape(&mut self) -> bool {
        if self
            .escape_at
            .is_some_and(|start| start.elapsed() >= Duration::from_millis(100))
        {
            let standalone = self.bytes == [27];
            self.bytes.clear();
            self.escape_at = None;
            return standalone;
        }
        false
    }
}

fn background_report(bytes: &[u8]) -> Option<[u8; 3]> {
    let payload = std::str::from_utf8(bytes).ok()?.strip_prefix("11;rgb:")?;
    let mut parts = payload.split('/');
    let mut rgb = [0; 3];
    for channel in &mut rgb {
        let part = parts.next()?;
        if !(1..=4).contains(&part.len()) || !part.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let max = (1 << (part.len() * 4)) - 1;
        *channel = (u32::from_str_radix(part, 16).ok()? * 255 / max) as u8;
    }
    parts.next().is_none().then_some(rgb)
}

fn pointer_key(bytes: &[u8], left_button_down: &mut bool) -> Option<Key> {
    let seq = std::str::from_utf8(bytes.strip_prefix(b"\x1b[")?).ok()?;
    if let Some((mouse, action)) = [
        ("<0;", 'M', PointerAction::Click),
        ("<0;", 'm', PointerAction::Click),
        ("<64;", 'M', PointerAction::Scroll(-1)),
        ("<65;", 'M', PointerAction::Scroll(1)),
    ]
    .into_iter()
    .find_map(|(prefix, suffix, action)| {
        Some((seq.strip_prefix(prefix)?.strip_suffix(suffix)?, action))
    }) {
        let (column, row) = mouse.split_once(';')?;
        let (column, row) = (column.parse().ok()?, row.parse().ok()?);
        if action == PointerAction::Click {
            let press = seq.ends_with('M');
            let was_down = std::mem::replace(left_button_down, press);
            if !press && was_down {
                return None;
            }
        }
        return Some(Key::Mouse {
            column,
            row,
            action,
        });
    }
    let (row, column) = seq.strip_suffix('R')?.split_once(';')?;
    if column.parse::<usize>().ok()? == 0 {
        return None;
    }
    Some(Key::CursorRow(row.parse().ok()?))
}
#[derive(Clone, Default)]
pub(super) struct Editor {
    pub text: String,
    pub cursor: usize,
    history: VecDeque<String>,
    selected: Option<usize>,
    draft: String,
    completion_selected: usize,
    completion_dismissed: bool,
    pub approval_pending: bool,
    pub workspace: Option<std::path::PathBuf>,
    paths: std::cell::RefCell<Option<(String, Vec<String>)>>,
    pastes: Vec<(String, String)>,
}
static CATALOG: std::sync::LazyLock<serde_json::Value> = std::sync::LazyLock::new(|| {
    serde_json::from_str(include_str!("../../web/app/commands.json"))
        .expect("valid shared slash command catalog")
});
fn argument_row(name: &str, value: &str, description: &str) -> (String, String) {
    let hint = CATALOG
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["name"] == name)
        .and_then(|entry| entry["argumentHints"][value].as_str())
        .unwrap_or(description);
    (format!("{name} {value}"), hint.into())
}
pub(super) fn catalog(platform: &str) -> Vec<(String, String, Vec<String>)> {
    CATALOG
        .as_array()
        .expect("command catalog array")
        .iter()
        .filter(|entry| {
            entry["platforms"]
                .as_array()
                .is_some_and(|values| values.iter().any(|value| value == platform))
        })
        .map(|entry| {
            (
                entry["name"].as_str().unwrap().into(),
                entry["description"].as_str().unwrap().into(),
                entry
                    .get("consoleArguments")
                    .filter(|_| platform == "console")
                    .unwrap_or(&entry["arguments"])
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter_map(|value| value.as_str().map(str::to_owned))
                    .collect(),
            )
        })
        .collect()
}
impl Editor {
    pub fn replace_history(&mut self, inputs: Vec<String>) {
        self.history = inputs.into();
        self.selected = None;
        self.draft.clear();
    }
    fn path_suggestions(&self) -> Vec<(String, String)> {
        let Some((before, query)) = self.text.rsplit_once('@') else {
            return Vec::new();
        };
        if !before.is_empty() && !before.ends_with(char::is_whitespace)
            || query.contains(['\\', '"', ':'])
            || query.starts_with('/')
        {
            return Vec::new();
        }
        let Some(root) = &self.workspace else {
            return Vec::new();
        };
        let (parent, fragment) = query.split_at(query.rfind('/').map_or(0, |i| i + 1));
        if parent.split('/').any(|part| matches!(part, "." | "..")) || fragment.starts_with(' ') {
            return Vec::new();
        }
        // The footer redraws on a timer. Only scan on entering a different folder.
        let mut cache = self.paths.borrow_mut();
        if cache.as_ref().is_none_or(|(dir, _)| dir != parent) {
            let Ok(dir) = dunce::canonicalize(root.join(parent)) else {
                return Vec::new();
            };
            if !dir.starts_with(root) {
                return Vec::new();
            }
            let Ok(entries) = dir.read_dir() else {
                return Vec::new();
            };
            let mut names = Vec::new();
            for entry in entries.take(4096).flatten() {
                let Ok(mut name) = entry.file_name().into_string() else {
                    continue;
                };
                if name.contains(char::is_control) || name.contains(['"', '@', '\\', ':']) {
                    continue;
                }
                let Ok(kind) = entry.file_type() else {
                    continue;
                };
                if kind.is_dir() {
                    name.push('/');
                } else if !kind.is_file() {
                    continue;
                }
                names.push(name);
            }
            names.sort();
            *cache = Some((parent.to_owned(), names));
        }
        let needle = fragment.to_lowercase();
        cache
            .as_ref()
            .unwrap()
            .1
            .iter()
            .filter(|name| {
                (!name.starts_with('.') || fragment.starts_with('.'))
                    && name.to_lowercase().starts_with(&needle)
            })
            .take(64)
            .map(|name| {
                (
                    format!("{parent}{name}"),
                    if name.ends_with('/') {
                        "Directory"
                    } else {
                        "File"
                    }
                    .into(),
                )
            })
            .collect()
    }

    pub fn suggestions(&self) -> Vec<(String, String)> {
        if self.completion_dismissed
            || self.cursor != self.text.len()
            || self.text.contains(['\n', '\r', '\t'])
        {
            return Vec::new();
        }
        if !self.text.starts_with('/') {
            if self.approval_pending {
                return Vec::new();
            }
            if self.pastes.is_empty()
                && let Some(command) = self.text.strip_prefix('!')
            {
                let command = command.trim_start();
                return vec![
                    (
                        format!("/bg run {command}"),
                        "Local shell, unsandboxed · fill only".into(),
                    ),
                    (
                        format!("/bg pty {command}"),
                        "Local PTY, unsandboxed · fill only".into(),
                    ),
                ];
            }
            return self.path_suggestions();
        }
        let entries = catalog("console");
        if let Some((name, argument)) = self.text.split_once(' ') {
            return entries
                .into_iter()
                .filter(|entry| entry.0 == name)
                .flat_map(|entry| {
                    entry
                        .2
                        .into_iter()
                        .filter(|value| value.starts_with(argument))
                        .map(move |value| argument_row(name, &value, &entry.1))
                })
                .collect();
        }
        entries
            .into_iter()
            .filter(|entry| {
                entry.0.starts_with(&self.text)
                    && (self.approval_pending || !["/approve", "/deny"].contains(&entry.0.as_str()))
            })
            .flat_map(|(name, description, args)| {
                let exact = self.text == name;
                let base = (name.clone(), description.clone());
                std::iter::once(base).chain(
                    args.into_iter()
                        .filter(move |_| exact)
                        .map(move |arg| argument_row(&name, &arg, &description)),
                )
            })
            .collect()
    }
    pub fn completion_index(&self) -> usize {
        self.completion_selected
            .min(self.suggestions().len().saturating_sub(1))
    }
    pub fn completion_key(&mut self, key: &Key) -> bool {
        if matches!(key, Key::Escape) {
            self.completion_dismissed = true;
            return true;
        }
        let suggestions = self.suggestions();
        if suggestions.is_empty() {
            return false;
        }
        match key {
            Key::Previous => {
                self.completion_selected =
                    (self.completion_index() + suggestions.len() - 1) % suggestions.len()
            }
            Key::Next => {
                self.completion_selected = (self.completion_index() + 1) % suggestions.len()
            }
            Key::Tab | Key::Enter => {
                let selected = suggestions[self.completion_index()].0.clone();
                if !self.text.starts_with('/') {
                    let next = if self.text.starts_with('!') {
                        selected
                    } else {
                        let prefix = self.text.rsplit_once('@').unwrap().0;
                        if selected.ends_with('/') {
                            format!("{prefix}@{selected}")
                        } else if selected.contains(' ') {
                            format!("{prefix}@\"{selected}\" ")
                        } else {
                            format!("{prefix}@{selected} ")
                        }
                    };
                    if self.expanded(&next).len() <= LIMIT {
                        self.completion_dismissed = !next.ends_with('/') || next.starts_with('/');
                        self.text = next;
                        self.cursor = self.text.len();
                        self.completion_selected = 0;
                    }
                    return true;
                }
                let has_arguments = catalog("console")
                    .iter()
                    .any(|entry| entry.0 == selected && !entry.2.is_empty());
                if matches!(key, Key::Enter)
                    && selected == self.text
                    && (self.text.contains(' ')
                        || !has_arguments
                        || matches!(
                            self.text.as_str(),
                            "/model"
                                | "/approval"
                                | "/login"
                                | "/share"
                                | "/goal"
                                | "/tools"
                                | "/bg"
                                | "/memory"
                                | "/skills"
                        ))
                {
                    return false;
                }
                self.text = selected;
                if has_arguments {
                    self.text.push(' ');
                }
                self.cursor = self.text.len();
                self.completion_selected = 0;
                self.completion_dismissed = !has_arguments;
            }
            _ => return false,
        }
        true
    }
    pub fn paste(&mut self, text: &str) -> bool {
        let clean: String = text
            .chars()
            .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
            .collect();
        let inserted = if clean.chars().count() >= 1000 || clean.contains('\n') {
            let token = format!(
                "[Pasted Content #{} {} chars]",
                self.pastes.len() + 1,
                clean.chars().count()
            );
            self.pastes.push((token.clone(), clean));
            if self.insert(&token) {
                true
            } else {
                self.pastes.pop();
                false
            }
        } else {
            self.insert(&clean)
        };
        self.completion_dismissed =
            !(inserted && self.text.starts_with('!') && self.pastes.is_empty());
        inserted
    }
    fn expanded(&self, visible: &str) -> String {
        let mut result = String::new();
        let mut offset = 0;
        while offset < visible.len() {
            let next = self
                .pastes
                .iter()
                .filter_map(|(token, text)| {
                    visible[offset..]
                        .find(token)
                        .map(|i| (i + offset, token, text))
                })
                .min_by_key(|(i, _, _)| *i);
            let Some((i, token, text)) = next else {
                result.push_str(&visible[offset..]);
                break;
            };
            result.push_str(&visible[offset..i]);
            result.push_str(text);
            offset = i + token.len();
        }
        result
    }
    pub fn insert(&mut self, text: &str) -> bool {
        let text: String = text
            .chars()
            .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
            .collect();
        let mut proposed = self.text.clone();
        proposed.insert_str(self.cursor, &text);
        if self.expanded(&proposed).len() > LIMIT {
            return false;
        }
        self.text.insert_str(self.cursor, &text);
        self.cursor += text.len();
        self.align_cursor();
        self.completion_dismissed = false;
        self.completion_selected = 0;
        true
    }
    pub(super) fn align_cursor(&mut self) {
        let mut cursor = GraphemeCursor::new(self.cursor, self.text.len(), true);
        if cursor.is_boundary(&self.text, 0) == Ok(false) {
            self.cursor = cursor
                .next_boundary(&self.text, 0)
                .expect("complete grapheme buffer")
                .unwrap_or(self.text.len());
        }
    }

    pub fn edit(&mut self, key: Key) {
        self.completion_dismissed = false;
        self.completion_selected = 0;
        if matches!(key, Key::Backspace | Key::Delete)
            && let Some((start, end)) = self
                .pastes
                .iter()
                .filter_map(|(token, _)| {
                    self.text.match_indices(token).find_map(|(start, _)| {
                        let end = start + token.len();
                        ((matches!(key, Key::Backspace) && end == self.cursor)
                            || (matches!(key, Key::Delete) && start == self.cursor))
                            .then_some((start, end))
                    })
                })
                .next()
        {
            self.text.replace_range(start..end, "");
            self.cursor = start;
            self.align_cursor();
            return;
        }
        let previous = || {
            GraphemeCursor::new(self.cursor, self.text.len(), true)
                .prev_boundary(&self.text, 0)
                .expect("complete grapheme buffer")
                .unwrap_or(0)
        };
        let next = || {
            GraphemeCursor::new(self.cursor, self.text.len(), true)
                .next_boundary(&self.text, 0)
                .expect("complete grapheme buffer")
                .unwrap_or(self.text.len())
        };
        match key {
            Key::Left => self.cursor = previous(),
            Key::Right => self.cursor = next(),
            Key::Home => self.cursor = 0,
            Key::End => self.cursor = self.text.len(),
            Key::Backspace => {
                let previous = previous();
                self.text.replace_range(previous..self.cursor, "");
                self.cursor = previous;
                self.align_cursor();
            }
            Key::Delete | Key::Eof => {
                let next = next();
                self.text.replace_range(self.cursor..next, "");
                self.align_cursor();
            }
            Key::Clear => {
                self.text.clear();
                self.cursor = 0;
            }
            Key::Kill => self.text.truncate(self.cursor),
            Key::Previous if !self.history.is_empty() => {
                if self.selected.is_none() {
                    self.draft = self.text.clone();
                }
                let index = self
                    .selected
                    .unwrap_or(self.history.len())
                    .saturating_sub(1);
                self.selected = Some(index);
                self.text = self.history[index].clone();
                self.cursor = self.text.len();
            }
            Key::Next => {
                if let Some(index) = self.selected {
                    self.selected = (index + 1 < self.history.len()).then_some(index + 1);
                    self.text = self
                        .selected
                        .map_or_else(|| self.draft.clone(), |i| self.history[i].clone());
                    self.cursor = self.text.len();
                }
            }
            _ => {}
        }
    }
    #[cfg(test)]
    pub fn submit(&mut self) -> String {
        self.submit_with_images(&[]).0
    }
    pub fn submit_with_images(
        &mut self,
        tokens: &[&str],
    ) -> (String, Vec<(usize, super::image_markers::Marker)>) {
        self.completion_dismissed = false;
        self.completion_selected = 0;
        self.cursor = 0;
        self.selected = None;
        self.paths.get_mut().take();
        self.draft.clear();
        let mut matches: Vec<_> = tokens
            .iter()
            .enumerate()
            .filter_map(|(index, token)| {
                Some((
                    self.text.find(*token)?,
                    *token,
                    index,
                    super::image_markers::number(token)?,
                ))
            })
            .collect();
        matches.sort_unstable_by_key(|(offset, ..)| *offset);
        let mut text = String::new();
        let mut positions = Vec::new();
        let mut start = 0;
        for (offset, token, index, number) in matches {
            text.push_str(&self.expanded(&self.text[start..offset]));
            positions.push((
                index,
                super::image_markers::Marker {
                    offset: text.len(),
                    number,
                },
            ));
            start = offset + token.len();
        }
        text.push_str(&self.expanded(&self.text[start..]));
        self.text.clear();
        self.pastes.clear();
        if !text.trim().is_empty()
            && !["y", "n", "/approve", "/deny"].contains(&text.to_lowercase().as_str())
            && !matches!(
                text.split_whitespace().next(),
                Some(
                    "/mode"
                        | "/approval"
                        | "/bg"
                        | "/goal"
                        | "/usage"
                        | "/task"
                        | "/meter"
                        | "/cache"
                        | "/resume"
                        | "/new"
                        | "/rename"
                        | "/history"
                        | "/outputs"
                        | "/skills"
                )
            )
            && self.history.back() != Some(&text)
        {
            self.history.push_back(text.clone());
            if self.history.len() > HISTORY_LIMIT {
                self.history.pop_front();
            }
        }
        (text, positions)
    }
}
pub(super) fn glyph(grapheme: &str) -> (String, usize) {
    if grapheme == "\n" {
        return ("\\n".into(), 2);
    }
    if grapheme == "\t" {
        return ("\\t".into(), 2);
    }
    let width = grapheme.width();
    if width > 0
        && !grapheme.chars().any(|c| {
            c.is_control()
                || matches!(c as u32,
            0x00ad | 0x061c | 0x200b | 0x200e..=0x200f | 0x2028..=0x202e |
            0x2060..=0x206f | 0xfeff | 0xfff9..=0xfffb)
        })
    {
        return (grapheme.into(), width);
    }
    let text: String = grapheme
        .chars()
        .map(|c| format!("\\u{{{:x}}}", c as u32))
        .collect();
    let width = text.len();
    (text, width)
}
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct View {
    pub text: String,
    pub row: usize,
    pub column: usize,
}

// Draw explicit rows, leaving the last terminal column unused to avoid implicit wrapping.
#[cfg(test)]
pub(super) fn view(editor: &Editor, tail: &str, columns: usize, max_rows: usize) -> View {
    view_with_hits(editor, tail, columns, max_rows, false).0
}

pub(super) type EditorHits = Vec<Vec<(usize, usize)>>;

pub(super) fn clicked_offset(row: &[(usize, usize)], cell: usize) -> Option<usize> {
    row.iter()
        .min_by_key(|(column, _)| column.abs_diff(cell))
        .map(|(_, offset)| *offset)
}

pub(super) fn view_with_hits(
    editor: &Editor,
    tail: &str,
    columns: usize,
    max_rows: usize,
    track: bool,
) -> (View, EditorHits) {
    let available = columns.saturating_sub(1);
    if available == 0 {
        return (View::default(), Vec::new());
    }
    let mut prefix = String::new();
    let mut used = 0;
    let mut suffix = Vec::new();
    for cluster in tail.graphemes(true).rev() {
        let (text, width) = glyph(cluster);
        if used + width > available / 3 {
            break;
        }
        used += width;
        suffix.push(text);
    }
    for text in suffix.into_iter().rev() {
        prefix.push_str(&text);
    }
    let prompt = if used > 0 { " | > " } else { PROMPT };
    for c in prompt.chars().take(available.saturating_sub(used)) {
        prefix.push(c);
        used += 1;
    }
    let mut lines = vec![prefix];
    let mut hits = if track {
        vec![vec![(used, 0)]]
    } else {
        Vec::new()
    };
    let mut cursor = (0, used);
    let indent = continuation(columns);
    for (offset, cluster) in editor.text.grapheme_indices(true) {
        let (mut text, mut width) = glyph(cluster);
        if width > available - indent.len() {
            text = "?".into();
            width = 1;
        }
        if cluster != "\n" && used + width > available {
            lines.push(indent.into());
            used = indent.len();
            if track {
                hits.push(vec![(used, offset)]);
            }
        }
        if offset == editor.cursor {
            cursor = (lines.len() - 1, used);
        }
        if cluster == "\n" {
            lines.push(indent.into());
            used = indent.len();
            if track {
                hits.push(vec![(used, offset + cluster.len())]);
            }
        } else {
            lines.last_mut().unwrap().push_str(&text);
            used += width;
            if let Some(row) = hits.last_mut() {
                row.push((used, offset + cluster.len()));
            }
        }
    }
    if editor.cursor == editor.text.len() {
        cursor = (lines.len() - 1, used);
    }
    let height = max_rows.max(1).min(lines.len());
    let start = cursor
        .0
        .saturating_sub(height / 2)
        .min(lines.len() - height);
    (
        View {
            text: lines[start..start + height].join("\n"),
            row: cursor.0 - start,
            column: cursor.1,
        },
        hits.into_iter().skip(start).take(height).collect(),
    )
}
