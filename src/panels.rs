//! Panel-specific state: directory listing, text editor, Scheme REPL and
//! background task view. Each panel exposes its state through one or more
//! [`LogicalBuffer`]s.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::{Arc, Mutex};

use canvat::{RepaintHandle, Style, Theme, ThemePalette, text_width};

use crate::buffer::{
    BufferHotspot, BufferSpan, Decoration, HotspotAction, LogicalBuffer, TaskHotspot,
};
use crate::commands::{COMMAND_CATALOG, CommandContext, InvocationContext};
use crate::compare::{CompareEntry, CompareMode, CompareResult, CompareStatus, spawn_compare};
use crate::fs_ops::{self, DirEntry, SearchHit, SearchOptions, format_size};
use crate::operation_plan::{FileOperationPlan, OperationKind, PlanEntry, PlanEntryState};
use crate::tasks::{TaskKind, TaskRecord, TaskStatus, TaskUnit};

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
    Natural,
    Extension,
    Size,
    Modified,
}

impl SortKey {
    pub fn label(self) -> &'static str {
        match self {
            SortKey::Name => "name",
            SortKey::Natural => "natural",
            SortKey::Extension => "ext",
            SortKey::Size => "size",
            SortKey::Modified => "time",
        }
    }

    pub fn next(self) -> Self {
        match self {
            SortKey::Name => SortKey::Natural,
            SortKey::Natural => SortKey::Extension,
            SortKey::Extension => SortKey::Size,
            SortKey::Size => SortKey::Modified,
            SortKey::Modified => SortKey::Name,
        }
    }
}

fn natural_cmp(left: &str, right: &str) -> Ordering {
    let left_chars: Vec<char> = left.chars().collect();
    let right_chars: Vec<char> = right.chars().collect();
    let mut li = 0usize;
    let mut ri = 0usize;
    while li < left_chars.len() && ri < right_chars.len() {
        let lc = left_chars[li];
        let rc = right_chars[ri];
        if lc.is_ascii_digit() && rc.is_ascii_digit() {
            let lstart = li;
            let rstart = ri;
            while li < left_chars.len() && left_chars[li].is_ascii_digit() {
                li += 1;
            }
            while ri < right_chars.len() && right_chars[ri].is_ascii_digit() {
                ri += 1;
            }
            let ltrim = left_chars[lstart..li]
                .iter()
                .position(|ch| *ch != '0')
                .map(|offset| lstart + offset)
                .unwrap_or(li);
            let rtrim = right_chars[rstart..ri]
                .iter()
                .position(|ch| *ch != '0')
                .map(|offset| rstart + offset)
                .unwrap_or(ri);
            let ldigits: String = left_chars[ltrim..li].iter().collect();
            let rdigits: String = right_chars[rtrim..ri].iter().collect();
            let ordering = ldigits
                .len()
                .cmp(&rdigits.len())
                .then_with(|| ldigits.cmp(&rdigits));
            if ordering != Ordering::Equal {
                return ordering;
            }
            let zero_ordering = (li - lstart).cmp(&(ri - rstart));
            if zero_ordering != Ordering::Equal {
                return zero_ordering;
            }
            continue;
        }
        let lfold = lc.to_lowercase().next().unwrap_or(lc);
        let rfold = rc.to_lowercase().next().unwrap_or(rc);
        let ordering = lfold.cmp(&rfold);
        if ordering != Ordering::Equal {
            return ordering;
        }
        li += 1;
        ri += 1;
    }
    left_chars.len().cmp(&right_chars.len())
}

fn extension_cmp(left: &str, right: &str) -> Ordering {
    let left_ext = Path::new(left)
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let right_ext = Path::new(right)
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    left_ext.cmp(&right_ext)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PathSegment {
    /// Character range inside the first line of the directory buffer.
    pub start: usize,
    pub end: usize,
    pub path: PathBuf,
}

/// Split `path` into clickable breadcrumb ranges, one per ancestor directory.
/// Ranges are character offsets into `path.display()` and include a trailing
/// separator on intermediate segments so hovering covers the whole level.
pub fn path_segments(path: &Path) -> Vec<PathSegment> {
    let display = path.display().to_string();
    let total_chars = display.chars().count();
    if total_chars == 0 {
        return Vec::new();
    }
    let mut ancestors: Vec<PathBuf> = path.ancestors().map(Path::to_path_buf).collect();
    ancestors.reverse();
    let mut segments = Vec::new();
    let mut start = 0usize;
    for (index, ancestor) in ancestors.iter().enumerate() {
        let prefix = ancestor.display().to_string();
        if prefix.is_empty() || !display.starts_with(&prefix) {
            continue;
        }
        let mut end = prefix.chars().count();
        if end <= start {
            continue;
        }
        if index + 1 < ancestors.len() && matches!(display.chars().nth(end), Some('\\' | '/')) {
            end += 1;
        }
        if end > start {
            segments.push(PathSegment {
                start,
                end,
                path: ancestor.clone(),
            });
            start = end;
        }
    }
    if start < total_chars {
        if let Some(last) = segments.last_mut() {
            last.end = total_chars;
            last.path = path.to_path_buf();
        } else {
            segments.push(PathSegment {
                start: 0,
                end: total_chars,
                path: path.to_path_buf(),
            });
        }
    }
    segments
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DirectoryView {
    /// Names only, arranged in columns like `ls` / Anvil.
    Compact,
    /// One entry per row with kind, size and modification time.
    Detailed,
}

impl DirectoryView {
    pub fn label(self) -> &'static str {
        match self {
            DirectoryView::Compact => "compact columns",
            DirectoryView::Detailed => "detailed list",
        }
    }
}

/// Choose the maximum number of columns whose per-column maximum widths plus
/// two-cell gaps fit in `width`. A single long name only widens its own
/// column instead of forcing the whole listing to a single column.
fn compact_grid_columns(name_widths: &[usize], width: usize) -> (usize, Vec<usize>) {
    if name_widths.is_empty() {
        return (1, vec![1]);
    }
    let max_name = name_widths.iter().copied().max().unwrap_or(1).max(1);
    let max_cols = name_widths.len().min(width.div_ceil(3).max(1));
    for cols in (2..=max_cols).rev() {
        let mut column_widths = vec![0usize; cols];
        for (idx, width) in name_widths.iter().enumerate() {
            let slot = idx % cols;
            column_widths[slot] = column_widths[slot].max(*width);
        }
        let total: usize = column_widths.iter().sum::<usize>() + 2 * (cols - 1);
        if total <= width {
            return (cols, column_widths);
        }
    }
    (1, vec![max_name])
}

pub struct DirectoryEdit {
    /// Paths in editable-line order. Unchanged lines still occupy their slot,
    /// so the line count must match the editable buffer.
    pub originals: Vec<PathBuf>,
    pub buffer: LogicalBuffer,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct DirectoryPosition {
    cursor_path: Option<PathBuf>,
    selected_paths: Vec<PathBuf>,
    cursor_index: usize,
    view_row: usize,
}

#[derive(Clone, Debug)]
struct DirectoryLocation {
    path: PathBuf,
    position: DirectoryPosition,
}

enum LoadEvent {
    Chunk(Vec<DirEntry>),
    Done(Result<Option<Vec<DirEntry>>, String>),
}

const DIRECTORY_STREAM_CHUNK: usize = 512;

pub struct DirectoryPanel {
    pub path: PathBuf,
    pub entries: Vec<DirEntry>,
    pub selected: BTreeSet<usize>,
    pub cursor: usize,
    pub anchor: Option<usize>,
    pub show_hidden: bool,
    pub sort: SortKey,
    pub dirs_first: bool,
    pub filter: String,
    pub error: Option<String>,
    pub view: DirectoryView,
    pub path_segments: Vec<PathSegment>,
    hovered_path: Option<PathBuf>,
    hovered_entry: Option<usize>,
    type_ahead: String,
    type_ahead_tick: u64,
    history_back: Vec<DirectoryLocation>,
    history_forward: Vec<DirectoryLocation>,
    location_memory: Vec<(PathBuf, DirectoryPosition)>,
    pending_restore: Option<DirectoryPosition>,
    view_width: u16,
    grid_cols: usize,
    loading: bool,
    pending_load: Option<Receiver<LoadEvent>>,
    repaint: Option<RepaintHandle>,
    watch_stamp: Option<std::time::SystemTime>,
    watch_signature: Option<Vec<(PathBuf, u64, u64)>>,
    pub edit: Option<DirectoryEdit>,
    pub buffer: LogicalBuffer,
}

const DIRECTORY_HEADER_LINES: usize = 1;

impl DirectoryPanel {
    fn empty(path: PathBuf, loading: bool) -> Self {
        let mut buffer = LogicalBuffer::readonly();
        buffer.set_wrap(true);
        let mut panel = Self {
            path,
            entries: Vec::new(),
            selected: BTreeSet::new(),
            cursor: 0,
            anchor: None,
            show_hidden: true,
            sort: SortKey::Name,
            dirs_first: true,
            filter: String::new(),
            error: None,
            view: DirectoryView::Compact,
            path_segments: Vec::new(),
            hovered_path: None,
            hovered_entry: None,
            type_ahead: String::new(),
            type_ahead_tick: 0,
            history_back: Vec::new(),
            history_forward: Vec::new(),
            location_memory: Vec::new(),
            pending_restore: None,
            view_width: 0,
            grid_cols: 1,
            loading,
            pending_load: None,
            repaint: None,
            watch_stamp: None,
            watch_signature: None,
            edit: None,
            buffer,
        };
        panel.rebuild_buffer();
        panel
    }

    pub fn open(path: impl AsRef<Path>) -> Self {
        let mut panel = Self::empty(path.as_ref().to_path_buf(), false);
        panel.reload_sync();
        panel
    }

    /// Create a panel whose directory is not read yet; call
    /// `ensure_load_started` once a repaint handle is available.
    pub fn open_deferred(path: impl AsRef<Path>) -> Self {
        Self::empty(path.as_ref().to_path_buf(), true)
    }

    /// Synchronous when no repaint handle is available (tests/offline), async
    /// in the running application.
    pub fn open_with_repaint(path: impl AsRef<Path>, repaint: Option<RepaintHandle>) -> Self {
        match repaint {
            Some(handle) => {
                let mut panel = Self::empty(path.as_ref().to_path_buf(), true);
                panel.start_async_load(Some(handle));
                panel
            }
            None => Self::open(path),
        }
    }

    pub fn is_loading(&self) -> bool {
        self.loading
    }

    pub fn ensure_load_started(&mut self, repaint: Option<RepaintHandle>) {
        if self.loading && self.pending_load.is_none() {
            self.start_async_load(repaint);
        }
    }

    pub fn start_async_load(&mut self, repaint: Option<RepaintHandle>) {
        if let Some(handle) = repaint {
            self.repaint = Some(handle);
        }
        let handle = self.repaint.clone();
        self.loading = true;
        self.error = None;
        let (tx, rx) = mpsc::channel();
        self.pending_load = Some(rx);
        let path = self.path.clone();
        // Large initial loads stream chunks so the panel becomes usable
        // before the whole directory has been enumerated. Refreshes keep the
        // existing listing visible until the complete replacement arrives.
        let stream_chunks = self.entries.is_empty();
        let spawned = std::thread::Builder::new()
            .name("engawa-dir-load".into())
            .spawn(move || {
                if stream_chunks {
                    let mut batch = Vec::with_capacity(DIRECTORY_STREAM_CHUNK);
                    let mut streamed = false;
                    let result = fs_ops::read_directory_with(&path, |entry| {
                        batch.push(entry);
                        if batch.len() >= DIRECTORY_STREAM_CHUNK {
                            streamed = true;
                            let chunk = std::mem::take(&mut batch);
                            let _ = tx.send(LoadEvent::Chunk(chunk));
                            if let Some(handle) = &handle {
                                handle.request_repaint();
                            }
                        }
                    })
                    .map_err(|err| err.to_string());
                    match result {
                        Ok(()) if streamed => {
                            if !batch.is_empty() {
                                let _ = tx.send(LoadEvent::Chunk(batch));
                                if let Some(handle) = &handle {
                                    handle.request_repaint();
                                }
                            }
                            let _ = tx.send(LoadEvent::Done(Ok(None)));
                        }
                        Ok(()) => {
                            let _ = tx.send(LoadEvent::Done(Ok(Some(batch))));
                        }
                        Err(err) => {
                            let _ = tx.send(LoadEvent::Done(Err(err)));
                        }
                    }
                    if let Some(handle) = &handle {
                        handle.request_repaint();
                    }
                } else {
                    let result = fs_ops::read_directory(&path)
                        .map(Some)
                        .map_err(|err| err.to_string());
                    let _ = tx.send(LoadEvent::Done(result));
                    if let Some(handle) = handle {
                        handle.request_repaint();
                    }
                }
            });
        if spawned.is_err() {
            self.pending_load = None;
            self.reload_sync();
        } else if self.entries.is_empty() {
            self.rebuild_buffer();
        }
    }

    pub fn poll_load(&mut self) -> bool {
        let Some(rx) = self.pending_load.take() else {
            return false;
        };
        let mut changed = false;
        let mut chunks_added = false;
        let mut before_chunks: Option<DirectoryPosition> = None;
        loop {
            match rx.try_recv() {
                Ok(LoadEvent::Chunk(batch)) => {
                    if !batch.is_empty() {
                        if before_chunks.is_none() {
                            before_chunks = Some(self.capture_position());
                        }
                        self.entries.extend(batch);
                        chunks_added = true;
                        changed = true;
                    }
                }
                Ok(LoadEvent::Done(result)) => {
                    match result {
                        Ok(Some(entries)) => self.apply_load_result(Ok(entries)),
                        Ok(None) => {
                            self.loading = false;
                            self.watch_stamp = std::fs::metadata(&self.path)
                                .and_then(|meta| meta.modified())
                                .ok();
                            let current = before_chunks
                                .take()
                                .unwrap_or_else(|| self.capture_position());
                            let restore = self.pending_restore.take().unwrap_or(current);
                            self.apply_view_with_position(Some(restore));
                        }
                        Err(err) => self.apply_load_result(Err(err)),
                    }
                    changed = true;
                    break;
                }
                Err(TryRecvError::Empty) => {
                    if chunks_added {
                        let position = before_chunks.take().unwrap_or_default();
                        self.apply_view_with_position(Some(position));
                    }
                    self.pending_load = Some(rx);
                    break;
                }
                Err(TryRecvError::Disconnected) => {
                    if chunks_added {
                        let position = before_chunks.take().unwrap_or_default();
                        self.apply_view_with_position(Some(position));
                    }
                    if self.loading {
                        self.apply_load_result(Err("directory load failed".into()));
                        changed = true;
                    }
                    break;
                }
            }
        }
        changed
    }

    fn apply_load_result(&mut self, result: Result<Vec<DirEntry>, String>) {
        let current = self.capture_position();
        let restore = self.pending_restore.take().unwrap_or(current);
        self.loading = false;
        match result {
            Ok(entries) => {
                self.entries = entries;
                self.error = None;
            }
            Err(err) => {
                self.entries.clear();
                self.error = Some(err);
            }
        }
        self.watch_stamp = std::fs::metadata(&self.path)
            .and_then(|meta| meta.modified())
            .ok();
        self.apply_view_with_position(Some(restore));
    }

    fn compute_watch_signature(&self) -> Option<Vec<(PathBuf, u64, u64)>> {
        // Avoid rescanning metadata every 750 ms for huge directories; rely on
        // the directory timestamp there instead.
        if self.entries.len() > 1024 {
            return None;
        }
        Some(
            self.entries
                .iter()
                .map(|entry| {
                    let meta = std::fs::symlink_metadata(&entry.path).ok();
                    let len = meta.as_ref().map(|meta| meta.len()).unwrap_or(0);
                    let modified = meta
                        .and_then(|meta| meta.modified().ok())
                        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                        .map(|duration| duration.as_secs())
                        .unwrap_or(0);
                    (entry.path.clone(), len, modified)
                })
                .collect(),
        )
    }

    fn refresh_watch_signature(&mut self) {
        self.watch_signature = self.compute_watch_signature();
    }

    /// Poll whether the directory listing or any visible entry's metadata
    /// changed since the last load. Used by the app's auto-refresh timer.
    pub fn refresh_if_changed(&mut self) -> bool {
        if self.is_editing() || self.loading || self.pending_load.is_some() {
            return false;
        }
        let current = std::fs::metadata(&self.path)
            .and_then(|meta| meta.modified())
            .ok();
        let dir_changed = current.is_some() && current != self.watch_stamp;
        let entries_changed = self
            .compute_watch_signature()
            .zip(self.watch_signature.as_ref())
            .is_some_and(|(current, cached)| &current != cached);
        if dir_changed || entries_changed {
            self.refresh();
            return true;
        }
        false
    }

    fn reload_sync(&mut self) {
        self.pending_load = None;
        self.loading = false;
        let result = fs_ops::read_directory(&self.path).map_err(|err| err.to_string());
        self.apply_load_result(result);
    }

    fn reload_for_view_change(&mut self) {
        if self.repaint.is_some() {
            self.start_async_load(None);
        } else {
            self.reload_sync();
        }
    }

    pub fn refresh(&mut self) {
        if self.edit.is_some() {
            return;
        }
        self.reload_for_view_change();
    }

    pub fn is_editing(&self) -> bool {
        self.edit.is_some()
    }

    /// Start WDired-style editable file list mode. The filesystem is untouched
    /// until the caller commits the returned edit buffer.
    pub fn begin_wdir_edit(&mut self) -> Result<(), String> {
        if self.edit.is_some() {
            return Ok(());
        }
        if self.loading {
            return Err("directory is still loading".into());
        }
        if let Some(error) = &self.error {
            return Err(error.clone());
        }
        if self.entries.is_empty() {
            return Err("directory is empty".into());
        }
        let originals: Vec<PathBuf> = self
            .entries
            .iter()
            .map(|entry| entry.path.clone())
            .collect();
        let names = self
            .entries
            .iter()
            .map(|entry| entry.name.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        let cursor_offset: usize = self
            .entries
            .iter()
            .take(self.cursor.min(self.entries.len()))
            .map(|entry| entry.name.chars().count() + 1)
            .sum();
        let mut buffer = LogicalBuffer::editable(false);
        buffer.set_show_scrollbar(true);
        buffer.set_wrap(false);
        buffer.set_text(&names);
        buffer.set_cursor(cursor_offset.min(names.chars().count()));
        self.edit = Some(DirectoryEdit { originals, buffer });
        Ok(())
    }

    pub fn cancel_wdir_edit(&mut self) {
        self.edit = None;
    }

    /// Build the rename plan from the edited buffer text without touching the
    /// filesystem. Returns an empty vector when nothing changed.
    pub fn wdir_rename_plan(&self) -> Result<Vec<(PathBuf, PathBuf)>, String> {
        let Some(edit) = &self.edit else {
            return Ok(Vec::new());
        };
        let text = edit.buffer.text();
        let new_names: Vec<String> = text
            .split('\n')
            .map(|line| line.trim_end_matches('\r').to_string())
            .collect();
        build_exact_rename_plan(&edit.originals, &new_names)
    }

    fn capture_position(&self) -> DirectoryPosition {
        DirectoryPosition {
            cursor_path: self.cursor_entry().map(|entry| entry.path.clone()),
            selected_paths: self
                .selected
                .iter()
                .filter_map(|index| self.entries.get(*index).map(|entry| entry.path.clone()))
                .collect(),
            cursor_index: self.cursor,
            view_row: self.buffer.view_row(),
        }
    }

    fn remember_position_for(&mut self, path: PathBuf, position: DirectoryPosition) {
        self.location_memory.retain(|(known, _)| known != &path);
        self.location_memory.push((path, position));
        if self.location_memory.len() > 64 {
            self.location_memory.remove(0);
        }
    }

    fn lookup_position(&self, path: &Path) -> Option<DirectoryPosition> {
        self.location_memory
            .iter()
            .rev()
            .find(|(known, _)| known == path)
            .map(|(_, position)| position.clone())
    }

    fn encode_history(entries: &[DirectoryLocation]) -> String {
        entries
            .iter()
            .map(|location| {
                let cursor = location
                    .position
                    .cursor_path
                    .as_ref()
                    .map(|path| crate::workspace::hex_encode(&path.display().to_string()))
                    .unwrap_or_default();
                let selected = location
                    .position
                    .selected_paths
                    .iter()
                    .map(|path| crate::workspace::hex_encode(&path.display().to_string()))
                    .collect::<Vec<_>>()
                    .join("+");
                format!(
                    "{}~{}~{}~{}~{}",
                    crate::workspace::hex_encode(&location.path.display().to_string()),
                    cursor,
                    location.position.cursor_index,
                    location.position.view_row,
                    selected
                )
            })
            .collect::<Vec<_>>()
            .join(",")
    }

    fn decode_history(value: Option<&str>) -> Vec<DirectoryLocation> {
        let Some(value) = value.filter(|value| !value.is_empty()) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for entry in value.split(',') {
            if entry.contains('~') {
                let fields: Vec<&str> = entry.split('~').collect();
                if fields.len() < 5 {
                    continue;
                }
                let Some(path) = crate::workspace::hex_decode(fields[0]).map(PathBuf::from) else {
                    continue;
                };
                let cursor_path = if fields[1].is_empty() {
                    None
                } else {
                    crate::workspace::hex_decode(fields[1]).map(PathBuf::from)
                };
                let selected_paths = fields[4]
                    .split('+')
                    .filter(|value| !value.is_empty())
                    .filter_map(crate::workspace::hex_decode)
                    .map(PathBuf::from)
                    .collect();
                out.push(DirectoryLocation {
                    path,
                    position: DirectoryPosition {
                        cursor_path,
                        selected_paths,
                        cursor_index: fields[2].parse().unwrap_or(0),
                        view_row: fields[3].parse().unwrap_or(0),
                    },
                });
            } else if let Some(path) = crate::workspace::hex_decode(entry).map(PathBuf::from) {
                // Compatibility with older layouts that persisted paths only.
                out.push(DirectoryLocation {
                    path,
                    position: DirectoryPosition::default(),
                });
            }
        }
        out
    }

    pub fn persistence_state(&self) -> String {
        let view = match self.view {
            DirectoryView::Compact => "compact",
            DirectoryView::Detailed => "detailed",
        };
        let mut state = format!(
            "{view}:{}:{}:{}:{}",
            self.sort.label(),
            u8::from(self.show_hidden),
            Self::encode_history(&self.history_back),
            Self::encode_history(&self.history_forward)
        );
        if !self.dirs_first {
            state.push_str(":0");
        }
        state
    }

    pub fn apply_persistence_state(&mut self, state: &str) {
        let mut parts = state.split(':');
        match parts.next() {
            Some("detailed") => self.view = DirectoryView::Detailed,
            Some("compact") => self.view = DirectoryView::Compact,
            _ => {}
        }
        match parts.next() {
            Some("natural") => self.sort = SortKey::Natural,
            Some("ext") | Some("extension") => self.sort = SortKey::Extension,
            Some("size") => self.sort = SortKey::Size,
            Some("time") | Some("modified") => self.sort = SortKey::Modified,
            Some("name") => self.sort = SortKey::Name,
            _ => {}
        }
        match parts.next() {
            Some("0") | Some("false") => self.show_hidden = false,
            Some("1") | Some("true") => self.show_hidden = true,
            _ => {}
        }
        let back = Self::decode_history(parts.next());
        let forward = Self::decode_history(parts.next());
        for location in back.iter().chain(forward.iter()) {
            self.remember_position_for(location.path.clone(), location.position.clone());
        }
        self.history_back = back;
        self.history_forward = forward;
        self.dirs_first = !matches!(parts.next(), Some("0") | Some("false"));
        self.apply_view();
    }

    pub fn set_hovered_path(&mut self, path: Option<PathBuf>) {
        if self.hovered_path != path {
            self.hovered_path = path;
            self.rebuild_buffer();
        }
    }

    pub fn set_hovered_entry(&mut self, entry: Option<usize>) {
        let entry = entry
            .filter(|index| self.view == DirectoryView::Compact && *index < self.entries.len());
        if self.hovered_entry != entry {
            self.hovered_entry = entry;
            self.rebuild_buffer();
        }
    }

    pub fn type_ahead(&mut self, ch: char, tick: u64) -> bool {
        if ch.is_control() {
            return false;
        }
        let fresh = self.type_ahead.is_empty() || tick.saturating_sub(self.type_ahead_tick) > 120;
        if fresh {
            self.type_ahead.clear();
        }
        self.type_ahead_tick = tick;
        self.type_ahead.extend(ch.to_lowercase());
        if self.entries.is_empty() {
            return true;
        }
        let needle = self.type_ahead.clone();
        let len = self.entries.len();
        let start_offset = usize::from(!fresh);
        let mut matched = None;
        for offset in start_offset..len + start_offset {
            let index = (self.cursor + offset) % len;
            if self.entries[index].name.to_lowercase().starts_with(&needle) {
                matched = Some(index);
                break;
            }
        }
        if matched.is_none() {
            // Fall back to a substring match so typing part of a file name
            // still jumps to it quickly.
            for offset in start_offset..len + start_offset {
                let index = (self.cursor + offset) % len;
                if self.entries[index].name.to_lowercase().contains(&needle) {
                    matched = Some(index);
                    break;
                }
            }
        }
        if let Some(index) = matched {
            self.cursor = index;
            self.selected.clear();
            self.selected.insert(index);
            self.anchor = Some(index);
            self.rebuild_buffer();
        }
        true
    }

    pub fn type_ahead_query(&self) -> &str {
        &self.type_ahead
    }

    /// Update the wrapping width used to lay out compact columns; rebuilds
    /// the buffer only when the width actually changed.
    pub fn set_view_width(&mut self, width: u16) {
        let width = width.max(1);
        if self.view_width != width {
            self.view_width = width;
            self.rebuild_buffer();
        }
    }

    pub fn set_view(&mut self, view: DirectoryView) {
        if self.view != view {
            self.view = view;
            self.rebuild_buffer();
        }
    }

    pub fn toggle_view(&mut self) -> &'static str {
        self.view = match self.view {
            DirectoryView::Compact => DirectoryView::Detailed,
            DirectoryView::Detailed => DirectoryView::Compact,
        };
        self.rebuild_buffer();
        self.view.label()
    }

    fn apply_view(&mut self) {
        let position = self.capture_position();
        self.apply_view_with_position(Some(position));
    }

    fn apply_view_with_position(&mut self, restore: Option<DirectoryPosition>) {
        self.hovered_entry = None;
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
        let dirs_first = self.dirs_first;
        let sort = self.sort;
        self.entries.sort_by(|a, b| {
            let dir_order = if dirs_first {
                b.is_dir.cmp(&a.is_dir)
            } else {
                Ordering::Equal
            };
            dir_order
                .then_with(|| match sort {
                    SortKey::Name => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
                    SortKey::Natural => natural_cmp(&a.name, &b.name),
                    SortKey::Extension => {
                        extension_cmp(&a.name, &b.name).then_with(|| natural_cmp(&a.name, &b.name))
                    }
                    SortKey::Size => a
                        .size
                        .cmp(&b.size)
                        .then_with(|| natural_cmp(&a.name, &b.name)),
                    SortKey::Modified => b
                        .modified
                        .cmp(&a.modified)
                        .then_with(|| natural_cmp(&a.name, &b.name)),
                })
                .then_with(|| a.name.cmp(&b.name))
        });
        let len = self.entries.len();
        if let Some(position) = restore {
            self.selected.clear();
            for path in &position.selected_paths {
                if let Some(index) = self.entries.iter().position(|entry| &entry.path == path) {
                    self.selected.insert(index);
                }
            }
            self.cursor = if len == 0 {
                0
            } else {
                position
                    .cursor_path
                    .as_ref()
                    .and_then(|path| self.entries.iter().position(|entry| &entry.path == path))
                    .unwrap_or(position.cursor_index.min(len - 1))
            };
            self.anchor = if self.selected.is_empty() {
                None
            } else {
                Some(self.cursor)
            };
            self.rebuild_buffer();
            self.buffer.set_view_row(position.view_row);
        } else {
            if len == 0 {
                self.cursor = 0;
            } else {
                self.cursor = self.cursor.min(len - 1);
            }
            self.selected.retain(|index| *index < len);
            self.rebuild_buffer();
        }
        self.refresh_watch_signature();
    }

    fn navigate_to(
        &mut self,
        path: PathBuf,
        record_history: bool,
        restore: Option<DirectoryPosition>,
    ) {
        if path == self.path {
            if let Some(position) = restore {
                self.apply_view_with_position(Some(position));
            }
            return;
        }
        self.edit = None;
        let current_position = self.capture_position();
        if record_history {
            self.history_back.push(DirectoryLocation {
                path: self.path.clone(),
                position: current_position.clone(),
            });
            if self.history_back.len() > 64 {
                self.history_back.remove(0);
            }
            self.history_forward.clear();
        }
        self.remember_position_for(self.path.clone(), current_position);
        let restore = restore.or_else(|| self.lookup_position(&path));
        self.pending_restore = restore;
        self.path = path;
        self.selected.clear();
        self.cursor = 0;
        self.anchor = None;
        self.filter.clear();
        self.error = None;
        self.hovered_path = None;
        self.hovered_entry = None;
        self.type_ahead.clear();
        self.buffer.set_view_row(0);
        if self.repaint.is_some() {
            self.entries.clear();
            self.pending_load = None;
            self.start_async_load(None);
        } else {
            self.reload_sync();
        }
    }

    pub fn set_path(&mut self, path: impl AsRef<Path>) {
        self.navigate_to(path.as_ref().to_path_buf(), true, None);
    }

    pub fn go_parent(&mut self) -> bool {
        if let Some(parent) = self.path.parent() {
            let parent = parent.to_path_buf();
            if parent != self.path {
                let child = self.path.clone();
                let restore = self
                    .lookup_position(&parent)
                    .unwrap_or_else(|| DirectoryPosition {
                        cursor_path: Some(child.clone()),
                        selected_paths: vec![child],
                        cursor_index: 0,
                        view_row: 0,
                    });
                self.navigate_to(parent, true, Some(restore));
                return true;
            }
        }
        false
    }

    pub fn can_go_back(&self) -> bool {
        !self.history_back.is_empty()
    }

    pub fn can_go_forward(&self) -> bool {
        !self.history_forward.is_empty()
    }

    pub fn go_back(&mut self) -> bool {
        let Some(previous) = self.history_back.pop() else {
            return false;
        };
        let current = DirectoryLocation {
            path: self.path.clone(),
            position: self.capture_position(),
        };
        self.history_forward.push(current);
        if self.history_forward.len() > 64 {
            self.history_forward.remove(0);
        }
        self.navigate_to(previous.path, false, Some(previous.position));
        true
    }

    pub fn go_forward(&mut self) -> bool {
        let Some(next) = self.history_forward.pop() else {
            return false;
        };
        let current = DirectoryLocation {
            path: self.path.clone(),
            position: self.capture_position(),
        };
        self.history_back.push(current);
        if self.history_back.len() > 64 {
            self.history_back.remove(0);
        }
        self.navigate_to(next.path, false, Some(next.position));
        true
    }

    pub fn toggle_hidden(&mut self) {
        self.show_hidden = !self.show_hidden;
        self.reload_for_view_change();
    }

    pub fn set_sort(&mut self, sort: SortKey) {
        self.sort = sort;
        self.reload_for_view_change();
    }

    pub fn cycle_sort(&mut self) -> SortKey {
        let next = self.sort.next();
        self.set_sort(next);
        next
    }

    pub fn toggle_dirs_first(&mut self) -> bool {
        self.dirs_first = !self.dirs_first;
        self.reload_for_view_change();
        self.dirs_first
    }

    pub fn set_filter(&mut self, filter: String) {
        self.filter = filter;
        self.apply_view();
    }

    pub fn clear_filter(&mut self) {
        self.filter.clear();
        self.reload_for_view_change();
    }

    pub fn rebuild_buffer(&mut self) {
        let theme = palette();
        let p = theme.palette;
        let mut text = String::new();
        let mut spans = Vec::new();
        let mut hotspots = Vec::new();
        // First line inside the panel always shows the full current directory;
        // each ancestor segment is a clickable breadcrumb and drop target.
        let path_text = self.path.display().to_string();
        let path_end = path_text.chars().count();
        text.push_str(&path_text);
        text.push('\n');
        let segments = path_segments(&self.path);
        for segment in &segments {
            let hovered = self.hovered_path.as_deref() == Some(segment.path.as_path());
            let style = if hovered {
                Style::new().fg(p.strong).bg(p.accent_bg).bold()
            } else {
                Style::new().fg(p.muted).bold()
            };
            spans.push(BufferSpan::new(segment.start, segment.end, style));
            hotspots.push(BufferHotspot::new(
                segment.start,
                segment.end,
                HotspotAction::DirectoryPath(segment.path.clone()),
            ));
        }
        if segments.is_empty() && path_end > 0 {
            spans.push(BufferSpan::new(
                0,
                path_end,
                Style::new().fg(p.muted).bold(),
            ));
        }
        self.path_segments = segments;
        self.grid_cols = 1;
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
        } else if self.loading && self.entries.is_empty() {
            let start = text.chars().count();
            let msg = "(loading...)";
            text.push_str(msg);
            let end = text.chars().count();
            spans.push(BufferSpan::new(
                start,
                end,
                Style::new().fg(p.muted).italic(),
            ));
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
        } else if self.view == DirectoryView::Compact {
            let layout_width = usize::from(self.view_width.max(1));
            let name_widths: Vec<usize> = self
                .entries
                .iter()
                .map(|entry| usize::from(text_width(&entry.name)).max(1))
                .collect();
            let (cols, column_widths) = compact_grid_columns(&name_widths, layout_width);
            self.grid_cols = cols;
            for (row, chunk) in self.entries.chunks(cols).enumerate() {
                for (slot, entry) in chunk.iter().enumerate() {
                    let idx = row * cols + slot;
                    let is_last = slot + 1 == chunk.len();
                    let selected = self.selected.contains(&idx);
                    let cursor = self.cursor == idx;
                    let hovered = self.hovered_entry == Some(idx);
                    let name_start = text.chars().count();
                    text.push_str(&entry.name);
                    let name_end = text.chars().count();
                    let base_style = if entry.is_dir {
                        Style::new().fg(p.accent).bold()
                    } else {
                        Style::new().fg(p.text)
                    };
                    let name_style = if selected {
                        Style::new().fg(p.strong).bg(p.selection_row)
                    } else if cursor {
                        Style::new().fg(p.strong).bg(p.panel_alt)
                    } else if hovered {
                        Style::new().fg(p.strong).bg(p.accent_bg)
                    } else {
                        base_style
                    };
                    spans.push(BufferSpan::new(name_start, name_end, name_style));
                    if is_last {
                        hotspots.push(BufferHotspot::new(
                            name_start,
                            name_end,
                            HotspotAction::DirectoryRow(idx),
                        ));
                    } else {
                        let name_width = usize::from(text_width(&entry.name));
                        let pad_start = text.chars().count();
                        let pad = column_widths[slot]
                            .saturating_add(2)
                            .saturating_sub(name_width);
                        text.push_str(&" ".repeat(pad));
                        let pad_end = text.chars().count();
                        if selected {
                            spans.push(BufferSpan::new(
                                pad_start,
                                pad_end,
                                Style::new().fg(p.strong).bg(p.selection_row),
                            ));
                        } else if cursor {
                            spans.push(BufferSpan::new(
                                pad_start,
                                pad_end,
                                Style::new().fg(p.strong).bg(p.panel_alt),
                            ));
                        } else if hovered {
                            spans.push(BufferSpan::new(
                                pad_start,
                                pad_end,
                                Style::new().fg(p.strong).bg(p.accent_bg),
                            ));
                        }
                        hotspots.push(BufferHotspot::new(
                            name_start,
                            pad_end,
                            HotspotAction::DirectoryRow(idx),
                        ));
                    }
                }
                text.push('\n');
            }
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
        if self.view == DirectoryView::Detailed {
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
        } else {
            self.buffer.set_selected_rows(BTreeSet::new());
            self.buffer.set_cursor_row(None);
        }
    }

    pub fn ensure_cursor_visible(&mut self, height: u16) {
        let row = DIRECTORY_HEADER_LINES + self.cursor / self.grid_cols.max(1);
        self.buffer.ensure_logical_row_visible(row, height.max(1));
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
        self.type_ahead.clear();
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
        self.type_ahead.clear();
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

    /// Move the cursor by whole visual rows in compact multi-column view.
    pub fn move_cursor_rows(&mut self, rows: i32, extend: bool) {
        let cols = self.grid_cols.max(1) as i64;
        let delta = (i64::from(rows) * cols).clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32;
        self.move_cursor(delta, extend);
    }

    pub fn toggle_cursor(&mut self) {
        if self.cursor >= self.entries.len() {
            return;
        }
        self.type_ahead.clear();
        if !self.selected.remove(&self.cursor) {
            self.selected.insert(self.cursor);
        }
        self.anchor = Some(self.cursor);
        self.rebuild_buffer();
    }

    pub fn select_all(&mut self) -> usize {
        self.selected = (0..self.entries.len()).collect();
        if self.entries.is_empty() {
            self.cursor = 0;
            self.anchor = None;
        } else {
            self.cursor = self.cursor.min(self.entries.len() - 1);
            self.anchor = Some(self.cursor);
        }
        self.rebuild_buffer();
        self.selected.len()
    }

    pub fn invert_selection(&mut self) -> usize {
        let len = self.entries.len();
        let next: BTreeSet<usize> = if self.selected.is_empty() {
            (0..len).collect()
        } else {
            (0..len)
                .filter(|index| !self.selected.contains(index))
                .collect()
        };
        self.selected = next;
        if let Some(first) = self.selected.iter().next().copied() {
            self.cursor = first;
        } else if len > 0 {
            self.cursor = self.cursor.min(len - 1);
        } else {
            self.cursor = 0;
        }
        self.anchor = Some(self.cursor);
        self.rebuild_buffer();
        self.selected.len()
    }

    pub fn select_matching(&mut self, pattern: &str, regex: bool) -> Result<usize, String> {
        let compiled = if regex {
            Some(crate::pattern::Regex::new(pattern)?)
        } else {
            None
        };
        let mut selected = BTreeSet::new();
        for (index, entry) in self.entries.iter().enumerate() {
            let matches = if let Some(regex) = &compiled {
                regex.is_match(&entry.name)
            } else {
                crate::pattern::wildcard_match(pattern, &entry.name, true)
            };
            if matches {
                selected.insert(index);
            }
        }
        self.selected = selected;
        if let Some(first) = self.selected.iter().next().copied() {
            self.cursor = first;
            self.anchor = Some(first);
        } else if !self.entries.is_empty() {
            self.cursor = self.cursor.min(self.entries.len() - 1);
            self.anchor = None;
        } else {
            self.cursor = 0;
            self.anchor = None;
        }
        self.rebuild_buffer();
        Ok(self.selected.len())
    }

    pub fn clear_selection(&mut self) {
        self.type_ahead.clear();
        self.selected.clear();
        self.anchor = None;
        self.rebuild_buffer();
    }
}

/// Shortcuts for common locations: favorites, filesystem roots/drives and
/// recently visited directories. Entries are clickable directory-path
/// hotspots that the app can turn into a normal directory panel.
pub struct PlacesPanel {
    pub buffer: LogicalBuffer,
    pub entries: Vec<PathBuf>,
    favorites: Vec<PathBuf>,
    recent: Vec<PathBuf>,
    hovered: Option<PathBuf>,
}

pub fn system_roots() -> Vec<PathBuf> {
    #[cfg(windows)]
    {
        let mut roots = Vec::new();
        for letter in b'A'..=b'Z' {
            let root = PathBuf::from(format!("{}:\\", letter as char));
            if root.exists() {
                roots.push(root);
            }
        }
        roots
    }
    #[cfg(not(windows))]
    {
        let mut roots = vec![PathBuf::from("/")];
        if let Some(home) = std::env::var_os("HOME").map(PathBuf::from)
            && home.is_dir()
            && home != Path::new("/")
        {
            roots.push(home);
        }
        roots
    }
}

#[allow(clippy::too_many_arguments)]
fn append_place_section(
    text: &mut String,
    spans: &mut Vec<BufferSpan>,
    hotspots: &mut Vec<BufferHotspot>,
    entries: &mut Vec<PathBuf>,
    p: &ThemePalette,
    title: &str,
    items: &[PathBuf],
    empty_message: &str,
    hovered: Option<&Path>,
) {
    let start = text.chars().count();
    text.push_str(title);
    let end = text.chars().count();
    spans.push(BufferSpan::new(
        start,
        end,
        Style::new().fg(p.accent).bold(),
    ));
    text.push('\n');
    if items.is_empty() {
        text.push_str("  ");
        text.push_str(empty_message);
        text.push('\n');
        return;
    }
    for item in items {
        text.push_str("  ");
        let line_start = text.chars().count();
        let display = item.display().to_string();
        text.push_str(&display);
        let line_end = text.chars().count();
        text.push('\n');
        let style = if hovered == Some(item.as_path()) {
            Style::new().fg(p.strong).bg(p.accent_bg).bold()
        } else {
            Style::new().fg(p.text).underline()
        };
        spans.push(BufferSpan::new(line_start, line_end, style));
        hotspots.push(BufferHotspot::new(
            line_start,
            line_end,
            HotspotAction::DirectoryPath(item.clone()),
        ));
        entries.push(item.clone());
    }
}

impl PlacesPanel {
    pub fn new(favorites: &[PathBuf], recent: &[PathBuf]) -> Self {
        let mut buffer = LogicalBuffer::readonly();
        buffer.set_wrap(true);
        buffer.set_show_scrollbar(true);
        let mut panel = Self {
            buffer,
            entries: Vec::new(),
            favorites: favorites.to_vec(),
            recent: recent.to_vec(),
            hovered: None,
        };
        panel.rebuild(favorites, recent);
        panel
    }

    pub fn set_hovered_path(&mut self, path: Option<PathBuf>) {
        if self.hovered != path {
            self.hovered = path;
            let favorites = self.favorites.clone();
            let recent = self.recent.clone();
            self.rebuild(&favorites, &recent);
        }
    }

    pub fn rebuild(&mut self, favorites: &[PathBuf], recent: &[PathBuf]) {
        self.favorites = favorites.to_vec();
        self.recent = recent.to_vec();
        let theme = palette();
        let p = theme.palette;
        let mut text = String::new();
        let mut spans = Vec::new();
        let mut hotspots = Vec::new();
        let mut entries = Vec::new();
        let hovered = self.hovered.as_deref();
        append_place_section(
            &mut text,
            &mut spans,
            &mut hotspots,
            &mut entries,
            &p,
            "Favorites",
            favorites,
            "(no favorites — run `fav` in a directory panel)",
            hovered,
        );
        let drives = system_roots();
        append_place_section(
            &mut text,
            &mut spans,
            &mut hotspots,
            &mut entries,
            &p,
            "Drives",
            &drives,
            "(no drives found)",
            hovered,
        );
        append_place_section(
            &mut text,
            &mut spans,
            &mut hotspots,
            &mut entries,
            &p,
            "Recent",
            recent,
            "(no recent directories yet)",
            hovered,
        );
        let view_row = self.buffer.view_row();
        self.buffer.set_text(&text);
        self.buffer.set_spans(spans);
        self.buffer.set_hotspots(hotspots);
        self.buffer.set_view_row(view_row);
        self.entries = entries;
    }
}

pub struct EditorPanel {
    /// `None` for an untitled in-memory buffer created by `edit`.
    pub path: Option<PathBuf>,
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
        buffer.set_wrap(true);
        buffer.set_text(&text);
        buffer.set_cursor(0);
        Ok(Self {
            path: Some(path),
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
        buffer.set_wrap(true);
        buffer.set_text("");
        Ok(Self {
            path: Some(path),
            buffer,
            saved_text: String::new(),
            load_error: None,
        })
    }

    /// Create a new empty, untitled editor buffer without touching disk.
    pub fn new_untitled() -> Self {
        let mut buffer = LogicalBuffer::editable(false);
        buffer.set_wrap(true);
        buffer.set_text("");
        Self {
            path: None,
            buffer,
            saved_text: String::new(),
            load_error: None,
        }
    }

    /// Jump to a 1-based line and character column and reveal the match. When
    /// `match_len` is given the matched range is selected in the buffer.
    pub fn goto_line_column(&mut self, line: u64, column: u64, match_len: Option<usize>) {
        let text = self.buffer.text().to_string();
        let chars: Vec<char> = text.chars().collect();
        let target_line = line.max(1);
        let mut start = 0usize;
        let mut current_line = 1u64;
        while current_line < target_line {
            match chars[start..].iter().position(|ch| *ch == '\n') {
                Some(offset) => {
                    start += offset + 1;
                    current_line += 1;
                }
                None => {
                    start = chars.len();
                    break;
                }
            }
        }
        let line_end = chars[start..]
            .iter()
            .position(|ch| *ch == '\n')
            .map(|offset| start + offset)
            .unwrap_or(chars.len());
        let column_index = (column.max(1) as usize - 1).min(line_end.saturating_sub(start));
        let cursor = (start + column_index).min(chars.len());
        let end = (cursor + match_len.unwrap_or(0))
            .min(line_end)
            .min(chars.len());
        if end > cursor {
            self.buffer.reveal_range(cursor, end);
        } else {
            self.buffer.reveal_range(cursor, cursor);
        }
    }

    pub fn is_dirty(&self) -> bool {
        self.buffer.text() != self.saved_text
    }

    pub fn save(&mut self) -> Result<(), String> {
        let Some(path) = self.path.clone() else {
            return Err("untitled buffer has no file path".into());
        };
        let text = self.buffer.text().to_string();
        std::fs::write(&path, text.as_bytes())
            .map_err(|e| format!("save {}: {e}", path.display()))?;
        self.saved_text = text;
        self.load_error = None;
        Ok(())
    }

    pub fn save_as(&mut self, path: impl AsRef<Path>) -> Result<(), String> {
        let path = path.as_ref().to_path_buf();
        let text = self.buffer.text().to_string();
        std::fs::write(&path, text.as_bytes())
            .map_err(|e| format!("save {}: {e}", path.display()))?;
        self.path = Some(path);
        self.saved_text = text;
        self.load_error = None;
        Ok(())
    }

    pub fn file_name(&self) -> String {
        match &self.path {
            Some(path) => path
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| path.display().to_string()),
            None => "untitled".into(),
        }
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
        output.set_wrap(true);
        output.set_text(
            "Engawa shared Scheme REPL (Steel).\nDefine procedures with (define (name ...) ...), then type their names in any command bar.\n",
        );
        let mut input = LogicalBuffer::editable(true);
        input.set_wrap(true);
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

/// Static text output panel (for external command results and similar output).
pub struct OutputPanel {
    pub title: String,
    pub buffer: LogicalBuffer,
}

impl OutputPanel {
    pub fn new(title: String, text: String) -> Self {
        let mut buffer = LogicalBuffer::readonly();
        buffer.set_wrap(true);
        let clean = crate::terminal::sanitize_terminal_text(&text);
        buffer.set_text(&clean);
        Self { title, buffer }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PreviewMode {
    Follow,
    Pin,
    Manual,
}

impl PreviewMode {
    pub fn label(self) -> &'static str {
        match self {
            PreviewMode::Follow => "Follow",
            PreviewMode::Pin => "Pin",
            PreviewMode::Manual => "Manual",
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            PreviewMode::Follow => "follow",
            PreviewMode::Pin => "pin",
            PreviewMode::Manual => "manual",
        }
    }

    pub fn parse(value: &str) -> Self {
        match value.trim().to_ascii_lowercase().as_str() {
            "pin" | "pinned" => PreviewMode::Pin,
            "manual" => PreviewMode::Manual,
            _ => PreviewMode::Follow,
        }
    }
}

type PreviewSignature = (PathBuf, bool, u64, u64);

pub struct PreviewPanel {
    pub mode: PreviewMode,
    pub path: Option<PathBuf>,
    pub follow_source: Option<crate::layout::PanelId>,
    pub buffer: LogicalBuffer,
    signature: Option<PreviewSignature>,
}

impl PreviewPanel {
    pub fn new() -> Self {
        Self::with_state(PreviewMode::Follow, None, None)
    }

    pub fn with_state(
        mode: PreviewMode,
        path: Option<PathBuf>,
        follow_source: Option<crate::layout::PanelId>,
    ) -> Self {
        let mut buffer = LogicalBuffer::readonly();
        buffer.set_wrap(true);
        buffer.set_show_scrollbar(true);
        let mut panel = Self {
            mode,
            path,
            follow_source,
            buffer,
            signature: None,
        };
        panel.signature = panel.path.as_deref().and_then(preview_signature);
        panel.render(false);
        panel
    }

    fn signature_for_path(&self) -> Option<PreviewSignature> {
        self.path.as_deref().and_then(preview_signature)
    }

    pub fn update_path(&mut self, path: Option<PathBuf>) -> bool {
        if self.path == path {
            return false;
        }
        self.path = path;
        self.signature = self.signature_for_path();
        self.render(false);
        true
    }

    pub fn refresh_if_changed(&mut self) -> bool {
        let current = self.signature_for_path();
        if current == self.signature {
            return false;
        }
        self.signature = current;
        self.render(true);
        true
    }

    pub fn set_manual_path(&mut self, path: PathBuf) -> bool {
        let changed = self.mode != PreviewMode::Manual || self.path.as_ref() != Some(&path);
        self.mode = PreviewMode::Manual;
        self.path = Some(path);
        self.signature = self.signature_for_path();
        if changed {
            self.render(false);
        }
        changed
    }

    pub fn render_header(&self) -> String {
        let mode = self.mode.label();
        match &self.path {
            Some(path) => format!("mode: {mode}\npath: {}\n", path.display()),
            None => format!("mode: {mode}\npath: -\n"),
        }
    }

    fn render(&mut self, preserve_scroll: bool) {
        let previous_row = self.buffer.view_row();
        let text = render_preview_text(self.mode, self.path.as_deref());
        self.buffer.set_text(&text);
        if preserve_scroll {
            self.buffer.set_view_row(previous_row);
        } else {
            self.buffer.set_view_row(0);
        }
    }
}

impl Default for PreviewPanel {
    fn default() -> Self {
        Self::new()
    }
}

fn preview_signature(path: &Path) -> Option<PreviewSignature> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) => Some((
            path.to_path_buf(),
            true,
            meta.len(),
            meta.modified()
                .ok()
                .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|duration| duration.as_secs())
                .unwrap_or(0),
        )),
        Err(_) => Some((path.to_path_buf(), false, 0, 0)),
    }
}

const PREVIEW_LIMIT: u64 = 256 * 1024;
const PREVIEW_HEX_LIMIT: usize = 2048;

fn render_preview_text(mode: PreviewMode, path: Option<&Path>) -> String {
    use std::io::Read;
    let mut out = String::new();
    out.push_str(&format!("mode: {}\n", mode.label()));
    let Some(path) = path else {
        out.push_str("path: -\n\n");
        out.push_str(
            "No item selected.\n\nSelect an entry in a Directory, File Set, or Search panel to follow it, or use `pin` / drop a file here.\n",
        );
        return out;
    };
    out.push_str(&format!("path: {}\n", path.display()));
    let meta = match std::fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(err) => {
            out.push_str(&format!("\n(missing or unreadable: {err})\n"));
            return out;
        }
    };
    let modified = meta
        .modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| format_unix_time(duration.as_secs()))
        .unwrap_or_else(|| "-".into());
    if meta.file_type().is_symlink() {
        out.push_str(&format!(
            "type: symbolic link\nsize: {} byte(s)\nmodified: {modified}\n",
            meta.len()
        ));
        match std::fs::read_link(path) {
            Ok(target) => out.push_str(&format!("target: {}\n\n", target.display())),
            Err(err) => out.push_str(&format!("target: (unreadable: {err})\n\n")),
        }
        out.push_str("(links are shown as links and not followed)\n");
        return out;
    }
    if meta.is_dir() {
        out.push_str(&format!("type: directory\nmodified: {modified}\n"));
        match std::fs::read_dir(path) {
            Ok(read) => {
                let mut entries: Vec<DirEntry> = read
                    .filter_map(Result::ok)
                    .map(|entry| {
                        let path = entry.path();
                        let file_type = entry.file_type().ok();
                        let metadata = entry.metadata().ok();
                        DirEntry {
                            name: entry.file_name().to_string_lossy().to_string(),
                            path,
                            is_dir: file_type.map(|t| t.is_dir()).unwrap_or(false),
                            is_symlink: file_type.map(|t| t.is_symlink()).unwrap_or(false),
                            size: metadata.as_ref().map(|m| m.len()).unwrap_or(0),
                            modified: metadata
                                .and_then(|m| m.modified().ok())
                                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                                .map(|d| d.as_secs())
                                .unwrap_or(0),
                        }
                    })
                    .collect();
                entries.sort_by(|a, b| {
                    b.is_dir
                        .cmp(&a.is_dir)
                        .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
                });
                let dirs = entries.iter().filter(|entry| entry.is_dir).count();
                let files = entries.len().saturating_sub(dirs);
                out.push_str(&format!(
                    "entries: {} ({} dir, {} file)\n\n",
                    entries.len(),
                    dirs,
                    files
                ));
                for entry in entries.iter().take(100) {
                    let suffix = if entry.is_dir { "/" } else { "" };
                    let suffix = if entry.is_symlink { "@" } else { suffix };
                    if entry.is_dir {
                        out.push_str(&format!("{}{}\n", entry.name, suffix));
                    } else {
                        out.push_str(&format!(
                            "{}{}  {}\n",
                            entry.name,
                            suffix,
                            format_size(entry.size)
                        ));
                    }
                }
                if entries.len() > 100 {
                    out.push_str(&format!("… {} more entries\n", entries.len() - 100));
                }
            }
            Err(err) => out.push_str(&format!("(cannot read directory: {err})\n")),
        }
        return out;
    }
    if !meta.is_file() {
        out.push_str("type: unsupported file type\n");
        return out;
    }
    out.push_str(&format!(
        "type: file\nsize: {} ({})\nmodified: {modified}\n",
        meta.len(),
        format_size(meta.len())
    ));
    let mut file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(err) => {
            out.push_str(&format!("\n(cannot open: {err})\n"));
            return out;
        }
    };
    let extension = path
        .extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| ext.to_ascii_lowercase())
        .unwrap_or_default();
    let read_limit = if extension == "zip" && meta.len() <= 32 * 1024 * 1024 {
        meta.len().max(1)
    } else {
        PREVIEW_LIMIT
    };
    let mut bytes = Vec::new();
    if let Err(err) = file.by_ref().take(read_limit + 1).read_to_end(&mut bytes) {
        out.push_str(&format!("\n(read error: {err})\n"));
        return out;
    }
    let truncated = bytes.len() as u64 > read_limit;
    if truncated {
        bytes.truncate(read_limit as usize);
    }
    let binary =
        bytes.iter().take(4096).any(|byte| *byte == 0) || std::str::from_utf8(&bytes).is_err();
    out.push('\n');
    if extension == "zip"
        && let Some(entries) = parse_zip_entries(&bytes)
    {
        out.push_str("--- zip archive ---\n");
        out.push_str(&format!("entries: {}\n\n", entries.len()));
        for (name, size, is_dir) in entries.iter().take(200) {
            if *is_dir {
                out.push_str(&format!("d  {name}\n"));
            } else {
                out.push_str(&format!("   {}  {name}\n", format_size(*size)));
            }
        }
        if entries.len() > 200 {
            out.push_str(&format!("… {} more entries\n", entries.len() - 200));
        }
        return out;
    }
    if let Some((format, width, height)) = image_metadata(&extension, &bytes) {
        out.push_str("--- image ---\n");
        out.push_str(&format!(
            "format: {format}\ndimensions: {width} x {height}\n"
        ));
        return out;
    }
    if !binary && !truncated {
        let text = String::from_utf8_lossy(&bytes);
        if matches!(extension.as_str(), "json" | "jsonc" | "geojson")
            && let Some(pretty) = format_json(&text)
        {
            out.push_str("--- json ---\n");
            out.push_str(&pretty);
            if !pretty.ends_with('\n') {
                out.push('\n');
            }
            return out;
        }
        if matches!(extension.as_str(), "csv" | "tsv" | "tab") {
            let delimiter = if extension == "csv" {
                if text.lines().next().is_some_and(|line| line.contains(';'))
                    && !text.lines().next().is_some_and(|line| line.contains(','))
                {
                    ';'
                } else {
                    ','
                }
            } else {
                '\t'
            };
            if let Some(table) = format_delimited_table(&text, delimiter) {
                out.push_str("--- table ---\n");
                out.push_str(&table);
                if !table.ends_with('\n') {
                    out.push('\n');
                }
                return out;
            }
        }
    }
    if binary {
        out.push_str("--- hex dump ---\n");
        for (row, chunk) in bytes.chunks(16).take(PREVIEW_HEX_LIMIT / 16).enumerate() {
            let offset = row * 16;
            let hex: Vec<String> = chunk.iter().map(|byte| format!("{byte:02x}")).collect();
            let ascii: String = chunk
                .iter()
                .map(|byte| {
                    if (0x20..=0x7e).contains(byte) {
                        *byte as char
                    } else {
                        '.'
                    }
                })
                .collect();
            out.push_str(&format!("{offset:08x}  {:<47}  {ascii}\n", hex.join(" ")));
        }
        if bytes.len() > PREVIEW_HEX_LIMIT {
            out.push_str(&format!(
                "… hex preview truncated at {PREVIEW_HEX_LIMIT} of {} byte(s)\n",
                meta.len()
            ));
        }
    } else {
        let text = String::from_utf8_lossy(&bytes);
        out.push_str(&text);
        if !text.ends_with('\n') {
            out.push('\n');
        }
        if truncated {
            out.push_str("\n… (truncated at 256 KiB)\n");
        }
    }
    out
}

fn parse_zip_entries(data: &[u8]) -> Option<Vec<(String, u64, bool)>> {
    if data.len() < 22 {
        return None;
    }
    let search_start = data.len().saturating_sub(22 + 65_535);
    let mut eocd = None;
    for pos in (search_start..=data.len() - 22).rev() {
        if data[pos..pos + 4] == [0x50, 0x4b, 0x05, 0x06] {
            eocd = Some(pos);
            break;
        }
    }
    let eocd = eocd?;
    let total = u16::from_le_bytes([data[eocd + 10], data[eocd + 11]]) as usize;
    let central_offset = u32::from_le_bytes([
        data[eocd + 16],
        data[eocd + 17],
        data[eocd + 18],
        data[eocd + 19],
    ]) as usize;
    if total == 0 {
        return Some(Vec::new());
    }
    if central_offset >= data.len() {
        return None;
    }
    let mut entries = Vec::with_capacity(total.min(4096));
    let mut pos = central_offset;
    for _ in 0..total {
        if pos + 46 > data.len() || data[pos..pos + 4] != [0x50, 0x4b, 0x01, 0x02] {
            break;
        }
        let uncompressed = u32::from_le_bytes([
            data[pos + 24],
            data[pos + 25],
            data[pos + 26],
            data[pos + 27],
        ]) as u64;
        let name_len = u16::from_le_bytes([data[pos + 28], data[pos + 29]]) as usize;
        let extra_len = u16::from_le_bytes([data[pos + 30], data[pos + 31]]) as usize;
        let comment_len = u16::from_le_bytes([data[pos + 32], data[pos + 33]]) as usize;
        let name_start = pos + 46;
        let name_end = name_start.saturating_add(name_len);
        if name_end > data.len() {
            break;
        }
        let name = String::from_utf8_lossy(&data[name_start..name_end]).to_string();
        let is_dir = name.ends_with('/');
        entries.push((name, uncompressed, is_dir));
        pos = name_end
            .saturating_add(extra_len)
            .saturating_add(comment_len);
    }
    if entries.is_empty() {
        None
    } else {
        Some(entries)
    }
}

fn image_metadata(extension: &str, data: &[u8]) -> Option<(&'static str, u32, u32)> {
    if data.len() >= 24
        && data[..8] == [137, 80, 78, 71, 13, 10, 26, 10]
        && &data[12..16] == b"IHDR"
    {
        let width = u32::from_be_bytes([data[16], data[17], data[18], data[19]]);
        let height = u32::from_be_bytes([data[20], data[21], data[22], data[23]]);
        return Some(("PNG", width, height));
    }
    if data.len() >= 10 && (&data[..6] == b"GIF87a" || &data[..6] == b"GIF89a") {
        let width = u16::from_le_bytes([data[6], data[7]]) as u32;
        let height = u16::from_le_bytes([data[8], data[9]]) as u32;
        return Some(("GIF", width, height));
    }
    if data.len() >= 26 && &data[..2] == b"BM" {
        let width = i32::from_le_bytes([data[18], data[19], data[20], data[21]]).unsigned_abs();
        let height = i32::from_le_bytes([data[22], data[23], data[24], data[25]]).unsigned_abs();
        return Some(("BMP", width, height));
    }
    if data.len() >= 4 && data[..2] == [0xff, 0xd8] {
        let mut pos = 2usize;
        while pos + 9 < data.len() {
            if data[pos] != 0xff {
                pos += 1;
                continue;
            }
            let mut marker_pos = pos + 1;
            while marker_pos < data.len() && data[marker_pos] == 0xff {
                marker_pos += 1;
            }
            if marker_pos >= data.len() {
                break;
            }
            let marker = data[marker_pos];
            if matches!(marker, 0xd8 | 0xd9 | 0x01 | 0xd0..=0xd7) {
                pos = marker_pos + 1;
                continue;
            }
            if marker_pos + 9 >= data.len() {
                break;
            }
            let segment_len =
                u16::from_be_bytes([data[marker_pos + 1], data[marker_pos + 2]]) as usize;
            if segment_len < 2 {
                break;
            }
            if matches!(
                marker,
                0xc0 | 0xc1
                    | 0xc2
                    | 0xc3
                    | 0xc5
                    | 0xc6
                    | 0xc7
                    | 0xc9
                    | 0xca
                    | 0xcb
                    | 0xcd
                    | 0xce
                    | 0xcf
            ) {
                let height =
                    u16::from_be_bytes([data[marker_pos + 4], data[marker_pos + 5]]) as u32;
                let width = u16::from_be_bytes([data[marker_pos + 6], data[marker_pos + 7]]) as u32;
                return Some(("JPEG", width, height));
            }
            pos = marker_pos + 1 + segment_len;
        }
    }
    if matches!(extension, "webp")
        && data.len() >= 30
        && &data[..4] == b"RIFF"
        && &data[8..12] == b"WEBP"
    {
        // Basic VP8/VP8L/VP8X dimension extraction.
        return match &data[12..16] {
            b"VP8X" if data.len() >= 30 => {
                let width = 1 + (u32::from_le_bytes([data[24], data[25], data[26], 0]) & 0xff_ffff);
                let height =
                    1 + (u32::from_le_bytes([data[27], data[28], data[29], 0]) & 0xff_ffff);
                Some(("WebP", width, height))
            }
            b"VP8 " if data.len() >= 30 => {
                let width = u16::from_le_bytes([data[26], data[27]]) as u32 & 0x3fff;
                let height = u16::from_le_bytes([data[28], data[29]]) as u32 & 0x3fff;
                Some(("WebP", width, height))
            }
            b"VP8L" if data.len() >= 25 => {
                let bits = u32::from_le_bytes([data[21], data[22], data[23], data[24]]);
                let width = 1 + (bits & 0x3fff);
                let height = 1 + ((bits >> 14) & 0x3fff);
                Some(("WebP", width, height))
            }
            _ => None,
        };
    }
    None
}

fn format_json(input: &str) -> Option<String> {
    let mut out = String::new();
    let mut indent = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    let mut stack = Vec::new();
    let mut tokens = 0usize;
    let push_indent = |out: &mut String, indent: usize| {
        for _ in 0..indent {
            out.push_str("  ");
        }
    };
    for ch in input.chars() {
        if in_string {
            out.push(ch);
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }
        match ch {
            '"' => {
                in_string = true;
                tokens += 1;
                out.push('"');
            }
            '{' | '[' => {
                tokens += 1;
                out.push(ch);
                indent += 1;
                stack.push(ch);
                out.push('\n');
                push_indent(&mut out, indent);
            }
            '}' | ']' => {
                let expected = if ch == '}' { '{' } else { '[' };
                if stack.pop() != Some(expected) {
                    return None;
                }
                indent = indent.saturating_sub(1);
                while out.ends_with(' ') {
                    out.pop();
                }
                if !out.ends_with('\n') {
                    out.push('\n');
                }
                push_indent(&mut out, indent);
                out.push(ch);
                tokens += 1;
            }
            ',' => {
                while out.ends_with(' ') {
                    out.pop();
                }
                out.push(',');
                out.push('\n');
                push_indent(&mut out, indent);
            }
            ':' => {
                out.push_str(": ");
            }
            ch if ch.is_whitespace() => {}
            ch => {
                tokens += 1;
                out.push(ch);
            }
        }
    }
    if in_string || !stack.is_empty() || tokens == 0 {
        return None;
    }
    Some(out)
}

fn parse_delimited_line(line: &str, delimiter: char) -> Vec<String> {
    let mut cells = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;
    let mut chars = line.chars().peekable();
    while let Some(ch) = chars.next() {
        if in_quotes {
            if ch == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    current.push('"');
                } else {
                    in_quotes = false;
                }
            } else {
                current.push(ch);
            }
        } else if ch == '"' && current.trim().is_empty() {
            current.clear();
            in_quotes = true;
        } else if ch == delimiter {
            cells.push(current.trim().to_string());
            current.clear();
        } else {
            current.push(ch);
        }
    }
    cells.push(current.trim().to_string());
    cells
}

fn format_delimited_table(text: &str, delimiter: char) -> Option<String> {
    let lines: Vec<&str> = text
        .lines()
        .map(|line| line.trim_end_matches('\r'))
        .filter(|line| !line.trim().is_empty())
        .collect();
    if lines.is_empty() {
        return None;
    }
    let rows: Vec<Vec<String>> = lines
        .iter()
        .take(200)
        .map(|line| parse_delimited_line(line, delimiter))
        .collect();
    let columns = rows.iter().map(Vec::len).max().unwrap_or(0).min(8);
    if columns == 0 || (columns == 1 && rows.len() == 1 && delimiter != '\t') {
        return None;
    }
    let mut widths = vec![0usize; columns];
    for row in &rows {
        for (index, cell) in row.iter().take(columns).enumerate() {
            widths[index] = widths[index].max(usize::from(text_width(cell)).min(32));
        }
    }
    let mut out = String::new();
    for (row_index, row) in rows.iter().enumerate() {
        let mut line = String::new();
        for (index, width) in widths.iter().enumerate() {
            if index > 0 {
                line.push_str(" │ ");
            }
            let cell = row.get(index).map(String::as_str).unwrap_or("");
            let mut clipped = String::new();
            let mut used = 0usize;
            for ch in cell.chars() {
                let w = usize::from(text_width(&ch.to_string()));
                if used + w > *width {
                    break;
                }
                used += w;
                clipped.push(ch);
            }
            line.push_str(&clipped);
            for _ in used..*width {
                line.push(' ');
            }
        }
        while line.ends_with(' ') {
            line.pop();
        }
        out.push_str(line.trim_end());
        out.push('\n');
        if row_index == 0 && rows.len() > 1 {
            let total = widths.iter().sum::<usize>() + widths.len().saturating_sub(1) * 3;
            out.push_str(&"─".repeat(total));
            out.push('\n');
        }
    }
    if lines.len() > 200 {
        out.push_str(&format!("… {} more row(s)\n", lines.len() - 200));
    }
    Some(out)
}

pub struct HelpItem {
    pub name: String,
    pub summary: String,
    pub needs_selection: bool,
    pub destructive: bool,
    pub asynchronous: bool,
}

/// Shared searchable command discovery panel. It lists contextual metadata
/// catalog entries plus user-defined Scheme procedures and executes the
/// selected command in the context from which Help was opened.
pub struct HelpPanel {
    pub scope: CommandContext,
    pub target_context: InvocationContext,
    pub filter: String,
    pub entries: Vec<HelpItem>,
    pub selected: usize,
    pub user_commands: Vec<String>,
    pub shortcuts: BTreeMap<String, Vec<String>>,
    pub buffer: LogicalBuffer,
}

impl HelpPanel {
    pub fn new(
        scope: CommandContext,
        target_context: InvocationContext,
        user_commands: Vec<String>,
    ) -> Self {
        let mut buffer = LogicalBuffer::readonly();
        buffer.set_wrap(true);
        buffer.set_show_scrollbar(true);
        let mut panel = Self {
            scope,
            target_context,
            filter: String::new(),
            entries: Vec::new(),
            selected: 0,
            user_commands,
            shortcuts: BTreeMap::new(),
            buffer,
        };
        panel.rebuild();
        panel
    }

    pub fn with_shortcuts(mut self, shortcuts: BTreeMap<String, Vec<String>>) -> Self {
        self.shortcuts = shortcuts;
        self.rebuild();
        self
    }

    pub fn selected_name(&self) -> Option<String> {
        self.entries
            .get(self.selected)
            .map(|item| item.name.clone())
    }

    pub fn move_selection(&mut self, delta: i32) {
        if self.entries.is_empty() {
            self.selected = 0;
            return;
        }
        let max = self.entries.len().saturating_sub(1) as i32;
        self.selected = (self.selected as i32 + delta).clamp(0, max) as usize;
        self.rebuild();
    }

    pub fn set_selection(&mut self, index: usize) {
        if self.entries.is_empty() {
            self.selected = 0;
        } else {
            self.selected = index.min(self.entries.len() - 1);
        }
        self.rebuild();
    }

    pub fn push_filter_char(&mut self, ch: char) {
        self.filter.push(ch);
        self.rebuild();
    }

    pub fn pop_filter(&mut self) {
        if self.filter.pop().is_some() {
            self.rebuild();
        }
    }

    pub fn clear_filter(&mut self) {
        if !self.filter.is_empty() {
            self.filter.clear();
            self.rebuild();
        }
    }

    pub fn rebuild(&mut self) {
        let theme = palette();
        let p = theme.palette;
        let needle = self.filter.to_lowercase();
        let mut entries = Vec::new();
        for meta in COMMAND_CATALOG
            .iter()
            .filter(|meta| meta.applies_to(self.scope))
        {
            if needle.is_empty()
                || meta.name.to_lowercase().contains(&needle)
                || meta.summary.to_lowercase().contains(&needle)
            {
                entries.push(HelpItem {
                    name: meta.name.to_string(),
                    summary: meta.summary.to_string(),
                    needs_selection: meta.needs_selection,
                    destructive: meta.destructive,
                    asynchronous: meta.asynchronous,
                });
            }
        }
        for name in &self.user_commands {
            if !entries.iter().any(|item| item.name == *name)
                && (needle.is_empty()
                    || name.to_lowercase().contains(&needle)
                    || "user-defined scheme command".contains(&needle))
            {
                entries.push(HelpItem {
                    name: name.clone(),
                    summary: "user-defined Scheme command".into(),
                    needs_selection: false,
                    destructive: false,
                    asynchronous: false,
                });
            }
        }
        self.entries = entries;
        if self.entries.is_empty() {
            self.selected = 0;
        } else {
            self.selected = self.selected.min(self.entries.len() - 1);
        }
        let mut text = String::new();
        let mut spans = Vec::new();
        let mut hotspots = Vec::new();
        if self.entries.is_empty() {
            let message = if self.filter.is_empty() {
                "(no contextual commands)"
            } else {
                "(no matching commands)"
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
            for (index, item) in self.entries.iter().enumerate() {
                let line_start = text.chars().count();
                let name_start = line_start;
                text.push_str(&item.name);
                let name_end = text.chars().count();
                text.push_str(&format!(
                    "{:<width$}",
                    "",
                    width = 12usize.saturating_sub(item.name.chars().count())
                ));
                text.push_str(&item.summary);
                let mut flags = String::new();
                if item.needs_selection {
                    flags.push_str(" [selection]");
                }
                if item.destructive {
                    flags.push_str(" [destructive]");
                }
                if item.asynchronous {
                    flags.push_str(" [async]");
                }
                text.push_str(&flags);
                if let Some(shortcuts) = self.shortcuts.get(&item.name.to_ascii_lowercase())
                    && !shortcuts.is_empty()
                {
                    text.push_str(&format!("  ·  {}", shortcuts.join(", ")));
                }
                let line_end = text.chars().count();
                text.push('\n');
                spans.push(BufferSpan::new(
                    name_start,
                    name_end,
                    Style::new().fg(p.accent).bold(),
                ));
                if index == self.selected {
                    spans.push(BufferSpan::new(
                        line_start,
                        line_end,
                        Style::new().fg(p.strong).bg(p.selection_row).bold(),
                    ));
                }
                hotspots.push(BufferHotspot::new(
                    line_start,
                    line_end,
                    HotspotAction::HelpEntry(index),
                ));
            }
        }
        let prev_view_row = self.buffer.view_row();
        self.buffer.set_text(&text);
        self.buffer.set_spans(spans);
        self.buffer.set_hotspots(hotspots);
        self.buffer.set_view_row(prev_view_row);
        let height = self.buffer.last_content_height();
        if height > 0 && !self.entries.is_empty() {
            self.buffer
                .ensure_logical_row_visible(self.selected, height);
        }
    }
}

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

const PROPERTY_HASH_LIMIT: u64 = 8 * 1024 * 1024;
const PROPERTY_ENCODING_SAMPLE: usize = 64 * 1024;
const PROPERTY_MULTI_DETAIL_LIMIT: usize = 100;

fn property_time_secs(time: std::io::Result<std::time::SystemTime>) -> u64 {
    time.ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

fn property_permissions(meta: &std::fs::Metadata) -> String {
    let access = if meta.permissions().readonly() {
        "read-only"
    } else {
        "writable"
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        format!("{} ({:04o})", access, meta.permissions().mode() & 0o7777)
    }
    #[cfg(not(unix))]
    {
        access.to_string()
    }
}

fn property_encoding(path: &Path, meta: &std::fs::Metadata) -> String {
    if meta.is_dir() {
        return "n/a (directory)".into();
    }
    if !meta.file_type().is_file() {
        return "n/a".into();
    }
    let mut file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(err) => return format!("error: {err}"),
    };
    let mut bytes = Vec::new();
    let truncated = meta.len() > PROPERTY_ENCODING_SAMPLE as u64;
    if let Err(err) = file
        .by_ref()
        .take(PROPERTY_ENCODING_SAMPLE as u64)
        .read_to_end(&mut bytes)
    {
        return format!("error: {err}");
    }
    if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        return "utf-8 (BOM)".into();
    }
    if bytes.starts_with(&[0xFF, 0xFE]) {
        return "utf-16le (BOM)".into();
    }
    if bytes.starts_with(&[0xFE, 0xFF]) {
        return "utf-16be (BOM)".into();
    }
    if bytes.iter().take(4096).any(|byte| *byte == 0) {
        return "binary".into();
    }
    let mut end = bytes.len();
    if truncated {
        for _ in 0..4 {
            if std::str::from_utf8(&bytes[..end]).is_ok() {
                break;
            }
            if end == 0 {
                break;
            }
            end -= 1;
        }
    }
    if std::str::from_utf8(&bytes[..end]).is_ok() {
        if truncated {
            "text (UTF-8 sample)".into()
        } else {
            "utf-8".into()
        }
    } else {
        "binary / non-UTF-8".into()
    }
}

fn property_hash(path: &Path, meta: &std::fs::Metadata) -> String {
    if !meta.file_type().is_file() {
        return if meta.is_dir() {
            "n/a (directory)".into()
        } else {
            "n/a".into()
        };
    }
    if meta.len() > PROPERTY_HASH_LIMIT {
        return format!(
            "not computed (file is {}; limit {})",
            format_size(meta.len()),
            format_size(PROPERTY_HASH_LIMIT)
        );
    }
    let control = fs_ops::TaskControl::new();
    match fs_ops::hash_file_with_progress(path, &control, &mut |_| {}) {
        Ok(hash) => hash,
        Err(err) => format!("error: {err}"),
    }
}

fn property_git_repository(path: &Path) -> Option<PathBuf> {
    let mut current = if path.is_dir() {
        Some(path)
    } else {
        path.parent()
    };
    while let Some(dir) = current {
        if dir.join(".git").exists() {
            return Some(dir.to_path_buf());
        }
        current = dir.parent();
    }
    None
}

fn property_entry_summary(path: &Path) -> (String, u64, u64) {
    match std::fs::symlink_metadata(path) {
        Ok(meta) => {
            let file_type = meta.file_type();
            let kind = if file_type.is_symlink() {
                "symlink"
            } else if file_type.is_dir() {
                "directory"
            } else if file_type.is_file() {
                "file"
            } else {
                "other"
            };
            let modified = property_time_secs(meta.modified());
            let size = if file_type.is_dir() { 0 } else { meta.len() };
            (kind.to_string(), size, modified)
        }
        Err(_) => ("missing".into(), 0, 0),
    }
}

/// Metadata inspector for a snapshot of file paths. Directories are never
/// recursively sized or hashed; large files skip content hashing above a small
/// bounded limit so opening a Properties panel stays responsive.
pub struct PropertiesPanel {
    pub paths: Vec<PathBuf>,
    pub buffer: LogicalBuffer,
}

impl PropertiesPanel {
    pub fn new(paths: Vec<PathBuf>) -> Self {
        let mut buffer = LogicalBuffer::readonly();
        buffer.set_wrap(true);
        buffer.set_show_scrollbar(true);
        let mut panel = Self { paths, buffer };
        panel.rebuild();
        panel
    }

    pub fn refresh(&mut self) {
        self.rebuild();
    }

    pub fn rebuild(&mut self) {
        let p = palette().palette;
        let mut text = String::new();
        let mut spans = Vec::new();
        if self.paths.is_empty() {
            text.push_str("(no items selected)\n");
        } else if self.paths.len() == 1 {
            let path = &self.paths[0];
            text.push_str(&format!("path: {}\n", path.display()));
            match std::fs::symlink_metadata(path) {
                Err(err) => {
                    let start = text.chars().count();
                    text.push_str(&format!("status: missing or unreadable ({err})\n"));
                    let end = text.chars().count().saturating_sub(1);
                    spans.push(BufferSpan::new(start, end, Style::new().fg(p.error)));
                }
                Ok(meta) => {
                    let file_type = meta.file_type();
                    let kind = if file_type.is_symlink() {
                        "symlink"
                    } else if file_type.is_dir() {
                        "directory"
                    } else if file_type.is_file() {
                        "file"
                    } else {
                        "other"
                    };
                    text.push_str(&format!("type: {kind}\n"));
                    if file_type.is_dir() {
                        text.push_str("size: n/a (directory; recursive size not computed)\n");
                    } else {
                        text.push_str(&format!(
                            "size: {} ({})\n",
                            meta.len(),
                            format_size(meta.len())
                        ));
                    }
                    text.push_str(&format!(
                        "created: {}\nmodified: {}\npermissions: {}\n",
                        format_unix_time(property_time_secs(meta.created())),
                        format_unix_time(property_time_secs(meta.modified())),
                        property_permissions(&meta)
                    ));
                    if file_type.is_symlink() {
                        match std::fs::read_link(path) {
                            Ok(target) => {
                                text.push_str(&format!("link target: {}\n", target.display()))
                            }
                            Err(err) => text.push_str(&format!("link target: (error: {err})\n")),
                        }
                    }
                    text.push_str(&format!("encoding: {}\n", property_encoding(path, &meta)));
                    text.push_str(&format!("hash: {}\n", property_hash(path, &meta)));
                    match property_git_repository(path) {
                        Some(root) => text.push_str(&format!("repository: {}\n", root.display())),
                        None => text.push_str("repository: (not in a Git repository)\n"),
                    }
                }
            }
        } else {
            let mut files = 0usize;
            let mut dirs = 0usize;
            let mut links = 0usize;
            let mut missing = 0usize;
            let mut total_size = 0u64;
            for path in &self.paths {
                let (kind, size, _) = property_entry_summary(path);
                match kind.as_str() {
                    "file" => {
                        files += 1;
                        total_size = total_size.saturating_add(size);
                    }
                    "directory" => dirs += 1,
                    "symlink" => links += 1,
                    _ => missing += 1,
                }
            }
            text.push_str(&format!(
                "items: {} · files: {} · directories: {} · symlinks: {} · missing: {}\n",
                self.paths.len(),
                files,
                dirs,
                links,
                missing
            ));
            text.push_str(&format!(
                "total size: {} ({} file byte(s), non-recursive)\n",
                format_size(total_size),
                total_size
            ));
            text.push_str("note: directory contents are not recursively sized\n\n");
            for (index, path) in self
                .paths
                .iter()
                .take(PROPERTY_MULTI_DETAIL_LIMIT)
                .enumerate()
            {
                let (kind, size, modified) = property_entry_summary(path);
                text.push_str(&format!("{}. {}\n", index + 1, path.display()));
                if kind == "missing" {
                    text.push_str("   status: missing or unreadable\n");
                } else {
                    text.push_str(&format!(
                        "   {kind} · {} · modified {}\n",
                        if kind == "directory" {
                            "size n/a".to_string()
                        } else {
                            format!("{} ({})", size, format_size(size))
                        },
                        format_unix_time(modified)
                    ));
                }
                text.push('\n');
            }
            if self.paths.len() > PROPERTY_MULTI_DETAIL_LIMIT {
                text.push_str(&format!(
                    "… {} more item(s)\n",
                    self.paths.len() - PROPERTY_MULTI_DETAIL_LIMIT
                ));
            }
        }
        let prev_view_row = self.buffer.view_row();
        self.buffer.set_text(&text);
        self.buffer.set_spans(spans);
        self.buffer.set_hotspots(Vec::new());
        self.buffer.set_view_row(prev_view_row);
    }
}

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
        assert_eq!(names, vec!["beta", ".hidden", "alpha.txt"]);
        assert!(panel.buffer.text().contains("alpha.txt"));
        assert!(panel.buffer.text().contains(".hidden"));
        // Dotfiles are shown by default and can be hidden with the toggle.
        panel.toggle_hidden();
        assert!(!panel.entries.iter().any(|e| e.name == ".hidden"));
        panel.toggle_hidden();
        assert!(panel.entries.iter().any(|e| e.name == ".hidden"));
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
        assert_eq!(panel.entries[2].name, "alpha.txt");
        // Buffer hotspot maps back to row 0.
        let mut screen = canvat::Buffer::new(200, 10);
        let mut view = screen.view();
        let theme = canvat::Theme::orange();
        panel.buffer.render(
            &mut view,
            canvat::Rect::new(0, 0, 200, 10),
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
        assert!(
            matches!(
                panel.buffer.hotspot_at(1, 0),
                Some(HotspotAction::DirectoryPath(_))
            ),
            "path row exposes clickable directory breadcrumbs"
        );
        assert_eq!(
            panel.buffer.hotspot_at(1, 1),
            Some(HotspotAction::DirectoryRow(0))
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn directory_path_breadcrumbs_cover_ancestors_and_hover() {
        let dir = temp_dir("crumbs");
        let nested = dir.join("alpha").join("beta");
        std::fs::create_dir_all(&nested).unwrap();
        let mut panel = DirectoryPanel::open(&nested);
        let display = nested.display().to_string();
        assert_eq!(panel.buffer.line(0), Some(display.as_str()));
        let total = display.chars().count();
        let segments = panel.path_segments.clone();
        assert!(segments.len() >= 3);
        assert_eq!(segments.first().unwrap().start, 0);
        assert_eq!(segments.last().unwrap().end, total);
        assert_eq!(segments.last().unwrap().path, nested);
        assert!(segments.iter().any(|s| s.path == dir));
        assert!(segments.iter().any(|s| s.path == nested.parent().unwrap()));
        for pair in segments.windows(2) {
            assert_eq!(pair[0].end, pair[1].start);
        }
        let theme = canvat::Theme::orange();
        let p = theme.palette;
        let width = (total as u16).saturating_add(8);
        let mut screen = canvat::Buffer::new(width, 10);
        let mut view = screen.view();
        panel.buffer.render(
            &mut view,
            canvat::Rect::new(0, 0, width, 10),
            &p,
            p.panel,
            true,
            0,
        );
        for segment in &segments {
            assert_eq!(
                panel.buffer.hotspot_at(segment.start as u16, 0),
                Some(HotspotAction::DirectoryPath(segment.path.clone()))
            );
        }
        let hovered = segments[1].clone();
        panel.set_hovered_path(Some(hovered.path.clone()));
        let style = panel
            .buffer
            .spans()
            .iter()
            .find(|s| s.start == hovered.start && s.end == hovered.end)
            .unwrap()
            .style;
        assert_eq!(style.bg, p.accent_bg);
        assert_eq!(style.fg, p.strong);
        panel.set_hovered_path(None);
        let plain = panel
            .buffer
            .spans()
            .iter()
            .find(|s| s.start == hovered.start && s.end == hovered.end)
            .unwrap()
            .style;
        assert_ne!(plain.bg, p.accent_bg);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn directory_compact_view_uses_columns_and_toggles_to_details() {
        let dir = temp_dir("compact");
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        for name in ["a.txt", "b.txt", "c.txt", "d.txt"] {
            std::fs::write(dir.join(name), b"x").unwrap();
        }
        let mut panel = DirectoryPanel::open(&dir);
        assert_eq!(panel.view, DirectoryView::Compact);
        panel.set_view_width(20);
        // max name width 5 + 2 gap => 3 columns at width 20.
        assert_eq!(panel.grid_cols, 3);
        let line1 = panel.buffer.line(1).unwrap().to_string();
        let line2 = panel.buffer.line(2).unwrap().to_string();
        assert!(line1.contains("sub"), "{line1:?}");
        assert!(line1.contains("a.txt"), "{line1:?}");
        assert!(line1.contains("b.txt"), "{line1:?}");
        assert!(line2.contains("c.txt"), "{line2:?}");
        assert!(line2.contains("d.txt"), "{line2:?}");
        assert!(!panel.buffer.text().contains("<DIR>"));
        // Compact cells map each grid column to its own directory row.
        let theme = canvat::Theme::orange();
        let path_rows = (dir.display().to_string().chars().count() as u16).div_ceil(20);
        let entry_y = path_rows;
        let mut screen = canvat::Buffer::new(20, entry_y + 2);
        let mut view = screen.view();
        panel.buffer.render(
            &mut view,
            canvat::Rect::new(0, 0, 20, entry_y + 2),
            &theme.palette,
            theme.palette.panel,
            true,
            0,
        );
        let grid_row = panel.buffer.line(1).unwrap().to_string();
        assert!(grid_row.starts_with("sub"), "{grid_row:?}");
        assert_eq!(
            panel.buffer.hotspot_at(0, entry_y),
            Some(HotspotAction::DirectoryRow(0))
        );
        let second_col = grid_row.find("a.txt").unwrap() as u16;
        assert_eq!(
            panel.buffer.hotspot_at(second_col, entry_y),
            Some(HotspotAction::DirectoryRow(1))
        );
        // Hover highlights an entry cell without selecting it.
        panel.set_hovered_entry(Some(1));
        assert!(
            panel
                .buffer
                .spans()
                .iter()
                .any(|span| span.style.bg == theme.palette.accent_bg)
        );
        panel.set_hovered_entry(None);
        assert!(
            !panel
                .buffer
                .spans()
                .iter()
                .any(|span| span.style.bg == theme.palette.accent_bg)
        );
        // Shift-click selects a range across compact cells.
        panel.click_row(0, false, false);
        panel.click_row(2, false, true);
        assert_eq!(panel.selection_or_cursor(), vec![0, 1, 2]);
        panel.clear_selection();
        // Toggle to detailed rows and back.
        assert_eq!(panel.toggle_view(), "detailed list");
        assert!(panel.buffer.text().contains("<DIR>"));
        assert!(panel.buffer.line(1).unwrap().contains("sub"));
        assert_eq!(panel.toggle_view(), "compact columns");
        assert!(!panel.buffer.text().contains("<DIR>"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn directory_type_ahead_jumps_to_matches() {
        let dir = temp_dir("typeahead");
        for name in ["apple.txt", "apricot.txt", "banana.txt"] {
            std::fs::write(dir.join(name), b"x").unwrap();
        }
        let mut panel = DirectoryPanel::open(&dir);
        assert!(panel.type_ahead('a', 0));
        assert_eq!(panel.cursor_entry().unwrap().name, "apple.txt");
        assert!(panel.type_ahead('p', 1));
        assert_eq!(panel.cursor_entry().unwrap().name, "apricot.txt");
        // Timeout starts a new search prefix.
        assert!(panel.type_ahead('b', 500));
        assert_eq!(panel.cursor_entry().unwrap().name, "banana.txt");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn directory_type_ahead_matches_prefix_and_substring() {
        let dir = temp_dir("typeahead-substring");
        for name in ["alpha.txt", "superman.txt", "zebra.txt"] {
            std::fs::write(dir.join(name), b"x").unwrap();
        }
        let mut panel = DirectoryPanel::open(&dir);
        assert!(panel.type_ahead('s', 0));
        assert_eq!(panel.cursor_entry().unwrap().name, "superman.txt");
        assert!(panel.type_ahead('m', 10));
        assert!(panel.type_ahead('a', 20));
        assert!(panel.type_ahead('n', 30));
        assert_eq!(panel.cursor_entry().unwrap().name, "superman.txt");
        assert_eq!(panel.type_ahead_query(), "sman");
        // A new burst can match a substring that does not start the name.
        assert!(panel.type_ahead('m', 500));
        assert!(panel.type_ahead('a', 510));
        assert_eq!(panel.cursor_entry().unwrap().name, "superman.txt");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn directory_async_load_polls_result() {
        let dir = temp_dir("async");
        std::fs::write(dir.join("later.txt"), b"x").unwrap();
        let mut panel = DirectoryPanel::open_deferred(&dir);
        assert!(panel.is_loading());
        assert!(panel.entries.is_empty());
        assert!(panel.buffer.text().contains("(loading...)"));
        panel.ensure_load_started(None);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let mut changed = false;
        while std::time::Instant::now() < deadline {
            if panel.poll_load() {
                changed = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(changed, "background loader should finish");
        assert!(!panel.is_loading());
        assert_eq!(panel.entries.len(), 1);
        assert_eq!(panel.entries[0].name, "later.txt");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn directory_history_supports_back_forward_and_persistence() {
        let dir = temp_dir("history");
        let first = dir.join("first");
        let second = dir.join("second");
        std::fs::create_dir_all(&first).unwrap();
        std::fs::create_dir_all(&second).unwrap();
        let mut panel = DirectoryPanel::open(&dir);
        panel.set_path(&first);
        panel.set_path(&second);
        assert!(panel.can_go_back());
        assert!(panel.go_back());
        assert_eq!(panel.path, first);
        assert!(panel.can_go_forward());
        assert!(panel.go_forward());
        assert_eq!(panel.path, second);
        let state = panel.persistence_state();
        let mut restored = DirectoryPanel::open(&second);
        restored.apply_persistence_state(&state);
        assert!(restored.go_back());
        assert_eq!(restored.path, first);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn directory_history_restores_selection_and_scroll_per_panel() {
        let dir = temp_dir("history-position");
        let child = dir.join("child");
        std::fs::create_dir_all(&child).unwrap();
        for index in 0..40 {
            std::fs::write(dir.join(format!("file-{index:02}.txt")), b"x").unwrap();
        }
        for name in ["child-a.txt", "child-b.txt", "child-c.txt"] {
            std::fs::write(child.join(name), b"x").unwrap();
        }
        let mut panel = DirectoryPanel::open(&dir);
        panel.set_view(DirectoryView::Detailed);
        let target = panel
            .entries
            .iter()
            .position(|entry| entry.name == "file-20.txt")
            .unwrap();
        panel.click_row(target, false, false);
        panel.buffer.set_view_row(9);
        let parent_cursor = panel.cursor_path().unwrap();
        let parent_selected = panel.selected_paths();
        assert_eq!(panel.buffer.view_row(), 9);

        panel.set_path(&child);
        let child_target = panel
            .entries
            .iter()
            .position(|entry| entry.name == "child-b.txt")
            .unwrap();
        panel.click_row(child_target, false, false);
        panel.buffer.set_view_row(1);
        let child_cursor = panel.cursor_path().unwrap();
        let child_selected = panel.selected_paths();

        assert!(panel.go_back());
        assert_eq!(panel.path, dir);
        assert_eq!(panel.cursor_path(), Some(parent_cursor.clone()));
        assert_eq!(panel.selected_paths(), parent_selected);
        assert_eq!(panel.buffer.view_row(), 9);

        assert!(panel.go_forward());
        assert_eq!(panel.path, child);
        assert_eq!(panel.cursor_path(), Some(child_cursor));
        assert_eq!(panel.selected_paths(), child_selected);
        assert_eq!(panel.buffer.view_row(), 1);

        assert!(panel.go_parent());
        assert_eq!(panel.path, dir);
        assert_eq!(panel.cursor_path(), Some(parent_cursor));
        assert_eq!(panel.selected_paths(), parent_selected);
        assert_eq!(panel.buffer.view_row(), 9);

        // Each panel owns an independent history.
        let other = DirectoryPanel::open(&dir);
        assert!(!other.can_go_back());
        assert!(!other.can_go_forward());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn directory_history_positions_persist_roundtrip() {
        let dir = temp_dir("history-persist-pos");
        let child = dir.join("child");
        std::fs::create_dir_all(&child).unwrap();
        for index in 0..10 {
            std::fs::write(dir.join(format!("file-{index}.txt")), b"x").unwrap();
        }
        let mut panel = DirectoryPanel::open(&dir);
        panel.set_view(DirectoryView::Detailed);
        let target = panel
            .entries
            .iter()
            .position(|entry| entry.name == "file-5.txt")
            .unwrap();
        panel.click_row(target, false, false);
        panel.buffer.set_view_row(3);
        let selected = panel.selected_paths();
        panel.set_path(&child);
        let state = panel.persistence_state();

        let mut restored = DirectoryPanel::open(&child);
        restored.apply_persistence_state(&state);
        assert!(restored.go_back());
        assert_eq!(restored.path, dir);
        assert_eq!(restored.selected_paths(), selected);
        assert_eq!(restored.buffer.view_row(), 3);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn directory_refresh_and_sort_preserve_selection_by_path() {
        let dir = temp_dir("refresh-selection");
        for name in ["alpha.txt", "beta.txt", "gamma.txt"] {
            std::fs::write(dir.join(name), b"x").unwrap();
        }
        let mut panel = DirectoryPanel::open(&dir);
        panel.set_view(DirectoryView::Detailed);
        let beta = panel
            .entries
            .iter()
            .position(|entry| entry.name == "beta.txt")
            .unwrap();
        panel.click_row(beta, false, false);
        let beta_path = dir.join("beta.txt");
        assert_eq!(panel.selected_paths(), vec![beta_path.clone()]);

        std::fs::write(dir.join("delta.txt"), b"x").unwrap();
        panel.refresh();
        assert!(panel.entries.iter().any(|entry| entry.name == "delta.txt"));
        assert_eq!(panel.cursor_path(), Some(beta_path.clone()));
        assert_eq!(panel.selected_paths(), vec![beta_path.clone()]);

        panel.set_sort(SortKey::Size);
        assert_eq!(panel.cursor_path(), Some(beta_path.clone()));
        assert_eq!(panel.selected_paths(), vec![beta_path]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn directory_natural_extension_and_dirs_first_sorting() {
        let dir = temp_dir("sort-options");
        std::fs::create_dir_all(dir.join("b_dir")).unwrap();
        std::fs::create_dir_all(dir.join("a_dir")).unwrap();
        for name in ["file10.txt", "file2.txt", "file1.txt", "z.md", "a.rs"] {
            std::fs::write(dir.join(name), b"x").unwrap();
        }
        let mut panel = DirectoryPanel::open(&dir);
        panel.set_sort(SortKey::Natural);
        let names: Vec<String> = panel.entries.iter().map(|e| e.name.clone()).collect();
        assert_eq!(&names[..2], ["a_dir", "b_dir"]);
        let pos = |needle: &str| names.iter().position(|name| name == needle).unwrap();
        assert!(pos("file1.txt") < pos("file2.txt"));
        assert!(pos("file2.txt") < pos("file10.txt"));

        panel.set_sort(SortKey::Extension);
        let names: Vec<String> = panel.entries.iter().map(|e| e.name.clone()).collect();
        assert_eq!(&names[..2], ["a_dir", "b_dir"]);
        assert_eq!(
            &names[2..],
            ["z.md", "a.rs", "file1.txt", "file2.txt", "file10.txt"]
        );

        panel.set_sort(SortKey::Name);
        assert!(panel.dirs_first);
        panel.toggle_dirs_first();
        assert!(!panel.dirs_first);
        let names: Vec<String> = panel.entries.iter().map(|e| e.name.clone()).collect();
        assert_eq!(names[0], "a.rs");
        assert!(names.iter().position(|n| n == "a_dir").unwrap() > 0);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn directory_streaming_chunks_update_entries_before_completion() {
        let dir = temp_dir("streaming");
        std::fs::write(dir.join("one.txt"), b"1").unwrap();
        let mut panel = DirectoryPanel::open(&dir);
        panel.entries.clear();
        panel.loading = true;
        let (tx, rx) = std::sync::mpsc::channel();
        panel.pending_load = Some(rx);
        let make_entry = |name: &str| crate::fs_ops::DirEntry {
            name: name.into(),
            path: dir.join(name),
            is_dir: false,
            is_symlink: false,
            size: 1,
            modified: 0,
        };
        tx.send(LoadEvent::Chunk(vec![make_entry("one.txt")]))
            .unwrap();
        assert!(panel.poll_load());
        assert!(panel.is_loading());
        assert_eq!(panel.entries.len(), 1);
        assert_eq!(panel.entries[0].name, "one.txt");
        tx.send(LoadEvent::Chunk(vec![make_entry("two.txt")]))
            .unwrap();
        tx.send(LoadEvent::Done(Ok(None))).unwrap();
        assert!(panel.poll_load());
        assert!(!panel.is_loading());
        assert_eq!(panel.entries.len(), 2);
        assert_eq!(panel.entries[0].name, "one.txt");
        assert_eq!(panel.entries[1].name, "two.txt");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn places_panel_lists_favorites_drives_and_recent_hotspots() {
        let dir = temp_dir("places");
        let favorite = dir.join("favorite");
        let recent = dir.join("recent");
        std::fs::create_dir_all(&favorite).unwrap();
        std::fs::create_dir_all(&recent).unwrap();
        let mut panel = PlacesPanel::new(
            std::slice::from_ref(&favorite),
            std::slice::from_ref(&recent),
        );
        let text = panel.buffer.text().to_string();
        assert!(text.contains("Favorites"), "{text}");
        assert!(text.contains("Drives"), "{text}");
        assert!(text.contains("Recent"), "{text}");
        assert!(text.contains(&favorite.display().to_string()), "{text}");
        assert!(text.contains(&recent.display().to_string()), "{text}");
        let mut screen = canvat::Buffer::new(120, 20);
        let mut view = screen.view();
        let theme = palette();
        panel.buffer.render(
            &mut view,
            canvat::Rect::new(0, 0, 120, 20),
            &theme.palette,
            theme.palette.panel,
            false,
            0,
        );
        assert!(
            panel.buffer.hotspots().iter().any(|hotspot| {
                hotspot.action == HotspotAction::DirectoryPath(favorite.clone())
            })
        );
        assert!(
            panel
                .buffer
                .hotspots()
                .iter()
                .any(|hotspot| { hotspot.action == HotspotAction::DirectoryPath(recent.clone()) })
        );
        let empty = PlacesPanel::new(&[], &[]);
        assert!(empty.buffer.text().contains("no favorites"));
        assert!(empty.buffer.text().contains("no recent"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn directory_unified_selection_supports_all_invert_glob_and_regex() {
        let dir = temp_dir("dir-select");
        let a = dir.join("a.rs");
        let b = dir.join("b.rs");
        let c = dir.join("c.txt");
        std::fs::write(&a, b"a").unwrap();
        std::fs::write(&b, b"b").unwrap();
        std::fs::write(&c, b"c").unwrap();
        let mut panel = DirectoryPanel::open(&dir);
        assert_eq!(panel.select_all(), 3);
        assert_eq!(panel.selected.len(), 3);
        assert_eq!(panel.invert_selection(), 0);
        assert_eq!(panel.selected.len(), 0);
        assert_eq!(panel.invert_selection(), 3);
        panel.clear_selection();

        assert_eq!(panel.select_matching("*.rs", false).unwrap(), 2);
        assert_eq!(panel.selected_paths(), vec![a.clone(), b.clone()]);
        assert_eq!(panel.select_matching(r"^c\.txt$", true).unwrap(), 1);
        assert_eq!(panel.selected_paths(), vec![c]);
        assert!(panel.select_matching(r"[", true).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn file_set_selection_and_algebra_commands() {
        let dir = temp_dir("fileset-select");
        let a = dir.join("a.rs");
        let b = dir.join("b.rs");
        let c = dir.join("c.txt");
        let d = dir.join("d.md");
        for path in [&a, &b, &c, &d] {
            std::fs::write(path, b"x").unwrap();
        }
        let mut set = FileSetPanel::from_paths([a.clone(), b.clone(), c.clone()]);
        assert_eq!(set.select_all(), 3);
        assert_eq!(set.invert_selection(), 0);
        assert_eq!(set.invert_selection(), 3);
        set.clear_selection();
        assert_eq!(set.select_matching("*.rs", false).unwrap(), 2);
        assert_eq!(set.selected_count(), 2);
        assert_eq!(set.selected_paths(), vec![a.clone(), b.clone()]);
        assert_eq!(set.select_matching(r"^c\.txt$", true).unwrap(), 1);
        assert_eq!(set.selected_paths(), vec![c.clone()]);

        let mut union = FileSetPanel::from_paths([a.clone(), b.clone()]);
        assert_eq!(union.union_paths(&[b.clone(), c.clone(), d.clone()]), 2);
        assert_eq!(union.paths, vec![a.clone(), b.clone(), c.clone(), d]);
        assert_eq!(union.intersect_paths(std::slice::from_ref(&c)), 3);
        assert_eq!(union.paths, vec![c.clone()]);
        assert_eq!(union.exclude_paths(std::slice::from_ref(&c)), 1);
        assert!(union.is_empty());

        // Multi-selection removal removes all selected entries from the set.
        let mut remove = FileSetPanel::from_paths([a.clone(), b.clone(), c.clone()]);
        remove.click_row(0, false, false);
        remove.click_row(1, true, false);
        let removed = remove.remove_selected_entries();
        assert_eq!(removed.len(), 2);
        assert_eq!(remove.paths, vec![c]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn search_panel_unified_selection_and_collect_paths() {
        let dir = temp_dir("search-select");
        let a = dir.join("a.rs");
        let b = dir.join("b.rs");
        let c = dir.join("c.txt");
        std::fs::write(&a, b"a").unwrap();
        std::fs::write(&b, b"b").unwrap();
        std::fs::write(&c, b"c").unwrap();
        let mut search = SearchPanel::new(dir.clone());
        search.results = vec![a.clone(), b.clone(), c.clone()];
        search.done = true;
        search.rebuild();
        // With no explicit selection, the cursor item is the scope; never all
        // visible results implicitly.
        assert_eq!(search.cursor_path(), Some(a.clone()));
        assert_eq!(search.selected_paths(), vec![a.clone()]);
        search.set_cursor_path(Some(b.clone()));
        assert_eq!(search.selected_paths(), vec![b.clone()]);
        search.set_cursor_path(Some(a.clone()));
        search.click_path(&b, false, false);
        assert_eq!(search.selected_paths(), vec![b.clone()]);
        search.click_path(&a, true, false);
        assert_eq!(search.selected_paths(), vec![a.clone(), b.clone()]);
        search.clear_selection();
        assert_eq!(search.selected_paths(), vec![a.clone()]);
        assert_eq!(search.select_matching("*.rs", false).unwrap(), 2);
        assert_eq!(search.selected_paths(), vec![a.clone(), b.clone()]);
        assert_eq!(search.invert_selection(), 1);
        assert_eq!(search.selected_paths(), vec![c]);
        assert_eq!(search.select_all(), 3);
        assert_eq!(search.selected_paths().len(), 3);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn search_panel_matches_view_tracks_hits_snippets_and_selection() {
        let dir = temp_dir("search-matches");
        let a = dir.join("a.txt");
        let b = dir.join("b.txt");
        std::fs::write(&a, b"alpha needle\nneedle again\n").unwrap();
        std::fs::write(&b, b"x needle y\n").unwrap();
        let mut panel = SearchPanel::new(dir.clone());
        panel.start(dir.clone(), "needle".into());
        panel.mode = SearchMode::Content;
        panel.options = SearchOptions::content_default();
        panel.hits = vec![
            SearchHit::content(a.clone(), 1, 7, "alpha needle".into(), Some(6)),
            SearchHit::content(a.clone(), 2, 1, "needle again".into(), Some(6)),
            SearchHit::content(b.clone(), 1, 3, "x needle y".into(), Some(6)),
        ];
        panel.results = vec![a.clone(), b.clone()];
        panel.done = true;
        panel.view = SearchView::Matches;
        panel.rebuild();
        assert_eq!(panel.visible_result_count(), 3);
        assert_eq!(panel.cursor_match().unwrap().line, Some(1));
        panel.move_cursor(1);
        assert_eq!(panel.cursor_match().unwrap().line, Some(2));
        assert_eq!(panel.cursor_path(), Some(a.clone()));
        assert_eq!(panel.selected_paths(), vec![a.clone()]);
        panel.move_cursor(1);
        assert_eq!(panel.cursor_match().unwrap().path, b);
        assert_eq!(panel.cursor_path(), Some(b.clone()));

        // Files view collapses hits to unique paths; toggling back restores
        // the hit under the cursor path.
        assert_eq!(panel.toggle_view(), "Files");
        assert_eq!(panel.visible_result_count(), 2);
        assert_eq!(panel.cursor_path(), Some(b.clone()));
        assert_eq!(panel.toggle_view(), "Matches");
        assert_eq!(panel.visible_result_count(), 3);
        assert_eq!(panel.cursor_match().unwrap().path, b);

        // Filtering matches snippet text, not only path text.
        panel.result_filter = "again".into();
        panel.rebuild();
        assert_eq!(panel.visible_result_count(), 1);
        assert_eq!(panel.cursor_match().unwrap().line, Some(2));
        panel.selected.clear();
        panel.selected.insert(b.clone());
        assert!(panel.visible_selected_paths().is_empty());
        assert_eq!(panel.hidden_selected_paths(), vec![b.clone()]);
        panel.result_filter.clear();
        panel.selected.clear();
        panel.rebuild();

        // Matches rows carry SearchMatch hotspots and render line/column text.
        let mut screen = canvat::Buffer::new(120, 10);
        let mut view = screen.view();
        let theme = palette();
        panel.buffer.render(
            &mut view,
            canvat::Rect::new(0, 0, 120, 10),
            &theme.palette,
            theme.palette.panel,
            false,
            0,
        );
        let body = panel.buffer.text().to_string();
        assert!(body.contains(&format!("{}:1:7", a.display())), "{body}");
        assert!(body.contains("alpha needle"), "{body}");
        assert_eq!(
            panel.buffer.hotspot_at(2, 3),
            Some(HotspotAction::SearchMatch { index: 0 })
        );
        panel.click_hit(2, false, false);
        assert_eq!(panel.cursor_path(), Some(b.clone()));
        assert_eq!(panel.cursor_hit, Some(2));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn preview_panel_renders_text_directory_and_binary_hex() {
        let dir = temp_dir("preview-content");
        let text = dir.join("note.txt");
        std::fs::write(&text, b"hello preview\nsecond line").unwrap();
        let preview = PreviewPanel::with_state(PreviewMode::Follow, Some(text.clone()), None);
        let body = preview.buffer.text().to_string();
        assert!(body.contains("mode: Follow"), "{body}");
        assert!(body.contains(&text.display().to_string()), "{body}");
        assert!(body.contains("type: file"), "{body}");
        assert!(body.contains("hello preview"), "{body}");
        assert!(body.contains("second line"), "{body}");

        let dir_preview = PreviewPanel::with_state(PreviewMode::Pin, Some(dir.clone()), None);
        let body = dir_preview.buffer.text().to_string();
        assert!(body.contains("type: directory"), "{body}");
        assert!(body.contains("note.txt"), "{body}");
        assert!(body.contains("entries:"), "{body}");

        let binary = dir.join("data.bin");
        std::fs::write(&binary, [0u8, 1, 2, 0xff, b'A', b'B']).unwrap();
        let bin_preview = PreviewPanel::with_state(PreviewMode::Manual, Some(binary), None);
        let body = bin_preview.buffer.text().to_string();
        assert!(body.contains("hex dump"), "{body}");
        assert!(body.contains("00000000"), "{body}");
        assert!(body.contains("00 01 02 ff 41 42"), "{body}");

        // JSON is pretty-printed when valid.
        let json = dir.join("data.json");
        std::fs::write(&json, br#"{"a":1,"b":[true,"x"]}"#).unwrap();
        let json_preview = PreviewPanel::with_state(PreviewMode::Manual, Some(json), None);
        let body = json_preview.buffer.text().to_string();
        assert!(body.contains("--- json ---"), "{body}");
        assert!(body.contains("\"a\": 1"), "{body}");
        assert!(body.contains("\"b\": ["), "{body}");
        assert!(body.contains("true"), "{body}");

        // CSV becomes an aligned table with quoted cells handled.
        let csv = dir.join("table.csv");
        std::fs::write(
            &csv,
            "name,note\n\"alpha, one\",\"say \"\"hi\"\"\"\nbeta,plain\n",
        )
        .unwrap();
        let csv_preview = PreviewPanel::with_state(PreviewMode::Manual, Some(csv), None);
        let body = csv_preview.buffer.text().to_string();
        assert!(body.contains("--- table ---"), "{body}");
        assert!(body.contains("name"), "{body}");
        assert!(body.contains("│"), "{body}");
        assert!(body.contains("alpha, one"), "{body}");
        assert!(body.contains("say \"hi\""), "{body}");

        // Image metadata for PNG.
        let png = dir.join("pixel.png");
        let mut png_bytes = vec![137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13];
        png_bytes.extend_from_slice(b"IHDR");
        png_bytes.extend_from_slice(&320u32.to_be_bytes());
        png_bytes.extend_from_slice(&200u32.to_be_bytes());
        std::fs::write(&png, png_bytes).unwrap();
        let png_preview = PreviewPanel::with_state(PreviewMode::Manual, Some(png), None);
        let body = png_preview.buffer.text().to_string();
        assert!(body.contains("--- image ---"), "{body}");
        assert!(body.contains("format: PNG"), "{body}");
        assert!(body.contains("dimensions: 320 x 200"), "{body}");

        // ZIP central directory listing without extracting files.
        let zip = dir.join("archive.zip");
        let name = b"folder/example.txt";
        let mut zip_bytes = Vec::new();
        zip_bytes.extend_from_slice(&[0x50, 0x4b, 0x01, 0x02]);
        zip_bytes.extend_from_slice(&20u16.to_le_bytes()); // made by
        zip_bytes.extend_from_slice(&20u16.to_le_bytes()); // needed
        zip_bytes.extend_from_slice(&0u16.to_le_bytes()); // flags
        zip_bytes.extend_from_slice(&0u16.to_le_bytes()); // method
        zip_bytes.extend_from_slice(&[0u8; 12]); // time/date/crc/comp size
        zip_bytes.extend_from_slice(&123u32.to_le_bytes()); // uncompressed size
        zip_bytes.extend_from_slice(&(name.len() as u16).to_le_bytes());
        zip_bytes.extend_from_slice(&0u16.to_le_bytes()); // extra
        zip_bytes.extend_from_slice(&0u16.to_le_bytes()); // comment
        zip_bytes.extend_from_slice(&0u16.to_le_bytes()); // disk
        zip_bytes.extend_from_slice(&0u16.to_le_bytes()); // internal
        zip_bytes.extend_from_slice(&0u32.to_le_bytes()); // external
        zip_bytes.extend_from_slice(&0u32.to_le_bytes()); // offset
        zip_bytes.extend_from_slice(name);
        let central_size = zip_bytes.len() as u32;
        zip_bytes.extend_from_slice(&[0x50, 0x4b, 0x05, 0x06]);
        zip_bytes.extend_from_slice(&[0u8; 4]); // disks
        zip_bytes.extend_from_slice(&1u16.to_le_bytes());
        zip_bytes.extend_from_slice(&1u16.to_le_bytes());
        zip_bytes.extend_from_slice(&central_size.to_le_bytes());
        zip_bytes.extend_from_slice(&0u32.to_le_bytes()); // central offset
        zip_bytes.extend_from_slice(&0u16.to_le_bytes()); // comment len
        std::fs::write(&zip, zip_bytes).unwrap();
        let zip_preview = PreviewPanel::with_state(PreviewMode::Manual, Some(zip), None);
        let body = zip_preview.buffer.text().to_string();
        assert!(body.contains("--- zip archive ---"), "{body}");
        assert!(body.contains("folder/example.txt"), "{body}");
        assert!(body.contains("123 B"), "{body}");

        // Updating a followed file's metadata refreshes the preview content.
        let watched = dir.join("watched.txt");
        std::fs::write(&watched, b"short").unwrap();
        let mut follow = PreviewPanel::with_state(PreviewMode::Follow, Some(watched.clone()), None);
        assert!(follow.buffer.text().contains("short"));
        std::fs::write(&watched, b"much longer content").unwrap();
        assert!(follow.refresh_if_changed());
        assert!(follow.buffer.text().contains("much longer content"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn directory_watch_detects_existing_file_metadata_changes() {
        let dir = temp_dir("watch-entry");
        let file = dir.join("data.txt");
        std::fs::write(&file, b"a").unwrap();
        let mut panel = DirectoryPanel::open(&dir);
        assert!(!panel.refresh_if_changed());
        // Modifying an existing file's contents/length may not change the
        // directory timestamp on every platform, so entry metadata is watched.
        std::fs::write(&file, b"much longer contents").unwrap();
        assert!(panel.refresh_if_changed());
        assert_eq!(panel.entries[0].size, 20);
        assert!(!panel.refresh_if_changed());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn file_set_watch_detects_external_existence_changes() {
        let dir = temp_dir("watch-fileset");
        let a = dir.join("a.txt");
        let b = dir.join("b.txt");
        std::fs::write(&a, b"a").unwrap();
        std::fs::write(&b, b"b").unwrap();
        let mut set = FileSetPanel::from_paths([a.clone(), b.clone()]);
        assert!(!set.refresh_existence());
        std::fs::remove_file(&b).unwrap();
        assert!(set.refresh_existence());
        assert!(!set.refresh_existence());
        std::fs::write(&b, b"back").unwrap();
        assert!(set.refresh_existence());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn directory_view_state_roundtrips() {
        let dir = temp_dir("viewstate");
        std::fs::write(dir.join("visible.txt"), b"x").unwrap();
        std::fs::write(dir.join(".dot"), b"x").unwrap();
        let mut panel = DirectoryPanel::open(&dir);
        panel.set_sort(SortKey::Size);
        panel.set_view(DirectoryView::Detailed);
        panel.toggle_hidden();
        let state = panel.persistence_state();
        let mut restored = DirectoryPanel::open(&dir);
        restored.apply_persistence_state(&state);
        assert_eq!(restored.view, DirectoryView::Detailed);
        assert_eq!(restored.sort, SortKey::Size);
        assert!(!restored.show_hidden);
        assert!(!restored.entries.iter().any(|e| e.name == ".dot"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn compact_view_keeps_columns_with_one_long_name() {
        let dir = temp_dir("compact-long");
        for name in [
            "a.txt",
            "b.txt",
            "c.txt",
            "d.txt",
            "e.txt",
            "this-is-a-very-long-filename.txt",
        ] {
            std::fs::write(dir.join(name), b"x").unwrap();
        }
        let mut panel = DirectoryPanel::open(&dir);
        panel.set_view_width(40);
        assert!(
            panel.grid_cols >= 2,
            "one long name should only widen its own column, got {} columns",
            panel.grid_cols
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn directory_panel_wraps_long_paths_and_names() {
        let dir = temp_dir("wrap");
        let long_name = "a-very-long-file-name-that-needs-wrapping.txt";
        std::fs::write(dir.join(long_name), b"x").unwrap();
        let mut panel = DirectoryPanel::open(&dir);
        let width = 24u16;
        assert!(
            panel.buffer.wrapped_line_count(width) > panel.buffer.line_count(),
            "long path/name should occupy additional visual rows"
        );
        let theme = canvat::Theme::orange();
        let mut screen = canvat::Buffer::new(width, 20);
        let mut view = screen.view();
        panel.buffer.render(
            &mut view,
            canvat::Rect::new(0, 0, width, 20),
            &theme.palette,
            theme.palette.panel,
            true,
            0,
        );
        let rendered: String = (0..20)
            .map(|y| (0..width).map(|x| screen.cell(x, y).ch).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(rendered.contains("a-very-long-file"), "{rendered}");
        assert!(rendered.contains("needs-wrapping"), "{rendered}");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn untitled_editor_saves_as_and_tracks_dirty_state() {
        let dir = temp_dir("untitled");
        let target = dir.join("untitled-note.txt");
        let mut editor = EditorPanel::new_untitled();
        assert!(editor.path.is_none());
        assert_eq!(editor.file_name(), "untitled");
        assert!(!editor.is_dirty());
        assert!(editor.save().is_err());
        editor.buffer.insert_text("hello");
        assert!(editor.is_dirty());
        editor.save_as(&target).unwrap();
        assert_eq!(editor.path.as_deref(), Some(target.as_path()));
        assert_eq!(editor.file_name(), "untitled-note.txt");
        assert!(!editor.is_dirty());
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "hello");
        editor.buffer.insert_text("!");
        editor.save().unwrap();
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "hello!");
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
        // Both REPL output and input wrap long lines in narrow panels.
        repl.output.set_text("x".repeat(40));
        repl.input.set_text("y".repeat(30));
        assert!(repl.output.wrapped_line_count(10) > 1);
        assert!(repl.input.wrapped_line_count(10) > 1);
    }

    #[test]
    fn properties_panel_reports_metadata_encoding_hash_and_multi_summary() {
        let dir = temp_dir("properties");
        let file = dir.join("note.txt");
        let bom = dir.join("bom.txt");
        let binary = dir.join("data.bin");
        let missing = dir.join("missing.txt");
        std::fs::write(&file, b"hello").unwrap();
        std::fs::write(&bom, [0xEF, 0xBB, 0xBF, b'h', b'i']).unwrap();
        std::fs::write(&binary, [0u8, 1, 2, 0xff]).unwrap();

        let single = PropertiesPanel::new(vec![file.clone()]);
        let text = single.buffer.text().to_string();
        assert!(
            text.contains(&format!("path: {}", file.display())),
            "{text}"
        );
        assert!(text.contains("type: file"), "{text}");
        assert!(text.contains("size: 5 (5 B)"), "{text}");
        assert!(text.contains("created:"), "{text}");
        assert!(text.contains("modified:"), "{text}");
        assert!(text.contains("permissions:"), "{text}");
        assert!(text.contains("encoding: utf-8"), "{text}");
        assert!(text.contains("hash: fnv1a64:"), "{text}");
        assert!(text.contains("repository:"), "{text}");

        let bom_panel = PropertiesPanel::new(vec![bom]);
        assert!(bom_panel.buffer.text().contains("encoding: utf-8 (BOM)"));
        let binary_panel = PropertiesPanel::new(vec![binary]);
        let binary_text = binary_panel.buffer.text();
        assert!(binary_text.contains("encoding: binary"), "{binary_text}");
        assert!(binary_text.contains("hash: fnv1a64:"), "{binary_text}");

        let dir_panel = PropertiesPanel::new(vec![dir.clone()]);
        let dir_text = dir_panel.buffer.text();
        assert!(dir_text.contains("type: directory"), "{dir_text}");
        assert!(
            dir_text.contains("recursive size not computed"),
            "{dir_text}"
        );
        assert!(dir_text.contains("encoding: n/a (directory)"), "{dir_text}");
        assert!(dir_text.contains("hash: n/a (directory)"), "{dir_text}");

        let missing_panel = PropertiesPanel::new(vec![missing.clone()]);
        assert!(
            missing_panel
                .buffer
                .text()
                .contains("status: missing or unreadable")
        );

        let multi = PropertiesPanel::new(vec![file.clone(), dir.clone(), missing.clone()]);
        let multi_text = multi.buffer.text();
        assert!(
            multi_text.contains("items: 3 · files: 1 · directories: 1 · symlinks: 0 · missing: 1"),
            "{multi_text}"
        );
        assert!(
            multi_text.contains("total size: 5 B (5 file byte(s), non-recursive)"),
            "{multi_text}"
        );
        assert!(
            multi_text.contains(&missing.display().to_string()),
            "{multi_text}"
        );
        assert!(
            multi_text.contains("status: missing or unreadable"),
            "{multi_text}"
        );

        let empty = PropertiesPanel::new(Vec::new());
        assert!(empty.buffer.text().contains("(no items selected)"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn wait_compare_panel(panel: &mut ComparePanel) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while panel.loading {
            panel.poll_background();
            if !panel.loading {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "compare worker timed out"
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    #[test]
    fn compare_panel_compares_filters_modes_restarts_and_persists() {
        let dir = temp_dir("compare-panel");
        let left = dir.join("left.txt");
        let right = dir.join("right.txt");
        std::fs::write(&left, b"alpha\nbeta\n").unwrap();
        std::fs::write(&right, b"alpha\nBETA\n").unwrap();
        let mut panel = ComparePanel::new(left.clone(), right.clone());
        assert!(panel.loading);
        wait_compare_panel(&mut panel);
        assert_eq!(panel.mode, CompareMode::Content);
        assert_eq!(panel.entries.len(), 1);
        assert_eq!(panel.entries[0].status, CompareStatus::Modified);
        let text = panel.buffer.text();
        assert!(text.contains("[Modified"), "{text}");
        assert!(text.contains("differs at byte offset"), "{text}");
        assert!(text.contains("- beta"), "{text}");
        assert!(text.contains("+ BETA"), "{text}");
        assert!(text.contains("1 difference(s)"), "{text}");

        let previous_view_row = panel.buffer.view_row();
        assert!(panel.toggle_only_differences());
        assert!(panel.buffer.text().contains("differences only"));
        assert_eq!(panel.visible_indices().len(), 1);
        assert!(!panel.toggle_only_differences());
        assert_eq!(panel.buffer.view_row(), previous_view_row);

        // Size mode treats same-size files as equal; differences-only then
        // shows the empty state.
        assert_eq!(panel.cycle_mode(), CompareMode::Size);
        wait_compare_panel(&mut panel);
        assert_eq!(panel.entries[0].status, CompareStatus::Equal);
        panel.toggle_only_differences();
        assert!(panel.visible_indices().is_empty());
        assert!(panel.buffer.text().contains("(no differences)"));

        // Time is the third mode in the cycle.
        assert_eq!(panel.cycle_mode(), CompareMode::Time);
        wait_compare_panel(&mut panel);
        assert!(
            panel.buffer.text().contains("mode: time"),
            "{}",
            panel.buffer.text()
        );

        // Cursor follows the same relative entry across a background restart.
        panel.toggle_only_differences();
        panel.restart();
        wait_compare_panel(&mut panel);
        assert_eq!(panel.cursor, 0);

        // Persistence round-trips paths, mode, and filter state.
        let state = panel.persistence_state();
        assert!(state.starts_with("time;0;"), "{state}");
        let restored = ComparePanel::from_persistence(&state).unwrap();
        assert_eq!(restored.left, left);
        assert_eq!(restored.right, right);
        assert_eq!(restored.mode, CompareMode::Time);
        assert!(!restored.only_differences);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn operation_plan_panel_bulk_selection_actions_and_persistence() {
        let dir = temp_dir("plan-panel");
        let dst = dir.join("dst");
        std::fs::create_dir_all(&dst).unwrap();
        let one = dir.join("one.txt");
        let two = dir.join("two.txt");
        let three = dir.join("three.txt");
        std::fs::write(&one, b"one").unwrap();
        std::fs::write(&two, b"two").unwrap();
        std::fs::write(&three, b"three").unwrap();
        std::fs::write(dst.join("one.txt"), b"old-one").unwrap();
        std::fs::write(dst.join("two.txt"), b"old-two").unwrap();
        let plan = FileOperationPlan::transfer(
            OperationKind::Copy,
            vec![one, two, three],
            dst,
            crate::operation_plan::ConflictPolicy::Ask,
            crate::operation_plan::ConfirmationPolicy::Never,
            "3 selected item(s)".into(),
            None,
        )
        .unwrap();
        let mut panel = OperationPlanPanel::new(plan);
        assert_eq!(panel.len(), 3);
        assert_eq!(panel.selected_count(), 0);
        let body = panel.buffer.text().to_string();
        assert!(body.contains("conflict(s): 2"), "{body}");
        assert!(body.contains("selected: 0"), "{body}");

        // Click selects; Ctrl-click toggles; bulk skip applies to selection.
        panel.click_row(0, false, false);
        assert_eq!(panel.selected_count(), 1);
        panel.click_row(2, true, false);
        assert_eq!(panel.selected_count(), 2);
        let message = panel.toggle_skip().unwrap();
        assert!(message.contains("skipped 2"), "{message}");
        assert_eq!(panel.plan.entries[0].state, PlanEntryState::Skip);
        assert_eq!(panel.plan.entries[1].state, PlanEntryState::Pending);
        assert_eq!(panel.plan.entries[2].state, PlanEntryState::Skip);
        assert!(panel.buffer.text().contains("skipped: 2"));
        let message = panel.toggle_skip().unwrap();
        assert!(message.contains("included 2"), "{message}");
        assert!(
            panel
                .plan
                .entries
                .iter()
                .all(|entry| entry.state == PlanEntryState::Pending)
        );

        // Bulk overwrite requires all selected entries to have existing targets.
        panel.click_row(0, false, false);
        panel.click_row(1, true, false);
        let message = panel.toggle_overwrite().unwrap();
        assert!(message.contains("marked 2"), "{message}");
        assert_eq!(panel.plan.entries[0].state, PlanEntryState::Overwrite);
        assert_eq!(panel.plan.entries[1].state, PlanEntryState::Overwrite);
        let message = panel.toggle_overwrite().unwrap();
        assert!(message.contains("cleared"), "{message}");
        panel.click_row(2, false, false);
        let err = panel.toggle_overwrite().unwrap_err();
        assert!(err.contains("no existing target"), "{err}");

        // Shift-click range selection and Space toggle helpers.
        panel.click_row(0, false, false);
        panel.click_row(1, true, true);
        assert_eq!(panel.selected_count(), 2);
        panel.toggle_cursor_selection();
        assert_eq!(panel.selected_count(), 1);
        panel.clear_selection();
        assert_eq!(panel.selected_count(), 0);

        // Persistence roundtrip keeps plan entries, cursor, and selection.
        panel.click_row(1, false, false);
        panel.click_row(2, true, false);
        let _ = panel.toggle_skip();
        let state = panel.persistence_state();
        let restored = OperationPlanPanel::from_persistence(&state).unwrap();
        assert_eq!(restored.plan.kind, OperationKind::Copy);
        assert_eq!(restored.plan.entries.len(), 3);
        assert_eq!(restored.cursor, 2);
        assert_eq!(restored.selected, panel.selected);
        assert_eq!(restored.plan.entries[1].state, PlanEntryState::Skip);
        assert_eq!(restored.plan.entries[2].state, PlanEntryState::Skip);
        assert!(restored.buffer.text().contains("skipped: 2"));
        std::fs::remove_dir_all(dir).unwrap();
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
            undo: None,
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
    fn help_panel_filters_by_context_and_query() {
        let mut help = HelpPanel::new(
            CommandContext::Directory,
            InvocationContext::Panel {
                column: 1,
                panel: 2,
                kind: "directory".into(),
                path: None,
            },
            vec!["my-script".into()],
        );
        let text = help.buffer.text().to_string();
        assert!(text.contains("bren"), "{text}");
        assert!(text.contains("wdir"), "{text}");
        assert!(text.contains("my-script"), "{text}");
        assert!(!text.contains("pause"), "{text}");
        for ch in "bren".chars() {
            help.push_filter_char(ch);
        }
        assert_eq!(help.selected_name().as_deref(), Some("bren"));
        assert!(
            help.buffer.text().contains("Batch rename"),
            "{}",
            help.buffer.text()
        );
        help.pop_filter();
        assert!(help.selected_name().is_some());
        help.clear_filter();
        assert!(help.entries.len() >= 5);
    }

    #[test]
    fn tasks_panel_selection_tracks_ids_across_updates() {
        let control = TaskControl::new();
        let make = |id: u64| TaskRecord {
            id,
            kind: TaskKind::Copy,
            label: format!("task {id}"),
            status: TaskStatus::Running,
            done: 0,
            total: 10,
            unit: TaskUnit::Items,
            message: None,
            control: control.clone(),
            undo: None,
        };
        let mut panel = TasksPanel::new();
        panel.update(&[make(1), make(2)]);
        assert_eq!(panel.selected_task_id(), Some(1));
        panel.move_selection(1);
        assert_eq!(panel.selected_task_id(), Some(2));
        panel.update(&[make(2), make(1)]);
        assert_eq!(panel.selected_task_id(), Some(2));
        assert_eq!(panel.selected, 0);
        panel.set_selection(1);
        assert_eq!(panel.selected_task_id(), Some(1));
    }

    #[test]
    fn output_panel_strips_terminal_escape_sequences() {
        let panel = OutputPanel::new("out".into(), "\x1b[31;1merror\x1b[0m ok\r\nline 2\n".into());
        assert_eq!(panel.buffer.text(), "error ok\nline 2");
    }

    #[test]
    fn search_panel_builds_clickable_result_hotspots() {
        let dir = temp_dir("searchpanel");
        let file = dir.join("find-me.txt");
        std::fs::write(&file, b"x").unwrap();
        let mut panel = SearchPanel::new(dir.clone());
        panel.start(dir.clone(), "find-me".into());
        panel.results = vec![file.clone()];
        panel.done = true;
        panel.rebuild();
        let text = panel.buffer.text().to_string();
        assert!(text.contains("find-me.txt"));
        let mut screen = canvat::Buffer::new(120, 10);
        let mut view = screen.view();
        let theme = palette();
        panel.buffer.render(
            &mut view,
            canvat::Rect::new(0, 0, 120, 10),
            &theme.palette,
            theme.palette.panel,
            false,
            0,
        );
        assert_eq!(
            panel.buffer.hotspot_at(2, 3),
            Some(HotspotAction::SearchResult(file.display().to_string()))
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn file_set_panel_dedupes_paths_remaps_and_exposes_hotspots() {
        let dir = temp_dir("fileset");
        let a = dir.join("alpha.txt");
        let b = dir.join("beta.txt");
        std::fs::write(&a, b"a").unwrap();
        std::fs::write(&b, b"b").unwrap();
        let mut panel = FileSetPanel::new();
        assert!(panel.is_empty());
        assert!(panel.buffer.text().contains("0 files"));
        assert_eq!(panel.add_paths(vec![a.clone(), a.clone()]), 1);
        assert_eq!(panel.add_paths(vec![b.clone()]), 1);
        assert_eq!(panel.len(), 2);
        let text = panel.buffer.text().to_string();
        assert!(text.contains(&a.display().to_string()), "{text}");
        assert!(text.contains(&b.display().to_string()), "{text}");
        assert!(text.contains("2 files"), "{text}");

        let mut screen = canvat::Buffer::new(120, 8);
        let mut view = screen.view();
        let theme = palette();
        panel.buffer.render(
            &mut view,
            canvat::Rect::new(0, 0, 120, 8),
            &theme.palette,
            theme.palette.panel,
            false,
            0,
        );
        assert_eq!(
            panel.buffer.hotspot_at(1, 0),
            Some(HotspotAction::FileSetEntry(0))
        );

        let renamed = dir.join("renamed.txt");
        panel.remap_paths(&[(a.clone(), renamed.clone())]);
        assert_eq!(panel.paths[0], renamed);
        panel.move_cursor(1);
        assert_eq!(panel.selected_path(), Some(&b));
        panel.clear();
        assert!(panel.is_empty());
        assert!(panel.buffer.text().contains("0 files"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn exact_rename_plan_and_wdir_edit_validate_before_touching_disk() {
        let dir = temp_dir("wdir-plan");
        let a = dir.join("a_one.txt");
        let b = dir.join("b_two.txt");
        let c = dir.join("c_existing.txt");
        std::fs::write(&a, b"a").unwrap();
        std::fs::write(&b, b"b").unwrap();
        std::fs::write(&c, b"c").unwrap();

        // Swapping two names is allowed because both sources are moved.
        let swap = build_exact_rename_plan(
            &[a.clone(), b.clone()],
            &["b_two.txt".into(), "a_one.txt".into()],
        )
        .unwrap();
        assert_eq!(
            swap,
            vec![
                (a.clone(), dir.join("b_two.txt")),
                (b.clone(), dir.join("a_one.txt"))
            ]
        );
        // Renaming onto an unrelated existing file is rejected.
        assert!(
            build_exact_rename_plan(
                &[a.clone(), b.clone()],
                &["a_one.txt".into(), "c_existing.txt".into()]
            )
            .is_err()
        );
        // Duplicate targets, path separators, invalid names, and count changes fail.
        assert!(
            build_exact_rename_plan(
                &[a.clone(), b.clone()],
                &["same.txt".into(), "same.txt".into()]
            )
            .is_err()
        );
        assert!(build_exact_rename_plan(std::slice::from_ref(&a), &["sub/a.txt".into()]).is_err());
        assert!(build_exact_rename_plan(std::slice::from_ref(&a), &["..".into()]).is_err());
        assert!(build_exact_rename_plan(std::slice::from_ref(&a), &[]).is_err());

        let mut panel = DirectoryPanel::open(dir.clone());
        panel.begin_wdir_edit().unwrap();
        assert!(panel.is_editing());
        assert_eq!(
            panel.edit.as_ref().unwrap().originals,
            vec![a.clone(), b.clone(), c.clone()]
        );
        // Edit the buffer only: disk files stay untouched until commit.
        panel
            .edit
            .as_mut()
            .unwrap()
            .buffer
            .set_text("a_renamed.txt\nb_two.txt\nc_existing.txt");
        assert!(a.exists());
        let plan = panel.wdir_rename_plan().unwrap();
        assert_eq!(plan, vec![(a.clone(), dir.join("a_renamed.txt"))]);
        panel
            .edit
            .as_mut()
            .unwrap()
            .buffer
            .set_text("b_two.txt\nb_two.txt\nc_existing.txt");
        assert!(panel.wdir_rename_plan().is_err());
        panel.cancel_wdir_edit();
        assert!(!panel.is_editing());
        assert!(a.exists() && b.exists() && c.exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn directory_panel_detects_external_changes_for_auto_refresh() {
        let dir = temp_dir("watch");
        std::fs::write(dir.join("first.txt"), b"1").unwrap();
        let mut panel = DirectoryPanel::open(&dir);
        assert!(!panel.refresh_if_changed());
        std::thread::sleep(std::time::Duration::from_millis(30));
        std::fs::write(dir.join("second.txt"), b"2").unwrap();
        assert!(panel.refresh_if_changed());
        assert!(!panel.refresh_if_changed());
        assert!(panel.entries.iter().any(|entry| entry.name == "second.txt"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn batch_rename_handles_placeholders_conflicts_and_swaps() {
        let dir = temp_dir("batch");
        let a = dir.join("alpha.txt");
        let b = dir.join("beta.txt");
        std::fs::write(&a, b"a").unwrap();
        std::fs::write(&b, b"b").unwrap();
        let pairs = build_batch_rename_pairs(&[a.clone(), b.clone()], "{name}_{n}{ext}").unwrap();
        assert_eq!(pairs[0].1, dir.join("alpha_1.txt"));
        assert_eq!(pairs[1].1, dir.join("beta_2.txt"));
        // Conflict with an existing unrelated target.
        std::fs::write(dir.join("alpha_1.txt"), b"existing").unwrap();
        assert!(build_batch_rename_pairs(&[a.clone(), b.clone()], "{name}_{n}{ext}").is_err());
        std::fs::remove_file(dir.join("alpha_1.txt")).unwrap();
        // Swap two names safely.
        let pairs = build_batch_rename_pairs(&[a.clone(), b.clone()], "{n}.txt").unwrap();
        assert_eq!(pairs[0].1, dir.join("1.txt"));
        apply_batch_rename(&pairs).unwrap();
        assert!(dir.join("1.txt").exists());
        assert!(dir.join("2.txt").exists());
        // Chain rename: chain.txt -> chain.txt.bak while
        // chain.txt.bak -> chain.txt.bak.bak (target is another source).
        let c1 = dir.join("chain.txt");
        let c2 = dir.join("chain.txt.bak");
        std::fs::write(&c1, b"one").unwrap();
        std::fs::write(&c2, b"two").unwrap();
        let chained = build_batch_rename_pairs(&[c1, c2], "{old}.bak").unwrap();
        assert_eq!(chained[0].1, dir.join("chain.txt.bak"));
        apply_batch_rename(&chained).unwrap();
        assert_eq!(std::fs::read(dir.join("chain.txt.bak")).unwrap(), b"one");
        assert_eq!(
            std::fs::read(dir.join("chain.txt.bak.bak")).unwrap(),
            b"two"
        );
        // A pattern that keeps files unchanged and collides fails.
        assert!(
            build_batch_rename_pairs(
                &[dir.join("chain.txt.bak"), dir.join("chain.txt.bak.bak")],
                "{old}"
            )
            .is_err()
        );
        // Placeholder validation.
        assert!(build_batch_rename_pairs(&[a], "bad/name").is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
