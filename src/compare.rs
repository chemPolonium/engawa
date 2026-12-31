//! Background file and directory comparison for the Compare panel.
//!
//! Comparison runs on a worker thread with a cancellation flag so recursive
//! trees and content checks never block rendering. Entries are bounded by a
//! fixed limit and report truncation when exceeded.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};

pub const COMPARE_ENTRY_LIMIT: usize = 10_000;
const COMPARE_CHUNK: usize = 64 * 1024;
const COMPARE_TEXT_LIMIT: u64 = 512 * 1024;
const COMPARE_DIFF_LINE_LIMIT: usize = 200;
const COMPARE_DIFF_OUTPUT_LIMIT: usize = 120;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CompareMode {
    #[default]
    Content,
    Size,
    Time,
}

impl CompareMode {
    pub fn label(self) -> &'static str {
        match self {
            CompareMode::Content => "content",
            CompareMode::Size => "size",
            CompareMode::Time => "time",
        }
    }

    pub fn code(self) -> &'static str {
        match self {
            CompareMode::Content => "content",
            CompareMode::Size => "size",
            CompareMode::Time => "time",
        }
    }

    pub fn from_code(code: &str) -> Option<Self> {
        match code {
            "content" => Some(CompareMode::Content),
            "size" => Some(CompareMode::Size),
            "time" | "modified" => Some(CompareMode::Time),
            _ => None,
        }
    }

    pub fn next(self) -> Self {
        match self {
            CompareMode::Content => CompareMode::Size,
            CompareMode::Size => CompareMode::Time,
            CompareMode::Time => CompareMode::Content,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SyncDirection {
    Left,
    Right,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompareStatus {
    Equal,
    Modified,
    LeftOnly,
    RightOnly,
    TypeDiffers,
}

impl CompareStatus {
    pub fn label(self) -> &'static str {
        match self {
            CompareStatus::Equal => "Equal",
            CompareStatus::Modified => "Modified",
            CompareStatus::LeftOnly => "Left only",
            CompareStatus::RightOnly => "Right only",
            CompareStatus::TypeDiffers => "Type differs",
        }
    }

    pub fn equal(self) -> bool {
        self == CompareStatus::Equal
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompareEntry {
    pub relative: PathBuf,
    pub status: CompareStatus,
    pub left_path: Option<PathBuf>,
    pub right_path: Option<PathBuf>,
    pub left_size: Option<u64>,
    pub right_size: Option<u64>,
    pub detail: String,
}

#[derive(Clone, Debug)]
pub struct CompareResult {
    pub left_root: PathBuf,
    pub right_root: PathBuf,
    pub mode: CompareMode,
    pub entries: Vec<CompareEntry>,
    pub detail_lines: Vec<String>,
    pub truncated: bool,
    pub error: Option<String>,
}

impl CompareResult {
    pub fn difference_count(&self) -> usize {
        self.entries
            .iter()
            .filter(|entry| !entry.status.equal())
            .count()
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
}

#[derive(Clone, Debug)]
struct EntryInfo {
    path: PathBuf,
    is_dir: bool,
    is_symlink: bool,
    size: u64,
    modified: u64,
    link_target: Option<PathBuf>,
}

fn time_secs(time: std::io::Result<std::time::SystemTime>) -> u64 {
    time.ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

fn collect_tree(
    root: &Path,
    cancel: &AtomicBool,
) -> Result<(BTreeMap<PathBuf, EntryInfo>, bool), String> {
    let mut map = BTreeMap::new();
    let mut stack = vec![(root.to_path_buf(), PathBuf::new())];
    let mut truncated = false;
    while let Some((dir, relative)) = stack.pop() {
        if cancel.load(Ordering::Relaxed) {
            return Err("comparison cancelled".into());
        }
        let Ok(read) = fs::read_dir(&dir) else {
            continue;
        };
        let mut children: Vec<_> = read.flatten().collect();
        children.sort_by_key(|entry| entry.file_name());
        for child in children {
            if cancel.load(Ordering::Relaxed) {
                return Err("comparison cancelled".into());
            }
            if map.len() >= COMPARE_ENTRY_LIMIT {
                truncated = true;
                return Ok((map, truncated));
            }
            let Ok(file_type) = child.file_type() else {
                continue;
            };
            let path = child.path();
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            let is_dir = file_type.is_dir();
            let is_symlink = file_type.is_symlink();
            let relative_path = relative.join(child.file_name());
            let link_target = if is_symlink {
                fs::read_link(&path).ok()
            } else {
                None
            };
            if is_dir {
                stack.push((path.clone(), relative_path.clone()));
            }
            map.insert(
                relative_path,
                EntryInfo {
                    path,
                    is_dir,
                    is_symlink,
                    size: if is_dir { 0 } else { meta.len() },
                    modified: time_secs(meta.modified()),
                    link_target,
                },
            );
        }
    }
    Ok((map, truncated))
}

fn files_first_difference(
    left: &Path,
    right: &Path,
    cancel: &AtomicBool,
) -> Result<Option<u64>, String> {
    let mut left_file = fs::File::open(left).map_err(|err| format!("open left: {err}"))?;
    let mut right_file = fs::File::open(right).map_err(|err| format!("open right: {err}"))?;
    let mut left_buf = vec![0u8; COMPARE_CHUNK];
    let mut right_buf = vec![0u8; COMPARE_CHUNK];
    let mut offset = 0u64;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err("comparison cancelled".into());
        }
        let left_read = read_chunk(&mut left_file, &mut left_buf)?;
        let right_read = read_chunk(&mut right_file, &mut right_buf)?;
        let common = left_read.min(right_read);
        if let Some(index) = left_buf[..common]
            .iter()
            .zip(right_buf[..common].iter())
            .position(|(left, right)| left != right)
        {
            return Ok(Some(offset + index as u64));
        }
        offset += common as u64;
        if left_read != right_read {
            return Ok(Some(offset));
        }
        if left_read == 0 {
            return Ok(None);
        }
    }
}

fn read_chunk(file: &mut fs::File, buffer: &mut [u8]) -> Result<usize, String> {
    let mut total = 0usize;
    while total < buffer.len() {
        match file.read(&mut buffer[total..]) {
            Ok(0) => break,
            Ok(read) => total += read,
            Err(err) => return Err(format!("read: {err}")),
        }
    }
    Ok(total)
}

fn read_text_preview(path: &Path) -> Option<String> {
    let meta = fs::metadata(path).ok()?;
    if meta.len() > COMPARE_TEXT_LIMIT {
        return None;
    }
    let bytes = fs::read(path).ok()?;
    if bytes.iter().take(4096).any(|byte| *byte == 0) {
        return None;
    }
    String::from_utf8(bytes).ok()
}

fn text_diff_lines(left: &Path, right: &Path) -> Vec<String> {
    let Some(left_text) = read_text_preview(left) else {
        return Vec::new();
    };
    let Some(right_text) = read_text_preview(right) else {
        return Vec::new();
    };
    let left_lines: Vec<&str> = left_text.lines().collect();
    let right_lines: Vec<&str> = right_text.lines().collect();
    if left_lines.len() > COMPARE_DIFF_LINE_LIMIT || right_lines.len() > COMPARE_DIFF_LINE_LIMIT {
        return vec![format!(
            "(diff preview skipped: more than {COMPARE_DIFF_LINE_LIMIT} lines)"
        )];
    }
    let rows = left_lines.len();
    let cols = right_lines.len();
    let mut lcs = vec![vec![0u32; cols + 1]; rows + 1];
    for row in (0..rows).rev() {
        for col in (0..cols).rev() {
            lcs[row][col] = if left_lines[row] == right_lines[col] {
                lcs[row + 1][col + 1] + 1
            } else {
                lcs[row + 1][col].max(lcs[row][col + 1])
            };
        }
    }
    let mut out = Vec::new();
    let mut row = 0usize;
    let mut col = 0usize;
    while row < rows && col < cols {
        if left_lines[row] == right_lines[col] {
            out.push(format!("  {}", left_lines[row]));
            row += 1;
            col += 1;
        } else if lcs[row + 1][col] >= lcs[row][col + 1] {
            out.push(format!("- {}", left_lines[row]));
            row += 1;
        } else {
            out.push(format!("+ {}", right_lines[col]));
            col += 1;
        }
        if out.len() > COMPARE_DIFF_OUTPUT_LIMIT {
            break;
        }
    }
    while row < rows && out.len() <= COMPARE_DIFF_OUTPUT_LIMIT {
        out.push(format!("- {}", left_lines[row]));
        row += 1;
    }
    while col < cols && out.len() <= COMPARE_DIFF_OUTPUT_LIMIT {
        out.push(format!("+ {}", right_lines[col]));
        col += 1;
    }
    if out.len() > COMPARE_DIFF_OUTPUT_LIMIT {
        out.truncate(COMPARE_DIFF_OUTPUT_LIMIT);
        out.push("… diff truncated".into());
    }
    out
}

fn entry_relative(left: &Path, right: &Path) -> PathBuf {
    let left_name = left
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_else(|| left.display().to_string());
    let right_name = right
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_else(|| right.display().to_string());
    if left_name == right_name {
        PathBuf::from(left_name)
    } else {
        PathBuf::from(format!("{left_name} ↔ {right_name}"))
    }
}

fn compare_pair(
    relative: &Path,
    left: &EntryInfo,
    right: &EntryInfo,
    mode: CompareMode,
    cancel: &AtomicBool,
    detail_lines: &mut Vec<String>,
    single_roots: bool,
) -> CompareEntry {
    let base = |status: CompareStatus, detail: String| CompareEntry {
        relative: relative.to_path_buf(),
        status,
        left_path: Some(left.path.clone()),
        right_path: Some(right.path.clone()),
        left_size: Some(left.size),
        right_size: Some(right.size),
        detail,
    };
    if left.is_dir != right.is_dir {
        return base(
            CompareStatus::TypeDiffers,
            format!(
                "{} vs {}",
                if left.is_dir { "directory" } else { "file" },
                if right.is_dir { "directory" } else { "file" }
            ),
        );
    }
    if left.is_dir {
        return base(CompareStatus::Equal, "directory".into());
    }
    if left.is_symlink || right.is_symlink {
        if left.is_symlink != right.is_symlink {
            return base(CompareStatus::TypeDiffers, "symlink vs file".into());
        }
        if left.link_target == right.link_target {
            return base(CompareStatus::Equal, "same symlink target".into());
        }
        return base(CompareStatus::Modified, "link target differs".into());
    }
    match mode {
        CompareMode::Size => {
            if left.size == right.size {
                base(CompareStatus::Equal, "same size".into())
            } else {
                base(
                    CompareStatus::Modified,
                    format!("size {} vs {}", left.size, right.size),
                )
            }
        }
        CompareMode::Time => {
            if left.size != right.size {
                base(
                    CompareStatus::Modified,
                    format!("size {} vs {}", left.size, right.size),
                )
            } else if left.modified != right.modified {
                base(CompareStatus::Modified, "modified time differs".into())
            } else {
                base(CompareStatus::Equal, "same size and modified time".into())
            }
        }
        CompareMode::Content => {
            if left.size != right.size {
                return base(
                    CompareStatus::Modified,
                    format!("size {} vs {}", left.size, right.size),
                );
            }
            match files_first_difference(&left.path, &right.path, cancel) {
                Ok(None) => base(CompareStatus::Equal, "identical".into()),
                Ok(Some(offset)) => {
                    if single_roots {
                        *detail_lines = text_diff_lines(&left.path, &right.path);
                    }
                    base(
                        CompareStatus::Modified,
                        format!("differs at byte offset {offset}"),
                    )
                }
                Err(err) => base(CompareStatus::Modified, format!("cannot compare: {err}")),
            }
        }
    }
}

fn compare_roots(
    left_root: &Path,
    right_root: &Path,
    mode: CompareMode,
    cancel: &AtomicBool,
) -> Result<CompareResult, String> {
    let left_meta =
        fs::symlink_metadata(left_root).map_err(|err| format!("{}: {err}", left_root.display()))?;
    let right_meta = fs::symlink_metadata(right_root)
        .map_err(|err| format!("{}: {err}", right_root.display()))?;
    let left_is_dir = left_meta.is_dir();
    let right_is_dir = right_meta.is_dir();
    if !left_is_dir || !right_is_dir {
        let left = EntryInfo {
            path: left_root.to_path_buf(),
            is_dir: left_is_dir,
            is_symlink: left_meta.file_type().is_symlink(),
            size: if left_is_dir { 0 } else { left_meta.len() },
            modified: time_secs(left_meta.modified()),
            link_target: if left_meta.file_type().is_symlink() {
                fs::read_link(left_root).ok()
            } else {
                None
            },
        };
        let right = EntryInfo {
            path: right_root.to_path_buf(),
            is_dir: right_is_dir,
            is_symlink: right_meta.file_type().is_symlink(),
            size: if right_is_dir { 0 } else { right_meta.len() },
            modified: time_secs(right_meta.modified()),
            link_target: if right_meta.file_type().is_symlink() {
                fs::read_link(right_root).ok()
            } else {
                None
            },
        };
        let mut detail_lines = Vec::new();
        let entry = compare_pair(
            &entry_relative(left_root, right_root),
            &left,
            &right,
            mode,
            cancel,
            &mut detail_lines,
            true,
        );
        return Ok(CompareResult {
            left_root: left_root.to_path_buf(),
            right_root: right_root.to_path_buf(),
            mode,
            entries: vec![entry],
            detail_lines,
            truncated: false,
            error: None,
        });
    }

    let (left_map, left_truncated) = collect_tree(left_root, cancel)?;
    let (right_map, right_truncated) = collect_tree(right_root, cancel)?;
    let keys: BTreeSet<PathBuf> = left_map.keys().chain(right_map.keys()).cloned().collect();
    let mut entries = Vec::with_capacity(keys.len());
    let mut detail_lines = Vec::new();
    for relative in keys {
        if cancel.load(Ordering::Relaxed) {
            return Err("comparison cancelled".into());
        }
        match (left_map.get(&relative), right_map.get(&relative)) {
            (Some(left), Some(right)) => {
                entries.push(compare_pair(
                    &relative,
                    left,
                    right,
                    mode,
                    cancel,
                    &mut detail_lines,
                    false,
                ));
            }
            (Some(left), None) => entries.push(CompareEntry {
                relative,
                status: CompareStatus::LeftOnly,
                left_path: Some(left.path.clone()),
                right_path: None,
                left_size: Some(left.size),
                right_size: None,
                detail: "only on left".into(),
            }),
            (None, Some(right)) => entries.push(CompareEntry {
                relative,
                status: CompareStatus::RightOnly,
                left_path: None,
                right_path: Some(right.path.clone()),
                left_size: None,
                right_size: Some(right.size),
                detail: "only on right".into(),
            }),
            (None, None) => {}
        }
    }
    Ok(CompareResult {
        left_root: left_root.to_path_buf(),
        right_root: right_root.to_path_buf(),
        mode,
        entries,
        detail_lines,
        truncated: left_truncated || right_truncated,
        error: None,
    })
}

/// Start a background comparison and return the result receiver. Cancellation
/// is cooperative via `cancel`; dropping the receiver makes the worker stop as
/// soon as it tries to send the final result.
pub fn spawn_compare(
    left: PathBuf,
    right: PathBuf,
    mode: CompareMode,
    cancel: Arc<AtomicBool>,
) -> Receiver<CompareResult> {
    let (tx, rx) = mpsc::channel();
    let worker_left = left.clone();
    let worker_right = right.clone();
    let _ = std::thread::Builder::new()
        .name("engawa-compare".into())
        .spawn(move || {
            let result = match compare_roots(&worker_left, &worker_right, mode, &cancel) {
                Ok(result) => result,
                Err(err) => CompareResult {
                    left_root: worker_left,
                    right_root: worker_right,
                    mode,
                    entries: Vec::new(),
                    detail_lines: Vec::new(),
                    truncated: false,
                    error: Some(err),
                },
            };
            let _ = tx.send(result);
        });
    rx
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "engawa-compare-test-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn run(left: &Path, right: &Path, mode: CompareMode) -> CompareResult {
        let receiver = spawn_compare(
            left.to_path_buf(),
            right.to_path_buf(),
            mode,
            Arc::new(AtomicBool::new(false)),
        );
        receiver
            .recv_timeout(std::time::Duration::from_secs(10))
            .unwrap()
    }

    #[test]
    fn file_compare_reports_identical_binary_and_text_differences() {
        let dir = temp_dir("files");
        let left = dir.join("left.txt");
        let right = dir.join("right.txt");
        fs::write(&left, b"alpha\nbeta\n").unwrap();
        fs::write(&right, b"alpha\nbeta\n").unwrap();
        let equal = run(&left, &right, CompareMode::Content);
        assert_eq!(equal.entries.len(), 1);
        assert_eq!(equal.entries[0].status, CompareStatus::Equal);
        assert!(equal.detail_lines.is_empty());

        fs::write(&right, b"alpha\nBETA\n").unwrap();
        let changed = run(&left, &right, CompareMode::Content);
        assert_eq!(changed.entries[0].status, CompareStatus::Modified);
        assert!(
            changed.entries[0].detail.contains("byte offset"),
            "{:?}",
            changed.entries[0]
        );
        assert!(
            changed.detail_lines.iter().any(|line| line == "- beta"),
            "{:?}",
            changed.detail_lines
        );
        assert!(
            changed.detail_lines.iter().any(|line| line == "+ BETA"),
            "{:?}",
            changed.detail_lines
        );

        let binary_left = dir.join("left.bin");
        let binary_right = dir.join("right.bin");
        fs::write(&binary_left, [0u8, 1, 2, 3, 4]).unwrap();
        fs::write(&binary_right, [0u8, 1, 9, 3, 4]).unwrap();
        let binary = run(&binary_left, &binary_right, CompareMode::Content);
        assert_eq!(binary.entries[0].status, CompareStatus::Modified);
        assert!(
            binary.entries[0].detail.contains("offset 2"),
            "{:?}",
            binary.entries[0]
        );
        assert!(binary.detail_lines.is_empty());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn directory_compare_reports_structure_and_supports_modes() {
        let dir = temp_dir("dirs");
        let left = dir.join("left");
        let right = dir.join("right");
        fs::create_dir_all(left.join("nested")).unwrap();
        fs::create_dir_all(&right).unwrap();
        fs::write(left.join("same.txt"), b"same").unwrap();
        fs::write(right.join("same.txt"), b"same").unwrap();
        fs::write(left.join("changed.txt"), b"abcd").unwrap();
        fs::write(right.join("changed.txt"), b"wxyz").unwrap();
        fs::write(left.join("only-left.txt"), b"l").unwrap();
        fs::write(right.join("only-right.txt"), b"r").unwrap();
        fs::write(left.join("nested").join("deep.txt"), b"deep").unwrap();

        let result = run(&left, &right, CompareMode::Content);
        assert!(result.error.is_none(), "{:?}", result.error);
        let status = |relative: &str| {
            result
                .entries
                .iter()
                .find(|entry| entry.relative == Path::new(relative))
                .map(|entry| entry.status)
        };
        assert_eq!(status("same.txt"), Some(CompareStatus::Equal));
        assert_eq!(status("changed.txt"), Some(CompareStatus::Modified));
        assert_eq!(status("only-left.txt"), Some(CompareStatus::LeftOnly));
        assert_eq!(status("only-right.txt"), Some(CompareStatus::RightOnly));
        assert_eq!(status("nested"), Some(CompareStatus::LeftOnly));
        assert_eq!(status("nested/deep.txt"), Some(CompareStatus::LeftOnly));
        assert_eq!(result.difference_count(), 5);

        // Size mode treats same-size changed files as equal.
        let by_size = run(&left, &right, CompareMode::Size);
        let changed_size = by_size
            .entries
            .iter()
            .find(|entry| entry.relative == Path::new("changed.txt"))
            .unwrap();
        assert_eq!(changed_size.status, CompareStatus::Equal);

        // Exportable differing paths include both sides.
        let paths = result.difference_paths();
        assert!(paths.contains(&left.join("changed.txt")));
        assert!(paths.contains(&right.join("changed.txt")));
        assert!(paths.contains(&left.join("only-left.txt")));
        assert!(paths.contains(&right.join("only-right.txt")));
        assert!(!paths.contains(&left.join("same.txt")));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn compare_mode_cycle_and_persistence_codes_cover_time() {
        assert_eq!(CompareMode::Content.next(), CompareMode::Size);
        assert_eq!(CompareMode::Size.next(), CompareMode::Time);
        assert_eq!(CompareMode::Time.next(), CompareMode::Content);
        assert_eq!(CompareMode::Time.label(), "time");
        assert_eq!(CompareMode::Time.code(), "time");
        assert_eq!(CompareMode::from_code("time"), Some(CompareMode::Time));
        assert_eq!(CompareMode::from_code("modified"), Some(CompareMode::Time));
    }
}
