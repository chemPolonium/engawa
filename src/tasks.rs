//! Background task queue for expensive filesystem work.
//!
//! Task state lives here, independent from any panel that displays it. Closing
//! a task panel never cancels a task; tasks keep running and call the notifier
//! to wake the UI when progress changes.

use std::io::{BufRead, BufReader, Read};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use canvat::RepaintHandle;

use crate::fs_ops::{
    CompareResult, FsError, SearchHit, SearchOptions, TaskControl, check_destination_conflict,
    check_disk_space, compare_files_with_progress, copy_path_with_progress, count_entries,
    delete_path_with_progress, fingerprint_path, hash_file_with_progress, move_to_recycle_bin,
    search_content_with_options, search_match_span, search_name_with_options, total_size,
    verify_copied_path,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TaskKind {
    Copy,
    Move,
    Delete,
    Recycle,
    Hash,
    Compare,
    Search,
    ContentSearch,
    Process,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TaskUnit {
    Bytes,
    Items,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TaskStatus {
    Queued,
    Running,
    Paused,
    Cancelling,
    Cancelled,
    Done,
    Failed,
}

impl TaskStatus {
    pub fn label(self) -> &'static str {
        match self {
            TaskStatus::Queued => "queued",
            TaskStatus::Running => "running",
            TaskStatus::Paused => "paused",
            TaskStatus::Cancelling => "cancelling",
            TaskStatus::Cancelled => "cancelled",
            TaskStatus::Done => "done",
            TaskStatus::Failed => "failed",
        }
    }

    pub fn finished(self) -> bool {
        matches!(
            self,
            TaskStatus::Cancelled | TaskStatus::Done | TaskStatus::Failed
        )
    }

    pub fn active(self) -> bool {
        matches!(
            self,
            TaskStatus::Queued | TaskStatus::Running | TaskStatus::Paused | TaskStatus::Cancelling
        )
    }
}

/// Undo metadata attached to a completed copy/move task. Undo is only offered
/// when the destination did not exist before the task (overwrites cannot be
/// safely reversed) and the destination fingerprint was captured on success.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TaskUndo {
    Copy {
        source: PathBuf,
        destination: PathBuf,
        destination_fingerprint: String,
    },
    Move {
        source: PathBuf,
        destination: PathBuf,
        destination_fingerprint: String,
    },
}

#[derive(Clone, Debug)]
pub struct TaskRecord {
    pub id: u64,
    pub kind: TaskKind,
    pub label: String,
    pub status: TaskStatus,
    pub done: u64,
    pub total: u64,
    pub unit: TaskUnit,
    pub message: Option<String>,
    pub control: TaskControl,
    pub undo: Option<TaskUndo>,
}

impl TaskRecord {
    pub fn ratio(&self) -> f32 {
        if self.total == 0 {
            match self.status {
                TaskStatus::Done => 1.0,
                _ => 0.0,
            }
        } else {
            (self.done as f32 / self.total as f32).clamp(0.0, 1.0)
        }
    }
}

type JobFn = Box<
    dyn FnOnce(
            &Arc<TaskManager>,
            u64,
            &TaskControl,
            &mut dyn FnMut(u64, Option<u64>),
        ) -> Result<String, FsError>
        + Send,
>;

struct TaskInner {
    tasks: Vec<TaskRecord>,
    jobs: std::collections::HashMap<u64, JobFn>,
    next_id: u64,
    max_concurrent: usize,
}

fn sort_search_hits(hits: &mut [SearchHit]) {
    hits.sort_by(|left, right| {
        (
            &left.path,
            left.line.unwrap_or(0),
            left.column.unwrap_or(0),
            left.text.as_deref().unwrap_or(""),
        )
            .cmp(&(
                &right.path,
                right.line.unwrap_or(0),
                right.column.unwrap_or(0),
                right.text.as_deref().unwrap_or(""),
            ))
    });
}

fn byte_column_to_char_column(text: &str, byte_column: u64) -> u64 {
    let offset = byte_column.saturating_sub(1) as usize;
    let mut boundary = offset.min(text.len());
    while boundary > 0 && !text.is_char_boundary(boundary) {
        boundary -= 1;
    }
    text[..boundary].chars().count() as u64 + 1
}

/// Parse one `rg --vimgrep` output line (`path:line:column:text`). Windows
/// drive prefixes and colons inside the path are handled by locating the first
/// `:<digits>:<digits>:` separator after the path start.
fn parse_vimgrep_search_hit(
    line: &str,
    pattern: &str,
    options: SearchOptions,
) -> Option<SearchHit> {
    let bytes = line.as_bytes();
    let mut found: Option<(usize, u64, u64, usize)> = None;
    let mut index = 0usize;
    while index < bytes.len() {
        if bytes[index] == b':' {
            let line_start = index + 1;
            let mut line_end = line_start;
            while line_end < bytes.len() && bytes[line_end].is_ascii_digit() {
                line_end += 1;
            }
            if line_end > line_start && line_end < bytes.len() && bytes[line_end] == b':' {
                let column_start = line_end + 1;
                let mut column_end = column_start;
                while column_end < bytes.len() && bytes[column_end].is_ascii_digit() {
                    column_end += 1;
                }
                if column_end > column_start
                    && column_end < bytes.len()
                    && bytes[column_end] == b':'
                    && let (Ok(line_number), Ok(byte_column)) = (
                        line[line_start..line_end].parse::<u64>(),
                        line[column_start..column_end].parse::<u64>(),
                    )
                {
                    found = Some((index, line_number, byte_column, column_end + 1));
                    break;
                }
            }
        }
        index += 1;
    }
    let (path_end, line_number, byte_column, text_start) = found?;
    let path = PathBuf::from(&line[..path_end]);
    if path.as_os_str().is_empty() {
        return None;
    }
    let raw_text = line[text_start..].trim_end_matches(['\r', '\n']);
    let column = byte_column_to_char_column(raw_text, byte_column);
    let match_len = search_match_span(raw_text, pattern, options).and_then(|(start, end)| {
        if !options.use_regex || start as u64 + 1 == column {
            Some(end.saturating_sub(start))
        } else {
            None
        }
    });
    let mut text: String = raw_text.chars().take(2048).collect();
    if raw_text.chars().count() > 2048 {
        text.push('…');
    }
    Some(SearchHit::content(
        path,
        line_number,
        column,
        text,
        match_len,
    ))
}

pub struct TaskManager {
    inner: Mutex<TaskInner>,
    notifier: Mutex<Option<RepaintHandle>>,
    wake_counter: AtomicU64,
}

impl TaskManager {
    pub fn new() -> Arc<Self> {
        Self::with_max_concurrent(2)
    }

    pub fn with_max_concurrent(max_concurrent: usize) -> Arc<Self> {
        Arc::new(Self {
            inner: Mutex::new(TaskInner {
                tasks: Vec::new(),
                jobs: std::collections::HashMap::new(),
                next_id: 1,
                max_concurrent: max_concurrent.max(1),
            }),
            notifier: Mutex::new(None),
            wake_counter: AtomicU64::new(0),
        })
    }

    pub fn set_repaint_handle(&self, handle: RepaintHandle) {
        if let Ok(mut guard) = self.notifier.lock() {
            *guard = Some(handle);
        }
    }

    fn notify(&self) {
        if let Ok(guard) = self.notifier.lock()
            && let Some(handle) = guard.as_ref()
        {
            handle.request_repaint();
        }
    }

    pub fn snapshot(&self) -> Vec<TaskRecord> {
        self.inner
            .lock()
            .map(|inner| inner.tasks.clone())
            .unwrap_or_default()
    }

    pub fn get(&self, id: u64) -> Option<TaskRecord> {
        self.inner
            .lock()
            .ok()
            .and_then(|inner| inner.tasks.iter().find(|t| t.id == id).cloned())
    }

    pub fn active_count(&self) -> usize {
        self.inner
            .lock()
            .map(|inner| inner.tasks.iter().filter(|t| t.status.active()).count())
            .unwrap_or(0)
    }

    fn create_task(
        &self,
        kind: TaskKind,
        label: String,
        total: u64,
        unit: TaskUnit,
    ) -> (u64, TaskControl) {
        let control = TaskControl::new();
        let mut inner = self.inner.lock().expect("task manager lock");
        let id = inner.next_id;
        inner.next_id = inner.next_id.saturating_add(1);
        inner.tasks.push(TaskRecord {
            id,
            kind,
            label,
            status: TaskStatus::Queued,
            done: 0,
            total,
            unit,
            message: None,
            control: control.clone(),
            undo: None,
        });
        (id, control)
    }

    fn set_task_undo(&self, id: u64, undo: TaskUndo) {
        self.update(id, |task| task.undo = Some(undo));
    }

    fn update(&self, id: u64, f: impl FnOnce(&mut TaskRecord)) {
        if let Ok(mut inner) = self.inner.lock()
            && let Some(task) = inner.tasks.iter_mut().find(|t| t.id == id)
        {
            f(task);
        }
    }

    fn spawn_worker<F>(self: &Arc<Self>, id: u64, _control: TaskControl, f: F)
    where
        F: FnOnce(
                &Arc<TaskManager>,
                u64,
                &TaskControl,
                &mut dyn FnMut(u64, Option<u64>),
            ) -> Result<String, FsError>
            + Send
            + 'static,
    {
        if let Ok(mut inner) = self.inner.lock() {
            inner.jobs.insert(id, Box::new(f));
        }
        self.dispatch();
    }

    fn dispatch(self: &Arc<Self>) {
        let mut ready: Vec<(u64, TaskControl, JobFn)> = Vec::new();
        if let Ok(mut inner) = self.inner.lock() {
            loop {
                let running = inner
                    .tasks
                    .iter()
                    .filter(|task| {
                        matches!(
                            task.status,
                            TaskStatus::Running | TaskStatus::Paused | TaskStatus::Cancelling
                        )
                    })
                    .count();
                if running >= inner.max_concurrent {
                    break;
                }
                let next_id = inner
                    .tasks
                    .iter()
                    .find(|task| {
                        task.status == TaskStatus::Queued && inner.jobs.contains_key(&task.id)
                    })
                    .map(|task| task.id);
                let Some(id) = next_id else {
                    break;
                };
                let Some(job) = inner.jobs.remove(&id) else {
                    break;
                };
                let Some(control) = inner
                    .tasks
                    .iter()
                    .find(|task| task.id == id)
                    .map(|task| task.control.clone())
                else {
                    break;
                };
                if let Some(task) = inner.tasks.iter_mut().find(|task| task.id == id) {
                    task.status = TaskStatus::Running;
                }
                ready.push((id, control, job));
            }
        }
        for (id, control, job) in ready {
            self.start_job(id, control, job);
        }
    }

    fn start_job(self: &Arc<Self>, id: u64, control: TaskControl, job: JobFn) {
        let manager = Arc::clone(self);
        std::thread::Builder::new()
            .name(format!("engawa-task-{id}"))
            .spawn(move || {
                manager.notify();
                let mut last_wake = Instant::now();
                let manager_for_progress = Arc::clone(&manager);
                let mut progress = move |done: u64, total: Option<u64>| {
                    manager_for_progress.update(id, |task| {
                        if let Some(total) = total {
                            task.total = total;
                        }
                        task.done = done;
                    });
                    let count = manager_for_progress
                        .wake_counter
                        .fetch_add(1, Ordering::Relaxed);
                    if last_wake.elapsed() >= Duration::from_millis(40) || count.is_multiple_of(32)
                    {
                        last_wake = Instant::now();
                        manager_for_progress.notify();
                    }
                };
                let result = job(&manager, id, &control, &mut progress);
                match result {
                    Ok(message) => {
                        manager.update(id, |task| {
                            task.status = TaskStatus::Done;
                            if task.total > 0 {
                                task.done = task.total;
                            }
                            task.message = Some(message);
                        });
                    }
                    Err(FsError::Cancelled) => {
                        manager.update(id, |task| {
                            task.status = TaskStatus::Cancelled;
                            task.message = Some("cancelled".into());
                        });
                    }
                    Err(err) => {
                        manager.update(id, |task| {
                            task.status = TaskStatus::Failed;
                            task.message = Some(err.to_string());
                        });
                    }
                }
                manager.notify();
                manager.dispatch();
            })
            .expect("spawn task worker");
    }

    pub fn spawn_copy(
        self: &Arc<Self>,
        src: PathBuf,
        dst: PathBuf,
        overwrite: bool,
    ) -> Result<u64, String> {
        let dest = check_destination_conflict(&src, &dst, overwrite).map_err(|e| e.to_string())?;
        let total = if src.is_file() {
            total_size(&src).unwrap_or(0)
        } else {
            0
        };
        let name = src
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| src.display().to_string());
        let label = format!("copy {name} -> {}", dest.display());
        let (id, control) = self.create_task(TaskKind::Copy, label, total, TaskUnit::Bytes);
        let dest_existed = dest.exists();
        let src_worker = src.clone();
        let dest_worker = dest.clone();
        self.spawn_worker(id, control, move |m, task_id, ctrl, progress| {
            let required = if src_worker.is_dir() {
                let size = if total == 0 {
                    total_size(&src_worker).unwrap_or(0)
                } else {
                    total
                };
                progress(0, Some(size));
                size
            } else {
                total
            };
            let existing = std::fs::metadata(&dest_worker)
                .map(|meta| meta.len())
                .unwrap_or(0);
            check_disk_space(&dest_worker, required.saturating_sub(existing))?;
            copy_path_with_progress(&src_worker, &dest_worker, overwrite, ctrl, &mut |done| {
                progress(done, None)
            })?;
            verify_copied_path(&src_worker, &dest_worker, ctrl)?;
            if !dest_existed && let Ok(destination_fingerprint) = fingerprint_path(&dest_worker) {
                m.set_task_undo(
                    task_id,
                    TaskUndo::Copy {
                        source: src_worker.clone(),
                        destination: dest_worker.clone(),
                        destination_fingerprint,
                    },
                );
            }
            Ok(format!("copied and verified {}", dest_worker.display()))
        });
        self.notify();
        Ok(id)
    }

    pub fn spawn_move(
        self: &Arc<Self>,
        src: PathBuf,
        dst: PathBuf,
        overwrite: bool,
    ) -> Result<u64, String> {
        let dest = check_destination_conflict(&src, &dst, overwrite).map_err(|e| e.to_string())?;
        let total = if src.is_file() {
            total_size(&src).unwrap_or(0)
        } else {
            0
        };
        let name = src
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| src.display().to_string());
        let label = format!("move {name} -> {}", dest.display());
        let (id, control) = self.create_task(TaskKind::Move, label, total, TaskUnit::Bytes);
        let dest_existed = dest.exists();
        let src_worker = src.clone();
        let dest_worker = dest.clone();
        self.spawn_worker(id, control, move |m, task_id, ctrl, progress| {
            // Same-volume moves can be an instant rename when the destination
            // does not exist yet. Otherwise copy, verify, and only then delete
            // the source so a failed cross-volume move never loses the source.
            if !src_worker.is_dir() || !dest_worker.exists() {
                if let Err(err) = std::fs::rename(&src_worker, &dest_worker) {
                    if dest_worker.exists() && !overwrite {
                        return Err(FsError::Conflict(dest_worker.clone()));
                    }
                    let _ = err;
                } else {
                    let total = total_size(&dest_worker).unwrap_or(0);
                    progress(total, Some(total.max(1)));
                    if !dest_existed
                        && let Ok(destination_fingerprint) = fingerprint_path(&dest_worker)
                    {
                        m.set_task_undo(
                            task_id,
                            TaskUndo::Move {
                                source: src_worker.clone(),
                                destination: dest_worker.clone(),
                                destination_fingerprint,
                            },
                        );
                    }
                    return Ok(format!("moved to {}", dest_worker.display()));
                }
            }
            let required = if src_worker.is_dir() {
                let size = if total == 0 {
                    total_size(&src_worker).unwrap_or(0)
                } else {
                    total
                };
                progress(0, Some(size));
                size
            } else {
                total
            };
            let existing = std::fs::metadata(&dest_worker)
                .map(|meta| meta.len())
                .unwrap_or(0);
            check_disk_space(&dest_worker, required.saturating_sub(existing))?;
            copy_path_with_progress(&src_worker, &dest_worker, overwrite, ctrl, &mut |done| {
                progress(done, None)
            })?;
            verify_copied_path(&src_worker, &dest_worker, ctrl)?;
            delete_path_with_progress(&src_worker, ctrl, &mut |_| {})?;
            if !dest_existed && let Ok(destination_fingerprint) = fingerprint_path(&dest_worker) {
                m.set_task_undo(
                    task_id,
                    TaskUndo::Move {
                        source: src_worker.clone(),
                        destination: dest_worker.clone(),
                        destination_fingerprint,
                    },
                );
            }
            Ok(format!("moved and verified {}", dest_worker.display()))
        });
        self.notify();
        Ok(id)
    }

    pub fn spawn_delete(self: &Arc<Self>, path: PathBuf) -> Result<u64, String> {
        if !path.exists() {
            return Err(format!("not found: {}", path.display()));
        }
        let total = count_entries(&path);
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| path.display().to_string());
        let label = format!("delete {name}");
        let (id, control) = self.create_task(TaskKind::Delete, label, total, TaskUnit::Items);
        let path_worker = path.clone();
        self.spawn_worker(id, control, move |_m, _id, ctrl, progress| {
            delete_path_with_progress(&path_worker, ctrl, &mut |done| progress(done, None))?;
            Ok(format!("deleted {}", path_worker.display()))
        });
        self.notify();
        Ok(id)
    }

    pub fn spawn_recycle_bin(self: &Arc<Self>, path: PathBuf) -> Result<u64, String> {
        if !path.exists() {
            return Err(format!("not found: {}", path.display()));
        }
        let total = count_entries(&path);
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| path.display().to_string());
        let label = format!("recycle {name}");
        let (id, control) = self.create_task(TaskKind::Recycle, label, total, TaskUnit::Items);
        let path_worker = path.clone();
        self.spawn_worker(id, control, move |_m, _id, ctrl, progress| {
            ctrl.wait_if_paused()?;
            move_to_recycle_bin(&path_worker).map_err(FsError::Io)?;
            progress(total, None);
            Ok(format!("moved to Recycle Bin: {}", path_worker.display()))
        });
        self.notify();
        Ok(id)
    }

    pub fn spawn_hash(self: &Arc<Self>, path: PathBuf) -> Result<u64, String> {
        if !path.is_file() {
            return Err(format!("not a file: {}", path.display()));
        }
        let total = total_size(&path).unwrap_or(0);
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| path.display().to_string());
        let label = format!("hash {name}");
        let (id, control) = self.create_task(TaskKind::Hash, label, total, TaskUnit::Bytes);
        let worker_path = path.clone();
        self.spawn_worker(id, control, move |_m, _id, ctrl, progress| {
            hash_file_with_progress(&worker_path, ctrl, &mut |done| progress(done, None))
        });
        self.notify();
        Ok(id)
    }

    pub fn spawn_compare(self: &Arc<Self>, left: PathBuf, right: PathBuf) -> Result<u64, String> {
        if !left.is_file() {
            return Err(format!("not a file: {}", left.display()));
        }
        if !right.is_file() {
            return Err(format!("not a file: {}", right.display()));
        }
        let total = total_size(&left)
            .unwrap_or(0)
            .max(total_size(&right).unwrap_or(0));
        let left_name = left
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| left.display().to_string());
        let right_name = right
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| right.display().to_string());
        let label = format!("cmp {left_name} {right_name}");
        let (id, control) = self.create_task(TaskKind::Compare, label, total, TaskUnit::Bytes);
        let worker_left = left.clone();
        let worker_right = right.clone();
        self.spawn_worker(id, control, move |_m, _id, ctrl, progress| {
            let result =
                compare_files_with_progress(&worker_left, &worker_right, ctrl, &mut |done| {
                    progress(done, None)
                })?;
            Ok(match result {
                CompareResult::Identical { size } => format!("identical ({size} bytes)"),
                CompareResult::Different { offset } => {
                    format!("differ at byte offset {offset}")
                }
            })
        });
        self.notify();
        Ok(id)
    }

    pub fn spawn_search(
        self: &Arc<Self>,
        root: PathBuf,
        pattern: String,
        options: SearchOptions,
        results: Arc<Mutex<Vec<SearchHit>>>,
    ) -> Result<u64, String> {
        if !root.is_dir() {
            return Err(format!("not a directory: {}", root.display()));
        }
        let label = format!("find \"{pattern}\" in {}", root.display());
        let (id, control) = self.create_task(TaskKind::Search, label, 0, TaskUnit::Items);
        let worker_root = root.clone();
        let worker_pattern = pattern.clone();
        self.spawn_worker(id, control, move |_m, _id, ctrl, progress| {
            let found = search_name_with_options(
                &worker_root,
                &worker_pattern,
                options,
                ctrl,
                &mut |scanned, total, paths| {
                    if let Ok(mut guard) = results.lock() {
                        *guard = paths.iter().cloned().map(SearchHit::file).collect();
                    }
                    progress(scanned, Some(total));
                },
            )?;
            Ok(format!("{} match(es)", found.len()))
        });
        self.notify();
        Ok(id)
    }

    pub fn spawn_content_search(
        self: &Arc<Self>,
        root: PathBuf,
        pattern: String,
        options: SearchOptions,
        results: Arc<Mutex<Vec<SearchHit>>>,
    ) -> Result<u64, String> {
        if !root.is_dir() {
            return Err(format!("not a directory: {}", root.display()));
        }
        if pattern.trim().is_empty() {
            return Err("empty content search pattern".into());
        }
        let label = format!(
            "grep \"{pattern}\" ({}) in {}",
            options.describe(),
            root.display()
        );
        let (id, control) = self.create_task(TaskKind::ContentSearch, label, 0, TaskUnit::Items);
        if let Ok(mut guard) = results.lock() {
            guard.clear();
        }
        let worker_root = root.clone();
        let worker_pattern = pattern.clone();
        self.spawn_worker(id, control, move |_m, _id, ctrl, progress| {
            let mut command = Command::new("rg");
            command.args(["--vimgrep", "--no-messages", "--hidden", "--glob", "!.git"]);
            if options.case_sensitive {
                command.arg("--case-sensitive");
            } else {
                command.arg("--ignore-case");
            }
            if !options.use_regex {
                command.arg("--fixed-strings");
            }
            command
                .arg("--")
                .arg(&worker_pattern)
                .arg(&worker_root)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                const CREATE_NO_WINDOW: u32 = 0x0800_0000;
                command.creation_flags(CREATE_NO_WINDOW);
            }
            let mut child = match command.spawn() {
                Ok(child) => child,
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                    let found = search_content_with_options(
                        &worker_root,
                        &worker_pattern,
                        options,
                        ctrl,
                        &mut |scanned, total, hits| {
                            if let Ok(mut guard) = results.lock() {
                                *guard = hits.to_vec();
                            }
                            progress(scanned, Some(total));
                        },
                    )?;
                    return Ok(format!("{} match(es)", found.len()));
                }
                Err(err) => return Err(FsError::Io(format!("rg: {err}"))),
            };
            let Some(stdout) = child.stdout.take() else {
                return Err(FsError::Io("rg has no stdout".into()));
            };
            let Some(mut stderr) = child.stderr.take() else {
                return Err(FsError::Io("rg has no stderr".into()));
            };
            let reader_results = Arc::clone(&results);
            let reader_pattern = worker_pattern.clone();
            let reader = std::thread::spawn(move || {
                for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                    if let Some(hit) = parse_vimgrep_search_hit(&line, &reader_pattern, options)
                        && let Ok(mut guard) = reader_results.lock()
                    {
                        guard.push(hit);
                    }
                }
                if let Ok(mut guard) = reader_results.lock() {
                    sort_search_hits(&mut guard);
                }
            });
            let err_thread = std::thread::spawn(move || {
                let mut buffer = Vec::new();
                let _ = stderr.read_to_end(&mut buffer);
                buffer
            });
            loop {
                if ctrl.is_cancelled() {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = reader.join();
                    let _ = err_thread.join();
                    return Err(FsError::Cancelled);
                }
                if ctrl.is_paused() {
                    std::thread::sleep(Duration::from_millis(15));
                    continue;
                }
                let count = results.lock().map(|guard| guard.len() as u64).unwrap_or(0);
                progress(count, None);
                if let Some(status) = child.try_wait()? {
                    let _ = reader.join();
                    let err_text = String::from_utf8_lossy(&err_thread.join().unwrap_or_default())
                        .trim()
                        .to_string();
                    let count = results.lock().map(|guard| guard.len() as u64).unwrap_or(0);
                    progress(count, Some(count.max(1)));
                    if status.success() || status.code() == Some(1) {
                        return Ok(format!("{count} match(es)"));
                    }
                    return Err(FsError::Io(if err_text.is_empty() {
                        format!("rg exited with {status}")
                    } else {
                        format!("rg: {err_text}")
                    }));
                }
                std::thread::sleep(Duration::from_millis(40));
            }
        });
        self.notify();
        Ok(id)
    }

    pub fn spawn_process(
        self: &Arc<Self>,
        command_line: String,
        cwd: Option<PathBuf>,
    ) -> Result<u64, String> {
        if command_line.trim().is_empty() {
            return Err("empty command".into());
        }
        let label = format!("run {command_line}");
        let (id, control) = self.create_task(TaskKind::Process, label, 0, TaskUnit::Items);
        let worker_command = command_line.clone();
        self.spawn_worker(id, control, move |_m, _id, ctrl, _progress| {
            let mut command = if cfg!(windows) {
                let mut c = Command::new("cmd");
                c.arg("/C").arg(&worker_command);
                c
            } else {
                let mut c = Command::new("sh");
                c.arg("-c").arg(&worker_command);
                c
            };
            if let Some(dir) = &cwd {
                command.current_dir(dir);
            }
            command
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                const CREATE_NO_WINDOW: u32 = 0x0800_0000;
                command.creation_flags(CREATE_NO_WINDOW);
            }
            let mut child = command
                .spawn()
                .map_err(|err| FsError::Io(format!("spawn failed: {err}")))?;
            let mut stdout = child
                .stdout
                .take()
                .ok_or_else(|| FsError::Io("no stdout pipe".into()))?;
            let mut stderr = child
                .stderr
                .take()
                .ok_or_else(|| FsError::Io("no stderr pipe".into()))?;
            let out_thread = std::thread::spawn(move || {
                let mut buffer = Vec::new();
                let _ = stdout.read_to_end(&mut buffer);
                buffer
            });
            let err_thread = std::thread::spawn(move || {
                let mut buffer = Vec::new();
                let _ = stderr.read_to_end(&mut buffer);
                buffer
            });
            loop {
                if ctrl.is_cancelled() {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = out_thread.join();
                    let _ = err_thread.join();
                    return Err(FsError::Cancelled);
                }
                if ctrl.is_paused() {
                    std::thread::sleep(Duration::from_millis(15));
                    continue;
                }
                if let Some(status) = child.try_wait()? {
                    let out = out_thread.join().unwrap_or_default();
                    let err = err_thread.join().unwrap_or_default();
                    let mut message = format!("exit {}", status.code().unwrap_or(-1));
                    let stdout_text = String::from_utf8_lossy(&out);
                    let stderr_text = String::from_utf8_lossy(&err);
                    if !stdout_text.trim().is_empty() {
                        message.push('\n');
                        message.push_str(stdout_text.trim_end());
                    }
                    if !stderr_text.trim().is_empty() {
                        message.push('\n');
                        message.push_str(stderr_text.trim_end());
                    }
                    return Ok(message);
                }
                std::thread::sleep(Duration::from_millis(15));
            }
        });
        self.notify();
        Ok(id)
    }

    pub fn cancel(&self, id: u64) -> bool {
        let mut found = false;
        let mut queued_cancelled = false;
        if let Ok(mut inner) = self.inner.lock() {
            if let Some(task) = inner.tasks.iter_mut().find(|t| t.id == id) {
                if task.status == TaskStatus::Queued {
                    task.control.cancel();
                    task.status = TaskStatus::Cancelled;
                    task.message = Some("cancelled".into());
                    found = true;
                    queued_cancelled = true;
                } else if task.status.active() && !task.status.finished() {
                    task.control.cancel();
                    task.status = TaskStatus::Cancelling;
                    found = true;
                }
            }
            if queued_cancelled {
                inner.jobs.remove(&id);
            }
        }
        if found {
            self.notify();
        }
        found
    }

    pub fn set_paused(&self, id: u64, paused: bool) -> bool {
        let mut found = false;
        self.update(id, |task| {
            if task.status == TaskStatus::Running && paused {
                task.control.set_paused(true);
                task.status = TaskStatus::Paused;
                found = true;
            } else if task.status == TaskStatus::Paused && !paused {
                task.control.set_paused(false);
                task.status = TaskStatus::Running;
                found = true;
            }
        });
        if found {
            self.notify();
        }
        found
    }

    pub fn toggle_pause(&self, id: u64) -> bool {
        let paused = self.get(id).is_some_and(|t| t.status == TaskStatus::Paused);
        self.set_paused(id, !paused)
    }

    /// Remove finished tasks from the list; running tasks stay.
    pub fn clear_finished(&self) -> usize {
        let Ok(mut inner) = self.inner.lock() else {
            return 0;
        };
        let before = inner.tasks.len();
        inner.tasks.retain(|t| !t.status.finished());
        let active: std::collections::HashSet<u64> = inner.tasks.iter().map(|t| t.id).collect();
        inner.jobs.retain(|id, _| active.contains(id));
        before - inner.tasks.len()
    }

    /// Wait until task `id` reaches a finished state (used by tests/tools).
    pub fn wait_for(&self, id: u64, timeout: Duration) -> Option<TaskRecord> {
        let start = Instant::now();
        loop {
            let record = self.get(id)?;
            if record.status.finished() {
                return Some(record);
            }
            if start.elapsed() > timeout {
                return Some(record);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "engawa-task-test-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn content_search_task_finds_matching_files() {
        let dir = temp_dir("content-search");
        fs::create_dir_all(dir.join("sub")).unwrap();
        fs::write(dir.join("one.txt"), b"alpha NEEDLE omega").unwrap();
        fs::write(dir.join("two.txt"), b"nothing here").unwrap();
        fs::write(dir.join("sub").join("three.md"), b"needle again").unwrap();
        let results = Arc::new(Mutex::new(Vec::<SearchHit>::new()));
        let manager = TaskManager::new();
        let id = manager
            .spawn_content_search(
                dir.clone(),
                "needle".into(),
                SearchOptions::content_default(),
                Arc::clone(&results),
            )
            .unwrap();
        let record = manager.wait_for(id, Duration::from_secs(15)).unwrap();
        assert_eq!(record.status, TaskStatus::Done, "{:?}", record.message);
        let mut found = results.lock().unwrap().clone();
        found.sort_by(|left, right| left.path.cmp(&right.path));
        assert_eq!(found.len(), 2, "{found:?}");
        assert!(found[0].path.ends_with("one.txt"), "{found:?}");
        assert_eq!(found[0].line, Some(1));
        assert_eq!(found[0].column, Some(7));
        assert_eq!(found[0].text.as_deref(), Some("alpha NEEDLE omega"));
        assert_eq!(found[0].match_len, Some(6));
        assert!(found[1].path.ends_with("three.md"), "{found:?}");
        assert_eq!(found[1].column, Some(1));

        // Regex and case-sensitive options are honored.
        fs::write(dir.join("one.txt"), b"alpha NEEDLE omega\nsecond needle").unwrap();
        let sensitive = Arc::new(Mutex::new(Vec::<SearchHit>::new()));
        let id = manager
            .spawn_content_search(
                dir.clone(),
                "needle".into(),
                SearchOptions {
                    case_sensitive: true,
                    use_regex: false,
                },
                Arc::clone(&sensitive),
            )
            .unwrap();
        let record = manager.wait_for(id, Duration::from_secs(15)).unwrap();
        assert_eq!(record.status, TaskStatus::Done, "{:?}", record.message);
        let mut sensitive = sensitive.lock().unwrap().clone();
        sensitive.sort_by(|left, right| left.path.cmp(&right.path));
        assert_eq!(sensitive.len(), 2, "{sensitive:?}");
        assert_eq!(sensitive[0].path, dir.join("one.txt"));
        assert_eq!(sensitive[0].line, Some(2));
        assert_eq!(sensitive[0].text.as_deref(), Some("second needle"));
        assert_eq!(sensitive[1].path, dir.join("sub").join("three.md"));

        let regexed = Arc::new(Mutex::new(Vec::<SearchHit>::new()));
        let id = manager
            .spawn_content_search(
                dir.clone(),
                r"n[eE]+dle".into(),
                SearchOptions {
                    case_sensitive: true,
                    use_regex: true,
                },
                Arc::clone(&regexed),
            )
            .unwrap();
        let record = manager.wait_for(id, Duration::from_secs(15)).unwrap();
        assert_eq!(record.status, TaskStatus::Done, "{:?}", record.message);
        let mut regexed = regexed.lock().unwrap().clone();
        regexed.sort_by(|left, right| left.path.cmp(&right.path));
        assert_eq!(regexed.len(), 2, "{regexed:?}");
        assert_eq!(regexed[0].path, dir.join("one.txt"));
        assert_eq!(regexed[0].line, Some(2));
        assert_eq!(regexed[0].column, Some(8));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn vimgrep_parser_handles_windows_paths_and_unicode_columns() {
        let hit = parse_vimgrep_search_hit(
            r"C:\repo\src\a.rs:12:9:let x = needle;",
            "needle",
            SearchOptions::content_default(),
        )
        .unwrap();
        assert_eq!(hit.path, PathBuf::from(r"C:\repo\src\a.rs"));
        assert_eq!(hit.line, Some(12));
        assert_eq!(hit.column, Some(9));
        assert_eq!(hit.text.as_deref(), Some("let x = needle;"));
        assert_eq!(hit.match_len, Some(6));

        let hit = parse_vimgrep_search_hit(
            "file.txt:1:4:é needle",
            "needle",
            SearchOptions::content_default(),
        )
        .unwrap();
        assert_eq!(hit.column, Some(3));
        assert!(
            parse_vimgrep_search_hit("not a match line", "x", SearchOptions::default()).is_none()
        );
    }

    #[cfg(windows)]
    #[test]
    fn recycle_task_moves_file_to_recycle_bin() {
        let dir = temp_dir("recycle");
        let file = dir.join("recycle-me.txt");
        fs::write(&file, b"bye").unwrap();
        let manager = TaskManager::new();
        let id = manager.spawn_recycle_bin(file.clone()).unwrap();
        let record = manager.wait_for(id, Duration::from_secs(10)).unwrap();
        assert_eq!(record.status, TaskStatus::Done, "{:?}", record.message);
        assert!(!file.exists());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn copy_task_tracks_progress_and_completion() {
        let dir = temp_dir("copy");
        let src = dir.join("src.bin");
        let dst = dir.join("dst.bin");
        fs::write(&src, vec![1u8; 600 * 1024]).unwrap();
        let manager = TaskManager::new();
        let id = manager.spawn_copy(src.clone(), dst.clone(), false).unwrap();
        let record = manager.wait_for(id, Duration::from_secs(10)).unwrap();
        assert_eq!(record.status, TaskStatus::Done);
        assert_eq!(record.done, record.total);
        assert_eq!(record.total, 600 * 1024);
        assert_eq!(fs::read(&dst).unwrap().len(), 600 * 1024);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn copy_and_move_tasks_attach_safe_undo_metadata_only_without_overwrite() {
        let dir = temp_dir("task-undo");
        let src = dir.join("src.txt");
        let copy_dst = dir.join("copy.txt");
        let overwrite_dst = dir.join("overwrite.txt");
        let move_src = dir.join("move.txt");
        let move_dst = dir.join("moved.txt");
        fs::write(&src, b"payload").unwrap();
        fs::write(&overwrite_dst, b"old").unwrap();
        fs::write(&move_src, b"move payload").unwrap();
        let manager = TaskManager::new();

        let id = manager
            .spawn_copy(src.clone(), copy_dst.clone(), false)
            .unwrap();
        let record = manager.wait_for(id, Duration::from_secs(10)).unwrap();
        assert_eq!(record.status, TaskStatus::Done);
        match record.undo.as_ref().expect("copy undo metadata") {
            TaskUndo::Copy {
                source,
                destination,
                destination_fingerprint,
            } => {
                assert_eq!(source, &src);
                assert_eq!(destination, &copy_dst);
                assert_eq!(
                    destination_fingerprint,
                    &fingerprint_path(&copy_dst).unwrap()
                );
            }
            other => panic!("unexpected undo metadata: {other:?}"),
        }

        // Overwriting an existing destination cannot be safely undone.
        let id = manager
            .spawn_copy(src.clone(), overwrite_dst.clone(), true)
            .unwrap();
        let record = manager.wait_for(id, Duration::from_secs(10)).unwrap();
        assert_eq!(record.status, TaskStatus::Done);
        assert!(record.undo.is_none());
        assert_eq!(fs::read(&overwrite_dst).unwrap(), b"payload");

        let id = manager
            .spawn_move(move_src.clone(), move_dst.clone(), false)
            .unwrap();
        let record = manager.wait_for(id, Duration::from_secs(10)).unwrap();
        assert_eq!(record.status, TaskStatus::Done);
        match record.undo.as_ref().expect("move undo metadata") {
            TaskUndo::Move {
                source,
                destination,
                destination_fingerprint,
            } => {
                assert_eq!(source, &move_src);
                assert_eq!(destination, &move_dst);
                assert_eq!(
                    destination_fingerprint,
                    &fingerprint_path(&move_dst).unwrap()
                );
            }
            other => panic!("unexpected undo metadata: {other:?}"),
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn conflict_is_reported_without_spawning() {
        let dir = temp_dir("conflict");
        let src = dir.join("a.txt");
        let dst = dir.join("b.txt");
        fs::write(&src, b"a").unwrap();
        fs::write(&dst, b"b").unwrap();
        let manager = TaskManager::new();
        let err = manager
            .spawn_copy(src.clone(), dst.clone(), false)
            .unwrap_err();
        assert!(err.contains("already exists"), "{err}");
        assert!(manager.snapshot().is_empty());
        let id = manager.spawn_copy(src, dst.clone(), true).unwrap();
        let rec = manager.wait_for(id, Duration::from_secs(5)).unwrap();
        assert_eq!(rec.status, TaskStatus::Done);
        assert_eq!(fs::read(&dst).unwrap(), b"a");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn cancel_marks_task_cancelled_and_cleans_partial_output() {
        let dir = temp_dir("cancel");
        let src = dir.join("big.bin");
        let dst = dir.join("out.bin");
        fs::write(&src, vec![3u8; 8 * 1024 * 1024]).unwrap();
        let manager = TaskManager::new();
        let id = manager.spawn_copy(src, dst.clone(), false).unwrap();
        // Cancel as soon as possible; whether it finishes first or cancels,
        // the state must be consistent and no partial file left if cancelled.
        let cancelled = manager.cancel(id);
        let rec = manager.wait_for(id, Duration::from_secs(10)).unwrap();
        if rec.status == TaskStatus::Cancelled {
            assert!(!dst.exists());
        } else {
            assert_eq!(rec.status, TaskStatus::Done);
            assert!(cancelled || rec.status == TaskStatus::Done);
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn delete_and_move_tasks_finish() {
        let dir = temp_dir("move");
        let src = dir.join("a.txt");
        let dst = dir.join("moved.txt");
        fs::write(&src, b"data").unwrap();
        let manager = TaskManager::new();
        let id = manager.spawn_move(src.clone(), dst.clone(), false).unwrap();
        let rec = manager.wait_for(id, Duration::from_secs(5)).unwrap();
        assert_eq!(rec.status, TaskStatus::Done, "{:?}", rec.message);
        assert!(!src.exists());
        assert_eq!(fs::read(&dst).unwrap(), b"data");
        let id = manager.spawn_delete(dst.clone()).unwrap();
        let rec = manager.wait_for(id, Duration::from_secs(5)).unwrap();
        assert_eq!(rec.status, TaskStatus::Done);
        assert!(!dst.exists());
        manager.clear_finished();
        assert!(manager.snapshot().is_empty());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn pause_and_resume_state_transitions() {
        let dir = temp_dir("pause");
        let src = dir.join("src.bin");
        let dst = dir.join("dst.bin");
        fs::write(&src, vec![0u8; 1024 * 1024]).unwrap();
        let manager = TaskManager::new();
        let id = manager.spawn_copy(src, dst, false).unwrap();
        let _ = manager.set_paused(id, true);
        let rec = manager.get(id).unwrap();
        assert!(matches!(rec.status, TaskStatus::Paused | TaskStatus::Done));
        if rec.status == TaskStatus::Paused {
            assert!(manager.toggle_pause(id));
        }
        let rec = manager.wait_for(id, Duration::from_secs(5)).unwrap();
        assert_eq!(rec.status, TaskStatus::Done);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn queue_limits_concurrency_and_cancels_queued_tasks() {
        let manager = TaskManager::with_max_concurrent(1);
        let slow = if cfg!(windows) {
            "ping -n 3 127.0.0.1 > nul"
        } else {
            "sleep 2"
        };
        let first = manager.spawn_process(slow.into(), None).unwrap();
        let second = manager.spawn_process("echo second".into(), None).unwrap();
        let snap = manager.snapshot();
        assert_eq!(
            snap.iter().find(|t| t.id == first).unwrap().status,
            TaskStatus::Running
        );
        assert_eq!(
            snap.iter().find(|t| t.id == second).unwrap().status,
            TaskStatus::Queued
        );
        assert!(manager.cancel(second));
        assert_eq!(manager.get(second).unwrap().status, TaskStatus::Cancelled);
        let first_done = manager.wait_for(first, Duration::from_secs(15)).unwrap();
        assert_eq!(first_done.status, TaskStatus::Done);
        assert_eq!(manager.get(second).unwrap().status, TaskStatus::Cancelled);
    }

    #[test]
    fn failed_move_preserves_source_and_self_copy_is_rejected() {
        let dir = temp_dir("safe-move");
        let src = dir.join("source.txt");
        fs::write(&src, b"precious").unwrap();
        let blocker = dir.join("blocker");
        fs::write(&blocker, b"not a directory").unwrap();
        let manager = TaskManager::new();
        let id = manager
            .spawn_move(src.clone(), blocker.join("nested.txt"), false)
            .unwrap();
        let rec = manager.wait_for(id, Duration::from_secs(10)).unwrap();
        assert_eq!(rec.status, TaskStatus::Failed);
        assert!(src.exists(), "failed move must preserve source");
        assert_eq!(fs::read(&src).unwrap(), b"precious");

        // Copying/moving a directory into its own descendant is rejected
        // before a task is spawned.
        let folder = dir.join("folder");
        fs::create_dir_all(folder.join("sub")).unwrap();
        let err = manager
            .spawn_copy(folder.clone(), folder.join("sub").join("copy"), false)
            .unwrap_err();
        assert!(err.contains("into itself"), "{err}");
        assert_eq!(manager.snapshot().len(), 1, "no new task for rejected path");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn directory_copy_task_verifies_complete_tree() {
        let dir = temp_dir("tree-copy");
        let src = dir.join("src");
        let dst = dir.join("dst");
        fs::create_dir_all(src.join("sub")).unwrap();
        fs::write(src.join("a.txt"), b"a").unwrap();
        fs::write(src.join("sub").join("b.txt"), b"bb").unwrap();
        let manager = TaskManager::new();
        let id = manager.spawn_copy(src.clone(), dst.clone(), false).unwrap();
        let rec = manager.wait_for(id, Duration::from_secs(10)).unwrap();
        assert_eq!(rec.status, TaskStatus::Done, "{:?}", rec.message);
        assert!(
            rec.message
                .as_deref()
                .is_some_and(|m| m.contains("verified"))
        );
        assert_eq!(fs::read(dst.join("a.txt")).unwrap(), b"a");
        assert_eq!(fs::read(dst.join("sub").join("b.txt")).unwrap(), b"bb");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn hash_compare_search_and_process_tasks_report_results() {
        let dir = temp_dir("kinds");
        let a = dir.join("alpha.txt");
        let b = dir.join("beta.txt");
        fs::write(&a, b"same content").unwrap();
        fs::write(&b, b"same content").unwrap();
        fs::write(dir.join("find-needle.txt"), b"x").unwrap();
        let manager = TaskManager::new();

        let hash_id = manager.spawn_hash(a.clone()).unwrap();
        let hash = manager.wait_for(hash_id, Duration::from_secs(10)).unwrap();
        assert_eq!(hash.status, TaskStatus::Done);
        assert!(
            hash.message
                .as_deref()
                .is_some_and(|m| m.starts_with("fnv1a64:")),
            "{:?}",
            hash.message
        );

        let cmp_id = manager.spawn_compare(a.clone(), b.clone()).unwrap();
        let cmp = manager.wait_for(cmp_id, Duration::from_secs(10)).unwrap();
        assert_eq!(cmp.status, TaskStatus::Done);
        assert_eq!(cmp.message.as_deref(), Some("identical (12 bytes)"));

        fs::write(&b, b"different").unwrap();
        let cmp_id = manager.spawn_compare(a.clone(), b.clone()).unwrap();
        let cmp = manager.wait_for(cmp_id, Duration::from_secs(10)).unwrap();
        assert_eq!(cmp.status, TaskStatus::Done);
        assert!(
            cmp.message
                .as_deref()
                .is_some_and(|m| m.contains("differ at byte offset")),
            "{:?}",
            cmp.message
        );

        let results = Arc::new(Mutex::new(Vec::<SearchHit>::new()));
        let search_id = manager
            .spawn_search(
                dir.clone(),
                "find-needle".into(),
                SearchOptions::name_default(),
                Arc::clone(&results),
            )
            .unwrap();
        let search = manager
            .wait_for(search_id, Duration::from_secs(10))
            .unwrap();
        assert_eq!(search.status, TaskStatus::Done);
        assert!(
            results
                .lock()
                .unwrap()
                .iter()
                .any(|hit| hit.path.ends_with("find-needle.txt")),
            "search results: {:?}",
            results.lock().unwrap()
        );

        let process_id = manager
            .spawn_process("echo hello-task".into(), Some(dir.clone()))
            .unwrap();
        let process = manager
            .wait_for(process_id, Duration::from_secs(10))
            .unwrap();
        assert_eq!(process.status, TaskStatus::Done, "{:?}", process.message);
        let message = process.message.unwrap_or_default();
        assert!(message.contains("exit 0"), "{message}");
        assert!(message.contains("hello-task"), "{message}");
        fs::remove_dir_all(dir).unwrap();
    }
}
