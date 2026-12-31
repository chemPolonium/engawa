//! Background path collection for the quick file locator.
//!
//! The UI owns the modal state and fuzzy filtering; this module only walks a
//! root directory on a worker thread and streams bounded batches so large
//! trees do not block rendering.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};

use canvat::Rect;

use crate::buffer::LogicalBuffer;
use crate::commands::InvocationContext;

/// Hard cap on paths collected for one locate session.
pub const LOCATE_PATH_LIMIT: usize = 20_000;
const LOCATE_BATCH_SIZE: usize = 256;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuickPickKind {
    Command,
    Locate,
}

#[derive(Clone, Debug)]
pub enum QuickPickValue {
    Command(String),
    Path(PathBuf),
}

#[derive(Clone, Debug)]
pub struct QuickPickItem {
    pub label: String,
    pub detail: String,
    pub value: QuickPickValue,
    pub unavailable: Option<String>,
}

pub struct QuickPickState {
    pub kind: QuickPickKind,
    pub title: String,
    pub input: LogicalBuffer,
    pub context: InvocationContext,
    pub items: Vec<QuickPickItem>,
    pub filtered: Vec<usize>,
    pub selected: usize,
    pub loading: bool,
    pub capped: bool,
    pub error: Option<String>,
    pub receiver: Option<Receiver<Vec<LocateEntry>>>,
    pub root: Option<PathBuf>,
}

impl QuickPickState {
    pub fn refresh_filtered(&mut self, reset_selection: bool) {
        let query = self.input.text().trim().to_string();
        if query.is_empty() {
            self.filtered = (0..self.items.len()).collect();
        } else {
            let needle_lower = query.to_lowercase();
            let mut scored: Vec<(i32, usize)> = self
                .items
                .iter()
                .enumerate()
                .filter_map(|(index, item)| {
                    if let Some((score, _)) = fuzzy_match_indices(&item.label, &query) {
                        Some((score, index))
                    } else if item.detail.to_lowercase().contains(&needle_lower) {
                        Some((10_000, index))
                    } else {
                        None
                    }
                })
                .collect();
            scored.sort_by(|left, right| left.0.cmp(&right.0).then(left.1.cmp(&right.1)));
            self.filtered = scored.into_iter().map(|(_, index)| index).collect();
        }
        if reset_selection || self.filtered.is_empty() {
            self.selected = 0;
        } else {
            self.selected = self.selected.min(self.filtered.len() - 1);
        }
        self.error = None;
    }

    pub fn move_selection(&mut self, delta: i32) {
        if self.filtered.is_empty() {
            self.selected = 0;
            return;
        }
        let max = self.filtered.len().saturating_sub(1) as i32;
        self.selected = (self.selected as i32 + delta).clamp(0, max) as usize;
    }

    pub fn set_selection(&mut self, index: usize) {
        if self.filtered.is_empty() {
            self.selected = 0;
        } else {
            self.selected = index.min(self.filtered.len() - 1);
        }
    }

    pub fn selected_item(&self) -> Option<&QuickPickItem> {
        let index = *self.filtered.get(self.selected)?;
        self.items.get(index)
    }

    pub fn visible_start(&self, rows: usize) -> usize {
        if rows == 0 || self.filtered.len() <= rows {
            return 0;
        }
        let max_start = self.filtered.len() - rows;
        self.selected.saturating_sub(rows / 2).min(max_start)
    }

    pub fn poll_scan(&mut self) {
        let Some(root) = self.root.clone() else {
            return;
        };
        let previous_label = self.selected_item().map(|item| item.label.clone());
        let mut changed = false;
        let mut disconnected = false;
        if let Some(receiver) = &self.receiver {
            loop {
                match receiver.try_recv() {
                    Ok(batch) => {
                        for entry in batch {
                            if self.items.len() >= LOCATE_PATH_LIMIT {
                                self.capped = true;
                                continue;
                            }
                            let mut label = locate_label(&root, &entry.path);
                            if entry.is_dir {
                                label.push('/');
                            }
                            self.items.push(QuickPickItem {
                                label,
                                detail: if entry.is_dir {
                                    "directory".into()
                                } else {
                                    "file".into()
                                },
                                value: QuickPickValue::Path(entry.path),
                                unavailable: None,
                            });
                            changed = true;
                        }
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        disconnected = true;
                        break;
                    }
                }
            }
        }
        if disconnected {
            self.receiver = None;
            self.loading = false;
            if self.items.len() >= LOCATE_PATH_LIMIT {
                self.capped = true;
            }
        }
        if changed {
            // Preserve the highlighted row when the scan streams more results.
            self.refresh_filtered(false);
            if let Some(label) = previous_label
                && let Some(position) = self.filtered.iter().position(|index| {
                    self.items
                        .get(*index)
                        .is_some_and(|item| item.label == label)
                })
            {
                self.selected = position;
            }
        }
    }
}

pub fn quick_pick_rect(width: u16, height: u16) -> Rect {
    let w = width.saturating_sub(8).clamp(36.min(width), 92).min(width);
    let h = height
        .saturating_sub(6)
        .clamp(9.min(height), 20)
        .min(height);
    let x = width.saturating_sub(w) / 2;
    let y = height.saturating_sub(h) / 2;
    Rect::new(x, y, w, h)
}

pub fn quick_pick_input_rect(rect: Rect) -> Rect {
    Rect::new(
        rect.x.saturating_add(4),
        rect.y.saturating_add(2),
        rect.w.saturating_sub(6),
        1,
    )
}

pub fn quick_pick_list_rect(rect: Rect) -> Rect {
    let rows = rect.h.saturating_sub(6).max(1);
    Rect::new(
        rect.x.saturating_add(2),
        rect.y.saturating_add(4),
        rect.w.saturating_sub(4),
        rows,
    )
}

fn lower_char(ch: char) -> char {
    ch.to_lowercase().next().unwrap_or(ch)
}

fn boundary_at(chars: &[char], index: usize) -> bool {
    if index == 0 || matches!(chars.get(index), Some('_' | '-' | '.' | '/')) {
        return true;
    }
    if index > 0 && matches!(chars.get(index - 1), Some('_' | '-' | '.' | '/')) {
        return true;
    }
    index > 0
        && chars.get(index - 1).is_some_and(|ch| ch.is_lowercase())
        && chars.get(index).is_some_and(|ch| ch.is_uppercase())
}

/// Fuzzy ranking adapted from roxy-can's script editor: exact prefix matches
/// rank first, then contiguous substrings, then ordered subsequences with
/// boundary hits and smaller gaps preferred. Lower score is better; `None`
/// means no match. Returns matched character indices for highlighting.
pub fn fuzzy_match_indices(candidate: &str, needle: &str) -> Option<(i32, Vec<usize>)> {
    if needle.is_empty() {
        return Some((0, Vec::new()));
    }
    let cand_chars: Vec<char> = candidate.chars().collect();
    let cand_lower: Vec<char> = cand_chars.iter().map(|ch| lower_char(*ch)).collect();
    let needle_lower: Vec<char> = needle.chars().map(lower_char).collect();
    if needle_lower.is_empty() {
        return Some((0, Vec::new()));
    }
    if cand_lower.len() < needle_lower.len() {
        return None;
    }
    if needle_lower.len() == 1 {
        return (cand_lower[0] == needle_lower[0])
            .then_some(((cand_lower.len() - 1) as i32, vec![0]));
    }
    if cand_lower[..needle_lower.len()] == needle_lower[..] {
        return Some((
            (cand_lower.len() - needle_lower.len()) as i32,
            (0..needle_lower.len()).collect(),
        ));
    }
    if let Some(position) = cand_lower
        .windows(needle_lower.len())
        .position(|window| window == needle_lower.as_slice())
    {
        let boundary = boundary_at(&cand_chars, position);
        let score = 100 + position as i32 * 4 + (cand_lower.len() - needle_lower.len()) as i32 * 2
            - if boundary { 25 } else { 0 };
        return Some((score, (position..position + needle_lower.len()).collect()));
    }
    let mut matched = 0usize;
    let mut first = None;
    let mut previous = None;
    let mut gaps = 0i32;
    let mut boundary_bonus = 0i32;
    let mut indices = Vec::with_capacity(needle_lower.len());
    for (index, &ch) in cand_lower.iter().enumerate() {
        if matched >= needle_lower.len() {
            break;
        }
        if ch != needle_lower[matched] {
            continue;
        }
        if let Some(prev) = previous {
            gaps += index.saturating_sub(prev + 1) as i32;
        } else {
            first = Some(index);
        }
        if boundary_at(&cand_chars, index) {
            boundary_bonus += 1;
        }
        previous = Some(index);
        indices.push(index);
        matched += 1;
    }
    if matched < needle_lower.len() {
        return None;
    }
    let first = first.unwrap_or(0) as i32;
    let length_penalty = (cand_lower.len() - needle_lower.len()) as i32 * 2;
    let score = 300 + first * 4 + gaps * 3 + length_penalty - boundary_bonus * 8;
    Some((score, indices))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocateEntry {
    pub path: PathBuf,
    pub is_dir: bool,
}

/// Spawn a background depth-first scan under `root`, streaming path batches in
/// roughly alphabetical order. `.git` directories are skipped and symbolic
/// link directories are not descended into (avoiding loops); the cap bounds
/// memory and completion time on very large trees.
pub fn spawn_locate_scan(root: PathBuf) -> Receiver<Vec<LocateEntry>> {
    let (tx, rx) = mpsc::channel();
    let _ = std::thread::Builder::new()
        .name("engawa-locate".into())
        .spawn(move || {
            let mut stack = vec![root];
            let mut batch = Vec::with_capacity(LOCATE_BATCH_SIZE);
            let mut collected = 0usize;
            while let Some(dir) = stack.pop() {
                let Ok(read) = std::fs::read_dir(&dir) else {
                    continue;
                };
                let mut children: Vec<_> = read.flatten().collect();
                children.sort_by_key(|entry| entry.file_name());
                // Push subdirectories in reverse so alphabetical order is
                // preserved when the LIFO stack pops them.
                let mut subdirs = Vec::new();
                for entry in children {
                    if collected >= LOCATE_PATH_LIMIT {
                        break;
                    }
                    let name = entry.file_name();
                    if name == ".git" {
                        continue;
                    }
                    let Ok(file_type) = entry.file_type() else {
                        continue;
                    };
                    let path = entry.path();
                    let is_dir = file_type.is_dir();
                    if is_dir {
                        subdirs.push(path.clone());
                    }
                    batch.push(LocateEntry { path, is_dir });
                    collected += 1;
                    if batch.len() >= LOCATE_BATCH_SIZE {
                        if tx.send(std::mem::take(&mut batch)).is_err() {
                            return;
                        }
                        batch = Vec::with_capacity(LOCATE_BATCH_SIZE);
                    }
                }
                for subdir in subdirs.into_iter().rev() {
                    stack.push(subdir);
                }
                if collected >= LOCATE_PATH_LIMIT {
                    break;
                }
            }
            if !batch.is_empty() {
                let _ = tx.send(batch);
            }
        });
    rx
}

/// Relative display label of an entry beneath `root`.
pub fn locate_label(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .display()
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "engawa-quick-pick-test-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn collect(receiver: Receiver<Vec<LocateEntry>>) -> Vec<LocateEntry> {
        let mut entries = Vec::new();
        while let Ok(batch) = receiver.recv() {
            entries.extend(batch);
        }
        entries
    }

    #[test]
    fn locate_scan_streams_directories_and_files_and_skips_git() {
        let root = temp_dir("scan");
        std::fs::create_dir_all(root.join("src").join("nested")).unwrap();
        std::fs::create_dir_all(root.join(".git")).unwrap();
        std::fs::write(root.join("alpha.txt"), b"a").unwrap();
        std::fs::write(root.join("src").join("main.rs"), b"m").unwrap();
        std::fs::write(root.join("src").join("nested").join("deep.txt"), b"d").unwrap();
        std::fs::write(root.join(".git").join("config"), b"g").unwrap();

        let entries = collect(spawn_locate_scan(root.clone()));
        let labels: Vec<String> = entries
            .iter()
            .map(|entry| locate_label(&root, &entry.path))
            .collect();
        assert!(labels.iter().any(|label| label == "alpha.txt"));
        assert!(labels.iter().any(|label| label == "src"));
        assert!(
            labels.iter().any(|label| label.ends_with("main.rs")),
            "{labels:?}"
        );
        assert!(
            labels.iter().any(|label| label.ends_with("deep.txt")),
            "{labels:?}"
        );
        assert!(
            !labels.iter().any(|label| label.contains(".git")),
            "{labels:?}"
        );
        assert!(
            entries
                .iter()
                .find(|entry| entry.path.ends_with("src"))
                .is_some_and(|entry| entry.is_dir)
        );
        assert!(
            entries
                .iter()
                .find(|entry| entry.path.ends_with("alpha.txt"))
                .is_some_and(|entry| !entry.is_dir)
        );
        std::fs::remove_dir_all(root).unwrap();
    }
}
