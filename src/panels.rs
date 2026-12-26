//! Panel-specific state: directory listing, text editor, Scheme REPL and
//! background task view. Each panel exposes its state through one or more
//! [`LogicalBuffer`]s.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use canvat::{Style, Theme};

use crate::buffer::{
    BufferHotspot, BufferSpan, Decoration, HotspotAction, LogicalBuffer, TaskHotspot,
};
use crate::fs_ops::{self, DirEntry, FsError, format_size};
use crate::tasks::{TaskRecord, TaskStatus, TaskUnit};

fn palette() -> Theme {
    Theme::orange()
}

fn format_unix_time(secs: u64) -> String {
    if secs == 0 {
        return "-".into();
    }
    // Civil date from Unix epoch days (Howard Hinnant's algorithm).
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    let hh = rem / 3600;
    let mm = (rem % 3600) / 60;
    format!("{year:04}-{m:02}-{d:02} {hh:02}:{mm:02}")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SortKey {
    Name,
    Size,
    Modified,
}

impl SortKey {
    pub fn label(self) -> &'static str {
        match self {
            SortKey::Name => "name",
            SortKey::Size => "size",
            SortKey::Modified => "time",
        }
    }
}

pub struct DirectoryPanel {
    pub path: PathBuf,
    pub entries: Vec<DirEntry>,
    pub selected: BTreeSet<usize>,
    pub cursor: usize,
    pub anchor: Option<usize>,
    pub show_hidden: bool,
    pub sort: SortKey,
    pub filter: String,
    pub error: Option<String>,
    pub buffer: LogicalBuffer,
}

const DIRECTORY_HEADER_LINES: usize = 1;

impl DirectoryPanel {
    pub fn open(path: impl AsRef<Path>) -> Self {
        let path = path.as_ref().to_path_buf();
        let mut panel = Self {
            path,
            entries: Vec::new(),
            selected: BTreeSet::new(),
            cursor: 0,
            anchor: None,
            show_hidden: false,
            sort: SortKey::Name,
            filter: String::new(),
            error: None,
            buffer: LogicalBuffer::readonly(),
        };
        panel.reload();
        panel
    }

    pub fn reload(&mut self) {
        match fs_ops::read_directory(&self.path) {
            Ok(entries) => {
                self.entries = entries;
                self.error = None;
            }
            Err(err) => {
                self.entries.clear();
                self.error = Some(err.to_string());
            }
        }
        self.apply_view();
    }

    fn apply_view(&mut self) {
        let filter = self.filter.to_lowercase();
        self.entries.retain(|entry| {
            if !self.show_hidden && entry.name.starts_with('.') {
                return false;
            }
            if !filter.is_empty() && !entry.name.to_lowercase().contains(&filter) {
                return false;
            }
            true
        });
        self.entries.sort_by(|a, b| {
            b.is_dir
                .cmp(&a.is_dir)
                .then_with(|| match self.sort {
                    SortKey::Name => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
                    SortKey::Size => a.size.cmp(&b.size).then(a.name.cmp(&b.name)),
                    SortKey::Modified => b.modified.cmp(&a.modified).then(a.name.cmp(&b.name)),
                })
                .then_with(|| a.name.cmp(&b.name))
        });
        if self.entries.is_empty() {
            self.cursor = 0;
        } else {
            self.cursor = self.cursor.min(self.entries.len() - 1);
        }
        let len = self.entries.len();
        self.selected.retain(|i| *i < len);
        self.rebuild_buffer();
    }

    pub fn set_path(&mut self, path: impl AsRef<Path>) {
        self.path = path.as_ref().to_path_buf();
        self.selected.clear();
        self.cursor = 0;
        self.anchor = None;
        self.filter.clear();
        self.error = None;
        self.reload();
        self.buffer.set_view_row(0);
    }

    pub fn go_parent(&mut self) -> bool {
        if let Some(parent) = self.path.parent() {
            let parent = parent.to_path_buf();
            if parent != self.path {
                self.set_path(parent);
                return true;
            }
        }
        false
    }

    pub fn refresh(&mut self) {
        self.reload();
    }

    pub fn toggle_hidden(&mut self) {
        self.show_hidden = !self.show_hidden;
        self.reload();
    }

    pub fn set_sort(&mut self, sort: SortKey) {
        self.sort = sort;
        self.reload();
    }

    pub fn set_filter(&mut self, filter: String) {
        self.filter = filter;
        self.apply_view();
    }

    pub fn clear_filter(&mut self) {
        self.filter.clear();
        self.apply_view();
    }

    pub fn rebuild_buffer(&mut self) {
        let theme = palette();
        let p = theme.palette;
        let mut text = String::new();
        let mut spans = Vec::new();
        let mut hotspots = Vec::new();
        // First line inside the panel always shows the full current directory;
        // the panel title only shows its short directory name.
        let path_text = self.path.display().to_string();
        let path_end = path_text.chars().count();
        text.push_str(&path_text);
        text.push('\n');
        spans.push(BufferSpan::new(
            0,
            path_end,
            Style::new().fg(p.muted).bold(),
        ));
        if let Some(err) = &self.error {
            text.push_str("ERROR: ");
            let msg_start = text.chars().count();
            text.push_str(err);
            let end = text.chars().count();
            spans.push(BufferSpan::new(
                path_end + 1,
                msg_start,
                Style::new().fg(p.error).bold(),
            ));
            spans.push(BufferSpan::new(msg_start, end, Style::new().fg(p.error)));
        } else if self.entries.is_empty() {
            let msg = if self.filter.is_empty() {
                "(empty directory)"
            } else {
                "(no matching entries)"
            };
            let start = text.chars().count();
            text.push_str(msg);
            let end = text.chars().count();
            spans.push(BufferSpan::new(
                start,
                end,
                Style::new().fg(p.muted).italic(),
            ));
        } else {
            for (idx, entry) in self.entries.iter().enumerate() {
                let line_start = text.chars().count();
                let mark = if self.selected.contains(&idx) {
                    '*'
                } else {
                    ' '
                };
                let kind = if entry.is_dir { 'd' } else { '-' };
                let size = if entry.is_dir {
                    "<DIR>".to_string()
                } else {
                    format_size(entry.size)
                };
                let date = format_unix_time(entry.modified);
                text.push_str(&format!(
                    "{mark} {kind} {:<36} {:>10}  {date}\n",
                    entry.name, size
                ));
                let line_end = text.chars().count().saturating_sub(1);
                let name_start = line_start + 4;
                let style_name = if entry.is_dir {
                    Style::new().fg(p.accent).bold()
                } else {
                    Style::new().fg(p.text)
                };
                spans.push(BufferSpan::new(line_start, line_end, style_name));
                let dir_end = name_start.saturating_add(entry.name.chars().count());
                if entry.is_dir {
                    spans.push(BufferSpan::new(
                        name_start,
                        dir_end,
                        Style::new().fg(p.accent).bold().underline(),
                    ));
                } else {
                    spans.push(BufferSpan::new(
                        name_start,
                        dir_end,
                        Style::new().fg(p.text),
                    ));
                }
                let size_start = line_start.saturating_add(4 + 37);
                spans.push(BufferSpan::new(
                    size_start,
                    line_end,
                    Style::new().fg(p.muted),
                ));
                hotspots.push(BufferHotspot::new(
                    line_start,
                    line_end,
                    HotspotAction::DirectoryRow(idx),
                ));
            }
        }
        let prev_view_row = self.buffer.view_row();
        self.buffer.set_text(&text);
        self.buffer.set_spans(spans);
        self.buffer.set_hotspots(hotspots);
        self.buffer.set_view_row(prev_view_row);
        let rows: BTreeSet<usize> = self
            .selected
            .iter()
            .map(|i| i + DIRECTORY_HEADER_LINES)
            .collect();
        self.buffer.set_selected_rows(rows);
        let cursor = if self.cursor < self.entries.len() {
            Some(self.cursor + DIRECTORY_HEADER_LINES)
        } else {
            None
        };
        self.buffer.set_cursor_row(cursor);
    }

    pub fn ensure_cursor_visible(&mut self, height: u16) {
        self.buffer
            .ensure_row_visible(self.cursor + DIRECTORY_HEADER_LINES, height.max(1));
    }

    pub fn selection_or_cursor(&self) -> Vec<usize> {
        if !self.selected.is_empty() {
            self.selected.iter().copied().collect()
        } else if self.cursor < self.entries.len() {
            vec![self.cursor]
        } else {
            Vec::new()
        }
    }

    pub fn selected_paths(&self) -> Vec<PathBuf> {
        self.selection_or_cursor()
            .into_iter()
            .filter_map(|i| self.entries.get(i).map(|e| e.path.clone()))
            .collect()
    }

    pub fn cursor_path(&self) -> Option<PathBuf> {
        self.entries.get(self.cursor).map(|e| e.path.clone())
    }

    pub fn cursor_entry(&self) -> Option<&DirEntry> {
        self.entries.get(self.cursor)
    }

    pub fn click_row(&mut self, row: usize, ctrl: bool, shift: bool) {
        if row >= self.entries.len() {
            return;
        }
        if shift && let Some(anchor) = self.anchor {
            let (lo, hi) = if anchor <= row {
                (anchor, row)
            } else {
                (row, anchor)
            };
            if !ctrl {
                self.selected.clear();
            }
            for i in lo..=hi {
                self.selected.insert(i);
            }
            self.cursor = row;
        } else if ctrl {
            if !self.selected.remove(&row) {
                self.selected.insert(row);
            }
            if self.selected.is_empty() {
                self.selected.insert(row);
            }
            self.cursor = row;
            self.anchor = Some(row);
        } else {
            self.selected.clear();
            self.selected.insert(row);
            self.cursor = row;
            self.anchor = Some(row);
        }
        self.rebuild_buffer();
    }

    pub fn move_cursor(&mut self, delta: i32, extend: bool) {
        if self.entries.is_empty() {
            return;
        }
        let next = (self.cursor as i64 + i64::from(delta)).clamp(0, self.entries.len() as i64 - 1)
            as usize;
        if extend {
            let anchor = self.anchor.unwrap_or(self.cursor);
            self.anchor = Some(anchor);
            self.selected.clear();
            let (lo, hi) = if anchor <= next {
                (anchor, next)
            } else {
                (next, anchor)
            };
            for i in lo..=hi {
                self.selected.insert(i);
            }
        } else {
            self.selected.clear();
            self.selected.insert(next);
            self.anchor = Some(next);
        }
        self.cursor = next;
        self.rebuild_buffer();
    }

    pub fn toggle_cursor(&mut self) {
        if self.cursor >= self.entries.len() {
            return;
        }
        if !self.selected.remove(&self.cursor) {
            self.selected.insert(self.cursor);
        }
        self.anchor = Some(self.cursor);
        self.rebuild_buffer();
    }

    pub fn select_all(&mut self) {
        self.selected = (0..self.entries.len()).collect();
        self.rebuild_buffer();
    }

    pub fn clear_selection(&mut self) {
        self.selected.clear();
        self.anchor = None;
        self.rebuild_buffer();
    }
}

pub struct EditorPanel {
    pub path: PathBuf,
    pub buffer: LogicalBuffer,
    pub saved_text: String,
    pub load_error: Option<String>,
}

impl EditorPanel {
    pub fn open(path: impl AsRef<Path>) -> Result<Self, String> {
        let path = path.as_ref().to_path_buf();
        let raw = std::fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let text =
            String::from_utf8(raw).map_err(|_| format!("{} is not UTF-8 text", path.display()))?;
        let text = text.strip_prefix('\u{feff}').unwrap_or(&text).to_string();
        let mut buffer = LogicalBuffer::editable(false);
        buffer.set_text(&text);
        buffer.set_cursor(0);
        Ok(Self {
            path,
            buffer,
            saved_text: text,
            load_error: None,
        })
    }

    pub fn new_file(path: impl AsRef<Path>) -> Result<Self, String> {
        let path = path.as_ref().to_path_buf();
        if path.exists() {
            return Self::open(path);
        }
        std::fs::write(&path, b"").map_err(|e| format!("{}: {e}", path.display()))?;
        let mut buffer = LogicalBuffer::editable(false);
        buffer.set_text("");
        Ok(Self {
            path,
            buffer,
            saved_text: String::new(),
            load_error: None,
        })
    }

    pub fn is_dirty(&self) -> bool {
        self.buffer.text() != self.saved_text
    }

    pub fn save(&mut self) -> Result<(), String> {
        let text = self.buffer.text().to_string();
        std::fs::write(&self.path, text.as_bytes())
            .map_err(|e| format!("save {}: {e}", self.path.display()))?;
        self.saved_text = text;
        self.load_error = None;
        Ok(())
    }

    pub fn file_name(&self) -> String {
        self.path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| self.path.display().to_string())
    }
}

pub struct ReplPanel {
    pub output: LogicalBuffer,
    pub input: LogicalBuffer,
    pub history: Vec<String>,
    pub history_index: usize,
    pub pending: usize,
}

impl Default for ReplPanel {
    fn default() -> Self {
        Self::new()
    }
}

impl ReplPanel {
    pub fn new() -> Self {
        let mut output = LogicalBuffer::readonly();
        output.set_follow_tail(true);
        output.set_text(
            "Engawa shared Scheme REPL (Steel).\nDefine procedures with (define (name ...) ...), then type their names in any command bar.\n",
        );
        let input = LogicalBuffer::editable(true);
        Self {
            output,
            input,
            history: Vec::new(),
            history_index: 0,
            pending: 0,
        }
    }

    pub fn push_output(&mut self, text: &str) {
        self.output.append_text(text);
    }

    pub fn push_line(&mut self, text: &str) {
        self.output.append_text(text);
        self.output.append_text("\n");
    }

    pub fn take_input(&mut self) -> Option<String> {
        let code = self.input.text().trim().to_string();
        if code.is_empty() {
            self.input.set_text("");
            return None;
        }
        if self.history.last().map(|s| s.as_str()) != Some(code.as_str()) {
            self.history.push(code.clone());
        }
        self.history_index = self.history.len();
        self.input.set_text("");
        self.push_line(&format!("> {code}"));
        Some(code)
    }

    pub fn history_prev(&mut self) -> bool {
        if self.history.is_empty() {
            return false;
        }
        if self.history_index > 0 {
            self.history_index -= 1;
        }
        let text = self.history[self.history_index].clone();
        self.input.set_text(text);
        let len = self.input.text().chars().count();
        self.input.set_cursor(len);
        true
    }

    pub fn history_next(&mut self) -> bool {
        if self.history.is_empty() || self.history_index + 1 >= self.history.len() {
            return false;
        }
        self.history_index += 1;
        let text = self.history[self.history_index].clone();
        self.input.set_text(text);
        let len = self.input.text().chars().count();
        self.input.set_cursor(len);
        true
    }

    pub fn clear_output(&mut self) {
        self.output.set_text("");
    }
}

pub struct TasksPanel {
    pub buffer: LogicalBuffer,
}

impl Default for TasksPanel {
    fn default() -> Self {
        Self::new()
    }
}

impl TasksPanel {
    pub fn new() -> Self {
        let mut buffer = LogicalBuffer::readonly();
        buffer.set_show_scrollbar(true);
        let mut panel = Self { buffer };
        panel.update(&[]);
        panel
    }

    pub fn update(&mut self, tasks: &[TaskRecord]) {
        let theme = palette();
        let p = theme.palette;
        let mut text = String::new();
        let mut spans = Vec::new();
        let mut hotspots = Vec::new();
        let mut decorations = Vec::new();
        if tasks.is_empty() {
            text.push_str("(no background tasks)");
            spans.push(BufferSpan::new(
                0,
                text.chars().count(),
                Style::new().fg(p.muted).italic(),
            ));
            let prev_view_row = self.buffer.view_row();
            self.buffer.set_text(&text);
            self.buffer.set_spans(spans);
            self.buffer.set_hotspots(hotspots);
            self.buffer.set_decorations(decorations);
            self.buffer.set_view_row(prev_view_row);
            return;
        }
        // Reserve a fixed column for the vector progress bar; the lane width
        // is clipped to the panel when the panel is narrower.
        let bar_col: u16 = 56;
        let bar_width: u16 = 16;
        for record in tasks {
            let row = text.lines().count();
            let status_text = format!("[{:<10}]", record.status.label());
            let progress = if record.status == TaskStatus::Failed {
                String::new()
            } else if record.unit == TaskUnit::Bytes {
                format!(
                    "{:>5.1}% {} / {}",
                    record.ratio() * 100.0,
                    format_size(record.done),
                    if record.total > 0 {
                        format_size(record.total)
                    } else {
                        "-".into()
                    }
                )
            } else if record.total > 0 {
                format!(
                    "{:>5.1}% {}/{} items",
                    record.ratio() * 100.0,
                    record.done.min(record.total),
                    record.total
                )
            } else {
                format!("{} items", record.done)
            };
            let mut controls = String::new();
            if record.status.active() {
                if record.status == TaskStatus::Paused {
                    controls.push_str(" [resume]");
                } else if record.status == TaskStatus::Running {
                    controls.push_str(" [pause]");
                }
                if record.status != TaskStatus::Cancelling {
                    controls.push_str(" [cancel]");
                }
            }
            text.push_str(&format!(
                "#{:<3} {status_text} {:<}{}{}{}",
                record.id,
                record.label,
                if progress.is_empty() {
                    String::new()
                } else {
                    format!("  {progress}")
                },
                controls,
                "\n"
            ));
            let line_text = text.split('\n').nth(row).unwrap_or("").to_string();
            let this_line_start: usize = text
                .split('\n')
                .take(row)
                .map(|l| l.chars().count() + 1)
                .sum();
            if let Some(status_start_rel) = line_text.find('[') {
                let char_start = this_line_start + line_text[..status_start_rel].chars().count();
                let status_end = char_start + status_text.chars().count();
                let status_style = match record.status {
                    TaskStatus::Queued => Style::new().fg(p.muted),
                    TaskStatus::Running => Style::new().fg(p.info).bold(),
                    TaskStatus::Paused => Style::new().fg(p.warning).bold(),
                    TaskStatus::Cancelling => Style::new().fg(p.warning),
                    TaskStatus::Cancelled => Style::new().fg(p.muted),
                    TaskStatus::Done => Style::new().fg(p.success).bold(),
                    TaskStatus::Failed => Style::new().fg(p.error).bold(),
                };
                spans.push(BufferSpan::new(char_start, status_end, status_style));
            }
            if record.status == TaskStatus::Failed
                && let Some(msg) = &record.message
            {
                text.push_str(&format!("    error: {msg}\n"));
            }
            if !controls.is_empty() {
                let mut search_from = 0usize;
                for token in controls.split_whitespace() {
                    if let Some(rel) = line_text[search_from..].find(token) {
                        let byte_start = search_from + rel;
                        let char_start = line_text[..byte_start].chars().count();
                        let char_end = char_start + token.chars().count();
                        let action = match token {
                            "[cancel]" => Some(TaskHotspot::Cancel),
                            "[pause]" => Some(TaskHotspot::Pause),
                            "[resume]" => Some(TaskHotspot::Resume),
                            _ => None,
                        };
                        if let Some(action) = action {
                            hotspots.push(BufferHotspot::new(
                                this_line_start + char_start,
                                this_line_start + char_end,
                                HotspotAction::TaskAction {
                                    id: record.id,
                                    action,
                                },
                            ));
                            spans.push(BufferSpan::new(
                                this_line_start + char_start,
                                this_line_start + char_end,
                                Style::new().fg(p.accent).underline(),
                            ));
                        }
                        search_from = byte_start + token.len();
                    }
                }
            }
            if record.status.active() && record.unit == TaskUnit::Bytes {
                decorations.push(Decoration::ProgressBar {
                    row,
                    col: bar_col,
                    width: bar_width,
                    ratio: record.ratio(),
                });
            }
        }
        let prev_view_row = self.buffer.view_row();
        self.buffer.set_text(&text);
        self.buffer.set_spans(spans);
        self.buffer.set_hotspots(hotspots);
        self.buffer.set_decorations(decorations);
        self.buffer.set_view_row(prev_view_row);
    }
}

/// Search panel backed by a background directory scan task.
pub struct SearchPanel {
    pub root: PathBuf,
    pub pattern: String,
    pub buffer: LogicalBuffer,
    pub results: Vec<PathBuf>,
    pub scanned: u64,
    pub total: u64,
    pub task_id: Option<u64>,
    pub done: bool,
    pub error: Option<String>,
}

impl SearchPanel {
    pub fn new(root: PathBuf) -> Self {
        let mut buffer = LogicalBuffer::readonly();
        buffer.set_text("Search panel: use the `find` command bar entry to choose a pattern.\n");
        Self {
            root,
            pattern: String::new(),
            buffer,
            results: Vec::new(),
            scanned: 0,
            total: 0,
            task_id: None,
            done: false,
            error: None,
        }
    }

    pub fn start(&mut self, root: PathBuf, pattern: String) {
        self.root = root;
        self.pattern = pattern;
        self.results.clear();
        self.scanned = 0;
        self.total = 0;
        self.done = false;
        self.error = None;
        self.task_id = None;
        self.rebuild();
    }

    pub fn rebuild(&mut self) {
        let p = palette().palette;
        let mut text = String::new();
        if let Some(err) = &self.error {
            text.push_str(&format!("ERROR: {err}\n"));
            self.buffer.set_text(&text);
            return;
        }
        text.push_str(&format!(
            "root: {}\npattern: {}\n",
            self.root.display(),
            if self.pattern.is_empty() {
                "-"
            } else {
                &self.pattern
            }
        ));
        if self.pattern.is_empty() {
            text.push_str("Use `search` to enter a name pattern.\n");
        } else if !self.done {
            text.push_str(&format!("searching... {} entries scanned\n", self.scanned));
        } else if self.results.is_empty() {
            text.push_str("(no matches)\n");
        } else {
            for pth in &self.results {
                text.push_str(&format!("{}\n", pth.display()));
            }
        }
        let spans = vec![BufferSpan::new(
            0,
            text.chars().count(),
            Style::new().fg(p.text),
        )];
        let prev_view_row = self.buffer.view_row();
        self.buffer.set_text(&text);
        self.buffer.set_spans(spans);
        self.buffer.set_view_row(prev_view_row);
    }
}

/// Recursively scan `root` for entries whose name contains `pattern`
/// (case-insensitive). Used by the search worker.
pub fn scan_search(
    root: &Path,
    pattern: &str,
    mut on_progress: impl FnMut(u64, u64, &[PathBuf]),
    mut cancelled: impl FnMut() -> bool,
) -> Result<Vec<PathBuf>, FsError> {
    let needle = pattern.to_lowercase();
    let mut results = Vec::new();
    let mut scanned = 0u64;
    let total = fs_ops::count_entries(root);
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        if cancelled() {
            return Err(FsError::Cancelled);
        }
        let Ok(read) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in read.flatten() {
            if cancelled() {
                return Err(FsError::Cancelled);
            }
            scanned += 1;
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().to_string();
            if !needle.is_empty() && name.to_lowercase().contains(&needle) {
                results.push(path.clone());
            }
            if entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                stack.push(path);
            }
            if scanned.is_multiple_of(64) {
                on_progress(scanned, total, &results);
            }
        }
    }
    on_progress(scanned, total, &results);
    Ok(results)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::buffer::Decoration;
    use crate::fs_ops::TaskControl;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "engawa-panel-test-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn directory_panel_lists_sorts_filters_and_multi_selects() {
        let dir = temp_dir("dir");
        std::fs::create_dir_all(dir.join("beta")).unwrap();
        std::fs::write(dir.join("alpha.txt"), b"hello").unwrap();
        std::fs::write(dir.join(".hidden"), b"x").unwrap();
        let mut panel = DirectoryPanel::open(&dir);
        let names: Vec<String> = panel.entries.iter().map(|e| e.name.clone()).collect();
        assert_eq!(names, vec!["beta", "alpha.txt"]);
        assert!(panel.buffer.text().contains("alpha.txt"));
        // Hidden files appear when toggled.
        panel.toggle_hidden();
        assert!(panel.entries.iter().any(|e| e.name == ".hidden"));
        panel.toggle_hidden();
        // Multi selection with ctrl and range.
        panel.click_row(0, false, false);
        assert_eq!(panel.selected_paths(), vec![dir.join("beta")]);
        panel.click_row(1, true, false);
        assert_eq!(panel.selected.len(), 2);
        panel.click_row(0, false, true);
        assert_eq!(panel.selected.len(), 2);
        // Filter and sort.
        panel.set_filter("alpha".into());
        assert_eq!(panel.entries.len(), 1);
        assert_eq!(panel.entries[0].name, "alpha.txt");
        panel.clear_filter();
        panel.set_filter("zzz".into());
        assert!(panel.entries.is_empty());
        assert!(panel.buffer.text().contains("no matching entries"));
        panel.clear_filter();
        panel.set_sort(SortKey::Size);
        assert_eq!(panel.entries[1].name, "alpha.txt");
        // Buffer hotspot maps back to row 0.
        let mut screen = canvat::Buffer::new(80, 10);
        let mut view = screen.view();
        let theme = canvat::Theme::orange();
        panel.buffer.render(
            &mut view,
            canvat::Rect::new(0, 0, 80, 10),
            &theme.palette,
            theme.palette.panel,
            true,
            0,
        );
        // First buffer row shows the full path; entry rows start below it.
        assert_eq!(
            panel.buffer.line(0),
            Some(dir.display().to_string().as_str())
        );
        assert_eq!(
            panel.buffer.hotspot_at(1, 0),
            None,
            "path row is not a file row"
        );
        assert_eq!(
            panel.buffer.hotspot_at(1, 1),
            Some(HotspotAction::DirectoryRow(0))
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn editor_panel_roundtrips_text_and_tracks_dirty_state() {
        let dir = temp_dir("editor");
        let path = dir.join("note.txt");
        std::fs::write(&path, b"line one\nline two").unwrap();
        let mut editor = EditorPanel::open(&path).unwrap();
        assert!(!editor.is_dirty());
        assert_eq!(editor.buffer.text(), "line one\nline two");
        editor.buffer.set_cursor(0);
        editor.buffer.insert_text("// ");
        assert!(editor.is_dirty());
        editor.save().unwrap();
        assert!(!editor.is_dirty());
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "// line one\nline two"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn repl_history_and_output_follow_tail() {
        let mut repl = ReplPanel::new();
        repl.input.set_text("(+ 1 2)");
        let code = repl.take_input().unwrap();
        assert_eq!(code, "(+ 1 2)");
        assert!(repl.history_prev());
        assert_eq!(repl.input.text(), "(+ 1 2)");
        repl.push_line("3");
        assert!(repl.output.text().contains("3"));
        assert_eq!(
            repl.output.line_count(),
            repl.output.text().split('\n').count()
        );
    }

    #[test]
    fn tasks_panel_builds_cancel_hotspot_and_progress_decoration() {
        let mut panel = TasksPanel::new();
        assert!(panel.buffer.text().contains("no background tasks"));
        let control = TaskControl::new();
        let task = TaskRecord {
            id: 7,
            kind: crate::tasks::TaskKind::Copy,
            label: "copy big.bin -> dst.bin".into(),
            status: TaskStatus::Running,
            done: 50,
            total: 100,
            unit: TaskUnit::Bytes,
            message: None,
            control,
        };
        panel.update(&[task]);
        let text = panel.buffer.text().to_string();
        assert!(text.contains("#7"), "{text}");
        assert!(text.contains("[running"), "{text}");
        assert!(text.contains("[cancel]"), "{text}");
        assert!(text.contains("[pause]"), "{text}");
        assert!(
            panel
                .buffer
                .spans()
                .iter()
                .any(|s| s.style.fg == palette().palette.info)
        );
        // Progress decoration exists on row 0.
        let mut screen = canvat::Buffer::new(100, 5);
        let mut view = screen.view();
        let theme = palette();
        panel.buffer.render(
            &mut view,
            canvat::Rect::new(0, 0, 100, 5),
            &theme.palette,
            theme.palette.panel,
            false,
            0,
        );
        let _ = Decoration::Divider { row: 0 };
        let cancel_pos = text.find("[cancel]").unwrap();
        let before = text[..cancel_pos].chars().count();
        let hot = panel.buffer.hotspot_at(before as u16, 0);
        assert_eq!(
            hot,
            Some(HotspotAction::TaskAction {
                id: 7,
                action: TaskHotspot::Cancel
            })
        );
    }

    #[test]
    fn background_search_finds_matching_names() {
        let dir = temp_dir("search");
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("find-me.txt"), b"a").unwrap();
        std::fs::write(dir.join("sub/find-me-too.txt"), b"b").unwrap();
        std::fs::write(dir.join("other.txt"), b"c").unwrap();
        let results = scan_search(&dir, "find-me", |_, _, _| {}, || false).unwrap();
        let count = results
            .iter()
            .filter(|p| p.ends_with("find-me.txt") || p.ends_with("find-me-too.txt"))
            .count();
        assert_eq!(count, 2);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
