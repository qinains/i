#[cfg(test)]
use super::console_editor::view;
use super::{
    console_editor::{
        Editor, EditorHits, Key, Keys, PROMPT, PointerAction, View, clicked_offset, continuation,
        glyph, view_with_hits,
    },
    console_history::{History, USER_PANEL},
    console_tools::ToolLog,
    image_markers::{self, Marker},
    markdown, terminal_mode,
};
use std::{
    collections::VecDeque,
    io::{self, BufRead, IsTerminal, Read, Write},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};
use unicode_segmentation::UnicodeSegmentation;
mod input;
mod layout;
mod output;
mod picker;
mod progress;
mod render;
mod tools;
use layout::*;

pub(super) enum Input {
    Line(String),
    Picked(PickerKind, String),
    Attachments {
        line: String,
        images: Vec<Vec<u8>>,
        markers: Vec<Marker>,
    },
    Clipboard,
    Eof,
    Cancel,
    Escape,
}
enum RawInput {
    Wake,
    Bytes(Vec<u8>),
    Line(String),
    Eof,
}
enum Output {
    Bytes(usize, Vec<u8>),
    End(usize),
}
const TERMINAL_PROGRESS_ACTIVE: &[u8] = b"\x1b]9;4;3\x07";
const TERMINAL_PROGRESS_CLEAR: &[u8] = b"\x1b]9;4;0;\x07";
const SAVE_WINDOW_TITLE: &[u8] = b"\x1b[22;2t";
const RESTORE_WINDOW_TITLE: &[u8] = b"\x1b[23;2t";
const TITLE_SPINNER_INTERVAL: Duration = Duration::from_millis(250);
const TITLE_ATTENTION_INTERVAL: Duration = Duration::from_millis(750);
const MOUSE_REPORT_TIMEOUT: Duration = Duration::from_millis(750);
const DOCK_REPORT_TIMEOUT: Duration = Duration::from_millis(150);
const ATTENTION_TITLES: [&str; 2] = ["! i", ". i"];
const WORKING_TITLES: [&str; 8] = [
    "\u{280b} i",
    "\u{2819} i",
    "\u{2839} i",
    "\u{2838} i",
    "\u{283c} i",
    "\u{2834} i",
    "\u{2826} i",
    "\u{2807} i",
];
const SELECTED_PANEL: &str = "\x1b[1;38;5;231;48;5;24m";
const DIM: &str = "\x1b[2m";
const QUESTION: &str = "\x1b[1;36m";
const ATTENTION: &str = "\x1b[1;33m";
const WORKING: &str = "\x1b[1m";
const RESET: &str = "\x1b[0m";
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum ProgramStatus {
    #[default]
    Idle,
    Working,
    Approval,
    Choice,
    Done,
}

#[derive(Default)]
struct ProgramTitle {
    session: Option<String>,
    current: Option<&'static str>,
    status: ProgramStatus,
    next_frame: usize,
    next_tick: Option<Instant>,
    static_only: bool,
}
impl ProgramTitle {
    fn update(
        &mut self,
        status: ProgramStatus,
        animate: bool,
        now: Instant,
    ) -> Option<&'static str> {
        if self.status != status {
            self.status = status;
            self.next_frame = 0;
            self.next_tick = None;
        }
        let (frames, interval): (&[&str], _) = match status {
            ProgramStatus::Working => (&WORKING_TITLES, TITLE_SPINNER_INTERVAL),
            ProgramStatus::Approval | ProgramStatus::Choice => {
                (&ATTENTION_TITLES, TITLE_ATTENTION_INTERVAL)
            }
            ProgramStatus::Idle | ProgramStatus::Done => (&["i"], Duration::ZERO),
        };
        let title = if animate && !self.static_only && frames.len() > 1 {
            if self.next_tick.is_some_and(|tick| now < tick) {
                return None;
            }
            let frame = frames[self.next_frame];
            self.next_frame = (self.next_frame + 1) % frames.len();
            self.next_tick = Some(now + interval);
            frame
        } else {
            self.next_frame = 0;
            self.next_tick = None;
            frames[0]
        };
        if self.current == Some(title) {
            return None;
        }
        self.current = Some(title);
        Some(title)
    }
}
#[derive(Clone)]
struct Wake {
    tx: mpsc::SyncSender<RawInput>,
    queued: Arc<AtomicBool>,
}
impl Wake {
    fn new(tx: mpsc::SyncSender<RawInput>) -> Self {
        Self {
            tx,
            queued: Arc::default(),
        }
    }
    fn signal(&self) {
        // Never block a child output pipe behind a full keyboard queue.
        if !self.queued.swap(true, Ordering::AcqRel) && self.tx.try_send(RawInput::Wake).is_err() {
            self.queued.store(false, Ordering::Release);
        }
    }
}
pub(super) struct Sink {
    wake: Wake,
    sender: mpsc::SyncSender<Output>,
    stream: usize,
}
impl Write for Sink {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let n = bytes.len().min(8192);
        self.sender
            .send(Output::Bytes(self.stream, bytes[..n].to_vec()))
            .map_err(|_| io::Error::from(io::ErrorKind::BrokenPipe))?;
        self.wake.signal();
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        // Control-only reads update RunSignals without writing visible bytes.
        self.wake.signal();
        Ok(())
    }
}
impl Drop for Sink {
    fn drop(&mut self) {
        let _ = self.sender.send(Output::End(self.stream));
        self.wake.signal();
    }
}
pub(super) struct Ui {
    #[cfg(unix)]
    pub(super) publisher: std::sync::Weak<std::sync::Mutex<super::share::Host>>,
    mode: Option<terminal_mode::Mode>,
    sender: mpsc::SyncSender<Output>,
    output: mpsc::Receiver<Output>,
    input: mpsc::Receiver<RawInput>,
    wake: Wake,
    pending: VecDeque<Input>,
    deferred_keys: Vec<Key>,
    closed: bool,
    keys: Keys,
    escape_confirm: Option<Instant>,
    editor: Editor,
    utf8: [Vec<u8>; 2],
    markdown: bool,
    panel: Option<String>,
    last_theme_probe: Option<Instant>,
    unfocused: bool,
    markdown_fence: Option<String>,
    markdown_line: Vec<u8>,
    markdown_style: markdown::Style,
    tail: String,
    drawn: View,
    dock: Option<Dock>,
    history: Option<History>,
    size: (usize, usize),
    task_status: Option<String>,
    task_finished: bool,
    timings: Option<Vec<String>>,
    footer: Option<Vec<String>>,
    picker: Option<ChoicePicker>,
    terminal_progress: bool,
    last_progress_tick: Option<Instant>,
    program_status: ProgramStatus,
    program_title: ProgramTitle,
    images: Vec<(String, Vec<u8>)>,
    tools: ToolPanel,
    saved_tools: Option<(usize, ToolPanel)>,
    live_tool_group: Option<usize>,
}
struct Dock {
    // Keep transcript output on the normal screen; only the editable frame is positioned
    // independently. The transcript cursor is always on a fresh line.
    output_row: usize,
    frame_top: Option<usize>,
    frame: render::Frame,
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ToolHit {
    Group,
    Item(usize),
    Page(usize, usize),
}
#[derive(PartialEq, Eq)]
pub(super) struct ToolRow {
    pub text: String,
    pub hit: Option<ToolHit>,
    pub color: &'static str,
}
#[derive(Default)]
struct ToolPanel {
    log: ToolLog,
    previous_turn: usize,
    current_step: u64,
    open: bool,
    archived: bool,
    selected: Option<usize>,
    list_page: usize,
    detail_page: usize,
    hits: Vec<(Option<ToolHit>, usize)>,
    editor_start: usize,
    editor_hits: EditorHits,
    tracking: bool,
    mouse_mode: MouseMode,
    awaiting: Option<ToolPointer>,
    draw_generation: u64,
}
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum MouseMode {
    Auto,
    Interactive,
    #[default]
    Selection,
    Scrollback,
}
impl MouseMode {
    fn enabled(self, has_tools: bool) -> bool {
        self == Self::Interactive || self == Self::Auto && has_tools
    }
}
struct ToolPointer {
    action: PointerAction,
    column: usize,
    row: usize,
    requested: Instant,
    size: (usize, usize),
    caret_offset: usize,
    hits: Vec<(Option<ToolHit>, usize)>,
    draw_generation: u64,
}
impl ToolPointer {
    fn merge(&mut self, generation: u64, action: PointerAction, column: usize, row: usize) {
        if self.draw_generation != generation {
            return;
        }
        if let PointerAction::Scroll(pending) = &mut self.action {
            match action {
                PointerAction::Click => {
                    self.action = action;
                    self.column = column;
                    self.row = row;
                }
                PointerAction::Scroll(delta) if self.row == row && self.column == column => {
                    *pending = pending.saturating_add(delta).clamp(-8, 8);
                }
                _ => {}
            }
        }
    }
}

impl ToolPanel {
    fn rows(&self, width: usize, height: usize) -> Vec<ToolRow> {
        let items = self.log.list_since(self.previous_turn);
        if items.is_empty() || height == 0 {
            return Vec::new();
        }
        let mut rows = vec![ToolRow {
            text: format!(
                "  {} {} {}tool {} · {}{}",
                if self.open { "▼" } else { "▸" },
                items.len(),
                if self.archived { "saved " } else { "" },
                if items.len() == 1 { "call" } else { "calls" },
                if !self.mouse_mode.enabled(true) {
                    "Esc for mouse · "
                } else {
                    ""
                },
                items[0].2
            ),
            hit: Some(ToolHit::Group),
            color: DIM,
        }];
        if !self.open || height < 4 {
            return rows;
        }
        let mut page_bar = None;
        if let Some(id) = self.selected
            && let Some((_, step, label)) = items.iter().find(|(number, _, _)| *number == id)
            && let Some(details) = self.log.details(id, false)
        {
            let step_label = if *step > 0 {
                format!("Step {step} · ")
            } else {
                String::new()
            };
            rows.push(ToolRow {
                text: format!("    ▼ {step_label}{label}"),
                hit: Some(ToolHit::Item(id)),
                color: DIM,
            });
            let mut rendered = Vec::new();
            let mut changes = false;
            for text in details.lines().skip(1) {
                if text.starts_with("  Changes:") {
                    changes = true;
                } else if text == "  Arguments:" {
                    changes = false;
                }
                let color = if changes && text.as_bytes().get(16) == Some(&b'+') {
                    "\x1b[32m"
                } else if changes && text.as_bytes().get(16) == Some(&b'-') {
                    "\x1b[31m"
                } else {
                    ""
                };
                wrap_tool_row(text, width, 2, color, &mut rendered);
            }
            let per_page = height - 3;
            let pages = rendered.len().div_ceil(per_page).max(1);
            let page = self.detail_page.min(pages - 1);
            rows.extend(
                rendered
                    .into_iter()
                    .skip(page * per_page)
                    .take(height - 2 - usize::from(pages > 1)),
            );
            if pages > 1 {
                page_bar = Some((page, pages));
            }
        } else {
            let per_page = (height - 2).min(12);
            let pages = items.len().div_ceil(per_page);
            let page = self.list_page.min(pages - 1);
            rows.extend(
                items
                    .into_iter()
                    .rev()
                    .skip(page * per_page)
                    .take(per_page)
                    .map(|(id, _, label)| ToolRow {
                        text: format!("    ▸ {label}"),
                        hit: Some(ToolHit::Item(id)),
                        color: DIM,
                    }),
            );
            if pages > 1 {
                page_bar = Some((page, pages));
            }
        }
        if let Some((page, pages)) = page_bar {
            rows.push(page_row(page, pages));
        }
        rows
    }
    fn hit(&mut self, hit: ToolHit, column: usize) {
        match hit {
            ToolHit::Group => {
                self.open = !self.open;
            }
            ToolHit::Item(id) => {
                self.selected = (self.selected != Some(id)).then_some(id);
                self.detail_page = 0;
            }
            ToolHit::Page(current, pages) => {
                self.scroll(current, pages, if column <= 11 { -1 } else { 1 });
            }
        }
    }
    fn scroll(&mut self, current: usize, pages: usize, delta: i8) {
        let page = if self.selected.is_some() {
            &mut self.detail_page
        } else {
            &mut self.list_page
        };
        *page = current
            .saturating_add_signed(isize::from(delta))
            .min(pages.saturating_sub(1));
    }
}

fn page_row(page: usize, pages: usize) -> ToolRow {
    ToolRow {
        text: format!("    < Prev | Next >  {}/{pages}", page + 1),
        hit: Some(ToolHit::Page(page, pages)),
        color: DIM,
    }
}

fn wrap_tool_row(
    text: &str,
    width: usize,
    indent: usize,
    color: &'static str,
    rows: &mut Vec<ToolRow>,
) {
    let padding = " ".repeat(indent);
    let mut line = padding.clone();
    let mut used = indent;
    for cluster in text.graphemes(true) {
        let (glyph, cells) = glyph(cluster);
        if used + cells >= width && used > indent {
            rows.push(ToolRow {
                text: std::mem::replace(&mut line, padding.clone()),
                hit: None,
                color,
            });
            used = indent;
        }
        if used + cells < width {
            used += cells;
            line.push_str(&glyph);
        }
    }
    rows.push(ToolRow {
        text: line,
        hit: None,
        color,
    });
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum PickerKind {
    Session,
    Memory,
    Connection,
    Tool,
    Question,
}
impl PickerKind {
    fn hint(self) -> &'static str {
        match self {
            Self::Session => "Up/Down selects | Enter resumes | Esc cancels",
            Self::Question => {
                "↑/↓ Enter · A/B/C · B: details · or type a reply · Esc twice stops task"
            }
            Self::Memory | Self::Connection | Self::Tool => {
                "Up/Down selects | Enter confirms | Esc closes"
            }
        }
    }
}
struct ChoicePicker {
    kind: PickerKind,
    options: Vec<(String, String)>,
    selected: usize,
}

pub(super) fn clip_row(label: &str, columns: usize) -> String {
    let mut width = 0;
    label
        .graphemes(true)
        .map(glyph)
        .take_while(|(_, cells)| {
            width += cells;
            width < columns
        })
        .map(|(text, _)| text)
        .collect()
}
fn footer_row(fields: &[String], columns: usize) -> String {
    let mut line = String::new();
    let mut used = 0;
    for field in fields {
        let width: usize = field.graphemes(true).map(|cluster| glyph(cluster).1).sum();
        let separator_width = if line.is_empty() { 0 } else { 3 };
        if used + separator_width + width >= columns {
            if line.is_empty() {
                return clip_row(field, columns);
            }
            if used + 2 < columns {
                line.push_str(" …");
            }
            break;
        }
        if separator_width > 0 {
            line.push_str(" · ");
        }
        line.push_str(field);
        used += separator_width + width;
    }
    line
}

fn paint_row(writer: &mut impl Write, label: &str, style: &str, fill: bool) -> io::Result<()> {
    if style.is_empty() {
        return write!(writer, "{label}");
    }
    let fill = if fill { "\x1b[K" } else { "" };
    write!(writer, "{style}{label}{fill}{RESET}")
}

impl Ui {
    pub fn new() -> io::Result<Self> {
        let tty = io::stdin().is_terminal()
            && io::stdout().is_terminal()
            && io::stderr().is_terminal()
            && std::env::var("TERM").as_deref() != Ok("dumb");
        let mode = if tty {
            Some(terminal_mode::Mode::enter()?)
        } else {
            None
        };
        let raw = mode.is_some();
        let fixed = raw
            && match std::env::var("I_FIXED_COMPOSER").as_deref() {
                Ok("0") => false,
                Ok("1") => true,
                _ => std::env::var("TERM_PROGRAM")
                    .is_ok_and(|terminal| terminal.eq_ignore_ascii_case("zed")),
            };
        let (sender, output) = mpsc::sync_channel(128);
        let (tx, input) = mpsc::sync_channel(64);
        let mut ui = Self {
            mode,
            sender,
            output,
            input,
            wake: Wake::new(tx.clone()),
            pending: VecDeque::new(),
            deferred_keys: Vec::new(),
            closed: false,
            keys: Keys::default(),
            escape_confirm: None,
            editor: Editor::default(),
            utf8: [Vec::new(), Vec::new()],
            markdown: std::env::var_os("NO_COLOR").is_none()
                && std::env::var("TERM").as_deref() != Ok("dumb"),
            panel: None,
            last_theme_probe: None,
            unfocused: false,
            markdown_fence: None,
            markdown_line: Vec::new(),
            markdown_style: markdown::Style { color: true },
            tail: String::new(),
            drawn: View::default(),
            dock: None,
            history: fixed.then(|| History::new(editor_size().0)),
            size: editor_size(),
            task_status: None,
            task_finished: false,
            timings: None,
            footer: None,
            picker: None,
            terminal_progress: false,
            last_progress_tick: None,
            program_status: ProgramStatus::Idle,
            program_title: ProgramTitle {
                static_only: cfg!(windows)
                    || std::env::var_os("I_NO_TITLE_ANIMATION").is_some()
                    || std::env::var_os("WSL_DISTRO_NAME").is_some()
                    || std::env::var("TERM_PROGRAM")
                        .is_ok_and(|terminal| terminal.eq_ignore_ascii_case("vscode")),
                ..ProgramTitle::default()
            },
            images: Vec::new(),
            tools: ToolPanel::default(),
            saved_tools: None,
            live_tool_group: None,
            #[cfg(unix)]
            publisher: Default::default(),
        };
        if raw {
            let mut stderr = io::stderr().lock();
            if fixed {
                stderr.write_all(b"\x1b[?1049h\x1b[2J")?;
            }
            stderr.write_all(b"\x1b[?2004h\x1b[?1004h")?;
            stderr.write_all(SAVE_WINDOW_TITLE)?;
            if ui.markdown {
                stderr.write_all(b"\x1b]11;?\x07")?;
                ui.last_theme_probe = Some(Instant::now());
            }
            stderr.flush()?;
        }
        thread::spawn(move || {
            if raw {
                let mut reader = io::stdin().lock();
                let mut bytes = [0; 1024];
                loop {
                    match reader.read(&mut bytes) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            if tx.send(RawInput::Bytes(bytes[..n].to_vec())).is_err() {
                                return;
                            }
                        }
                    }
                }
            } else {
                for line in io::stdin().lock().lines() {
                    match line {
                        Ok(line) => {
                            if tx.send(RawInput::Line(line)).is_err() {
                                return;
                            }
                        }
                        Err(_) => break,
                    }
                }
            }
            let _ = tx.send(RawInput::Eof);
        });
        if fixed {
            ui.dock = Some(Dock {
                output_row: 1,
                frame_top: None,
                frame: Default::default(),
            });
        } else if raw && let Some(output_row) = ui.report_cursor_row()? {
            ui.dock = Some(Dock {
                output_row,
                frame_top: None,
                frame: Default::default(),
            });
        }
        Ok(ui)
    }
    fn report_cursor_row(&mut self) -> io::Result<Option<usize>> {
        let mut stderr = io::stderr().lock();
        stderr.write_all(b"\x1b[6n")?;
        stderr.flush()?;
        drop(stderr);
        let deadline = Instant::now() + DOCK_REPORT_TIMEOUT;
        while let Ok(input) = self
            .input
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        {
            let RawInput::Bytes(bytes) = input else {
                self.closed = true;
                self.pending.push_back(Input::Eof);
                break;
            };
            let mut row = None;
            for key in self.keys.feed(&bytes) {
                match key {
                    Key::CursorRow(n) if (1..=self.size.1).contains(&n) => row = Some(n),
                    key => self.deferred_keys.push(key),
                }
            }
            if row.is_some() {
                return Ok(row);
            }
            if Instant::now() >= deadline {
                break;
            }
        }
        Ok(None)
    }
    pub fn sink(&self, stderr: bool) -> Sink {
        Sink {
            wake: self.wake.clone(),
            sender: self.sender.clone(),
            stream: usize::from(stderr),
        }
    }
    pub fn escape_armed(&self) -> bool {
        self.escape_confirm
            .is_some_and(|at| at.elapsed() < Duration::from_secs(2))
    }

    pub fn disarm_escape(&mut self) {
        self.escape_confirm = None;
    }

    pub fn confirm_escape(&mut self) -> bool {
        let confirmed = self.escape_armed();
        self.escape_confirm = (!confirmed).then(Instant::now);
        confirmed
    }

    pub fn is_interactive(&self) -> bool {
        self.mode.is_some()
    }
    pub fn set_workspace(&mut self, root: &std::path::Path) {
        self.editor.workspace = Some(root.to_owned());
    }

    pub fn replace_input_history(&mut self, inputs: Vec<String>) {
        self.editor.replace_history(inputs);
    }

    pub fn restore_transcript(
        &mut self,
        session: &std::path::Path,
        workspace: &std::path::Path,
    ) -> io::Result<bool> {
        let Some(history) = &mut self.history else {
            return Ok(false);
        };
        match super::console_sessions::saved_dialogue(session, workspace) {
            Ok(mut saved) => {
                let inputs = std::mem::take(&mut saved.inputs);
                history.restore_saved(saved, self.markdown);
                self.replace_input_history(inputs);
                self.draw()?;
            }
            Err(error) => {
                history.restore(Vec::new(), Vec::new(), self.markdown);
                self.replace_input_history(Vec::new());
                self.note(&format!("[saved transcript unavailable: {error:#}]"))?;
            }
        }
        Ok(true)
    }
    pub fn task_status(
        &mut self,
        status: Option<String>,
        timings: Option<Vec<String>>,
        animate: bool,
    ) -> io::Result<()> {
        let progress = status.is_some() && animate;
        let redraw = self.task_status != status || self.timings != timings;
        if redraw {
            self.clear()?;
            self.task_status = status;
            self.timings = timings;
        }
        if self.terminal_progress != progress
            || (progress
                && self
                    .last_progress_tick
                    .is_none_or(|time| time.elapsed() >= Duration::from_secs(1)))
        {
            self.report_terminal_progress(progress)?;
        }
        if redraw {
            self.draw()?;
        }
        Ok(())
    }
    pub fn footer(&mut self, value: Vec<String>) -> io::Result<()> {
        let footer = (!value.is_empty()).then_some(value);
        if self.mode.is_some() && self.footer != footer {
            self.clear()?;
            self.footer = footer;
            self.draw()?;
        }
        Ok(())
    }
    pub fn choice_note(&mut self, text: &str) -> io::Result<()> {
        if self.mode.is_none() || !self.markdown {
            return self.note(text);
        }
        let (heading, choices) = text.split_once('\n').unwrap_or((text, ""));
        let heading = heading.replace('\x1b', "\\u{1b}");
        let choices = choices.replace('\x1b', "\\u{1b}");
        if choices.is_empty() {
            self.note(&format!("{QUESTION}{heading}{RESET}"))
        } else {
            self.note(&format!("{QUESTION}{heading}{RESET}\n{choices}"))
        }
    }
    #[cfg(unix)]
    pub(super) fn remote_output(&mut self, data: Option<&str>) -> anyhow::Result<()> {
        use base64::Engine;
        self.clear()?;
        if let Some(data) = data {
            self.decode(
                0,
                &base64::engine::general_purpose::STANDARD.decode(data)?,
                false,
            )?;
        } else {
            self.decode(0, &[], true)?;
            self.finish_tail()?;
            if self.markdown {
                self.end_markdown()?;
            }
        }
        Ok(self.draw()?)
    }
    fn echo_submission(&mut self, visible: &str) -> io::Result<()> {
        self.finish_tail()?;
        if self.task_finished
            && (!visible.trim_start().starts_with('/')
                || visible.split_whitespace().next() == Some("/reflect"))
        {
            self.archive_turn_end()?;
            self.reset_tool_view();
        }
        if !self.markdown {
            for (index, line) in visible.split('\n').enumerate() {
                let prefix = if index == 0 {
                    PROMPT
                } else {
                    continuation(self.size.0)
                };
                self.text(&format!("{prefix}{line}\n"))?;
            }
            return Ok(());
        }
        self.text("\n")?;
        for (index, line) in visible.split('\n').enumerate() {
            let prefix = if index == 0 {
                PROMPT
            } else {
                continuation(self.size.0)
            };
            let line = line.replace('\x1b', "\\u{1b}");
            // Paint before text, so an exactly full line does not erase its last cell.
            let style = if self.history.is_some() {
                USER_PANEL
            } else {
                self.panel.as_deref().unwrap_or(USER_PANEL)
            };
            self.text(&format!("{style}\x1b[2K{prefix}{line}{RESET}\n"))?;
        }
        self.text("\n")
    }
    #[cfg(unix)]
    pub fn waker(&self) -> impl Fn() + Send + 'static + use<> {
        let wake = self.wake.clone();
        move || wake.signal()
    }
    pub fn stage_image(&mut self, bytes: Vec<u8>) -> io::Result<()> {
        self.images
            .retain(|(token, _)| self.editor.text.contains(token));
        if !bytes.starts_with(&[137, 80, 78, 71, 13, 10, 26, 10])
            || bytes.len() > 8 * 1024 * 1024
            || self.images.len() >= 8
            || self.images.iter().map(|(_, b)| b.len()).sum::<usize>() + bytes.len()
                > 16 * 1024 * 1024
        {
            return Err(io::Error::other(
                "Invalid PNG or image size/count limit exceeded",
            ));
        }
        let token = image_markers::token(self.free_image_numbers(1, "")[0]);
        if !self.editor.insert(&token) {
            return Err(io::Error::other("Input exceeds 64 KiB"));
        }
        self.clear()?;
        self.images.push((token, bytes));
        self.draw()
    }

    pub fn restore_draft(
        &mut self,
        text: &str,
        images: Vec<Vec<u8>>,
        markers: &[Marker],
    ) -> io::Result<bool> {
        self.images
            .retain(|(token, _)| self.editor.text.contains(token));
        if self.images.len() + images.len() > 8
            || self.images.iter().map(|(_, b)| b.len()).sum::<usize>()
                + images.iter().map(Vec::len).sum::<usize>()
                > 16 * 1024 * 1024
            || images.iter().any(|b| {
                b.len() > 8 * 1024 * 1024 || !b.starts_with(&[137, 80, 78, 71, 13, 10, 26, 10])
            })
        {
            return Ok(false);
        }
        let mut editor = self.editor.clone();
        editor.cursor = editor.text.len();
        if !editor.text.is_empty() && !editor.insert("\n\n") {
            return Ok(false);
        }
        let numbers = self.free_image_numbers(images.len(), text);
        let positioned = image_markers::valid(text, images.len(), markers);
        let visible = if positioned {
            std::borrow::Cow::Owned(image_markers::render(text, markers, |index, _| {
                numbers[index]
            }))
        } else {
            std::borrow::Cow::Borrowed(text)
        };
        if !editor.insert(&visible) {
            return Ok(false);
        }
        let mut staged = Vec::new();
        for (number, image) in numbers.into_iter().zip(images) {
            let token = image_markers::token(number);
            if !positioned && !editor.insert(&format!("\n{token}")) {
                return Ok(false);
            }
            staged.push((token, image));
        }
        self.clear()?;
        self.editor = editor;
        self.images.extend(staged);
        self.draw()?;
        Ok(true)
    }

    fn free_image_numbers(&self, count: usize, caption: &str) -> Vec<usize> {
        let last = self
            .images
            .iter()
            .filter_map(|(token, _)| image_markers::number(token))
            .max()
            .unwrap_or(0);
        (last + 1..)
            .filter(|number| {
                let token = image_markers::token(*number);
                !self.editor.text.contains(&token) && !caption.contains(&token)
            })
            .take(count)
            .collect()
    }
}
impl Drop for Ui {
    fn drop(&mut self) {
        if self.mode.is_some() {
            let _ = self.report_terminal_progress(false);
            let _ = io::stderr().write_all(b"\x1b]7501;state=clear\x1b\\\x1b[?1004l");
            if self.tools.tracking {
                let _ = io::stderr().write_all(b"\x1b[?1006l\x1b[?1000l");
            }
            let _ = io::stderr().write_all(b"\x1b]0;\x07");
            let _ = io::stderr().write_all(RESTORE_WINDOW_TITLE);
            let _ = self.clear();
            let _ = self.finish_tail();
            let _ = self.archive_turn_end();
            if let Some(history) = &self.history {
                let mut stderr = io::stderr().lock();
                let _ = stderr.write_all(b"\x1b[?1049l");
                let _ = history.replay(&mut stderr);
            }
            let _ = io::stderr().write_all(b"\x1b[?2004l\r\n");
            let _ = io::stderr().flush();
            // The saved terminal modes are restored by Mode::drop even on ordinary error paths.
        }
    }
}
#[cfg(test)]
#[path = "editor_tests.rs"]
mod tests;
