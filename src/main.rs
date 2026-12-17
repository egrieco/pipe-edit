use std::io::{self, IsTerminal, Read, Write};
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use arboard::Clipboard;
use clap::Parser;
use crossterm::{
    event::{
        self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEvent, KeyModifiers,
        MouseButton, MouseEvent, MouseEventKind,
    },
    execute,
    terminal::{EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode},
};
use ratatui::{
    Frame, Terminal,
    backend::CrosstermBackend,
    layout::{Constraint, Direction, Layout, Rect},
    style::{Color, Modifier, Style},
    widgets::{Block, Borders, Clear, Paragraph},
};
use signal_hook::consts::signal::{SIGINT, SIGTERM};
use tui_textarea::TextArea;

// Include build-time information
mod built_info {
    include!(concat!(env!("OUT_DIR"), "/built.rs"));
}

fn get_version_string() -> String {
    let version = built_info::PKG_VERSION;

    let git_info = match (built_info::GIT_COMMIT_HASH_SHORT, built_info::GIT_DIRTY) {
        (Some(commit), Some(dirty)) => {
            let dirty_str = if dirty { "-dirty" } else { "" };
            format!(" (git: {}{})", commit, dirty_str)
        }
        (Some(commit), None) => format!(" (git: {})", commit),
        _ => String::new(),
    };

    format!("{}{}", version, git_info)
}

#[derive(Parser, Debug)]
#[command(
    name = "pipe-edit",
    about = "A TUI editor for manually modifying data piped from stdin or the clipboard.",
    version = None, // Disable default version, we'll handle it ourselves
    after_help = "\nEXIT CODES:\n  0  Success — output was written to stdout/clipboard (also used for the quiet exit when the downstream reader closes the pipe early, e.g. `pipe-edit | head`).\n  1  Abort or runtime failure (e.g. the user aborted, or no clipboard/compositor is available).\n  2  Usage error — invalid command-line arguments.\n"
)]
struct Args {
    /// Output to clipboard instead of stdout
    #[arg(short, long)]
    clipboard: bool,

    /// Join all lines into a single line, squeezing whitespace
    #[arg(short, long)]
    single_line: bool,

    /// Print version information
    #[arg(short = 'V', long = "version")]
    version: bool,

    /// Ignore stdin/clipboard and start with empty editor for user input.
    /// Optionally provide a custom header to display.
    #[arg(short, long, value_name = "HEADER")]
    question: Option<Option<String>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DialogOption {
    Cancel,
    Abort,
    PipeOut,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Match {
    row: usize,
    col_start: usize,
    col_end: usize,
}

#[derive(Debug, Clone)]
struct SearchState {
    active: bool,
    query: String,
    matches: Vec<Match>,
    current_match_index: Option<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MultiCursorDirection {
    Up,
    Down,
}

/// A single cursor in multi-cursor mode, optionally carrying its own selection.
///
/// `pos` is the active end of the selection (where the cursor sits); `start`
/// is the anchor. `None` means a plain cursor without a selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CursorSelection {
    /// Active end of the selection (also the cursor position).
    pos: (usize, usize),
    /// Selection anchor; `None` for a plain cursor.
    start: Option<(usize, usize)>,
}

impl CursorSelection {
    fn plain(row: usize, col: usize) -> Self {
        Self {
            pos: (row, col),
            start: None,
        }
    }

    fn selected(anchor: (usize, usize), pos: (usize, usize)) -> Self {
        Self {
            pos,
            start: Some(anchor),
        }
    }

    /// The normalized (start, end) of the selection, if any.
    fn range(&self) -> Option<((usize, usize), (usize, usize))> {
        let anchor = self.start?;
        Some(if anchor <= self.pos {
            (anchor, self.pos)
        } else {
            (self.pos, anchor)
        })
    }
}

#[derive(Debug, Clone)]
struct MultiCursorState {
    active: bool,
    /// Additional cursors (with optional selections) - the primary cursor
    /// (and its selection) is held by the `TextArea` itself.
    extra_cursors: Vec<CursorSelection>,
    /// Direction we entered multi-cursor mode (for determining which cursor to keep on exit)
    entry_direction: Option<MultiCursorDirection>,
    /// The original row when we started multi-cursor mode
    original_row: usize,
}

impl MultiCursorState {
    fn new() -> Self {
        Self {
            active: false,
            extra_cursors: Vec::new(),
            entry_direction: None,
            original_row: 0,
        }
    }
}

/// The kind of edit applied to every cursor/selection in multi-cursor mode.
#[derive(Debug, Clone, Copy)]
enum MultiEditOp {
    Insert(char),
    DeleteBackward,
    DeleteForward,
}

/// In-progress `Alt+Click` / `Alt+drag` gesture.
///
/// A press anchors a selection at the click point. If the pointer moves before
/// release, the gesture commits a selection on mouse up; otherwise it is a
/// plain `Alt+Click` that adds an arbitrary cursor (see `handle_mouse_event`).
struct AltDrag {
    /// Buffer position where the gesture was pressed.
    anchor: (usize, usize),
    /// Primary cursor position before the gesture (restored for a plain click).
    original_primary: (usize, usize),
    /// Whether any drag motion happened between press and release.
    moved: bool,
}

impl SearchState {
    fn new() -> Self {
        Self {
            active: false,
            query: String::new(),
            matches: Vec::new(),
            current_match_index: None,
        }
    }

    fn find_matches(&mut self, lines: &[String]) {
        self.matches.clear();
        self.current_match_index = None;

        if self.query.is_empty() {
            return;
        }

        for (row, line) in lines.iter().enumerate() {
            let mut start = 0;
            while let Some(pos) = line[start..].find(&self.query) {
                let col_start = start + pos;
                let col_end = col_start + self.query.len();
                self.matches.push(Match {
                    row,
                    col_start,
                    col_end,
                });
                start = col_start + 1;
            }
        }

        if !self.matches.is_empty() {
            self.current_match_index = Some(0);
        }
    }

    fn next_match(&mut self) {
        if self.matches.is_empty() {
            return;
        }
        self.current_match_index = Some(match self.current_match_index {
            Some(idx) => (idx + 1) % self.matches.len(),
            None => 0,
        });
    }

    fn prev_match(&mut self) {
        if self.matches.is_empty() {
            return;
        }
        self.current_match_index = Some(match self.current_match_index {
            Some(idx) => {
                if idx == 0 {
                    self.matches.len() - 1
                } else {
                    idx - 1
                }
            }
            None => self.matches.len() - 1,
        });
    }

    fn current_match(&self) -> Option<&Match> {
        self.current_match_index
            .and_then(|idx| self.matches.get(idx))
    }
}

/// Number of decimal digits in `n` (the same as tui-textarea's internal
/// `num_digits`, but returning `usize`). Used to compute the line-number gutter
/// width. `n` is always >= 1 (a `TextArea` always holds at least one line).
fn digit_count(n: usize) -> usize {
    n.to_string().len()
}

/// Width in cells of the line-number gutter, matching tui-textarea's rendering:
/// one cell per digit of the line count, plus a two-cell margin.
fn line_number_gutter_width(line_count: usize) -> usize {
    digit_count(line_count) + 2
}

/// Mirror of tui-textarea's `next_scroll_top` (see `widget.rs`): given the
/// previous scroll offset and the cursor position, compute the scroll offset
/// that keeps the cursor inside the visible `len` rows.
fn next_scroll_top(prev_top: u16, cursor: u16, len: u16) -> u16 {
    if cursor < prev_top {
        cursor
    } else if prev_top.saturating_add(len) <= cursor {
        cursor.saturating_add(1).saturating_sub(len)
    } else {
        prev_top
    }
}

/// Map a screen coordinate (as reported by crossterm mouse events) to a buffer
/// (row, col) position, given the last-rendered content rect, the viewport
/// scroll offset, the line-number gutter width, and the line count.
///
/// Returns `None` when the point is outside the content rect (e.g. on the
/// border or the status bar). Rows are clamped to the last line; columns may
/// exceed a line's length and are clamped later by `CursorMove::Jump`.
fn screen_to_buffer(
    screen_col: u16,
    screen_row: u16,
    content: Rect,
    scroll_top: (u16, u16),
    gutter_width: usize,
    line_count: usize,
) -> Option<(usize, usize)> {
    if !(content.x..content.x.saturating_add(content.width)).contains(&screen_col) {
        return None;
    }
    if !(content.y..content.y.saturating_add(content.height)).contains(&screen_row) {
        return None;
    }

    // The gutter is rendered as a prefix of each text row, so the on-screen
    // column maps into a "stream" column (gutter included) that we convert back
    // to a buffer column by subtracting the gutter width. This stays correct
    // even when the view is scrolled horizontally.
    let stream_col = i64::from(screen_col) - i64::from(content.x) + i64::from(scroll_top.1);
    let col = (stream_col - gutter_width as i64).max(0) as usize;

    let row = i64::from(screen_row) - i64::from(content.y) + i64::from(scroll_top.0);
    let row = row.max(0) as usize;
    Some((row.min(line_count.saturating_sub(1)), col))
}

/// Flat character offset (in bytes, matching `String::len`) of `(row, col)` in
/// a line buffer, counting each newline as one byte.
fn offset_of(lines: &[String], row: usize, col: usize) -> usize {
    lines[..row.min(lines.len())]
        .iter()
        .map(|line| line.len() + 1)
        .sum::<usize>()
        + col
}

/// Inverse of [`offset_of`]: map a flat offset back to `(row, col)`, clamping
/// to the end of the buffer.
fn offset_to_pos(lines: &[String], mut off: usize) -> (usize, usize) {
    for (row, line) in lines.iter().enumerate() {
        if off <= line.len() {
            return (row, off);
        }
        off -= line.len() + 1;
    }
    let last = lines.len().saturating_sub(1);
    let col = lines.get(last).map(|line| line.len()).unwrap_or(0);
    (last, col)
}

fn get_help_lines() -> Vec<&'static str> {
    vec![
        "",
        "  KEYBOARD SHORTCUTS",
        "  ──────────────────────────────────────────",
        "",
        "  Exit & Output:",
        "    Alt+Enter, Ctrl+Enter, Shift+Enter, Ctrl+D",
        "",
        "  Exit without Output:",
        "    Ctrl+C, Ctrl+Q, Ctrl+W",
        "",
        "  Navigation & Editing:",
        "    Ctrl+U          Delete to start of line",
        "    Ctrl+K          Delete to end of line",
        "    Ctrl+J          Join current line with next",
        "    Alt+Up          Move line up",
        "    Alt+Down        Move line down",
        "    Ctrl+Backspace  Delete word left",
        "    Ctrl+Delete     Delete word right",
        "    Ctrl+Alt+U, Alt+<        Delete to start of buffer",
        "    Ctrl+Alt+K, Alt+>        Delete to end of buffer",
        "",
        "  Undo/Redo:",
        "    Alt+U           Undo",
        "    Ctrl+R          Redo",
        "",
        "  Search:",
        "    Ctrl+F          Open search / Next match",
        "    Ctrl+G          Previous match",
        "",
        "  Multi-cursor:",
        "    Alt+Shift+Up    Add cursor above",
        "    Alt+Shift+Down  Add cursor below",
        "    Alt+Click       Add cursor at click position",
        "    Esc             Exit multi-cursor mode",
        "",
        "  Mouse:",
        "    Left click      Place cursor; drag to select",
        "    Alt+Click       Add another cursor (multi-cursor)",
        "    Alt+drag        Add a noncontiguous selection (typing/deleting affects all)",
        "",
        "  View:",
        "    Alt+N           Toggle line numbers",
        "",
        "  Other:",
        "    Esc             Open exit menu",
        "    Ctrl+H          Show this help",
        "",
    ]
}

struct App<'a> {
    textarea: TextArea<'a>,
    show_dialog: bool,
    show_help: bool,
    help_scroll: usize,
    selected_option: DialogOption,
    should_exit: bool,
    exit_with_output: bool,
    single_line_mode: bool,
    search: SearchState,
    multi_cursor: MultiCursorState,
    /// Whether the line-number gutter is shown (mirrored onto `textarea`).
    show_line_numbers: bool,
    /// True while the left mouse button is held for drag-selection.
    mouse_dragging: bool,
    /// In-progress `Alt+Click` / `Alt+drag` gesture (see `handle_mouse_event`).
    alt_drag: Option<AltDrag>,
    /// (top_row, top_col) scroll offset of the textarea viewport. tui-textarea
    /// does not expose its scroll position, so we mirror it after every render
    /// using the same functions the widget's `render` uses (see
    /// `refresh_scroll` and `design/mouse-and-line-numbers.md`).
    scroll_top: (u16, u16),
    /// Inner content rect of the textarea widget (inside its border) as last
    /// rendered, used to map mouse coordinates to buffer coordinates.
    content_rect: Rect,
}

impl<'a> App<'a> {
    fn new(initial_content: String, single_line_mode: bool, header: Option<String>) -> Self {
        let lines: Vec<String> = initial_content.lines().map(String::from).collect();
        let mut textarea = TextArea::new(lines);
        let title = header.unwrap_or_else(|| "Editor".to_string());
        textarea.set_block(Block::default().borders(Borders::ALL).title(title));

        Self {
            textarea,
            show_dialog: false,
            show_help: false,
            help_scroll: 0,
            selected_option: DialogOption::Cancel,
            should_exit: false,
            exit_with_output: false,
            single_line_mode,
            search: SearchState::new(),
            multi_cursor: MultiCursorState::new(),
            show_line_numbers: false,
            mouse_dragging: false,
            alt_drag: None,
            scroll_top: (0, 0),
            content_rect: Rect::default(),
        }
    }

    fn get_content(&self) -> String {
        let content = self.textarea.lines().join("\n");

        if self.single_line_mode {
            // Join all lines and squeeze whitespace runs into single spaces
            let single_line: String = content.split_whitespace().collect::<Vec<&str>>().join(" ");
            single_line
        } else {
            content
        }
    }

    fn update_search_matches(&mut self) {
        let lines: Vec<String> = self
            .textarea
            .lines()
            .iter()
            .map(|s| s.to_string())
            .collect();
        self.search.find_matches(&lines);
        self.update_search_highlighting();
    }

    fn update_search_highlighting(&mut self) {
        // Clear any existing search style
        let _ = self.textarea.set_search_pattern("");

        if !self.search.query.is_empty() {
            // Use regex escaping for the search pattern
            let escaped = regex::escape(&self.search.query);
            let _ = self.textarea.set_search_pattern(&escaped);
            self.textarea.set_search_style(
                Style::default()
                    .bg(Color::Yellow)
                    .fg(Color::Black)
                    .add_modifier(Modifier::BOLD),
            );
        }
    }

    fn jump_to_current_match(&mut self) {
        if let Some(m) = self.search.current_match().cloned() {
            // Move cursor to the match position
            let row = m.row;
            let col = m.col_start;

            // Move to the beginning first
            self.textarea.move_cursor(tui_textarea::CursorMove::Top);
            self.textarea.move_cursor(tui_textarea::CursorMove::Head);

            // Move down to the correct row
            for _ in 0..row {
                self.textarea.move_cursor(tui_textarea::CursorMove::Down);
            }

            // Move to the correct column
            for _ in 0..col {
                self.textarea.move_cursor(tui_textarea::CursorMove::Forward);
            }
        }
    }

    fn handle_key_event(&mut self, key: KeyEvent) {
        if self.show_dialog {
            self.handle_dialog_key_event(key);
        } else if self.show_help {
            self.handle_help_key_event(key);
        } else if self.search.active {
            self.handle_search_key_event(key);
        } else if self.multi_cursor.active {
            self.handle_multi_cursor_key_event(key);
        } else {
            self.handle_editor_key_event(key);
        }
    }

    /// Toggle the line-number gutter (bound to `Alt+N`).
    fn toggle_line_numbers(&mut self) {
        self.show_line_numbers = !self.show_line_numbers;
        if self.show_line_numbers {
            self.textarea
                .set_line_number_style(Style::default().fg(Color::DarkGray));
        } else {
            self.textarea.remove_line_number();
        }
    }

    /// Mirror of tui-textarea's `scroll_top_col` (`scroll.rs`): compute the
    /// horizontal scroll offset that keeps the cursor column visible, adjusting
    /// for the line-number gutter when it is shown.
    fn next_scroll_top_col(&self, prev_top: u16, cursor: u16, width: u16) -> u16 {
        let mut c = cursor;
        if self.show_line_numbers {
            let lnum = line_number_gutter_width(self.textarea.lines().len()) as u16;
            if c <= lnum {
                c = c.saturating_mul(2);
            } else {
                c = c.saturating_add(lnum);
            }
        }
        next_scroll_top(prev_top, c, width)
    }

    /// Recompute the mirrored viewport scroll offset after a render, using the
    /// same inputs the textarea widget uses (previous scroll, cursor, and inner
    /// content size). Called at the end of `ui` so the mirror always matches
    /// what is on screen.
    fn refresh_scroll(&mut self, content_height: u16, content_width: u16) {
        let height = content_height.max(1);
        let width = content_width.max(1);
        let (row, col) = self.textarea.cursor();
        let (prev_row, prev_col) = self.scroll_top;
        let top_row = next_scroll_top(prev_row, row as u16, height);
        let top_col = self.next_scroll_top_col(prev_col, col as u16, width);
        self.scroll_top = (top_row, top_col);
    }

    /// Move the primary cursor to `(row, col)` without dragging a selection.
    fn jump_to(&mut self, row: usize, col: usize) {
        self.textarea.cancel_selection();
        self.textarea
            .move_cursor(tui_textarea::CursorMove::Jump(row as u16, col as u16));
    }

    /// Add an arbitrary cursor at `(row, col)` (bound to `Alt+Click`), entering
    /// multi-cursor mode if needed. No-op if the position already hosts a cursor.
    fn add_cursor_at(&mut self, row: usize, col: usize) {
        let line_count = self.textarea.lines().len();
        if row >= line_count {
            return;
        }
        let col = col.min(self.textarea.lines()[row].len());

        let primary = self.textarea.cursor();
        if primary == (row, col)
            || self
                .multi_cursor
                .extra_cursors
                .iter()
                .any(|c| c.pos == (row, col))
        {
            return;
        }

        if !self.multi_cursor.active {
            self.multi_cursor.active = true;
            self.multi_cursor.entry_direction = None;
            self.multi_cursor.original_row = primary.0;
            self.multi_cursor.extra_cursors.clear();
        }

        self.multi_cursor
            .extra_cursors
            .push(CursorSelection::plain(row, col));
    }

    /// Add a noncontiguous selection from `anchor` to `active` as a new extra
    /// cursor (the `Alt+drag` path), entering multi-cursor mode if needed.
    fn add_selection_cursor(
        &mut self,
        anchor: (usize, usize),
        active: (usize, usize),
        original_primary_row: usize,
    ) {
        let line_count = self.textarea.lines().len();
        if active.0 >= line_count {
            return;
        }
        let active_col = active.1.min(self.textarea.lines()[active.0].len());
        let active = (active.0, active_col);

        if !self.multi_cursor.active {
            self.multi_cursor.active = true;
            self.multi_cursor.entry_direction = None;
            self.multi_cursor.original_row = original_primary_row;
            self.multi_cursor.extra_cursors.clear();
        }

        self.multi_cursor
            .extra_cursors
            .push(CursorSelection::selected(anchor, active));
    }

    /// Handle a crossterm mouse event. Only the editor and multi-cursor modes
    /// respond; overlay modes (dialog, help, search) ignore the mouse.
    ///
    /// Gestures:
    /// - Left click / drag: the cursor / select (exits multi-cursor mode).
    /// - `Alt+Click`: add an arbitrary cursor (multi-cursor mode).
    /// - `Alt+drag`: add a noncontiguous selection from the click point to the
    ///   release point; typing/deleting then affects every selection.
    fn handle_mouse_event(&mut self, mouse: MouseEvent) {
        if self.show_dialog || self.show_help || self.search.active {
            return;
        }

        let MouseEvent {
            kind,
            column,
            row,
            modifiers,
        } = mouse;

        let gutter_width = if self.show_line_numbers {
            line_number_gutter_width(self.textarea.lines().len())
        } else {
            0
        };
        let Some((buf_row, buf_col)) = screen_to_buffer(
            column,
            row,
            self.content_rect,
            self.scroll_top,
            gutter_width,
            self.textarea.lines().len(),
        ) else {
            return;
        };

        match kind {
            MouseEventKind::Down(MouseButton::Left) => {
                // A fresh press abandons any previous Alt-gesture.
                self.alt_drag = None;
                if modifiers.contains(KeyModifiers::ALT) {
                    // Alt+Click / Alt+drag: anchor at the press point and begin
                    // a selection. Nothing is committed yet — a plain release
                    // adds a cursor, while a drag commits a selection on mouse up.
                    self.alt_drag = Some(AltDrag {
                        anchor: (buf_row, buf_col),
                        original_primary: self.textarea.cursor(),
                        moved: false,
                    });
                    self.textarea.cancel_selection();
                    self.textarea.move_cursor(tui_textarea::CursorMove::Jump(
                        buf_row as u16,
                        buf_col as u16,
                    ));
                    self.textarea.start_selection();
                } else {
                    // Plain click: exit multi-cursor mode, place the primary
                    // cursor, and start a drag-selection.
                    self.exit_multi_cursor_mode();
                    self.textarea.cancel_selection();
                    self.textarea.move_cursor(tui_textarea::CursorMove::Jump(
                        buf_row as u16,
                        buf_col as u16,
                    ));
                    self.textarea.start_selection();
                    self.mouse_dragging = true;
                }
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                if let Some(drag) = &mut self.alt_drag {
                    // Alt+drag: extend the live selection to the pointer.
                    drag.moved = true;
                    self.textarea.move_cursor(tui_textarea::CursorMove::Jump(
                        buf_row as u16,
                        buf_col as u16,
                    ));
                } else if self.mouse_dragging {
                    // Plain drag-selection.
                    self.textarea.move_cursor(tui_textarea::CursorMove::Jump(
                        buf_row as u16,
                        buf_col as u16,
                    ));
                }
            }
            MouseEventKind::Up(MouseButton::Left) => {
                self.mouse_dragging = false;
                if let Some(drag) = self.alt_drag.take() {
                    if drag.moved {
                        // Alt+drag: add the preview selection as a new
                        // noncontiguous selection, then restore the primary
                        // cursor to where it was before the gesture.
                        let active = self.textarea.cursor();
                        self.add_selection_cursor(drag.anchor, active, drag.original_primary.0);
                        self.jump_to(drag.original_primary.0, drag.original_primary.1);
                    } else {
                        // Plain Alt+click: restore the primary cursor and add an
                        // arbitrary cursor at the press point.
                        self.jump_to(drag.original_primary.0, drag.original_primary.1);
                        self.add_cursor_at(drag.anchor.0, drag.anchor.1);
                    }
                }
            }
            _ => {}
        }
    }

    fn join_lines(&mut self) {
        let (current_row, _) = self.textarea.cursor();
        let lines = self.textarea.lines();

        // Check if there's a line below to join with
        if current_row + 1 >= lines.len() {
            return;
        }

        let current_line = lines[current_row].to_string();
        let next_line = lines[current_row + 1].to_string();

        // Trim trailing whitespace from current line and leading whitespace from next line
        let current_trimmed = current_line.trim_end();
        let next_trimmed = next_line.trim_start();

        // Join with a single space (or no space if either part is empty)
        let joined = if current_trimmed.is_empty() {
            next_trimmed.to_string()
        } else if next_trimmed.is_empty() {
            current_trimmed.to_string()
        } else {
            format!("{} {}", current_trimmed, next_trimmed)
        };

        // Calculate the new cursor position (at the join point)
        let new_cursor_col = current_trimmed.len();

        // Select from start of current line to end of next line, then replace with joined content
        // First, move to start of current line
        self.textarea.move_cursor(tui_textarea::CursorMove::Head);

        // Start selection
        self.textarea.start_selection();

        // Move to next line
        self.textarea.move_cursor(tui_textarea::CursorMove::Down);

        // Move to end of that line
        self.textarea.move_cursor(tui_textarea::CursorMove::End);

        // Cut the selection (both lines)
        self.textarea.cut();

        // Insert the joined content
        self.textarea.insert_str(&joined);

        // Position cursor at the join point
        self.textarea.move_cursor(tui_textarea::CursorMove::Head);
        for _ in 0..new_cursor_col {
            self.textarea.move_cursor(tui_textarea::CursorMove::Forward);
        }
    }

    fn delete_to_start_of_buffer(&mut self) {
        // Select from current position to beginning of buffer, then delete
        self.textarea.start_selection();
        self.textarea.move_cursor(tui_textarea::CursorMove::Top);
        self.textarea.move_cursor(tui_textarea::CursorMove::Head);
        self.textarea.cut();
    }

    fn delete_to_end_of_buffer(&mut self) {
        // Select from current position to end of buffer, then delete
        self.textarea.start_selection();
        self.textarea.move_cursor(tui_textarea::CursorMove::Bottom);
        self.textarea.move_cursor(tui_textarea::CursorMove::End);
        self.textarea.cut();
    }

    fn move_line_up(&mut self) {
        let (current_row, current_col) = self.textarea.cursor();

        // Can't move up if already at the first line
        if current_row == 0 {
            return;
        }

        let lines = self.textarea.lines();
        let current_line = lines[current_row].to_string();
        let prev_line = lines[current_row - 1].to_string();

        // Move to start of previous line
        self.textarea.move_cursor(tui_textarea::CursorMove::Up);
        self.textarea.move_cursor(tui_textarea::CursorMove::Head);

        // Select both lines (previous and current)
        self.textarea.start_selection();
        self.textarea.move_cursor(tui_textarea::CursorMove::Down);
        self.textarea.move_cursor(tui_textarea::CursorMove::End);

        // Delete both lines
        self.textarea.cut();

        // Insert in swapped order: current line first, then previous line
        self.textarea.insert_str(&current_line);
        self.textarea.insert_newline();
        self.textarea.insert_str(&prev_line);

        // Move cursor back to the moved line (now one row up) at the same column
        self.textarea.move_cursor(tui_textarea::CursorMove::Up);
        self.textarea.move_cursor(tui_textarea::CursorMove::Head);
        let new_col = current_col.min(current_line.len());
        for _ in 0..new_col {
            self.textarea.move_cursor(tui_textarea::CursorMove::Forward);
        }
    }

    fn move_line_down(&mut self) {
        let (current_row, current_col) = self.textarea.cursor();
        let lines = self.textarea.lines();

        // Can't move down if already at the last line
        if current_row + 1 >= lines.len() {
            return;
        }

        let current_line = lines[current_row].to_string();
        let next_line = lines[current_row + 1].to_string();

        // Move to start of current line
        self.textarea.move_cursor(tui_textarea::CursorMove::Head);

        // Select both lines (current and next)
        self.textarea.start_selection();
        self.textarea.move_cursor(tui_textarea::CursorMove::Down);
        self.textarea.move_cursor(tui_textarea::CursorMove::End);

        // Delete both lines
        self.textarea.cut();

        // Insert in swapped order: next line first, then current line
        self.textarea.insert_str(&next_line);
        self.textarea.insert_newline();
        self.textarea.insert_str(&current_line);

        // Cursor is now at end of current line (which is now one row down)
        // Move to the correct column
        self.textarea.move_cursor(tui_textarea::CursorMove::Head);
        let new_col = current_col.min(current_line.len());
        for _ in 0..new_col {
            self.textarea.move_cursor(tui_textarea::CursorMove::Forward);
        }
    }

    fn handle_help_key_event(&mut self, key: KeyEvent) {
        let help_lines = get_help_lines();
        let total_lines = help_lines.len();

        match key.code {
            KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('h') => {
                self.show_help = false;
                self.help_scroll = 0;
            }
            KeyCode::Up | KeyCode::Char('k') => {
                if self.help_scroll > 0 {
                    self.help_scroll -= 1;
                }
            }
            KeyCode::Down | KeyCode::Char('j') => {
                // We'll clamp this in render_help based on visible height
                self.help_scroll = self.help_scroll.saturating_add(1);
            }
            KeyCode::PageUp => {
                self.help_scroll = self.help_scroll.saturating_sub(10);
            }
            KeyCode::PageDown => {
                self.help_scroll = self.help_scroll.saturating_add(10);
            }
            KeyCode::Home => {
                self.help_scroll = 0;
            }
            KeyCode::End => {
                // Set to a large value; render_help will clamp it
                self.help_scroll = total_lines;
            }
            KeyCode::Enter | KeyCode::Char(' ') => {
                self.show_help = false;
                self.help_scroll = 0;
            }
            _ => {}
        }
    }

    fn handle_search_key_event(&mut self, key: KeyEvent) {
        match key {
            KeyEvent {
                code: KeyCode::Esc,
                modifiers: KeyModifiers::NONE,
                ..
            } => {
                // Exit search mode
                self.search.active = false;
                self.search.query.clear();
                self.search.matches.clear();
                self.search.current_match_index = None;
                // Clear search highlighting
                let _ = self.textarea.set_search_pattern("");
            }
            KeyEvent {
                code: KeyCode::Enter,
                ..
            } => {
                // Jump to current match and exit search mode
                self.jump_to_current_match();
                self.search.active = false;
            }
            // Next match: Ctrl+F
            KeyEvent {
                code: KeyCode::Char('f'),
                modifiers: KeyModifiers::CONTROL,
                ..
            } => {
                self.search.next_match();
                self.jump_to_current_match();
            }
            // Previous match: Ctrl+G
            KeyEvent {
                code: KeyCode::Char('g'),
                modifiers: KeyModifiers::CONTROL,
                ..
            } => {
                self.search.prev_match();
                self.jump_to_current_match();
            }
            KeyEvent {
                code: KeyCode::Backspace,
                ..
            } => {
                self.search.query.pop();
                self.update_search_matches();
            }
            KeyEvent {
                code: KeyCode::Char(c),
                modifiers,
                ..
            } if !modifiers.contains(KeyModifiers::CONTROL)
                && !modifiers.contains(KeyModifiers::ALT) =>
            {
                self.search.query.push(c);
                self.update_search_matches();
            }
            _ => {}
        }
    }

    fn handle_editor_key_event(&mut self, key: KeyEvent) {
        // TODO switch key code handling to the `keybinds` crate
        match key {
            // Add cursor above: Alt+Shift+Up
            KeyEvent {
                code: KeyCode::Up,
                modifiers,
                ..
            } if modifiers.contains(KeyModifiers::ALT)
                && modifiers.contains(KeyModifiers::SHIFT) =>
            {
                self.add_cursor_above();
            }
            // Add cursor below: Alt+Shift+Down
            KeyEvent {
                code: KeyCode::Down,
                modifiers,
                ..
            } if modifiers.contains(KeyModifiers::ALT)
                && modifiers.contains(KeyModifiers::SHIFT) =>
            {
                self.add_cursor_below();
            }
            // Search: Ctrl+F
            KeyEvent {
                code: KeyCode::Char('f'),
                modifiers: KeyModifiers::CONTROL,
                ..
            } => {
                self.search.active = true;
                self.search.query.clear();
                self.search.matches.clear();
                self.search.current_match_index = None;
            }
            // Previous match: Ctrl+G (when not in search mode)
            KeyEvent {
                code: KeyCode::Char('g'),
                modifiers: KeyModifiers::CONTROL,
                ..
            } => {
                if !self.search.matches.is_empty() {
                    self.search.prev_match();
                    self.jump_to_current_match();
                }
            }
            // Help: Ctrl+H
            KeyEvent {
                code: KeyCode::Char('h'),
                modifiers: KeyModifiers::CONTROL,
                ..
            } => {
                self.show_help = true;
                self.help_scroll = 0;
            }
            // Undo: Alt+U
            KeyEvent {
                code: KeyCode::Char('u'),
                modifiers: KeyModifiers::ALT,
                ..
            } => {
                self.textarea.undo();
            }
            // Redo: Ctrl+R
            KeyEvent {
                code: KeyCode::Char('r'),
                modifiers: KeyModifiers::CONTROL,
                ..
            } => {
                self.textarea.redo();
            }
            // Delete to start of line: Ctrl+U
            KeyEvent {
                code: KeyCode::Char('u'),
                modifiers: KeyModifiers::CONTROL,
                ..
            } => {
                self.textarea.delete_line_by_head();
            }
            // Delete to end of line: Ctrl+K
            KeyEvent {
                code: KeyCode::Char('k'),
                modifiers: KeyModifiers::CONTROL,
                ..
            } => {
                self.textarea.delete_line_by_end();
            }
            // Move line up: Alt+Up
            KeyEvent {
                code: KeyCode::Up,
                modifiers: KeyModifiers::ALT,
                ..
            } => {
                self.move_line_up();
            }
            // Move line down: Alt+Down
            KeyEvent {
                code: KeyCode::Down,
                modifiers: KeyModifiers::ALT,
                ..
            } => {
                self.move_line_down();
            }
            // Exit with output: Alt+Enter
            KeyEvent {
                code: KeyCode::Enter,
                modifiers: KeyModifiers::ALT,
                ..
            } => {
                self.should_exit = true;
                self.exit_with_output = true;
            }
            // Exit with output: Ctrl+Enter
            KeyEvent {
                code: KeyCode::Enter,
                modifiers: KeyModifiers::CONTROL,
                ..
            } => {
                self.should_exit = true;
                self.exit_with_output = true;
            }
            // Exit with output: Shift+Enter
            KeyEvent {
                code: KeyCode::Enter,
                modifiers: KeyModifiers::SHIFT,
                ..
            } => {
                self.should_exit = true;
                self.exit_with_output = true;
            }
            // Exit with output: Ctrl+D
            KeyEvent {
                code: KeyCode::Char('d'),
                modifiers: KeyModifiers::CONTROL,
                ..
            } => {
                self.should_exit = true;
                self.exit_with_output = true;
            }
            // Exit without output: Ctrl+C
            KeyEvent {
                code: KeyCode::Char('c'),
                modifiers: KeyModifiers::CONTROL,
                ..
            } => {
                self.should_exit = true;
                self.exit_with_output = false;
            }
            // Exit without output: Ctrl+Q
            KeyEvent {
                code: KeyCode::Char('q'),
                modifiers: KeyModifiers::CONTROL,
                ..
            } => {
                self.should_exit = true;
                self.exit_with_output = false;
            }
            // Exit without output: Ctrl+W
            KeyEvent {
                code: KeyCode::Char('w'),
                modifiers: KeyModifiers::CONTROL,
                ..
            } => {
                self.should_exit = true;
                self.exit_with_output = false;
            }
            KeyEvent {
                code: KeyCode::Enter,
                modifiers: KeyModifiers::NONE,
                ..
            } if self.single_line_mode => {
                // In single-line mode, Enter exits and outputs
                self.should_exit = true;
                self.exit_with_output = true;
            }
            KeyEvent {
                code: KeyCode::Esc,
                modifiers: KeyModifiers::NONE,
                ..
            } => {
                self.show_dialog = true;
                self.selected_option = DialogOption::Cancel;
            }
            KeyEvent {
                code: KeyCode::Char('j'),
                modifiers: KeyModifiers::CONTROL,
                ..
            } => {
                self.join_lines();
            }
            // Delete to beginning of buffer: Ctrl+Alt+U
            KeyEvent {
                code: KeyCode::Char('u'),
                modifiers,
                ..
            } if modifiers.contains(KeyModifiers::CONTROL)
                && modifiers.contains(KeyModifiers::ALT) =>
            {
                self.delete_to_start_of_buffer();
            }
            // Delete to beginning of buffer: Alt+<
            KeyEvent {
                code: KeyCode::Char('<'),
                modifiers: KeyModifiers::ALT,
                ..
            } => {
                self.delete_to_start_of_buffer();
            }
            // Delete to end of buffer: Ctrl+Alt+K
            KeyEvent {
                code: KeyCode::Char('k'),
                modifiers,
                ..
            } if modifiers.contains(KeyModifiers::CONTROL)
                && modifiers.contains(KeyModifiers::ALT) =>
            {
                self.delete_to_end_of_buffer();
            }
            // Delete to end of buffer: Alt+>
            KeyEvent {
                code: KeyCode::Char('>'),
                modifiers: KeyModifiers::ALT,
                ..
            } => {
                self.delete_to_end_of_buffer();
            }
            // Ctrl+Alt+Shift+Delete: delete from cursor to end of buffer (legacy)
            KeyEvent {
                code: KeyCode::Delete,
                modifiers,
                ..
            } if modifiers.contains(KeyModifiers::CONTROL)
                && modifiers.contains(KeyModifiers::ALT)
                && modifiers.contains(KeyModifiers::SHIFT) =>
            {
                self.delete_to_end_of_buffer();
            }
            // Ctrl-Delete or Shift-Delete: delete word to the right
            KeyEvent {
                code: KeyCode::Delete,
                modifiers,
                ..
            } if modifiers.contains(KeyModifiers::CONTROL)
                || modifiers.contains(KeyModifiers::SHIFT) =>
            {
                self.textarea.delete_next_word();
            }
            // Ctrl-Backspace or Shift-Backspace: delete word to the left
            // Some terminals send Ctrl-Backspace as Backspace with CONTROL modifier
            KeyEvent {
                code: KeyCode::Backspace,
                modifiers,
                ..
            } if modifiers.contains(KeyModifiers::CONTROL)
                || modifiers.contains(KeyModifiers::SHIFT) =>
            {
                self.textarea.delete_word();
            }
            // Some terminals send Ctrl-Backspace as Char('\x7f') with CONTROL
            KeyEvent {
                code: KeyCode::Char('\x7f'),
                modifiers,
                ..
            } if modifiers.contains(KeyModifiers::CONTROL) => {
                self.textarea.delete_word();
            }
            // Some terminals send Ctrl-Backspace as Char('\x08') (backspace char)
            KeyEvent {
                code: KeyCode::Char('\x08'),
                modifiers,
                ..
            } if modifiers.contains(KeyModifiers::CONTROL) => {
                self.textarea.delete_word();
            }
            // Toggle line numbers: Alt+N
            KeyEvent {
                code: KeyCode::Char('n'),
                modifiers: KeyModifiers::ALT,
                ..
            } => {
                self.toggle_line_numbers();
            }
            _ => {
                self.textarea.input(key);
            }
        }
    }

    fn handle_dialog_key_event(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Esc => {
                self.show_dialog = false;
            }
            KeyCode::Left | KeyCode::Char('h') => {
                self.selected_option = match self.selected_option {
                    DialogOption::Cancel => DialogOption::PipeOut,
                    DialogOption::Abort => DialogOption::Cancel,
                    DialogOption::PipeOut => DialogOption::Abort,
                };
            }
            KeyCode::Right | KeyCode::Char('l') => {
                self.selected_option = match self.selected_option {
                    DialogOption::Cancel => DialogOption::Abort,
                    DialogOption::Abort => DialogOption::PipeOut,
                    DialogOption::PipeOut => DialogOption::Cancel,
                };
            }
            KeyCode::Enter => match self.selected_option {
                DialogOption::Cancel => {
                    self.show_dialog = false;
                }
                DialogOption::Abort => {
                    self.should_exit = true;
                    self.exit_with_output = false;
                }
                DialogOption::PipeOut => {
                    self.should_exit = true;
                    self.exit_with_output = true;
                }
            },
            KeyCode::Char('c') | KeyCode::Char('C') => {
                self.show_dialog = false;
            }
            KeyCode::Char('a') | KeyCode::Char('A') => {
                self.should_exit = true;
                self.exit_with_output = false;
            }
            KeyCode::Char('p') | KeyCode::Char('P') => {
                self.should_exit = true;
                self.exit_with_output = true;
            }
            _ => {}
        }
    }

    fn ensure_line_has_column(&mut self, row: usize, col: usize) {
        let lines = self.textarea.lines();
        if row < lines.len() {
            let line_len = lines[row].len();
            if col > line_len {
                // Need to pad this line with spaces
                let padding = " ".repeat(col - line_len);
                // Save current cursor position
                let (orig_row, orig_col) = self.textarea.cursor();

                // Move to end of the target line
                self.textarea.move_cursor(tui_textarea::CursorMove::Top);
                self.textarea.move_cursor(tui_textarea::CursorMove::Head);
                for _ in 0..row {
                    self.textarea.move_cursor(tui_textarea::CursorMove::Down);
                }
                self.textarea.move_cursor(tui_textarea::CursorMove::End);

                // Insert padding
                self.textarea.insert_str(&padding);

                // Restore cursor position
                self.textarea.move_cursor(tui_textarea::CursorMove::Top);
                self.textarea.move_cursor(tui_textarea::CursorMove::Head);
                for _ in 0..orig_row {
                    self.textarea.move_cursor(tui_textarea::CursorMove::Down);
                }
                for _ in 0..orig_col {
                    self.textarea.move_cursor(tui_textarea::CursorMove::Forward);
                }
            }
        }
    }

    fn ensure_line_exists(&mut self, row: usize) {
        let lines_count = self.textarea.lines().len();
        if row >= lines_count {
            // Save current cursor position
            let (orig_row, orig_col) = self.textarea.cursor();

            // Move to end of document
            self.textarea.move_cursor(tui_textarea::CursorMove::Bottom);
            self.textarea.move_cursor(tui_textarea::CursorMove::End);

            // Add new lines as needed
            for _ in lines_count..=row {
                self.textarea.insert_newline();
            }

            // Restore cursor position
            self.textarea.move_cursor(tui_textarea::CursorMove::Top);
            self.textarea.move_cursor(tui_textarea::CursorMove::Head);
            for _ in 0..orig_row {
                self.textarea.move_cursor(tui_textarea::CursorMove::Down);
            }
            for _ in 0..orig_col {
                self.textarea.move_cursor(tui_textarea::CursorMove::Forward);
            }
        }
    }

    fn add_cursor_above(&mut self) {
        let (current_row, current_col) = self.textarea.cursor();

        if current_row == 0 {
            return; // Can't add cursor above first line
        }

        if !self.multi_cursor.active {
            self.multi_cursor.active = true;
            self.multi_cursor.entry_direction = Some(MultiCursorDirection::Up);
            self.multi_cursor.original_row = current_row;
            self.multi_cursor.extra_cursors.clear();
        }

        let new_row = current_row - 1;

        // Ensure the line has enough columns (pad with spaces if needed)
        self.ensure_line_has_column(new_row, current_col);

        // Add current position to extra cursors
        self.multi_cursor
            .extra_cursors
            .push(CursorSelection::plain(current_row, current_col));

        // Move primary cursor up
        self.textarea.move_cursor(tui_textarea::CursorMove::Up);

        // Ensure we're at the right column
        self.textarea.move_cursor(tui_textarea::CursorMove::Head);
        for _ in 0..current_col {
            self.textarea.move_cursor(tui_textarea::CursorMove::Forward);
        }
    }

    fn add_cursor_below(&mut self) {
        let (current_row, current_col) = self.textarea.cursor();
        let lines_count = self.textarea.lines().len();

        if !self.multi_cursor.active {
            self.multi_cursor.active = true;
            self.multi_cursor.entry_direction = Some(MultiCursorDirection::Down);
            self.multi_cursor.original_row = current_row;
            self.multi_cursor.extra_cursors.clear();
        }

        let new_row = current_row + 1;

        // Ensure the line exists
        if new_row >= lines_count {
            self.ensure_line_exists(new_row);
        }

        // Ensure the line has enough columns (pad with spaces if needed)
        self.ensure_line_has_column(new_row, current_col);

        // Add current position to extra cursors
        self.multi_cursor
            .extra_cursors
            .push(CursorSelection::plain(current_row, current_col));

        // Move primary cursor down
        self.textarea.move_cursor(tui_textarea::CursorMove::Down);

        // Ensure we're at the right column
        self.textarea.move_cursor(tui_textarea::CursorMove::Head);
        for _ in 0..current_col {
            self.textarea.move_cursor(tui_textarea::CursorMove::Forward);
        }
    }

    fn exit_multi_cursor_mode(&mut self) {
        if !self.multi_cursor.active {
            return;
        }

        // Determine which row to keep the cursor on
        let (current_row, _current_col) = self.textarea.cursor();
        let mut all_rows: Vec<usize> = self
            .multi_cursor
            .extra_cursors
            .iter()
            .map(|c| c.pos.0)
            .collect();
        all_rows.push(current_row);
        all_rows.sort();

        let target_row = match self.multi_cursor.entry_direction {
            Some(MultiCursorDirection::Down) => *all_rows.first().unwrap_or(&current_row),
            Some(MultiCursorDirection::Up) => *all_rows.last().unwrap_or(&current_row),
            None => current_row,
        };

        // Get the column for the target row
        let target_col = if target_row == current_row {
            self.textarea.cursor().1
        } else {
            self.multi_cursor
                .extra_cursors
                .iter()
                .find(|c| c.pos.0 == target_row)
                .map(|c| c.pos.1)
                .unwrap_or(0)
        };

        // Move cursor to target position
        self.textarea.move_cursor(tui_textarea::CursorMove::Top);
        self.textarea.move_cursor(tui_textarea::CursorMove::Head);
        for _ in 0..target_row {
            self.textarea.move_cursor(tui_textarea::CursorMove::Down);
        }
        for _ in 0..target_col {
            self.textarea.move_cursor(tui_textarea::CursorMove::Forward);
        }

        // Clear multi-cursor state
        self.multi_cursor.active = false;
        self.multi_cursor.extra_cursors.clear();
        self.multi_cursor.entry_direction = None;
    }

    fn multi_cursor_move(&mut self, direction: tui_textarea::CursorMove) {
        // Calculate new positions for all cursors. Moving clears any selections.
        let mut new_extra_cursors: Vec<CursorSelection> = Vec::new();

        for cursor in &self.multi_cursor.extra_cursors {
            let (row, col) = cursor.pos;
            let (new_row, new_col) = match direction {
                tui_textarea::CursorMove::Forward => (row, col + 1),
                tui_textarea::CursorMove::Back => (row, col.saturating_sub(1)),
                tui_textarea::CursorMove::Up => (row.saturating_sub(1), col),
                tui_textarea::CursorMove::Down => (row + 1, col),
                tui_textarea::CursorMove::Head => (row, 0),
                tui_textarea::CursorMove::End => {
                    let line_len = self
                        .textarea
                        .lines()
                        .get(row)
                        .map(|l: &String| l.len())
                        .unwrap_or(0);
                    (row, line_len)
                }
                _ => (row, col),
            };
            new_extra_cursors.push(CursorSelection::plain(new_row, new_col));
        }

        // Move primary cursor
        self.textarea.move_cursor(direction);
        let (new_primary_row, new_primary_col) = self.textarea.cursor();

        // Handle special cases for forward movement (padding/new lines)
        match direction {
            tui_textarea::CursorMove::Forward => {
                // Ensure all lines have enough columns
                for cursor in &new_extra_cursors {
                    self.ensure_line_has_column(cursor.pos.0, cursor.pos.1);
                }
                // Also ensure primary cursor line has enough columns
                let primary_line_len = self
                    .textarea
                    .lines()
                    .get(new_primary_row)
                    .map(|l: &String| l.len())
                    .unwrap_or(0);
                if new_primary_col > primary_line_len {
                    self.ensure_line_has_column(new_primary_row, new_primary_col);
                }
            }
            tui_textarea::CursorMove::Down => {
                // Ensure all lines exist and have enough columns
                for cursor in &new_extra_cursors {
                    self.ensure_line_exists(cursor.pos.0);
                    self.ensure_line_has_column(cursor.pos.0, cursor.pos.1);
                }
                let lines_count = self.textarea.lines().len();
                if new_primary_row >= lines_count {
                    self.ensure_line_exists(new_primary_row);
                }
            }
            _ => {}
        }

        self.multi_cursor.extra_cursors = new_extra_cursors;
    }

    /// Apply an edit to every cursor and selection in multi-cursor mode.
    ///
    /// Each cursor/selection is edited independently from the bottom of the
    /// buffer upward, so earlier edits never invalidate the coordinates of the
    /// ones still to come. A selection is replaced by the typed text (or
    /// deleted); a plain cursor inserts/deletes at its position. After the
    /// edit, all selections are consumed — the cursors themselves remain.
    fn multi_cursor_edit(&mut self, op: MultiEditOp) {
        let lines = self.textarea.lines().to_vec();
        let total = lines
            .iter()
            .map(|line| line.len() + 1)
            .sum::<usize>()
            .saturating_sub(1);

        struct Entry {
            extra_index: Option<usize>,
            /// Normalized selection range (flat offsets); None for a plain cursor.
            sel: Option<(usize, usize)>,
            pos: (usize, usize),
        }

        let mut entries = Vec::new();
        {
            let primary = self.textarea.cursor();
            let sel = self
                .textarea
                .selection_range()
                .map(|(s, e)| (offset_of(&lines, s.0, s.1), offset_of(&lines, e.0, e.1)));
            entries.push(Entry {
                extra_index: None,
                sel,
                pos: primary,
            });
        }
        for (i, cursor) in self.multi_cursor.extra_cursors.iter().enumerate() {
            entries.push(Entry {
                extra_index: Some(i),
                sel: cursor
                    .range()
                    .map(|(s, e)| (offset_of(&lines, s.0, s.1), offset_of(&lines, e.0, e.1))),
                pos: cursor.pos,
            });
        }

        struct Op {
            a: usize,
            b: usize,
            replacement: String,
            base: usize,
            apply: bool,
        }

        let mut ops = Vec::with_capacity(entries.len());
        for entry in &entries {
            let (a, b) = entry.sel.unwrap_or_else(|| {
                let off = offset_of(&lines, entry.pos.0, entry.pos.1);
                (off, off)
            });

            let (aa, bb, replacement, apply, is_insert) = match op {
                MultiEditOp::Insert(c) => (a, b, c.to_string(), true, true),
                MultiEditOp::DeleteBackward => {
                    if entry.sel.is_some() {
                        (a, b, String::new(), true, false)
                    } else if a > 0 {
                        (a - 1, a, String::new(), true, false)
                    } else {
                        (a, a, String::new(), false, false)
                    }
                }
                MultiEditOp::DeleteForward => {
                    if entry.sel.is_some() {
                        (a, b, String::new(), true, false)
                    } else if a < total {
                        (a, a + 1, String::new(), true, false)
                    } else {
                        (a, a, String::new(), false, false)
                    }
                }
            };
            let base = if apply && is_insert {
                aa + replacement.len()
            } else {
                aa
            };
            ops.push(Op {
                a: aa,
                b: bb,
                replacement,
                base,
                apply,
            });
        }

        let deltas: Vec<isize> = ops
            .iter()
            .map(|op| op.replacement.len() as isize - (op.b as isize - op.a as isize))
            .collect();

        // Apply operations bottom-up: each operation's original coordinates stay
        // valid because already-applied edits sit below and never shift content
        // above them.
        let mut order: Vec<usize> = (0..ops.len()).filter(|&i| ops[i].apply).collect();
        order.sort_by(|&i, &j| ops[j].b.cmp(&ops[i].b).then(ops[j].a.cmp(&ops[i].a)));
        for i in order {
            let op = &ops[i];
            let (ar, ac) = offset_to_pos(self.textarea.lines(), op.a);
            let (br, bc) = offset_to_pos(self.textarea.lines(), op.b);
            self.jump_to(ar, ac);
            if op.b > op.a {
                self.textarea.start_selection();
                self.textarea
                    .move_cursor(tui_textarea::CursorMove::Jump(br as u16, bc as u16));
                self.textarea.cut();
            }
            if !op.replacement.is_empty() {
                self.textarea.insert_str(&op.replacement);
            }
        }

        // Each entry's final flat offset is its base plus the net delta of every
        // other operation that lies entirely before it.
        let final_lines = self.textarea.lines().to_vec();
        let total_final = final_lines
            .iter()
            .map(|line| line.len() + 1)
            .sum::<usize>()
            .saturating_sub(1);
        let finals: Vec<usize> = (0..ops.len())
            .map(|idx| {
                let op = &ops[idx];
                let mut shift = 0isize;
                for j in 0..ops.len() {
                    if j == idx || !ops[j].apply {
                        continue;
                    }
                    if ops[j].b <= op.a {
                        shift += deltas[j];
                    }
                }
                ((op.base as isize + shift).max(0) as usize).min(total_final)
            })
            .collect();

        let positions: Vec<(usize, usize)> = finals
            .iter()
            .map(|&off| offset_to_pos(&final_lines, off))
            .collect();

        // Move the primary cursor to its new position.
        if let Some(&(row, col)) = positions.first() {
            self.jump_to(row, col);
        }
        // Update the extra cursors (their selections were consumed by the edit).
        for (i, pos) in positions.iter().enumerate().skip(1) {
            if let Some(extra_index) = entries[i].extra_index
                && let Some(cursor) = self.multi_cursor.extra_cursors.get_mut(extra_index)
            {
                *cursor = CursorSelection::plain(pos.0, pos.1);
            }
        }
    }

    fn multi_cursor_insert_char(&mut self, c: char) {
        self.multi_cursor_edit(MultiEditOp::Insert(c));
    }

    fn multi_cursor_delete_char(&mut self) {
        self.multi_cursor_edit(MultiEditOp::DeleteBackward);
    }

    fn multi_cursor_delete_next_char(&mut self) {
        self.multi_cursor_edit(MultiEditOp::DeleteForward);
    }

    fn handle_multi_cursor_key_event(&mut self, key: KeyEvent) {
        match key {
            // Exit multi-cursor mode
            KeyEvent {
                code: KeyCode::Esc,
                modifiers: KeyModifiers::NONE,
                ..
            } => {
                self.exit_multi_cursor_mode();
            }
            // Add cursor above: Alt+Shift+Up
            KeyEvent {
                code: KeyCode::Up,
                modifiers,
                ..
            } if modifiers.contains(KeyModifiers::ALT)
                && modifiers.contains(KeyModifiers::SHIFT) =>
            {
                self.add_cursor_above();
            }
            // Add cursor below: Alt+Shift+Down
            KeyEvent {
                code: KeyCode::Down,
                modifiers,
                ..
            } if modifiers.contains(KeyModifiers::ALT)
                && modifiers.contains(KeyModifiers::SHIFT) =>
            {
                self.add_cursor_below();
            }
            // Cursor movements
            KeyEvent {
                code: KeyCode::Left,
                modifiers: KeyModifiers::NONE,
                ..
            } => {
                self.multi_cursor_move(tui_textarea::CursorMove::Back);
            }
            KeyEvent {
                code: KeyCode::Right,
                modifiers: KeyModifiers::NONE,
                ..
            } => {
                self.multi_cursor_move(tui_textarea::CursorMove::Forward);
            }
            KeyEvent {
                code: KeyCode::Up,
                modifiers: KeyModifiers::NONE,
                ..
            } => {
                self.multi_cursor_move(tui_textarea::CursorMove::Up);
            }
            KeyEvent {
                code: KeyCode::Down,
                modifiers: KeyModifiers::NONE,
                ..
            } => {
                self.multi_cursor_move(tui_textarea::CursorMove::Down);
            }
            KeyEvent {
                code: KeyCode::Home,
                modifiers: KeyModifiers::NONE,
                ..
            } => {
                self.multi_cursor_move(tui_textarea::CursorMove::Head);
            }
            KeyEvent {
                code: KeyCode::End,
                modifiers: KeyModifiers::NONE,
                ..
            } => {
                self.multi_cursor_move(tui_textarea::CursorMove::End);
            }
            // Backspace
            KeyEvent {
                code: KeyCode::Backspace,
                modifiers: KeyModifiers::NONE,
                ..
            } => {
                self.multi_cursor_delete_char();
            }
            // Delete (forward)
            KeyEvent {
                code: KeyCode::Delete,
                modifiers: KeyModifiers::NONE,
                ..
            } => {
                self.multi_cursor_delete_next_char();
            }
            // Character input
            KeyEvent {
                code: KeyCode::Char(c),
                modifiers,
                ..
            } if !modifiers.contains(KeyModifiers::CONTROL)
                && !modifiers.contains(KeyModifiers::ALT) =>
            {
                self.multi_cursor_insert_char(c);
            }
            // Exit with output shortcuts should still work
            KeyEvent {
                code: KeyCode::Enter,
                modifiers: KeyModifiers::ALT,
                ..
            } => {
                self.should_exit = true;
                self.exit_with_output = true;
            }
            KeyEvent {
                code: KeyCode::Enter,
                modifiers: KeyModifiers::CONTROL,
                ..
            } => {
                self.should_exit = true;
                self.exit_with_output = true;
            }
            KeyEvent {
                code: KeyCode::Char('d'),
                modifiers: KeyModifiers::CONTROL,
                ..
            } => {
                self.should_exit = true;
                self.exit_with_output = true;
            }
            KeyEvent {
                code: KeyCode::Char('c'),
                modifiers: KeyModifiers::CONTROL,
                ..
            } => {
                self.should_exit = true;
                self.exit_with_output = false;
            }
            KeyEvent {
                code: KeyCode::Char('q'),
                modifiers: KeyModifiers::CONTROL,
                ..
            } => {
                self.should_exit = true;
                self.exit_with_output = false;
            }
            // Toggle line numbers: Alt+N
            KeyEvent {
                code: KeyCode::Char('n'),
                modifiers: KeyModifiers::ALT,
                ..
            } => {
                self.toggle_line_numbers();
            }
            _ => {}
        }
    }
}

fn get_clipboard_content() -> Result<String, io::Error> {
    Clipboard::new()
        .and_then(|mut clipboard| clipboard.get_text())
        .map_err(|e| {
            io::Error::other(format!(
                "could not read the system clipboard: {e}; \
                 pipe input via stdin (e.g. `echo hello | pipe-edit`) or install a \
                 clipboard provider such as wl-clipboard (Wayland) or xclip/xsel (X11)"
            ))
        })
}

fn set_clipboard_content(content: &str) -> Result<(), arboard::Error> {
    let mut clipboard = Clipboard::new()?;
    clipboard.set_text(content)?;
    Ok(())
}

/// Process input for single-line mode: join all lines and squeeze whitespace
fn process_single_line_input(input: &str) -> String {
    input.split_whitespace().collect::<Vec<&str>>().join(" ")
}

/// Conventional exit code for failure (see the `--help` text).
const EXIT_FAILURE: u8 = 1;

/// RAII guard that restores the terminal (raw mode + alternate screen) on drop.
///
/// Restoring is idempotent: once `restore` has run, later attempts are no-ops.
/// This ensures the terminal is left in a usable state no matter how `run`
/// exits — normal completion, an error, or an external signal.
struct TerminalGuard {
    restored: bool,
}

impl TerminalGuard {
    fn new() -> Self {
        Self { restored: false }
    }

    fn restore(&mut self) -> io::Result<()> {
        if self.restored {
            return Ok(());
        }
        self.restored = true;

        // Attempt both regardless of individual failures so the terminal ends up
        // in the best state we can manage.
        let raw_result = disable_raw_mode();
        let alt_result = execute!(io::stderr(), LeaveAlternateScreen, DisableMouseCapture);

        raw_result?;
        alt_result?;
        Ok(())
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let _ = self.restore();
    }
}

/// Map the signal flags to an external signal, if one was received.
///
/// SIGTERM takes precedence over SIGINT so that a terminate request is honoured
/// even if Ctrl+C arrived at almost the same time.
fn received_signal(sigint: &AtomicBool, sigterm: &AtomicBool) -> Option<i32> {
    if sigterm.load(Ordering::Relaxed) {
        Some(SIGTERM)
    } else if sigint.load(Ordering::Relaxed) {
        Some(SIGINT)
    } else {
        None
    }
}

/// Read the initial editor content: piped stdin, the clipboard, or empty for
/// `--question`.
fn read_initial_content(args: &Args) -> Result<(String, Option<String>), io::Error> {
    if args.question.is_some() {
        let header = args
            .question
            .clone()
            .unwrap()
            .unwrap_or_else(|| "Editor".to_string());
        Ok((String::new(), Some(header)))
    } else if !io::stdin().is_terminal() {
        let mut buffer = String::new();
        io::stdin()
            .read_to_string(&mut buffer)
            .map_err(|e| io::Error::other(format!("failed to read piped stdin: {e}")))?;
        Ok((buffer, None))
    } else {
        Ok((get_clipboard_content()?, None))
    }
}

/// Write the edited content to stdout or the clipboard.
///
/// Diagnostics go to stderr, so stdout carries only the program's data output.
fn write_output(app: &App, args: &Args) -> Result<(), io::Error> {
    if args.clipboard {
        let content = app.get_content();
        let output = if args.single_line {
            content.trim_end_matches(['\r', '\n'])
        } else {
            content.as_str()
        };
        set_clipboard_content(output).map_err(|e| io::Error::other(format!("Clipboard error: {e}")))
    } else {
        let stdout = io::stdout();
        let mut lock = stdout.lock();
        write_stdout(&mut lock, app, args)
    }
}

/// Write the edited content to a generic writer (`stdout` in production).
///
/// Flushing happens here so that a downstream reader closing the pipe early
/// (e.g. `pipe-edit | head`) surfaces as a `BrokenPipe` error in this function,
/// not after the process has reported success.
fn write_stdout<W: Write>(writer: &mut W, app: &App, args: &Args) -> Result<(), io::Error> {
    let content = app.get_content();
    if args.single_line {
        // In single-line mode, don't add a trailing newline.
        let output = content.trim_end_matches(['\r', '\n']);
        writer.write_all(output.as_bytes())?;
    } else {
        writer.write_all(content.as_bytes())?;
        writer.write_all(b"\n")?;
    }
    writer.flush()
}

fn main() -> ExitCode {
    match run() {
        Ok(code) => code,
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::from(EXIT_FAILURE)
        }
    }
}

fn run() -> Result<ExitCode, io::Error> {
    let args = Args::parse();

    // Handle --version flag.
    if args.version {
        println!("pipe-edit {}", get_version_string());
        return Ok(ExitCode::SUCCESS);
    }

    // Install signal handlers before the terminal enters raw mode. crossterm
    // raw mode disables ISIG, so a *keyboard* Ctrl+C arrives as a key event and
    // is handled by the editor; these handlers only catch external
    // SIGINT/SIGTERM (e.g. `kill -INT`). The handlers only set flags, which the
    // main loop polls, so the terminal can be restored before exiting.
    let sigint_received = Arc::new(AtomicBool::new(false));
    let sigterm_received = Arc::new(AtomicBool::new(false));
    signal_hook::flag::register(SIGINT, Arc::clone(&sigint_received))
        .map_err(|e| io::Error::other(format!("could not install SIGINT handler: {e}")))?;
    signal_hook::flag::register(SIGTERM, Arc::clone(&sigterm_received))
        .map_err(|e| io::Error::other(format!("could not install SIGTERM handler: {e}")))?;

    let (initial_content, header) = read_initial_content(&args)?;

    // If a signal arrived while reading input, honour it before entering the TUI.
    if let Some(sig) = received_signal(&sigint_received, &sigterm_received) {
        signal_hook::low_level::raise(sig)
            .map_err(|e| io::Error::other(format!("could not re-raise signal {sig}: {e}")))?;
        // Only reached if `raise` unexpectedly returned without terminating.
        return Ok(ExitCode::from(EXIT_FAILURE));
    }

    // Process input for single-line mode if enabled.
    let initial_content = if args.single_line {
        process_single_line_input(&initial_content)
    } else {
        initial_content
    };

    // Set up the terminal. The guard restores it on every exit path, including
    // errors after this point and external signals.
    enable_raw_mode()?;
    let mut guard = TerminalGuard::new();
    execute!(io::stderr(), EnterAlternateScreen, EnableMouseCapture)?;
    let backend = CrosstermBackend::new(io::stderr());
    let mut terminal = Terminal::new(backend)?;

    let mut app = App::new(initial_content, args.single_line, header);

    let mut external_signal: Option<i32> = None;

    // Render the initial frame, then only re-render after events. Poll for
    // events with a short timeout so external signals are noticed promptly
    // (crossterm reads from a background thread, so a blocking read would not
    // be interrupted by our handler).
    terminal.draw(|f| ui(f, &mut app))?;
    loop {
        if let Some(sig) = received_signal(&sigint_received, &sigterm_received) {
            external_signal = Some(sig);
            break;
        }

        let has_event = match event::poll(Duration::from_millis(50)) {
            Ok(b) => b,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => false,
            Err(e) => return Err(e),
        };

        if has_event {
            match event::read()? {
                Event::Key(key) => app.handle_key_event(key),
                Event::Mouse(mouse) => app.handle_mouse_event(mouse),
                _ => {}
            }
            terminal.draw(|f| ui(f, &mut app))?;
        }

        if app.should_exit {
            break;
        }
    }

    // Restore the terminal before producing any output.
    guard.restore()?;

    if let Some(sig) = external_signal {
        // Re-raise with the default disposition so the shell observes the
        // conventional exit status (128 + signal), e.g. 143 for SIGTERM.
        signal_hook::low_level::raise(sig)
            .map_err(|e| io::Error::other(format!("could not re-raise signal {sig}: {e}")))?;
        return Ok(ExitCode::from(EXIT_FAILURE));
    }

    if app.exit_with_output {
        match write_output(&app, &args) {
            Ok(()) => Ok(ExitCode::SUCCESS),
            // The downstream reader closed the pipe early (e.g.
            // `pipe-edit | head`): exit quietly, not as an error.
            Err(e) if e.kind() == io::ErrorKind::BrokenPipe => Ok(ExitCode::SUCCESS),
            Err(e) => Err(e),
        }
    } else {
        // Aborted (e.g. Ctrl+C/Ctrl+Q/Ctrl+W or the dialog's Abort): exit
        // non-zero, nothing written.
        Ok(ExitCode::from(EXIT_FAILURE))
    }
}

fn ui(f: &mut Frame, app: &mut App) {
    let size = f.area();

    // Main layout: editor area and status bar at bottom
    let main_chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(1), Constraint::Length(1)])
        .split(size);

    let editor_area = main_chunks[0];
    let status_area = main_chunks[1];

    // The rect the textarea widget itself is rendered into (its border is drawn
    // inside this rect; the inner content area is stored in `app.content_rect`
    // for mouse coordinate mapping).
    let editor_widget_area = if app.search.active {
        // When search is active, split the editor area to show search bar
        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Min(1), Constraint::Length(3)])
            .split(editor_area);

        // Render the textarea in the main area
        f.render_widget(&app.textarea, chunks[0]);

        // Render the search bar
        render_search_bar(f, app, chunks[1]);
        chunks[0]
    } else {
        // Render the textarea in the editor area
        f.render_widget(&app.textarea, editor_area);
        editor_area
    };

    // Record the inner content geometry and resync the mirrored scroll offset so
    // mouse events map against what is actually on screen.
    app.content_rect = Rect::new(
        editor_widget_area.x.saturating_add(1),
        editor_widget_area.y.saturating_add(1),
        editor_widget_area.width.saturating_sub(2),
        editor_widget_area.height.saturating_sub(2),
    );
    app.refresh_scroll(app.content_rect.height, app.content_rect.width);

    // Render extra cursors if in multi-cursor mode
    if app.multi_cursor.active {
        render_extra_cursors(f, app);
    }

    // Render status bar with instructions
    render_status_bar(f, app, status_area);

    // Render dialog if shown
    if app.show_dialog {
        render_dialog(f, app);
    }

    // Render help if shown
    if app.show_help {
        render_help(f, app);
    }
}

fn render_status_bar(f: &mut Frame, app: &App, area: Rect) {
    let instructions = if app.multi_cursor.active {
        format!(
            "Multi-cursor: {} cursors | Esc: Exit multi-cursor | Alt+Shift+↑↓ / Alt+Click: Add cursor | Alt+drag: Add selection",
            app.multi_cursor.extra_cursors.len() + 1
        )
    } else {
        "Alt+Enter: Exit and Pipe Output | Esc: Menu | Ctrl+F: Search | Ctrl+H: Help | Alt+N: Numbers"
            .to_string()
    };
    let status = Paragraph::new(instructions.as_str())
        .style(Style::default().fg(Color::White).bg(Color::DarkGray));
    f.render_widget(status, area);
}

fn render_extra_cursors(f: &mut Frame, app: &App) {
    let gutter = if app.show_line_numbers {
        line_number_gutter_width(app.textarea.lines().len())
    } else {
        0
    };
    let selection_style = Style::default().bg(Color::DarkGray).fg(Color::White);
    let cursor_style = Style::default().bg(Color::LightYellow).fg(Color::Black);

    for cursor in &app.multi_cursor.extra_cursors {
        if let Some(range) = cursor.range() {
            render_selection_range(f, app, range, gutter, selection_style);
        }
        render_cell(f, app, cursor.pos.0, cursor.pos.1, gutter, cursor_style);
    }
}

/// Map a buffer cell to an on-screen position inside the editor content area.
fn buffer_to_screen(app: &App, row: usize, col: usize, gutter: usize) -> Option<(u16, u16)> {
    let content = app.content_rect;
    let (top_row, top_col) = app.scroll_top;
    let screen_row = i64::from(content.y) + row as i64 - i64::from(top_row);
    let screen_col = i64::from(content.x) + col as i64 + gutter as i64 - i64::from(top_col);
    if screen_row < i64::from(content.y)
        || screen_row >= i64::from(content.y.saturating_add(content.height))
        || screen_col < i64::from(content.x)
        || screen_col >= i64::from(content.x.saturating_add(content.width))
    {
        return None;
    }
    Some((screen_col as u16, screen_row as u16))
}

/// Render a single buffer cell with the given style (cursor marker or selection
/// highlight), clipping to the viewport.
fn render_cell(f: &mut Frame, app: &App, row: usize, col: usize, gutter: usize, style: Style) {
    let Some((sx, sy)) = buffer_to_screen(app, row, col, gutter) else {
        return;
    };
    let lines = app.textarea.lines();
    let ch = lines
        .get(row)
        .and_then(|line| line.chars().nth(col))
        .unwrap_or(' ');
    f.render_widget(
        Paragraph::new(ch.to_string()).style(style),
        Rect::new(sx, sy, 1, 1),
    );
}

/// Highlight the inclusive selection range `(sr, sc)`..`(er, ec)`, clipped to
/// the viewport.
fn render_selection_range(
    f: &mut Frame,
    app: &App,
    range: ((usize, usize), (usize, usize)),
    gutter: usize,
    style: Style,
) {
    let ((sr, sc), (er, ec)) = range;
    let content = app.content_rect;
    let (top_row, top_col) = app.scroll_top;
    let first_row = top_row as usize;
    let last_row = first_row.saturating_add(content.height as usize);
    let left_col = top_col as usize;
    let right_col = left_col.saturating_add(content.width as usize); // exclusive

    for row in sr..=er {
        if row < first_row || row >= last_row {
            continue;
        }
        let (mut c0, mut c1) = if row == sr && row == er {
            (sc.min(ec), sc.max(ec))
        } else if row == sr {
            (sc, usize::MAX)
        } else if row == er {
            (0, ec)
        } else {
            (0, usize::MAX)
        };
        c0 = c0.max(left_col);
        c1 = c1.min(right_col.saturating_sub(1));
        for col in c0..=c1 {
            render_cell(f, app, row, col, gutter, style);
        }
    }
}

fn render_search_bar(f: &mut Frame, app: &App, area: Rect) {
    let match_info = if app.search.matches.is_empty() {
        if app.search.query.is_empty() {
            String::new()
        } else {
            " (no matches)".to_string()
        }
    } else {
        let current = app.search.current_match_index.map(|i| i + 1).unwrap_or(0);
        let total = app.search.matches.len();
        format!(" ({}/{})", current, total)
    };

    let title = format!(
        "Search{} (Enter: jump, Esc: cancel, Ctrl+F/Ctrl+G: next/prev)",
        match_info
    );

    let search_block = Block::default()
        .borders(Borders::ALL)
        .title(title)
        .style(Style::default().bg(Color::DarkGray));

    let inner_area = search_block.inner(area);
    f.render_widget(search_block, area);

    let search_text = Paragraph::new(app.search.query.as_str())
        .style(Style::default().fg(Color::White).bg(Color::DarkGray));

    f.render_widget(search_text, inner_area);

    // Show cursor in search bar
    let cursor_x = inner_area.x + app.search.query.len() as u16;
    let cursor_y = inner_area.y;
    if cursor_x < inner_area.x + inner_area.width {
        f.set_cursor_position((cursor_x, cursor_y));
    }
}

fn render_dialog(f: &mut Frame, app: &App) {
    let area = f.area();

    // Calculate dialog size and position
    let dialog_width = 50.min(area.width.saturating_sub(4));
    let dialog_height = 7;
    let dialog_x = (area.width.saturating_sub(dialog_width)) / 2;
    let dialog_y = (area.height.saturating_sub(dialog_height)) / 2;

    let dialog_area = Rect::new(dialog_x, dialog_y, dialog_width, dialog_height);

    // Clear the area behind the dialog
    f.render_widget(Clear, dialog_area);

    // Create dialog block
    let dialog_block = Block::default()
        .title("Exit Options")
        .borders(Borders::ALL)
        .style(Style::default().bg(Color::DarkGray));

    f.render_widget(dialog_block, dialog_area);

    // Create inner area for content
    let inner_area = Rect::new(
        dialog_area.x + 2,
        dialog_area.y + 2,
        dialog_area.width.saturating_sub(4),
        dialog_area.height.saturating_sub(4),
    );

    // Layout for buttons
    let button_layout = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Ratio(1, 3),
            Constraint::Ratio(1, 3),
            Constraint::Ratio(1, 3),
        ])
        .split(inner_area);

    // Render buttons
    let cancel_style = if app.selected_option == DialogOption::Cancel {
        Style::default().fg(Color::Black).bg(Color::White)
    } else {
        Style::default().fg(Color::White)
    };

    let abort_style = if app.selected_option == DialogOption::Abort {
        Style::default().fg(Color::Black).bg(Color::White)
    } else {
        Style::default().fg(Color::White)
    };

    let pipe_out_style = if app.selected_option == DialogOption::PipeOut {
        Style::default().fg(Color::Black).bg(Color::White)
    } else {
        Style::default().fg(Color::White)
    };

    let cancel_btn = Paragraph::new("[C]ancel").style(cancel_style);
    let abort_btn = Paragraph::new("[A]bort").style(abort_style);
    let pipe_out_btn = Paragraph::new("[P]ipe Out").style(pipe_out_style);

    f.render_widget(cancel_btn, button_layout[0]);
    f.render_widget(abort_btn, button_layout[1]);
    f.render_widget(pipe_out_btn, button_layout[2]);
}

fn render_help(f: &mut Frame, app: &mut App) {
    let area = f.area();
    let help_lines = get_help_lines();
    let total_content_lines = help_lines.len();

    // Calculate help screen size - try to fit all content, but respect screen bounds
    // Add 2 for borders, 1 for close instruction line, 1 for potential scroll indicator
    let ideal_height = total_content_lines + 4;
    let max_height = area.height.saturating_sub(4);
    let help_height = (ideal_height as u16).min(max_height).max(10);

    let help_width = 60.min(area.width.saturating_sub(4));
    let help_x = (area.width.saturating_sub(help_width)) / 2;
    let help_y = (area.height.saturating_sub(help_height)) / 2;

    let help_area = Rect::new(help_x, help_y, help_width, help_height);

    // Clear the area behind the help screen
    f.render_widget(Clear, help_area);

    // Calculate visible content area (inside borders)
    // Reserve 1 line for the footer (close/scroll instructions)
    let visible_content_height = help_height.saturating_sub(4) as usize; // 2 for borders, 1 for title area, 1 for footer

    let needs_scroll = total_content_lines > visible_content_height;

    // Clamp scroll position
    let max_scroll = if needs_scroll {
        total_content_lines.saturating_sub(visible_content_height)
    } else {
        0
    };
    if app.help_scroll > max_scroll {
        app.help_scroll = max_scroll;
    }

    // Build the visible content
    let visible_lines: Vec<&str> = help_lines
        .iter()
        .skip(app.help_scroll)
        .take(visible_content_height)
        .copied()
        .collect();

    // Build footer line
    let footer = if needs_scroll {
        let position = if max_scroll > 0 {
            format!(" [{}/{}] ", app.help_scroll + 1, max_scroll + 1)
        } else {
            String::new()
        };
        format!("  ↑/↓/PgUp/PgDn: Scroll | q/Esc: Close{}", position)
    } else {
        "  Press q or Esc to close".to_string()
    };

    // Combine visible lines with footer
    let mut display_text = visible_lines.join("\n");
    display_text.push('\n');
    display_text.push_str(&footer);

    // Create title with scroll indicator if needed
    let title = if needs_scroll {
        let scroll_indicator = if app.help_scroll > 0 && app.help_scroll < max_scroll {
            " ↑↓"
        } else if app.help_scroll > 0 {
            " ↑"
        } else if app.help_scroll < max_scroll {
            " ↓"
        } else {
            ""
        };
        format!(" Help{} ", scroll_indicator)
    } else {
        " Help ".to_string()
    };

    let help_paragraph = Paragraph::new(display_text)
        .block(
            Block::default()
                .title(title)
                .borders(Borders::ALL)
                .style(Style::default().bg(Color::DarkGray)),
        )
        .style(Style::default().fg(Color::White).bg(Color::DarkGray));

    f.render_widget(help_paragraph, help_area);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_line_squeezes_whitespace() {
        assert_eq!(
            process_single_line_input("  hello \n world "),
            "hello world"
        );
    }

    #[test]
    fn single_line_empty_input() {
        assert_eq!(process_single_line_input(""), "");
    }

    #[test]
    fn exit_codes_match_documented_values() {
        // ExitCode exposes no public accessor for its raw value, so compare
        // against known-built values instead.
        assert_eq!(ExitCode::SUCCESS, ExitCode::from(0));
        assert_eq!(ExitCode::from(EXIT_FAILURE), ExitCode::from(1));
    }

    #[test]
    fn received_signal_prefers_sigterm() {
        let sigint = AtomicBool::new(true);
        let sigterm = AtomicBool::new(true);
        assert_eq!(received_signal(&sigint, &sigterm), Some(SIGTERM));
    }

    #[test]
    fn received_signal_reports_sigint() {
        let sigint = AtomicBool::new(true);
        let sigterm = AtomicBool::new(false);
        assert_eq!(received_signal(&sigint, &sigterm), Some(SIGINT));
    }

    #[test]
    fn received_signal_none_when_clear() {
        let sigint = AtomicBool::new(false);
        let sigterm = AtomicBool::new(false);
        assert_eq!(received_signal(&sigint, &sigterm), None);
    }

    fn args(single_line: bool) -> Args {
        Args {
            clipboard: false,
            single_line,
            version: false,
            question: None,
        }
    }

    #[test]
    fn stdout_write_appends_newline() {
        let app = App::new("a\nb".to_string(), false, None);
        let mut buf = Vec::new();
        write_stdout(&mut buf, &app, &args(false)).unwrap();
        assert_eq!(buf, b"a\nb\n");
    }

    #[test]
    fn stdout_write_single_line_omits_trailing_newline() {
        let app = App::new(" a \n b ".to_string(), true, None);
        let mut buf = Vec::new();
        write_stdout(&mut buf, &app, &args(true)).unwrap();
        assert_eq!(buf, b"a b");
    }

    #[test]
    fn stdout_write_surfaces_broken_pipe() {
        struct BrokenPipeWriter;

        impl Write for BrokenPipeWriter {
            fn write(&mut self, _buf: &[u8]) -> io::Result<usize> {
                Err(io::Error::new(io::ErrorKind::BrokenPipe, "broken pipe"))
            }

            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        let app = App::new("hello".to_string(), false, None);
        let err = write_stdout(&mut BrokenPipeWriter, &app, &args(false)).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::BrokenPipe);
    }

    #[test]
    fn line_number_gutter_width_matches_widget() {
        // tui-textarea renders digits(line_count) + 2 cells of gutter.
        assert_eq!(line_number_gutter_width(1), 3);
        assert_eq!(line_number_gutter_width(9), 3);
        assert_eq!(line_number_gutter_width(10), 4);
        assert_eq!(line_number_gutter_width(999), 5);
    }

    #[test]
    fn next_scroll_top_keeps_cursor_visible() {
        // Cursor below the viewport: scroll down so it is the last visible row.
        assert_eq!(next_scroll_top(0, 8, 5), 4);
        // Cursor visible: keep the previous offset.
        assert_eq!(next_scroll_top(0, 4, 5), 0);
        // Cursor above the viewport: scroll up to expose it.
        assert_eq!(next_scroll_top(4, 2, 5), 2);
        // Already at the top: no scrolling below row 0.
        assert_eq!(next_scroll_top(0, 0, 5), 0);
    }

    #[test]
    fn screen_to_buffer_maps_content_coordinates() {
        let content = Rect::new(2, 1, 20, 10);
        let gutter = 3;

        // Top-left of the content area, scrolled to row 3: buffer row 3,
        // column 0 (the click lands on the gutter).
        assert_eq!(
            screen_to_buffer(2, 1, content, (3, 0), gutter, 100),
            Some((3, 0))
        );
        // One cell to the right of the gutter: buffer column 1.
        assert_eq!(
            screen_to_buffer(6, 1, content, (3, 0), gutter, 100),
            Some((3, 1))
        );
        // Horizontal scroll shifts the mapping left by top_col.
        assert_eq!(
            screen_to_buffer(5, 1, content, (3, 2), gutter, 100),
            Some((3, 2))
        );
        // Rows beyond the last line are clamped to it.
        assert_eq!(
            screen_to_buffer(6, 5, content, (0, 0), gutter, 3),
            Some((2, 1))
        );
    }

    #[test]
    fn screen_to_buffer_rejects_outside_content() {
        let content = Rect::new(2, 1, 20, 10);
        // Left of the content area.
        assert_eq!(screen_to_buffer(1, 1, content, (0, 0), 3, 100), None);
        // Below the content area (status bar / dialog region).
        assert_eq!(screen_to_buffer(5, 12, content, (0, 0), 3, 100), None);
    }

    #[test]
    fn toggle_line_numbers_flips_gutter_state() {
        let mut app = App::new("a\nb".to_string(), false, None);
        assert!(app.textarea.line_number_style().is_none());
        app.toggle_line_numbers();
        assert!(app.show_line_numbers);
        assert!(app.textarea.line_number_style().is_some());
        app.toggle_line_numbers();
        assert!(!app.show_line_numbers);
        assert!(app.textarea.line_number_style().is_none());
    }

    fn extra_positions(app: &App) -> Vec<(usize, usize)> {
        app.multi_cursor
            .extra_cursors
            .iter()
            .map(|c| c.pos)
            .collect()
    }

    #[test]
    fn add_cursor_at_enters_multi_cursor_and_dedupes() {
        let mut app = App::new("abc\ndef\nghi".to_string(), false, None);
        assert!(!app.multi_cursor.active);

        app.add_cursor_at(1, 1);
        assert!(app.multi_cursor.active);
        assert_eq!(extra_positions(&app), vec![(1, 1)]);

        // Adding the same position again is a no-op.
        app.add_cursor_at(1, 1);
        assert_eq!(extra_positions(&app), vec![(1, 1)]);

        // Adding the primary cursor position is a no-op.
        let primary = app.textarea.cursor();
        app.add_cursor_at(primary.0, primary.1);
        assert_eq!(extra_positions(&app), vec![(1, 1)]);

        // Adding a position beyond the document is ignored.
        app.add_cursor_at(10, 0);
        assert_eq!(extra_positions(&app), vec![(1, 1)]);

        // Columns are clamped to the line length.
        app.add_cursor_at(2, 99);
        assert_eq!(extra_positions(&app), vec![(1, 1), (2, 3)]);
    }

    #[test]
    fn alt_drag_adds_noncontiguous_selection() {
        let mut app = App::new("line one\nline two\nline three".to_string(), false, None);
        app.content_rect = Rect::new(0, 0, 40, 10);
        app.scroll_top = (0, 0);
        let primary_before = app.textarea.cursor();

        // Alt+press at (0, 0)…
        app.handle_mouse_event(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 0,
            row: 0,
            modifiers: KeyModifiers::ALT,
        });
        // …drag to (2, 4)…
        app.handle_mouse_event(MouseEvent {
            kind: MouseEventKind::Drag(MouseButton::Left),
            column: 4,
            row: 2,
            modifiers: KeyModifiers::ALT,
        });
        // …release adds a noncontiguous selection and restores the primary.
        app.handle_mouse_event(MouseEvent {
            kind: MouseEventKind::Up(MouseButton::Left),
            column: 4,
            row: 2,
            modifiers: KeyModifiers::ALT,
        });

        assert!(app.alt_drag.is_none());
        assert_eq!(app.textarea.cursor(), primary_before);
        assert!(app.multi_cursor.active);
        assert_eq!(app.multi_cursor.extra_cursors.len(), 1);
        let sel = app.multi_cursor.extra_cursors[0];
        assert_eq!(sel.range(), Some(((0, 0), (2, 4))));
        assert_eq!(sel.pos, (2, 4));
    }

    #[test]
    fn alt_click_without_drag_adds_cursor_and_restores_primary() {
        let mut app = App::new("abc\ndef\nghi".to_string(), false, None);
        app.content_rect = Rect::new(0, 0, 20, 10);
        app.scroll_top = (0, 0);
        let primary_before = app.textarea.cursor();

        app.handle_mouse_event(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 1,
            row: 1,
            modifiers: KeyModifiers::ALT,
        });
        app.handle_mouse_event(MouseEvent {
            kind: MouseEventKind::Up(MouseButton::Left),
            column: 1,
            row: 1,
            modifiers: KeyModifiers::ALT,
        });

        // The primary cursor is untouched; an arbitrary cursor is added at the
        // click position and multi-cursor mode is entered.
        assert_eq!(app.textarea.cursor(), primary_before);
        assert!(app.multi_cursor.active);
        assert_eq!(extra_positions(&app), vec![(1, 1)]);
    }

    #[test]
    fn alt_drag_accumulates_selections_and_typing_affects_all() {
        let mut app = App::new("abcd\nefgh".to_string(), false, None);
        app.content_rect = Rect::new(0, 0, 20, 10);
        app.scroll_top = (0, 0);

        let drag = |app: &mut App, from: (u16, u16), to: (u16, u16)| {
            app.handle_mouse_event(MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: from.0,
                row: from.1,
                modifiers: KeyModifiers::ALT,
            });
            app.handle_mouse_event(MouseEvent {
                kind: MouseEventKind::Drag(MouseButton::Left),
                column: to.0,
                row: to.1,
                modifiers: KeyModifiers::ALT,
            });
            app.handle_mouse_event(MouseEvent {
                kind: MouseEventKind::Up(MouseButton::Left),
                column: to.0,
                row: to.1,
                modifiers: KeyModifiers::ALT,
            });
        };

        // Select "ab" on line 0 and "ef" on line 1.
        drag(&mut app, (0, 0), (2, 0));
        drag(&mut app, (0, 1), (2, 1));
        assert_eq!(app.multi_cursor.extra_cursors.len(), 2);

        // Move the primary to a neutral spot (end of line 1) and type.
        app.jump_to(1, 4);
        app.multi_cursor_insert_char('X');
        assert_eq!(app.textarea.lines(), &["Xcd", "XghX"]);
    }

    #[test]
    fn multi_cursor_insert_replaces_all_selections() {
        let mut app = App::new("abcd efgh\nijkl mnop".to_string(), false, None);
        app.multi_cursor.active = true;
        app.multi_cursor.entry_direction = None;
        app.multi_cursor.original_row = 0;
        app.multi_cursor.extra_cursors = vec![
            CursorSelection::selected((0, 0), (0, 2)),
            CursorSelection::selected((1, 0), (1, 2)),
        ];
        app.jump_to(0, 9);

        app.multi_cursor_insert_char('X');

        assert_eq!(app.textarea.lines(), &["Xcd efghX", "Xkl mnop"]);
    }

    #[test]
    fn multi_cursor_backspace_deletes_all_selections() {
        let mut app = App::new("abcd\nefgh\nijkl".to_string(), false, None);
        app.multi_cursor.active = true;
        app.multi_cursor.entry_direction = None;
        app.multi_cursor.original_row = 2;
        app.multi_cursor.extra_cursors = vec![
            CursorSelection::selected((0, 1), (0, 3)),
            CursorSelection::selected((1, 1), (1, 3)),
        ];
        app.jump_to(2, 4);

        app.multi_cursor_delete_char();

        assert_eq!(app.textarea.lines(), &["ad", "eh", "ijk"]);
    }

    #[test]
    fn multi_cursor_forward_delete_affects_all_selections() {
        let mut app = App::new("abcd\nefgh".to_string(), false, None);
        app.multi_cursor.active = true;
        app.multi_cursor.entry_direction = None;
        app.multi_cursor.original_row = 0;
        app.multi_cursor.extra_cursors = vec![
            CursorSelection::selected((0, 1), (0, 3)),
            CursorSelection::selected((1, 1), (1, 3)),
        ];
        app.jump_to(0, 0);

        app.multi_cursor_delete_next_char();

        assert_eq!(app.textarea.lines(), &["d", "eh"]);
    }
}
