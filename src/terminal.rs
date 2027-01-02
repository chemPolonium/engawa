//! Terminal protocol support: Windows ConPTY backend, VT/ANSI screen emulator
//! and keyboard/mouse input encoding.
//!
//! The emulator implements the VT500/xterm control protocol: a UTF-8 aware
//! parser with C0/C1 controls, DEC/ANSI modes, scrolling and left/right
//! margins, origin/insert/wrap modes, tabs and tab stops, alternate screen
//! buffers with scrollback, DEC special graphics charset, wide/combining cell
//! handling, 256-color/truecolor SGR attributes, OSC titles/cwd/hyperlinks/
//! palette/colors/clipboard, DCS DECRQSS/XTGETTCAP queries, DA/DSR/DECRQM/
//! XTWINOPS replies, focus reporting, bracketed paste and X10/UTF-8/SGR/urxvt
//! mouse protocols. This is enough for shells, `vim`/`nvim`, `less`, `htop`/
//! `btop`, `tmux`, `git` and other full-screen terminal tools.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use canvat::{
    Color, Key, KeyEvent, MouseButton, MouseEvent, MouseKind, Rect, RepaintHandle, ScrollState,
    Style, ThemePalette, View, char_width,
};

const SCROLLBACK_LIMIT: usize = 2000;
const OSC_LIMIT: usize = 512 * 1024;
const CSI_LIMIT: usize = 256;
const DCS_LIMIT: usize = 64 * 1024;
const DEFAULT_FG: (u8, u8, u8) = (0xE6, 0xE4, 0xE8);
const DEFAULT_BG: (u8, u8, u8) = (0x0B, 0x0D, 0x11);
const CELL_PIXEL_WIDTH: f32 = 8.0;
const CELL_PIXEL_HEIGHT: f32 = 16.0;

const MOUSE_TRACK_1000: u16 = 1;
const MOUSE_TRACK_1002: u16 = 2;
const MOUSE_TRACK_1003: u16 = 4;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TermColor {
    #[default]
    Default,
    Indexed(u8),
    Rgb(u8, u8, u8),
}

impl TermColor {
    #[cfg(test)]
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
    underline_color: TermColor,
    bold: bool,
    dim: bool,
    italic: bool,
    underline: bool,
    blink: bool,
    reversed: bool,
    hidden: bool,
    strike: bool,
    overline: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Cell {
    ch: char,
    style: TermStyle,
    link: u16,
}

impl Default for Cell {
    fn default() -> Self {
        Self {
            ch: ' ',
            style: TermStyle::default(),
            link: 0,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Charset {
    #[default]
    Ascii,
    DecSpecial,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CursorShape {
    Block,
    Underline,
    Bar,
}

#[derive(Clone, Copy, Debug)]
struct SavedCursor {
    x: usize,
    y: usize,
    style: TermStyle,
    origin: bool,
    wrap_pending: bool,
    charsets: [Charset; 4],
    active_charset: usize,
}

impl Default for SavedCursor {
    fn default() -> Self {
        Self {
            x: 0,
            y: 0,
            style: TermStyle::default(),
            origin: false,
            wrap_pending: false,
            charsets: [Charset::Ascii; 4],
            active_charset: 0,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct MouseReportConfig {
    mode: u16,
    x10: bool,
    sgr: bool,
    utf8: bool,
    urxvt: bool,
    sgr_pixels: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StringKind {
    Dcs,
    Ignored,
}

#[derive(Default)]
enum ParseState {
    #[default]
    Normal,
    Esc,
    EscIntermediate(Vec<u8>),
    Csi(Vec<u8>),
    Osc(Vec<u8>),
    OscEsc(Vec<u8>),
    String {
        kind: StringKind,
        data: Vec<u8>,
    },
    StringEsc {
        kind: StringKind,
        data: Vec<u8>,
    },
}

#[derive(Clone, Debug, Default)]
struct CsiParams {
    groups: Vec<Vec<Option<i32>>>,
}

impl CsiParams {
    fn parse(raw: &[u8]) -> Self {
        let text = std::str::from_utf8(raw).unwrap_or("");
        if text.is_empty() {
            return Self::default();
        }
        let mut groups = Vec::new();
        for group in text.split(';') {
            let mut values = Vec::new();
            for part in group.split(':') {
                if part.is_empty() {
                    values.push(None);
                } else {
                    values.push(part.parse::<i32>().ok());
                }
            }
            groups.push(values);
        }
        Self { groups }
    }

    fn raw(&self, index: usize) -> Option<i32> {
        self.groups
            .get(index)
            .and_then(|group| group.first().copied().flatten())
    }

    fn param(&self, index: usize, default: i32) -> i32 {
        self.raw(index)
            .filter(|value| *value > 0)
            .unwrap_or(default)
    }

    fn count(&self, index: usize) -> usize {
        self.param(index, 1).max(1) as usize
    }

    fn mode_values(&self) -> Vec<i32> {
        self.groups
            .iter()
            .filter_map(|group| group.first().copied().flatten())
            .collect()
    }

    fn is_empty(&self) -> bool {
        self.groups.is_empty()
    }
}

pub struct TerminalEmulator {
    cols: usize,
    rows: usize,
    main_screen: Vec<Vec<Cell>>,
    alt_screen: Vec<Vec<Cell>>,
    using_alt: bool,
    cursor_x: usize,
    cursor_y: usize,
    main_saved_cursor: SavedCursor,
    alt_saved_cursor: SavedCursor,
    style: TermStyle,
    scroll_top: usize,
    scroll_bottom: usize,
    margin_left: usize,
    margin_right: usize,
    left_right_margin_mode: bool,
    origin_mode: bool,
    insert_mode: bool,
    newline_mode: bool,
    wrap_pending: bool,
    auto_wrap: bool,
    reverse_video: bool,
    cursor_visible: bool,
    cursor_blink: bool,
    cursor_shape: CursorShape,
    app_cursor_keys: bool,
    keypad_application: bool,
    modify_other_keys: u8,
    focus_reporting: bool,
    focused: bool,
    bracketed_paste: bool,
    mouse_mode: u16,
    mouse_x10: bool,
    mouse_sgr: bool,
    mouse_utf8: bool,
    mouse_urxvt: bool,
    mouse_sgr_pixels: bool,
    tab_stops: Vec<bool>,
    charsets: [Charset; 4],
    active_charset: usize,
    single_shift: Option<usize>,
    last_printed: Option<char>,
    palette_overrides: [Option<(u8, u8, u8)>; 256],
    default_fg_override: Option<(u8, u8, u8)>,
    default_bg_override: Option<(u8, u8, u8)>,
    cursor_color_override: Option<(u8, u8, u8)>,
    theme_fg: (u8, u8, u8),
    theme_bg: (u8, u8, u8),
    links: Vec<String>,
    current_link: u16,
    pending_clipboard: Option<String>,
    last_clipboard: Option<String>,
    reported_cwd: Option<String>,
    icon_title: String,
    saved_title: Option<String>,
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
    scrollbar_hovered: bool,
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
    start_y: f32,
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
            main_saved_cursor: SavedCursor::default(),
            alt_saved_cursor: SavedCursor::default(),
            style: TermStyle::default(),
            scroll_top: 0,
            scroll_bottom: rows - 1,
            margin_left: 0,
            margin_right: cols - 1,
            left_right_margin_mode: false,
            origin_mode: false,
            insert_mode: false,
            newline_mode: false,
            wrap_pending: false,
            auto_wrap: true,
            reverse_video: false,
            cursor_visible: true,
            cursor_blink: true,
            cursor_shape: CursorShape::Block,
            app_cursor_keys: false,
            keypad_application: false,
            modify_other_keys: 0,
            focus_reporting: false,
            focused: false,
            bracketed_paste: false,
            mouse_mode: 0,
            mouse_x10: false,
            mouse_sgr: false,
            mouse_utf8: false,
            mouse_urxvt: false,
            mouse_sgr_pixels: false,
            tab_stops: (0..cols).map(|index| index > 0 && index % 8 == 0).collect(),
            charsets: [Charset::Ascii; 4],
            active_charset: 0,
            single_shift: None,
            last_printed: None,
            palette_overrides: [None; 256],
            default_fg_override: None,
            default_bg_override: None,
            cursor_color_override: None,
            theme_fg: DEFAULT_FG,
            theme_bg: DEFAULT_BG,
            links: Vec::new(),
            current_link: 0,
            pending_clipboard: None,
            last_clipboard: None,
            reported_cwd: None,
            icon_title: String::new(),
            saved_title: None,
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
            scrollbar_hovered: false,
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

    pub fn keypad_application(&self) -> bool {
        self.keypad_application
    }

    pub fn modify_other_keys(&self) -> u8 {
        self.modify_other_keys
    }

    pub fn bracketed_paste(&self) -> bool {
        self.bracketed_paste
    }

    pub fn focus_reporting(&self) -> bool {
        self.focus_reporting
    }

    pub fn mouse_reporting(&self) -> bool {
        self.mouse_x10 || self.mouse_mode != 0
    }

    pub fn mouse_mode(&self) -> u16 {
        self.mouse_mode
    }

    pub fn mouse_sgr(&self) -> bool {
        self.mouse_sgr
    }

    fn mouse_config(&self) -> MouseReportConfig {
        MouseReportConfig {
            mode: self.mouse_mode,
            x10: self.mouse_x10,
            sgr: self.mouse_sgr,
            utf8: self.mouse_utf8,
            urxvt: self.mouse_urxvt,
            sgr_pixels: self.mouse_sgr_pixels,
        }
    }

    pub fn set_exited(&mut self) {
        self.exited = true;
    }

    pub fn set_theme_colors(&mut self, fg: (u8, u8, u8), bg: (u8, u8, u8)) {
        self.theme_fg = fg;
        self.theme_bg = bg;
    }

    pub fn set_focus(&mut self, focused: bool) -> Option<Vec<u8>> {
        if self.focused == focused {
            return None;
        }
        self.focused = focused;
        if self.focus_reporting {
            Some(if focused { b"\x1b[I" } else { b"\x1b[O" }.to_vec())
        } else {
            None
        }
    }

    pub fn take_clipboard_request(&mut self) -> Option<String> {
        self.pending_clipboard.take()
    }

    pub fn reported_cwd(&self) -> Option<&str> {
        self.reported_cwd.as_deref()
    }

    pub fn resize(&mut self, cols: usize, rows: usize) {
        let cols = cols.max(1);
        let rows = rows.max(1);
        if cols == self.cols && rows == self.rows {
            return;
        }
        let old_cols = self.cols;
        let old_rows = self.rows;
        if rows < old_rows {
            let overflow = old_rows - rows;
            let shift = if self.using_alt {
                0
            } else {
                overflow.min(self.cursor_y)
            };
            if shift > 0 {
                for _ in 0..shift {
                    if let Some(line) = self.main_screen.first().cloned() {
                        self.main_screen.remove(0);
                        self.scrollback.push_back(line);
                    }
                }
                while self.scrollback.len() > SCROLLBACK_LIMIT {
                    self.scrollback.pop_front();
                }
                self.cursor_y = self.cursor_y.saturating_sub(shift);
                self.main_saved_cursor.y = self.main_saved_cursor.y.saturating_sub(shift);
                if self.view_offset > 0 {
                    self.view_offset = (self.view_offset + shift).min(self.scrollback.len());
                }
            }
        }
        resize_grid(&mut self.main_screen, cols, rows);
        resize_grid(&mut self.alt_screen, cols, rows);
        self.cols = cols;
        self.rows = rows;
        let mut tabs = vec![false; cols];
        for (index, stop) in tabs.iter_mut().enumerate() {
            *stop = self
                .tab_stops
                .get(index)
                .copied()
                .unwrap_or(index > 0 && index % 8 == 0);
        }
        self.tab_stops = tabs;
        self.scroll_top = 0;
        self.scroll_bottom = rows - 1;
        self.margin_left = 0;
        self.margin_right = cols - 1;
        self.left_right_margin_mode = false;
        self.cursor_x = self.cursor_x.min(cols - 1);
        self.cursor_y = self.cursor_y.min(rows - 1);
        if cols != old_cols {
            self.wrap_pending = false;
        }
        self.main_saved_cursor.x = self.main_saved_cursor.x.min(cols - 1);
        self.main_saved_cursor.y = self.main_saved_cursor.y.min(rows - 1);
        self.alt_saved_cursor.x = self.alt_saved_cursor.x.min(cols - 1);
        self.alt_saved_cursor.y = self.alt_saved_cursor.y.min(rows - 1);
        self.view_offset = self.view_offset.min(self.scrollback.len());
        self.selection = None;
        self.selecting = false;
        self.scrollbar_drag = None;
        self.scrollbar_hovered = false;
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

    fn scroll_to_scrollbar_position(&mut self, local_y: f32, viewport_height: usize) {
        if self.using_alt || self.scrollback.is_empty() {
            return;
        }
        let max_start = self.scrollback.len();
        let viewport = viewport_height.max(1);
        let start = if viewport <= 1 {
            max_start
        } else {
            let max_y = (viewport - 1) as f32;
            let fraction = local_y.clamp(0.0, max_y) / max_y;
            (fraction * max_start as f32).round() as usize
        };
        self.view_offset = max_start.saturating_sub(start);
    }

    fn begin_scrollbar_drag(&mut self, mode: DragMode, local_y: f32, viewport_height: usize) {
        self.clear_selection();
        self.scrollbar_drag = Some(ScrollbarDragState {
            mode,
            start_y: local_y,
            start_offset: self.view_offset,
        });
        self.update_scrollbar_drag(local_y, viewport_height);
    }

    fn update_scrollbar_drag(&mut self, local_y: f32, viewport_height: usize) {
        let Some(drag) = self.scrollbar_drag else {
            return;
        };
        match drag.mode {
            DragMode::Left => self.scroll_to_scrollbar_position(local_y, viewport_height),
            DragMode::Right => {
                if self.using_alt {
                    return;
                }
                let delta = (local_y - drag.start_y) as f64 * 3.0;
                let offset = (drag.start_offset as f64 - delta)
                    .round()
                    .clamp(0.0, self.scrollback.len() as f64) as usize;
                self.view_offset = offset;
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
        self.wrap_pending = false;
        self.clear_wide_conflicts_reset();
        let screen = self.active_screen_mut();
        for row in screen.iter_mut() {
            for cell in row.iter_mut() {
                *cell = Cell::default();
            }
        }
        self.cursor_x = 0;
        self.cursor_y = 0;
    }

    fn clear_wide_conflicts_reset(&mut self) {}

    fn clear_selection(&mut self) {
        self.selection = None;
        self.selecting = false;
    }

    fn clear_scrollbar_drag(&mut self) {
        self.scrollbar_drag = None;
        self.scrollbar_hovered = false;
    }

    fn clear_scrollbar_hover(&mut self) {
        self.scrollbar_hovered = false;
    }

    pub fn cancel_pointer_drag(&mut self) -> bool {
        if let Some(drag) = self.scrollbar_drag.take() {
            self.view_offset = drag.start_offset;
            self.selecting = false;
            self.scrollbar_hovered = false;
            return true;
        }
        if self.selecting {
            self.clear_selection();
            return true;
        }
        false
    }

    pub fn pointer_drag_kind(&self) -> Option<&'static str> {
        if self.scrollbar_drag.is_some() {
            Some("scrollbar")
        } else if self.selecting {
            Some("selection")
        } else {
            None
        }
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
        if !self.using_alt {
            for line in &self.scrollback {
                lines.push(line_text(line));
            }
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

    fn current_saved_mut(&mut self) -> &mut SavedCursor {
        if self.using_alt {
            &mut self.alt_saved_cursor
        } else {
            &mut self.main_saved_cursor
        }
    }

    fn current_saved(&self) -> &SavedCursor {
        if self.using_alt {
            &self.alt_saved_cursor
        } else {
            &self.main_saved_cursor
        }
    }

    fn feed_byte(&mut self, byte: u8) {
        let state = std::mem::take(&mut self.parser);
        match state {
            ParseState::Normal => self.feed_normal(byte),
            ParseState::Esc => self.feed_esc(byte),
            ParseState::EscIntermediate(mut buffer) => {
                if byte == 0x1b {
                    self.parser = ParseState::Esc;
                } else if (0x20..=0x2f).contains(&byte) {
                    if buffer.len() < 8 {
                        buffer.push(byte);
                    }
                    self.parser = ParseState::EscIntermediate(buffer);
                } else {
                    self.finish_esc_intermediate(&buffer, byte);
                }
            }
            ParseState::Csi(mut buffer) => {
                if (0x40..=0x7e).contains(&byte) {
                    self.execute_csi(&buffer, byte);
                } else if byte == 0x1b {
                    self.parser = ParseState::Esc;
                } else if byte == 0x18 || byte == 0x1a {
                    self.parser = ParseState::Normal;
                } else if byte < 0x20 {
                    self.execute_control(byte);
                    self.parser = ParseState::Csi(buffer);
                } else if (0x20..=0x3f).contains(&byte) {
                    if buffer.len() < CSI_LIMIT {
                        buffer.push(byte);
                    }
                    self.parser = ParseState::Csi(buffer);
                } else {
                    self.parser = ParseState::Csi(buffer);
                }
            }
            ParseState::Osc(mut buffer) => {
                if byte == 0x07 {
                    self.finish_osc(&buffer);
                } else if byte == 0x1b {
                    self.parser = ParseState::OscEsc(buffer);
                } else {
                    if buffer.len() < OSC_LIMIT {
                        buffer.push(byte);
                    }
                    self.parser = ParseState::Osc(buffer);
                }
            }
            ParseState::OscEsc(mut buffer) => {
                if byte == b'\\' {
                    self.finish_osc(&buffer);
                } else {
                    if buffer.len() + 2 <= OSC_LIMIT {
                        buffer.push(0x1b);
                        buffer.push(byte);
                    }
                    self.parser = ParseState::Osc(buffer);
                }
            }
            ParseState::String { kind, mut data } => {
                if byte == 0x1b {
                    self.parser = ParseState::StringEsc { kind, data };
                } else {
                    if data.len() < DCS_LIMIT {
                        data.push(byte);
                    }
                    self.parser = ParseState::String { kind, data };
                }
            }
            ParseState::StringEsc { kind, mut data } => {
                if byte == b'\\' {
                    self.finish_string(kind, &data);
                } else {
                    if data.len() + 2 <= DCS_LIMIT {
                        data.push(0x1b);
                        data.push(byte);
                    }
                    self.parser = ParseState::String { kind, data };
                }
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
                return;
            }
            self.utf8_pending.clear();
            self.utf8_needed = 0;
        }
        match byte {
            0x1b => self.parser = ParseState::Esc,
            0x20..=0x7e => self.print_char(byte as char),
            0x80..=0x9f => self.handle_c1(byte),
            0xa0..=0xff => {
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
            _ => self.execute_control(byte),
        }
    }

    fn handle_c1(&mut self, byte: u8) {
        match byte {
            0x84 => self.line_feed(),
            0x85 => {
                self.cursor_x = 0;
                self.line_feed();
            }
            0x88 => self.set_tab_stop(),
            0x8d => self.reverse_index(),
            0x8e => self.single_shift = Some(2),
            0x8f => self.single_shift = Some(3),
            0x90 => {
                self.parser = ParseState::String {
                    kind: StringKind::Dcs,
                    data: Vec::new(),
                };
            }
            0x9b => self.parser = ParseState::Csi(Vec::new()),
            0x9d => self.parser = ParseState::Osc(Vec::new()),
            0x98 | 0x9e | 0x9f => {
                self.parser = ParseState::String {
                    kind: StringKind::Ignored,
                    data: Vec::new(),
                };
            }
            0x9c => {}
            _ => {}
        }
    }

    fn execute_control(&mut self, byte: u8) {
        match byte {
            0x07 => {}
            0x08 => {
                self.wrap_pending = false;
                if self.left_right_margin_mode && self.cursor_x == self.margin_left {
                    // Stop at the left margin.
                } else {
                    self.cursor_x = self.cursor_x.saturating_sub(1);
                }
            }
            0x09 => {
                self.wrap_pending = false;
                self.cursor_x = self.next_tab_stop(self.cursor_x);
            }
            0x0a..=0x0c => {
                self.wrap_pending = false;
                self.line_feed();
                if self.newline_mode {
                    self.cursor_x = self.carriage_return_column();
                }
            }
            0x0d => {
                self.wrap_pending = false;
                self.cursor_x = self.carriage_return_column();
            }
            0x0e => self.active_charset = 1,
            0x0f => self.active_charset = 0,
            _ => {}
        }
    }

    fn carriage_return_column(&self) -> usize {
        if self.left_right_margin_mode
            && self.cursor_x >= self.margin_left
            && self.cursor_x <= self.margin_right
        {
            self.margin_left
        } else {
            0
        }
    }

    fn next_tab_stop(&self, from: usize) -> usize {
        let right = self.horizontal_right_for(from);
        for index in (from + 1)..=right {
            if self.tab_stops.get(index).copied().unwrap_or(false) {
                return index;
            }
        }
        right
    }

    fn previous_tab_stop(&self, from: usize) -> usize {
        let left = self.horizontal_left_for(from);
        if from == 0 {
            return left;
        }
        for index in (left..from).rev() {
            if self.tab_stops.get(index).copied().unwrap_or(false) {
                return index;
            }
        }
        left
    }

    fn set_tab_stop(&mut self) {
        let col = self.cursor_x.min(self.cols.saturating_sub(1));
        if let Some(slot) = self.tab_stops.get_mut(col) {
            *slot = true;
        }
    }

    fn clear_tab_stop(&mut self, mode: i32) {
        match mode {
            0 => {
                let col = self.cursor_x.min(self.cols.saturating_sub(1));
                if let Some(slot) = self.tab_stops.get_mut(col) {
                    *slot = false;
                }
            }
            3 => self.tab_stops.fill(false),
            _ => {}
        }
    }

    fn horizontal_left_for(&self, x: usize) -> usize {
        if self.origin_mode {
            if self.left_right_margin_mode {
                self.margin_left
            } else {
                0
            }
        } else if self.left_right_margin_mode && x >= self.margin_left && x <= self.margin_right {
            self.margin_left
        } else {
            0
        }
    }

    fn horizontal_right_for(&self, x: usize) -> usize {
        if self.origin_mode {
            if self.left_right_margin_mode {
                self.margin_right
            } else {
                self.cols - 1
            }
        } else if self.left_right_margin_mode && x >= self.margin_left && x <= self.margin_right {
            self.margin_right
        } else {
            self.cols - 1
        }
    }

    fn feed_esc(&mut self, byte: u8) {
        self.parser = ParseState::Normal;
        match byte {
            b'[' => self.parser = ParseState::Csi(Vec::new()),
            b']' => self.parser = ParseState::Osc(Vec::new()),
            b'P' => {
                self.parser = ParseState::String {
                    kind: StringKind::Dcs,
                    data: Vec::new(),
                }
            }
            b'X' | b'^' | b'_' => {
                self.parser = ParseState::String {
                    kind: StringKind::Ignored,
                    data: Vec::new(),
                }
            }
            b'(' | b')' | b'*' | b'+' | b'-' | b'.' | b'/' | b'#' | b'%' | b' ' => {
                self.parser = ParseState::EscIntermediate(vec![byte]);
            }
            b'7' => self.save_cursor(),
            b'8' => self.restore_cursor(),
            b'D' => self.line_feed(),
            b'E' => {
                self.cursor_x = 0;
                self.line_feed();
            }
            b'H' => self.set_tab_stop(),
            b'M' => self.reverse_index(),
            b'c' => self.reset(),
            b'=' => self.keypad_application = true,
            b'>' => self.keypad_application = false,
            b'Z' => self.responses.extend_from_slice(b"\x1b[?1;2c"),
            b'N' => self.single_shift = Some(2),
            b'O' => self.single_shift = Some(3),
            b'n' => self.active_charset = 2,
            b'o' => self.active_charset = 3,
            b'\\' | b'6' | b'9' => {}
            _ => {}
        }
    }

    fn finish_esc_intermediate(&mut self, intermediates: &[u8], final_byte: u8) {
        self.parser = ParseState::Normal;
        match intermediates {
            [b'('] => self.charsets[0] = charset_from_designator(final_byte),
            [b')'] => self.charsets[1] = charset_from_designator(final_byte),
            [b'*'] => self.charsets[2] = charset_from_designator(final_byte),
            [b'+'] => self.charsets[3] = charset_from_designator(final_byte),
            [b'#'] if final_byte == b'8' => {
                let blank = Cell {
                    ch: 'E',
                    style: TermStyle::default(),
                    link: 0,
                };
                self.scroll_top = 0;
                self.scroll_bottom = self.rows - 1;
                self.margin_left = 0;
                self.margin_right = self.cols - 1;
                let screen = self.active_screen_mut();
                for row in screen.iter_mut() {
                    for cell in row.iter_mut() {
                        *cell = blank;
                    }
                }
                self.cursor_x = 0;
                self.cursor_y = 0;
                self.wrap_pending = false;
            }
            _ => {}
        }
    }

    fn save_cursor(&mut self) {
        let saved = SavedCursor {
            x: self.cursor_x,
            y: self.cursor_y,
            style: self.style,
            origin: self.origin_mode,
            wrap_pending: self.wrap_pending,
            charsets: self.charsets,
            active_charset: self.active_charset,
        };
        *self.current_saved_mut() = saved;
    }

    fn restore_cursor(&mut self) {
        let saved = *self.current_saved();
        self.style = saved.style;
        self.origin_mode = saved.origin;
        self.wrap_pending = saved.wrap_pending;
        self.charsets = saved.charsets;
        self.active_charset = saved.active_charset;
        self.single_shift = None;
        self.cursor_x = saved.x.min(self.cols - 1);
        self.cursor_y = saved.y.min(self.rows - 1);
    }

    fn reverse_index(&mut self) {
        if self.cursor_y == self.scroll_top {
            self.scroll_down_region(1);
        } else {
            self.cursor_y = self.cursor_y.saturating_sub(1);
        }
        self.wrap_pending = false;
    }

    fn line_feed(&mut self) {
        self.wrap_pending = false;
        if self.cursor_y == self.scroll_bottom {
            self.scroll_up_region(1);
        } else if self.cursor_y + 1 < self.rows {
            self.cursor_y += 1;
        }
    }

    fn translate_char(&mut self, ch: char) -> char {
        let index = self.single_shift.take().unwrap_or(self.active_charset);
        let charset = self.charsets.get(index).copied().unwrap_or_default();
        translate_charset(ch, charset)
    }

    fn print_char(&mut self, raw: char) {
        let ch = self.translate_char(raw);
        if char_width(ch) == 0 {
            return;
        }
        self.last_printed = Some(ch);
        self.put_char(ch);
    }

    fn put_char(&mut self, ch: char) {
        let width = usize::from(char_width(ch).max(1));
        if self.cols == 0 || self.rows == 0 {
            return;
        }
        if self.wrap_pending {
            self.wrap_pending = false;
            if self.auto_wrap {
                let left = self.horizontal_left_for(self.cursor_x);
                self.cursor_x = left;
                self.line_feed();
            } else {
                self.cursor_x = self.cursor_x.min(self.cols - 1);
            }
        }
        let mut left = self.horizontal_left_for(self.cursor_x);
        let mut right = self.horizontal_right_for(self.cursor_x);
        if self.cursor_x < left {
            self.cursor_x = left;
        }
        if self.cursor_x > right {
            self.cursor_x = right;
        }
        if width > right.saturating_sub(left) + 1 {
            // Wide char in a one-column region: degrade to one cell.
            right = self.cursor_x;
        }
        if self.cursor_x + width - 1 > right {
            if self.auto_wrap {
                self.cursor_x = left;
                self.line_feed();
                left = self.horizontal_left_for(self.cursor_x);
                right = self.horizontal_right_for(self.cursor_x);
                if width > right.saturating_sub(left) + 1 {
                    right = self.cursor_x;
                }
            } else {
                self.cursor_x = right.saturating_sub(width - 1).max(left);
            }
        }
        let x = self.cursor_x.min(self.cols - 1);
        let y = self.cursor_y.min(self.rows - 1);
        let style = self.style;
        let link = self.current_link;
        let cols = self.cols;
        let insert_mode = self.insert_mode;
        let screen = self.active_screen_mut();
        let Some(row) = screen.get_mut(y) else {
            return;
        };
        let right = right.min(cols - 1);
        if insert_mode {
            shift_row_right(row, x, width, right, Cell::default());
        }
        if x < row.len() && row[x].ch == '\0' && x > 0 {
            row[x - 1] = Cell::default();
        }
        let end = (x + width).min(row.len());
        if end < row.len() && row[end].ch == '\0' {
            row[end] = Cell {
                ch: ' ',
                style,
                link: 0,
            };
        }
        if x < row.len() {
            row[x] = Cell { ch, style, link };
        }
        if width == 2 && x < right {
            row[x + 1] = Cell {
                ch: '\0',
                style,
                link,
            };
        }
        let written_width = if width == 2 && x + 1 >= row.len() {
            1
        } else {
            width
        };
        let next_x = x + written_width;
        if next_x > right {
            self.cursor_x = right;
            self.wrap_pending = self.auto_wrap;
        } else {
            self.cursor_x = next_x;
            self.wrap_pending = false;
        }
    }

    fn erase_style(&self) -> TermStyle {
        TermStyle {
            bg: self.style.bg,
            ..TermStyle::default()
        }
    }

    fn make_blank(&self) -> Cell {
        Cell {
            ch: ' ',
            style: self.erase_style(),
            link: 0,
        }
    }

    fn scroll_up_region(&mut self, count: usize) {
        let top = self.scroll_top.min(self.rows.saturating_sub(1));
        let bottom = self.scroll_bottom.min(self.rows.saturating_sub(1));
        if top > bottom {
            return;
        }
        let height = bottom - top + 1;
        let count = count.max(1).min(height);
        let left = if self.left_right_margin_mode {
            self.margin_left
        } else {
            0
        };
        let right = if self.left_right_margin_mode {
            self.margin_right
        } else {
            self.cols.saturating_sub(1)
        };
        let full_width = left == 0 && right + 1 >= self.cols;
        let record_scrollback =
            !self.using_alt && top == 0 && bottom + 1 == self.rows && full_width;
        let cols = self.cols;
        let max_rows = self.rows;
        let blank = Cell::default();
        if full_width {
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
                    let insert_at = bottom.min(screen.len());
                    screen.insert(insert_at, vec![blank; cols]);
                    while screen.len() > max_rows {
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
        } else {
            let screen = self.active_screen_mut();
            for row in screen.iter_mut().skip(top).take(height) {
                for col in left..=right.min(row.len().saturating_sub(1)) {
                    if col + count <= right && col + count < row.len() {
                        row[col] = row[col + count];
                    } else {
                        row[col] = blank;
                    }
                }
                sanitize_row(row);
            }
        }
    }

    fn scroll_down_region(&mut self, count: usize) {
        let top = self.scroll_top.min(self.rows.saturating_sub(1));
        let bottom = self.scroll_bottom.min(self.rows.saturating_sub(1));
        if top > bottom {
            return;
        }
        let height = bottom - top + 1;
        let count = count.max(1).min(height);
        let left = if self.left_right_margin_mode {
            self.margin_left
        } else {
            0
        };
        let right = if self.left_right_margin_mode {
            self.margin_right
        } else {
            self.cols.saturating_sub(1)
        };
        let full_width = left == 0 && right + 1 >= self.cols;
        let cols = self.cols;
        let max_rows = self.rows;
        let blank = Cell::default();
        if full_width {
            let screen = self.active_screen_mut();
            for _ in 0..count {
                if bottom < screen.len() {
                    screen.remove(bottom);
                }
                screen.insert(top, vec![blank; cols]);
                while screen.len() > max_rows {
                    screen.pop();
                }
            }
        } else {
            let screen = self.active_screen_mut();
            for row in screen.iter_mut().skip(top).take(height) {
                for col in (left..=right.min(row.len().saturating_sub(1))).rev() {
                    if col >= left + count && col - count < row.len() {
                        row[col] = row[col - count];
                    } else {
                        row[col] = blank;
                    }
                }
                sanitize_row(row);
            }
        }
    }

    fn cursor_up(&mut self, count: usize) {
        let top = if self.cursor_y >= self.scroll_top && self.cursor_y <= self.scroll_bottom {
            self.scroll_top
        } else {
            0
        };
        self.cursor_y = self.cursor_y.saturating_sub(count).max(top);
        self.wrap_pending = false;
    }

    fn cursor_down(&mut self, count: usize) {
        let bottom = if self.cursor_y >= self.scroll_top && self.cursor_y <= self.scroll_bottom {
            self.scroll_bottom
        } else {
            self.rows - 1
        };
        self.cursor_y = (self.cursor_y + count).min(bottom);
        self.wrap_pending = false;
    }

    fn cursor_left(&mut self, count: usize) {
        let left = self.horizontal_left_for(self.cursor_x);
        self.cursor_x = self.cursor_x.saturating_sub(count).max(left);
        self.wrap_pending = false;
    }

    fn cursor_right(&mut self, count: usize) {
        let right = self.horizontal_right_for(self.cursor_x);
        self.cursor_x = (self.cursor_x + count).min(right);
        self.wrap_pending = false;
    }

    fn home_cursor(&mut self) {
        if self.origin_mode {
            self.cursor_y = self.scroll_top;
            self.cursor_x = if self.left_right_margin_mode {
                self.margin_left
            } else {
                0
            };
        } else {
            self.cursor_x = 0;
            self.cursor_y = 0;
        }
        self.wrap_pending = false;
    }

    fn set_cursor_params(&mut self, row: usize, col: usize) {
        if self.origin_mode {
            let left = if self.left_right_margin_mode {
                self.margin_left
            } else {
                0
            };
            let right = if self.left_right_margin_mode {
                self.margin_right
            } else {
                self.cols - 1
            };
            self.cursor_y = (self.scroll_top + row).min(self.scroll_bottom);
            self.cursor_x = (left + col).min(right);
        } else {
            self.cursor_y = row.min(self.rows - 1);
            self.cursor_x = col.min(self.cols - 1);
        }
        self.wrap_pending = false;
    }

    fn set_row_params(&mut self, row: usize) {
        if self.origin_mode {
            self.cursor_y = (self.scroll_top + row).min(self.scroll_bottom);
        } else {
            self.cursor_y = row.min(self.rows - 1);
        }
        self.wrap_pending = false;
    }

    fn set_col_params(&mut self, col: usize) {
        if self.origin_mode && self.left_right_margin_mode {
            self.cursor_x = (self.margin_left + col).min(self.margin_right);
        } else {
            self.cursor_x = col.min(self.cols - 1);
        }
        self.wrap_pending = false;
    }

    fn execute_csi(&mut self, buffer: &[u8], final_byte: u8) {
        let mut param_end = 0usize;
        while param_end < buffer.len() && (0x30..=0x3f).contains(&buffer[param_end]) {
            param_end += 1;
        }
        let mut intermediate_end = param_end;
        while intermediate_end < buffer.len() && (0x20..=0x2f).contains(&buffer[intermediate_end]) {
            intermediate_end += 1;
        }
        let param_bytes = &buffer[..param_end];
        let intermediate = &buffer[param_end..intermediate_end];
        let (marker, body) = match param_bytes.first().copied() {
            Some(b'?') => ('?', &param_bytes[1..]),
            Some(b'>') => ('>', &param_bytes[1..]),
            Some(b'<') => ('<', &param_bytes[1..]),
            Some(b'=') => ('=', &param_bytes[1..]),
            _ => (' ', param_bytes),
        };
        let params = CsiParams::parse(body);
        match marker {
            '?' => {
                match (intermediate, final_byte) {
                    (b"", b'h') => self.set_private_modes(&params, true),
                    (b"", b'l') => self.set_private_modes(&params, false),
                    (b"", b'J') => {
                        let mode = params.raw(0).unwrap_or(0);
                        self.erase_display(if mode == 3 { 2 } else { mode });
                    }
                    (b"", b'K') => {
                        let mode = params.raw(0).unwrap_or(0);
                        self.erase_line(mode);
                    }
                    (b"", b'n') => {
                        if params.raw(0).unwrap_or(0) == 6 {
                            let row = self.cursor_y + 1;
                            let col = self.cursor_x + 1;
                            self.responses
                                .extend_from_slice(format!("\x1b[?{row};{col}R").as_bytes());
                        }
                    }
                    (b"$", b'p') => {
                        let mode = params.raw(0).unwrap_or(0);
                        let status = self.mode_status(true, mode);
                        let reply = format!("\x1b[?{mode};{status}$y");
                        self.responses.extend_from_slice(reply.as_bytes());
                    }
                    (b"", b'm') => {
                        if params.raw(0) == Some(4) {
                            let reply = format!("\x1b[>4;{}m", self.modify_other_keys);
                            self.responses.extend_from_slice(reply.as_bytes());
                        }
                    }
                    (b"", b'u') => {
                        // Kitty keyboard protocol query: report no
                        // progressive enhancements (legacy encoding).
                        self.responses.extend_from_slice(b"\x1b[?0u");
                    }
                    _ => {}
                }
            }
            '>' => match (intermediate, final_byte) {
                (b"", b'c') => self.responses.extend_from_slice(b"\x1b[>0;276;0c"),
                (b"", b'q') => {
                    let reply = format!("\x1bP>|Engawa {}\x1b\\", env!("CARGO_PKG_VERSION"));
                    self.responses.extend_from_slice(reply.as_bytes());
                }
                (b"", b'm') if params.raw(0) == Some(4) => {
                    let level = params.raw(1).unwrap_or(0).clamp(0, 2) as u8;
                    self.modify_other_keys = level;
                }
                _ => {}
            },
            '<' => {
                // Kitty keyboard pop / SGR release input markers are not
                // generated by host applications; ignore them gracefully.
            }
            '=' => {
                // Kitty keyboard stack updates are ignored; we advertise 0
                // flags in response to queries so applications use legacy
                // input encoding.
                if let (b"", b'c') = (intermediate, final_byte) {
                    self.responses.extend_from_slice(b"\x1bP!|00000000\x1b\\");
                }
            }
            _ => match (intermediate, final_byte) {
                (b"!", b'p') => self.soft_reset(),
                (b" ", b'q') => self.set_cursor_style(params.raw(0).unwrap_or(0)),
                (b"$", b'p') => {
                    let mode = params.raw(0).unwrap_or(0);
                    let status = self.mode_status(false, mode);
                    let reply = format!("\x1b[{mode};{status}$y");
                    self.responses.extend_from_slice(reply.as_bytes());
                }
                (b"'", b'}') => self.insert_columns(params.count(0)),
                (b"'", b'~') => self.delete_columns(params.count(0)),
                (b"", b'@') => self.insert_chars(params.count(0)),
                (b"", b'A') => self.cursor_up(params.count(0)),
                (b"", b'B') | (b"", b'e') => self.cursor_down(params.count(0)),
                (b"", b'C') | (b"", b'a') => self.cursor_right(params.count(0)),
                (b"", b'D') => self.cursor_left(params.count(0)),
                (b"", b'E') => {
                    self.cursor_down(params.count(0));
                    self.cursor_x = self.carriage_return_column();
                }
                (b"", b'F') => {
                    self.cursor_up(params.count(0));
                    self.cursor_x = self.carriage_return_column();
                }
                (b"", b'G') | (b"", b'`') => {
                    self.set_col_params(params.count(0).saturating_sub(1));
                }
                (b"", b'H') | (b"", b'f') => {
                    let row = params.count(0).saturating_sub(1);
                    let col = params.count(1).saturating_sub(1);
                    self.set_cursor_params(row, col);
                }
                (b"", b'I') => {
                    let mut x = self.cursor_x;
                    for _ in 0..params.count(0) {
                        x = self.next_tab_stop(x);
                    }
                    self.cursor_x = x;
                    self.wrap_pending = false;
                }
                (b"", b'J') => self.erase_display(params.raw(0).unwrap_or(0)),
                (b"", b'K') => self.erase_line(params.raw(0).unwrap_or(0)),
                (b"", b'L') => self.insert_lines(params.count(0)),
                (b"", b'M') => self.delete_lines(params.count(0)),
                (b"", b'P') => self.delete_chars(params.count(0)),
                (b"", b'S') => self.scroll_up_region(params.count(0)),
                (b"", b'T') => self.scroll_down_region(params.count(0)),
                (b"", b'X') => self.erase_chars(params.count(0)),
                (b"", b'Z') => {
                    let mut x = self.cursor_x;
                    for _ in 0..params.count(0) {
                        x = self.previous_tab_stop(x);
                    }
                    self.cursor_x = x;
                    self.wrap_pending = false;
                }
                (b"", b'b') => {
                    if let Some(ch) = self.last_printed {
                        for _ in 0..params.count(0).min(4096) {
                            self.put_char(ch);
                        }
                    }
                }
                (b"", b'c') => {
                    if matches!(params.raw(0), None | Some(0)) {
                        self.responses.extend_from_slice(b"\x1b[?1;2c");
                    }
                }
                (b"", b'd') => self.set_row_params(params.count(0).saturating_sub(1)),
                (b"", b'g') => self.clear_tab_stop(params.raw(0).unwrap_or(0)),
                (b"", b'h') => self.set_ansi_modes(&params, true),
                (b"", b'l') => self.set_ansi_modes(&params, false),
                (b"", b'm') => self.apply_sgr(&params),
                (b"", b'n') => match params.raw(0).unwrap_or(0) {
                    5 => self.responses.extend_from_slice(b"\x1b[0n"),
                    6 => {
                        let row = self.cursor_y + 1;
                        let col = self.cursor_x + 1;
                        self.responses
                            .extend_from_slice(format!("\x1b[{row};{col}R").as_bytes());
                    }
                    _ => {}
                },
                (b"", b'r') => {
                    let top = params.count(0).saturating_sub(1).min(self.rows - 1);
                    let bottom = params.param(1, self.rows as i32).saturating_sub(1) as usize;
                    let bottom = bottom.min(self.rows - 1);
                    if top < bottom {
                        self.scroll_top = top;
                        self.scroll_bottom = bottom;
                    } else {
                        self.scroll_top = 0;
                        self.scroll_bottom = self.rows - 1;
                    }
                    self.home_cursor();
                }
                (b"", b's') => {
                    if self.left_right_margin_mode && !params.is_empty() {
                        let left = params.count(0).saturating_sub(1).min(self.cols - 1);
                        let right = params.param(1, self.cols as i32).saturating_sub(1) as usize;
                        let right = right.min(self.cols - 1);
                        if left < right {
                            self.margin_left = left;
                            self.margin_right = right;
                        } else {
                            self.margin_left = 0;
                            self.margin_right = self.cols - 1;
                        }
                        self.home_cursor();
                    } else {
                        self.save_cursor();
                    }
                }
                (b"", b'u') => self.restore_cursor(),
                (b"", b't') => self.window_ops(&params),
                (b"", b'x') => {
                    let reply = format!(
                        "\x1b[{};1;1;120;120;1;0x",
                        params.raw(0).unwrap_or(0).clamp(0, 1) + 1
                    );
                    self.responses.extend_from_slice(reply.as_bytes());
                }
                _ => {}
            },
        }
    }

    fn set_cursor_style(&mut self, style: i32) {
        match style {
            0 | 1 => {
                self.cursor_shape = CursorShape::Block;
                self.cursor_blink = true;
            }
            2 => {
                self.cursor_shape = CursorShape::Block;
                self.cursor_blink = false;
            }
            3 => {
                self.cursor_shape = CursorShape::Underline;
                self.cursor_blink = true;
            }
            4 => {
                self.cursor_shape = CursorShape::Underline;
                self.cursor_blink = false;
            }
            5 => {
                self.cursor_shape = CursorShape::Bar;
                self.cursor_blink = true;
            }
            6 => {
                self.cursor_shape = CursorShape::Bar;
                self.cursor_blink = false;
            }
            _ => {}
        }
    }

    fn cursor_style_param(&self) -> i32 {
        match (self.cursor_shape, self.cursor_blink) {
            (CursorShape::Block, true) => 1,
            (CursorShape::Block, false) => 2,
            (CursorShape::Underline, true) => 3,
            (CursorShape::Underline, false) => 4,
            (CursorShape::Bar, true) => 5,
            (CursorShape::Bar, false) => 6,
        }
    }

    fn window_ops(&mut self, params: &CsiParams) {
        let op = params.raw(0).unwrap_or(0);
        match op {
            11 => self.responses.extend_from_slice(b"\x1b[1t"),
            13 => self.responses.extend_from_slice(b"\x1b[3;0;0t"),
            14 => {
                let height = (self.rows as f32 * CELL_PIXEL_HEIGHT).round() as u32;
                let width = (self.cols as f32 * CELL_PIXEL_WIDTH).round() as u32;
                let reply = format!("\x1b[4;{height};{width}t");
                self.responses.extend_from_slice(reply.as_bytes());
            }
            16 => self.responses.extend_from_slice(b"\x1b[6;16;8t"),
            18 | 19 => {
                let code = if op == 18 { 8 } else { 9 };
                let reply = format!("\x1b[{code};{};{}t", self.rows, self.cols);
                self.responses.extend_from_slice(reply.as_bytes());
            }
            20 => {
                let reply = format!("\x1b]L{}\x1b\\", self.icon_title);
                self.responses.extend_from_slice(reply.as_bytes());
            }
            21 => {
                let reply = format!("\x1b]l{}\x1b\\", self.title);
                self.responses.extend_from_slice(reply.as_bytes());
            }
            22 => self.saved_title = Some(self.title.clone()),
            23 => {
                if let Some(title) = self.saved_title.take() {
                    self.title = title;
                }
            }
            _ => {}
        }
    }

    fn mode_status(&self, private: bool, mode: i32) -> i32 {
        let (known, enabled) = if private {
            match mode {
                1 => (true, self.app_cursor_keys),
                5 => (true, self.reverse_video),
                6 => (true, self.origin_mode),
                7 => (true, self.auto_wrap),
                9 => (true, self.mouse_x10),
                12 => (true, self.cursor_blink),
                25 => (true, self.cursor_visible),
                47 | 1047 | 1049 => (true, self.using_alt),
                66 => (true, self.keypad_application),
                69 => (true, self.left_right_margin_mode),
                1000 => (true, self.mouse_mode & MOUSE_TRACK_1000 != 0),
                1002 => (true, self.mouse_mode & MOUSE_TRACK_1002 != 0),
                1003 => (true, self.mouse_mode & MOUSE_TRACK_1003 != 0),
                1004 => (true, self.focus_reporting),
                1005 => (true, self.mouse_utf8),
                1006 => (true, self.mouse_sgr),
                1015 => (true, self.mouse_urxvt),
                1016 => (true, self.mouse_sgr_pixels),
                2004 => (true, self.bracketed_paste),
                _ => (false, false),
            }
        } else {
            match mode {
                4 => (true, self.insert_mode),
                20 => (true, self.newline_mode),
                _ => (false, false),
            }
        };
        if !known {
            0
        } else if enabled {
            1
        } else {
            2
        }
    }

    fn set_private_modes(&mut self, params: &CsiParams, enabled: bool) {
        for mode in params.mode_values() {
            match mode {
                1 => self.app_cursor_keys = enabled,
                3 => {
                    if enabled {
                        let blank = vec![Cell::default(); self.cols];
                        let screen = self.active_screen_mut();
                        for row in screen.iter_mut() {
                            *row = blank.clone();
                        }
                        self.scroll_top = 0;
                        self.scroll_bottom = self.rows - 1;
                        self.margin_left = 0;
                        self.margin_right = self.cols - 1;
                        self.home_cursor();
                    }
                }
                5 => self.reverse_video = enabled,
                6 => {
                    if self.origin_mode != enabled {
                        self.origin_mode = enabled;
                        self.home_cursor();
                    }
                }
                7 => {
                    self.auto_wrap = enabled;
                    if !enabled {
                        self.wrap_pending = false;
                    }
                }
                9 => self.set_mouse_tracking(None, true, enabled),
                12 => self.cursor_blink = enabled,
                25 => self.cursor_visible = enabled,
                47 => self.switch_alt(47, enabled),
                66 => self.keypad_application = enabled,
                69 => {
                    self.left_right_margin_mode = enabled;
                    if !enabled {
                        self.margin_left = 0;
                        self.margin_right = self.cols - 1;
                    }
                    if self.origin_mode {
                        self.home_cursor();
                    }
                }
                1000 => self.set_mouse_tracking(Some(MOUSE_TRACK_1000), false, enabled),
                1002 => self.set_mouse_tracking(Some(MOUSE_TRACK_1002), false, enabled),
                1003 => self.set_mouse_tracking(Some(MOUSE_TRACK_1003), false, enabled),
                1004 => {
                    let was = self.focus_reporting;
                    self.focus_reporting = enabled;
                    if enabled && !was && self.focused {
                        self.responses.extend_from_slice(b"\x1b[I");
                    }
                }
                1005 => self.mouse_utf8 = enabled,
                1006 => self.mouse_sgr = enabled,
                1015 => self.mouse_urxvt = enabled,
                1016 => self.mouse_sgr_pixels = enabled,
                1047 => self.switch_alt(1047, enabled),
                1048 => {
                    if enabled {
                        self.save_cursor();
                    } else {
                        self.restore_cursor();
                    }
                }
                1049 => self.switch_alt(1049, enabled),
                2004 => self.bracketed_paste = enabled,
                _ => {}
            }
        }
    }

    fn set_mouse_tracking(&mut self, bit: Option<u16>, x10: bool, enabled: bool) {
        if enabled {
            if x10 {
                self.mouse_x10 = true;
                self.mouse_mode = 0;
            } else if let Some(bit) = bit {
                self.mouse_x10 = false;
                self.mouse_mode = bit;
            }
        } else if x10 {
            self.mouse_x10 = false;
        } else if let Some(bit) = bit
            && self.mouse_mode & bit != 0
        {
            self.mouse_mode &= !bit;
        }
    }

    fn set_ansi_modes(&mut self, params: &CsiParams, enabled: bool) {
        for mode in params.mode_values() {
            match mode {
                4 => self.insert_mode = enabled,
                20 => self.newline_mode = enabled,
                _ => {}
            }
        }
    }

    fn switch_alt(&mut self, mode: i32, enable: bool) {
        if enable {
            if self.using_alt {
                return;
            }
            match mode {
                47 => {
                    self.using_alt = true;
                    self.view_offset = 0;
                    self.clear_selection();
                    self.scrollbar_drag = None;
                }
                1047 => {
                    self.using_alt = true;
                    self.view_offset = 0;
                    self.clear_selection();
                    self.scrollbar_drag = None;
                }
                1049 => {
                    self.save_cursor();
                    self.using_alt = true;
                    self.view_offset = 0;
                    self.clear_selection();
                    self.scrollbar_drag = None;
                    self.alt_screen = vec![vec![Cell::default(); self.cols]; self.rows];
                    self.scroll_top = 0;
                    self.scroll_bottom = self.rows - 1;
                    self.wrap_pending = false;
                }
                _ => {}
            }
        } else if self.using_alt {
            match mode {
                47 => {
                    self.using_alt = false;
                    self.view_offset = 0;
                    self.clear_selection();
                }
                1047 => {
                    self.alt_screen = vec![vec![Cell::default(); self.cols]; self.rows];
                    self.using_alt = false;
                    self.view_offset = 0;
                    self.clear_selection();
                }
                1049 => {
                    self.using_alt = false;
                    self.view_offset = 0;
                    self.clear_selection();
                    self.restore_cursor();
                    self.scroll_top = 0;
                    self.scroll_bottom = self.rows - 1;
                }
                _ => {}
            }
        }
    }

    fn soft_reset(&mut self) {
        self.style = TermStyle::default();
        self.cursor_visible = true;
        self.cursor_blink = true;
        self.cursor_shape = CursorShape::Block;
        self.insert_mode = false;
        self.origin_mode = false;
        self.auto_wrap = true;
        self.newline_mode = false;
        self.reverse_video = false;
        self.left_right_margin_mode = false;
        self.scroll_top = 0;
        self.scroll_bottom = self.rows - 1;
        self.margin_left = 0;
        self.margin_right = self.cols - 1;
        self.wrap_pending = false;
        self.app_cursor_keys = false;
        self.keypad_application = false;
        self.single_shift = None;
        self.focus_reporting = false;
        self.bracketed_paste = false;
        self.mouse_mode = 0;
        self.mouse_x10 = false;
        self.mouse_sgr = false;
        self.mouse_utf8 = false;
        self.mouse_urxvt = false;
        self.mouse_sgr_pixels = false;
        self.modify_other_keys = 0;
    }

    fn reset(&mut self) {
        self.main_screen = vec![vec![Cell::default(); self.cols]; self.rows];
        self.alt_screen = vec![vec![Cell::default(); self.cols]; self.rows];
        self.using_alt = false;
        self.cursor_x = 0;
        self.cursor_y = 0;
        self.main_saved_cursor = SavedCursor::default();
        self.alt_saved_cursor = SavedCursor::default();
        self.style = TermStyle::default();
        self.scroll_top = 0;
        self.scroll_bottom = self.rows - 1;
        self.margin_left = 0;
        self.margin_right = self.cols - 1;
        self.left_right_margin_mode = false;
        self.origin_mode = false;
        self.insert_mode = false;
        self.newline_mode = false;
        self.wrap_pending = false;
        self.auto_wrap = true;
        self.reverse_video = false;
        self.cursor_visible = true;
        self.cursor_blink = true;
        self.cursor_shape = CursorShape::Block;
        self.app_cursor_keys = false;
        self.keypad_application = false;
        self.modify_other_keys = 0;
        self.focus_reporting = false;
        self.bracketed_paste = false;
        self.mouse_mode = 0;
        self.mouse_x10 = false;
        self.mouse_sgr = false;
        self.mouse_utf8 = false;
        self.mouse_urxvt = false;
        self.mouse_sgr_pixels = false;
        self.tab_stops = (0..self.cols)
            .map(|index| index > 0 && index % 8 == 0)
            .collect();
        self.charsets = [Charset::Ascii; 4];
        self.active_charset = 0;
        self.single_shift = None;
        self.last_printed = None;
        self.palette_overrides = [None; 256];
        self.default_fg_override = None;
        self.default_bg_override = None;
        self.cursor_color_override = None;
        self.links.clear();
        self.current_link = 0;
        self.last_clipboard = None;
        self.reported_cwd = None;
        self.icon_title.clear();
        self.saved_title = None;
        self.view_offset = 0;
        self.scrollback.clear();
        self.title.clear();
        self.parser = ParseState::Normal;
        self.utf8_pending.clear();
        self.utf8_needed = 0;
        self.clear_selection();
        self.clear_scrollbar_drag();
    }

    fn erase_display(&mut self, mode: i32) {
        if mode == 3 {
            self.scrollback.clear();
            self.view_offset = 0;
            return;
        }
        let (cx, cy) = (
            self.cursor_x.min(self.cols - 1),
            self.cursor_y.min(self.rows - 1),
        );
        let blank = self.make_blank();
        let cols = self.cols;
        let rows = self.rows;
        let screen = self.active_screen_mut();
        match mode {
            0 => {
                if let Some(row) = screen.get_mut(cy) {
                    let len = row.len();
                    erase_row_range(row, cx, len, blank);
                }
                for row in screen.iter_mut().skip(cy + 1).take(rows) {
                    for cell in row.iter_mut() {
                        *cell = blank;
                    }
                }
            }
            1 => {
                for row in screen.iter_mut().take(cy) {
                    for cell in row.iter_mut() {
                        *cell = blank;
                    }
                }
                if let Some(row) = screen.get_mut(cy) {
                    erase_row_range(row, 0, (cx + 1).min(cols), blank);
                }
            }
            2 => {
                for row in screen.iter_mut().take(rows) {
                    for cell in row.iter_mut() {
                        *cell = blank;
                    }
                }
            }
            _ => {}
        }
    }

    fn erase_line(&mut self, mode: i32) {
        let cx = self.cursor_x.min(self.cols - 1);
        let cy = self.cursor_y.min(self.rows - 1);
        let blank = self.make_blank();
        let screen = self.active_screen_mut();
        let Some(row) = screen.get_mut(cy) else {
            return;
        };
        let len = row.len();
        match mode {
            0 => erase_row_range(row, cx, len, blank),
            1 => erase_row_range(row, 0, cx + 1, blank),
            2 => erase_row_range(row, 0, len, blank),
            _ => {}
        }
    }

    fn insert_chars(&mut self, count: usize) {
        let cx = self.cursor_x.min(self.cols - 1);
        let cy = self.cursor_y.min(self.rows - 1);
        let right = self.horizontal_right_for(cx).min(self.cols - 1);
        if cx > right {
            return;
        }
        let blank = self.make_blank();
        let screen = self.active_screen_mut();
        if let Some(row) = screen.get_mut(cy) {
            let count = count.max(1);
            shift_row_right(row, cx, count, right, blank);
        }
    }

    fn delete_chars(&mut self, count: usize) {
        let cx = self.cursor_x.min(self.cols - 1);
        let cy = self.cursor_y.min(self.rows - 1);
        let right = self.horizontal_right_for(cx).min(self.cols - 1);
        if cx > right {
            return;
        }
        let blank = self.make_blank();
        let screen = self.active_screen_mut();
        if let Some(row) = screen.get_mut(cy) {
            let count = count.max(1).min(right - cx + 1);
            for index in cx..=right.saturating_sub(count) {
                if index + count < row.len() {
                    row[index] = row[index + count];
                }
            }
            for index in (right + 1 - count)..=right {
                if index < row.len() {
                    row[index] = blank;
                }
            }
            sanitize_row(row);
        }
    }

    fn erase_chars(&mut self, count: usize) {
        let cx = self.cursor_x.min(self.cols - 1);
        let cy = self.cursor_y.min(self.rows - 1);
        let blank = self.make_blank();
        let cols = self.cols;
        let screen = self.active_screen_mut();
        if let Some(row) = screen.get_mut(cy) {
            let end = cx.saturating_add(count.max(1)).min(cols);
            erase_row_range(row, cx, end, blank);
        }
    }

    fn insert_columns(&mut self, count: usize) {
        let left = self.cursor_x.min(self.cols - 1);
        let right = self.margin_right.min(self.cols - 1);
        let count = count.max(1).min(right.saturating_sub(left) + 1);
        let blank = Cell::default();
        let top = self.scroll_top.min(self.rows - 1);
        let bottom = self.scroll_bottom.min(self.rows - 1);
        let screen = self.active_screen_mut();
        for row in screen.iter_mut().skip(top).take(bottom - top + 1) {
            for col in (left + count..=right).rev() {
                if col - count < row.len() && col < row.len() {
                    row[col] = row[col - count];
                }
            }
            for col in left..(left + count).min(right + 1) {
                if col < row.len() {
                    row[col] = blank;
                }
            }
            sanitize_row(row);
        }
    }

    fn delete_columns(&mut self, count: usize) {
        let left = self.cursor_x.min(self.cols - 1);
        let right = self.margin_right.min(self.cols - 1);
        let count = count.max(1).min(right.saturating_sub(left) + 1);
        let blank = Cell::default();
        let top = self.scroll_top.min(self.rows - 1);
        let bottom = self.scroll_bottom.min(self.rows - 1);
        let screen = self.active_screen_mut();
        for row in screen.iter_mut().skip(top).take(bottom - top + 1) {
            for col in left..=right.saturating_sub(count) {
                if col + count < row.len() && col < row.len() {
                    row[col] = row[col + count];
                }
            }
            for col in (right + 1 - count)..=right {
                if col < row.len() {
                    row[col] = blank;
                }
            }
            sanitize_row(row);
        }
    }

    fn insert_lines(&mut self, count: usize) {
        let top = self.scroll_top.min(self.rows - 1);
        let bottom = self.scroll_bottom.min(self.rows - 1);
        let cursor_y = self.cursor_y.min(self.rows - 1);
        if cursor_y < top || cursor_y > bottom {
            return;
        }
        let count = count.max(1).min(bottom - cursor_y + 1);
        let blank = Cell::default();
        if self.left_right_margin_mode {
            let left = self.margin_left.min(self.cols - 1);
            let right = self.margin_right.min(self.cols - 1);
            let rows = self.active_screen_mut();
            for row_index in (cursor_y + count..=bottom).rev() {
                if row_index < rows.len() && row_index - count < rows.len() {
                    for col in left..=right {
                        if col < rows[row_index].len() && col < rows[row_index - count].len() {
                            rows[row_index][col] = rows[row_index - count][col];
                        }
                    }
                }
            }
            for row_index in cursor_y..(cursor_y + count).min(bottom + 1) {
                if row_index < rows.len() {
                    for col in left..=right {
                        if col < rows[row_index].len() {
                            rows[row_index][col] = blank;
                        }
                    }
                    sanitize_row(&mut rows[row_index]);
                }
            }
        } else {
            let blank_row = vec![blank; self.cols];
            let max_rows = self.rows;
            let screen = self.active_screen_mut();
            for _ in 0..count {
                if bottom < screen.len() {
                    screen.remove(bottom);
                }
                let at = cursor_y.min(screen.len());
                screen.insert(at, blank_row.clone());
                while screen.len() > max_rows {
                    screen.pop();
                }
            }
        }
    }

    fn delete_lines(&mut self, count: usize) {
        let top = self.scroll_top.min(self.rows - 1);
        let bottom = self.scroll_bottom.min(self.rows - 1);
        let cursor_y = self.cursor_y.min(self.rows - 1);
        if cursor_y < top || cursor_y > bottom {
            return;
        }
        let count = count.max(1).min(bottom - cursor_y + 1);
        let blank = Cell::default();
        if self.left_right_margin_mode {
            let left = self.margin_left.min(self.cols - 1);
            let right = self.margin_right.min(self.cols - 1);
            let rows = self.active_screen_mut();
            for row_index in cursor_y..=(bottom - count) {
                if row_index + count < rows.len() {
                    for col in left..=right {
                        if col < rows[row_index].len() && col < rows[row_index + count].len() {
                            rows[row_index][col] = rows[row_index + count][col];
                        }
                    }
                }
            }
            for row_index in (bottom + 1 - count)..=bottom {
                if row_index < rows.len() {
                    for col in left..=right {
                        if col < rows[row_index].len() {
                            rows[row_index][col] = blank;
                        }
                    }
                    sanitize_row(&mut rows[row_index]);
                }
            }
        } else {
            let blank_row = vec![blank; self.cols];
            let max_rows = self.rows;
            let screen = self.active_screen_mut();
            for _ in 0..count {
                if cursor_y < screen.len() {
                    screen.remove(cursor_y);
                }
                let insert_at = bottom.min(screen.len());
                screen.insert(insert_at, blank_row.clone());
                while screen.len() > max_rows {
                    screen.pop();
                }
            }
        }
    }

    fn apply_sgr(&mut self, params: &CsiParams) {
        if params.groups.is_empty() {
            self.style = TermStyle::default();
            return;
        }
        let mut index = 0usize;
        while index < params.groups.len() {
            let group = &params.groups[index];
            let code = group.first().copied().flatten().unwrap_or(0);
            match code {
                0 => self.style = TermStyle::default(),
                1 => self.style.bold = true,
                2 => self.style.dim = true,
                3 => self.style.italic = true,
                4 => {
                    if let Some(sub) = group.get(1).copied().flatten() {
                        self.style.underline = sub != 0;
                    } else {
                        self.style.underline = true;
                    }
                }
                5 | 6 => self.style.blink = true,
                7 => self.style.reversed = true,
                8 => self.style.hidden = true,
                9 => self.style.strike = true,
                21 => self.style.underline = true,
                22 => {
                    self.style.bold = false;
                    self.style.dim = false;
                }
                23 => self.style.italic = false,
                24 => self.style.underline = false,
                25 => self.style.blink = false,
                27 => self.style.reversed = false,
                28 => self.style.hidden = false,
                29 => self.style.strike = false,
                30..=37 => self.style.fg = TermColor::Indexed((code - 30) as u8),
                39 => self.style.fg = TermColor::Default,
                40..=47 => self.style.bg = TermColor::Indexed((code - 40) as u8),
                49 => self.style.bg = TermColor::Default,
                53 => self.style.overline = true,
                55 => self.style.overline = false,
                90..=97 => self.style.fg = TermColor::Indexed((code - 90 + 8) as u8),
                100..=107 => self.style.bg = TermColor::Indexed((code - 100 + 8) as u8),
                38 | 48 | 58 => {
                    let color = if group.len() > 1 {
                        color_from_colon_group(group)
                    } else {
                        let mode = params
                            .groups
                            .get(index + 1)
                            .and_then(|g| g.first().copied().flatten())
                            .unwrap_or(0);
                        match mode {
                            5 => {
                                let value = params
                                    .groups
                                    .get(index + 2)
                                    .and_then(|g| g.first().copied().flatten())
                                    .unwrap_or(0)
                                    .clamp(0, 255)
                                    as u8;
                                index += 2;
                                Some(TermColor::Indexed(value))
                            }
                            2 => {
                                let r = params
                                    .groups
                                    .get(index + 2)
                                    .and_then(|g| g.first().copied().flatten())
                                    .unwrap_or(0)
                                    .clamp(0, 255) as u8;
                                let g = params
                                    .groups
                                    .get(index + 3)
                                    .and_then(|g| g.first().copied().flatten())
                                    .unwrap_or(0)
                                    .clamp(0, 255) as u8;
                                let b = params
                                    .groups
                                    .get(index + 4)
                                    .and_then(|g| g.first().copied().flatten())
                                    .unwrap_or(0)
                                    .clamp(0, 255) as u8;
                                index += 4;
                                Some(TermColor::Rgb(r, g, b))
                            }
                            _ => None,
                        }
                    };
                    if let Some(color) = color {
                        match code {
                            38 => self.style.fg = color,
                            48 => self.style.bg = color,
                            58 => self.style.underline_color = color,
                            _ => {}
                        }
                    }
                }
                59 => self.style.underline_color = TermColor::Default,
                _ => {}
            }
            index += 1;
        }
    }

    fn serialize_sgr(&self) -> String {
        let style = self.style;
        let mut parts = vec!["0".to_string()];
        if style.bold {
            parts.push("1".into());
        }
        if style.dim {
            parts.push("2".into());
        }
        if style.italic {
            parts.push("3".into());
        }
        if style.underline {
            parts.push("4".into());
        }
        if style.blink {
            parts.push("5".into());
        }
        if style.reversed {
            parts.push("7".into());
        }
        if style.hidden {
            parts.push("8".into());
        }
        if style.strike {
            parts.push("9".into());
        }
        if style.overline {
            parts.push("53".into());
        }
        let push_color = |prefix: &str, color: TermColor, parts: &mut Vec<String>| match color {
            TermColor::Default => {}
            TermColor::Indexed(index) => {
                parts.push(format!("{prefix};5;{index}"));
            }
            TermColor::Rgb(r, g, b) => {
                parts.push(format!("{prefix};2;{r};{g};{b}"));
            }
        };
        push_color("38", style.fg, &mut parts);
        push_color("48", style.bg, &mut parts);
        push_color("58", style.underline_color, &mut parts);
        format!("{}m", parts.join(";"))
    }

    fn finish_string(&mut self, kind: StringKind, data: &[u8]) {
        match kind {
            StringKind::Ignored => {}
            StringKind::Dcs => self.finish_dcs(data),
        }
    }

    fn finish_dcs(&mut self, data: &[u8]) {
        let text = String::from_utf8_lossy(data);
        if let Some(request) = text.strip_prefix("$q") {
            let response = match request {
                "m" => Some(self.serialize_sgr()),
                "r" => Some(format!(
                    "{};{}r",
                    self.scroll_top + 1,
                    self.scroll_bottom + 1
                )),
                "s" => Some(format!(
                    "{};{}s",
                    self.margin_left + 1,
                    self.margin_right + 1
                )),
                " q" => Some(format!("{} q", self.cursor_style_param())),
                "\"q" => Some("0\"q".to_string()),
                _ => None,
            };
            match response {
                Some(value) => {
                    let reply = format!("\x1bP1$r{value}\x1b\\");
                    self.responses.extend_from_slice(reply.as_bytes());
                }
                None => self.responses.extend_from_slice(b"\x1bP0$r\x1b\\"),
            }
            return;
        }
        if let Some(requests) = text.strip_prefix("+q") {
            for name_hex in requests.split(';') {
                if name_hex.is_empty() {
                    continue;
                }
                let Some(name) = hex_decode_string(name_hex) else {
                    continue;
                };
                match termcap_value(&name) {
                    Some(value) => {
                        let reply = format!(
                            "\x1bP1+r{}={}\x1b\\",
                            hex_encode_string(&name),
                            hex_encode_string(value)
                        );
                        self.responses.extend_from_slice(reply.as_bytes());
                    }
                    None => {
                        let reply = format!("\x1bP0+r{}\x1b\\", hex_encode_string(&name));
                        self.responses.extend_from_slice(reply.as_bytes());
                    }
                }
            }
        }
    }

    fn finish_osc(&mut self, buffer: &[u8]) {
        let text = String::from_utf8_lossy(buffer);
        let (code, rest) = match text.split_once(';') {
            Some((code, rest)) => (code.trim(), rest),
            None => (text.trim(), ""),
        };
        match code {
            "0" => {
                self.title = rest.to_string();
                self.icon_title = rest.to_string();
            }
            "1" => self.icon_title = rest.to_string(),
            "2" => self.title = rest.to_string(),
            "4" => self.osc_palette(rest),
            "7" => {
                if !rest.is_empty() {
                    self.reported_cwd = Some(parse_file_uri(rest));
                }
            }
            "8" => {
                if let Some((params, uri)) = rest.split_once(';') {
                    self.set_hyperlink(params, uri);
                } else if rest.is_empty() {
                    self.current_link = 0;
                }
            }
            "10" | "11" | "12" => self.osc_special_color(code, rest),
            "52" => self.osc_clipboard(rest),
            "104" => self.osc_reset_palette(rest),
            "110" => self.default_fg_override = None,
            "111" => self.default_bg_override = None,
            "112" => self.cursor_color_override = None,
            _ => {}
        }
    }

    fn set_hyperlink(&mut self, params: &str, uri: &str) {
        if uri.is_empty() {
            self.current_link = 0;
            return;
        }
        let key = format!("{params}\u{1f}{uri}");
        if let Some(index) = self.links.iter().position(|link| link == &key) {
            self.current_link = (index + 1) as u16;
            return;
        }
        if self.links.len() >= u16::MAX as usize {
            self.current_link = 0;
            return;
        }
        self.links.push(key);
        self.current_link = self.links.len() as u16;
    }

    fn osc_palette(&mut self, rest: &str) {
        let parts: Vec<&str> = rest.split(';').collect();
        let mut queries: Vec<(usize, (u8, u8, u8))> = Vec::new();
        let mut index = 0usize;
        while index < parts.len() {
            let Some(idx) = parts[index].trim().parse::<usize>().ok() else {
                index += 1;
                continue;
            };
            let Some(spec) = parts.get(index + 1).map(|s| s.trim()) else {
                break;
            };
            if idx < 256 {
                if spec == "?" {
                    let rgb = self.palette_overrides[idx]
                        .unwrap_or_else(|| Color::Indexed(idx as u8).resolve((0, 0, 0)));
                    queries.push((idx, rgb));
                } else if let Some(rgb) = parse_color_spec(spec) {
                    self.palette_overrides[idx] = Some(rgb);
                }
            }
            index += 2;
        }
        if !queries.is_empty() {
            let mut reply = String::from("\x1b]4");
            for (idx, rgb) in queries {
                reply.push(';');
                reply.push_str(&idx.to_string());
                reply.push(';');
                reply.push_str(&format_color_spec(rgb));
            }
            reply.push_str("\x1b\\");
            self.responses.extend_from_slice(reply.as_bytes());
        }
    }

    fn osc_special_color(&mut self, base_code: &str, rest: &str) {
        let base: u32 = base_code.parse().unwrap_or(10);
        let specs: Vec<&str> = rest.split(';').collect();
        let mut replies: Vec<(u32, (u8, u8, u8))> = Vec::new();
        for (offset, spec) in specs.into_iter().enumerate() {
            let code = base + offset as u32;
            let spec = spec.trim();
            if code > 12 {
                break;
            }
            if spec == "?" {
                let rgb = match code {
                    10 => self.current_fg_color(),
                    11 => self.current_bg_color(),
                    12 => self
                        .cursor_color_override
                        .unwrap_or_else(|| self.current_fg_color()),
                    _ => continue,
                };
                replies.push((code, rgb));
            } else if let Some(rgb) = parse_color_spec(spec) {
                match code {
                    10 => self.default_fg_override = Some(rgb),
                    11 => self.default_bg_override = Some(rgb),
                    12 => self.cursor_color_override = Some(rgb),
                    _ => {}
                }
            }
        }
        if !replies.is_empty() {
            for (code, rgb) in replies {
                let reply = format!("\x1b]{code};{}\x1b\\", format_color_spec(rgb));
                self.responses.extend_from_slice(reply.as_bytes());
            }
        }
    }

    fn current_fg_color(&self) -> (u8, u8, u8) {
        self.default_fg_override.unwrap_or(self.theme_fg)
    }

    fn current_bg_color(&self) -> (u8, u8, u8) {
        self.default_bg_override.unwrap_or(self.theme_bg)
    }

    fn osc_reset_palette(&mut self, rest: &str) {
        let parts: Vec<&str> = rest
            .split(';')
            .map(str::trim)
            .filter(|part| !part.is_empty())
            .collect();
        if parts.is_empty() {
            self.palette_overrides = [None; 256];
            return;
        }
        for part in parts {
            if let Ok(index) = part.parse::<usize>()
                && index < 256
            {
                self.palette_overrides[index] = None;
            }
        }
    }

    fn osc_clipboard(&mut self, rest: &str) {
        let Some((targets, data)) = rest.split_once(';') else {
            return;
        };
        let data = data.trim();
        if data == "?" {
            let target = targets
                .split(';')
                .find(|part| !part.is_empty())
                .unwrap_or("c");
            let content = self.last_clipboard.clone().unwrap_or_default();
            let reply = format!(
                "\x1b]52;{target};{}\x1b\\",
                base64_encode(content.as_bytes())
            );
            self.responses.extend_from_slice(reply.as_bytes());
            return;
        }
        if data.is_empty() && targets.is_empty() {
            return;
        }
        if data.is_empty() {
            self.pending_clipboard = Some(String::new());
            self.last_clipboard = Some(String::new());
            return;
        }
        if let Some(bytes) = base64_decode(data) {
            let text = String::from_utf8_lossy(&bytes).into_owned();
            self.pending_clipboard = Some(text.clone());
            self.last_clipboard = Some(text);
        }
    }
}

fn charset_from_designator(byte: u8) -> Charset {
    if byte == b'0' {
        Charset::DecSpecial
    } else {
        Charset::Ascii
    }
}

fn translate_charset(ch: char, charset: Charset) -> char {
    if charset != Charset::DecSpecial {
        return ch;
    }
    const TABLE: [char; 31] = [
        '◆', '▒', '␉', '␌', '␍', '␊', '°', '±', '␤', '␋', '┘', '┐', '┌', '└', '┼', '⎺', '⎻', '─',
        '⎼', '⎽', '├', '┤', '┴', '┬', '│', '≤', '≥', 'π', '≠', '£', '·',
    ];
    let code = ch as u32;
    if (0x60..=0x7e).contains(&code) {
        TABLE[(code - 0x60) as usize]
    } else {
        ch
    }
}

fn color_from_colon_group(group: &[Option<i32>]) -> Option<TermColor> {
    let mode = group.get(1).copied().flatten()?;
    match mode {
        5 => {
            let value = group.get(2).and_then(|v| *v)?.clamp(0, 255) as u8;
            Some(TermColor::Indexed(value))
        }
        2 => {
            let (r, g, b) = if group.len() >= 6 {
                (
                    group.get(3).and_then(|v| *v)?.clamp(0, 255) as u8,
                    group.get(4).and_then(|v| *v)?.clamp(0, 255) as u8,
                    group.get(5).and_then(|v| *v)?.clamp(0, 255) as u8,
                )
            } else {
                (
                    group.get(2).and_then(|v| *v)?.clamp(0, 255) as u8,
                    group.get(3).and_then(|v| *v)?.clamp(0, 255) as u8,
                    group.get(4).and_then(|v| *v)?.clamp(0, 255) as u8,
                )
            };
            Some(TermColor::Rgb(r, g, b))
        }
        _ => None,
    }
}

fn parse_color_component(part: &str) -> Option<u8> {
    if part.is_empty() || part.len() > 4 || !part.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let value = u32::from_str_radix(part, 16).ok()?;
    let max = (1u32 << (4 * part.len() as u32)) - 1;
    Some(((value * 255 + max / 2) / max) as u8)
}

fn parse_color_spec(spec: &str) -> Option<(u8, u8, u8)> {
    let spec = spec.trim();
    if let Some(rest) = spec.strip_prefix("rgb:") {
        let parts: Vec<&str> = rest.split('/').collect();
        if parts.len() < 3 {
            return None;
        }
        return Some((
            parse_color_component(parts[0])?,
            parse_color_component(parts[1])?,
            parse_color_component(parts[2])?,
        ));
    }
    if let Some(hex) = spec.strip_prefix('#') {
        if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        return match hex.len() {
            3 => {
                let r = u8::from_str_radix(&hex[0..1], 16).ok()? * 17;
                let g = u8::from_str_radix(&hex[1..2], 16).ok()? * 17;
                let b = u8::from_str_radix(&hex[2..3], 16).ok()? * 17;
                Some((r, g, b))
            }
            6 => Some((
                u8::from_str_radix(&hex[0..2], 16).ok()?,
                u8::from_str_radix(&hex[2..4], 16).ok()?,
                u8::from_str_radix(&hex[4..6], 16).ok()?,
            )),
            12 => Some((
                parse_color_component(&hex[0..4])?,
                parse_color_component(&hex[4..8])?,
                parse_color_component(&hex[8..12])?,
            )),
            _ => None,
        };
    }
    None
}

fn format_color_spec((r, g, b): (u8, u8, u8)) -> String {
    format!("rgb:{r:02x}{r:02x}/{g:02x}{g:02x}/{b:02x}{b:02x}")
}

fn base64_decode(input: &str) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut buffer = 0u32;
    let mut bits = 0u32;
    let mut padding = 0usize;
    for byte in input.bytes() {
        if byte.is_ascii_whitespace() {
            continue;
        }
        if byte == b'=' {
            padding += 1;
            continue;
        }
        if padding > 0 {
            return None;
        }
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        } as u32;
        buffer = (buffer << 6) | value;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((buffer >> bits) & 0xff) as u8);
            if bits == 0 {
                buffer = 0;
            } else {
                buffer &= (1 << bits) - 1;
            }
        }
    }
    Some(out)
}

fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
        let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
        let value = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((value >> 18) & 63) as usize] as char);
        out.push(TABLE[((value >> 12) & 63) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((value >> 6) & 63) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(value & 63) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

fn hex_decode_string(text: &str) -> Option<String> {
    if !text.len().is_multiple_of(2) {
        return None;
    }
    let mut bytes = Vec::with_capacity(text.len() / 2);
    for index in (0..text.len()).step_by(2) {
        bytes.push(u8::from_str_radix(&text[index..index + 2], 16).ok()?);
    }
    String::from_utf8(bytes).ok()
}

fn hex_encode_string(text: &str) -> String {
    let mut out = String::with_capacity(text.len() * 2);
    for byte in text.bytes() {
        use std::fmt::Write as _;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

fn termcap_value(name: &str) -> Option<&'static str> {
    match name {
        "TN" | "name" => Some("engawa"),
        "Co" | "colors" => Some("256"),
        "RGB" => Some("8/8/8"),
        "bel" => Some("\x07"),
        "blink" => Some("\x1b[5m"),
        "bold" => Some("\x1b[1m"),
        "clear" => Some("\x1b[H\x1b[2J"),
        "cnorm" => Some("\x1b[?25h"),
        "civis" => Some("\x1b[?25l"),
        "cr" => Some("\r"),
        "cup" => Some("\x1b[%i%p1%d;%p2%dH"),
        "rmul" => Some("\x1b[24m"),
        "sgr0" => Some("\x1b[0m"),
        "smul" => Some("\x1b[4m"),
        _ => None,
    }
}

fn parse_file_uri(uri: &str) -> String {
    let rest = uri.strip_prefix("file://").unwrap_or(uri);
    if let Some((host, path)) = rest.split_once('/')
        && (host.is_empty() || host.eq_ignore_ascii_case("localhost"))
    {
        let full = format!("/{path}");
        if full.len() >= 3
            && full.as_bytes()[0] == b'/'
            && full.as_bytes()[2] == b':'
            && full.as_bytes()[1].is_ascii_alphabetic()
        {
            return full[1..].to_string();
        }
        return full;
    }
    uri.to_string()
}

fn resize_grid(grid: &mut Vec<Vec<Cell>>, cols: usize, rows: usize) {
    grid.resize_with(rows, || vec![Cell::default(); cols]);
    for row in grid.iter_mut() {
        row.resize(cols, Cell::default());
    }
}

fn sanitize_row(row: &mut [Cell]) {
    for index in 0..row.len() {
        if row[index].ch == '\0' {
            let previous_is_wide =
                index > 0 && row[index - 1].ch != '\0' && char_width(row[index - 1].ch) == 2;
            if !previous_is_wide {
                row[index] = Cell::default();
            }
        } else if char_width(row[index].ch) == 2 {
            let has_continuation = index + 1 < row.len() && row[index + 1].ch == '\0';
            if !has_continuation {
                row[index] = Cell::default();
            }
        }
    }
}

fn erase_row_range(row: &mut [Cell], start: usize, end: usize, fill: Cell) {
    if start >= end || start >= row.len() {
        return;
    }
    let end = end.min(row.len());
    let left_breaks_wide = start > 0 && row[start].ch == '\0';
    let right_breaks_wide = end < row.len() && row[end].ch == '\0' && row[end - 1].ch != '\0';
    for cell in row.iter_mut().take(end).skip(start) {
        *cell = fill;
    }
    if left_breaks_wide {
        row[start - 1] = Cell {
            ch: ' ',
            style: fill.style,
            link: 0,
        };
    }
    if right_breaks_wide {
        row[end] = Cell {
            ch: ' ',
            style: fill.style,
            link: 0,
        };
    }
}

fn shift_row_right(row: &mut [Cell], at: usize, count: usize, right: usize, fill: Cell) {
    if at > right || at >= row.len() {
        return;
    }
    let cols = row.len();
    let right = right.min(cols - 1);
    let count = count.max(1).min(right - at + 1);
    for index in ((at + count)..=right).rev() {
        if index < cols && index - count < cols {
            row[index] = row[index - count];
        }
    }
    for cell in row.iter_mut().take((at + count).min(right + 1)).skip(at) {
        *cell = fill;
    }
    sanitize_row(row);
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

/// Terminal input modes that influence key encoding.
#[derive(Clone, Copy, Debug, Default)]
pub struct TerminalInputModes {
    pub app_cursor_keys: bool,
    pub keypad_application: bool,
    pub modify_other_keys: u8,
}

fn control_byte(ch: char) -> Option<u8> {
    let lower = ch.to_ascii_lowercase();
    match lower {
        ' ' | '@' => Some(0),
        'a'..='z' => Some(lower as u8 - b'a' + 1),
        '[' => Some(0x1b),
        '\\' => Some(0x1c),
        ']' => Some(0x1d),
        '^' => Some(0x1e),
        '_' => Some(0x1f),
        '?' => Some(0x7f),
        _ => None,
    }
}

fn encode_modify_other_keys(key: &KeyEvent, level: u8) -> Option<Vec<u8>> {
    if level == 0 {
        return None;
    }
    let modifier = modifier_param(key);
    match key.key {
        Key::Char(ch) => {
            let use_csi = if level >= 2 {
                (key.ctrl || key.alt) && !(key.shift && !key.ctrl && !key.alt)
            } else {
                key.ctrl && (key.shift || key.alt)
            };
            if use_csi {
                return Some(format!("\x1b[27;{modifier};{}~", ch as u32).into_bytes());
            }
        }
        Key::Enter | Key::Tab | Key::Backspace | Key::Esc
            if level >= 2 && (key.ctrl || key.alt) =>
        {
            let code = match key.key {
                Key::Enter => 13,
                Key::Tab => 9,
                Key::Backspace => 127,
                Key::Esc => 27,
                _ => unreachable!(),
            };
            return Some(format!("\x1b[27;{modifier};{code}~").into_bytes());
        }
        _ => {}
    }
    None
}

fn prefix_alt(key: &KeyEvent, bytes: Vec<u8>) -> Vec<u8> {
    if key.alt {
        let mut out = Vec::with_capacity(bytes.len() + 1);
        out.push(0x1b);
        out.extend_from_slice(&bytes);
        out
    } else {
        bytes
    }
}

pub fn encode_key(key: KeyEvent, app_cursor_keys: bool) -> Option<Vec<u8>> {
    encode_key_with(
        key,
        TerminalInputModes {
            app_cursor_keys,
            ..TerminalInputModes::default()
        },
    )
}

pub fn encode_key_with(key: KeyEvent, modes: TerminalInputModes) -> Option<Vec<u8>> {
    if let Some(bytes) = encode_modify_other_keys(&key, modes.modify_other_keys) {
        return Some(bytes);
    }
    if key.ctrl
        && let Key::Char(ch) = key.key
        && let Some(byte) = control_byte(ch)
    {
        let mut bytes = vec![byte];
        if key.alt {
            bytes.insert(0, 0x1b);
        }
        return Some(bytes);
    }
    let modified_csi = |final_byte: u8| -> Vec<u8> {
        let modifier = modifier_param(&key);
        if modifier == 1 {
            if modes.app_cursor_keys
                && matches!(final_byte, b'A' | b'B' | b'C' | b'D' | b'H' | b'F')
            {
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
    let modified_ss3 = |final_byte: u8| -> Vec<u8> {
        let modifier = modifier_param(&key);
        if modifier == 1 {
            format!("\x1bO{}", final_byte as char).into_bytes()
        } else {
            format!("\x1b[1;{modifier}{}", final_byte as char).into_bytes()
        }
    };
    let bytes = match key.key {
        Key::Char(ch) => {
            let mut buf = [0u8; 4];
            let text = ch.encode_utf8(&mut buf);
            let mut out = text.as_bytes().to_vec();
            if key.alt {
                let mut prefixed = Vec::with_capacity(out.len() + 1);
                prefixed.push(0x1b);
                prefixed.append(&mut out);
                prefixed
            } else {
                out
            }
        }
        Key::Enter => prefix_alt(&key, vec![b'\r']),
        Key::Backspace => prefix_alt(&key, if key.ctrl { vec![0x08] } else { vec![0x7f] }),
        Key::Tab => prefix_alt(&key, vec![b'\t']),
        Key::BackTab => {
            if key.shift && !key.ctrl && !key.alt {
                b"\x1b[Z".to_vec()
            } else {
                format!("\x1b[1;{}Z", modifier_param(&key)).into_bytes()
            }
        }
        Key::Esc => prefix_alt(&key, vec![0x1b]),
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
        Key::F(1) => modified_ss3(b'P'),
        Key::F(2) => modified_ss3(b'Q'),
        Key::F(3) => modified_ss3(b'R'),
        Key::F(4) => modified_ss3(b'S'),
        Key::F(5) => csi_tilde(15),
        Key::F(6) => csi_tilde(17),
        Key::F(7) => csi_tilde(18),
        Key::F(8) => csi_tilde(19),
        Key::F(9) => csi_tilde(20),
        Key::F(10) => csi_tilde(21),
        Key::F(11) => csi_tilde(23),
        Key::F(12) => csi_tilde(24),
        Key::F(13) => csi_tilde(25),
        Key::F(14) => csi_tilde(26),
        Key::F(15) => csi_tilde(28),
        Key::F(16) => csi_tilde(29),
        Key::F(17) => csi_tilde(31),
        Key::F(18) => csi_tilde(32),
        Key::F(19) => csi_tilde(33),
        Key::F(20) => csi_tilde(34),
        Key::F(21) => csi_tilde(42),
        Key::F(22) => csi_tilde(43),
        Key::F(23) => csi_tilde(44),
        Key::F(24) => csi_tilde(45),
        _ => return None,
    };
    let _ = modes.keypad_application;
    Some(bytes)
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
    const CREATE_UNICODE_ENVIRONMENT: u32 = 0x0000_0400;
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

    fn wide_eq_ignore_ascii_case(left: &[u16], right: &[u16]) -> bool {
        left.len() == right.len()
            && left.iter().zip(right).all(|(a, b)| {
                let a = if (b'a' as u16..=b'z' as u16).contains(a) {
                    a - (b'a' as u16 - b'A' as u16)
                } else {
                    *a
                };
                let b = if (b'a' as u16..=b'z' as u16).contains(b) {
                    b - (b'a' as u16 - b'A' as u16)
                } else {
                    *b
                };
                a == b
            })
    }

    /// Build a UTF-16 environment block that advertises xterm-compatible
    /// capabilities to terminal programs while preserving user overrides.
    fn child_environment_block() -> Option<Vec<u16>> {
        let mut vars: Vec<(Vec<u16>, Vec<u16>)> = std::env::vars_os()
            .filter_map(|(key, value)| {
                let key: Vec<u16> = key.encode_wide().collect();
                if key.is_empty() || key.contains(&(b'=' as u16)) {
                    return None;
                }
                Some((key, value.encode_wide().collect()))
            })
            .collect();
        for (name, value) in [
            ("TERM", "xterm-256color"),
            ("COLORTERM", "truecolor"),
            ("TERM_PROGRAM", "Engawa"),
        ] {
            let name_wide: Vec<u16> = name.encode_utf16().collect();
            let value_wide: Vec<u16> = value.encode_utf16().collect();
            if let Some((_, current)) = vars
                .iter_mut()
                .find(|(key, _)| wide_eq_ignore_ascii_case(key, &name_wide))
            {
                let current_text = String::from_utf16_lossy(current);
                let should_replace = current_text.is_empty()
                    || (name == "TERM" && current_text.eq_ignore_ascii_case("dumb"));
                if should_replace {
                    *current = value_wide;
                }
            } else {
                vars.push((name_wide, value_wide));
            }
        }
        vars.sort_by(|a, b| {
            let left = String::from_utf16_lossy(&a.0).to_ascii_uppercase();
            let right = String::from_utf16_lossy(&b.0).to_ascii_uppercase();
            left.cmp(&right)
        });
        if vars.is_empty() {
            return None;
        }
        let mut block = Vec::new();
        for (key, value) in vars {
            block.extend_from_slice(&key);
            block.push(b'=' as u16);
            block.extend_from_slice(&value);
            block.push(0);
        }
        block.push(0);
        Some(block)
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
            let environment = child_environment_block();
            let mut process_info: ProcessInformation = std::mem::zeroed();
            let created = CreateProcessW(
                std::ptr::null(),
                command.as_mut_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                0,
                EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT,
                environment
                    .as_ref()
                    .map_or(std::ptr::null(), |block| block.as_ptr() as *const c_void),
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

fn encode_mouse_report(m: MouseEvent, content: Rect, cfg: MouseReportConfig) -> Option<Vec<u8>> {
    let local_col = m.x.saturating_sub(content.x) as usize;
    let local_row = m.y.saturating_sub(content.y) as usize;
    let press = !matches!(
        m.kind,
        MouseKind::Up(MouseButton::Left)
            | MouseKind::Up(MouseButton::Middle)
            | MouseKind::Up(MouseButton::Right)
    );
    if cfg.x10 {
        match m.kind {
            MouseKind::Down(MouseButton::Left)
            | MouseKind::Down(MouseButton::Middle)
            | MouseKind::Down(MouseButton::Right)
            | MouseKind::ScrollUp
            | MouseKind::ScrollDown
            | MouseKind::ScrollLeft
            | MouseKind::ScrollRight => {}
            _ => return None,
        }
    } else {
        match m.kind {
            MouseKind::Drag(_) if cfg.mode & (MOUSE_TRACK_1002 | MOUSE_TRACK_1003) == 0 => {
                return None;
            }
            MouseKind::Move if cfg.mode & MOUSE_TRACK_1003 == 0 => return None,
            _ => {}
        }
    }
    let base: u8 = match m.kind {
        MouseKind::Down(MouseButton::Left) | MouseKind::Up(MouseButton::Left) => 0,
        MouseKind::Down(MouseButton::Middle) | MouseKind::Up(MouseButton::Middle) => 1,
        MouseKind::Down(MouseButton::Right) | MouseKind::Up(MouseButton::Right) => 2,
        MouseKind::Drag(MouseButton::Left) => 32,
        MouseKind::Drag(MouseButton::Middle) => 33,
        MouseKind::Drag(MouseButton::Right) => 34,
        MouseKind::Move => 35,
        MouseKind::ScrollUp => 64,
        MouseKind::ScrollDown => 65,
        MouseKind::ScrollLeft => 66,
        MouseKind::ScrollRight => 67,
    };
    let mods = u8::from(m.shift) * 4 + u8::from(m.alt) * 8 + u8::from(m.ctrl) * 16;
    let sgr_code = base.saturating_add(mods);
    let legacy_code = (if press { base } else { 3 }).saturating_add(mods);
    let col = local_col.saturating_add(1);
    let row = local_row.saturating_add(1);
    if cfg.sgr || cfg.sgr_pixels {
        let (x, y) = if cfg.sgr_pixels {
            let px = ((local_col as f32 + m.x_frac as f32 / 256.0) * CELL_PIXEL_WIDTH)
                .floor()
                .max(0.0) as u32
                + 1;
            let py = ((local_row as f32 + m.y_frac as f32 / 256.0) * CELL_PIXEL_HEIGHT)
                .floor()
                .max(0.0) as u32
                + 1;
            (px, py)
        } else {
            (col as u32, row as u32)
        };
        let final_byte = if press { 'M' } else { 'm' };
        return Some(format!("\x1b[<{sgr_code};{x};{y}{final_byte}").into_bytes());
    }
    if cfg.urxvt {
        return Some(format!("\x1b[{legacy_code};{col};{row}M").into_bytes());
    }
    if cfg.utf8 {
        let mut out = vec![0x1b, b'[', b'M'];
        for value in [32u32 + legacy_code as u32, 32 + col as u32, 32 + row as u32] {
            let ch = char::from_u32(value).unwrap_or('?');
            let mut buffer = [0u8; 4];
            out.extend_from_slice(ch.encode_utf8(&mut buffer).as_bytes());
        }
        return Some(out);
    }
    let clamp = |value: usize| value.min(223) as u8;
    Some(vec![
        0x1b,
        b'[',
        b'M',
        32u8.saturating_add(legacy_code),
        32u8.saturating_add(clamp(col)),
        32u8.saturating_add(clamp(row)),
    ])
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
    last_focused: bool,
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
            last_focused: false,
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

    fn send_input(&self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        if let Ok(input) = self.input.lock() {
            input.write(bytes);
        }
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
        self.send_input(bytes);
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
        let modes = self
            .state
            .lock()
            .map(|state| TerminalInputModes {
                app_cursor_keys: state.app_cursor_keys,
                keypad_application: state.keypad_application,
                modify_other_keys: state.modify_other_keys,
            })
            .unwrap_or_default();
        if let Some(bytes) = encode_key_with(key, modes) {
            self.write_bytes(&bytes);
            true
        } else {
            false
        }
    }

    /// Drain the most recent OSC 52 clipboard write requested by the program.
    pub fn take_clipboard_request(&self) -> Option<String> {
        self.state
            .lock()
            .ok()
            .and_then(|mut state| state.take_clipboard_request())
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

    pub fn pointer_drag_kind(&self) -> Option<&'static str> {
        self.state
            .lock()
            .ok()
            .and_then(|state| state.pointer_drag_kind())
    }

    pub fn cancel_pointer_drag(&self) -> bool {
        self.state
            .lock()
            .ok()
            .map(|mut state| state.cancel_pointer_drag())
            .unwrap_or(false)
    }

    pub fn clear_scrollbar_hover(&self) {
        if let Ok(mut state) = self.state.lock() {
            state.clear_scrollbar_hover();
        }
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
        let local_y = (m.fy() - f32::from(content.y)).max(0.0);
        let is_scrollbar_col = content.w > 1 && m.x == content.right().saturating_sub(1);
        let config = {
            let Ok(mut state) = self.state.lock() else {
                return false;
            };
            let has_scrollback = !state.using_alt && !state.scrollback.is_empty();
            let in_scrollbar = has_scrollback && is_scrollbar_col && content.contains(m.x, m.y);
            if state.scrollbar_drag.is_some() {
                match m.kind {
                    MouseKind::Drag(MouseButton::Left)
                    | MouseKind::Drag(MouseButton::Right)
                    | MouseKind::Move => {
                        state.scrollbar_hovered = true;
                        state.update_scrollbar_drag(local_y, content.h as usize);
                        return true;
                    }
                    MouseKind::Down(_) => {
                        return true;
                    }
                    MouseKind::Up(_) => {
                        if !left_down && !right_down {
                            state.scrollbar_drag = None;
                            state.scrollbar_hovered = in_scrollbar;
                        }
                        return true;
                    }
                    _ => {}
                }
            }
            state.scrollbar_hovered = in_scrollbar;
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
                state.scrollbar_hovered = true;
                state.begin_scrollbar_drag(mode, local_y, content.h as usize);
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
            state.mouse_config()
        };
        let Some(bytes) = encode_mouse_report(m, content, config) else {
            return false;
        };
        self.send_input(&bytes);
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
        if focused != self.last_focused {
            self.last_focused = focused;
            let response = self
                .state
                .lock()
                .ok()
                .and_then(|mut state| state.set_focus(focused));
            if let Some(bytes) = response
                && let Ok(input) = self.input.lock()
            {
                input.write(&bytes);
            }
        }
        self.resize(rect.w, rect.h);
        let theme_fg = palette.text.resolve(DEFAULT_FG);
        let theme_bg = palette.background.resolve(DEFAULT_BG);
        let Ok(mut state) = self.state.lock() else {
            return;
        };
        state.set_theme_colors(theme_fg, theme_bg);
        let base = Style::new()
            .fg(Color::Rgb(theme_fg.0, theme_fg.1, theme_fg.2))
            .bg(Color::Rgb(theme_bg.0, theme_bg.1, theme_bg.2));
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
                let mut style = terminal_render_style(&state, cell.style);
                if cell.link != 0 {
                    style = style.underline().fg(palette.info);
                }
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
                run.push(if cell.style.hidden { ' ' } else { cell.ch });
                let width = usize::from(char_width(cell.ch).max(1));
                col += width;
            }
            if let Some(style) = run_style {
                flush(view, run_start, &run, style);
            }
        }
        // Cursor.
        let blink = !state.cursor_blink || (ticks / 6).is_multiple_of(2);
        if focused
            && blink
            && view_offset == 0
            && state.cursor_visible
            && !state.exited
            && state.cursor_x < emu_cols
            && state.cursor_y < emu_rows
            && state.cursor_y < rows
            && state.cursor_x < cols
        {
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
            let cell_style = terminal_render_style(&state, cell.style);
            let (glyph, cursor_style) = match state.cursor_shape {
                CursorShape::Block => {
                    if let Some((r, g, b)) = state.cursor_color_override {
                        (
                            glyph,
                            Style::new()
                                .fg(Color::Rgb(theme_bg.0, theme_bg.1, theme_bg.2))
                                .bg(Color::Rgb(r, g, b))
                                .with_mods(cell_style.mods.union(canvat::Mods::BOLD)),
                        )
                    } else {
                        (
                            glyph,
                            cell_style.with_mods(
                                cell_style
                                    .mods
                                    .union(canvat::Mods::BOLD)
                                    .union(canvat::Mods::REVERSED),
                            ),
                        )
                    }
                }
                CursorShape::Underline => (
                    glyph,
                    cell_style.with_mods(
                        cell_style
                            .mods
                            .union(canvat::Mods::UNDERLINE)
                            .union(canvat::Mods::BOLD),
                    ),
                ),
                CursorShape::Bar => (
                    "▏".to_string(),
                    cell_style.with_mods(cell_style.mods.union(canvat::Mods::BOLD)),
                ),
            };
            view.print(cx, cy, &glyph, cursor_style);
        }
        // Scrollback scrollbar on the right edge.
        if !state.using_alt && scrollback_len > 0 && rect.w > 1 {
            let mut scroll = ScrollState::with_len(scrollback_len + emu_rows);
            scroll.set_viewport(rect.h);
            scroll.scroll_to(start_virtual);
            scroll.set_scrollbar_hover(state.scrollbar_hovered || state.scrollbar_drag.is_some());
            let lane = Rect::new(rect.right().saturating_sub(1), rect.y, 1, rect.h);
            let style = palette.scrollbar_style();
            scroll.draw_scrollbar(view, lane, &style);
        }
    }
}

fn resolve_term_color(color: TermColor, foreground: bool, state: &TerminalEmulator) -> Color {
    match color {
        TermColor::Default => {
            let rgb = if foreground {
                state.default_fg_override.unwrap_or(state.theme_fg)
            } else {
                state.default_bg_override.unwrap_or(state.theme_bg)
            };
            Color::Rgb(rgb.0, rgb.1, rgb.2)
        }
        TermColor::Indexed(index) => state.palette_overrides[index as usize]
            .map(|(r, g, b)| Color::Rgb(r, g, b))
            .unwrap_or(Color::Indexed(index)),
        TermColor::Rgb(r, g, b) => Color::Rgb(r, g, b),
    }
}

fn terminal_render_style(state: &TerminalEmulator, style: TermStyle) -> Style {
    let mut fg = resolve_term_color(style.fg, true, state);
    let mut bg = resolve_term_color(style.bg, false, state);
    if state.reverse_video {
        std::mem::swap(&mut fg, &mut bg);
    }
    let mut out = Style::new().fg(fg).bg(bg);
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

#[cfg(test)]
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

#[cfg(test)]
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
    fn emulator_sgr_colon_and_extended_attributes() {
        let mut emu = TerminalEmulator::new(20, 4);
        emu.feed(b"\x1b[38:2::10:20:30;48;5;196;1;3;4:3;7;8;9;53mX");
        let cell = emu.active_screen()[0][0];
        assert_eq!(cell.ch, 'X');
        let style = cell.style;
        assert_eq!(style.fg, TermColor::Rgb(10, 20, 30));
        assert_eq!(style.bg, TermColor::Indexed(196));
        assert!(style.bold);
        assert!(style.italic);
        assert!(style.underline);
        assert!(style.reversed);
        assert!(style.hidden);
        assert!(style.strike);
        assert!(style.overline);
        emu.feed(b"\x1b[38;2;1;2;3;48;2;4;5;6mY");
        let style = emu.active_screen()[0][1].style;
        assert_eq!(style.fg, TermColor::Rgb(1, 2, 3));
        assert_eq!(style.bg, TermColor::Rgb(4, 5, 6));
        emu.feed(b"\x1b[0m");
        assert_eq!(emu.style, TermStyle::default());
        emu.feed(b"\x1b[58:2::7:8:9;4:0m");
        assert_eq!(emu.style.underline_color, TermColor::Rgb(7, 8, 9));
        assert!(!emu.style.underline);
    }

    #[test]
    fn emulator_tabs_margins_origin_insert_delete_and_reverse_index() {
        let mut emu = TerminalEmulator::new(10, 4);
        emu.feed(b"\x1b[3g");
        emu.feed(b"\x1b[1;5H\x1bH");
        emu.feed(b"\x1b[1;1H\tX");
        assert_eq!(row_text(&emu, 0), "    X");
        emu.feed(b"\x1b[1;1H\x1b[1I");
        assert_eq!(emu.cursor_x, 4);
        emu.feed(b"\x1b[1I");
        assert_eq!(emu.cursor_x, 9);
        emu.feed(b"\x1b[1;1H\x1b[Z");
        assert_eq!(emu.cursor_x, 0);

        let mut emu = TerminalEmulator::new(6, 5);
        emu.feed(b"\x1b[2;4r");
        emu.feed(b"\x1b[1;1HAAAA");
        emu.feed(b"\x1b[2;1H111");
        emu.feed(b"\x1b[3;1H222");
        emu.feed(b"\x1b[4;1H333");
        emu.feed(b"\x1b[5;1H444");
        emu.feed(b"\x1b[4;1H\n");
        assert_eq!(row_text(&emu, 0), "AAAA");
        assert_eq!(row_text(&emu, 1), "222");
        assert_eq!(row_text(&emu, 2), "333");
        assert_eq!(row_text(&emu, 3), "");
        assert_eq!(row_text(&emu, 4), "444");
        emu.feed(b"\x1b[2;1H\x1bM");
        assert_eq!(row_text(&emu, 1), "");
        assert_eq!(row_text(&emu, 2), "222");
        assert_eq!(row_text(&emu, 3), "333");

        let mut emu = TerminalEmulator::new(6, 5);
        emu.feed(b"\x1b[2;4r\x1b[?6h\x1b[1;1HX\x1b[5;1HY");
        assert_eq!(row_text(&emu, 1), "X");
        assert_eq!(row_text(&emu, 3), "Y");
        emu.feed(b"\x1b[?6l");
        assert_eq!((emu.cursor_x, emu.cursor_y), (0, 0));

        let mut emu = TerminalEmulator::new(6, 2);
        emu.feed(b"abcdef\x1b[1;2H\x1b[2@");
        assert_eq!(row_text(&emu, 0), "a  bcd");
        emu.feed(b"\x1b[2P");
        assert_eq!(row_text(&emu, 0), "abcd");
        emu.feed(b"\x1b[1;1H\x1b[2X");
        assert_eq!(row_text(&emu, 0), "  cd");

        let mut emu = TerminalEmulator::new(6, 3);
        emu.feed(b"one\r\ntwo\r\nthree\x1b[1;1H\x1b[1L");
        assert_eq!(row_text(&emu, 0), "");
        assert_eq!(row_text(&emu, 1), "one");
        assert_eq!(row_text(&emu, 2), "two");
        emu.feed(b"\x1b[1;1H\x1b[1M");
        assert_eq!(row_text(&emu, 0), "one");
        assert_eq!(row_text(&emu, 1), "two");
        assert_eq!(row_text(&emu, 2), "");
    }

    #[test]
    fn emulator_charset_wide_chars_rep_and_wrap_pending() {
        let mut emu = TerminalEmulator::new(5, 2);
        emu.feed(b"\x1b(0q\x1b(B");
        assert_eq!(row_text(&emu, 0), "─");

        let mut emu = TerminalEmulator::new(4, 3);
        emu.feed("a中b".as_bytes());
        assert_eq!(row_text(&emu, 0), "a中b");
        assert_eq!(emu.cursor_x, 3);
        assert!(emu.wrap_pending);
        assert_eq!(emu.active_screen()[0][2].ch, '\0');
        emu.feed(b"c");
        assert_eq!(row_text(&emu, 0), "a中b");
        assert_eq!(row_text(&emu, 1), "c");
        emu.feed(b"\x1b[1;2Hx");
        assert_eq!(emu.active_screen()[0][1].ch, 'x');
        assert_eq!(emu.active_screen()[0][2].ch, ' ');
        assert_eq!(emu.active_screen()[0][3].ch, 'b');

        let mut emu = TerminalEmulator::new(4, 2);
        emu.feed("abc中".as_bytes());
        assert_eq!(row_text(&emu, 0), "abc");
        assert_eq!(row_text(&emu, 1), "中");
        assert_eq!(emu.cursor_x, 2);

        let mut emu = TerminalEmulator::new(8, 2);
        emu.feed(b"ab\x1b[3b");
        assert_eq!(row_text(&emu, 0), "abbbb");
    }

    #[test]
    fn emulator_osc_clipboard_hyperlink_cwd_palette_and_title() {
        let mut emu = TerminalEmulator::new(10, 2);
        emu.set_theme_colors((200, 201, 202), (10, 11, 12));
        emu.feed(b"\x1b]0;My Title\x07");
        assert_eq!(emu.title(), "My Title");
        emu.feed(b"\x1b]7;file:///tmp/work\x1b\\");
        assert_eq!(emu.reported_cwd(), Some("/tmp/work"));
        emu.feed(b"\x1b]52;c;aGVsbG8gd29ybGQ=\x07");
        assert_eq!(emu.take_clipboard_request().as_deref(), Some("hello world"));
        assert_eq!(emu.take_clipboard_request(), None);
        emu.feed(b"\x1b]52;c;?\x07");
        assert_eq!(emu.take_responses(), b"\x1b]52;c;aGVsbG8gd29ybGQ=\x1b\\");
        emu.feed(b"\x1b]8;id=1;https://example.com\x1b\\hi\x1b]8;;\x1b\\!");
        let link = emu.active_screen()[0][0].link;
        assert_ne!(link, 0);
        assert_eq!(emu.active_screen()[0][1].link, link);
        assert_eq!(emu.active_screen()[0][3].link, 0);

        emu.feed(b"\x1b]10;?\x07\x1b]11;?\x07");
        let responses = String::from_utf8(emu.take_responses()).unwrap();
        assert!(
            responses.contains("\x1b]10;rgb:c8c8/c9c9/caca\x1b\\"),
            "{responses:?}"
        );
        assert!(
            responses.contains("\x1b]11;rgb:0a0a/0b0b/0c0c\x1b\\"),
            "{responses:?}"
        );

        emu.feed(b"\x1b]4;1;#010203\x07\x1b]4;1;?\x07");
        let responses = String::from_utf8(emu.take_responses()).unwrap();
        assert!(
            responses.contains("\x1b]4;1;rgb:0101/0202/0303\x1b\\"),
            "{responses:?}"
        );
        emu.feed(b"\x1b]10;#ffffff\x07\x1b]11;#000000\x07");
        emu.feed(b"\x1b]10;?\x07\x1b]11;?\x07");
        let responses = String::from_utf8(emu.take_responses()).unwrap();
        assert!(responses.contains("rgb:ffff/ffff/ffff"), "{responses:?}");
        assert!(responses.contains("rgb:0000/0000/0000"), "{responses:?}");
        emu.feed(b"\x1b]110\x07\x1b]111\x07\x1b]10;?\x07\x1b]11;?\x07");
        let responses = String::from_utf8(emu.take_responses()).unwrap();
        assert!(responses.contains("rgb:c8c8/c9c9/caca"), "{responses:?}");
        assert!(responses.contains("rgb:0a0a/0b0b/0c0c"), "{responses:?}");
    }

    #[test]
    fn emulator_queries_da_dsr_decrqm_decrqss_xtversion_and_window_ops() {
        let mut emu = TerminalEmulator::new(80, 24);
        emu.feed(b"\x1b[c");
        assert_eq!(emu.take_responses(), b"\x1b[?1;2c");
        emu.feed(b"\x1b[>c");
        assert_eq!(emu.take_responses(), b"\x1b[>0;276;0c");
        emu.feed(b"\x1b[=c");
        assert_eq!(emu.take_responses(), b"\x1bP!|00000000\x1b\\");
        emu.feed(b"\x1b[5n\x1b[6n");
        assert_eq!(emu.take_responses(), b"\x1b[0n\x1b[1;1R");
        emu.feed(b"\x1b[?25$p\x1b[4$p\x1b[?999$p");
        assert_eq!(emu.take_responses(), b"\x1b[?25;1$y\x1b[4;2$y\x1b[?999;0$y");
        emu.feed(b"\x1b[?25l\x1b[?25$p");
        assert_eq!(emu.take_responses(), b"\x1b[?25;2$y");
        emu.feed(b"\x1b[3;5H\x1b[?6n");
        assert_eq!(emu.take_responses(), b"\x1b[?3;5R");

        emu.feed(b"\x1b[1;31m\x1bP$qm\x1b\\");
        let responses = String::from_utf8(emu.take_responses()).unwrap();
        assert!(
            responses.contains("\x1bP1$r0;1;38;5;1m\x1b\\"),
            "{responses:?}"
        );
        emu.feed(b"\x1b[2;4r\x1bP$qr\x1b\\\x1b[4 q\x1bP$q q\x1b\\");
        let responses = String::from_utf8(emu.take_responses()).unwrap();
        assert!(responses.contains("\x1bP1$r2;4r\x1b\\"), "{responses:?}");
        assert!(responses.contains("\x1bP1$r4 q\x1b\\"), "{responses:?}");
        emu.feed(b"\x1b[>q");
        let responses = String::from_utf8(emu.take_responses()).unwrap();
        assert!(responses.starts_with("\x1bP>|Engawa "), "{responses:?}");
        emu.feed(b"\x1b[18t");
        assert_eq!(emu.take_responses(), b"\x1b[8;24;80t");
        emu.feed(b"\x1b[>4;2m\x1b[?4m");
        let responses = String::from_utf8(emu.take_responses()).unwrap();
        assert!(responses.contains("\x1b[>4;2m"), "{responses:?}");
        emu.feed(b"\x1b[?u");
        assert_eq!(emu.take_responses(), b"\x1b[?0u");

        emu.feed(b"\x1bP+q544e\x1b\\");
        let responses = String::from_utf8(emu.take_responses()).unwrap();
        assert!(
            responses.contains("\x1bP1+r544e=656e67617761\x1b\\"),
            "{responses:?}"
        );
    }

    #[test]
    fn emulator_modes_focus_alt_screen_soft_reset_and_resize() {
        let mut emu = TerminalEmulator::new(10, 3);
        emu.feed(b"main");
        emu.feed(b"\x1b[?1049h\x1b[Halt\x1b[?1049l");
        assert!(!emu.using_alt);
        assert_eq!(row_text(&emu, 0), "main");
        assert_eq!((emu.cursor_x, emu.cursor_y), (4, 0));

        assert_eq!(emu.set_focus(true), None);
        emu.feed(b"\x1b[?1004h");
        assert!(emu.focus_reporting());
        assert_eq!(emu.take_responses(), b"\x1b[I");
        assert_eq!(emu.set_focus(false), Some(b"\x1b[O".to_vec()));
        assert_eq!(emu.set_focus(true), Some(b"\x1b[I".to_vec()));
        emu.feed(b"\x1b[?1004l");
        assert_eq!(emu.set_focus(false), None);

        emu.feed(b"\x1b[?2004h\x1b[?1000h\x1b[?1002h\x1b[?1003h\x1b[?1006h");
        assert!(emu.bracketed_paste());
        assert_eq!(emu.mouse_mode(), MOUSE_TRACK_1003);
        assert!(emu.mouse_sgr());
        emu.feed(b"\x1b[?1003l\x1b[?9h");
        assert_eq!(emu.mouse_mode(), 0);
        assert!(emu.mouse_reporting());
        emu.feed(b"\x1b[?9l\x1b[?2004l");
        assert!(!emu.mouse_reporting());
        assert!(!emu.bracketed_paste());

        emu.feed(b"\x1b[?25l\x1b[1;31mX\x1b[!p");
        assert!(emu.cursor_visible);
        assert_eq!(emu.style, TermStyle::default());
        assert_eq!(row_text(&emu, 0), "mainX");
        emu.feed(b"\x1b#8");
        assert_eq!(row_text(&emu, 0), "EEEEEEEEEE");
        assert_eq!(row_text(&emu, 2), "EEEEEEEEEE");
        assert_eq!((emu.cursor_x, emu.cursor_y), (0, 0));

        let mut emu = TerminalEmulator::new(10, 6);
        emu.feed(b"0\r\n1\r\n2\r\n3\r\n4\r\n5");
        assert_eq!(emu.cursor_y, 5);
        emu.resize(10, 3);
        assert_eq!(row_text(&emu, 0), "3");
        assert_eq!(row_text(&emu, 1), "4");
        assert_eq!(row_text(&emu, 2), "5");
        assert_eq!(emu.cursor_y, 2);
        assert_eq!(emu.scrollback.len(), 3);
        assert_eq!(line_text(&emu.scrollback[0]), "0");
    }

    #[cfg(windows)]
    #[test]
    fn conpty_environment_advertises_xterm_capabilities() {
        let session = TerminalPanel::spawn(
            Some("cmd.exe /C echo %TERM% %COLORTERM% %TERM_PROGRAM%".into()),
            None,
            80,
            10,
            None,
        )
        .expect("spawn environment terminal");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let mut text = String::new();
        while std::time::Instant::now() < deadline {
            text = session.plain_text();
            if text.contains("xterm-256color truecolor") && !text.contains("%TERM_PROGRAM%") {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        assert!(
            text.contains("xterm-256color truecolor") && !text.contains("%TERM_PROGRAM%"),
            "terminal environment not observed: {text:?}"
        );
    }

    #[test]
    fn emulator_c1_controls_and_apc_are_handled() {
        let mut emu = TerminalEmulator::new(8, 2);
        emu.feed(&[0x9b, b'3', b'1', b'm', b'X']);
        assert_eq!(row_text(&emu, 0), "X");
        assert_eq!(emu.active_screen()[0][0].style.fg, TermColor::Indexed(1));
        emu.feed(b"\x1b_ignored payload\x1b\\Y");
        assert_eq!(row_text(&emu, 0), "XY");
        emu.feed(b"\x1b[1;1H\x1b(0lqk\x1b(B");
        assert_eq!(row_text(&emu, 0), "┌─┐");
    }

    #[test]
    fn terminal_mouse_reporting_encodings_follow_modes() {
        let content = Rect::new(10, 5, 80, 24);
        let mouse =
            |local_x: u16, local_y: u16, kind, shift: bool, alt: bool, ctrl: bool| MouseEvent {
                x: content.x + local_x,
                y: content.y + local_y,
                x_frac: 0,
                y_frac: 0,
                kind,
                clicks: 0,
                ctrl,
                alt,
                shift,
                wheel_x: 0,
                wheel_y: 0,
            };
        let legacy = MouseReportConfig {
            mode: MOUSE_TRACK_1000,
            ..MouseReportConfig::default()
        };
        assert_eq!(
            encode_mouse_report(
                mouse(
                    2,
                    2,
                    MouseKind::Down(MouseButton::Left),
                    false,
                    false,
                    false
                ),
                content,
                legacy
            ),
            Some(vec![0x1b, b'[', b'M', 32, 35, 35])
        );
        assert_eq!(
            encode_mouse_report(
                mouse(2, 2, MouseKind::Up(MouseButton::Left), true, false, false),
                content,
                legacy
            ),
            Some(vec![0x1b, b'[', b'M', 32 + 3 + 4, 35, 35])
        );
        assert_eq!(
            encode_mouse_report(
                mouse(
                    2,
                    2,
                    MouseKind::Drag(MouseButton::Left),
                    false,
                    false,
                    false
                ),
                content,
                legacy
            ),
            None
        );

        let sgr = MouseReportConfig {
            mode: MOUSE_TRACK_1000,
            sgr: true,
            ..MouseReportConfig::default()
        };
        assert_eq!(
            encode_mouse_report(
                mouse(2, 2, MouseKind::Down(MouseButton::Left), false, false, true),
                content,
                sgr
            ),
            Some(b"\x1b[<16;3;3M".to_vec())
        );
        assert_eq!(
            encode_mouse_report(
                mouse(2, 2, MouseKind::Up(MouseButton::Left), false, false, false),
                content,
                sgr
            ),
            Some(b"\x1b[<0;3;3m".to_vec())
        );
        assert_eq!(
            encode_mouse_report(
                mouse(2, 2, MouseKind::ScrollUp, false, false, false),
                content,
                sgr
            ),
            Some(b"\x1b[<64;3;3M".to_vec())
        );
        assert_eq!(
            encode_mouse_report(
                mouse(2, 2, MouseKind::Down(MouseButton::Right), true, true, false),
                content,
                sgr
            ),
            Some(b"\x1b[<14;3;3M".to_vec())
        );

        let button = MouseReportConfig {
            mode: MOUSE_TRACK_1002,
            sgr: true,
            ..MouseReportConfig::default()
        };
        assert_eq!(
            encode_mouse_report(
                mouse(
                    2,
                    2,
                    MouseKind::Drag(MouseButton::Left),
                    false,
                    false,
                    false
                ),
                content,
                button
            ),
            Some(b"\x1b[<32;3;3M".to_vec())
        );
        assert_eq!(
            encode_mouse_report(
                mouse(2, 2, MouseKind::Move, false, false, false),
                content,
                button
            ),
            None
        );
        let any = MouseReportConfig {
            mode: MOUSE_TRACK_1003,
            sgr: true,
            ..MouseReportConfig::default()
        };
        assert_eq!(
            encode_mouse_report(
                mouse(2, 2, MouseKind::Move, false, false, false),
                content,
                any
            ),
            Some(b"\x1b[<35;3;3M".to_vec())
        );

        let urxvt = MouseReportConfig {
            mode: MOUSE_TRACK_1000,
            urxvt: true,
            ..MouseReportConfig::default()
        };
        assert_eq!(
            encode_mouse_report(
                mouse(
                    4,
                    1,
                    MouseKind::Down(MouseButton::Middle),
                    false,
                    false,
                    false
                ),
                content,
                urxvt
            ),
            Some(b"\x1b[1;5;2M".to_vec())
        );
        assert_eq!(
            encode_mouse_report(
                mouse(
                    4,
                    1,
                    MouseKind::Up(MouseButton::Middle),
                    false,
                    false,
                    false
                ),
                content,
                urxvt
            ),
            Some(b"\x1b[3;5;2M".to_vec())
        );

        let utf8 = MouseReportConfig {
            mode: MOUSE_TRACK_1000,
            utf8: true,
            ..MouseReportConfig::default()
        };
        let report = encode_mouse_report(
            mouse(
                100,
                0,
                MouseKind::Down(MouseButton::Left),
                false,
                false,
                false,
            ),
            content,
            utf8,
        )
        .unwrap();
        let mut expected = vec![0x1b, b'[', b'M', 32];
        let mut buffer = [0u8; 4];
        expected.extend_from_slice(
            char::from_u32(133)
                .unwrap()
                .encode_utf8(&mut buffer)
                .as_bytes(),
        );
        expected.push(33);
        assert_eq!(report, expected);

        let pixels = MouseReportConfig {
            mode: MOUSE_TRACK_1000,
            sgr_pixels: true,
            ..MouseReportConfig::default()
        };
        let mut pixel_mouse = mouse(
            4,
            2,
            MouseKind::Down(MouseButton::Left),
            false,
            false,
            false,
        );
        pixel_mouse.x_frac = 128;
        assert_eq!(
            encode_mouse_report(pixel_mouse, content, pixels),
            Some(b"\x1b[<0;37;33M".to_vec())
        );

        let x10 = MouseReportConfig {
            x10: true,
            ..MouseReportConfig::default()
        };
        assert_eq!(
            encode_mouse_report(
                mouse(
                    2,
                    2,
                    MouseKind::Down(MouseButton::Left),
                    false,
                    false,
                    false
                ),
                content,
                x10
            ),
            Some(vec![0x1b, b'[', b'M', 32, 35, 35])
        );
        assert_eq!(
            encode_mouse_report(
                mouse(2, 2, MouseKind::Up(MouseButton::Left), false, false, false),
                content,
                x10
            ),
            None
        );
    }

    #[test]
    fn keyboard_modes_encode_modified_keys() {
        let key = |key, ctrl, alt, shift| KeyEvent {
            key,
            ctrl,
            alt,
            shift,
        };
        assert_eq!(
            encode_key(key(Key::Char('c'), true, true, false), false),
            Some(vec![0x1b, 3])
        );
        assert_eq!(
            encode_key(key(Key::Char('x'), false, true, false), false),
            Some(vec![0x1b, b'x'])
        );
        assert_eq!(
            encode_key(key(Key::Up, false, true, false), false),
            Some(b"\x1b[1;3A".to_vec())
        );
        assert_eq!(
            encode_key(key(Key::Up, false, false, false), true),
            Some(b"\x1bOA".to_vec())
        );
        assert_eq!(
            encode_key(key(Key::Home, false, false, false), true),
            Some(b"\x1bOH".to_vec())
        );
        assert_eq!(
            encode_key(key(Key::Home, false, true, false), true),
            Some(b"\x1b[1;3H".to_vec())
        );
        assert_eq!(
            encode_key(key(Key::F(1), false, false, false), false),
            Some(b"\x1bOP".to_vec())
        );
        assert_eq!(
            encode_key(key(Key::F(1), false, true, false), false),
            Some(b"\x1b[1;3P".to_vec())
        );
        assert_eq!(
            encode_key(key(Key::F(13), false, false, false), false),
            Some(b"\x1b[25~".to_vec())
        );
        assert_eq!(
            encode_key(key(Key::F(24), true, false, false), false),
            Some(b"\x1b[45;5~".to_vec())
        );
        assert_eq!(
            encode_key(key(Key::BackTab, true, false, true), false),
            Some(b"\x1b[1;6Z".to_vec())
        );

        let modes = TerminalInputModes {
            modify_other_keys: 2,
            ..TerminalInputModes::default()
        };
        assert_eq!(
            encode_key_with(key(Key::Char('c'), true, true, false), modes),
            Some(b"\x1b[27;7;99~".to_vec())
        );
        assert_eq!(
            encode_key_with(key(Key::Char('C'), true, false, true), modes),
            Some(b"\x1b[27;6;67~".to_vec())
        );
        assert_eq!(
            encode_key_with(key(Key::Enter, true, false, false), modes),
            Some(b"\x1b[27;5;13~".to_vec())
        );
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
        emu.scroll_to_scrollbar_position(0.0, 2);
        assert_eq!(emu.view_offset, 2);
        emu.scroll_to_scrollbar_position(1.0, 2);
        assert_eq!(emu.view_offset, 0);
        emu.view_offset = 0;
        emu.begin_scrollbar_drag(DragMode::Right, 1.0, 2);
        emu.update_scrollbar_drag(0.0, 2);
        assert_eq!(emu.view_offset, 2);
        emu.scrollbar_drag = None;
        assert_eq!(emu.view_offset, 2);
    }

    #[test]
    fn terminal_scrollbar_accepts_fractional_cell_coordinates() {
        let mut emu = TerminalEmulator::new(10, 4);
        for index in 0..500 {
            emu.feed(format!("line {index}\r\n").as_bytes());
        }
        let max_start = emu.scrollback.len();
        emu.scroll_to_scrollbar_position(2.0, 20);
        let low = emu.view_offset;
        emu.scroll_to_scrollbar_position(2.5, 20);
        let mid = emu.view_offset;
        emu.scroll_to_scrollbar_position(2.99, 20);
        let high = emu.view_offset;
        assert!(low > mid && mid > high, "{low} {mid} {high}");
        assert!(low <= max_start);

        // Right-button relative scrolling also updates smoothly within a row.
        emu.view_offset = 100;
        emu.begin_scrollbar_drag(DragMode::Right, 5.0, 20);
        emu.update_scrollbar_drag(4.75, 20);
        assert!(emu.view_offset > 100 && emu.view_offset < 103);
        let previous = emu.view_offset;
        emu.update_scrollbar_drag(4.5, 20);
        assert!(emu.view_offset > previous && emu.view_offset <= 103);
    }

    #[test]
    fn cancel_pointer_drag_restores_scroll_offset_and_clears_selection() {
        let mut emu = TerminalEmulator::new(5, 2);
        emu.feed(b"1\r\n2\r\n3\r\n4");
        emu.view_offset = 1;
        emu.begin_scrollbar_drag(DragMode::Right, 1.0, 2);
        emu.update_scrollbar_drag(0.0, 2);
        assert_ne!(emu.view_offset, 1);
        assert_eq!(emu.pointer_drag_kind(), Some("scrollbar"));
        assert!(emu.cancel_pointer_drag());
        assert_eq!(emu.view_offset, 1);
        assert!(emu.pointer_drag_kind().is_none());
        assert!(!emu.cancel_pointer_drag());

        emu.begin_selection(0, 0, SelectionMode::Chars);
        emu.update_selection(1, 2);
        assert_eq!(emu.pointer_drag_kind(), Some("selection"));
        assert!(emu.cancel_pointer_drag());
        assert!(emu.selection.is_none());
        assert!(!emu.selecting);
        assert!(emu.pointer_drag_kind().is_none());

        // A completed selection is not a drag and must survive Esc.
        emu.begin_selection(0, 0, SelectionMode::Chars);
        emu.update_selection(0, 3);
        emu.finish_selection();
        assert!(emu.selected_text().is_some());
        assert!(!emu.cancel_pointer_drag());
        assert!(emu.selected_text().is_some());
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
