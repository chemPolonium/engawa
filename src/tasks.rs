//! Background task queue for expensive filesystem work.
//!
//! Task state lives here, independent from any panel that displays it. Closing
//! a task panel never cancels a task; tasks keep running and call the notifier
//! to wake the UI when progress changes.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use canvat::RepaintHandle;

use crate::fs_ops::{
    FsError, TaskControl, check_destination_conflict, copy_path_with_progress, count_entries,
    delete_path_with_progress, total_size,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TaskKind {
    Copy,
    Move,
    Delete,
    Hash,
    Search,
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

struct TaskInner {
    tasks: Vec<TaskRecord>,
    next_id: u64,
}

pub struct TaskManager {
    inner: Mutex<TaskInner>,
    notifier: Mutex<Option<RepaintHandle>>,
    wake_counter: AtomicU64,
}

impl TaskManager {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            inner: Mutex::new(TaskInner {
                tasks: Vec::new(),
                next_id: 1,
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
        });
        (id, control)
    }

    fn update(&self, id: u64, f: impl FnOnce(&mut TaskRecord)) {
        if let Ok(mut inner) = self.inner.lock()
            && let Some(task) = inner.tasks.iter_mut().find(|t| t.id == id)
        {
            f(task);
        }
    }

    fn spawn_worker<F>(self: &Arc<Self>, id: u64, control: TaskControl, f: F)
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
        let manager = Arc::clone(self);
        std::thread::Builder::new()
            .name(format!("engawa-task-{id}"))
            .spawn(move || {
                if control.is_paused() {
                    manager.update(id, |task| task.status = TaskStatus::Paused);
                } else {
                    manager.update(id, |task| task.status = TaskStatus::Running);
                }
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
                let result = f(&manager, id, &control, &mut progress);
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
        let src_worker = src.clone();
        let dest_worker = dest.clone();
        self.spawn_worker(id, control, move |_m, _id, ctrl, progress| {
            if total == 0 && src_worker.is_dir() {
                let total = total_size(&src_worker).unwrap_or(0);
                progress(0, Some(total));
            }
            copy_path_with_progress(&src_worker, &dest_worker, overwrite, ctrl, &mut |done| {
                progress(done, None)
            })?;
            Ok(format!("copied to {}", dest_worker.display()))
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
        let src_worker = src.clone();
        let dest_worker = dest.clone();
        self.spawn_worker(id, control, move |_m, _id, ctrl, progress| {
            // Same-volume moves can be an instant rename when the destination
            // does not exist yet. Fall back to copy + delete otherwise.
            if !src_worker.is_dir() || !dest_worker.exists() {
                if let Err(err) = std::fs::rename(&src_worker, &dest_worker) {
                    if dest_worker.exists() && !overwrite {
                        return Err(FsError::Conflict(dest_worker.clone()));
                    }
                    let _ = err;
                } else {
                    let total = total_size(&dest_worker).unwrap_or(0);
                    progress(total, Some(total.max(1)));
                    return Ok(format!("moved to {}", dest_worker.display()));
                }
            }
            if total == 0 && src_worker.is_dir() {
                let total = total_size(&src_worker).unwrap_or(0);
                progress(0, Some(total));
            }
            copy_path_with_progress(&src_worker, &dest_worker, overwrite, ctrl, &mut |done| {
                progress(done, None)
            })?;
            delete_path_with_progress(&src_worker, ctrl, &mut |_| {})?;
            Ok(format!("moved to {}", dest_worker.display()))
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

    pub fn cancel(&self, id: u64) -> bool {
        let mut found = false;
        self.update(id, |task| {
            if task.status.active() && !task.status.finished() {
                task.control.cancel();
                task.status = TaskStatus::Cancelling;
                found = true;
            }
        });
        if found {
            self.notify();
        }
        found
    }

    pub fn set_paused(&self, id: u64, paused: bool) -> bool {
        let mut found = false;
        self.update(id, |task| {
            if matches!(task.status, TaskStatus::Queued | TaskStatus::Running) && paused {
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
}
