//! Terminal protocol support: Windows ConPTY backend, VT/ANSI screen emulator
//! and keyboard/mouse input encoding.
//!
//! The emulator implements a practical xterm-compatible subset (cursor
//! movement, erase/insert/delete, scroll regions, SGR colors/attributes,
//! alternate screen, scrollback, OSC titles, DA/DSR replies, application
//! cursor keys, bracketed paste and basic mouse reporting flags). This is
//! enough for shells, `vim`/`nvim`, `less`, `htop`/`btop`, `git`, REPLs and
//! other common terminal tools.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use canvat::{
    Color, Key, KeyEvent, MouseButton, MouseEvent, MouseKind, Rect, RepaintHandle, ScrollState,
    Style, ThemePalette, View, char_width,
};

const SCROLLBACK_LIMIT: usize = 2000;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TermColor {
    #[default]
    Default,
    Indexed(u8),
    Rgb(u8, u8, u8),
}

impl TermColor {
    fn to_canvat(self) -> Color {
        match self {
            TermColor::Default => Color::Reset,
            TermColor::Indexed(index) => Color::Indexed(index),
            TermColor::Rgb(r, g, b) => Color::Rgb(r, g, b),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct TermStyle {
    fg: TermColor,
    bg: TermColor,
    bold: bool,
    dim: bool,
    italic: bool,
    underline: bool,
    reversed: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Cell {
    ch: char,
    style: TermStyle,
}

impl Default for Cell {
    fn default() -> Self {
        Self {
            ch: ' ',
            style: TermStyle::default(),
        }
    }
}

#[derive(Default)]
enum ParseState {
    #[default]
    Normal,
    Esc,
    Csi(Vec<u8>),
    Osc(Vec<u8>),
    OscEsc(Vec<u8>),
    Ignore,
    IgnoreEsc,
    Charset,
}

pub struct TerminalEmulator {
    cols: usize,
    rows: usize,
    main_screen: Vec<Vec<Cell>>,
    alt_screen: Vec<Vec<Cell>>,
    using_alt: bool,
    cursor_x: usize,
    cursor_y: usize,
    saved_cursor: (usize, usize),
    alt_saved_cursor: (usize, usize),
    style: TermStyle,
    scroll_top: usize,
    scroll_bottom: usize,
    auto_wrap: bool,
    cursor_visible: bool,
    app_cursor_keys: bool,
    bracketed_paste: bool,
    mouse_mode: u16,
    mouse_sgr: bool,
    scrollback: VecDeque<Vec<Cell>>,
    view_offset: usize,
    parser: ParseState,
    utf8_pending: Vec<u8>,
    utf8_needed: usize,
    responses: Vec<u8>,
    title: String,
    exited: bool,
    selection: Option<TermSelection>,
    selecting: bool,
    scrollbar_drag: Option<ScrollbarDragState>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DragMode {
    Left,
    Right,
    Both,
}

impl DragMode {
    fn from_buttons(left: bool, right: bool) -> Self {
        if left && right {
            DragMode::Both
        } else if right {
            DragMode::Right
        } else {
            DragMode::Left
        }
    }

    fn selection_mode(self) -> SelectionMode {
        match self {
            DragMode::Left => SelectionMode::Chars,
            DragMode::Right => SelectionMode::Lines,
            DragMode::Both => SelectionMode::Block,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SelectionMode {
    Chars,
    Lines,
    Block,
}

#[derive(Clone, Copy, Debug)]
struct TermSelection {
    anchor_line: usize,
    anchor_col: usize,
    focus_line: usize,
    focus_col: usize,
    mode: SelectionMode,
}

#[derive(Clone, Copy, Debug)]
struct ScrollbarDragState {
    mode: DragMode,
    start_y: usize,
    start_offset: usize,
}

impl TerminalEmulator {
    pub fn new(cols: usize, rows: usize) -> Self {
        let cols = cols.max(1);
        let rows = rows.max(1);
        Self {
            cols,
            rows,
            main_screen: vec![vec![Cell::default(); cols]; rows],
            alt_screen: vec![vec![Cell::default(); cols]; rows],
            using_alt: false,
            cursor_x: 0,
            cursor_y: 0,
            saved_cursor: (0, 0),
            alt_saved_cursor: (0, 0),
            style: TermStyle::default(),
            scroll_top: 0,
            scroll_bottom: rows - 1,
            auto_wrap: true,
            cursor_visible: true,
            app_cursor_keys: false,
            bracketed_paste: false,
            mouse_mode: 0,
            mouse_sgr: false,
            scrollback: VecDeque::new(),
            view_offset: 0,
            parser: ParseState::Normal,
            utf8_pending: Vec::new(),
            utf8_needed: 0,
            responses: Vec::new(),
            title: String::new(),
            exited: false,
            selection: None,
            selecting: false,
            scrollbar_drag: None,
        }
    }

    pub fn cols(&self) -> usize {
        self.cols
    }

    pub fn rows(&self) -> usize {
        self.rows
    }

    pub fn title(&self) -> &str {
        &self.title
    }

    pub fn exited(&self) -> bool {
        self.exited
    }

    pub fn app_cursor_keys(&self) -> bool {
        self.app_cursor_keys
    }

    pub fn bracketed_paste(&self) -> bool {
        self.bracketed_paste
    }

    pub fn mouse_reporting(&self) -> bool {
        self.mouse_mode != 0
    }

    pub fn mouse_mode(&self) -> u16 {
        self.mouse_mode
    }

    pub fn mouse_sgr(&self) -> bool {
        self.mouse_sgr
    }

    pub fn set_exited(&mut self) {
        self.exited = true;
    }

    pub fn resize(&mut self, cols: usize, rows: usize) {
        let cols = cols.max(1);
        let rows = rows.max(1);
        if cols == self.cols && rows == self.rows {
            return;
        }
        resize_grid(&mut self.main_screen, cols, rows);
        resize_grid(&mut self.alt_screen, cols, rows);
        self.cols = cols;
        self.rows = rows;
        self.cursor_x = self.cursor_x.min(cols.saturating_sub(1));
        self.cursor_y = self.cursor_y.min(rows.saturating_sub(1));
        self.saved_cursor.0 = self.saved_cursor.0.min(cols.saturating_sub(1));
        self.saved_cursor.1 = self.saved_cursor.1.min(rows.saturating_sub(1));
        self.alt_saved_cursor.0 = self.alt_saved_cursor.0.min(cols.saturating_sub(1));
        self.alt_saved_cursor.1 = self.alt_saved_cursor.1.min(rows.saturating_sub(1));
        self.scroll_top = 0;
        self.scroll_bottom = rows - 1;
        self.view_offset = self.view_offset.min(self.scrollback.len());
    }

    pub fn feed(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.feed_byte(byte);
        }
    }

    pub fn take_responses(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.responses)
    }

    pub fn scroll_by(&mut self, delta: i32) {
        if self.using_alt {
            self.view_offset = 0;
            return;
        }
        let offset =
            (self.view_offset as i64 - i64::from(delta)).clamp(0, self.scrollback.len() as i64);
        self.view_offset = offset as usize;
    }

    pub fn reset_view(&mut self) {
        self.view_offset = 0;
    }

    pub fn scroll_page(&mut self, up: bool) {
        let rows = self.rows.max(1) as i32;
        self.scroll_by(if up { -rows } else { rows });
    }

    pub fn scroll_to_top(&mut self) {
        if !self.using_alt {
            self.view_offset = self.scrollback.len();
        }
    }

    pub fn scroll_to_bottom(&mut self) {
        self.view_offset = 0;
    }

    fn scroll_to_scrollbar_position(&mut self, local_y: usize, viewport_height: usize) {
        if self.using_alt || self.scrollback.is_empty() {
            return;
        }
        let max_start = self.scrollback.len();
        let viewport = viewport_height.max(1);
        let start = if viewport <= 1 {
            max_start
        } else {
            let fraction = local_y.min(viewport - 1) as f32 / (viewport - 1) as f32;
            (fraction * max_start as f32).round() as usize
        };
        self.view_offset = max_start.saturating_sub(start);
    }

    fn begin_scrollbar_drag(&mut self, mode: DragMode, local_y: usize, viewport_height: usize) {
        self.clear_selection();
        self.scrollbar_drag = Some(ScrollbarDragState {
            mode,
            start_y: local_y,
            start_offset: self.view_offset,
        });
        self.update_scrollbar_drag(local_y, viewport_height);
    }

    fn update_scrollbar_drag(&mut self, local_y: usize, viewport_height: usize) {
        let Some(drag) = self.scrollbar_drag else {
            return;
        };
        match drag.mode {
            DragMode::Left => self.scroll_to_scrollbar_position(local_y, viewport_height),
            DragMode::Right => {
                if self.using_alt {
                    return;
                }
                let pixel_delta = local_y as i64 - drag.start_y as i64;
                let offset = (drag.start_offset as i64 - pixel_delta * 3)
                    .clamp(0, self.scrollback.len() as i64);
                self.view_offset = offset as usize;
            }
            DragMode::Both => {}
        }
    }

    pub fn clear_scrollback(&mut self) {
        self.scrollback.clear();
        self.view_offset = 0;
    }

    pub fn clear(&mut self) {
        self.scrollback.clear();
        self.view_offset = 0;
        self.selection = None;
        self.selecting = false;
        if !self.using_alt {
            self.main_screen = vec![vec![Cell::default(); self.cols]; self.rows];
            self.cursor_x = 0;
            self.cursor_y = 0;
        }
    }

    fn clear_selection(&mut self) {
        self.selection = None;
        self.selecting = false;
    }

    fn clear_scrollbar_drag(&mut self) {
        self.scrollbar_drag = None;
    }

    fn selection_position(&self, screen_row: usize, col: usize) -> (usize, usize) {
        let row = screen_row.min(self.rows.saturating_sub(1));
        let col = col.min(self.cols.saturating_sub(1));
        let line = if self.using_alt {
            row
        } else {
            self.scrollback
                .len()
                .saturating_add(row)
                .saturating_sub(self.view_offset)
        };
        (line, col)
    }

    fn begin_selection(&mut self, line: usize, col: usize, mode: SelectionMode) {
        self.selection = Some(TermSelection {
            anchor_line: line,
            anchor_col: col,
            focus_line: line,
            focus_col: col,
            mode,
        });
        self.selecting = true;
    }

    fn update_selection_mode(&mut self, mode: SelectionMode) {
        if self.selecting
            && let Some(selection) = self.selection.as_mut()
            && selection.mode != SelectionMode::Block
        {
            selection.mode = mode;
        }
    }

    fn update_selection(&mut self, line: usize, col: usize) {
        if self.selecting
            && let Some(selection) = self.selection.as_mut()
        {
            selection.focus_line = line;
            selection.focus_col = col;
        }
    }

    fn update_selection_with_mode(&mut self, line: usize, col: usize, mode: SelectionMode) {
        self.update_selection_mode(mode);
        self.update_selection(line, col);
    }

    fn finish_selection(&mut self) {
        self.selecting = false;
        if let Some(selection) = self.selection
            && selection.anchor_line == selection.focus_line
            && selection.anchor_col == selection.focus_col
        {
            self.selection = None;
        }
    }

    fn selection_bounds(&self) -> Option<((usize, usize), (usize, usize))> {
        let selection = self.selection?;
        let anchor = (selection.anchor_line, selection.anchor_col);
        let focus = (selection.focus_line, selection.focus_col);
        if anchor <= focus {
            Some((anchor, focus))
        } else {
            Some((focus, anchor))
        }
    }

    fn selection_cols(&self, line: usize) -> Option<(usize, usize)> {
        let selection = self.selection?;
        if self.cols == 0 {
            return None;
        }
        let first_line = selection.anchor_line.min(selection.focus_line);
        let last_line = selection.anchor_line.max(selection.focus_line);
        if line < first_line || line > last_line {
            return None;
        }
        let max_col = self.cols.saturating_sub(1);
        match selection.mode {
            SelectionMode::Chars => {
                let ((start_line, start_col), (end_line, end_col)) = self.selection_bounds()?;
                if line < start_line || line > end_line {
                    return None;
                }
                let start = if line == start_line { start_col } else { 0 }.min(max_col);
                let end = if line == end_line { end_col } else { max_col }.min(max_col);
                Some((start, end))
            }
            SelectionMode::Lines => Some((0, max_col)),
            SelectionMode::Block => Some((
                selection.anchor_col.min(selection.focus_col).min(max_col),
                selection.anchor_col.max(selection.focus_col).min(max_col),
            )),
        }
    }

    fn line_cells(&self, line: usize) -> Option<&[Cell]> {
        if self.using_alt {
            return self.alt_screen.get(line).map(Vec::as_slice);
        }
        if line < self.scrollback.len() {
            return self.scrollback.get(line).map(Vec::as_slice);
        }
        self.main_screen
            .get(line.saturating_sub(self.scrollback.len()))
            .map(Vec::as_slice)
    }

    fn selected_text(&self) -> Option<String> {
        let selection = self.selection?;
        let first_line = selection.anchor_line.min(selection.focus_line);
        let last_line = selection.anchor_line.max(selection.focus_line);
        let mut lines = Vec::new();
        for line in first_line..=last_line {
            let Some(cells) = self.line_cells(line) else {
                continue;
            };
            let max_col = cells.len().saturating_sub(1);
            let (start, end) = match selection.mode {
                SelectionMode::Chars => {
                    let ((start_line, start_col), (end_line, end_col)) = self.selection_bounds()?;
                    if line < start_line || line > end_line {
                        continue;
                    }
                    (
                        if line == start_line { start_col } else { 0 },
                        if line == end_line { end_col } else { max_col },
                    )
                }
                SelectionMode::Lines => (0, max_col),
                SelectionMode::Block => (
                    selection.anchor_col.min(selection.focus_col),
                    selection.anchor_col.max(selection.focus_col),
                ),
            };
            let mut text = String::new();
            for cell in cells
                .iter()
                .skip(start)
                .take(end.saturating_sub(start).saturating_add(1))
            {
                if cell.ch != '\0' {
                    text.push(cell.ch);
                }
            }
            lines.push(text.trim_end().to_string());
        }
        let joined = lines.join("\n");
        (!joined.is_empty()).then_some(joined)
    }

    pub fn plain_text(&self) -> String {
        let mut lines = Vec::with_capacity(self.scrollback.len() + self.rows);
        for line in &self.scrollback {
            lines.push(line_text(line));
        }
        let screen = if self.using_alt {
            &self.alt_screen
        } else {
            &self.main_screen
        };
        for line in screen {
            lines.push(line_text(line));
        }
        while lines.last().is_some_and(|line| line.is_empty()) {
            lines.pop();
        }
        lines.join("\n")
    }

    fn active_screen(&self) -> &[Vec<Cell>] {
        if self.using_alt {
            &self.alt_screen
        } else {
            &self.main_screen
        }
    }

    fn active_screen_mut(&mut self) -> &mut Vec<Vec<Cell>> {
        if self.using_alt {
            &mut self.alt_screen
        } else {
            &mut self.main_screen
        }
    }

    fn feed_byte(&mut self, byte: u8) {
        let state = std::mem::take(&mut self.parser);
        match state {
            ParseState::Normal => self.feed_normal(byte),
            ParseState::Esc => self.feed_esc(byte),
            ParseState::Csi(mut buffer) => {
                if (0x40..=0x7e).contains(&byte) {
                    self.execute_csi(&buffer, byte);
                    buffer.clear();
                } else if buffer.len() < 128 {
                    buffer.push(byte);
                    self.parser = ParseState::Csi(buffer);
                }
            }
            ParseState::Osc(mut buffer) => {
                if byte == 0x07 {
                    self.finish_osc(&buffer);
                } else if byte == 0x1b {
                    self.parser = ParseState::OscEsc(buffer);
                } else if buffer.len() < 4096 {
                    buffer.push(byte);
                    self.parser = ParseState::Osc(buffer);
                }
            }
            ParseState::OscEsc(buffer) => {
                if byte == b'\\' {
                    self.finish_osc(&buffer);
                } else {
                    // Keep scanning the OSC payload; an ESC inside OSC is rare.
                    let mut buffer = buffer;
                    buffer.push(0x1b);
                    buffer.push(byte);
                    self.parser = ParseState::Osc(buffer);
                }
            }
            ParseState::Ignore => {
                if byte == 0x1b {
                    self.parser = ParseState::IgnoreEsc;
                } else {
                    self.parser = ParseState::Ignore;
                }
            }
            ParseState::IgnoreEsc => {
                if byte == b'\\' {
                    self.parser = ParseState::Normal;
                } else if byte == 0x1b {
                    self.parser = ParseState::IgnoreEsc;
                } else {
                    self.parser = ParseState::Ignore;
                }
            }
            ParseState::Charset => {
                self.parser = ParseState::Normal;
            }
        }
    }

    fn feed_normal(&mut self, byte: u8) {
        if self.utf8_needed > 0 {
            if (byte & 0xc0) == 0x80 {
                self.utf8_pending.push(byte);
                if self.utf8_pending.len() >= self.utf8_needed {
                    let text = std::mem::take(&mut self.utf8_pending);
                    self.utf8_needed = 0;
                    if let Ok(s) = std::str::from_utf8(&text)
                        && let Some(ch) = s.chars().next()
                    {
                        self.print_char(ch);
                    }
                }
            } else {
                self.utf8_pending.clear();
                self.utf8_needed = 0;
                self.feed_normal(byte);
            }
            return;
        }
        match byte {
            0x1b => self.parser = ParseState::Esc,
            b'\r' => {
                self.cursor_x = 0;
            }
            b'\n' => self.line_feed(),
            b'\x08' => {
                self.cursor_x = self.cursor_x.saturating_sub(1);
            }
            b'\t' => {
                let next = (self.cursor_x / 8 + 1) * 8;
                self.cursor_x = next.min(self.cols.saturating_sub(1));
            }
            0x07 | 0x00 | 0x0e | 0x0f => {}
            0x20..=0x7e => self.print_char(byte as char),
            0x80..=0xff => {
                let needed = if byte & 0xe0 == 0xc0 {
                    2
                } else if byte & 0xf0 == 0xe0 {
                    3
                } else if byte & 0xf8 == 0xf0 {
                    4
                } else {
                    1
                };
                if needed > 1 {
                    self.utf8_pending.clear();
                    self.utf8_pending.push(byte);
                    self.utf8_needed = needed;
                }
            }
            _ => {}
        }
    }

    fn feed_esc(&mut self, byte: u8) {
        self.parser = ParseState::Normal;
        match byte {
            b'[' => self.parser = ParseState::Csi(Vec::new()),
            b']' => self.parser = ParseState::Osc(Vec::new()),
            b'P' | b'_' | b'^' | b'X' => self.parser = ParseState::Ignore,
            b'(' | b')' | b'*' | b'+' => self.parser = ParseState::Charset,
            b'7' => self.save_cursor(),
            b'8' => self.restore_cursor(),
            b'D' => self.line_feed(),
            b'E' => {
                self.cursor_x = 0;
                self.line_feed();
            }
            b'M' => self.reverse_index(),
            b'c' => self.reset(),
            b'H' => {}
            b'=' | b'>' | b'\\' => {}
            _ => {}
        }
    }

    fn finish_osc(&mut self, buffer: &[u8]) {
        let text = String::from_utf8_lossy(buffer);
        if let Some(rest) = text.strip_prefix("0;").or_else(|| text.strip_prefix("2;")) {
            self.title = rest.to_string();
        }
    }

    fn reset(&mut self) {
        self.main_screen = vec![vec![Cell::default(); self.cols]; self.rows];
        self.alt_screen = vec![vec![Cell::default(); self.cols]; self.rows];
        self.using_alt = false;
        self.cursor_x = 0;
        self.cursor_y = 0;
        self.saved_cursor = (0, 0);
        self.style = TermStyle::default();
        self.scroll_top = 0;
        self.scroll_bottom = self.rows - 1;
        self.auto_wrap = true;
        self.cursor_visible = true;
        self.app_cursor_keys = false;
        self.bracketed_paste = false;
        self.mouse_mode = 0;
        self.mouse_sgr = false;
        self.view_offset = 0;
        self.scrollback.clear();
        self.clear_selection();
        self.clear_scrollbar_drag();
    }

    fn save_cursor(&mut self) {
        self.saved_cursor = (self.cursor_x, self.cursor_y);
    }

    fn restore_cursor(&mut self) {
        let (x, y) = self.saved_cursor;
        self.cursor_x = x.min(self.cols.saturating_sub(1));
        self.cursor_y = y.min(self.rows.saturating_sub(1));
    }

    fn reverse_index(&mut self) {
        if self.cursor_y == self.scroll_top {
            self.scroll_down_region(1);
        } else {
            self.cursor_y = self.cursor_y.saturating_sub(1);
        }
    }

    fn line_feed(&mut self) {
        if self.cursor_y == self.scroll_bottom {
            self.scroll_up_region(1);
        } else if self.cursor_y + 1 < self.rows {
            self.cursor_y += 1;
        }
    }

    fn print_char(&mut self, ch: char) {
        let width = usize::from(char_width(ch).max(1));
        if width == 0 {
            return;
        }
        if self.cursor_x >= self.cols {
            if self.auto_wrap {
                self.cursor_x = 0;
                self.line_feed();
            } else {
                self.cursor_x = self.cols.saturating_sub(1);
            }
        }
        if width == 2 && self.cursor_x + 1 >= self.cols {
            if self.auto_wrap {
                self.cursor_x = 0;
                self.line_feed();
            } else {
                self.cursor_x = self.cols.saturating_sub(2);
            }
        }
        let x = self.cursor_x.min(self.cols.saturating_sub(1));
        let y = self.cursor_y.min(self.rows.saturating_sub(1));
        let style = self.style;
        let cols = self.cols;
        let screen = self.active_screen_mut();
        if let Some(row) = screen.get_mut(y) {
            if x > 0 && row.get(x).is_some_and(|cell| cell.ch == '\0') {
                row[x - 1] = Cell::default();
            }
            row[x] = Cell { ch, style };
            if width == 2 && x + 1 < cols {
                row[x + 1] = Cell { ch: '\0', style };
            }
        }
        self.cursor_x = self.cursor_x.saturating_add(width);
    }

    fn scroll_up_region(&mut self, count: usize) {
        let top = self.scroll_top.min(self.rows.saturating_sub(1));
        let bottom = self.scroll_bottom.min(self.rows.saturating_sub(1));
        let count = count.max(1).min(bottom.saturating_sub(top) + 1);
        let record_scrollback = !self.using_alt && top == 0 && bottom + 1 == self.rows;
        let cols = self.cols;
        let rows = self.rows;
        let mut removed_lines = Vec::with_capacity(count);
        {
            let screen = self.active_screen_mut();
            for _ in 0..count {
                if top < screen.len() {
                    let removed = screen.remove(top);
                    if record_scrollback {
                        removed_lines.push(removed);
                    }
                }
                screen.insert(bottom.min(screen.len()), vec![Cell::default(); cols]);
                while screen.len() > rows {
                    screen.pop();
                }
            }
        }
        if record_scrollback {
            for line in removed_lines {
                self.scrollback.push_back(line);
                while self.scrollback.len() > SCROLLBACK_LIMIT {
                    self.scrollback.pop_front();
                }
            }
            if self.view_offset > 0 {
                self.view_offset = (self.view_offset + count).min(self.scrollback.len());
            }
        }
    }

    fn scroll_down_region(&mut self, count: usize) {
        let top = self.scroll_top.min(self.rows.saturating_sub(1));
        let bottom = self.scroll_bottom.min(self.rows.saturating_sub(1));
        let count = count.max(1).min(bottom.saturating_sub(top) + 1);
        let cols = self.cols;
        let rows = self.rows;
        let screen = self.active_screen_mut();
        for _ in 0..count {
            if bottom < screen.len() {
                screen.remove(bottom);
            }
            screen.insert(top, vec![Cell::default(); cols]);
            while screen.len() > rows {
                screen.pop();
            }
        }
    }

    fn clamp_cursor(&mut self) {
        self.cursor_x = self.cursor_x.min(self.cols.saturating_sub(1));
        self.cursor_y = self.cursor_y.min(self.rows.saturating_sub(1));
    }

    fn execute_csi(&mut self, buffer: &[u8], final_byte: u8) {
        let private = buffer.first().copied() == Some(b'?');
        let greater = buffer.first().copied() == Some(b'>');
        let body = if private || greater {
            &buffer[1..]
        } else {
            buffer
        };
        let body = std::str::from_utf8(body).unwrap_or("");
        let params: Vec<i32> = if body.is_empty() {
            Vec::new()
        } else {
            body.split(';')
                .map(|part| {
                    let digits: String =
                        part.chars().take_while(|ch| ch.is_ascii_digit()).collect();
                    digits.parse::<i32>().unwrap_or(0)
                })
                .collect()
        };
        let param = |index: usize, default: i32| -> i32 {
            params
                .get(index)
                .copied()
                .filter(|value| *value > 0)
                .unwrap_or(default)
        };
        if greater {
            if final_byte == b'c' {
                self.responses.extend_from_slice(b"\x1b[>0;276;0c");
            }
            return;
        }
        if private {
            match final_byte {
                b'h' => self.set_private_modes(&params, true),
                b'l' => self.set_private_modes(&params, false),
                b'n' if params.first().copied() == Some(6) => {
                    let row = self.cursor_y + 1;
                    let col = self.cursor_x + 1;
                    self.responses
                        .extend_from_slice(format!("\x1b[?{row};{col}R").as_bytes());
                }
                _ => {}
            }
            return;
        }
        match final_byte {
            b'@' => self.insert_chars(param(0, 1) as usize),
            b'A' => {
                self.cursor_y = self.cursor_y.saturating_sub(param(0, 1) as usize);
                self.clamp_cursor();
            }
            b'B' => {
                self.cursor_y = (self.cursor_y + param(0, 1) as usize).min(self.rows - 1);
                self.clamp_cursor();
            }
            b'C' => {
                self.cursor_x = (self.cursor_x + param(0, 1) as usize).min(self.cols - 1);
                self.clamp_cursor();
            }
            b'D' => {
                self.cursor_x = self.cursor_x.saturating_sub(param(0, 1) as usize);
                self.clamp_cursor();
            }
            b'E' => {
                self.cursor_y = (self.cursor_y + param(0, 1) as usize).min(self.rows - 1);
                self.cursor_x = 0;
            }
            b'F' => {
                self.cursor_y = self.cursor_y.saturating_sub(param(0, 1) as usize);
                self.cursor_x = 0;
            }
            b'G' | b'`' => {
                self.cursor_x = (param(0, 1) as usize).saturating_sub(1).min(self.cols - 1);
            }
            b'H' | b'f' => {
                let row = (param(0, 1) as usize).saturating_sub(1).min(self.rows - 1);
                let col = (param(1, 1) as usize).saturating_sub(1).min(self.cols - 1);
                self.cursor_y = row;
                self.cursor_x = col;
            }
            b'J' => self.erase_display(params.first().copied().unwrap_or(0)),
            b'K' => self.erase_line(params.first().copied().unwrap_or(0)),
            b'L' => self.insert_lines(param(0, 1) as usize),
            b'M' => self.delete_lines(param(0, 1) as usize),
            b'P' => self.delete_chars(param(0, 1) as usize),
            b'S' => self.scroll_up_region(param(0, 1) as usize),
            b'T' => self.scroll_down_region(param(0, 1) as usize),
            b'X' => self.erase_chars(param(0, 1) as usize),
            b'd' => {
                self.cursor_y = (param(0, 1) as usize).saturating_sub(1).min(self.rows - 1);
            }
            b'm' => self.apply_sgr(&params),
            b'r' => {
                let top = (param(0, 1) as usize).saturating_sub(1).min(self.rows - 1);
                let bottom = (param(1, self.rows as i32) as usize)
                    .saturating_sub(1)
                    .min(self.rows - 1);
                if top < bottom {
                    self.scroll_top = top;
                    self.scroll_bottom = bottom;
                } else {
                    self.scroll_top = 0;
                    self.scroll_bottom = self.rows - 1;
                }
                self.cursor_x = 0;
                self.cursor_y = 0;
            }
            b's' => self.save_cursor(),
            b'u' => self.restore_cursor(),
            b'c' => {
                if params.first().copied().unwrap_or(0) == 0
                    || params.first().copied().unwrap_or(0) == 5
                {
                    self.responses.extend_from_slice(b"\x1b[?1;2c");
                }
            }
            b'n' => match params.first().copied().unwrap_or(0) {
                5 => self.responses.extend_from_slice(b"\x1b[0n"),
                6 => {
                    let row = self.cursor_y + 1;
                    let col = self.cursor_x + 1;
                    self.responses
                        .extend_from_slice(format!("\x1b[{row};{col}R").as_bytes());
                }
                _ => {}
            },
            _ => {}
        }
    }

    fn set_private_modes(&mut self, params: &[i32], enabled: bool) {
        for &mode in params {
            match mode {
                1 => self.app_cursor_keys = enabled,
                7 => self.auto_wrap = enabled,
                12 => {}
                25 => self.cursor_visible = enabled,
                47 | 1047 => self.switch_alt(enabled, false),
                1048 => {
                    if enabled {
                        self.save_cursor();
                    } else {
                        self.restore_cursor();
                    }
                }
                1049 => self.switch_alt(enabled, true),
                1000 => self.set_mouse_bit(1, enabled),
                1002 => self.set_mouse_bit(2, enabled),
                1003 => self.set_mouse_bit(4, enabled),
                1006 => self.mouse_sgr = enabled,
                2004 => self.bracketed_paste = enabled,
                _ => {}
            }
        }
    }

    fn set_mouse_bit(&mut self, bit: u16, enabled: bool) {
        if enabled {
            self.mouse_mode |= bit;
        } else {
            self.mouse_mode &= !bit;
        }
    }

    fn switch_alt(&mut self, enable: bool, save_cursor: bool) {
        self.clear_selection();
        if enable && !self.using_alt {
            if save_cursor {
                self.alt_saved_cursor = (self.cursor_x, self.cursor_y);
            }
            self.using_alt = true;
            if save_cursor {
                self.alt_screen = vec![vec![Cell::default(); self.cols]; self.rows];
            }
            self.view_offset = 0;
        } else if !enable && self.using_alt {
            self.using_alt = false;
            if save_cursor {
                self.cursor_x = self.alt_saved_cursor.0.min(self.cols - 1);
                self.cursor_y = self.alt_saved_cursor.1.min(self.rows - 1);
            }
        }
    }

    fn erase_display(&mut self, mode: i32) {
        let (cx, cy) = (
            self.cursor_x.min(self.cols - 1),
            self.cursor_y.min(self.rows - 1),
        );
        if mode == 3 {
            self.scrollback.clear();
            self.view_offset = 0;
        }
        let cols = self.cols;
        let rows = self.rows;
        let screen = self.active_screen_mut();
        match mode {
            0 => {
                if let Some(row) = screen.get_mut(cy) {
                    for cell in row.iter_mut().skip(cx) {
                        *cell = Cell::default();
                    }
                }
                for row in screen.iter_mut().skip(cy + 1) {
                    for cell in row.iter_mut() {
                        *cell = Cell::default();
                    }
                }
            }
            1 => {
                for row in screen.iter_mut().take(cy) {
                    for cell in row.iter_mut() {
                        *cell = Cell::default();
                    }
                }
                if let Some(row) = screen.get_mut(cy) {
                    for cell in row.iter_mut().take((cx + 1).min(cols)) {
                        *cell = Cell::default();
                    }
                }
            }
            2 | 3 => {
                for row in screen.iter_mut().take(rows) {
                    for cell in row.iter_mut() {
                        *cell = Cell::default();
                    }
                }
            }
            _ => {}
        }
    }

    fn erase_line(&mut self, mode: i32) {
        let cx = self.cursor_x.min(self.cols - 1);
        let cy = self.cursor_y.min(self.rows - 1);
        let screen = self.active_screen_mut();
        let Some(row) = screen.get_mut(cy) else {
            return;
        };
        match mode {
            0 => {
                for cell in row.iter_mut().skip(cx) {
                    *cell = Cell::default();
                }
            }
            1 => {
                for cell in row.iter_mut().take(cx + 1) {
                    *cell = Cell::default();
                }
            }
            2 => {
                for cell in row.iter_mut() {
                    *cell = Cell::default();
                }
            }
            _ => {}
        }
    }

    fn insert_chars(&mut self, count: usize) {
        let cx = self.cursor_x.min(self.cols - 1);
        let cy = self.cursor_y.min(self.rows - 1);
        let cols = self.cols;
        let screen = self.active_screen_mut();
        if let Some(row) = screen.get_mut(cy) {
            let count = count.max(1).min(cols - cx);
            for _ in 0..count {
                row.insert(cx, Cell::default());
            }
            row.truncate(cols);
        }
    }

    fn delete_chars(&mut self, count: usize) {
        let cx = self.cursor_x.min(self.cols - 1);
        let cy = self.cursor_y.min(self.rows - 1);
        let cols = self.cols;
        let screen = self.active_screen_mut();
        if let Some(row) = screen.get_mut(cy) {
            let count = count.max(1).min(cols - cx);
            for _ in 0..count {
                if cx < row.len() {
                    row.remove(cx);
                }
            }
            while row.len() < cols {
                row.push(Cell::default());
            }
        }
    }

    fn erase_chars(&mut self, count: usize) {
        let cx = self.cursor_x.min(self.cols - 1);
        let cy = self.cursor_y.min(self.rows - 1);
        let screen = self.active_screen_mut();
        if let Some(row) = screen.get_mut(cy) {
            for cell in row.iter_mut().skip(cx).take(count.max(1)) {
                *cell = Cell::default();
            }
        }
    }

    fn insert_lines(&mut self, count: usize) {
        let rows = self.rows;
        let cols = self.cols;
        let top = self.scroll_top.min(rows - 1);
        let bottom = self.scroll_bottom.min(rows - 1);
        let cursor_y = self.cursor_y.min(rows - 1);
        let count = count.max(1).min(bottom.saturating_sub(cursor_y) + 1);
        if cursor_y < top || cursor_y > bottom {
            return;
        }
        let screen = self.active_screen_mut();
        for _ in 0..count {
            if bottom < screen.len() {
                screen.remove(bottom);
            }
            let at = cursor_y.min(screen.len());
            screen.insert(at, vec![Cell::default(); cols]);
            while screen.len() > rows {
                screen.pop();
            }
        }
    }

    fn delete_lines(&mut self, count: usize) {
        let rows = self.rows;
        let cols = self.cols;
        let top = self.scroll_top.min(rows - 1);
        let bottom = self.scroll_bottom.min(rows - 1);
        let cursor_y = self.cursor_y.min(rows - 1);
        let count = count.max(1).min(bottom.saturating_sub(cursor_y) + 1);
        if cursor_y < top || cursor_y > bottom {
            return;
        }
        let screen = self.active_screen_mut();
        for _ in 0..count {
            let at = cursor_y.min(screen.len().saturating_sub(1));
            if !screen.is_empty() {
                screen.remove(at);
            }
            let insert_at = bottom.min(screen.len());
            screen.insert(insert_at, vec![Cell::default(); cols]);
            while screen.len() > rows {
                screen.pop();
            }
        }
    }

    fn apply_sgr(&mut self, params: &[i32]) {
        if params.is_empty() {
            self.style = TermStyle::default();
            return;
        }
        let mut index = 0usize;
        while index < params.len() {
            let code = params[index];
            match code {
                0 => self.style = TermStyle::default(),
                1 => self.style.bold = true,
                2 => self.style.dim = true,
                3 => self.style.italic = true,
                4 => self.style.underline = true,
                7 => self.style.reversed = true,
                21 | 22 => {
                    self.style.bold = false;
                    self.style.dim = false;
                }
                23 => self.style.italic = false,
                24 => self.style.underline = false,
                27 => self.style.reversed = false,
                30..=37 => self.style.fg = TermColor::Indexed((code - 30) as u8),
                39 => self.style.fg = TermColor::Default,
                40..=47 => self.style.bg = TermColor::Indexed((code - 40) as u8),
                49 => self.style.bg = TermColor::Default,
                90..=97 => self.style.fg = TermColor::Indexed((code - 90 + 8) as u8),
                100..=107 => self.style.bg = TermColor::Indexed((code - 100 + 8) as u8),
                38 | 48 => {
                    let target_fg = code == 38;
                    let mode = params.get(index + 1).copied().unwrap_or(-1);
                    if mode == 5 {
                        let color = params.get(index + 2).copied().unwrap_or(0) as u8;
                        if target_fg {
                            self.style.fg = TermColor::Indexed(color);
                        } else {
                            self.style.bg = TermColor::Indexed(color);
                        }
                        index += 2;
                    } else if mode == 2 {
                        let r = params.get(index + 2).copied().unwrap_or(0) as u8;
                        let g = params.get(index + 3).copied().unwrap_or(0) as u8;
                        let b = params.get(index + 4).copied().unwrap_or(0) as u8;
                        let color = TermColor::Rgb(r, g, b);
                        if target_fg {
                            self.style.fg = color;
                        } else {
                            self.style.bg = color;
                        }
                        index += 4;
                    }
                }
                _ => {}
            }
            index += 1;
        }
    }
}

fn resize_grid(grid: &mut Vec<Vec<Cell>>, cols: usize, rows: usize) {
    grid.resize_with(rows, || vec![Cell::default(); cols]);
    for row in grid.iter_mut() {
        row.resize(cols, Cell::default());
    }
}

fn line_text(row: &[Cell]) -> String {
    let mut out = String::new();
    for cell in row {
        if cell.ch != '\0' {
            out.push(cell.ch);
        }
    }
    out.trim_end().to_string()
}

// ---------------------------------------------------------------------------
// Keyboard / paste encoding
// ---------------------------------------------------------------------------

fn modifier_param(key: &KeyEvent) -> u8 {
    1 + u8::from(key.shift) + 2 * u8::from(key.alt) + 4 * u8::from(key.ctrl)
}

pub fn encode_key(key: KeyEvent, app_cursor_keys: bool) -> Option<Vec<u8>> {
    if key.ctrl
        && !key.alt
        && let Key::Char(ch) = key.key
    {
        let lower = ch.to_ascii_lowercase();
        let byte = match lower {
            ' ' | '@' => Some(0u8),
            'a'..='z' => Some(lower as u8 - b'a' + 1),
            '[' => Some(0x1b),
            '\\' => Some(0x1c),
            ']' => Some(0x1d),
            '^' => Some(0x1e),
            '_' => Some(0x1f),
            '?' => Some(0x7f),
            _ => None,
        };
        if let Some(byte) = byte {
            return Some(vec![byte]);
        }
    }
    let prefix_alt = |mut bytes: Vec<u8>| -> Vec<u8> {
        if key.alt && !key.ctrl {
            let mut out = Vec::with_capacity(bytes.len() + 1);
            out.push(0x1b);
            out.append(&mut bytes);
            out
        } else {
            bytes
        }
    };
    let modified_csi = |final_byte: u8| -> Vec<u8> {
        let modifier = modifier_param(&key);
        if modifier == 1 {
            if app_cursor_keys && matches!(final_byte, b'A' | b'B' | b'C' | b'D' | b'H' | b'F') {
                format!("\x1bO{}", final_byte as char).into_bytes()
            } else {
                format!("\x1b[{}", final_byte as char).into_bytes()
            }
        } else {
            format!("\x1b[1;{modifier}{}", final_byte as char).into_bytes()
        }
    };
    let csi_tilde = |code: u16| -> Vec<u8> {
        let modifier = modifier_param(&key);
        if modifier == 1 {
            format!("\x1b[{code}~").into_bytes()
        } else {
            format!("\x1b[{code};{modifier}~").into_bytes()
        }
    };
    let bytes = match key.key {
        Key::Char(ch) if !key.ctrl => {
            let mut buf = [0u8; 4];
            let text = ch.encode_utf8(&mut buf);
            if key.alt {
                let mut out = vec![0x1b];
                out.extend_from_slice(text.as_bytes());
                return Some(out);
            } else {
                text.as_bytes().to_vec()
            }
        }
        Key::Enter => vec![b'\r'],
        Key::Backspace => {
            if key.ctrl {
                vec![0x08]
            } else {
                vec![0x7f]
            }
        }
        Key::Tab => vec![b'\t'],
        Key::BackTab => b"\x1b[Z".to_vec(),
        Key::Esc => vec![0x1b],
        Key::Up => modified_csi(b'A'),
        Key::Down => modified_csi(b'B'),
        Key::Right => modified_csi(b'C'),
        Key::Left => modified_csi(b'D'),
        Key::Home => modified_csi(b'H'),
        Key::End => modified_csi(b'F'),
        Key::Insert => csi_tilde(2),
        Key::Delete => csi_tilde(3),
        Key::PageUp => csi_tilde(5),
        Key::PageDown => csi_tilde(6),
        Key::F(1) => prefix_alt(b"\x1bOP".to_vec()),
        Key::F(2) => prefix_alt(b"\x1bOQ".to_vec()),
        Key::F(3) => prefix_alt(b"\x1bOR".to_vec()),
        Key::F(4) => prefix_alt(b"\x1bOS".to_vec()),
        Key::F(5) => csi_tilde(15),
        Key::F(6) => csi_tilde(17),
        Key::F(7) => csi_tilde(18),
        Key::F(8) => csi_tilde(19),
        Key::F(9) => csi_tilde(20),
        Key::F(10) => csi_tilde(21),
        Key::F(11) => csi_tilde(23),
        Key::F(12) => csi_tilde(24),
        _ => return None,
    };
    Some(prefix_alt(bytes))
}

// ---------------------------------------------------------------------------
// ConPTY backend
// ---------------------------------------------------------------------------

#[cfg(windows)]
mod pty {
    use super::*;
    use std::ffi::c_void;

    type Handle = *mut c_void;
    type Hpcon = *mut c_void;

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct Coord {
        x: i16,
        y: i16,
    }

    #[repr(C)]
    struct StartupInfoW {
        cb: u32,
        lp_reserved: *mut u16,
        lp_desktop: *mut u16,
        lp_title: *mut u16,
        dw_x: u32,
        dw_y: u32,
        dw_x_size: u32,
        dw_y_size: u32,
        dw_x_count_chars: u32,
        dw_y_count_chars: u32,
        dw_fill_attribute: u32,
        dw_flags: u32,
        w_show_window: u16,
        cb_reserved2: u16,
        lp_reserved2: *mut u8,
        h_std_input: Handle,
        h_std_output: Handle,
        h_std_error: Handle,
    }

    #[repr(C)]
    struct StartupInfoExW {
        startup: StartupInfoW,
        attribute_list: *mut c_void,
    }

    #[repr(C)]
    struct ProcessInformation {
        process: Handle,
        thread: Handle,
        process_id: u32,
        thread_id: u32,
    }

    const EXTENDED_STARTUPINFO_PRESENT: u32 = 0x0008_0000;
    const PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE: usize = 0x0002_0016;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreatePipe(
            read_pipe: *mut Handle,
            write_pipe: *mut Handle,
            attributes: *const c_void,
            size: u32,
        ) -> i32;
        fn CloseHandle(handle: Handle) -> i32;
        fn ReadFile(
            file: Handle,
            buffer: *mut u8,
            to_read: u32,
            read: *mut u32,
            overlapped: *mut c_void,
        ) -> i32;
        fn WriteFile(
            file: Handle,
            buffer: *const u8,
            to_write: u32,
            written: *mut u32,
            overlapped: *mut c_void,
        ) -> i32;
        fn CreatePseudoConsole(
            size: Coord,
            input: Handle,
            output: Handle,
            flags: u32,
            console: *mut Hpcon,
        ) -> i32;
        fn ResizePseudoConsole(console: Hpcon, size: Coord) -> i32;
        fn ClosePseudoConsole(console: Hpcon);
        fn InitializeProcThreadAttributeList(
            list: *mut c_void,
            count: u32,
            flags: u32,
            size: *mut usize,
        ) -> i32;
        fn UpdateProcThreadAttribute(
            list: *mut c_void,
            flags: u32,
            attribute: usize,
            value: *const c_void,
            size: usize,
            previous: *mut c_void,
            return_size: *const usize,
        ) -> i32;
        fn DeleteProcThreadAttributeList(list: *mut c_void);
        fn CreateProcessW(
            application: *const u16,
            command_line: *mut u16,
            process_attributes: *const c_void,
            thread_attributes: *const c_void,
            inherit_handles: i32,
            creation_flags: u32,
            environment: *const c_void,
            current_directory: *const u16,
            startup_info: *const StartupInfoW,
            process_info: *mut ProcessInformation,
        ) -> i32;
        fn TerminateProcess(process: Handle, exit_code: u32) -> i32;
        fn WaitForSingleObject(handle: Handle, milliseconds: u32) -> u32;
    }

    pub struct InputHandle(pub usize);

    impl InputHandle {
        pub fn write(&self, bytes: &[u8]) {
            if self.0 == 0 || bytes.is_empty() {
                return;
            }
            let mut written = 0u32;
            unsafe {
                WriteFile(
                    self.0 as Handle,
                    bytes.as_ptr(),
                    bytes.len().min(u32::MAX as usize) as u32,
                    &mut written,
                    std::ptr::null_mut(),
                );
            }
        }
    }

    impl Drop for InputHandle {
        fn drop(&mut self) {
            if self.0 != 0 {
                unsafe {
                    CloseHandle(self.0 as Handle);
                }
            }
        }
    }

    pub struct PtyControl {
        console: usize,
        input_read: usize,
        output_write: usize,
        process: usize,
        thread: usize,
    }

    impl PtyControl {
        pub fn resize(&self, cols: u16, rows: u16) {
            if self.console != 0 {
                unsafe {
                    ResizePseudoConsole(
                        self.console as Hpcon,
                        Coord {
                            x: cols.max(1) as i16,
                            y: rows.max(1) as i16,
                        },
                    );
                }
            }
        }
    }

    impl Drop for PtyControl {
        fn drop(&mut self) {
            unsafe {
                if self.console != 0 {
                    ClosePseudoConsole(self.console as Hpcon);
                }
                if self.input_read != 0 {
                    CloseHandle(self.input_read as Handle);
                }
                if self.output_write != 0 {
                    CloseHandle(self.output_write as Handle);
                }
                if self.process != 0 {
                    TerminateProcess(self.process as Handle, 0);
                    WaitForSingleObject(self.process as Handle, 500);
                    CloseHandle(self.process as Handle);
                }
                if self.thread != 0 {
                    CloseHandle(self.thread as Handle);
                }
            }
        }
    }

    pub struct SpawnedPty {
        pub input: Arc<Mutex<InputHandle>>,
        pub control: Arc<PtyControl>,
    }

    pub fn spawn(
        command_line: &str,
        cwd: Option<&Path>,
        cols: u16,
        rows: u16,
        state: Arc<Mutex<TerminalEmulator>>,
        notifier: Option<RepaintHandle>,
    ) -> Result<SpawnedPty, String> {
        if command_line.trim().is_empty() {
            return Err("empty terminal command".into());
        }
        unsafe {
            let mut input_read: Handle = std::ptr::null_mut();
            let mut input_write: Handle = std::ptr::null_mut();
            let mut output_read: Handle = std::ptr::null_mut();
            let mut output_write: Handle = std::ptr::null_mut();
            if CreatePipe(&mut input_read, &mut input_write, std::ptr::null(), 0) == 0 {
                return Err("CreatePipe for terminal input failed".into());
            }
            if CreatePipe(&mut output_read, &mut output_write, std::ptr::null(), 0) == 0 {
                CloseHandle(input_read);
                CloseHandle(input_write);
                return Err("CreatePipe for terminal output failed".into());
            }
            let mut console: Hpcon = std::ptr::null_mut();
            let size = Coord {
                x: cols.max(1) as i16,
                y: rows.max(1) as i16,
            };
            let hr = CreatePseudoConsole(size, input_read, output_write, 0, &mut console);
            if hr < 0 || console.is_null() {
                CloseHandle(input_read);
                CloseHandle(input_write);
                CloseHandle(output_read);
                CloseHandle(output_write);
                return Err(format!("CreatePseudoConsole failed: 0x{hr:08x}"));
            }
            let mut attribute_size = 0usize;
            InitializeProcThreadAttributeList(std::ptr::null_mut(), 1, 0, &mut attribute_size);
            let words =
                (attribute_size + std::mem::size_of::<usize>() - 1) / std::mem::size_of::<usize>();
            let mut attribute_storage = vec![0usize; words.max(1)];
            let attribute_list = attribute_storage.as_mut_ptr() as *mut c_void;
            if InitializeProcThreadAttributeList(attribute_list, 1, 0, &mut attribute_size) == 0 {
                ClosePseudoConsole(console);
                CloseHandle(input_read);
                CloseHandle(input_write);
                CloseHandle(output_write);
                CloseHandle(output_read);
                return Err("InitializeProcThreadAttributeList failed".into());
            }
            let update = UpdateProcThreadAttribute(
                attribute_list,
                0,
                PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE,
                console as *const c_void,
                std::mem::size_of::<Hpcon>(),
                std::ptr::null_mut(),
                std::ptr::null(),
            );
            if update == 0 {
                DeleteProcThreadAttributeList(attribute_list);
                ClosePseudoConsole(console);
                CloseHandle(input_read);
                CloseHandle(input_write);
                CloseHandle(output_write);
                CloseHandle(output_read);
                return Err("UpdateProcThreadAttribute failed".into());
            }
            let mut startup: StartupInfoExW = std::mem::zeroed();
            startup.startup.cb = std::mem::size_of::<StartupInfoExW>() as u32;
            startup.startup.dw_flags = 0x0000_0100; // STARTF_USESTDHANDLES
            startup.attribute_list = attribute_list;
            let mut command: Vec<u16> = command_line.encode_utf16().collect();
            command.push(0);
            let cwd_wide: Option<Vec<u16>> = cwd.map(|path| {
                let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
                wide.push(0);
                wide
            });
            let mut process_info: ProcessInformation = std::mem::zeroed();
            let created = CreateProcessW(
                std::ptr::null(),
                command.as_mut_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                0,
                EXTENDED_STARTUPINFO_PRESENT,
                std::ptr::null(),
                cwd_wide
                    .as_ref()
                    .map_or(std::ptr::null(), |wide| wide.as_ptr()),
                &startup.startup,
                &mut process_info,
            );
            DeleteProcThreadAttributeList(attribute_list);
            drop(attribute_storage);
            if created == 0 {
                ClosePseudoConsole(console);
                CloseHandle(input_read);
                CloseHandle(input_write);
                CloseHandle(output_write);
                CloseHandle(output_read);
                return Err(format!("CreateProcessW failed for `{command_line}`"));
            }

            let input = Arc::new(Mutex::new(InputHandle(input_write as usize)));
            let control = Arc::new(PtyControl {
                console: console as usize,
                input_read: input_read as usize,
                output_write: output_write as usize,
                process: process_info.process as usize,
                thread: process_info.thread as usize,
            });
            let reader_state = Arc::clone(&state);
            let reader_input = Arc::clone(&input);
            let output_handle = output_read as usize;
            let _ = std::thread::Builder::new()
                .name("engawa-terminal".into())
                .spawn(move || {
                    let mut buffer = [0u8; 8192];
                    loop {
                        let mut read = 0u32;
                        let ok = ReadFile(
                            output_handle as Handle,
                            buffer.as_mut_ptr(),
                            buffer.len() as u32,
                            &mut read,
                            std::ptr::null_mut(),
                        );
                        if ok == 0 || read == 0 {
                            break;
                        }
                        let responses = {
                            let mut emulator = reader_state.lock().expect("terminal lock");
                            emulator.feed(&buffer[..read as usize]);
                            emulator.take_responses()
                        };
                        if !responses.is_empty()
                            && let Ok(input) = reader_input.lock()
                        {
                            input.write(&responses);
                        }
                        if let Some(handle) = &notifier {
                            handle.request_repaint();
                        }
                    }
                    if let Ok(mut emulator) = reader_state.lock() {
                        emulator.set_exited();
                    }
                    if let Some(handle) = &notifier {
                        handle.request_repaint();
                    }
                    CloseHandle(output_handle as Handle);
                });
            Ok(SpawnedPty { input, control })
        }
    }

    use std::os::windows::ffi::OsStrExt;
}

#[cfg(not(windows))]
mod pty {
    use super::*;

    pub struct InputHandle(pub usize);
    impl InputHandle {
        pub fn write(&self, _bytes: &[u8]) {}
    }
    pub struct PtyControl;
    impl PtyControl {
        pub fn resize(&self, _cols: u16, _rows: u16) {}
    }
    pub struct SpawnedPty {
        pub input: Arc<Mutex<InputHandle>>,
        pub control: Arc<PtyControl>,
    }
    pub fn spawn(
        _command_line: &str,
        _cwd: Option<&Path>,
        _cols: u16,
        _rows: u16,
        _state: Arc<Mutex<TerminalEmulator>>,
        _notifier: Option<RepaintHandle>,
    ) -> Result<SpawnedPty, String> {
        Err("terminal PTY backend is currently implemented for Windows ConPTY".into())
    }
}

// ---------------------------------------------------------------------------
// Terminal panel
// ---------------------------------------------------------------------------

pub struct TerminalPanel {
    state: Arc<Mutex<TerminalEmulator>>,
    input: Arc<Mutex<pty::InputHandle>>,
    control: Arc<pty::PtyControl>,
    command_line: String,
    title_override: Option<String>,
    cwd: PathBuf,
    last_cols: u16,
    last_rows: u16,
}

impl TerminalPanel {
    pub fn spawn(
        command_line: Option<String>,
        cwd: Option<PathBuf>,
        cols: u16,
        rows: u16,
        notifier: Option<RepaintHandle>,
    ) -> Result<Self, String> {
        let command_line = command_line
            .filter(|line| !line.trim().is_empty())
            .unwrap_or_else(default_shell_command);
        let cwd = cwd
            .filter(|path| path.is_dir())
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_else(|| PathBuf::from("."));
        let cols = cols.max(1);
        let rows = rows.max(1);
        let state = Arc::new(Mutex::new(TerminalEmulator::new(
            cols as usize,
            rows as usize,
        )));
        let spawned = pty::spawn(
            &command_line,
            Some(cwd.as_path()),
            cols,
            rows,
            Arc::clone(&state),
            notifier,
        )?;
        Ok(Self {
            state,
            input: spawned.input,
            control: spawned.control,
            command_line,
            title_override: None,
            cwd,
            last_cols: cols,
            last_rows: rows,
        })
    }

    pub fn command_line(&self) -> &str {
        &self.command_line
    }

    pub fn set_title_override(&mut self, title: Option<String>) {
        self.title_override = title
            .map(|title| title.trim().to_string())
            .filter(|title| !title.is_empty());
    }

    pub fn title_override(&self) -> Option<&str> {
        self.title_override.as_deref()
    }

    pub fn cwd(&self) -> &Path {
        &self.cwd
    }

    pub fn title(&self) -> String {
        let Ok(state) = self.state.lock() else {
            return "terminal".into();
        };
        let name = if let Some(title) = &self.title_override {
            title.clone()
        } else if !state.title().is_empty() {
            state.title().to_string()
        } else {
            terminal_program_name(&self.command_line)
        };
        if state.exited() {
            format!("{name} (exited)")
        } else {
            name
        }
    }

    pub fn plain_text(&self) -> String {
        self.state
            .lock()
            .map(|state| state.plain_text())
            .unwrap_or_default()
    }

    pub fn clear(&self) {
        if let Ok(mut state) = self.state.lock() {
            state.clear();
        }
    }

    pub fn scroll(&self, delta: i32) {
        if let Ok(mut state) = self.state.lock() {
            state.scroll_by(delta);
        }
    }

    pub fn scroll_page(&self, up: bool) {
        if let Ok(mut state) = self.state.lock() {
            state.scroll_page(up);
        }
    }

    pub fn scroll_to_top(&self) {
        if let Ok(mut state) = self.state.lock() {
            state.scroll_to_top();
        }
    }

    pub fn scroll_to_bottom(&self) {
        if let Ok(mut state) = self.state.lock() {
            state.scroll_to_bottom();
        }
    }

    pub fn alternate_screen(&self) -> bool {
        self.state
            .lock()
            .map(|state| state.using_alt)
            .unwrap_or(false)
    }

    pub fn has_scrollback(&self) -> bool {
        self.state
            .lock()
            .map(|state| !state.using_alt && !state.scrollback.is_empty())
            .unwrap_or(false)
    }

    pub fn history_offset(&self) -> usize {
        self.state
            .lock()
            .map(|state| state.view_offset)
            .unwrap_or(0)
    }

    pub fn scrollback_len(&self) -> usize {
        self.state
            .lock()
            .map(|state| state.scrollback.len())
            .unwrap_or(0)
    }

    pub fn resize(&mut self, cols: u16, rows: u16) {
        let cols = cols.max(1);
        let rows = rows.max(1);
        if cols == self.last_cols && rows == self.last_rows {
            return;
        }
        self.last_cols = cols;
        self.last_rows = rows;
        if let Ok(mut state) = self.state.lock() {
            state.resize(cols as usize, rows as usize);
        }
        self.control.resize(cols, rows);
    }

    pub fn write_bytes(&self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        if let Ok(mut state) = self.state.lock() {
            state.reset_view();
            state.clear_selection();
            state.clear_scrollbar_drag();
        }
        if let Ok(input) = self.input.lock() {
            input.write(bytes);
        }
    }

    /// Return selected text if any, otherwise the visible/scrollback screen.
    pub fn copy_text(&self) -> (String, bool) {
        let Ok(state) = self.state.lock() else {
            return (String::new(), false);
        };
        if let Some(selected) = state.selected_text() {
            (selected, true)
        } else {
            (state.plain_text(), false)
        }
    }

    pub fn handle_key(&self, key: KeyEvent) -> bool {
        let app_cursor = self
            .state
            .lock()
            .map(|state| state.app_cursor_keys())
            .unwrap_or(false);
        if let Some(bytes) = encode_key(key, app_cursor) {
            self.write_bytes(&bytes);
            true
        } else {
            false
        }
    }

    pub fn paste(&self, text: &str) {
        if text.is_empty() {
            return;
        }
        let bracketed = self
            .state
            .lock()
            .map(|state| state.bracketed_paste())
            .unwrap_or(false);
        let normalized = text.replace("\r\n", "\r").replace('\n', "\r");
        if bracketed {
            let mut bytes = Vec::with_capacity(normalized.len() + 12);
            bytes.extend_from_slice(b"\x1b[200~");
            bytes.extend_from_slice(normalized.as_bytes());
            bytes.extend_from_slice(b"\x1b[201~");
            self.write_bytes(&bytes);
        } else {
            self.write_bytes(normalized.as_bytes());
        }
    }

    pub fn mouse_reporting(&self) -> bool {
        self.state
            .lock()
            .map(|state| state.mouse_reporting())
            .unwrap_or(false)
    }

    pub fn handle_mouse(
        &self,
        m: MouseEvent,
        content: Rect,
        left_down: bool,
        right_down: bool,
    ) -> bool {
        if content.is_empty() {
            return false;
        }
        let mode = DragMode::from_buttons(left_down, right_down);
        let selection_mode = mode.selection_mode();
        let local_col = m.x.saturating_sub(content.x) as usize;
        let local_row = m.y.saturating_sub(content.y) as usize;
        let is_scrollbar_col = content.w > 1 && m.x == content.right().saturating_sub(1);
        let (reporting, mode_bits, sgr) = {
            let Ok(mut state) = self.state.lock() else {
                return false;
            };
            if state.scrollbar_drag.is_some() {
                match m.kind {
                    MouseKind::Drag(MouseButton::Left)
                    | MouseKind::Drag(MouseButton::Right)
                    | MouseKind::Move => {
                        state.update_scrollbar_drag(local_row, content.h as usize);
                        return true;
                    }
                    MouseKind::Down(_) => {
                        return true;
                    }
                    MouseKind::Up(_) => {
                        if !left_down && !right_down {
                            state.scrollbar_drag = None;
                        }
                        return true;
                    }
                    _ => {}
                }
            }
            let has_scrollback = !state.using_alt && !state.scrollback.is_empty();
            if has_scrollback
                && is_scrollbar_col
                && left_down != right_down
                && matches!(
                    m.kind,
                    MouseKind::Down(MouseButton::Left) | MouseKind::Down(MouseButton::Right)
                )
            {
                let mode = if left_down {
                    DragMode::Left
                } else {
                    DragMode::Right
                };
                state.begin_scrollbar_drag(mode, local_row, content.h as usize);
                return true;
            }
            let reporting = state.mouse_reporting() && !m.shift;
            if state.selecting || !reporting {
                match m.kind {
                    MouseKind::Down(MouseButton::Left) | MouseKind::Down(MouseButton::Right) => {
                        let (line, col) = state.selection_position(local_row, local_col);
                        if state.selecting {
                            state.update_selection_with_mode(line, col, selection_mode);
                        } else {
                            state.begin_selection(line, col, selection_mode);
                        }
                        return true;
                    }
                    MouseKind::Drag(MouseButton::Left)
                    | MouseKind::Drag(MouseButton::Right)
                    | MouseKind::Move => {
                        if state.selecting {
                            let (line, col) = state.selection_position(local_row, local_col);
                            state.update_selection_with_mode(line, col, selection_mode);
                            return true;
                        }
                    }
                    MouseKind::Up(MouseButton::Left)
                    | MouseKind::Up(MouseButton::Middle)
                    | MouseKind::Up(MouseButton::Right)
                        if state.selecting =>
                    {
                        let (line, col) = state.selection_position(local_row, local_col);
                        state.update_selection(line, col);
                        if !left_down && !right_down {
                            state.finish_selection();
                        }
                        return true;
                    }
                    _ => {}
                }
            }
            if !reporting {
                return false;
            }
            (reporting, state.mouse_mode(), state.mouse_sgr())
        };
        if !reporting {
            return false;
        }
        let mode = mode_bits;
        let col = local_col.saturating_add(1) as u16;
        let row = local_row.saturating_add(1) as u16;
        let (button, press) = match m.kind {
            MouseKind::Down(MouseButton::Left) => (0u8, true),
            MouseKind::Down(MouseButton::Middle) => (1u8, true),
            MouseKind::Down(MouseButton::Right) => (2u8, true),
            MouseKind::Up(MouseButton::Left)
            | MouseKind::Up(MouseButton::Middle)
            | MouseKind::Up(MouseButton::Right) => (3u8, false),
            MouseKind::Drag(MouseButton::Left) => (32u8, true),
            MouseKind::Drag(MouseButton::Middle) => (33u8, true),
            MouseKind::Drag(MouseButton::Right) => (34u8, true),
            MouseKind::Move => {
                if mode & 4 == 0 {
                    return false;
                }
                (35u8, true)
            }
            MouseKind::ScrollUp => (64u8, true),
            MouseKind::ScrollDown => (65u8, true),
            MouseKind::ScrollLeft => (66u8, true),
            MouseKind::ScrollRight => (67u8, true),
        };
        let mods = u8::from(m.shift) | (u8::from(m.alt) << 1) | (u8::from(m.ctrl) << 2);
        let mut code = button.saturating_add(mods);
        if !press {
            code = code.saturating_add(3);
        }
        let sequence = if sgr {
            format!(
                "\x1b[<{};{};{}{}",
                code,
                col,
                row,
                if press { 'M' } else { 'm' }
            )
        } else {
            let mut bytes = vec![0x1b, b'[', b'M'];
            bytes.push(32u8.saturating_add(code));
            bytes.push(32u8.saturating_add(col.min(223) as u8));
            bytes.push(32u8.saturating_add(row.min(223) as u8));
            return self.write_and_true(&bytes);
        };
        self.write_bytes(sequence.as_bytes());
        true
    }

    fn write_and_true(&self, bytes: &[u8]) -> bool {
        self.write_bytes(bytes);
        true
    }

    pub fn render(
        &mut self,
        view: &mut View<'_>,
        rect: Rect,
        palette: &ThemePalette,
        focused: bool,
        ticks: u64,
    ) {
        if rect.is_empty() {
            return;
        }
        self.resize(rect.w, rect.h);
        let Ok(state) = self.state.lock() else {
            return;
        };
        let base = Style::new().fg(palette.text).bg(palette.background);
        view.fill_style(rect, base);
        let rows = rect.h as usize;
        let cols = rect.w as usize;
        let emu_rows = state.rows;
        let emu_cols = state.cols;
        let view_offset = state.view_offset.min(state.scrollback.len());
        let scrollback_len = state.scrollback.len();
        let start_virtual = if state.using_alt {
            0
        } else {
            (scrollback_len + emu_rows.saturating_sub(rows)).saturating_sub(view_offset)
        };
        for screen_row in 0..rows {
            if screen_row >= emu_rows {
                break;
            }
            let virtual_line = start_virtual + screen_row;
            let line: Option<&Vec<Cell>> = if state.using_alt {
                state.active_screen().get(screen_row)
            } else if virtual_line < scrollback_len {
                state.scrollback.get(virtual_line)
            } else {
                state.active_screen().get(virtual_line - scrollback_len)
            };
            let Some(line) = line else {
                continue;
            };
            let selected_cols = state.selection_cols(virtual_line);
            let y = rect.y + screen_row as u16;
            let mut col = 0usize;
            let mut run = String::new();
            let mut run_style: Option<Style> = None;
            let mut run_start = 0u16;
            let flush = |view: &mut View<'_>, x: u16, text: &str, style: Style| {
                if !text.is_empty() && x < rect.w {
                    view.print(rect.x.saturating_add(x), y, text, style);
                }
            };
            while col < cols {
                let cell = line.get(col).copied().unwrap_or_default();
                if cell.ch == '\0' {
                    col += 1;
                    continue;
                }
                let mut style = terminal_cell_style(cell.style);
                if let Some((sel_start, sel_end)) = selected_cols
                    && col >= sel_start
                    && col <= sel_end
                {
                    style.fg = palette.strong;
                    style.bg = palette.accent_bg;
                }
                if run_style != Some(style) {
                    if let Some(prev) = run_style.take() {
                        flush(view, run_start, &run, prev);
                    }
                    run.clear();
                    run_style = Some(style);
                    run_start = col as u16;
                }
                run.push(cell.ch);
                let width = usize::from(char_width(cell.ch).max(1));
                col += width;
            }
            if let Some(style) = run_style {
                flush(view, run_start, &run, style);
            }
        }
        // Cursor.
        if focused
            && view_offset == 0
            && state.cursor_visible
            && !state.exited
            && state.cursor_x < emu_cols
            && state.cursor_y < emu_rows
            && state.cursor_y < rows
            && state.cursor_x < cols
        {
            let blink = (ticks / 6).is_multiple_of(2);
            if blink {
                let cx = rect.x + state.cursor_x as u16;
                let cy = rect.y + state.cursor_y as u16;
                let cell = state
                    .active_screen()
                    .get(state.cursor_y)
                    .and_then(|row| row.get(state.cursor_x))
                    .copied()
                    .unwrap_or_default();
                let glyph = if cell.ch == '\0' || cell.ch == ' ' {
                    " ".to_string()
                } else {
                    cell.ch.to_string()
                };
                let cursor_style = terminal_cursor_style(cell.style);
                view.print(cx, cy, &glyph, cursor_style);
            }
        }
        // Scrollback scrollbar on the right edge.
        if !state.using_alt && scrollback_len > 0 && rect.w > 1 {
            let mut scroll = ScrollState::with_len(scrollback_len + emu_rows);
            scroll.set_viewport(rect.h);
            scroll.scroll_to(start_virtual);
            let lane = Rect::new(rect.right().saturating_sub(1), rect.y, 1, rect.h);
            let style = palette.scrollbar_style();
            scroll.draw_scrollbar(view, lane, &style);
        }
    }
}

fn terminal_cell_style(style: TermStyle) -> Style {
    let mut out = Style::new()
        .fg(style.fg.to_canvat())
        .bg(style.bg.to_canvat());
    if style.bold {
        out = out.bold();
    }
    if style.dim {
        out = out.dim();
    }
    if style.italic {
        out = out.italic();
    }
    if style.underline {
        out = out.underline();
    }
    if style.reversed {
        out = out.reversed();
    }
    out
}

fn terminal_cursor_style(cell_style: TermStyle) -> Style {
    let base = terminal_cell_style(cell_style);
    Style::new().fg(base.fg).bg(base.bg).with_mods(
        base.mods
            .union(canvat::Mods::BOLD)
            .union(canvat::Mods::REVERSED),
    )
}

fn terminal_program_name(command_line: &str) -> String {
    let trimmed = command_line.trim();
    if trimmed.is_empty() {
        return "terminal".into();
    }
    let first = if let Some(rest) = trimmed.strip_prefix('"') {
        rest.split('"').next().unwrap_or(rest)
    } else {
        trimmed.split_whitespace().next().unwrap_or(trimmed)
    };
    Path::new(first)
        .file_stem()
        .map(|name| name.to_string_lossy().to_string())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "terminal".into())
}

fn explicit_term_command(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

pub fn default_shell_command() -> String {
    if let Some(term) = explicit_term_command(std::env::var("ENGAWA_TERM").ok().as_deref()) {
        return term;
    }
    #[cfg(windows)]
    {
        let comspec = std::env::var("COMSPEC").unwrap_or_else(|_| "cmd.exe".into());
        if comspec.contains(' ') && !comspec.starts_with('"') {
            format!("\"{comspec}\" /K")
        } else {
            format!("{comspec} /K")
        }
    }
    #[cfg(not(windows))]
    {
        std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".into())
    }
}

/// Strip ANSI/VT escape sequences and apply simple carriage-return/backspace
/// line semantics for plain-text output panels.
pub fn sanitize_terminal_text(input: &str) -> String {
    let chars: Vec<char> = input.chars().collect();
    let mut lines: Vec<Vec<char>> = vec![Vec::new()];
    let mut line_index = 0usize;
    let mut column = 0usize;
    let mut index = 0usize;
    let put_char = |lines: &mut Vec<Vec<char>>, line_index: usize, column: usize, ch: char| {
        let line = &mut lines[line_index];
        while line.len() < column {
            line.push(' ');
        }
        if column < line.len() {
            line[column] = ch;
        } else {
            line.push(ch);
        }
    };
    while index < chars.len() {
        let ch = chars[index];
        if ch == '\x1b' {
            index += 1;
            if index >= chars.len() {
                break;
            }
            match chars[index] {
                '[' => {
                    index += 1;
                    while index < chars.len() {
                        let code = chars[index];
                        index += 1;
                        if ('\x40'..='\x7e').contains(&code) {
                            break;
                        }
                    }
                }
                ']' | 'P' | '^' | '_' | 'X' => {
                    index += 1;
                    while index < chars.len() {
                        if chars[index] == '\x07' {
                            index += 1;
                            break;
                        }
                        if chars[index] == '\x1b'
                            && index + 1 < chars.len()
                            && chars[index + 1] == '\\'
                        {
                            index += 2;
                            break;
                        }
                        index += 1;
                    }
                }
                '(' | ')' | '*' | '+' => {
                    index = (index + 2).min(chars.len());
                }
                _ => index += 1,
            }
            continue;
        }
        match ch {
            '\r' => {
                column = 0;
                index += 1;
            }
            '\n' => {
                lines.push(Vec::new());
                line_index += 1;
                column = 0;
                index += 1;
            }
            '\x08' => {
                column = column.saturating_sub(1);
                index += 1;
            }
            '\t' => {
                let next = (column / 8 + 1) * 8;
                while column < next {
                    put_char(&mut lines, line_index, column, ' ');
                    column += 1;
                }
                index += 1;
            }
            c if c.is_control() => {
                index += 1;
            }
            _ => {
                put_char(&mut lines, line_index, column, ch);
                column += 1;
                index += 1;
            }
        }
    }
    let mut out: Vec<String> = lines
        .into_iter()
        .map(|line| line.into_iter().collect::<String>().trim_end().to_string())
        .collect();
    while out.last().is_some_and(|line| line.is_empty()) {
        out.pop();
    }
    out.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row_text(emu: &TerminalEmulator, row: usize) -> String {
        emu.active_screen()
            .get(row)
            .map(|line| line_text(line))
            .unwrap_or_default()
    }

    #[test]
    fn emulator_handles_cursor_erase_scroll_alt_and_osc() {
        let mut emu = TerminalEmulator::new(10, 4);
        emu.feed(b"hello\r\nworld");
        assert_eq!(row_text(&emu, 0), "hello");
        assert_eq!(row_text(&emu, 1), "world");
        assert_eq!((emu.cursor_x, emu.cursor_y), (5, 1));
        emu.feed(b"\x1b[2;3Habc");
        assert_eq!(row_text(&emu, 1), "woabc");
        emu.feed(b"\x1b[1;1H\x1b[0K");
        assert_eq!(row_text(&emu, 0), "");
        emu.feed(b"\x1b[31;1mR\x1b[0m");
        assert_eq!(emu.active_screen()[0][0].style.fg, TermColor::Indexed(1));
        assert!(emu.active_screen()[0][0].style.bold);
        emu.feed(b"\x1b]0;My Shell\x07");
        assert_eq!(emu.title(), "My Shell");
        emu.feed(b"\x1b[?1049hALT\x1b[?1049l");
        assert!(!emu.using_alt);
        assert_eq!(row_text(&emu, 0), "R");
        emu.feed(b"\x1b[6n");
        assert_eq!(emu.take_responses(), b"\x1b[1;2R");
    }

    #[test]
    fn emulator_wraps_and_scrolls_with_scrollback() {
        let mut emu = TerminalEmulator::new(5, 2);
        emu.feed(b"12345");
        emu.feed(b"6");
        assert_eq!(row_text(&emu, 0), "12345");
        assert_eq!(row_text(&emu, 1), "6");
        emu.feed(b"\r\n7\r\n8");
        assert_eq!(row_text(&emu, 0), "7");
        assert_eq!(row_text(&emu, 1), "8");
        assert_eq!(emu.scrollback.len(), 2);
        assert_eq!(line_text(&emu.scrollback[0]), "12345");
        emu.scroll_by(-1);
        assert_eq!(emu.view_offset, 1);
        emu.scroll_page(true);
        assert_eq!(emu.view_offset, 2);
        emu.scroll_to_top();
        assert_eq!(emu.view_offset, 2);
        emu.scroll_to_bottom();
        assert_eq!(emu.view_offset, 0);
        emu.scroll_to_scrollbar_position(0, 2);
        assert_eq!(emu.view_offset, 2);
        emu.scroll_to_scrollbar_position(1, 2);
        assert_eq!(emu.view_offset, 0);
        emu.view_offset = 0;
        emu.begin_scrollbar_drag(DragMode::Right, 1, 2);
        emu.update_scrollbar_drag(0, 2);
        assert_eq!(emu.view_offset, 2);
        emu.scrollbar_drag = None;
        assert_eq!(emu.view_offset, 2);
    }

    #[test]
    fn emulator_extracts_selected_text_and_clears_on_click() {
        let mut emu = TerminalEmulator::new(10, 4);
        emu.feed(b"hello\r\nworld");
        emu.begin_selection(0, 1, SelectionMode::Chars);
        emu.update_selection(1, 2);
        emu.finish_selection();
        assert_eq!(emu.selected_text().as_deref(), Some("ello\nwor"));
        emu.begin_selection(3, 4, SelectionMode::Chars);
        emu.finish_selection();
        assert_eq!(emu.selected_text(), None);
        // Right-button drag selects whole lines.
        emu.begin_selection(0, 2, SelectionMode::Lines);
        emu.update_selection(1, 4);
        emu.finish_selection();
        assert_eq!(emu.selected_text().as_deref(), Some("hello\nworld"));
        // Left+right chord drag selects a rectangular block, and the block
        // mode stays active until both buttons are released even if the final
        // drag event reports only one button.
        emu.begin_selection(0, 1, SelectionMode::Block);
        emu.update_selection_with_mode(1, 3, SelectionMode::Chars);
        emu.finish_selection();
        assert_eq!(emu.selected_text().as_deref(), Some("ell\norl"));
    }

    #[test]
    fn terminal_cursor_keeps_reverse_video_modifier() {
        let style = terminal_cursor_style(TermStyle::default());
        assert!(style.mods.contains(canvat::Mods::REVERSED));
        assert!(style.mods.contains(canvat::Mods::BOLD));
    }

    #[test]
    fn sanitizer_strips_ansi_and_applies_carriage_returns() {
        assert_eq!(
            sanitize_terminal_text("\x1b[31;1merror\x1b[0m ok\r\nnext"),
            "error ok\nnext"
        );
        assert_eq!(
            sanitize_terminal_text("progress 10%\rprogress 50%\rdone        \x1b[K"),
            "done"
        );
        assert_eq!(sanitize_terminal_text("a\x1b]0;title\x07b"), "ab");
    }

    #[test]
    fn key_encoding_matches_common_terminal_sequences() {
        let key = |key, ctrl, alt, shift| KeyEvent {
            key,
            ctrl,
            alt,
            shift,
        };
        assert_eq!(
            encode_key(key(Key::Char('c'), true, false, false), false),
            Some(vec![3])
        );
        assert_eq!(
            encode_key(key(Key::Char('x'), false, false, false), false),
            Some(vec![b'x'])
        );
        assert_eq!(
            encode_key(key(Key::Up, false, false, false), false),
            Some(b"\x1b[A".to_vec())
        );
        assert_eq!(
            encode_key(key(Key::Up, false, false, false), true),
            Some(b"\x1bOA".to_vec())
        );
        assert_eq!(
            encode_key(key(Key::Delete, false, false, false), false),
            Some(b"\x1b[3~".to_vec())
        );
        assert_eq!(
            encode_key(key(Key::Enter, false, false, false), false),
            Some(vec![b'\r'])
        );
    }

    #[cfg(windows)]
    #[test]
    fn conpty_render_changes_when_scrolled() {
        let palette = canvat::Theme::orange().palette;
        let mut session = TerminalPanel::spawn(
            Some("cmd.exe /C \"for /L %i in (1,1,80) do @echo line-%i\"".into()),
            None,
            50,
            10,
            None,
        )
        .expect("spawn render terminal");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while std::time::Instant::now() < deadline {
            if session
                .state
                .lock()
                .map(|state| state.scrollback.len() >= 20)
                .unwrap_or(false)
            {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        let render = |session: &mut TerminalPanel| {
            let mut screen = canvat::Buffer::new(50, 10);
            let mut view = screen.view();
            session.render(&mut view, Rect::new(0, 0, 50, 10), &palette, true, 0);
            (0..10)
                .map(|y| (0..50).map(|x| screen.cell(x, y).ch).collect::<String>())
                .collect::<Vec<_>>()
                .join("\n")
        };
        let before = render(&mut session);
        session.scroll(-3);
        let after = render(&mut session);
        assert_ne!(before, after);
    }

    #[cfg(windows)]
    #[test]
    fn conpty_scrollback_supports_wheel_scrolling() {
        let session = TerminalPanel::spawn(
            Some("cmd.exe /C \"for /L %i in (1,1,80) do @echo line-%i\"".into()),
            None,
            80,
            10,
            None,
        )
        .expect("spawn scrollback terminal");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while std::time::Instant::now() < deadline {
            if session
                .state
                .lock()
                .map(|state| state.scrollback.len() >= 20)
                .unwrap_or(false)
            {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        assert!(
            session.plain_text().contains("line-1"),
            "early history should be present"
        );
        session.scroll(-3);
        assert_eq!(
            session.state.lock().unwrap().view_offset,
            3,
            "wheel up should scroll into history"
        );
        session.scroll(3);
        assert_eq!(
            session.state.lock().unwrap().view_offset,
            0,
            "wheel down should return to bottom"
        );
    }

    #[cfg(windows)]
    #[test]
    fn conpty_runs_command_and_reads_output() {
        let session = TerminalPanel::spawn(
            Some("cmd.exe /C echo terminal-protocol-ok".into()),
            None,
            80,
            24,
            None,
        )
        .expect("spawn conpty");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let mut text = String::new();
        while std::time::Instant::now() < deadline {
            text = session.plain_text();
            if text.contains("terminal-protocol-ok") {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        assert!(
            text.contains("terminal-protocol-ok"),
            "ConPTY output not observed: {text:?}"
        );
    }

    #[test]
    fn explicit_term_override_ignores_blank_values() {
        assert_eq!(explicit_term_command(None), None);
        assert_eq!(explicit_term_command(Some("   ")), None);
        assert_eq!(
            explicit_term_command(Some(" pwsh -NoLogo ")),
            Some("pwsh -NoLogo".to_string())
        );
    }
}
