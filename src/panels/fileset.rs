use super::*;

/// A buffer-like panel containing an ordered, deduplicated set of arbitrary
/// file paths from any location. Unlike [`DirectoryPanel`], the paths do not
/// need to share a parent directory.
pub struct FileSetPanel {
    pub paths: Vec<PathBuf>,
    pub cursor: usize,
    pub selected: BTreeSet<usize>,
    pub anchor: Option<usize>,
    hovered: Option<usize>,
    watch_states: Vec<bool>,
    pub buffer: LogicalBuffer,
}

impl Default for FileSetPanel {
    fn default() -> Self {
        Self::new()
    }
}

impl FileSetPanel {
    pub fn new() -> Self {
        Self::from_paths(Vec::new())
    }

    pub fn from_paths(paths: impl IntoIterator<Item = PathBuf>) -> Self {
        let mut buffer = LogicalBuffer::readonly();
        buffer.set_show_scrollbar(true);
        buffer.set_wrap(true);
        let mut panel = Self {
            paths: Vec::new(),
            cursor: 0,
            selected: BTreeSet::new(),
            anchor: None,
            hovered: None,
            watch_states: Vec::new(),
            buffer,
        };
        panel.add_paths(paths);
        if panel.paths.is_empty() {
            panel.rebuild();
        }
        panel
    }

    pub fn len(&self) -> usize {
        self.paths.len()
    }

    pub fn is_empty(&self) -> bool {
        self.paths.is_empty()
    }

    /// Add paths, normalizing relative paths to absolute paths and skipping
    /// duplicates. Returns the number of newly added paths.
    pub fn add_paths(&mut self, paths: impl IntoIterator<Item = PathBuf>) -> usize {
        let mut added = 0usize;
        for path in paths {
            let normalized = normalize_file_set_path(&path);
            if normalized.as_os_str().is_empty() || self.paths.contains(&normalized) {
                continue;
            }
            self.paths.push(normalized);
            added += 1;
        }
        if self.cursor >= self.paths.len() {
            self.cursor = self.paths.len().saturating_sub(1);
        }
        if added > 0 {
            self.selected.clear();
            self.anchor = None;
            self.hovered = None;
            self.rebuild();
        }
        added
    }

    pub fn clear(&mut self) {
        if self.paths.is_empty() && self.cursor == 0 && self.selected.is_empty() {
            return;
        }
        self.paths.clear();
        self.cursor = 0;
        self.selected.clear();
        self.anchor = None;
        self.hovered = None;
        self.rebuild();
    }

    pub fn set_hovered_entry(&mut self, entry: Option<usize>) {
        let entry = entry.filter(|index| *index < self.paths.len());
        if self.hovered != entry {
            self.hovered = entry;
            self.rebuild();
        }
    }

    pub fn selected_path(&self) -> Option<&PathBuf> {
        self.paths.get(self.cursor)
    }

    /// Explicitly selected paths, or the cursor path when no multi-selection is
    /// active. Used by `collect`, clipboard/reveal/open actions.
    pub fn selected_paths(&self) -> Vec<PathBuf> {
        if !self.selected.is_empty() {
            self.selected
                .iter()
                .filter_map(|index| self.paths.get(*index).cloned())
                .collect()
        } else {
            self.selected_path().cloned().into_iter().collect()
        }
    }

    pub fn selected_count(&self) -> usize {
        self.selected.len()
    }

    pub fn select_all(&mut self) -> usize {
        self.selected = (0..self.paths.len()).collect();
        self.hovered = None;
        if !self.paths.is_empty() {
            self.cursor = self.cursor.min(self.paths.len() - 1);
            self.anchor = Some(self.cursor);
        } else {
            self.cursor = 0;
            self.anchor = None;
        }
        self.rebuild();
        self.selected.len()
    }

    pub fn invert_selection(&mut self) -> usize {
        let len = self.paths.len();
        self.selected = if self.selected.is_empty() {
            (0..len).collect()
        } else {
            (0..len)
                .filter(|index| !self.selected.contains(index))
                .collect()
        };
        self.hovered = None;
        if let Some(first) = self.selected.iter().next().copied() {
            self.cursor = first;
        } else if len > 0 {
            self.cursor = self.cursor.min(len - 1);
        } else {
            self.cursor = 0;
        }
        self.anchor = Some(self.cursor);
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
        for (index, path) in self.paths.iter().enumerate() {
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
                selected.insert(index);
            }
        }
        self.selected = selected;
        self.hovered = None;
        if let Some(first) = self.selected.iter().next().copied() {
            self.cursor = first;
            self.anchor = Some(first);
        } else if !self.paths.is_empty() {
            self.cursor = self.cursor.min(self.paths.len() - 1);
            self.anchor = None;
        } else {
            self.cursor = 0;
            self.anchor = None;
        }
        self.rebuild();
        Ok(self.selected.len())
    }

    pub fn click_row(&mut self, row: usize, ctrl: bool, shift: bool) {
        if row >= self.paths.len() {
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
        self.rebuild();
    }

    pub fn clear_selection(&mut self) {
        if !self.selected.is_empty() || self.anchor.is_some() {
            self.selected.clear();
            self.anchor = None;
            self.rebuild();
        }
    }

    /// Union with another path collection: append new normalized unique paths.
    pub fn union_paths(&mut self, other: &[PathBuf]) -> usize {
        self.add_paths(other.iter().cloned())
    }

    /// Intersect in place with another path collection, returning removed count.
    pub fn intersect_paths(&mut self, other: &[PathBuf]) -> usize {
        let allowed: BTreeSet<PathBuf> = other
            .iter()
            .map(|path| normalize_file_set_path(path))
            .collect();
        let before = self.paths.len();
        self.paths.retain(|path| allowed.contains(path));
        if self.selected.is_empty()
            && self.anchor.is_none()
            && self.hovered.is_none()
            && self.paths.len() == before
        {
            return 0;
        }
        self.cursor = if self.paths.is_empty() {
            0
        } else {
            self.cursor.min(self.paths.len() - 1)
        };
        self.selected.clear();
        self.anchor = None;
        self.hovered = None;
        self.rebuild();
        before.saturating_sub(self.paths.len())
    }

    /// Exclude another path collection, returning removed count.
    pub fn exclude_paths(&mut self, other: &[PathBuf]) -> usize {
        let excluded: BTreeSet<PathBuf> = other
            .iter()
            .map(|path| normalize_file_set_path(path))
            .collect();
        let before = self.paths.len();
        self.paths.retain(|path| !excluded.contains(path));
        self.cursor = if self.paths.is_empty() {
            0
        } else {
            self.cursor.min(self.paths.len() - 1)
        };
        self.selected.clear();
        self.anchor = None;
        self.hovered = None;
        self.rebuild();
        before.saturating_sub(self.paths.len())
    }

    /// Remove selected entries (or the cursor entry when no multi-selection is
    /// active) from this set; disk files are untouched.
    pub fn remove_selected_entries(&mut self) -> Vec<PathBuf> {
        if self.paths.is_empty() {
            return Vec::new();
        }
        let indices: Vec<usize> = if self.selected.is_empty() {
            vec![self.cursor.min(self.paths.len() - 1)]
        } else {
            self.selected
                .iter()
                .copied()
                .filter(|index| *index < self.paths.len())
                .collect()
        };
        let first = indices.first().copied().unwrap_or(0);
        let mut removed = Vec::with_capacity(indices.len());
        for index in indices.into_iter().rev() {
            removed.push(self.paths.remove(index));
        }
        removed.reverse();
        self.cursor = if self.paths.is_empty() {
            0
        } else {
            first.min(self.paths.len() - 1)
        };
        self.selected.clear();
        self.anchor = None;
        self.hovered = None;
        self.rebuild();
        removed
    }

    /// Remove only the selected entry from this set; disk files are untouched.
    pub fn remove_selected(&mut self) -> Option<PathBuf> {
        self.remove_selected_entries().into_iter().next()
    }

    pub fn move_cursor(&mut self, delta: i32) {
        if self.paths.is_empty() {
            self.cursor = 0;
            return;
        }
        let max = self.paths.len().saturating_sub(1) as i32;
        let next = (self.cursor as i32 + delta).clamp(0, max) as usize;
        if next != self.cursor {
            self.cursor = next;
            self.rebuild();
        }
    }

    pub fn set_cursor(&mut self, index: usize) {
        if self.paths.is_empty() {
            self.cursor = 0;
            return;
        }
        let next = index.min(self.paths.len().saturating_sub(1));
        if next != self.cursor {
            self.cursor = next;
            self.rebuild();
        }
    }

    pub fn ensure_cursor_visible(&mut self, height: u16) {
        if !self.paths.is_empty() {
            self.buffer.ensure_logical_row_visible(self.cursor, height);
        }
    }

    pub fn remap_paths(&mut self, pairs: &[(PathBuf, PathBuf)]) {
        let mut changed = false;
        for path in &mut self.paths {
            if let Some((_, new_path)) = pairs
                .iter()
                .find(|(old, _)| normalize_file_set_path(old) == *path)
            {
                *path = normalize_file_set_path(new_path);
                changed = true;
            }
        }
        if changed {
            self.rebuild();
        }
    }

    /// Refresh missing-path styling when files outside Engawa disappear or
    /// reappear. Returns true when any path's existence changed.
    pub fn refresh_existence(&mut self) -> bool {
        let current: Vec<bool> = self.paths.iter().map(|path| path.exists()).collect();
        if current == self.watch_states {
            return false;
        }
        self.watch_states = current;
        self.rebuild();
        true
    }

    pub fn rebuild(&mut self) {
        self.watch_states = self.paths.iter().map(|path| path.exists()).collect();
        let p = palette().palette;
        let mut text = String::new();
        let mut spans = Vec::new();
        let mut hotspots = Vec::new();
        if self.paths.is_empty() {
            let message = "(empty file set — drag files here or use `add`)";
            let start = text.chars().count();
            text.push_str(message);
            let end = text.chars().count();
            text.push_str("\n\n");
            spans.push(BufferSpan::new(
                start,
                end,
                Style::new().fg(p.muted).italic(),
            ));
        } else {
            for (index, path) in self.paths.iter().enumerate() {
                let line_start = text.chars().count();
                let display = path.display().to_string();
                text.push_str(&display);
                let line_end = text.chars().count();
                text.push('\n');
                let style = if self.selected.contains(&index) {
                    Style::new().fg(p.strong).bg(p.selection_row).bold()
                } else if index == self.cursor {
                    Style::new().fg(p.strong).bg(p.panel_alt).bold()
                } else if self.hovered == Some(index) {
                    Style::new().fg(p.strong).bg(p.accent_bg).bold()
                } else if path.exists() {
                    Style::new().fg(p.accent).underline()
                } else {
                    Style::new().fg(p.error).underline()
                };
                spans.push(BufferSpan::new(line_start, line_end, style));
                hotspots.push(BufferHotspot::new(
                    line_start,
                    line_end,
                    HotspotAction::FileSetEntry(index),
                ));
            }
            text.push('\n');
        }
        let count = if self.paths.len() == 1 {
            "1 file".to_string()
        } else {
            format!("{} files", self.paths.len())
        };
        let count = if self.selected.is_empty() {
            count
        } else {
            format!("{count} · {} selected", self.selected.len())
        };
        let count_start = text.chars().count();
        text.push_str(&count);
        let count_end = text.chars().count();
        text.push('\n');
        spans.push(BufferSpan::new(
            count_start,
            count_end,
            Style::new().fg(p.muted).italic(),
        ));
        let prev_view_row = self.buffer.view_row();
        self.buffer.set_text(&text);
        self.buffer.set_spans(spans);
        self.buffer.set_hotspots(hotspots);
        self.buffer.set_view_row(prev_view_row);
    }
}

pub fn normalize_file_set_path(path: &Path) -> PathBuf {
    if path.as_os_str().is_empty() {
        return PathBuf::new();
    }
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf())
    }
}

/// Build an exact rename plan from edited names (WDired). Same-count names
/// map one-to-one in order; conflicts and duplicate targets are rejected before
/// any filesystem change. Returns only entries whose name actually changes.
pub fn build_exact_rename_plan(
    originals: &[PathBuf],
    new_names: &[String],
) -> Result<Vec<(PathBuf, PathBuf)>, String> {
    if originals.len() != new_names.len() {
        return Err(format!(
            "file count changed: expected {}, found {} line(s)",
            originals.len(),
            new_names.len()
        ));
    }
    let mut targets = Vec::with_capacity(originals.len());
    let mut seen_targets = BTreeSet::new();
    for (path, name) in originals.iter().zip(new_names.iter()) {
        if name.is_empty() {
            return Err("file name cannot be empty".into());
        }
        if name.contains('/') || name.contains('\\') {
            return Err(format!(
                "file name cannot contain path separators: {name:?}"
            ));
        }
        if name == "." || name == ".." {
            return Err(format!("invalid file name: {name:?}"));
        }
        let parent = path.parent().unwrap_or(Path::new("."));
        let target = parent.join(name);
        if !seen_targets.insert(target.clone()) {
            return Err(format!("duplicate target name: {name}"));
        }
        targets.push((path.clone(), target));
    }
    let moved_sources: BTreeSet<PathBuf> = targets
        .iter()
        .filter(|(src, target)| src != target)
        .map(|(src, _)| src.clone())
        .collect();
    let mut pairs = Vec::new();
    for (source, target) in targets {
        if source == target {
            continue;
        }
        if target.exists() && !moved_sources.contains(&target) {
            return Err(format!("destination already exists: {}", target.display()));
        }
        pairs.push((source, target));
    }
    Ok(pairs)
}

/// Build old -> new paths for batch rename. Supported placeholders:
/// `{n}` (1-based index), `{name}` (stem), `{ext}` (extension with dot),
/// `{old}` (old full file name).
pub fn build_batch_rename_pairs(
    paths: &[PathBuf],
    pattern: &str,
) -> Result<Vec<(PathBuf, PathBuf)>, String> {
    if paths.is_empty() {
        return Err("no files selected".into());
    }
    if pattern.trim().is_empty() {
        return Err("rename pattern cannot be empty".into());
    }
    let mut pairs = Vec::new();
    let mut seen_targets = BTreeSet::new();
    for (index, path) in paths.iter().enumerate() {
        let old_name = path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        let stem = path
            .file_stem()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        let ext = path
            .extension()
            .map(|e| format!(".{}", e.to_string_lossy()))
            .unwrap_or_default();
        let new_name = pattern
            .replace("{n}", &(index + 1).to_string())
            .replace("{name}", &stem)
            .replace("{ext}", &ext)
            .replace("{old}", &old_name);
        if new_name.is_empty()
            || new_name.contains('/')
            || new_name.contains('\\')
            || new_name == "."
            || new_name == ".."
        {
            return Err(format!("invalid target name: {new_name:?}"));
        }
        let parent = path.parent().unwrap_or(Path::new("."));
        let target = parent.join(&new_name);
        if !seen_targets.insert(target.clone()) {
            return Err(format!("duplicate target name: {new_name}"));
        }
        if target != *path {
            pairs.push((path.clone(), target));
        }
    }
    if pairs.is_empty() {
        return Err("pattern does not change any file name".into());
    }
    // Targets may name another source that is moved in the same batch (chains
    // are applied through temporary names), but must not hit an unrelated
    // existing path or a source that stays in place.
    let moved_sources: BTreeSet<PathBuf> = pairs.iter().map(|(src, _)| src.clone()).collect();
    for (_, target) in &pairs {
        if target.exists() && !moved_sources.contains(target) {
            return Err(format!("destination already exists: {}", target.display()));
        }
    }
    Ok(pairs)
}

/// Apply a prepared batch rename using a temporary suffix for conflict-safe
/// swaps (for example swapping a.txt and b.txt).
pub fn apply_batch_rename(pairs: &[(PathBuf, PathBuf)]) -> Result<(), String> {
    if pairs.is_empty() {
        return Ok(());
    }
    let temp_paths: Vec<PathBuf> = pairs
        .iter()
        .enumerate()
        .map(|(index, (src, _))| {
            let parent = src.parent().unwrap_or(Path::new("."));
            parent.join(format!(".engawa-rename-{}-{index}.tmp", std::process::id()))
        })
        .collect();
    for (index, ((src, _), temp)) in pairs.iter().zip(temp_paths.iter()).enumerate() {
        if let Err(err) = std::fs::rename(src, temp) {
            for (temp, (orig, _)) in temp_paths.iter().zip(pairs.iter()).take(index) {
                if temp.exists() {
                    let _ = std::fs::rename(temp, orig);
                }
            }
            return Err(format!("rename {}: {err}", src.display()));
        }
    }
    for (index, ((_, dst), temp)) in pairs.iter().zip(temp_paths.iter()).enumerate() {
        if let Err(err) = std::fs::rename(temp, dst) {
            for ((orig, old_dst), _) in pairs.iter().zip(temp_paths.iter()).take(index) {
                if old_dst.exists() {
                    let _ = std::fs::rename(old_dst, orig);
                }
            }
            for ((orig, _), temp) in pairs.iter().zip(temp_paths.iter()).skip(index) {
                if temp.exists() {
                    let _ = std::fs::rename(temp, orig);
                }
            }
            return Err(format!("rename to {}: {err}", dst.display()));
        }
    }
    Ok(())
}
