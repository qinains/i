//! Terminal editor: UTF-8 byte offsets at user-visible grapheme boundaries.
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};
use unicode_segmentation::{GraphemeCursor, UnicodeSegmentation};
use unicode_width::UnicodeWidthStr;
pub(super) const LIMIT: usize = i_protocol::CONSOLE_TASK_BYTES;
pub(super) const HISTORY_LIMIT: usize = 50;
pub(super) const PROMPT: &str = "> ";
fn paste_preview(text: &str) -> String {
    let mut flat = String::with_capacity(text.len());
    for word in text.split_whitespace() {
        if !flat.is_empty() {
            flat.push(' ');
        }
        flat.push_str(word);
    }
    // A single grapheme can contain thousands of combining marks.
    let mut parts = flat
        .graphemes(true)
        .map(|s| if s.len() > 64 { "…" } else { s });
    let mut preview = parts.by_ref().take(10).collect::<String>();
    let tail = parts.by_ref().rev().take(10).collect::<Vec<_>>();
    if parts.next().is_some() {
        preview.push('…');
    }
    preview.extend(tail.into_iter().rev());
    preview.replace('[', "［").replace(']', "］")
}
pub(super) fn command_icon(name: &str) -> Option<&'static str> {
    crate::command_catalog::console(name).map(|entry| entry.icon.as_str())
}
pub(super) fn padded_command_icon(name: &str) -> String {
    let icon = command_icon(name).unwrap_or("•");
    let width: usize = icon.graphemes(true).map(|part| glyph(part).1).sum();
    format!("{icon}{}", " ".repeat(3usize.saturating_sub(width)))
}
pub(super) fn continuation(columns: usize) -> &'static str {
    if columns >= 5 { "  " } else { "" }
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum PointerAction {
    Press,
    Drag,
    Click,
    Scroll(i8),
}
#[derive(Debug, PartialEq)]
pub(super) enum Key {
    Text(String),
    Paste(String),
    Clipboard,
    ToggleToolMouse,
    Upgrade,
    Improve,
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
    HistoryBottom,
    Questions,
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
                    if self.overflow || paste.len() - 6 > LIMIT {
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
                    b"\x1b[13;2u" | b"\x1b[13;2:1u" | b"\x1b[27;2;13~" => Some(Key::Questions),
                    b"\x1b[1;5F" | b"\x1b[4;5~" | b"\x1b[8;5~" => Some(Key::HistoryBottom),
                    b"\x1b[I" => Some(Key::Focus(true)),
                    b"\x1b[O" => Some(Key::Focus(false)),
                    b"\x1b[200~" => {
                        self.paste = Some(Vec::new());
                        None
                    }
                    bytes => pointer_key(bytes),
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
                    7 => Some(Key::Upgrade),
                    15 => Some(Key::Questions), // Ctrl+O, including terminals without CSI u
                    16 => Some(Key::Improve),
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

fn pointer_key(bytes: &[u8]) -> Option<Key> {
    let seq = std::str::from_utf8(bytes.strip_prefix(b"\x1b[")?).ok()?;
    if let Some((mouse, action)) = [
        ("<0;", 'M', PointerAction::Press),
        ("<32;", 'M', PointerAction::Drag),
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
    pub review_ids: Vec<String>,
    pub cursor: usize,
    history: VecDeque<String>,
    older: Option<super::console_sessions::SavedInputs>,
    pub history_pending: bool,
    selected: Option<usize>,
    draft: String,
    draft_pastes: Vec<(String, String)>,
    draft_review_ids: Vec<String>,
    completion_selected: usize,
    pub usage: crate::command_catalog::Usage,
    completion_dismissed: bool,
    pub approval_pending: bool,
    pub workspace: Option<std::path::PathBuf>,
    paths: std::cell::RefCell<Option<(String, Vec<String>)>>,
    pastes: Vec<(String, String)>,
}
// A second slash in the first token identifies a path, not a command.
// Never probe the filesystem or split the question off the pasted text.
pub(crate) fn slash_command(text: &str) -> bool {
    let Some(rest) = text.strip_prefix('/') else {
        return false;
    };
    let token = rest.split(char::is_whitespace).next().unwrap_or_default();
    token.starts_with('/') || !token.contains('/')
}

impl Editor {
    pub fn restore_inputs(&mut self, older: Option<super::console_sessions::SavedInputs>) {
        self.review_ids.clear();
        self.draft_review_ids.clear();
        self.history.clear();
        self.history_pending = false;
        self.selected = None;
        self.draft.clear();
        self.draft_pastes.clear();
        self.older = older;
    }
    pub fn extend_history(&mut self) -> anyhow::Result<()> {
        self.history_pending = false;
        if self.history.len() >= HISTORY_LIMIT
            || (!self.history.is_empty() && self.selected != Some(0))
        {
            return Ok(());
        }
        if let Some(older) = &mut self.older {
            if let Some(text) = older.previous(self.history.front().map(String::as_str))? {
                self.history.push_front(text);
                if let Some(selected) = &mut self.selected {
                    *selected += 1;
                }
            } else {
                self.history_pending = older.has_more();
            }
            if !older.has_more() {
                self.older = None;
            }
        }
        Ok(())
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
        if !slash_command(&self.text) {
            if self.approval_pending {
                return Vec::new();
            }
            if self.pastes.is_empty()
                && let Some(command) = self.text.strip_prefix('!')
            {
                let command = command.trim_start();
                return vec![
                    (
                        self.text.clone(),
                        "Run locally once (unsandboxed) · Esc closes · not sent to AI".into(),
                    ),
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
        crate::command_catalog::suggestions(&self.text, self.approval_pending, &self.usage)
    }
    pub fn completion_index(&self, count: usize) -> usize {
        self.completion_selected.min(count.saturating_sub(1))
    }
    pub fn completion_key(&mut self, key: &Key) -> bool {
        if matches!(key, Key::Escape) {
            self.completion_dismissed = true;
            return true;
        }
        if !matches!(key, Key::Previous | Key::Next | Key::Tab | Key::Enter) {
            return false;
        }
        let suggestions = self.suggestions();
        if suggestions.is_empty() {
            return false;
        }
        let index = self.completion_index(suggestions.len());
        match key {
            Key::Previous => {
                self.completion_selected = (index + suggestions.len() - 1) % suggestions.len()
            }
            Key::Next => self.completion_selected = (index + 1) % suggestions.len(),
            Key::Tab | Key::Enter => {
                let selected = suggestions[index].0.clone();
                if self.text.starts_with('!') && selected == self.text {
                    return !matches!(key, Key::Enter);
                }
                if !slash_command(&self.text) {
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
                    if self.fits(&next) {
                        self.completion_dismissed = !next.ends_with('/') || next.starts_with('/');
                        self.text = next;
                        self.cursor = self.text.len();
                        self.completion_selected = 0;
                    }
                    return true;
                }
                let has_arguments = crate::command_catalog::console(&selected)
                    .is_some_and(|entry| !entry.console_args().is_empty());
                if matches!(key, Key::Enter) && selected == self.text {
                    return false;
                }
                self.text = selected;
                self.cursor = self.text.len();
                self.completion_selected = 0;
                self.completion_dismissed = !has_arguments;
                if matches!(key, Key::Enter) && crate::command_catalog::opens_panel(&self.text) {
                    return false;
                }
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
        if clean.len() > LIMIT {
            return false;
        }
        let count = clean.chars().count();
        let inserted = if count > 512 {
            self.pastes
                .retain(|(token, _)| self.text.contains(token.as_str()));
            let preview = paste_preview(&clean);
            let mut number = self.pastes.len() + 1;
            let token = loop {
                let labels = &*crate::labels::UI;
                let candidate = format!(
                    "[{} #{number} {count} {}: {preview}]",
                    labels.paste, labels.chars
                );
                if !self.text.contains(&candidate)
                    && !self.pastes.iter().any(|(t, _)| t == &candidate)
                {
                    break candidate;
                }
                number += 1;
            };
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
    pub fn has_folded_paste(&self) -> bool {
        self.pastes
            .iter()
            .any(|(token, _)| self.text.contains(token))
    }
    pub fn hidden_local_command(&self) -> bool {
        !self.pastes.is_empty()
            && self
                .pieces(&self.text)
                .find(|s| !s.is_empty())
                .is_some_and(|s| s.starts_with('!'))
    }

    pub fn draft_text(&self) -> String {
        self.expanded(&self.text)
    }

    pub fn replace_draft(&mut self, text: &str) {
        self.review_ids.clear();
        self.draft_review_ids.clear();
        self.pastes.clear();
        self.text = text.to_owned();
        self.cursor = self.text.len();
        self.selected = None;
        self.completion_dismissed = true;
        self.history_pending = false;
        self.draft.clear();
        self.draft_pastes.clear();
    }

    fn expanded(&self, visible: &str) -> String {
        self.pieces(visible).collect()
    }

    // Measure references without copying the entire pasted body on every key.
    fn fits(&self, visible: &str) -> bool {
        self.pieces(visible)
            .try_fold(LIMIT, |left, s| left.checked_sub(s.len()))
            .is_some()
    }

    fn pieces<'a>(&'a self, visible: &'a str) -> impl Iterator<Item = &'a str> {
        let mut offset = 0;
        std::iter::from_fn(move || {
            if offset >= visible.len() {
                return None;
            }
            let next = visible[offset..].match_indices('[').find_map(|(pos, _)| {
                let i = offset + pos;
                self.pastes
                    .iter()
                    .find(|(token, _)| visible[i..].starts_with(token))
                    .map(|(token, text)| (i, token, text))
            });
            let Some((i, token, text)) = next else {
                let tail = &visible[offset..];
                offset = visible.len();
                return Some([tail, ""]);
            };
            let prefix = &visible[offset..i];
            offset = i + token.len();
            Some([prefix, text.as_str()])
        })
        .flatten()
    }

    fn recall(&mut self, index: usize) {
        self.review_ids.clear();
        self.pastes.clear();
        self.text.clear();
        self.cursor = 0;
        let text = self.history[index].clone();
        if text.len() <= 64 * 1024 || !self.paste(&text) {
            self.text = text;
            self.cursor = self.text.len();
        }
    }
    pub fn insert(&mut self, text: &str) -> bool {
        self.history_pending = false;
        let text: String = text
            .chars()
            .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
            .collect();
        if self.pastes.is_empty() {
            if self.text.len() + text.len() > LIMIT {
                return false;
            }
        } else {
            let mut proposed = self.text.clone();
            proposed.insert_str(self.cursor, &text);
            if !self.fits(&proposed) {
                return false;
            }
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

    fn blocks<'a>(&'a self, images: &'a [(String, Vec<u8>)]) -> impl Iterator<Item = &'a str> {
        self.pastes
            .iter()
            .map(|(token, _)| token.as_str())
            .chain(images.iter().map(|(token, _)| token.as_str()))
    }

    pub fn place_cursor(&mut self, offset: usize, images: &[(String, Vec<u8>)]) {
        let start = self.blocks(images).find_map(|token| {
            self.text
                .match_indices(token)
                .find_map(|(i, _)| (i < offset && offset < i + token.len()).then_some(i))
        });
        self.cursor = start.unwrap_or(offset);
        self.align_cursor();
    }

    // Only the opening bracket expands: Enter immediately after pasting still submits.
    pub fn paste_at_cursor(&self) -> Option<usize> {
        let tail = self.text.get(self.cursor..)?;
        self.pastes
            .iter()
            .position(|(token, _)| tail.starts_with(token))
    }

    pub fn expand_paste(&mut self, images: &[(String, Vec<u8>)]) -> Result<bool, &'static str> {
        let Some(index) = self.paste_at_cursor() else {
            return Ok(false);
        };
        let (token, body) = &self.pastes[index];
        let mut expanded = self.text.clone();
        expanded.replace_range(self.cursor..self.cursor + token.len(), body);
        // A literal marker in the pasted body must never bind another attachment.
        if self.blocks(images).any(|t| {
            expanded.matches(t).count() != self.text.matches(t).count() - usize::from(t == token)
        }) {
            return Err("[Paste contains a matching attachment marker; kept folded]");
        }
        self.cursor += body.len();
        self.text = expanded;
        self.pastes.remove(index);
        self.align_cursor();
        self.completion_dismissed = true;
        Ok(true)
    }

    pub fn edit(&mut self, key: Key) {
        self.edit_with_images(key, &[]);
    }

    pub fn edit_with_images(&mut self, key: Key, images: &[(String, Vec<u8>)]) {
        if self.history_pending && matches!(key, Key::Previous) {
            return;
        }
        self.history_pending = false;
        self.completion_dismissed = false;
        self.completion_selected = 0;
        if matches!(key, Key::Left | Key::Right | Key::Backspace | Key::Delete) {
            let backward = matches!(key, Key::Left | Key::Backspace);
            let block = self.blocks(images).find_map(|token| {
                if backward {
                    self.text[..self.cursor]
                        .ends_with(token)
                        .then(|| self.cursor - token.len()..self.cursor)
                } else {
                    self.text[self.cursor..]
                        .starts_with(token)
                        .then(|| self.cursor..self.cursor + token.len())
                }
            });
            if let Some(range) = block {
                match key {
                    Key::Left => self.cursor = range.start,
                    Key::Right => self.cursor = range.end,
                    _ => {
                        self.cursor = range.start;
                        self.text.replace_range(range, "");
                        if self.text.is_empty() {
                            self.review_ids.clear();
                        }
                    }
                }
                self.align_cursor();
                return;
            }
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
                    self.draft = std::mem::take(&mut self.text);
                    self.draft_pastes = std::mem::take(&mut self.pastes);
                    self.draft_review_ids = std::mem::take(&mut self.review_ids);
                }
                let index = self
                    .selected
                    .unwrap_or(self.history.len())
                    .saturating_sub(1);
                self.selected = Some(index);
                self.recall(index);
            }
            Key::Next => {
                if let Some(index) = self.selected {
                    self.selected = (index + 1 < self.history.len()).then_some(index + 1);
                    if let Some(i) = self.selected {
                        self.recall(i);
                    } else {
                        self.text = std::mem::take(&mut self.draft);
                        self.pastes = std::mem::take(&mut self.draft_pastes);
                        self.review_ids = std::mem::take(&mut self.draft_review_ids);
                        self.cursor = self.text.len();
                    }
                }
            }
            _ => {}
        }
        if self.text.is_empty() {
            self.review_ids.clear();
        }
    }
    #[cfg(test)]
    pub fn submit(&mut self) -> String {
        self.submit_with_images(&[]).0
    }
    pub fn literal_reply(&self) -> Option<String> {
        let expanded = self.expanded(&self.text);
        let text = expanded.trim();
        (!text.is_empty() && text.len() <= 2048 && !text.chars().any(char::is_control))
            .then(|| format!("/answer {text}"))
    }
    pub fn submit_with_images(
        &mut self,
        tokens: &[&str],
    ) -> (String, Vec<(usize, super::image_markers::Marker)>) {
        self.review_ids.clear();
        self.draft_review_ids.clear();
        self.completion_dismissed = false;
        self.completion_selected = 0;
        self.cursor = 0;
        self.selected = None;
        self.paths.get_mut().take();
        self.draft.clear();
        self.draft_pastes.clear();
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
            && !text.starts_with('!')
            && !["y", "n", "/approve", "/deny"].contains(&text.to_lowercase().as_str())
            && !matches!(
                text.split_whitespace().next(),
                Some(
                    "/mode"
                        | "/search"
                        | "/video"
                        | "/camera"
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
