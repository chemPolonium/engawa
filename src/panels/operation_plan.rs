use super::*;

/// Interactive review buffer for a `FileOperationPlan`. Entries can be
/// skipped, conflicting targets overwritten, and target paths edited before
/// `apply` dispatches the plan.
pub struct OperationPlanPanel {
    pub plan: FileOperationPlan,
    pub cursor: usize,
    pub selected: BTreeSet<usize>,
    anchor: Option<usize>,
    pub buffer: LogicalBuffer,
    result_start_row: usize,
}

impl OperationPlanPanel {
    pub fn new(plan: FileOperationPlan) -> Self {
        let mut buffer = LogicalBuffer::readonly();
        buffer.set_wrap(true);
        buffer.set_show_scrollbar(true);
        let mut panel = Self {
            plan,
            cursor: 0,
            selected: BTreeSet::new(),
            anchor: None,
            buffer,
            result_start_row: 0,
        };
        panel.rebuild();
        panel
    }

    pub fn selected_count(&self) -> usize {
        self.selected.len()
    }

    fn action_indices(&self) -> Vec<usize> {
        if self.selected.is_empty() {
            if self.cursor < self.plan.entries.len() {
                vec![self.cursor]
            } else {
                Vec::new()
            }
        } else {
            self.selected
                .iter()
                .copied()
                .filter(|index| *index < self.plan.entries.len())
                .collect()
        }
    }

    pub fn click_row(&mut self, row: usize, ctrl: bool, shift: bool) {
        if row >= self.plan.entries.len() {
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
            for index in lo..=hi {
                self.selected.insert(index);
            }
            self.cursor = row;
        } else if ctrl {
            if !self.selected.remove(&row) {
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
        self.rebuild();
        self.ensure_cursor_visible(self.buffer.last_content_height());
    }

    pub fn toggle_cursor_selection(&mut self) {
        if self.cursor >= self.plan.entries.len() {
            return;
        }
        if !self.selected.remove(&self.cursor) {
            self.selected.insert(self.cursor);
        }
        self.anchor = Some(self.cursor);
        self.rebuild();
    }

    pub fn clear_selection(&mut self) {
        if !self.selected.is_empty() || self.anchor.is_some() {
            self.selected.clear();
            self.anchor = None;
            self.rebuild();
        }
    }

    pub fn len(&self) -> usize {
        self.plan.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.plan.entries.is_empty()
    }

    pub fn current_entry(&self) -> Option<&PlanEntry> {
        self.plan.entries.get(self.cursor)
    }

    pub fn move_cursor(&mut self, delta: i32) {
        if self.plan.entries.is_empty() {
            self.cursor = 0;
            return;
        }
        let max = self.plan.entries.len().saturating_sub(1) as i32;
        self.cursor = (self.cursor as i32 + delta).clamp(0, max) as usize;
        self.rebuild();
        self.ensure_cursor_visible(self.buffer.last_content_height());
    }

    pub fn set_cursor(&mut self, index: usize) {
        if self.plan.entries.is_empty() {
            self.cursor = 0;
        } else {
            self.cursor = index.min(self.plan.entries.len() - 1);
        }
        self.rebuild();
        self.ensure_cursor_visible(self.buffer.last_content_height());
    }

    pub fn ensure_cursor_visible(&mut self, height: u16) {
        if height > 0 && !self.plan.entries.is_empty() {
            self.buffer
                .ensure_logical_row_visible(self.result_start_row + self.cursor, height);
        }
    }

    pub fn toggle_skip(&mut self) -> Result<String, String> {
        let indices = self.action_indices();
        if indices.is_empty() {
            return Err("no plan entry selected".into());
        }
        let all_skipped = indices
            .iter()
            .all(|index| self.plan.entries[*index].state == PlanEntryState::Skip);
        let state = if all_skipped {
            PlanEntryState::Pending
        } else {
            PlanEntryState::Skip
        };
        for index in &indices {
            self.plan.entries[*index].state = state;
        }
        self.rebuild();
        Ok(format!(
            "{} {} entry(ies)",
            if state == PlanEntryState::Skip {
                "skipped"
            } else {
                "included"
            },
            indices.len()
        ))
    }

    pub fn toggle_overwrite(&mut self) -> Result<String, String> {
        if self.plan.kind == OperationKind::Delete {
            return Err("delete entries have no overwrite target".into());
        }
        let indices = self.action_indices();
        if indices.is_empty() {
            return Err("no plan entry selected".into());
        }
        let all_overwrite = indices
            .iter()
            .all(|index| self.plan.entries[*index].state == PlanEntryState::Overwrite);
        if !all_overwrite {
            for index in &indices {
                let entry = &self.plan.entries[*index];
                if entry.target.as_ref().is_none_or(|target| !target.exists()) {
                    return Err(format!(
                        "plan entry {} has no existing target to overwrite",
                        index + 1
                    ));
                }
            }
            for index in &indices {
                self.plan.entries[*index].state = PlanEntryState::Overwrite;
            }
            self.rebuild();
            return Ok(format!("marked {} entry(ies) for overwrite", indices.len()));
        }
        for index in &indices {
            self.plan.entries[*index].state = PlanEntryState::Pending;
        }
        self.rebuild();
        Ok(format!(
            "overwrite cleared for {} entry(ies)",
            indices.len()
        ))
    }

    pub fn set_target(&mut self, index: usize, target: PathBuf) -> Result<(), String> {
        let Some(entry) = self.plan.entries.get_mut(index) else {
            return Err("plan entry no longer exists".into());
        };
        if entry.target.is_none() {
            return Err("delete entries have no target path".into());
        }
        entry.target = Some(target);
        entry.state = PlanEntryState::Pending;
        self.rebuild();
        Ok(())
    }

    pub fn persistence_state(&self) -> String {
        let encode_path = |path: &Path| crate::workspace::hex_encode(&path.display().to_string());
        let kind = match self.plan.kind {
            OperationKind::Copy => "copy",
            OperationKind::Move => "move",
            OperationKind::Link => "link",
            OperationKind::Delete => "delete",
        };
        let conflict = match self.plan.conflict_policy {
            crate::operation_plan::ConflictPolicy::Ask => "ask",
            crate::operation_plan::ConflictPolicy::Overwrite => "overwrite",
            crate::operation_plan::ConflictPolicy::Skip => "skip",
            crate::operation_plan::ConflictPolicy::Fail => "fail",
        };
        let confirmation = match self.plan.confirmation {
            crate::operation_plan::ConfirmationPolicy::Never => "never",
            crate::operation_plan::ConfirmationPolicy::Danger => "danger",
        };
        let mut lines = vec![
            "v1".to_string(),
            format!("kind\t{kind}"),
            format!("conflict\t{conflict}"),
            format!("confirm\t{confirmation}"),
            format!(
                "scope\t{}",
                crate::workspace::hex_encode(&self.plan.scope_label)
            ),
            format!(
                "target\t{}",
                self.plan
                    .target
                    .as_ref()
                    .map(|path| encode_path(path))
                    .unwrap_or_default()
            ),
            format!("cursor\t{}", self.cursor),
            format!(
                "selected\t{}",
                self.selected
                    .iter()
                    .map(usize::to_string)
                    .collect::<Vec<_>>()
                    .join(",")
            ),
        ];
        for entry in &self.plan.entries {
            let state = match entry.state {
                PlanEntryState::Pending => "pending",
                PlanEntryState::Overwrite => "overwrite",
                PlanEntryState::Skip => "skip",
            };
            lines.push(format!(
                "entry\t{}\t{}\t{}\t{}\t{}",
                encode_path(&entry.source),
                u8::from(entry.source_is_dir),
                entry.source_len,
                entry
                    .target
                    .as_ref()
                    .map(|path| encode_path(path))
                    .unwrap_or_default(),
                state
            ));
        }
        lines.join("\n")
    }

    pub fn from_persistence(data: &str) -> Option<Self> {
        let mut lines = data.lines();
        if lines.next() != Some("v1") {
            return None;
        }
        let mut kind = None;
        let mut conflict = None;
        let mut confirmation = None;
        let mut scope_label = String::new();
        let mut target = None;
        let mut cursor = 0usize;
        let mut selected = BTreeSet::new();
        let mut entries = Vec::new();
        for line in lines {
            let fields: Vec<&str> = line.split('\t').collect();
            match fields.first().copied() {
                Some("kind") => {
                    kind = match fields.get(1).copied() {
                        Some("copy") => Some(OperationKind::Copy),
                        Some("move") => Some(OperationKind::Move),
                        Some("link") => Some(OperationKind::Link),
                        Some("delete") => Some(OperationKind::Delete),
                        _ => return None,
                    };
                }
                Some("conflict") => {
                    conflict = match fields.get(1).copied() {
                        Some("ask") => Some(crate::operation_plan::ConflictPolicy::Ask),
                        Some("overwrite") => Some(crate::operation_plan::ConflictPolicy::Overwrite),
                        Some("skip") => Some(crate::operation_plan::ConflictPolicy::Skip),
                        Some("fail") => Some(crate::operation_plan::ConflictPolicy::Fail),
                        _ => return None,
                    };
                }
                Some("confirm") => {
                    confirmation = match fields.get(1).copied() {
                        Some("never") => Some(crate::operation_plan::ConfirmationPolicy::Never),
                        Some("danger") => Some(crate::operation_plan::ConfirmationPolicy::Danger),
                        _ => return None,
                    };
                }
                Some("scope") => {
                    scope_label = crate::workspace::hex_decode(fields.get(1)?)?;
                }
                Some("target") => {
                    let raw = crate::workspace::hex_decode(fields.get(1)?)?;
                    target = if raw.is_empty() {
                        None
                    } else {
                        Some(PathBuf::from(raw))
                    };
                }
                Some("cursor") => {
                    cursor = fields.get(1)?.parse().ok()?;
                }
                Some("selected") => {
                    let raw = fields.get(1).copied().unwrap_or("");
                    if !raw.is_empty() {
                        for item in raw.split(',') {
                            selected.insert(item.parse::<usize>().ok()?);
                        }
                    }
                }
                Some("entry") => {
                    if fields.len() < 6 {
                        return None;
                    }
                    let source = PathBuf::from(crate::workspace::hex_decode(fields[1])?);
                    let source_is_dir = fields[2] == "1";
                    let source_len = fields[3].parse::<u64>().ok()?;
                    let target_raw = crate::workspace::hex_decode(fields[4])?;
                    let target = if target_raw.is_empty() {
                        None
                    } else {
                        Some(PathBuf::from(target_raw))
                    };
                    let state = match fields[5] {
                        "pending" => PlanEntryState::Pending,
                        "overwrite" => PlanEntryState::Overwrite,
                        "skip" => PlanEntryState::Skip,
                        _ => return None,
                    };
                    entries.push(PlanEntry {
                        source,
                        source_is_dir,
                        source_len,
                        target,
                        state,
                    });
                }
                _ => {}
            }
        }
        let plan = FileOperationPlan {
            kind: kind?,
            entries,
            target,
            conflict_policy: conflict?,
            confirmation: confirmation?,
            scope_label,
            source_panel: None,
        };
        let len = plan.entries.len();
        let cursor = if len == 0 { 0 } else { cursor.min(len - 1) };
        selected.retain(|index| *index < len);
        let mut buffer = LogicalBuffer::readonly();
        buffer.set_wrap(true);
        buffer.set_show_scrollbar(true);
        let mut panel = Self {
            plan,
            cursor,
            selected,
            anchor: None,
            buffer,
            result_start_row: 0,
        };
        panel.rebuild();
        Some(panel)
    }

    pub fn rebuild(&mut self) {
        let p = palette().palette;
        let mut text = String::new();
        let mut spans = Vec::new();
        let mut hotspots = Vec::new();
        let skipped = self
            .plan
            .entries
            .iter()
            .filter(|entry| entry.state == PlanEntryState::Skip)
            .count();
        let overwritten = self
            .plan
            .entries
            .iter()
            .filter(|entry| entry.state == PlanEntryState::Overwrite)
            .count();
        let conflicts = self.plan.pending_conflicts().len();
        text.push_str(&format!(
            "plan: {} {} item(s) · {}\n",
            self.plan.kind.verb(),
            self.plan.entries.len(),
            self.plan.scope_label
        ));
        if let Some(target) = &self.plan.target {
            text.push_str(&format!("target: {}\n", target.display()));
        }
        text.push_str(&format!(
            "estimated: {} · conflict(s): {} · skipped: {} · overwritten: {} · selected: {}\n",
            format_size(self.plan.estimated_bytes()),
            conflicts,
            skipped,
            overwritten,
            self.selected.len()
        ));
        text.push_str(if self.plan.kind.destructive() {
            "warning: irreversible move/delete — review entries before apply\n"
        } else {
            "review entries, then run `apply` (or `skip` / `overwrite` / `rename` / `cancel`)\n"
        });
        text.push('\n');
        self.result_start_row = text.matches('\n').count();
        for (index, entry) in self.plan.entries.iter().enumerate() {
            let state = if entry.state == PlanEntryState::Skip {
                "Skip"
            } else if entry.state == PlanEntryState::Overwrite {
                "Overwrite"
            } else if self.plan.kind != OperationKind::Delete && entry.target_exists() {
                "Conflict"
            } else {
                "Ready"
            };
            let line_start = text.chars().count();
            if self.plan.kind == OperationKind::Delete {
                text.push_str(&format!(
                    "{:>2}. [{:<8}] Delete {} ({})\n",
                    index + 1,
                    state,
                    entry.source.display(),
                    format_size(entry.source_len)
                ));
            } else {
                let target = entry
                    .target
                    .as_ref()
                    .map(|path| path.display().to_string())
                    .unwrap_or_else(|| "-".into());
                text.push_str(&format!(
                    "{:>2}. [{:<8}] {} {} -> {} ({})\n",
                    index + 1,
                    state,
                    self.plan.kind.verb(),
                    entry.source.display(),
                    target,
                    format_size(entry.source_len)
                ));
            }
            let line_end = text.chars().count().saturating_sub(1);
            let style = if index == self.cursor {
                Style::new().fg(p.strong).bg(p.panel_alt).bold()
            } else if self.selected.contains(&index) {
                Style::new().fg(p.strong).bg(p.selection_row).bold()
            } else {
                match (entry.state, state) {
                    (PlanEntryState::Skip, _) => Style::new().fg(p.muted),
                    (PlanEntryState::Overwrite, _) => Style::new().fg(p.warning).bold(),
                    (_, "Conflict") => Style::new().fg(p.error).bold(),
                    _ => Style::new().fg(p.text),
                }
            };
            spans.push(BufferSpan::new(line_start, line_end, style));
            hotspots.push(BufferHotspot::new(
                line_start,
                line_end,
                HotspotAction::OperationPlanRow(index),
            ));
        }
        let prev_view_row = self.buffer.view_row();
        self.buffer.set_text(&text);
        self.buffer.set_spans(spans);
        self.buffer.set_hotspots(hotspots);
        self.buffer.set_view_row(prev_view_row);
    }
}
