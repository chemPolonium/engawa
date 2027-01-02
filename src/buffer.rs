//! Unified logical character buffer.
//!
//! Directory listings, text files, REPL output/input, command bars, task lists
//! and future search/output panels are all [`LogicalBuffer`] values: a text
//! model backed by Canvat's [`TextInputState`] editing core plus semantic
//! annotations, executable ranges, row selection and vector decorations.
//! Rendering reuses Canvat's grid, text clipping, boundary rules, scrollbar and
//! vector primitives without inventing a separate widget per panel type.

use std::collections::BTreeSet;
use std::path::PathBuf;

use canvat::{
    Color, Fill, Key, KeyEvent, MouseButton, MouseEvent, MouseKind, Rect, ScrollState, Style,
    TextInputState, ThemePalette, View, char_width,
};

/// A styled character range (character offsets into the buffer text).
#[derive(Clone, Debug, PartialEq)]
pub struct BufferSpan {
    pub start: usize,
    pub end: usize,
    pub style: Style,
}

impl BufferSpan {
    pub fn new(start: usize, end: usize, style: Style) -> Self {
        Self { start, end, style }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TaskHotspot {
    Cancel,
    Pause,
    Resume,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HotspotAction {
    Command { name: String },
    DirectoryPath(PathBuf),
    DirectoryRow(usize),
    TaskAction { id: u64, action: TaskHotspot },
    SearchResult(String),
    SearchMatch { index: usize },
    FileSetEntry(usize),
    HelpEntry(usize),
    OperationPlanRow(usize),
    CompareRow(usize),
    IpcRegion { command: String },
}

#[derive(Clone, Debug, PartialEq)]
pub struct BufferHotspot {
    pub start: usize,
    pub end: usize,
    pub action: HotspotAction,
}

impl BufferHotspot {
    pub fn new(start: usize, end: usize, action: HotspotAction) -> Self {
        Self { start, end, action }
    }
}

/// Optional vector decoration anchored to a logical row / column range.
#[derive(Clone, Debug, PartialEq)]
pub enum Decoration {
    ProgressBar {
        row: usize,
        col: u16,
        width: u16,
        ratio: f32,
    },
    Divider {
        row: usize,
    },
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BufferMetrics {
    pub content: Rect,
    pub total_lines: usize,
    pub visible_lines: usize,
    pub cursor_line: usize,
    pub cursor_col: usize,
}

pub struct LogicalBuffer {
    input: TextInputState,
    readonly: bool,
    single_line: bool,
    wrap: bool,
    wrap_prefix: String,
    wrap_prefix_style: Style,
    show_scrollbar: bool,
    follow_tail: bool,
    follow_pending: bool,
    spans: Vec<BufferSpan>,
    hotspots: Vec<BufferHotspot>,
    decorations: Vec<Decoration>,
    selected_rows: BTreeSet<usize>,
    pub cursor_row: Option<usize>,
    composition: String,
    view_row: usize,
    view_col: usize,
    scrollbar_state: ScrollState,
    scroll_to_cursor: bool,
    reveal_pending: bool,
    last_content: Rect,
    last_rect: Rect,
    last_total_lines: usize,
    drag_anchor: Option<usize>,
    drag_origin: Option<(usize, Option<(usize, usize)>)>,
    last_activity_tick: u64,
    undo_stack: Vec<(String, usize)>,
    redo_stack: Vec<(String, usize)>,
}

impl LogicalBuffer {
    pub fn readonly() -> Self {
        let mut input = TextInputState::new();
        input = input.multiline(true);
        Self {
            input,
            readonly: true,
            single_line: false,
            wrap: false,
            wrap_prefix: String::new(),
            wrap_prefix_style: Style::new(),
            show_scrollbar: true,
            follow_tail: false,
            follow_pending: false,
            spans: Vec::new(),
            hotspots: Vec::new(),
            decorations: Vec::new(),
            selected_rows: BTreeSet::new(),
            cursor_row: None,
            composition: String::new(),
            view_row: 0,
            view_col: 0,
            scrollbar_state: ScrollState::new(),
            scroll_to_cursor: false,
            reveal_pending: false,
            last_content: Rect::default(),
            last_rect: Rect::default(),
            last_total_lines: 0,
            drag_anchor: None,
            drag_origin: None,
            last_activity_tick: 0,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
        }
    }

    pub fn editable(single_line: bool) -> Self {
        let mut input = TextInputState::new();
        input = input.multiline(!single_line);
        Self {
            input,
            readonly: false,
            single_line,
            wrap: false,
            wrap_prefix: String::new(),
            wrap_prefix_style: Style::new(),
            show_scrollbar: !single_line,
            follow_tail: false,
            follow_pending: false,
            spans: Vec::new(),
            hotspots: Vec::new(),
            decorations: Vec::new(),
            selected_rows: BTreeSet::new(),
            cursor_row: None,
            composition: String::new(),
            view_row: 0,
            view_col: 0,
            scrollbar_state: ScrollState::new(),
            scroll_to_cursor: true,
            reveal_pending: false,
            last_content: Rect::default(),
            last_rect: Rect::default(),
            last_total_lines: 0,
            drag_anchor: None,
            drag_origin: None,
            last_activity_tick: 0,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
        }
    }

    pub fn is_readonly(&self) -> bool {
        self.readonly
    }

    pub fn is_single_line(&self) -> bool {
        self.single_line
    }

    /// Soft-wrap single-line content across the rendered rect height. Used by
    /// column/panel menu bars so long menus wrap like Acme/Anvil tags.
    pub fn set_wrap(&mut self, wrap: bool) {
        self.wrap = wrap;
    }

    /// Set the non-editable title prefix rendered inline before wrapped
    /// single-line content (panel tag lines flow title + commands together).
    pub fn set_wrap_prefix(&mut self, text: &str, style: Style) {
        self.wrap_prefix.clear();
        self.wrap_prefix.push_str(text);
        self.wrap_prefix_style = style;
    }

    pub fn set_show_scrollbar(&mut self, show: bool) {
        self.show_scrollbar = show;
        if !show {
            self.scrollbar_state.clear_scrollbar_hover();
        }
    }

    pub fn set_follow_tail(&mut self, follow: bool) {
        self.follow_tail = follow;
        if follow {
            self.follow_pending = true;
        }
    }

    pub fn text(&self) -> &str {
        self.input.text()
    }

    pub fn set_text(&mut self, text: impl AsRef<str>) {
        self.input.set_text(text);
        self.spans.clear();
        self.hotspots.clear();
        self.decorations.clear();
        self.selected_rows.clear();
        self.cursor_row = None;
        self.composition.clear();
        self.undo_stack.clear();
        self.redo_stack.clear();
        self.drag_anchor = None;
        self.drag_origin = None;
        self.view_row = 0;
        self.view_col = 0;
        self.follow_pending = self.follow_tail;
        self.scroll_to_cursor = true;
        self.reveal_pending = false;
    }

    fn max_view_row(&self) -> usize {
        let lines = self.visual_line_count();
        let h = self.last_content.h as usize;
        lines.saturating_sub(h.max(1))
    }

    /// Append text to a (usually read-only) buffer. When follow-tail is on and
    /// the viewport is already at the bottom, the next render follows the tail;
    /// scrolling up pauses following until the user returns to the bottom.
    pub fn append_text(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        let at_bottom =
            self.follow_pending || self.last_content.h == 0 || self.view_row >= self.max_view_row();
        let mut content = self.input.text().to_string();
        content.push_str(text);
        self.input.set_text(&content);
        self.undo_stack.clear();
        self.redo_stack.clear();
        if self.follow_tail && at_bottom {
            self.follow_pending = true;
        }
    }

    pub fn line_count(&self) -> usize {
        self.input.line_count()
    }

    pub fn line(&self, row: usize) -> Option<&str> {
        self.input.line(row)
    }

    pub fn cursor(&self) -> usize {
        self.input.cursor()
    }

    pub fn selection(&self) -> Option<(usize, usize)> {
        self.input.selection()
    }

    pub fn selected_text(&self) -> Option<String> {
        self.input.copy_selection()
    }

    pub fn select_all(&mut self) {
        if !self.readonly {
            self.input.select_all();
        }
    }

    pub fn set_cursor(&mut self, char_index: usize) {
        self.input.select_range(char_index, char_index);
        self.scroll_to_cursor = true;
    }

    pub fn select_range(&mut self, start: usize, end: usize) {
        self.input.select_range(start, end);
        self.scroll_to_cursor = true;
    }

    /// Select a range in a read-only buffer and scroll it into view on the
    /// next render (used when jumping from search results to an editor line).
    pub fn reveal_range(&mut self, start: usize, end: usize) {
        self.input.select_range(start, end);
        self.scroll_to_cursor = true;
        self.reveal_pending = true;
    }

    pub fn clear_selection(&mut self) {
        self.input.clear_selection();
    }

    pub fn touch(&mut self, ticks: u64) {
        self.last_activity_tick = ticks;
    }

    fn snapshot(&self) -> (String, usize) {
        (self.input.text().to_string(), self.input.cursor())
    }

    fn push_undo(&mut self) {
        self.undo_stack.push(self.snapshot());
        if self.undo_stack.len() > 200 {
            self.undo_stack.remove(0);
        }
        self.redo_stack.clear();
    }

    fn restore_snapshot(&mut self, (text, cursor): (String, usize)) {
        self.input.set_text(&text);
        self.input.select_range(cursor, cursor);
        self.scroll_to_cursor = true;
    }

    pub fn undo(&mut self) -> bool {
        if self.readonly {
            return false;
        }
        let Some(prev) = self.undo_stack.pop() else {
            return false;
        };
        let current = self.snapshot();
        self.redo_stack.push(current);
        self.restore_snapshot(prev);
        true
    }

    pub fn redo(&mut self) -> bool {
        if self.readonly {
            return false;
        }
        let Some(next) = self.redo_stack.pop() else {
            return false;
        };
        let current = self.snapshot();
        self.undo_stack.push(current);
        self.restore_snapshot(next);
        true
    }

    pub fn insert_text(&mut self, text: &str) -> bool {
        if self.readonly || text.is_empty() {
            return false;
        }
        self.push_undo();
        self.input.insert(text);
        self.scroll_to_cursor = true;
        true
    }

    pub fn paste_text(&mut self, text: &str) -> bool {
        if self.readonly || text.is_empty() {
            return false;
        }
        self.push_undo();
        self.input.paste(text);
        self.scroll_to_cursor = true;
        true
    }

    /// Replace the character range `start..end` with `text` as one undoable
    /// edit and leave the cursor after the inserted text.
    pub fn replace_range(&mut self, start: usize, end: usize, text: &str) -> bool {
        if self.readonly {
            return false;
        }
        let len = self.input.text().chars().count();
        let start = start.min(len);
        let end = end.clamp(start, len);
        self.push_undo();
        self.input.select_range(start, end);
        self.input.insert(text);
        self.scroll_to_cursor = true;
        true
    }

    pub fn copy_selection(&self) -> Option<String> {
        self.input.copy_selection()
    }

    pub fn cut_selection(&mut self) -> Option<String> {
        if self.readonly {
            return None;
        }
        let selected = self.input.copy_selection()?;
        self.push_undo();
        self.input.cut_selection();
        self.scroll_to_cursor = true;
        Some(selected)
    }

    /// Handle an editing key. Returns `true` if consumed/changed.
    pub fn handle_key(&mut self, key: KeyEvent, ticks: u64) -> bool {
        if self.readonly {
            return false;
        }
        self.last_activity_tick = ticks;
        if key.ctrl && !key.alt && !key.shift {
            if matches!(key.key, Key::Char('z' | 'Z')) {
                return self.undo();
            }
            if matches!(key.key, Key::Char('y' | 'Y')) {
                return self.redo();
            }
            if matches!(key.key, Key::Char('a' | 'A')) {
                self.input.select_all();
                return true;
            }
        }
        if !key.ctrl && !key.alt {
            if key.key == Key::Tab && !self.single_line {
                return self.insert_text("    ");
            }
            if self.single_line && matches!(key.key, Key::Enter) {
                return false;
            }
        }
        let before = self.input.text().to_string();
        let handled = self.input.handle_key(key, ticks);
        if handled {
            self.scroll_to_cursor = true;
        }
        if handled && self.input.text() != before {
            // Recreate the pre-edit snapshot from `before` (handle_key already
            // applied the edit, so rebuild the cursor conservatively at 0 if
            // needed; in practice input cursor is the post-edit cursor).
            let cursor_after = self.input.cursor();
            let delta =
                self.input.text().chars().count() as isize - before.chars().count() as isize;
            let before_cursor = (cursor_after as isize - delta).max(0) as usize;
            self.undo_stack.push((before, before_cursor));
            if self.undo_stack.len() > 200 {
                self.undo_stack.remove(0);
            }
            self.redo_stack.clear();
        }
        handled
    }

    pub fn set_spans(&mut self, spans: Vec<BufferSpan>) {
        self.spans = spans;
    }

    pub fn spans(&self) -> &[BufferSpan] {
        &self.spans
    }

    pub fn set_hotspots(&mut self, hotspots: Vec<BufferHotspot>) {
        self.hotspots = hotspots;
    }

    pub fn hotspots(&self) -> &[BufferHotspot] {
        &self.hotspots
    }

    pub fn set_decorations(&mut self, decorations: Vec<Decoration>) {
        self.decorations = decorations;
    }

    pub fn add_hotspot(&mut self, hotspot: BufferHotspot) {
        self.hotspots.push(hotspot);
    }

    pub fn clear_annotations(&mut self) {
        self.spans.clear();
        self.hotspots.clear();
        self.decorations.clear();
    }

    pub fn set_composition(&mut self, text: impl Into<String>) {
        self.composition = text.into();
        self.scroll_to_cursor = true;
    }

    pub fn clear_composition(&mut self) {
        self.composition.clear();
    }

    pub fn composition(&self) -> Option<&str> {
        if self.composition.is_empty() {
            None
        } else {
            Some(&self.composition)
        }
    }

    pub fn set_selected_rows(&mut self, rows: BTreeSet<usize>) {
        self.selected_rows = rows;
    }

    pub fn selected_rows(&self) -> &BTreeSet<usize> {
        &self.selected_rows
    }

    pub fn set_cursor_row(&mut self, row: Option<usize>) {
        self.cursor_row = row;
    }

    pub fn view_row(&self) -> usize {
        self.view_row
    }

    /// Number of visual rows after soft wrapping to `width` cells.
    pub fn wrapped_line_count(&self, width: u16) -> usize {
        if self.wrap && width > 0 {
            let (chars, _, _) = self.wrapped_content();
            Self::wrapped_rows(&chars, width as usize).len()
        } else {
            self.line_count()
        }
    }

    fn visual_line_count(&self) -> usize {
        self.wrapped_line_count(self.last_content.w)
    }

    pub fn set_view_row(&mut self, row: usize) {
        let max = self.visual_line_count().saturating_sub(1);
        self.view_row = row.min(max);
        self.follow_pending = false;
        self.reveal_pending = false;
    }

    pub fn scroll_by(&mut self, delta: i32) -> bool {
        let lines = self.visual_line_count();
        let h = self.last_content.h as usize;
        let max = lines.saturating_sub(h.max(1));
        let next = (self.view_row as i64 + i64::from(delta)).clamp(0, max as i64) as usize;
        let changed = next != self.view_row;
        self.view_row = next;
        self.scroll_to_cursor = false;
        self.reveal_pending = false;
        self.follow_pending = false;
        changed
    }

    pub fn ensure_row_visible(&mut self, row: usize, height: u16) {
        let h = height.max(1) as usize;
        if row < self.view_row {
            self.view_row = row;
        } else if row >= self.view_row + h {
            self.view_row = row + 1 - h;
        }
    }

    /// Ensure a logical line is visible, accounting for earlier soft-wrapped
    /// visual rows when wrapping is enabled.
    pub fn ensure_logical_row_visible(&mut self, row: usize, height: u16) {
        let width = self.last_content.w;
        if self.wrap && width > 0 {
            let (chars, _, _) = self.wrapped_content();
            let rows = Self::wrapped_rows(&chars, width as usize);
            let ranges = self.line_ranges();
            if let Some((line_start, _)) = ranges.get(row).copied() {
                let visual = rows
                    .iter()
                    .position(|(start, end)| line_start >= *start && line_start <= *end)
                    .unwrap_or(0);
                self.ensure_row_visible(visual, height);
                return;
            }
        }
        self.ensure_row_visible(row, height);
    }

    pub fn scroll_to_bottom(&mut self, height: u16) {
        let lines = self.visual_line_count();
        self.view_row = lines.saturating_sub(height.max(1) as usize);
    }

    fn scrollbar_lane(&self) -> Option<Rect> {
        if !self.show_scrollbar || self.last_rect.w <= 4 || self.last_content.h == 0 {
            return None;
        }
        if self.last_total_lines <= self.last_content.h as usize {
            return None;
        }
        Some(Rect::new(
            self.last_rect.right().saturating_sub(1),
            self.last_rect.y,
            1,
            self.last_rect.h,
        ))
    }

    fn sync_scrollbar_state(&mut self, total_lines: usize, viewport: u16) {
        self.scrollbar_state.set_len(total_lines);
        self.scrollbar_state.set_viewport(viewport);
        self.scrollbar_state.scroll_to(self.view_row);
    }

    /// Toggle the transient scrollbar hover/drag highlight. Rendering feeds
    /// this into Canvat's `ScrollState::set_scrollbar_hover`, which selects the
    /// theme's highlighted scrollbar style (accent thumb/border).
    pub fn set_scrollbar_hover(&mut self, hovered: bool) {
        if hovered && self.scrollbar_lane().is_some() {
            self.scrollbar_state.set_scrollbar_hover(true);
        } else {
            self.scrollbar_state.clear_scrollbar_hover();
        }
    }

    pub fn clear_scrollbar_hover(&mut self) {
        self.scrollbar_state.clear_scrollbar_hover();
    }

    pub fn scrollbar_hovered(&self) -> bool {
        self.scrollbar_state.is_scrollbar_hovered()
    }

    pub fn scrollbar_hit(&self, x: u16, y: u16) -> bool {
        self.scrollbar_lane()
            .is_some_and(|lane| lane.contains(x, y))
    }

    /// Map a continuous pointer row (`y + y_frac / 256`) to the scrollbar
    /// track's coordinate range `0..=track`. Using sub-cell coordinates keeps
    /// thumb drags smooth in pixel space instead of jumping a whole cell's
    /// worth of document lines at once. Spreading the first and last cell over
    /// the full track endpoints still guarantees that dragging to either edge
    /// reaches the start or end of the buffer.
    fn scrollbar_pointer(lane: Rect, pointer_y: f32) -> f32 {
        if lane.h <= 1 {
            return 0.0;
        }
        let span = f32::from(lane.h - 1);
        if span <= 0.0 {
            return 0.0;
        }
        let relative = (pointer_y - f32::from(lane.y)).max(0.0);
        (relative / span * f32::from(lane.h)).clamp(0.0, f32::from(lane.h))
    }

    /// Compute the pointer's grab offset inside the scrollbar thumb when a
    /// drag starts at `(x, pointer_y)`, where `pointer_y` is a continuous row
    /// coordinate (`y + y_frac / 256`). Clicking the track recenters the thumb
    /// at the pointer. Returns `None` when the scrollbar lane is not active.
    pub fn scrollbar_grab_offset_frac(&self, x: u16, pointer_y: f32) -> Option<f32> {
        let lane = self.scrollbar_lane()?;
        let row = pointer_y.floor() as i64;
        if row < i64::from(lane.y) || row >= i64::from(lane.bottom()) || x != lane.x {
            return None;
        }
        let total = self.last_total_lines as f32;
        let viewport = self.last_content.h as f32;
        let max_offset = total - viewport;
        if max_offset <= 0.0 {
            return None;
        }
        let track = f32::from(lane.h);
        let thumb = ((track * viewport) / total).clamp(f32::EPSILON, track);
        let travel = (track - thumb).max(0.0);
        let start = if travel > 0.0 {
            (self.view_row.min((total - viewport) as usize) as f32 / max_offset) * travel
        } else {
            0.0
        };
        let pointer = Self::scrollbar_pointer(lane, pointer_y);
        if pointer >= start && pointer <= start + thumb {
            Some((pointer - start).clamp(0.0, thumb))
        } else {
            Some(thumb / 2.0)
        }
    }

    /// Integer-row convenience wrapper around
    /// [`LogicalBuffer::scrollbar_grab_offset_frac`].
    pub fn scrollbar_grab_offset(&self, x: u16, y: u16) -> Option<f32> {
        self.scrollbar_grab_offset_frac(x, f32::from(y))
    }

    /// Update the viewport from a continuous drag position in the scrollbar
    /// lane. The `grab_offset` is the distance (in cells) from the thumb top
    /// to the pointer captured by [`LogicalBuffer::scrollbar_grab_offset_frac`].
    pub fn scrollbar_drag_to_frac(&mut self, pointer_y: f32, grab_offset: f32) {
        let Some(lane) = self.scrollbar_lane() else {
            return;
        };
        let total = self.last_total_lines as f32;
        let viewport = self.last_content.h as f32;
        let max_offset = total - viewport;
        if max_offset <= 0.0 {
            return;
        }
        let track = f32::from(lane.h);
        let thumb = ((track * viewport) / total).clamp(f32::EPSILON, track);
        let travel = (track - thumb).max(0.0);
        let pointer = Self::scrollbar_pointer(lane, pointer_y);
        let start = (pointer - grab_offset).clamp(0.0, travel);
        let offset = if travel > 0.0 {
            ((start / travel) * max_offset).round() as usize
        } else {
            0
        };
        self.view_row = offset.min(max_offset.max(0.0) as usize);
        self.scroll_to_cursor = false;
        self.follow_pending = false;
    }

    /// Integer-row convenience wrapper around
    /// [`LogicalBuffer::scrollbar_drag_to_frac`].
    pub fn scrollbar_drag_to(&mut self, y: u16, grab_offset: f32) {
        self.scrollbar_drag_to_frac(f32::from(y), grab_offset);
    }

    /// Character ranges of each logical line: `(start, end)` excluding `\n`.
    fn line_ranges(&self) -> Vec<(usize, usize)> {
        let mut out = Vec::new();
        let mut start = 0usize;
        for (idx, ch) in self.input.text().chars().enumerate() {
            if ch == '\n' {
                out.push((start, idx));
                start = idx + 1;
            }
        }
        let total = self.input.text().chars().count();
        out.push((start, total));
        out
    }

    fn wrapped_content(&self) -> (Vec<char>, usize, usize) {
        let mut chars: Vec<char> = self.wrap_prefix.chars().collect();
        let prefix_len = chars.len();
        let command = self.input.text();
        let mut command_offset = prefix_len;
        if prefix_len > 0 && !command.is_empty() && !self.wrap_prefix.ends_with(char::is_whitespace)
        {
            chars.push(' ');
            command_offset = chars.len();
        }
        chars.extend(command.chars());
        (chars, prefix_len, command_offset)
    }

    /// Wrap characters into `(start, end)` global character ranges that fit
    /// `width` display cells, breaking rows at newlines and soft wraps.
    fn wrapped_rows(chars: &[char], width: usize) -> Vec<(usize, usize)> {
        if chars.is_empty() {
            return vec![(0, 0)];
        }
        let width = width.max(1);
        let mut rows = Vec::new();
        let mut start = 0usize;
        let mut col = 0usize;
        for (idx, ch) in chars.iter().enumerate() {
            if *ch == '\n' {
                rows.push((start, idx));
                start = idx + 1;
                col = 0;
                continue;
            }
            let w = char_width(*ch).max(1) as usize;
            if col > 0 && col + w > width {
                rows.push((start, idx));
                start = idx;
                col = 0;
            }
            col += w;
        }
        rows.push((start, chars.len()));
        rows
    }

    fn wrapped_cursor_position(
        chars: &[char],
        rows: &[(usize, usize)],
        cursor: usize,
    ) -> (usize, u16) {
        let cursor = cursor.min(chars.len());
        for (row, (start, end)) in rows.iter().enumerate() {
            let last_row = row + 1 == rows.len();
            let next_starts_later = rows.get(row + 1).is_none_or(|next_row| next_row.0 > *end);
            if cursor < *end || ((last_row || next_starts_later) && cursor <= *end) {
                let col = chars[*start..cursor.min(*end)]
                    .iter()
                    .map(|ch| char_width(*ch))
                    .fold(0u16, u16::saturating_add);
                return (row, col);
            }
        }
        (rows.len().saturating_sub(1), 0)
    }

    fn line_col_of_char(&self, ranges: &[(usize, usize)], char_index: usize) -> (usize, usize) {
        let total = self.input.text().chars().count();
        let idx = char_index.min(total);
        for (row, (start, end)) in ranges.iter().enumerate() {
            if idx <= *end || row + 1 == ranges.len() {
                return (
                    row,
                    idx.saturating_sub(*start).min(end.saturating_sub(*start)),
                );
            }
        }
        (0, 0)
    }

    fn display_col_of_char_in_line(&self, line: &str, col: usize) -> u16 {
        line.chars()
            .take(col)
            .map(char_width)
            .fold(0u16, |a, b| a.saturating_add(b))
    }

    pub fn cursor_line_col(&self) -> (usize, u16) {
        let ranges = self.line_ranges();
        let (row, col) = self.line_col_of_char(&ranges, self.cursor());
        let line = self.line(row).unwrap_or("");
        (row, self.display_col_of_char_in_line(line, col))
    }

    /// Map a buffer-local screen cell to `(line, char column within line)`.
    pub fn hit_position(&self, x: u16, y: u16) -> Option<(usize, usize)> {
        let area = self.last_content;
        if area.is_empty() || x < area.x || y < area.y || x >= area.right() || y >= area.bottom() {
            return None;
        }
        let row = self.view_row + (y - area.y) as usize;
        let ranges = self.line_ranges();
        if row >= ranges.len() {
            return None;
        }
        let target = self.view_col as u32 + (x - area.x) as u32;
        let line = self.line(row).unwrap_or("");
        let mut col = 0u32;
        for (ci, ch) in line.chars().enumerate() {
            let w = char_width(ch).max(1) as u32;
            if target < col + w {
                return Some((row, ci));
            }
            col += w;
        }
        Some((row, line.chars().count()))
    }

    pub fn row_at(&self, x: u16, y: u16) -> Option<usize> {
        self.hit_position(x, y).map(|(row, _)| row)
    }

    pub fn last_content_height(&self) -> u16 {
        self.last_content.h
    }

    /// Move the edit cursor to a screen cell within the last rendered rect.
    pub fn cursor_from_screen(&mut self, x: u16, y: u16) {
        let idx = self.char_index_at_point(x, y);
        self.set_cursor(idx);
        self.scroll_to_cursor = true;
    }

    pub fn hotspot_at(&self, x: u16, y: u16) -> Option<HotspotAction> {
        let area = self.last_content;
        if area.is_empty() || !area.contains(x, y) {
            return None;
        }
        if self.wrap {
            let (chars, _prefix_len, command_offset) = self.wrapped_content();
            let rows = Self::wrapped_rows(&chars, area.w as usize);
            let row = (self.view_row + (y - area.y) as usize).min(rows.len().saturating_sub(1));
            let (start, end) = rows[row];
            let target = (x - area.x) as usize;
            let mut col = 0usize;
            let mut pointer_char = None;
            for (idx, ch) in chars.iter().enumerate().take(end).skip(start) {
                let w = char_width(*ch).max(1) as usize;
                if target >= col && target < col + w {
                    pointer_char = Some(idx);
                    break;
                }
                col += w;
            }
            let combined = pointer_char?;
            if combined < command_offset {
                return None;
            }
            let char_idx = combined - command_offset;
            return self
                .hotspots
                .iter()
                .find(|h| char_idx >= h.start && char_idx < h.end)
                .map(|h| h.action.clone());
        }
        let row = self.view_row + (y - area.y) as usize;
        let ranges = self.line_ranges();
        let (line_start, line_end) = *ranges.get(row)?;
        let line = self.line(row)?;
        let target_col = self.view_col as u32 + (x - area.x) as u32;
        // Find the character index under the pointer, if any.
        let mut display_col = 0u32;
        let mut pointer_char = None;
        for (ci, ch) in line.chars().enumerate() {
            let w = char_width(ch).max(1) as u32;
            if target_col >= display_col && target_col < display_col + w {
                pointer_char = Some(line_start + ci);
                break;
            }
            display_col += w;
        }
        let char_idx = pointer_char?;
        self.hotspots
            .iter()
            .find(|h| {
                char_idx >= h.start && char_idx < h.end && h.end <= line_end.max(line_start) + 1
            })
            .map(|h| h.action.clone())
    }

    /// Convert a buffer-local cell to a character index for editing.
    fn char_index_at_point(&self, x: u16, y: u16) -> usize {
        let area = self.last_content;
        let total = self.input.text().chars().count();
        if area.is_empty() {
            return 0;
        }
        if self.wrap {
            let (chars, _prefix_len, command_offset) = self.wrapped_content();
            let command_total = self.input.text().chars().count();
            let rows = Self::wrapped_rows(&chars, area.w as usize);
            let clamped_y = y.clamp(area.y, area.bottom().saturating_sub(1));
            let row =
                (self.view_row + (clamped_y - area.y) as usize).min(rows.len().saturating_sub(1));
            let (start, end) = rows[row];
            let target = if x < area.x { 0 } else { (x - area.x) as usize };
            let mut col = 0usize;
            for (idx, ch) in chars.iter().enumerate().take(end).skip(start) {
                let w = char_width(*ch).max(1) as usize;
                if target < col + w {
                    let combined = if target > col + w / 2 { idx + 1 } else { idx };
                    return combined.saturating_sub(command_offset).min(command_total);
                }
                col += w;
            }
            return end.saturating_sub(command_offset).min(command_total);
        }
        let ranges = self.line_ranges();
        let clamped_y = y.clamp(area.y, area.bottom().saturating_sub(1));
        let row =
            (self.view_row + (clamped_y - area.y) as usize).min(ranges.len().saturating_sub(1));
        let (start, end) = ranges[row];
        let line = self.line(row).unwrap_or("");
        let local_x = if x < area.x { 0 } else { (x - area.x) as u32 };
        let target = self.view_col as u32 + local_x;
        let mut col = 0u32;
        for (ci, ch) in line.chars().enumerate() {
            let w = char_width(ch).max(1) as u32;
            if target < col + w {
                let char_offset = if target > col + w / 2 { ci + 1 } else { ci };
                return (start + char_offset).min(end).min(total);
            }
            col += w;
        }
        end.min(total)
    }

    /// Mouse interaction for an editable buffer rendered into its last rect.
    pub fn handle_mouse_edit(&mut self, mouse: MouseEvent, ticks: u64) -> bool {
        if self.readonly {
            return false;
        }
        let handled = match mouse.kind {
            MouseKind::Down(MouseButton::Left) => {
                let idx = self.char_index_at_point(mouse.x, mouse.y);
                self.last_activity_tick = ticks;
                let origin = (self.input.cursor(), self.input.selection());
                if mouse.clicks >= 3 {
                    self.input.select_all();
                    self.drag_anchor = None;
                    self.drag_origin = None;
                } else if mouse.clicks >= 2 {
                    self.drag_origin = Some(origin);
                    let text: Vec<char> = self.input.text().chars().collect();
                    let mut start = idx.min(text.len());
                    let mut end = start;
                    while start > 0 && (text[start - 1].is_alphanumeric() || text[start - 1] == '_')
                    {
                        start -= 1;
                    }
                    while end < text.len() && (text[end].is_alphanumeric() || text[end] == '_') {
                        end += 1;
                    }
                    if start == end && end < text.len() {
                        end += 1;
                    }
                    self.input.select_range(start, end);
                    self.drag_anchor = Some(start);
                } else if mouse.shift {
                    self.drag_origin = None;
                    self.input.select_range(self.input.cursor(), idx);
                } else {
                    self.drag_origin = Some(origin);
                    self.input.select_range(idx, idx);
                    self.drag_anchor = Some(idx);
                }
                true
            }
            MouseKind::Drag(MouseButton::Left) => {
                if let Some(anchor) = self.drag_anchor {
                    let idx = self.char_index_at_point(mouse.x, mouse.y);
                    self.input.select_range(anchor, idx);
                    self.last_activity_tick = ticks;
                    true
                } else {
                    false
                }
            }
            MouseKind::Up(MouseButton::Left) => {
                self.drag_origin = None;
                self.drag_anchor.take().is_some()
            }
            _ => false,
        };
        if handled {
            self.scroll_to_cursor = true;
        }
        handled
    }

    pub fn is_text_dragging(&self) -> bool {
        self.drag_anchor.is_some()
    }

    /// Cancel an active mouse selection drag and restore the caret/selection
    /// that existed before the drag started.
    pub fn cancel_text_drag(&mut self) -> bool {
        if self.drag_anchor.take().is_none() {
            self.drag_origin = None;
            return false;
        }
        if let Some((cursor, selection)) = self.drag_origin.take() {
            if let Some((start, end)) = selection {
                self.input.select_range(start, end);
            } else {
                self.input.select_range(cursor, cursor);
            }
            self.scroll_to_cursor = true;
        }
        true
    }

    fn style_for_char(
        &self,
        base: Style,
        char_idx: usize,
        selection: Option<(usize, usize)>,
        palette: &ThemePalette,
    ) -> Style {
        let mut style = base;
        for span in &self.spans {
            if char_idx >= span.start && char_idx < span.end {
                if span.style.fg != Color::Reset {
                    style.fg = span.style.fg;
                }
                if span.style.bg != Color::Reset {
                    style.bg = span.style.bg;
                }
                style.mods = style.mods.union(span.style.mods);
            }
        }
        if let Some((s, e)) = selection
            && char_idx >= s
            && char_idx < e
        {
            style.bg = palette.accent_bg;
            style.fg = palette.strong;
            style.mods = style.mods.union(canvat::Mods::BOLD);
        }
        style
    }

    /// Render a soft-wrapped single-line buffer (panel tag/command bars).
    fn render_wrapped(
        &mut self,
        view: &mut View<'_>,
        rect: Rect,
        palette: &ThemePalette,
        background: Color,
        focused: bool,
        ticks: u64,
    ) -> BufferMetrics {
        let has_scrollbar = self.show_scrollbar && rect.w > 4;
        let content = Rect::new(
            rect.x,
            rect.y,
            rect.w.saturating_sub(u16::from(has_scrollbar)),
            rect.h,
        );
        self.last_rect = rect;
        self.last_content = content;
        let base = Style::new().fg(palette.text).bg(background);
        view.fill_style(content, base);
        if has_scrollbar {
            let lane = Rect::new(rect.right().saturating_sub(1), rect.y, 1, rect.h);
            view.fill_style(lane, Style::new().fg(palette.text).bg(background));
        }
        if content.is_empty() || content.w == 0 {
            self.last_total_lines = 0;
            return BufferMetrics::default();
        }
        let (chars, _prefix_len, command_offset) = self.wrapped_content();
        let rows = Self::wrapped_rows(&chars, content.w as usize);
        let total_lines = rows.len();
        self.last_total_lines = total_lines;
        let cursor_char = self.cursor();
        let cursor_combined = command_offset.saturating_add(cursor_char).min(chars.len());
        let (cursor_row, cursor_col) =
            Self::wrapped_cursor_position(&chars, &rows, cursor_combined);
        if self.scroll_to_cursor && (!self.readonly || self.reveal_pending) {
            let h = content.h as usize;
            if cursor_row < self.view_row {
                self.view_row = cursor_row;
            } else if cursor_row >= self.view_row + h {
                self.view_row = cursor_row + 1 - h;
            }
            self.scroll_to_cursor = false;
            self.reveal_pending = false;
        }
        let max_view_row = total_lines.saturating_sub(content.h as usize);
        if self.follow_tail && self.follow_pending {
            self.view_row = max_view_row;
            self.follow_pending = false;
        }
        self.view_row = self.view_row.min(max_view_row);

        let selection = self.selection();
        let ranges = self.line_ranges();
        let preedit_active = !self.readonly && focused && !self.composition.is_empty();
        let preedit_width = if preedit_active {
            canvat::text_width(&self.composition)
        } else {
            0
        };
        for screen_row in 0..content.h {
            let row_idx = self.view_row + screen_row as usize;
            let Some(&(start, end)) = rows.get(row_idx) else {
                break;
            };
            let logical_row = ranges
                .iter()
                .position(|(line_start, line_end)| start >= *line_start && start <= *line_end)
                .unwrap_or(0);
            let mut row_base = base;
            if self.selected_rows.contains(&logical_row) {
                row_base.bg = palette.selection_row;
                row_base.fg = palette.strong;
            }
            if self.cursor_row == Some(logical_row) && !self.selected_rows.contains(&logical_row) {
                row_base.bg = palette.panel_alt;
                row_base.fg = palette.strong;
            }
            let y = content.y + screen_row;
            let mut col = 0u16;
            for (idx, ch) in chars.iter().enumerate().take(end).skip(start) {
                let style = if idx < command_offset {
                    self.wrap_prefix_style
                } else {
                    let command_idx = idx - command_offset;
                    self.style_for_char(row_base, command_idx, selection, palette)
                };
                let mut buf = [0u8; 4];
                let cell = ch.encode_utf8(&mut buf);
                if col < content.w {
                    view.print(content.x.saturating_add(col), y, cell, style);
                }
                col = col.saturating_add(char_width(*ch).max(1));
            }
        }

        // Vector decorations anchored to logical rows map to their first
        // visual wrapped row.
        for deco in &self.decorations {
            match deco {
                Decoration::ProgressBar {
                    row,
                    col,
                    width,
                    ratio,
                } => {
                    let Some(line_start) = ranges.get(*row).map(|r| r.0) else {
                        continue;
                    };
                    let Some(visual_row) = rows.iter().position(|(start, _)| *start == line_start)
                    else {
                        continue;
                    };
                    if visual_row < self.view_row
                        || visual_row >= self.view_row + content.h as usize
                    {
                        continue;
                    }
                    let y = content.y + (visual_row - self.view_row) as u16;
                    let x = content.x.saturating_add(*col);
                    let max_w = content.right().saturating_sub(x);
                    let w = (*width).min(max_w);
                    if w == 0 {
                        continue;
                    }
                    let mut canvas = view.vector(Rect::new(x, y, w, 1));
                    canvas.fill_rect(0.0, 0.28, w as f32, 0.44, Fill::new(palette.border_soft));
                    let fill_w = (w as f32 * ratio.clamp(0.0, 1.0)).max(0.0);
                    if fill_w > 0.0 {
                        canvas.fill_rect(0.0, 0.28, fill_w, 0.44, Fill::new(palette.accent));
                    }
                }
                Decoration::Divider { row } => {
                    let Some(line_start) = ranges.get(*row).map(|r| r.0) else {
                        continue;
                    };
                    let Some(visual_row) = rows.iter().position(|(start, _)| *start == line_start)
                    else {
                        continue;
                    };
                    if visual_row < self.view_row
                        || visual_row >= self.view_row + content.h as usize
                    {
                        continue;
                    }
                    let y = content.y + (visual_row - self.view_row) as u16;
                    view.hline(
                        content.x,
                        y,
                        content.w,
                        canvat::Line::thin(palette.border_soft),
                    );
                }
            }
        }

        if !self.readonly && focused {
            let cursor_screen =
                if cursor_row >= self.view_row && cursor_row < self.view_row + content.h as usize {
                    Some((
                        content.x + cursor_col.min(content.w.saturating_sub(1)),
                        content.y + (cursor_row - self.view_row) as u16,
                    ))
                } else {
                    None
                };
            let elapsed = ticks.saturating_sub(self.last_activity_tick);
            let visible = (elapsed / 6).is_multiple_of(2);
            if let Some((cx, cy)) = cursor_screen {
                if visible && self.composition.is_empty() {
                    let cursor_style = Style::new().fg(palette.background).bg(palette.primary);
                    let glyph = match chars.get(cursor_combined).copied() {
                        Some('\n') | None => ' ',
                        Some(ch) => ch,
                    };
                    let mut buf = [0u8; 4];
                    view.print(cx, cy, glyph.encode_utf8(&mut buf), cursor_style);
                }
                if !self.composition.is_empty() {
                    let preedit_style = Style::new()
                        .fg(palette.accent)
                        .bg(palette.popup)
                        .underline();
                    view.print(cx, cy, &self.composition, preedit_style);
                    let max_x = content.right().saturating_sub(1);
                    view.set_ime_position(cx.saturating_add(preedit_width).min(max_x), cy);
                } else {
                    view.set_ime_position(cx, cy);
                }
            }
        }

        if has_scrollbar {
            self.sync_scrollbar_state(total_lines, content.h);
            let lane = Rect::new(rect.right().saturating_sub(1), rect.y, 1, rect.h);
            let style = palette.scrollbar_style();
            self.scrollbar_state.draw_scrollbar(view, lane, &style);
        }

        BufferMetrics {
            content,
            total_lines,
            visible_lines: content.h as usize,
            cursor_line: cursor_row,
            cursor_col: cursor_col as usize,
        }
    }

    /// Render into `rect` using Canvat grid primitives. Returns geometry metrics.
    pub fn render(
        &mut self,
        view: &mut View<'_>,
        rect: Rect,
        palette: &ThemePalette,
        background: Color,
        focused: bool,
        ticks: u64,
    ) -> BufferMetrics {
        if rect.is_empty() {
            self.last_rect = Rect::default();
            self.last_total_lines = 0;
            return BufferMetrics::default();
        }
        if self.wrap {
            return self.render_wrapped(view, rect, palette, background, focused, ticks);
        }
        let lines: Vec<String> = self.input.text().split('\n').map(str::to_string).collect();
        let total_lines = lines.len();
        let has_scrollbar = self.show_scrollbar && rect.w > 4;
        let content = Rect::new(
            rect.x,
            rect.y,
            rect.w.saturating_sub(u16::from(has_scrollbar)),
            rect.h,
        );
        self.last_rect = rect;
        self.last_total_lines = total_lines;
        self.last_content = content;
        let base = Style::new().fg(palette.text).bg(background);
        view.fill_style(content, base);
        if has_scrollbar {
            let lane = Rect::new(rect.right().saturating_sub(1), rect.y, 1, rect.h);
            view.fill_style(lane, Style::new().fg(palette.text).bg(background));
        }
        if content.is_empty() {
            return BufferMetrics::default();
        }

        // Keep the edit cursor visible only after cursor-moving actions, not
        // when the user scrolls the viewport away from the cursor.
        let (cursor_line, cursor_col) = self.cursor_line_col();
        if self.scroll_to_cursor && (!self.readonly || self.reveal_pending) {
            let h = content.h as usize;
            if cursor_line < self.view_row {
                self.view_row = cursor_line;
            } else if cursor_line >= self.view_row + h {
                self.view_row = cursor_line + 1 - h;
            }
            let w = content.w;
            if cursor_col < self.view_col as u16 {
                self.view_col = cursor_col as usize;
            } else if cursor_col >= (self.view_col as u16).saturating_add(w) && w > 0 {
                self.view_col = (cursor_col + 1 - w) as usize;
            }
            self.scroll_to_cursor = false;
            self.reveal_pending = false;
        }
        let max_view_row = total_lines.saturating_sub(content.h as usize);
        if self.follow_tail && self.follow_pending {
            self.view_row = max_view_row;
            self.follow_pending = false;
        }
        self.view_row = self.view_row.min(max_view_row);

        let ranges = self.line_ranges();
        let selection = self.selection();
        let content_w = content.w;
        let view_col = self.view_col;
        let view_col_limit = view_col.saturating_add(content_w as usize);
        let preedit_active = !self.readonly && focused && !self.composition.is_empty();
        let preedit_width = if preedit_active {
            canvat::text_width(&self.composition)
        } else {
            0
        };
        let cursor_char = self.cursor();
        for screen_row in 0..content.h {
            let line_idx = self.view_row + screen_row as usize;
            let Some(line) = lines.get(line_idx) else {
                break;
            };
            let y = content.y + screen_row;
            let mut row_base = base;
            if self.selected_rows.contains(&line_idx) {
                row_base.bg = palette.selection_row;
                row_base.fg = palette.strong;
            }
            if self.cursor_row == Some(line_idx) && !self.selected_rows.contains(&line_idx) {
                row_base.bg = palette.panel_alt;
                row_base.fg = palette.strong;
            }
            let line_start = ranges.get(line_idx).map(|r| r.0).unwrap_or(0);

            // Group characters into styled runs clipped horizontally.
            let mut display_col = 0u16;
            let mut run_text = String::new();
            let mut run_style: Option<Style> = None;
            let mut run_x = 0u16;
            let flush = |view: &mut View<'_>, text: &str, style: Style, x: u16| {
                if !text.is_empty() && x < content_w {
                    view.print(content.x.saturating_add(x), y, text, style);
                }
            };
            for (ci, ch) in line.chars().enumerate() {
                let width = char_width(ch).max(1);
                let char_idx = line_start + ci;
                let style = self.style_for_char(row_base, char_idx, selection, palette);
                let start = display_col;
                display_col = display_col.saturating_add(width);
                let start_usize = usize::from(start);
                if start_usize >= view_col_limit {
                    break;
                }
                if usize::from(display_col) <= view_col {
                    continue;
                }
                let mut x = start_usize.saturating_sub(view_col) as u16;
                if preedit_active && line_idx == cursor_line && char_idx >= cursor_char {
                    x = x.saturating_add(preedit_width);
                }
                if run_style != Some(style)
                    || (!run_text.is_empty()
                        && run_x.saturating_add(canvat::text_width(&run_text)) != x)
                {
                    if let Some(prev_style) = run_style.take() {
                        flush(view, &run_text, prev_style, run_x);
                    }
                    run_text.clear();
                    run_style = Some(style);
                    run_x = x;
                }
                run_text.push(ch);
            }
            if let Some(style) = run_style {
                flush(view, &run_text, style, run_x);
            }
        }

        // Vector decorations (progress bars etc.).
        for deco in &self.decorations {
            match deco {
                Decoration::ProgressBar {
                    row,
                    col,
                    width,
                    ratio,
                } => {
                    if *row < self.view_row || *row >= self.view_row + content.h as usize {
                        continue;
                    }
                    let y = content.y + (*row - self.view_row) as u16;
                    let x = content.x.saturating_add(*col);
                    let max_w = content.right().saturating_sub(x);
                    let w = (*width).min(max_w);
                    if w == 0 {
                        continue;
                    }
                    let mut canvas = view.vector(Rect::new(x, y, w, 1));
                    canvas.fill_rect(0.0, 0.28, w as f32, 0.44, Fill::new(palette.border_soft));
                    let fill_w = (w as f32 * ratio.clamp(0.0, 1.0)).max(0.0);
                    if fill_w > 0.0 {
                        canvas.fill_rect(0.0, 0.28, fill_w, 0.44, Fill::new(palette.accent));
                    }
                }
                Decoration::Divider { row } => {
                    if *row < self.view_row || *row >= self.view_row + content.h as usize {
                        continue;
                    }
                    let y = content.y + (*row - self.view_row) as u16;
                    view.hline(
                        content.x,
                        y,
                        content.w,
                        canvat::Line::thin(palette.border_soft),
                    );
                }
            }
        }

        // Edit cursor and IME composition preedit.
        if !self.readonly && focused {
            let cursor_screen = if cursor_line >= self.view_row
                && cursor_line < self.view_row + content.h as usize
                && usize::from(cursor_col) >= self.view_col
                && usize::from(cursor_col) < self.view_col.saturating_add(content_w as usize)
            {
                Some((
                    content.x + (usize::from(cursor_col) - self.view_col) as u16,
                    content.y + (cursor_line - self.view_row) as u16,
                ))
            } else {
                None
            };
            let elapsed = ticks.saturating_sub(self.last_activity_tick);
            let visible = (elapsed / 6).is_multiple_of(2);
            if let Some((cx, cy)) = cursor_screen {
                if visible && self.composition.is_empty() {
                    let cursor_style = Style::new().fg(palette.background).bg(palette.primary);
                    let ranges = self.line_ranges();
                    let (_, cursor_char_col) = self.line_col_of_char(&ranges, self.cursor());
                    let line = self.line(cursor_line).unwrap_or("");
                    let glyph = line.chars().nth(cursor_char_col).unwrap_or(' ');
                    let mut buf = [0u8; 4];
                    let text = if glyph == '\n' {
                        " "
                    } else {
                        glyph.encode_utf8(&mut buf)
                    };
                    view.print(cx, cy, text, cursor_style);
                }
                if !self.composition.is_empty() {
                    let preedit_style = Style::new()
                        .fg(palette.accent)
                        .bg(palette.popup)
                        .underline();
                    view.print(cx, cy, &self.composition, preedit_style);
                    let max_x = content.right().saturating_sub(1);
                    view.set_ime_position(cx.saturating_add(preedit_width).min(max_x), cy);
                } else {
                    view.set_ime_position(cx, cy);
                }
            }
        }

        // Vertical scrollbar on the right.
        if has_scrollbar {
            self.sync_scrollbar_state(total_lines, content.h);
            let lane = Rect::new(rect.right().saturating_sub(1), rect.y, 1, rect.h);
            let style = palette.scrollbar_style();
            self.scrollbar_state.draw_scrollbar(view, lane, &style);
        }

        BufferMetrics {
            content,
            total_lines,
            visible_lines: content.h as usize,
            cursor_line,
            cursor_col: cursor_col as usize,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use canvat::{Buffer, Theme};

    #[test]
    fn cancel_text_drag_restores_previous_caret_and_completed_selection_survives() {
        let mut buf = LogicalBuffer::editable(true);
        buf.set_show_scrollbar(false);
        buf.set_text("abcdef");
        let palette = Theme::orange().palette;
        let mut screen = Buffer::new(40, 4);
        let mut view = screen.view();
        buf.render(
            &mut view,
            Rect::new(0, 0, 40, 4),
            &palette,
            Color::hex(0xFFFFFF),
            true,
            0,
        );
        let mouse = |x: u16, kind: MouseKind| MouseEvent {
            x,
            y: 0,
            x_frac: 0,
            y_frac: 0,
            kind,
            clicks: 0,
            ctrl: false,
            alt: false,
            shift: false,
            wheel_x: 0,
            wheel_y: 0,
        };
        let initial_cursor = buf.cursor();
        let initial_selection = buf.selection();
        assert!(buf.handle_mouse_edit(mouse(2, MouseKind::Down(MouseButton::Left)), 0));
        assert!(buf.handle_mouse_edit(mouse(5, MouseKind::Drag(MouseButton::Left)), 0));
        assert!(buf.is_text_dragging());
        assert_eq!(buf.selection(), Some((2, 5)));
        // Esc/cancel restores the caret/selection that existed before the drag.
        assert!(buf.cancel_text_drag());
        assert!(!buf.is_text_dragging());
        assert_eq!(buf.selection(), initial_selection);
        assert_eq!(buf.cursor(), initial_cursor);
        assert!(!buf.cancel_text_drag());

        // Finishing the drag normally keeps the selection and is not a cancel.
        assert!(buf.handle_mouse_edit(mouse(1, MouseKind::Down(MouseButton::Left)), 0));
        assert!(buf.handle_mouse_edit(mouse(4, MouseKind::Drag(MouseButton::Left)), 0));
        assert!(buf.handle_mouse_edit(mouse(4, MouseKind::Up(MouseButton::Left)), 0));
        assert!(!buf.is_text_dragging());
        assert_eq!(buf.selection(), Some((1, 4)));
        assert!(!buf.cancel_text_drag());
        assert_eq!(buf.selection(), Some((1, 4)));
    }

    #[test]
    fn composition_preedit_renders_inline_at_cursor() {
        let mut buf = LogicalBuffer::editable(false);
        buf.set_text("ab");
        buf.set_cursor(1);
        buf.set_composition("XY");
        assert_eq!(buf.composition(), Some("XY"));
        let mut screen = Buffer::new(20, 3);
        let mut view = screen.view();
        buf.render(
            &mut view,
            Rect::new(0, 0, 20, 2),
            &Theme::orange().palette,
            Color::hex(0xFFFFFF),
            true,
            0,
        );
        let row: String = (0..4).map(|x| screen.cell(x, 0).ch).collect();
        assert_eq!(row, "aXYb", "composition should be previewed at cursor");
        buf.clear_composition();
        assert_eq!(buf.composition(), None);
    }

    #[test]
    fn editing_insert_delete_selection_and_undo() {
        let mut buf = LogicalBuffer::editable(false);
        buf.insert_text("hello\nworld");
        assert_eq!(buf.text(), "hello\nworld");
        buf.set_cursor(5);
        buf.insert_text("!");
        assert_eq!(buf.text(), "hello!\nworld");
        assert!(buf.undo());
        assert_eq!(buf.text(), "hello\nworld");
        assert!(buf.redo());
        assert_eq!(buf.text(), "hello!\nworld");
        buf.select_range(0, 5);
        assert_eq!(buf.selected_text().as_deref(), Some("hello"));
        assert_eq!(buf.cut_selection().as_deref(), Some("hello"));
        assert_eq!(buf.text(), "!\nworld");
    }

    #[test]
    fn logical_buffer_scrollbar_drag_updates_view_row() {
        let mut buf = LogicalBuffer::readonly();
        let text = (0..80)
            .map(|index| format!("line {index:02}"))
            .collect::<Vec<_>>()
            .join("\n");
        buf.set_text(&text);
        let mut screen = Buffer::new(40, 10);
        let mut view = screen.view();
        let theme = Theme::orange();
        buf.render(
            &mut view,
            Rect::new(0, 0, 40, 8),
            &theme.palette,
            Color::hex(0xFFFFFF),
            false,
            0,
        );
        let x = 39;
        assert!(buf.scrollbar_hit(x, 0));
        assert!(!buf.scrollbar_hit(38, 0));
        let bottom_grab = buf.scrollbar_grab_offset(x, 7).unwrap();
        buf.scrollbar_drag_to(7, bottom_grab);
        assert!(
            buf.view_row() > 0,
            "clicking the bottom track should scroll"
        );
        let top_grab = buf.scrollbar_grab_offset(x, 0).unwrap_or(0.0);
        buf.scrollbar_drag_to(0, top_grab);
        assert_eq!(buf.view_row(), 0, "dragging to the top returns to row 0");
        let bottom_grab = buf.scrollbar_grab_offset(x, 7).unwrap();
        buf.scrollbar_drag_to(7, bottom_grab);
        let max = buf.view_row();
        assert!(max >= 70, "dragging to the bottom reaches the end: {max}");
    }

    #[test]
    fn scrollbar_drag_uses_fractional_row_coordinates() {
        let mut buf = LogicalBuffer::readonly();
        let text = (0..400)
            .map(|index| format!("line {index:03}"))
            .collect::<Vec<_>>()
            .join("\n");
        buf.set_text(&text);
        let mut screen = Buffer::new(40, 10);
        let mut view = screen.view();
        let theme = Theme::orange();
        buf.render(
            &mut view,
            Rect::new(0, 0, 40, 8),
            &theme.palette,
            Color::hex(0xFFFFFF),
            false,
            0,
        );
        let x = 39;
        let grab = buf.scrollbar_grab_offset_frac(x, 4.0).unwrap();
        // All three positions share integer row 4; only the fractional part
        // changes. They must still produce distinct, smoothly spaced rows.
        buf.scrollbar_drag_to_frac(4.0, grab);
        let low = buf.view_row();
        buf.scrollbar_drag_to_frac(4.5, grab);
        let mid = buf.view_row();
        buf.scrollbar_drag_to_frac(4.99, grab);
        let high = buf.view_row();
        assert!(low < mid && mid < high, "{low} {mid} {high}");
        assert!(
            mid - low < 40,
            "half a cell should not jump the whole document: {low} -> {mid}"
        );
        let bottom_grab = buf.scrollbar_grab_offset_frac(x, 7.99).unwrap();
        buf.scrollbar_drag_to_frac(7.99, bottom_grab);
        assert!(buf.view_row() >= 390, "fractional bottom reaches end");
    }

    #[test]
    fn scrollbar_hover_highlight_survives_render_and_clears_without_overflow() {
        let mut buf = LogicalBuffer::readonly();
        let text = (0..120)
            .map(|index| format!("line {index:02}"))
            .collect::<Vec<_>>()
            .join("\n");
        buf.set_text(&text);
        let theme = Theme::orange();
        let mut screen = Buffer::new(40, 10);
        let mut view = screen.view();
        buf.render(
            &mut view,
            Rect::new(0, 0, 40, 8),
            &theme.palette,
            Color::hex(0xFFFFFF),
            false,
            0,
        );
        assert!(!buf.scrollbar_hovered());
        buf.set_scrollbar_hover(true);
        assert!(buf.scrollbar_hovered());
        // Re-rendering syncs length/viewport/offset without dropping hover.
        let mut screen = Buffer::new(40, 10);
        let mut view = screen.view();
        buf.render(
            &mut view,
            Rect::new(0, 0, 40, 8),
            &theme.palette,
            Color::hex(0xFFFFFF),
            false,
            0,
        );
        assert!(buf.scrollbar_hovered());
        buf.set_scrollbar_hover(false);
        assert!(!buf.scrollbar_hovered());

        // A short buffer has no active lane and ignores hover requests.
        buf.set_text("short");
        let mut screen = Buffer::new(40, 10);
        let mut view = screen.view();
        buf.render(
            &mut view,
            Rect::new(0, 0, 40, 8),
            &theme.palette,
            Color::hex(0xFFFFFF),
            false,
            0,
        );
        buf.set_scrollbar_hover(true);
        assert!(!buf.scrollbar_hovered());
    }

    #[test]
    fn readonly_buffer_rejects_edits() {
        let mut buf = LogicalBuffer::readonly();
        buf.set_text("abc");
        assert!(!buf.insert_text("x"));
        assert_eq!(buf.text(), "abc");
        let key = KeyEvent {
            key: Key::Char('x'),
            ctrl: false,
            alt: false,
            shift: false,
        };
        assert!(!buf.handle_key(key, 0));
    }

    #[test]
    fn command_hotspot_hit_testing_respects_spans() {
        let mut buf = LogicalBuffer::editable(true);
        buf.set_text("copy refresh");
        buf.set_hotspots(vec![
            BufferHotspot::new(
                0,
                4,
                HotspotAction::Command {
                    name: "copy".into(),
                },
            ),
            BufferHotspot::new(
                5,
                12,
                HotspotAction::Command {
                    name: "refresh".into(),
                },
            ),
        ]);
        let mut screen = Buffer::new(30, 3);
        let mut view = screen.view();
        buf.render(
            &mut view,
            Rect::new(2, 1, 20, 1),
            &Theme::orange().palette,
            Color::hex(0xFFFFFF),
            true,
            0,
        );
        assert_eq!(
            buf.hotspot_at(3, 1),
            Some(HotspotAction::Command {
                name: "copy".into()
            })
        );
        assert_eq!(
            buf.hotspot_at(9, 1),
            Some(HotspotAction::Command {
                name: "refresh".into()
            })
        );
        assert_eq!(buf.hotspot_at(3, 2), None);
    }

    #[test]
    fn render_writes_spans_and_row_selection() {
        let mut buf = LogicalBuffer::readonly();
        buf.set_text("alpha\nbeta\ngamma");
        buf.set_spans(vec![BufferSpan::new(
            0,
            5,
            Style::new().fg(Color::hex(0xAA0000)).bold(),
        )]);
        let mut screen = Buffer::new(12, 4);
        let mut view = screen.view();
        let metrics = buf.render(
            &mut view,
            Rect::new(0, 0, 12, 4),
            &Theme::orange().palette,
            Color::hex(0xFFFFFF),
            false,
            0,
        );
        assert_eq!(metrics.total_lines, 3);
        assert_eq!(screen.cell(0, 0).ch, 'a');
        assert_eq!(screen.cell(0, 0).style.fg, Color::hex(0xAA0000));
        assert!(screen.cell(0, 0).style.mods.contains(canvat::Mods::BOLD));
        assert_eq!(screen.cell(0, 2).ch, 'g');
    }

    #[test]
    fn wheel_scroll_can_move_editable_cursor_out_of_view_until_edit_moves_it_back() {
        let mut buf = LogicalBuffer::editable(false);
        buf.set_text(
            (0..40)
                .map(|i| format!("line {i}"))
                .collect::<Vec<_>>()
                .join("\n"),
        );
        buf.set_cursor(0);
        let palette = Theme::orange().palette;
        let mut screen = Buffer::new(30, 6);
        {
            let mut view = screen.view();
            buf.render(
                &mut view,
                Rect::new(0, 0, 30, 6),
                &palette,
                Color::hex(0xFFFFFF),
                true,
                0,
            );
        }
        assert_eq!(buf.view_row(), 0);
        // Wheel scroll moves the viewport away while the cursor stays on line 0.
        assert!(buf.scroll_by(10));
        {
            let mut view = screen.view();
            buf.render(
                &mut view,
                Rect::new(0, 0, 30, 6),
                &palette,
                Color::hex(0xFFFFFF),
                true,
                0,
            );
        }
        assert_eq!(
            buf.view_row(),
            10,
            "render must not snap back to the cursor"
        );
        // An edit brings the cursor and viewport back together.
        assert!(buf.insert_text("x"));
        {
            let mut view = screen.view();
            buf.render(
                &mut view,
                Rect::new(0, 0, 30, 6),
                &palette,
                Color::hex(0xFFFFFF),
                true,
                0,
            );
        }
        assert_eq!(buf.view_row(), 0);
    }

    #[test]
    fn wrapped_single_line_renders_multiple_rows_and_maps_hits() {
        let mut buf = LogicalBuffer::editable(true);
        buf.set_wrap(true);
        buf.set_text("aaa bbb ccc");
        buf.set_hotspots(vec![BufferHotspot::new(
            8,
            11,
            HotspotAction::Command { name: "ccc".into() },
        )]);
        let palette = Theme::orange().palette;
        let mut screen = Buffer::new(6, 3);
        let mut view = screen.view();
        let metrics = buf.render(
            &mut view,
            Rect::new(0, 0, 6, 3),
            &palette,
            Color::hex(0xFFFFFF),
            true,
            0,
        );
        assert_eq!(metrics.total_lines, 2);
        let row0: String = (0..6).map(|x| screen.cell(x, 0).ch).collect();
        let row1: String = (0..6).map(|x| screen.cell(x, 1).ch).collect();
        assert_eq!(row0, "aaa bb");
        assert!(row1.starts_with("b ccc"), "{row1:?}");
        assert_eq!(
            buf.hotspot_at(2, 1),
            Some(HotspotAction::Command { name: "ccc".into() })
        );
        buf.cursor_from_screen(2, 1);
        assert_eq!(buf.cursor(), 8);
    }

    #[test]
    fn wrapped_multiline_breaks_at_newlines_and_width() {
        let mut buf = LogicalBuffer::readonly();
        buf.set_wrap(true);
        buf.set_text("abcdef\nxyz");
        let palette = Theme::orange().palette;
        let mut screen = Buffer::new(4, 4);
        let mut view = screen.view();
        let metrics = buf.render(
            &mut view,
            Rect::new(0, 0, 4, 4),
            &palette,
            Color::hex(0xFFFFFF),
            false,
            0,
        );
        assert_eq!(metrics.total_lines, 3);
        let row = |y: u16| -> String { (0..4).map(|x| screen.cell(x, y).ch).collect() };
        assert!(row(0).starts_with("abcd"));
        assert!(row(1).starts_with("ef"));
        assert!(row(2).starts_with("xyz"));
    }

    #[test]
    fn wrapped_prefix_flows_into_command_text_and_maps_hits() {
        let mut buf = LogicalBuffer::editable(true);
        buf.set_wrap(true);
        buf.set_wrap_prefix("Title", Style::new().bold());
        buf.set_text("run stop");
        buf.set_hotspots(vec![BufferHotspot::new(
            4,
            8,
            HotspotAction::Command {
                name: "stop".into(),
            },
        )]);
        let palette = Theme::orange().palette;
        let mut screen = Buffer::new(9, 3);
        let mut view = screen.view();
        let metrics = buf.render(
            &mut view,
            Rect::new(0, 0, 9, 2),
            &palette,
            Color::hex(0xFFFFFF),
            true,
            0,
        );
        assert_eq!(metrics.total_lines, 2);
        let row0: String = (0..9).map(|x| screen.cell(x, 0).ch).collect();
        let row1: String = (0..9).map(|x| screen.cell(x, 1).ch).collect();
        assert_eq!(row0, "Title run");
        assert_eq!(row1.trim_end(), " stop");
        assert!(screen.cell(0, 0).style.mods.contains(canvat::Mods::BOLD));
        assert_eq!(
            buf.hotspot_at(1, 1),
            Some(HotspotAction::Command {
                name: "stop".into()
            })
        );
        buf.cursor_from_screen(1, 1);
        assert_eq!(buf.cursor(), 4);
    }

    #[test]
    fn scrolling_tracks_long_output() {
        let mut buf = LogicalBuffer::readonly();
        buf.set_follow_tail(true);
        buf.set_text(
            (0..30)
                .map(|i| format!("line {i}"))
                .collect::<Vec<_>>()
                .join("\n"),
        );
        let mut screen = Buffer::new(20, 5);
        let mut view = screen.view();
        let metrics = buf.render(
            &mut view,
            Rect::new(0, 0, 20, 5),
            &Theme::orange().palette,
            Color::hex(0xFFFFFF),
            false,
            0,
        );
        assert_eq!(metrics.visible_lines, 5);
        assert_eq!(buf.view_row(), 25);
        // Last visible row shows line 29.
        let text: String = (0..20).map(|x| screen.cell(x, 4).ch).collect::<String>();
        assert!(text.starts_with("line 29"), "{text:?}");
    }
}
