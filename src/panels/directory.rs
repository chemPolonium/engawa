use super::*;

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

pub(super) enum LoadEvent {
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
    pub(super) grid_cols: usize,
    pub(super) loading: bool,
    pub(super) pending_load: Option<Receiver<LoadEvent>>,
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
