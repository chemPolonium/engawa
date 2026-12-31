use super::*;

/// Side-by-side file/directory comparison panel backed by a background
/// comparison worker. Supports content/size/time modes, differences-only
/// filtering, next/previous difference navigation, exporting difference
/// paths to a File Set, and selective copy sync via the app action layer.
pub struct ComparePanel {
    pub left: PathBuf,
    pub right: PathBuf,
    pub mode: CompareMode,
    pub entries: Vec<CompareEntry>,
    pub detail_lines: Vec<String>,
    pub only_differences: bool,
    pub cursor: usize,
    pub loading: bool,
    pub truncated: bool,
    pub error: Option<String>,
    cancel: Arc<AtomicBool>,
    receiver: Option<Receiver<CompareResult>>,
    pub buffer: LogicalBuffer,
    result_start_row: usize,
    restore_cursor: Option<PathBuf>,
}

impl Drop for ComparePanel {
    fn drop(&mut self) {
        self.cancel.store(true, AtomicOrdering::Relaxed);
    }
}

impl ComparePanel {
    pub fn new(left: PathBuf, right: PathBuf) -> Self {
        Self::with_state(left, right, CompareMode::Content, false)
    }

    fn with_state(
        left: PathBuf,
        right: PathBuf,
        mode: CompareMode,
        only_differences: bool,
    ) -> Self {
        let mut buffer = LogicalBuffer::readonly();
        buffer.set_wrap(true);
        buffer.set_show_scrollbar(true);
        let mut panel = Self {
            left,
            right,
            mode,
            entries: Vec::new(),
            detail_lines: Vec::new(),
            only_differences,
            cursor: 0,
            loading: false,
            truncated: false,
            error: None,
            cancel: Arc::new(AtomicBool::new(false)),
            receiver: None,
            buffer,
            result_start_row: 0,
            restore_cursor: None,
        };
        panel.start_worker();
        panel
    }

    fn start_worker(&mut self) {
        if self.restore_cursor.is_none() {
            self.restore_cursor = self.cursor_entry().map(|entry| entry.relative.clone());
        }
        self.cancel.store(true, AtomicOrdering::Relaxed);
        let cancel = Arc::new(AtomicBool::new(false));
        self.cancel = cancel.clone();
        self.receiver = Some(spawn_compare(
            self.left.clone(),
            self.right.clone(),
            self.mode,
            cancel,
        ));
        self.entries.clear();
        self.detail_lines.clear();
        self.cursor = 0;
        self.loading = true;
        self.truncated = false;
        self.error = None;
        self.rebuild();
    }

    pub fn poll_background(&mut self) -> bool {
        let Some(receiver) = &self.receiver else {
            return false;
        };
        match receiver.try_recv() {
            Ok(result) => {
                self.receiver = None;
                self.loading = false;
                self.mode = result.mode;
                self.entries = result.entries;
                self.detail_lines = result.detail_lines;
                self.truncated = result.truncated;
                self.error = result.error;
                if let Some(relative) = self.restore_cursor.take() {
                    self.cursor = self
                        .visible_indices()
                        .iter()
                        .position(|index| self.entries[*index].relative == relative)
                        .unwrap_or(0);
                } else {
                    self.cursor = self
                        .cursor
                        .min(self.visible_indices().len().saturating_sub(1));
                }
                self.rebuild();
                true
            }
            Err(TryRecvError::Empty) => false,
            Err(TryRecvError::Disconnected) => {
                self.receiver = None;
                if !self.loading {
                    return false;
                }
                self.loading = false;
                self.error = Some("comparison worker stopped unexpectedly".into());
                self.rebuild();
                true
            }
        }
    }

    /// Restart the background comparison (for example after a sync task
    /// changed one of the compared trees).
    pub fn restart(&mut self) {
        self.start_worker();
    }

    pub fn cycle_mode(&mut self) -> CompareMode {
        self.mode = self.mode.next();
        self.start_worker();
        self.mode
    }

    pub fn toggle_only_differences(&mut self) -> bool {
        self.only_differences = !self.only_differences;
        self.cursor = self
            .cursor
            .min(self.visible_indices().len().saturating_sub(1));
        self.rebuild();
        self.only_differences
    }

    pub fn visible_indices(&self) -> Vec<usize> {
        self.entries
            .iter()
            .enumerate()
            .filter(|(_, entry)| !self.only_differences || !entry.status.equal())
            .map(|(index, _)| index)
            .collect()
    }

    pub fn cursor_entry(&self) -> Option<&CompareEntry> {
        let visible = self.visible_indices();
        visible
            .get(self.cursor)
            .and_then(|index| self.entries.get(*index))
    }

    pub fn move_cursor(&mut self, delta: i32) {
        let len = self.visible_indices().len();
        if len == 0 {
            self.cursor = 0;
            return;
        }
        self.cursor = (self.cursor as i32 + delta).clamp(0, len as i32 - 1) as usize;
        self.rebuild();
        self.ensure_cursor_visible(self.buffer.last_content_height());
    }

    pub fn set_cursor_entry(&mut self, entry_index: usize) {
        if let Some(position) = self
            .visible_indices()
            .iter()
            .position(|index| *index == entry_index)
        {
            self.cursor = position;
            self.rebuild();
            self.ensure_cursor_visible(self.buffer.last_content_height());
        }
    }

    pub fn set_cursor(&mut self, position: usize) {
        let len = self.visible_indices().len();
        self.cursor = position.min(len.saturating_sub(1));
        self.rebuild();
        self.ensure_cursor_visible(self.buffer.last_content_height());
    }

    /// Human-readable "difference N of M" for status messages.
    pub fn difference_position(&self) -> Option<(usize, usize)> {
        let visible = self.visible_indices();
        let current_status = self.cursor_entry().map(|entry| entry.status);
        let total = visible
            .iter()
            .filter(|index| !self.entries[**index].status.equal())
            .count();
        if total == 0 {
            return None;
        }
        let current_status = current_status?;
        if current_status.equal() {
            return Some((0, total));
        }
        let position = visible
            .iter()
            .take(self.cursor + 1)
            .filter(|index| !self.entries[**index].status.equal())
            .count()
            .max(1);
        Some((position, total))
    }

    /// Jump to the next/previous non-equal entry (wraps around).
    pub fn jump_difference(&mut self, delta: i32) -> bool {
        let visible = self.visible_indices();
        let len = visible.len();
        if len == 0 || delta == 0 {
            return false;
        }
        let step = if delta > 0 { 1i32 } else { -1i32 };
        let mut position = self.cursor as i32;
        for _ in 0..len {
            position = (position + step).rem_euclid(len as i32);
            let entry = &self.entries[visible[position as usize]];
            if !entry.status.equal() {
                self.cursor = position as usize;
                self.rebuild();
                self.ensure_cursor_visible(self.buffer.last_content_height());
                return true;
            }
        }
        false
    }

    pub fn ensure_cursor_visible(&mut self, height: u16) {
        if height > 0 && !self.visible_indices().is_empty() {
            self.buffer
                .ensure_logical_row_visible(self.result_start_row + self.cursor, height);
        }
    }

    pub fn difference_paths(&self) -> Vec<PathBuf> {
        let mut paths = BTreeSet::new();
        for entry in self.entries.iter().filter(|entry| !entry.status.equal()) {
            if let Some(path) = &entry.left_path {
                paths.insert(path.clone());
            }
            if let Some(path) = &entry.right_path {
                paths.insert(path.clone());
            }
        }
        paths.into_iter().collect()
    }

    pub fn persistence_state(&self) -> String {
        format!(
            "{};{};{};{}",
            self.mode.code(),
            u8::from(self.only_differences),
            crate::workspace::hex_encode(&self.left.display().to_string()),
            crate::workspace::hex_encode(&self.right.display().to_string())
        )
    }

    pub fn from_persistence(data: &str) -> Option<Self> {
        let mut fields = data.split(';');
        let mode = CompareMode::from_code(fields.next()?)?;
        let only_differences = fields.next()? == "1";
        let left = PathBuf::from(crate::workspace::hex_decode(fields.next()?)?);
        let right = PathBuf::from(crate::workspace::hex_decode(fields.next()?)?);
        if left.as_os_str().is_empty() || right.as_os_str().is_empty() {
            return None;
        }
        Some(Self::with_state(left, right, mode, only_differences))
    }

    pub fn rebuild(&mut self) {
        let p = palette().palette;
        let mut text = String::new();
        let mut spans = Vec::new();
        let mut hotspots = Vec::new();
        text.push_str(&format!("left: {}\n", self.left.display()));
        text.push_str(&format!("right: {}\n", self.right.display()));
        if self.loading {
            text.push_str(&format!(
                "mode: {} · status: comparing...{} · (bounded at {} entries)\n",
                self.mode.label(),
                if self.only_differences {
                    " · differences only"
                } else {
                    ""
                },
                crate::compare::COMPARE_ENTRY_LIMIT
            ));
        } else {
            let equal = self
                .entries
                .iter()
                .filter(|entry| entry.status.equal())
                .count();
            let differing = self.entries.len().saturating_sub(equal);
            text.push_str(&format!(
                "mode: {} · {} entries · {} difference(s) · {} equal{}{}\n",
                self.mode.label(),
                self.entries.len(),
                differing,
                equal,
                if self.only_differences {
                    " · differences only"
                } else {
                    ""
                },
                if self.truncated { " · truncated" } else { "" }
            ));
        }
        if let Some(error) = &self.error {
            let start = text.chars().count();
            text.push_str(&format!("error: {error}\n"));
            let end = text.chars().count().saturating_sub(1);
            spans.push(BufferSpan::new(start, end, Style::new().fg(p.error).bold()));
        }
        if !self.detail_lines.is_empty() {
            text.push('\n');
            for line in &self.detail_lines {
                let style = if line.starts_with("- ") {
                    Style::new().fg(p.error)
                } else if line.starts_with("+ ") {
                    Style::new().fg(p.success)
                } else {
                    Style::new().fg(p.muted)
                };
                let start = text.chars().count();
                text.push_str(line);
                let end = text.chars().count();
                text.push('\n');
                spans.push(BufferSpan::new(start, end, style));
            }
        }
        text.push('\n');
        self.result_start_row = text.matches('\n').count();
        let visible = self.visible_indices();
        if visible.is_empty() {
            let message = if self.loading {
                "(comparing...)"
            } else if self.entries.is_empty() {
                "(no entries)"
            } else {
                "(no differences)"
            };
            let start = text.chars().count();
            text.push_str(message);
            let end = text.chars().count();
            text.push('\n');
            spans.push(BufferSpan::new(
                start,
                end,
                Style::new().fg(p.muted).italic(),
            ));
        } else {
            for (position, entry_index) in visible.iter().copied().enumerate() {
                let entry = &self.entries[entry_index];
                let line_start = text.chars().count();
                let left_size = entry
                    .left_size
                    .map(format_size)
                    .unwrap_or_else(|| "-".into());
                let right_size = entry
                    .right_size
                    .map(format_size)
                    .unwrap_or_else(|| "-".into());
                text.push_str(&format!(
                    "[{:<12}] {}  {} | {}  {}",
                    entry.status.label(),
                    entry.relative.display(),
                    left_size,
                    right_size,
                    entry.detail
                ));
                let line_end = text.chars().count();
                text.push('\n');
                let style = if position == self.cursor {
                    Style::new().fg(p.strong).bg(p.panel_alt).bold()
                } else {
                    match entry.status {
                        CompareStatus::Equal => Style::new().fg(p.muted),
                        CompareStatus::Modified => Style::new().fg(p.warning).bold(),
                        CompareStatus::LeftOnly | CompareStatus::RightOnly => {
                            Style::new().fg(p.accent)
                        }
                        CompareStatus::TypeDiffers => Style::new().fg(p.error).bold(),
                    }
                };
                spans.push(BufferSpan::new(line_start, line_end, style));
                hotspots.push(BufferHotspot::new(
                    line_start,
                    line_end,
                    HotspotAction::CompareRow(entry_index),
                ));
            }
        }
        let prev_view_row = self.buffer.view_row();
        self.buffer.set_text(&text);
        self.buffer.set_spans(spans);
        self.buffer.set_hotspots(hotspots);
        self.buffer.set_view_row(prev_view_row);
    }
}
