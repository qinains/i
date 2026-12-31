#[cfg(test)]
use super::console_editor::view;
use super::{
    console_editor::{
        Editor, EditorHits, Key, Keys, PROMPT, PointerAction, View, clicked_offset, continuation,
        glyph, view_with_hits,
    },
    console_history::{Archive, History, USER_PANEL},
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
mod local_shell;
mod media;
mod notebook;
mod notifications;
mod output;
mod picker;
mod progress;
mod render;
mod search;
pub(crate) use render::plain;
mod tool_layout;
mod tools;
use layout::*;

pub(super) enum Input {
    Footer(crate::statusline::Bottom),
    GoalTasks,
    Upgrade,
    Improve,
    Line(String),
    Reviewed(String, Vec<String>),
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
    Failed,
}

#[derive(Default)]
struct ProgramTitle {
    session: Option<String>,
    current: Option<&'static str>,
    status: ProgramStatus,
    next_frame: usize,
    next_tick: Option<Instant>,
    static_only: bool,
    hide_status: bool,
    stop_animation: bool,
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
            self.current = None;
            self.next_frame = 0;
            self.next_tick = None;
        }
        let (frames, interval): (&[&str], _) = match status {
            ProgramStatus::Working => (&WORKING_TITLES, TITLE_SPINNER_INTERVAL),
            ProgramStatus::Approval | ProgramStatus::Choice => {
                (&ATTENTION_TITLES, TITLE_ATTENTION_INTERVAL)
            }
            ProgramStatus::Idle => (&["i"], Duration::ZERO),
            ProgramStatus::Done => (&["✓ i"], Duration::ZERO),
            ProgramStatus::Failed => (&["✕ i"], Duration::ZERO),
        };
        let title = if animate
            && !self.static_only
            && !self.stop_animation
            && !self.hide_status
            && frames.len() > 1
        {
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
    local_shell: Option<local_shell::Job>,
    media: Option<media::Capture>,
    search: Option<mpsc::Receiver<search::Results>>,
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
    notes: notebook::Notebook,
    utf8: [Vec<u8>; 2],
    markdown: bool,
    emoji: bool,
    panel: Option<String>,
    theme_probed: bool,
    unfocused: bool,
    markdown_fence: Option<String>,
    markdown_code: Option<String>,
    markdown_line: Vec<u8>,
    markdown_table: Vec<String>,
    markdown_style: markdown::Style,
    tail: String,
    drawn: View,
    dock: Option<Dock>,
    history: Option<History>,
    inline_saved: Option<Box<Archive>>,
    inline_changes: Option<(String, ToolLog)>,
    inline_changes_hit: Option<(usize, std::ops::RangeInclusive<usize>)>,
    size: (usize, usize),
    task_status: Option<String>,
    task_finished: bool,
    timings: Option<Vec<String>>,
    footer: Option<Vec<(crate::statusline::Bottom, String)>>,
    footer_hits: FooterHits,
    menu_hits: Option<(std::ops::Range<usize>, usize)>,
    picker: Option<ChoicePicker>,
    pub(super) local_question: bool,
    pub(super) pending_question: bool,
    session: Option<std::path::PathBuf>,
    goal_hit: Option<(usize, std::ops::RangeInclusive<usize>)>,
    back_to_bottom_row: Option<(usize, std::ops::RangeInclusive<usize>)>,
    terminal_progress: bool,
    last_progress_tick: Option<Instant>,
    program_status: ProgramStatus,
    program_title: ProgramTitle,
    alerts: notifications::Alerts,
    images: Vec<(String, Vec<u8>)>,
    tools: ToolPanel,
    turn_changes: crate::console_tools::TurnChanges,
    saved_tools: Option<(usize, ToolPanel)>,
    live_tool_group: Option<usize>,
    live_changes_group: Option<usize>,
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
    CopyShell(usize),
    Group,
    Item(usize),
    File(usize, usize),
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
    manual: bool,
    auto_shell: Option<usize>,
    folds: usize,
    copy_status: Option<(usize, bool)>,
    press: Option<(usize, usize)>,
    pressed_link: Option<Arc<str>>,
    search_rows: Vec<(usize, usize, Arc<str>)>,
    selection: Option<render::Selection>,
    log: ToolLog,
    previous_turn: usize,
    current_step: u64,
    open: bool,
    archived: bool,
    selected: Option<usize>,
    selected_file: Option<(usize, usize)>,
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
    #[default]
    Auto,
    Interactive,
    Selection,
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

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum PickerKind {
    Goal,
    Improve,
    Preview,
    Approval,
    Search,
    Config,
    Inspect,
    Usage,
    Session,
    Memory,
    Connection,
    Tool,
    Question,
    AsyncQuestion(uuid::Uuid),
}
impl PickerKind {
    fn hint(self) -> &'static str {
        let labels = &*crate::labels::PICKER;
        match self {
            Self::Preview => &crate::labels::PROMPT["hint"],
            Self::Improve => &crate::labels::PROMPT["scope"],
            Self::Session => &labels.session,
            Self::Question | Self::AsyncQuestion(_) => &labels.question,
            Self::Inspect | Self::Usage => &labels.inspect,
            Self::Search => &labels.search,
            Self::Config => crate::labels::UI
                .config
                .get("hint")
                .map(String::as_str)
                .unwrap_or("←/→ scope | ↑/↓ select | Enter apply | Esc back / close"),
            Self::Goal | Self::Approval | Self::Memory | Self::Connection | Self::Tool => {
                &labels.confirm
            }
        }
    }
}
struct ChoicePicker {
    page_bar: Option<String>,
    heading: Option<String>,
    protect_draft: bool,
    kind: PickerKind,
    options: Vec<(String, String)>,
    selected: usize,
    saved_editor: Option<Editor>,
}

impl ChoicePicker {
    fn page_action(&self, right: bool) -> Option<Input> {
        let marker = if right { ">" } else { "<" };
        self.options
            .iter()
            .find(|(label, _)| label == marker)
            .map(|(_, value)| Input::Picked(self.kind, value.clone()))
    }
    fn page_click(&self, column: usize) -> Option<Input> {
        use unicode_width::UnicodeWidthStr;
        let left = 5; // two-column menu prefix plus two spaces
        let divider = left + 3 + UnicodeWidthStr::width(crate::labels::DIFF[0].as_str());
        let end = divider + 3 + UnicodeWidthStr::width(crate::labels::DIFF[1].as_str());
        if (left..divider - 1).contains(&column) {
            self.page_action(false)
        } else if (divider + 2..=end).contains(&column) {
            self.page_action(true)
        } else {
            None
        }
    }

    fn hint(&self) -> &str {
        if self.saved_editor.is_some() {
            &crate::labels::PICKER.submit
        } else {
            self.heading.as_deref().unwrap_or_else(|| self.kind.hint())
        }
    }

    fn begin_reply(&mut self, editor: &mut Editor) -> bool {
        if matches!(
            self.kind,
            PickerKind::Question | PickerKind::AsyncQuestion(_)
        ) && self.options[self.selected].1.is_empty()
        {
            self.saved_editor = Some(std::mem::take(editor));
        }
        self.saved_editor.is_some()
    }
}

fn transient_command(line: &str) -> bool {
    let words: Vec<_> = line.split_whitespace().collect();
    if matches!(words.as_slice(), ["/rewind"] | ["/rewind", "list"])
        || matches!(words.as_slice(), ["/rewind", id] if *id != "apply")
    {
        return true;
    }
    matches!(
        words.as_slice(),
        ["/config"]
            | ["/events", ..]
            | ["/queue"]
            | ["/recover"]
            | ["/questions"]
            | ["/reply", ..]
            | ["/skip", ..]
            | ["/help"]
            | ["/meter"]
            | ["/cache"]
            | ["/usage"]
            | ["/context"]
            | ["/context", "show"]
            | ["/task"]
            | ["/task", "show"]
            | ["/goal"]
            | ["/goal", "status"]
            | ["/jobs"]
            | ["/agent"]
            | ["/agents", ..]
            | ["/fleet"]
            | ["/fleet", _]
            | ["/tools", ..]
            | ["/approval"]
            | ["/approval", "status"]
            | ["/raw", ..]
            | ["/history", ..]
            | ["/outputs", ..]
            | ["/skills", ..]
    )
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
pub(super) const SHELL_STYLE: &str = "\x1b[0;36m";
// Color after wrapping, so escape sequences never enter hit tests or copies.
pub(super) fn shell_row(label: &str) -> String {
    let mut result = String::new();
    let mut quote = None;
    let mut escaped = false;
    let mut previous = "";
    for c in label.chars() {
        let style = if escaped {
            escaped = false;
            previous
        } else if c == '\\' && quote != Some('\'') {
            escaped = true;
            SHELL_STYLE
        } else if quote.is_some() {
            if quote == Some(c) {
                quote = None;
            }
            "\x1b[32m"
        } else if matches!(c, '\'' | '"') {
            quote = Some(c);
            "\x1b[32m"
        } else if matches!(c, '|' | '&' | ';' | '<' | '>') {
            "\x1b[33m"
        } else {
            SHELL_STYLE
        };
        if style != previous {
            result.push_str(style);
            previous = style;
        }
        result.push(c);
    }
    result.push_str(RESET);
    result
}
fn paint_row(writer: &mut impl Write, label: &str, style: &str, fill: bool) -> io::Result<()> {
    if style == SHELL_STYLE {
        return write!(writer, "{}", shell_row(label));
    }
    if style.is_empty() {
        return write!(writer, "{label}");
    }
    let fill = if fill { "\x1b[K" } else { "" };
    write!(writer, "{style}{label}{fill}{RESET}")
}

impl Ui {
    pub fn new(screen: crate::statusline::ScreenMode) -> io::Result<Self> {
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
                _ => match screen {
                    crate::statusline::ScreenMode::Fullscreen => true,
                    crate::statusline::ScreenMode::Inline => false,
                    crate::statusline::ScreenMode::Auto => {
                        std::env::var_os("ZELLIJ").is_none()
                            && !matches!(
                                std::env::var("TERM").as_deref(),
                                Ok("unknown" | "cons25" | "vt100" | "vt52")
                            )
                    }
                },
            };
        let (sender, output) = mpsc::sync_channel(128);
        let (tx, input) = mpsc::sync_channel(64);
        let mut ui = Self {
            local_shell: None,
            search: None,
            media: None,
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
            notes: Default::default(),
            utf8: [Vec::new(), Vec::new()],
            markdown: std::env::var_os("NO_COLOR").is_none()
                && std::env::var("TERM").as_deref() != Ok("dumb"),
            emoji: true,
            panel: None,
            theme_probed: false,
            unfocused: false,
            markdown_fence: None,
            markdown_code: None,
            markdown_line: Vec::new(),
            markdown_table: Vec::new(),
            markdown_style: markdown::Style { color: true },
            tail: String::new(),
            drawn: View::default(),
            dock: None,
            history: fixed.then(|| History::new(editor_size().0)),
            inline_saved: None,
            inline_changes: None,
            inline_changes_hit: None,
            size: editor_size(),
            task_status: None,
            task_finished: false,
            timings: None,
            footer: None,
            footer_hits: Default::default(),
            menu_hits: None,
            picker: None,
            local_question: false,
            pending_question: false,
            session: None,
            goal_hit: None,
            back_to_bottom_row: None,
            terminal_progress: false,
            last_progress_tick: None,
            program_status: ProgramStatus::Idle,
            alerts: Default::default(),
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
            turn_changes: Default::default(),
            saved_tools: None,
            live_tool_group: None,
            live_changes_group: None,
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
                ui.theme_probed = true;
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

    pub fn can_sync_history(&self) -> bool {
        self.upgrade_idle()
            && self.panel.is_none()
            && self.tools.selection.is_none()
            && !self
                .history
                .as_ref()
                .is_some_and(|history| history.is_scrolled())
    }

    pub fn upgrade_idle(&self) -> bool {
        self.is_interactive()
            && !self.notes.open
            && !self.closed
            && !self.unfocused
            && self.editor.text.is_empty()
            && self.images.is_empty()
            && self.local_shell.is_none()
            && self.picker.is_none()
            && self.pending.is_empty()
            && self.deferred_keys.is_empty()
            && self.search.is_none()
    }
    pub fn is_interactive(&self) -> bool {
        self.mode.is_some()
    }
    pub fn unfocused(&self) -> bool {
        self.unfocused
    }
    pub fn set_workspace(&mut self, root: &std::path::Path, cache: &std::path::Path) {
        self.editor.usage = crate::command_catalog::Usage::load(cache);
        self.editor.workspace = Some(root.to_owned());
    }

    pub fn restore_transcript(
        &mut self,
        session: &std::path::Path,
        workspace: &std::path::Path,
    ) -> io::Result<()> {
        if !self.is_interactive() {
            return Ok(());
        }
        self.inline_saved = None;
        match super::console_sessions::saved_dialogue(session, workspace) {
            Ok(mut saved) => {
                let origin = saved.origin.take();
                let inputs = std::mem::take(&mut saved.inputs);
                self.editor.restore_inputs(inputs);
                if let Some(history) = &mut self.history {
                    history.restore_saved(saved, self.markdown);
                    self.draw()?;
                } else if !saved.pages.is_empty() {
                    self.inline_saved = Some(Box::new(Archive::inline(saved, self.markdown)));
                    self.show_inline_page()?;
                }
                if let Some(origin) = origin {
                    self.note(&origin)?;
                }
            }
            Err(error) => {
                if let Some(history) = &mut self.history {
                    history.restore(Vec::new(), Vec::new(), self.markdown);
                }
                self.editor.restore_inputs(None);
                self.note(&format!("[saved transcript unavailable: {error:#}]"))?;
            }
        }
        Ok(())
    }
    fn show_inline_page(&mut self) -> io::Result<()> {
        if let Some(archive) = &mut self.inline_saved {
            match archive.inline_page(self.size.0, self.panel.as_deref()) {
                Some(page) => self.note(&format!(
                    "[saved history · Page Up for earlier turns]\n{page}"
                ))?,
                None => self.note("[start of saved history]")?,
            }
        }
        Ok(())
    }
    pub fn task_status(
        &mut self,
        status: Option<String>,
        timings: Option<Vec<String>>,
        animate: bool,
    ) -> io::Result<()> {
        let progress = status.is_some() && animate;
        let redraw = self.task_status != status || (!self.unfocused && self.timings != timings);
        if redraw {
            self.clear()?;
        }
        self.task_status = status;
        self.timings = timings;
        if self.terminal_progress != progress
            || (progress
                && !self.unfocused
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
    pub fn footer(&mut self, value: Vec<(crate::statusline::Bottom, String)>) -> io::Result<()> {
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
    fn echo_submission(
        &mut self,
        visible: &str,
        pasted: Option<&str>,
        ids: &[String],
    ) -> io::Result<()> {
        self.finish_tail()?;
        if self.task_finished
            && (!crate::console_editor::slash_command(visible.trim_start())
                || visible.split_whitespace().next() == Some("/reflect"))
        {
            self.archive_turn_end()?;
            self.reset_tool_view();
        }
        let body = pasted.unwrap_or(visible);
        if !ids.is_empty()
            && body.starts_with('{')
            && body.contains("\"question_id\"")
            && let Some(session) = self.session.as_deref()
            && let Some(workspace) = self.editor.workspace.as_deref()
            && let Ok(index) =
                i_session::session_log::index::Index::shared(session, Some(workspace))
            && let Ok(Some(label)) =
                i_session::dialogue::reviewed_reply(&index, index.len(), body, ids)
        {
            return self.text(&format!("{label}\n"));
        }
        let visible = match pasted {
            Some(body) if body.chars().count() <= 200 && body.split('\n').count() <= 6 => body,
            Some(body) if self.history.is_some() => {
                if self.markdown {
                    self.text("\n")?;
                }
                if let Some(history) = &mut self.history {
                    history.push_paste(visible, body, self.markdown);
                }
                if self.markdown {
                    self.text("\n")?;
                }
                return Ok(());
            }
            _ => visible,
        };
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
    pub fn paste_image(
        &mut self,
        read: impl FnOnce() -> anyhow::Result<Vec<u8>>,
    ) -> anyhow::Result<()> {
        // Flush the transient status before accessing the clipboard or decoding pixels.
        self.clear()?;
        let previous = self
            .task_status
            .replace(crate::labels::UI.image_paste.clone());
        let result = self
            .draw()
            .map_err(anyhow::Error::from)
            .and_then(|_| read());
        self.task_status = previous;
        self.clear()?;
        let staged = result.and_then(|bytes| self.stage_image(bytes).map_err(Into::into));
        if staged.is_err() {
            self.draw()?;
        }
        staged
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
            return Err(io::Error::other(crate::labels::INPUT_LIMIT.as_str()));
        }
        self.clear()?;
        self.images.push((token, bytes));
        self.draw()
    }

    pub fn bind_review(&mut self, ids: &[String]) {
        self.editor.review_ids.extend_from_slice(ids);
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
        let inserted = if images.is_empty() && visible.len() > 64 * 1024 {
            editor.paste(&visible)
        } else {
            editor.insert(&visible)
        };
        if !inserted {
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
                let _ = io::stderr().write_all(b"\x1b[?1006l\x1b[?1002l\x1b[?1000l");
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
pub(crate) mod tests;

#[cfg(all(test, unix))]
mod interaction_tests;

#[cfg(all(test, unix))]
fn isolated_screen(check: impl FnOnce(&mut Ui) -> anyhow::Result<()>) -> anyhow::Result<()> {
    crate::console::flow_tests::isolated(
        None,
        || {
            let mut ui = Ui::new(crate::statusline::ScreenMode::Fullscreen)?;
            assert!(ui.is_interactive() && ui.history.is_some() && ui.dock.is_some());
            ui.markdown = true;
            check(&mut ui)
        },
        |_| {},
    )
}

#[test]
fn isolated_ui_image_limits_never_partially_replace_a_reviewed_draft() -> io::Result<()> {
    use crate::console_editor::LIMIT;
    const MAX: usize = 8 * 1024 * 1024;
    let png = |size| {
        let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
        bytes.resize(size, 0);
        bytes
    };
    for (existing, size, added) in [(0, 8, 7), (0, 8, MAX + 1), (8, 8, 8), (2, MAX, 8)] {
        let mut ui = tests::decoder();
        ui.editor.replace_draft("original");
        for _ in 0..existing {
            ui.stage_image(png(size))?;
        }
        ui.bind_review(&["original-id".into()]);
        let before = ui.draft_text();
        assert!(ui.stage_image(png(added)).is_err());
        assert!(!ui.restore_draft("unsent", vec![png(added)], &[])?);
        assert_eq!(ui.draft_text(), before);
        assert_eq!(ui.images.len(), existing);
        assert_eq!(ui.editor.review_ids, ["original-id"]);
    }
    for remaining in [0, 2, 3] {
        let mut ui = tests::decoder();
        let before = "x".repeat(LIMIT - remaining);
        ui.editor.replace_draft(&before);
        assert!(!ui.restore_draft("x", vec![png(8)], &[])?);
        assert!(ui.stage_image(png(8)).is_err());
        assert_eq!(ui.editor.text, before);
        assert!(ui.images.is_empty());
    }
    Ok(())
}

#[test]
fn isolated_ui_restored_images_do_not_claim_literal_tokens_or_acknowledge_old_text()
-> io::Result<()> {
    let mut ui = tests::decoder();
    ui.history = Some(History::new(80));
    ui.editor.replace_draft("[Image #1]");
    ui.bind_review(&["old".into()]);
    let png = b"\x89PNG\r\n\x1a\n".to_vec();
    assert!(ui.restore_draft("[Image #2]", vec![png.clone()], &[])?);
    assert_eq!(ui.draft_text(), "[Image #1]\n\n[Image #2]\n[Image #3]");
    ui.deferred_keys.push(Key::Enter);
    let Some(Input::Attachments {
        line,
        images,
        markers,
    }) = ui.next(Duration::ZERO)?
    else {
        panic!("expected an attachment, not a reviewed text submission");
    };
    assert_eq!(line, "[Image #1]\n\n[Image #2]\n");
    assert_eq!(images, [png]);
    assert_eq!(
        markers,
        [Marker {
            offset: line.len(),
            number: 3
        }]
    );
    assert!(ui.images.is_empty() && ui.editor.review_ids.is_empty());
    Ok(())
}

#[test]
fn isolated_ui_shell_colors_leave_quoted_and_escaped_operators_literal() -> io::Result<()> {
    for (line, operators) in [
        ("echo 'a\\|b' && echo \"a\\\";b\"", 1),
        ("a\\|b > out; c | d", 3),
        ("echo 'unfinished |", 0),
    ] {
        let mut bytes = Vec::new();
        paint_row(&mut bytes, line, SHELL_STYLE, true)?;
        let colored = std::str::from_utf8(&bytes).unwrap();
        assert_eq!(plain(colored), line);
        assert_eq!(colored.matches("\x1b[33m").count(), operators, "{line}");
        assert!(colored.ends_with(RESET));
    }
    Ok(())
}
