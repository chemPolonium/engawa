use super::*;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SearchMode {
    #[default]
    Name,
    Content,
}

impl SearchMode {
    pub fn label(self) -> &'static str {
        match self {
            SearchMode::Name => "name",
            SearchMode::Content => "content",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SearchView {
    #[default]
    Files,
    Matches,
}

impl SearchView {
    pub fn label(self) -> &'static str {
        match self {
            SearchView::Files => "Files",
            SearchView::Matches => "Matches",
        }
    }

    pub fn toggled(self) -> Self {
        match self {
            SearchView::Files => SearchView::Matches,
            SearchView::Matches => SearchView::Files,
        }
    }
}

/// Dynamic search panel backed by a TaskManager search task.
pub struct SearchPanel {
    pub root: PathBuf,
    pub pattern: String,
    pub mode: SearchMode,
    pub options: SearchOptions,
    pub view: SearchView,
    pub buffer: LogicalBuffer,
    pub results: Vec<PathBuf>,
    pub hits: Vec<SearchHit>,
    pub result_filter: String,
    pub scanned: u64,
    pub total: u64,
    pub task_id: Option<u64>,
    pub done: bool,
    pub error: Option<String>,
    pub shared_results: Option<Arc<Mutex<Vec<SearchHit>>>>,
    pub selected: BTreeSet<PathBuf>,
    pub cursor: Option<PathBuf>,
    pub cursor_hit: Option<usize>,
    anchor: Option<PathBuf>,
    result_start_row: usize,
    hovered: Option<PathBuf>,
}

impl SearchPanel {
    pub fn new(root: PathBuf) -> Self {
        let mut buffer = LogicalBuffer::readonly();
        buffer.set_wrap(true);
        buffer.set_text("Search panel: use `find` for file names or `grep` for file contents.\n");
        Self {
            root,
            pattern: String::new(),
            mode: SearchMode::Name,
            options: SearchOptions::name_default(),
            view: SearchView::Files,
            buffer,
            results: Vec::new(),
            hits: Vec::new(),
            result_filter: String::new(),
            scanned: 0,
            total: 0,
            task_id: None,
            done: false,
            error: None,
            shared_results: None,
            selected: BTreeSet::new(),
            cursor: None,
            cursor_hit: None,
            anchor: None,
            result_start_row: 0,
            hovered: None,
        }
    }

    pub fn start(&mut self, root: PathBuf, pattern: String) {
        self.root = root;
        self.pattern = pattern;
        self.mode = SearchMode::Name;
        self.options = SearchOptions::name_default();
        self.view = SearchView::Files;
        self.results.clear();
        self.hits.clear();
        self.result_filter.clear();
        self.selected.clear();
        self.cursor = None;
        self.cursor_hit = None;
        self.anchor = None;
        self.hovered = None;
        self.scanned = 0;
        self.total = 0;
        self.done = false;
        self.error = None;
        self.task_id = None;
        self.shared_results = None;
        self.rebuild();
    }

    pub fn attach_task(&mut self, task_id: u64, shared_results: Arc<Mutex<Vec<SearchHit>>>) {
        self.task_id = Some(task_id);
        self.shared_results = Some(shared_results);
        self.done = false;
        self.error = None;
        self.scanned = 0;
        self.total = 0;
        self.results.clear();
        self.hits.clear();
        self.result_filter.clear();
        self.selected.clear();
        self.cursor = None;
        self.cursor_hit = None;
        self.anchor = None;
        self.hovered = None;
        self.rebuild();
    }

    pub fn toggle_view(&mut self) -> &'static str {
        self.view = self.view.toggled();
        if self.view == SearchView::Matches {
            let visible = self.visible_hits();
            let path = self.cursor.clone();
            self.cursor_hit = path
                .and_then(|path| {
                    visible
                        .iter()
                        .copied()
                        .find(|index| self.hits.get(*index).is_some_and(|hit| hit.path == path))
                })
                .or_else(|| visible.first().copied());
        }
        self.rebuild();
        self.view.label()
    }

    pub fn set_view(&mut self, view: SearchView) {
        if self.view != view {
            self.view = view;
            self.rebuild();
        }
    }

    pub fn visible_hits(&self) -> Vec<usize> {
        let filter = self.result_filter.to_lowercase();
        self.hits
            .iter()
            .enumerate()
            .filter(|(_, hit)| {
                filter.is_empty()
                    || hit
                        .path
                        .display()
                        .to_string()
                        .to_lowercase()
                        .contains(&filter)
                    || hit
                        .text
                        .as_deref()
                        .is_some_and(|text| text.to_lowercase().contains(&filter))
            })
            .map(|(index, _)| index)
            .collect()
    }

    pub fn visible_result_paths(&self) -> Vec<PathBuf> {
        if self.view == SearchView::Matches && !self.hits.is_empty() {
            let mut seen = BTreeSet::new();
            let mut paths = Vec::new();
            for index in self.visible_hits() {
                if let Some(hit) = self.hits.get(index)
                    && seen.insert(hit.path.clone())
                {
                    paths.push(hit.path.clone());
                }
            }
            return paths;
        }
        self.visible_results()
    }

    pub fn visible_result_count(&self) -> usize {
        if self.view == SearchView::Matches {
            self.visible_hits().len()
        } else {
            self.visible_results().len()
        }
    }

    pub fn cursor_match(&self) -> Option<&SearchHit> {
        if self.view != SearchView::Matches {
            return None;
        }
        let visible = self.visible_hits();
        let index = self
            .cursor_hit
            .filter(|index| visible.contains(index))
            .or_else(|| visible.first().copied())?;
        self.hits.get(index)
    }

    pub fn set_hovered_path(&mut self, path: Option<PathBuf>) {
        if self.hovered != path {
            self.hovered = path;
            self.rebuild();
        }
    }

    pub fn cursor_path(&self) -> Option<PathBuf> {
        if self.view == SearchView::Matches && !self.hits.is_empty() {
            let visible = self.visible_hits();
            let index = self
                .cursor_hit
                .filter(|index| visible.contains(index))
                .or_else(|| visible.first().copied())?;
            return self.hits.get(index).map(|hit| hit.path.clone());
        }
        let visible = self.visible_results();
        self.cursor
            .as_ref()
            .filter(|path| visible.iter().any(|candidate| candidate == *path))
            .cloned()
            .or_else(|| visible.into_iter().next())
    }

    fn ensure_cursor_valid(&mut self) {
        if self.view == SearchView::Matches && !self.hits.is_empty() {
            let visible = self.visible_hits();
            let cursor_hit_valid = self.cursor_hit.is_some_and(|index| {
                visible.contains(&index)
                    && self.hits.get(index).is_some_and(|hit| {
                        self.cursor.as_ref().is_none_or(|path| hit.path == *path)
                    })
            });
            if !cursor_hit_valid {
                let from_path = self.cursor.as_ref().and_then(|path| {
                    visible
                        .iter()
                        .copied()
                        .find(|index| self.hits.get(*index).is_some_and(|hit| hit.path == *path))
                });
                self.cursor_hit = from_path.or_else(|| visible.first().copied());
            }
            self.cursor = self
                .cursor_hit
                .and_then(|index| self.hits.get(index))
                .map(|hit| hit.path.clone());
            if self
                .anchor
                .as_ref()
                .is_some_and(|path| !self.results.contains(path))
            {
                self.anchor = None;
            }
            return;
        }
        let visible = self.visible_results();
        if self
            .cursor
            .as_ref()
            .is_none_or(|path| !visible.iter().any(|candidate| candidate == path))
        {
            self.cursor = visible.into_iter().next();
        }
        self.cursor_hit = self
            .cursor
            .as_ref()
            .and_then(|path| self.hits.iter().position(|hit| &hit.path == path));
        if self
            .anchor
            .as_ref()
            .is_some_and(|path| !self.results.contains(path))
        {
            self.anchor = None;
        }
    }

    pub fn set_cursor_path(&mut self, path: Option<PathBuf>) {
        let path = path.filter(|path| self.results.contains(path));
        self.cursor_hit = path
            .as_ref()
            .and_then(|path| self.hits.iter().position(|hit| &hit.path == path));
        if self.cursor != path || (path.is_some() && self.cursor_hit.is_none()) {
            self.cursor = path;
            self.rebuild();
        }
    }

    pub fn move_cursor(&mut self, delta: i32) {
        if self.view == SearchView::Matches && !self.hits.is_empty() {
            let visible = self.visible_hits();
            if visible.is_empty() {
                self.cursor = None;
                self.cursor_hit = None;
                return;
            }
            let current = self
                .cursor_hit
                .and_then(|index| visible.iter().position(|candidate| *candidate == index))
                .unwrap_or(0) as i64;
            let next = (current + i64::from(delta)).clamp(0, visible.len() as i64 - 1) as usize;
            let hit_index = visible[next];
            self.cursor_hit = Some(hit_index);
            self.cursor = self.hits.get(hit_index).map(|hit| hit.path.clone());
            self.rebuild();
            let height = self.buffer.last_content_height();
            if height > 0 {
                self.buffer
                    .ensure_logical_row_visible(self.result_start_row + next, height);
            }
            return;
        }
        let visible = self.visible_results();
        if visible.is_empty() {
            self.cursor = None;
            self.cursor_hit = None;
            return;
        }
        let current = self
            .cursor
            .as_ref()
            .and_then(|cursor| visible.iter().position(|path| path == cursor))
            .unwrap_or(0) as i64;
        let next = (current + i64::from(delta)).clamp(0, visible.len() as i64 - 1) as usize;
        self.cursor = Some(visible[next].clone());
        self.cursor_hit = self
            .cursor
            .as_ref()
            .and_then(|path| self.hits.iter().position(|hit| &hit.path == path));
        self.rebuild();
        let height = self.buffer.last_content_height();
        if height > 0 {
            self.buffer
                .ensure_logical_row_visible(self.result_start_row + next, height);
        }
    }

    /// Handle a click on a search result. Plain click selects the result and
    /// opens it; Ctrl toggles it in the multi-selection; Shift extends from the
    /// anchored result.
    pub fn click_path(&mut self, path: &Path, ctrl: bool, shift: bool) {
        let visible = self.visible_results();
        let Some(index) = visible.iter().position(|candidate| candidate == path) else {
            return;
        };
        if shift
            && let Some(anchor) = self.anchor.as_ref()
            && let Some(anchor_index) = visible.iter().position(|candidate| candidate == anchor)
        {
            let (lo, hi) = if anchor_index <= index {
                (anchor_index, index)
            } else {
                (index, anchor_index)
            };
            if !ctrl {
                self.selected.clear();
            }
            for item in &visible[lo..=hi] {
                self.selected.insert(item.clone());
            }
        } else if ctrl {
            if !self.selected.remove(path) {
                self.selected.insert(path.to_path_buf());
            }
            self.anchor = Some(path.to_path_buf());
        } else {
            self.selected.clear();
            self.selected.insert(path.to_path_buf());
            self.anchor = Some(path.to_path_buf());
        }
        self.cursor = Some(path.to_path_buf());
        self.cursor_hit = self.hits.iter().position(|hit| hit.path == path);
        self.rebuild();
        let height = self.buffer.last_content_height();
        if height > 0 {
            self.buffer
                .ensure_logical_row_visible(self.result_start_row + index, height);
        }
    }

    /// Click one specific Matches-view row (index into `hits`).
    pub fn click_hit(&mut self, hit_index: usize, ctrl: bool, shift: bool) {
        if hit_index >= self.hits.len() {
            return;
        }
        let visible = self.visible_hits();
        let Some(position) = visible.iter().position(|index| *index == hit_index) else {
            return;
        };
        let path = self.hits[hit_index].path.clone();
        if shift
            && let Some(anchor) = self.anchor.clone()
            && let Some(anchor_position) = visible
                .iter()
                .position(|index| self.hits.get(*index).is_some_and(|hit| hit.path == anchor))
        {
            let (lo, hi) = if anchor_position <= position {
                (anchor_position, position)
            } else {
                (position, anchor_position)
            };
            if !ctrl {
                self.selected.clear();
            }
            for index in &visible[lo..=hi] {
                if let Some(hit) = self.hits.get(*index) {
                    self.selected.insert(hit.path.clone());
                }
            }
        } else if ctrl {
            if !self.selected.remove(&path) {
                self.selected.insert(path.clone());
            }
            self.anchor = Some(path.clone());
        } else {
            self.selected.clear();
            self.selected.insert(path.clone());
            self.anchor = Some(path.clone());
        }
        self.cursor = Some(path);
        self.cursor_hit = Some(hit_index);
        self.rebuild();
        let height = self.buffer.last_content_height();
        if height > 0 {
            self.buffer
                .ensure_logical_row_visible(self.result_start_row + position, height);
        }
    }

    /// Explicitly selected paths that are still visible under the current
    /// result filter. Hidden selected paths are never silently operated on.
    pub fn visible_selected_paths(&self) -> Vec<PathBuf> {
        let visible = self.visible_result_paths();
        self.results
            .iter()
            .filter(|path| self.selected.contains(*path) && visible.contains(path))
            .cloned()
            .collect()
    }

    /// Explicitly selected paths hidden by the current result filter.
    pub fn hidden_selected_paths(&self) -> Vec<PathBuf> {
        let visible = self.visible_result_paths();
        self.results
            .iter()
            .filter(|path| self.selected.contains(*path) && !visible.contains(path))
            .cloned()
            .collect()
    }

    /// Explicit selection (restricted to visible results), or the cursor
    /// result when no multi-selection is active. Never every result implicitly.
    pub fn selected_paths(&self) -> Vec<PathBuf> {
        if !self.selected.is_empty() {
            self.visible_selected_paths()
        } else {
            self.cursor_path().into_iter().collect()
        }
    }

    pub fn select_all(&mut self) -> usize {
        self.selected = self.visible_result_paths().into_iter().collect();
        self.rebuild();
        self.selected.len()
    }

    pub fn invert_selection(&mut self) -> usize {
        let visible = self.visible_result_paths();
        let next: BTreeSet<PathBuf> = if self.selected.is_empty() {
            visible.into_iter().collect()
        } else {
            visible
                .into_iter()
                .filter(|path| !self.selected.contains(path))
                .collect()
        };
        self.selected = next;
        self.rebuild();
        self.selected.len()
    }

    pub fn select_matching(&mut self, pattern: &str, regex: bool) -> Result<usize, String> {
        let compiled = if regex {
            Some(crate::pattern::Regex::new(pattern)?)
        } else {
            None
        };
        let mut selected = BTreeSet::new();
        for path in self.visible_result_paths() {
            let name = path
                .file_name()
                .map(|name| name.to_string_lossy().to_string())
                .unwrap_or_default();
            let display = path.display().to_string();
            let matches = if let Some(regex) = &compiled {
                regex.is_match(&name) || regex.is_match(&display)
            } else {
                crate::pattern::wildcard_match(pattern, &name, true)
                    || crate::pattern::wildcard_match(pattern, &display, true)
            };
            if matches {
                selected.insert(path);
            }
        }
        self.selected = selected;
        self.rebuild();
        Ok(self.selected.len())
    }

    pub fn clear_selection(&mut self) {
        if !self.selected.is_empty() || self.hovered.is_some() || self.anchor.is_some() {
            self.selected.clear();
            self.anchor = None;
            self.hovered = None;
            self.rebuild();
        }
    }

    pub fn visible_results(&self) -> Vec<PathBuf> {
        let filter = self.result_filter.to_lowercase();
        self.results
            .iter()
            .filter(|path| {
                filter.is_empty() || path.display().to_string().to_lowercase().contains(&filter)
            })
            .cloned()
            .collect()
    }

    pub fn sync_from_task(&mut self, record: &TaskRecord) {
        if self.task_id != Some(record.id) {
            return;
        }
        let mut changed = false;
        if self.scanned != record.done {
            self.scanned = record.done;
            changed = true;
        }
        if record.total > 0 && self.total != record.total {
            self.total = record.total;
            changed = true;
        }
        let finished = record.status.finished();
        if self.done != finished {
            self.done = finished;
            changed = true;
        }
        if record.status == TaskStatus::Failed {
            let error = record.message.clone();
            if self.error != error {
                self.error = error;
                changed = true;
            }
        } else if record.status == TaskStatus::Cancelled && self.error.is_none() {
            self.error = Some("cancelled".into());
            changed = true;
        }
        if let Some(shared) = &self.shared_results {
            let hits = shared.lock().map(|hits| hits.clone()).unwrap_or_default();
            if hits != self.hits {
                self.hits = hits;
                self.results.clear();
                let mut seen = BTreeSet::new();
                for hit in &self.hits {
                    if seen.insert(hit.path.clone()) {
                        self.results.push(hit.path.clone());
                    }
                }
                self.selected
                    .retain(|path| self.results.iter().any(|result| result == path));
                changed = true;
            }
        }
        if changed {
            self.rebuild();
        }
    }

    fn sync_legacy_hits(&mut self) {
        if self.shared_results.is_some() || self.results.is_empty() {
            return;
        }
        let mut seen = BTreeSet::new();
        let hit_paths: Vec<PathBuf> = self
            .hits
            .iter()
            .filter(|hit| seen.insert(hit.path.clone()))
            .map(|hit| hit.path.clone())
            .collect();
        if self.hits.is_empty() || hit_paths != self.results {
            self.hits = self.results.iter().cloned().map(SearchHit::file).collect();
        }
    }

    pub fn rebuild(&mut self) {
        self.sync_legacy_hits();
        self.ensure_cursor_valid();
        let p = palette().palette;
        let mut text = String::new();
        let mut spans = Vec::new();
        let mut hotspots = Vec::new();
        if let Some(err) = &self.error {
            self.result_start_row = 0;
            text.push_str(&format!("ERROR: {err}\n"));
            let end = text.chars().count().saturating_sub(1);
            spans.push(BufferSpan::new(0, end, Style::new().fg(p.error)));
            self.buffer.set_text(&text);
            self.buffer.set_spans(spans);
            self.buffer.set_hotspots(hotspots);
            return;
        }
        text.push_str(&format!(
            "root: {}\nmode: {} [{}] view: {}\npattern: {}\n",
            self.root.display(),
            self.mode.label(),
            self.options.describe(),
            self.view.label(),
            if self.pattern.is_empty() {
                "-"
            } else {
                &self.pattern
            }
        ));
        if !self.result_filter.is_empty() {
            text.push_str(&format!("filter: {}\n", self.result_filter));
        }
        let visible_count = self.visible_result_count();
        if self.pattern.is_empty() {
            text.push_str("Use `find` for name search or `grep` for content search.\n");
        } else if !self.done {
            text.push_str(&format!(
                "searching... {}/{} entries scanned\n",
                self.scanned, self.total
            ));
        } else if self.results.is_empty() {
            text.push_str("(no matches)\n");
        } else if visible_count == 0 {
            text.push_str(&format!(
                "(no matches for filter: {})\n",
                self.result_filter
            ));
        } else if self.view == SearchView::Matches {
            self.result_start_row = text.matches('\n').count();
            let visible_hits = self.visible_hits();
            for index in visible_hits {
                let Some(hit) = self.hits.get(index) else {
                    continue;
                };
                let path_text = hit.path.display().to_string();
                let selected = self.selected.contains(&hit.path);
                let is_cursor = self.cursor_hit == Some(index);
                let is_hovered = self.hovered.as_ref() == Some(&hit.path);
                let row_style = if selected {
                    Some(Style::new().fg(p.strong).bg(p.selection_row).bold())
                } else if is_cursor {
                    Some(Style::new().fg(p.strong).bg(p.panel_alt).bold())
                } else if is_hovered {
                    Some(Style::new().fg(p.strong).bg(p.accent_bg).bold())
                } else {
                    None
                };
                let line_start = text.chars().count();
                if let (Some(line), Some(column), Some(snippet)) =
                    (hit.line, hit.column, hit.text.as_deref())
                {
                    let prefix = format!("{path_text}:{line}:{column}");
                    let prefix_end = line_start + prefix.chars().count();
                    text.push_str(&prefix);
                    text.push_str("  ");
                    let snippet_start = text.chars().count();
                    let clean = snippet.trim_end_matches(['\r', '\n']);
                    text.push_str(clean);
                    let row_end = text.chars().count();
                    text.push('\n');
                    if let Some(style) = row_style {
                        spans.push(BufferSpan::new(line_start, row_end, style));
                    } else {
                        spans.push(BufferSpan::new(
                            line_start,
                            prefix_end,
                            Style::new().fg(p.accent).underline(),
                        ));
                    }
                    if let Some(match_len) = hit.match_len
                        && match_len > 0
                    {
                        let column_index = column.saturating_sub(1) as usize;
                        let start = snippet_start + column_index;
                        let end = (start + match_len).min(row_end);
                        if start < end {
                            spans.push(BufferSpan::new(
                                start,
                                end,
                                Style::new().fg(p.accent).bold(),
                            ));
                        }
                    }
                    hotspots.push(BufferHotspot::new(
                        line_start,
                        row_end,
                        HotspotAction::SearchMatch { index },
                    ));
                } else {
                    let line_end = line_start + path_text.chars().count();
                    text.push_str(&path_text);
                    text.push('\n');
                    let style = row_style.unwrap_or_else(|| Style::new().fg(p.accent).underline());
                    spans.push(BufferSpan::new(line_start, line_end, style));
                    hotspots.push(BufferHotspot::new(
                        line_start,
                        line_end,
                        HotspotAction::SearchMatch { index },
                    ));
                }
            }
        } else {
            self.result_start_row = text.matches('\n').count();
            for path in self.visible_results() {
                let line_start = text.chars().count();
                let display = path.display().to_string();
                text.push_str(&display);
                let line_end = text.chars().count();
                text.push('\n');
                let style = if self.selected.contains(&path) {
                    Style::new().fg(p.strong).bg(p.selection_row).bold()
                } else if self.cursor.as_ref() == Some(&path) {
                    Style::new().fg(p.strong).bg(p.panel_alt).bold()
                } else if self.hovered.as_ref() == Some(&path) {
                    Style::new().fg(p.strong).bg(p.accent_bg).bold()
                } else {
                    Style::new().fg(p.accent).underline()
                };
                spans.push(BufferSpan::new(line_start, line_end, style));
                hotspots.push(BufferHotspot::new(
                    line_start,
                    line_end,
                    HotspotAction::SearchResult(display),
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
