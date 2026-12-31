use super::*;

pub struct TasksPanel {
    pub buffer: LogicalBuffer,
    pub task_ids: Vec<u64>,
    pub selected: usize,
    line_task_rows: Vec<usize>,
    task_first_rows: Vec<usize>,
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
        buffer.set_wrap(true);
        let mut panel = Self {
            buffer,
            task_ids: Vec::new(),
            selected: 0,
            line_task_rows: Vec::new(),
            task_first_rows: Vec::new(),
        };
        panel.update(&[]);
        panel
    }

    pub fn selected_task_id(&self) -> Option<u64> {
        self.task_ids.get(self.selected).copied()
    }

    pub fn move_selection(&mut self, delta: i32) {
        if self.task_ids.is_empty() {
            self.selected = 0;
            return;
        }
        let max = self.task_ids.len().saturating_sub(1) as i32;
        self.selected = (self.selected as i32 + delta).clamp(0, max) as usize;
        self.update_selection_row();
    }

    pub fn set_selection(&mut self, index: usize) {
        if self.task_ids.is_empty() {
            self.selected = 0;
        } else {
            self.selected = index.min(self.task_ids.len() - 1);
        }
        self.update_selection_row();
    }

    pub fn set_selection_by_row(&mut self, row: usize) {
        if let Some(&task_index) = self.line_task_rows.get(row) {
            self.set_selection(task_index);
        }
    }

    fn update_selection_row(&mut self) {
        let row = self.task_first_rows.get(self.selected).copied();
        self.buffer.set_cursor_row(row);
        if let Some(row) = row {
            let height = self.buffer.last_content_height();
            if height > 0 {
                self.buffer.ensure_logical_row_visible(row, height);
            }
        }
    }

    pub fn update(&mut self, tasks: &[TaskRecord]) {
        let previous_id = self.selected_task_id();
        let theme = palette();
        let p = theme.palette;
        let mut text = String::new();
        let mut spans = Vec::new();
        let mut hotspots = Vec::new();
        let mut decorations = Vec::new();
        let mut line_task_rows = Vec::new();
        let mut task_first_rows = Vec::new();
        self.task_ids = tasks.iter().map(|task| task.id).collect();
        self.selected = previous_id
            .and_then(|id| self.task_ids.iter().position(|candidate| *candidate == id))
            .unwrap_or(0);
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
            self.buffer.set_cursor_row(None);
            self.line_task_rows.clear();
            self.task_first_rows.clear();
            return;
        }
        // Reserve a fixed column for the vector progress bar; the lane width
        // is clipped to the panel when the panel is narrower.
        let bar_col: u16 = 56;
        let bar_width: u16 = 16;
        for (task_index, record) in tasks.iter().enumerate() {
            let row = text.lines().count();
            task_first_rows.push(row);
            line_task_rows.push(task_index);
            let status_text = format!("[{:<10}]", record.status.label());
            let progress =
                if record.status == TaskStatus::Failed || record.kind == TaskKind::Process {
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
            let message_suffix = if record.status == TaskStatus::Done
                && matches!(
                    record.kind,
                    TaskKind::Hash
                        | TaskKind::Compare
                        | TaskKind::Search
                        | TaskKind::ContentSearch
                        | TaskKind::Recycle
                        | TaskKind::Process
                ) {
                record
                    .message
                    .as_deref()
                    .and_then(|m| m.lines().next())
                    .map(|line| format!("  {line}"))
                    .unwrap_or_default()
            } else {
                String::new()
            };
            text.push_str(&format!(
                "#{:<3} {status_text} {:<}{}{}{}{}",
                record.id,
                record.label,
                if progress.is_empty() {
                    String::new()
                } else {
                    format!("  {progress}")
                },
                controls,
                message_suffix,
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
            let lines_added = text.lines().count().saturating_sub(row);
            for _ in 1..lines_added {
                line_task_rows.push(task_index);
            }
        }
        let prev_view_row = self.buffer.view_row();
        self.buffer.set_text(&text);
        self.buffer.set_spans(spans);
        self.buffer.set_hotspots(hotspots);
        self.buffer.set_decorations(decorations);
        self.buffer.set_view_row(prev_view_row);
        self.line_task_rows = line_task_rows;
        self.task_first_rows = task_first_rows;
        self.update_selection_row();
    }
}
