//! Background path collection for the quick file locator.
//!
//! The UI owns the modal state and fuzzy filtering; this module only walks a
//! root directory on a worker thread and streams bounded batches so large
//! trees do not block rendering.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};

/// Hard cap on paths collected for one locate session.
pub const LOCATE_PATH_LIMIT: usize = 20_000;
const LOCATE_BATCH_SIZE: usize = 256;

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
