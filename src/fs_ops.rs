//! Blocking filesystem primitives shared by background tasks and tests.
//!
//! All functions here are synchronous. The task manager runs them on worker
//! threads and turns their progress callbacks and control flags into task
//! state; keeping the primitives separate makes conflict and cancellation
//! behaviour directly testable.

use std::ffi::OsStr;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

pub const COPY_CHUNK: usize = 256 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FsError {
    Conflict(PathBuf),
    NotFound(PathBuf),
    Invalid(String),
    InsufficientSpace { needed: u64, available: u64 },
    Cancelled,
    Io(String),
}

impl fmt::Display for FsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FsError::Conflict(path) => write!(f, "destination already exists: {}", path.display()),
            FsError::NotFound(path) => write!(f, "not found: {}", path.display()),
            FsError::Invalid(msg) => write!(f, "{msg}"),
            FsError::InsufficientSpace { needed, available } => write!(
                f,
                "insufficient disk space: need {} byte(s), {} available",
                needed, available
            ),
            FsError::Cancelled => write!(f, "cancelled"),
            FsError::Io(msg) => write!(f, "{msg}"),
        }
    }
}

impl std::error::Error for FsError {}

impl From<std::io::Error> for FsError {
    fn from(err: std::io::Error) -> Self {
        FsError::Io(err.to_string())
    }
}

/// Cooperative cancellation/pause flags shared with worker threads.
#[derive(Clone, Debug, Default)]
pub struct TaskControl {
    pub cancel: Arc<AtomicBool>,
    pub paused: Arc<AtomicBool>,
}

impl TaskControl {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::Relaxed)
    }

    pub fn set_paused(&self, paused: bool) {
        self.paused.store(paused, Ordering::Relaxed);
    }

    /// Block while paused, returning `Err(Cancelled)` when cancelled while
    /// waiting or on entry.
    pub fn wait_if_paused(&self) -> Result<(), FsError> {
        loop {
            if self.is_cancelled() {
                return Err(FsError::Cancelled);
            }
            if !self.is_paused() {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(15));
        }
    }

    pub fn check_cancelled(&self) -> Result<(), FsError> {
        if self.is_cancelled() {
            Err(FsError::Cancelled)
        } else {
            Ok(())
        }
    }
}

/// Resolve a copy/move destination: an existing directory receives the source
/// under its own file name, otherwise `dst` is the final path.
pub fn resolve_destination(src: &Path, dst: &Path) -> PathBuf {
    if dst.is_dir()
        && let Some(name) = src.file_name()
    {
        return dst.join(name);
    }
    dst.to_path_buf()
}

pub fn path_exists(path: &Path) -> bool {
    path.exists()
}

fn same_path(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

fn normalized_absolute(path: &Path) -> PathBuf {
    std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf())
}

/// Resolve the longest existing ancestor of `path` canonically and append the
/// remaining non-existing components lexically.
fn resolve_existing_prefix(path: &Path) -> PathBuf {
    let absolute = normalized_absolute(path);
    let mut ancestor = absolute.clone();
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    while !ancestor.exists() {
        let Some(name) = ancestor.file_name().map(|name| name.to_os_string()) else {
            break;
        };
        tail.push(name);
        if !ancestor.pop() {
            break;
        }
    }
    let mut resolved = fs::canonicalize(&ancestor).unwrap_or(ancestor);
    for component in tail.iter().rev() {
        resolved.push(component);
    }
    resolved
}

fn component_strings(path: &Path) -> Vec<String> {
    path.components()
        .map(|component| component.as_os_str().to_string_lossy().to_lowercase())
        .collect()
}

fn path_is_same_or_descendant(path: &Path, ancestor: &Path) -> bool {
    let path = component_strings(&resolve_existing_prefix(path));
    let ancestor = component_strings(&resolve_existing_prefix(ancestor));
    !ancestor.is_empty() && path.len() >= ancestor.len() && path[..ancestor.len()] == ancestor[..]
}

/// Return free bytes available to the current user for the volume containing
/// `path`. Returns `None` when the platform does not expose this information.
pub fn available_space(path: &Path) -> Option<u64> {
    let mut probe = normalized_absolute(path);
    if probe.is_file()
        && let Some(parent) = probe.parent()
    {
        probe = parent.to_path_buf();
    }
    while !probe.exists() {
        if !probe.pop() {
            return None;
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetDiskFreeSpaceExW(
                directory_name: *const u16,
                free_bytes_available: *mut u64,
                total_bytes: *mut u64,
                total_free_bytes: *mut u64,
            ) -> i32;
        }
        let mut wide: Vec<u16> = probe.as_os_str().encode_wide().collect();
        wide.push(0);
        let mut available = 0u64;
        let ok = unsafe {
            GetDiskFreeSpaceExW(
                wide.as_ptr(),
                &mut available,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        if ok != 0 { Some(available) } else { None }
    }
    #[cfg(not(windows))]
    {
        let _ = probe;
        None
    }
}

/// Check that the destination volume has room for `needed` bytes.
pub fn check_disk_space(target: &Path, needed: u64) -> Result<(), FsError> {
    if needed == 0 {
        return Ok(());
    }
    if let Some(available) = available_space(target)
        && needed > available
    {
        return Err(FsError::InsufficientSpace { needed, available });
    }
    Ok(())
}

/// Check whether a copy/move source and destination conflict.
pub fn check_destination_conflict(
    src: &Path,
    dst: &Path,
    overwrite: bool,
) -> Result<PathBuf, FsError> {
    if !src.exists() {
        return Err(FsError::NotFound(src.to_path_buf()));
    }
    let dest = resolve_destination(src, dst);
    if same_path(src, &dest) {
        return Err(FsError::Invalid(format!(
            "source and destination are the same: {}",
            src.display()
        )));
    }
    if fs::symlink_metadata(src).is_ok_and(|meta| meta.is_dir())
        && path_is_same_or_descendant(&dest, src)
    {
        return Err(FsError::Invalid(format!(
            "cannot copy or move directory {} into itself or its subdirectory {}",
            src.display(),
            dest.display()
        )));
    }
    if dest.exists() && !overwrite {
        return Err(FsError::Conflict(dest));
    }
    if let Some(parent) = dest.parent()
        && !parent.as_os_str().is_empty()
        && !parent.exists()
    {
        // Parent directories are created by the copy worker, matching a
        // convenient "copy into new path" flow.
    }
    Ok(dest)
}

/// Sum sizes of files under `path` (a file counts as its own length).
pub fn total_size(path: &Path) -> Result<u64, FsError> {
    let meta = fs::symlink_metadata(path)?;
    if meta.is_file() {
        return Ok(meta.len());
    }
    if meta.is_dir() {
        let mut total = 0u64;
        for entry in fs::read_dir(path)? {
            let entry = entry?;
            total = total.saturating_add(total_size(&entry.path()).unwrap_or(0));
        }
        return Ok(total);
    }
    Ok(0)
}

/// Count filesystem entries under `path` (including `path` itself).
pub fn count_entries(path: &Path) -> u64 {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return 0;
    };
    if meta.is_dir() {
        let mut count = 1u64;
        if let Ok(read) = fs::read_dir(path) {
            for entry in read.flatten() {
                count = count.saturating_add(count_entries(&entry.path()));
            }
        }
        count
    } else {
        1
    }
}

/// Copy a file in chunks, reporting progress and checking cancellation/pause
/// between chunks. A partially written destination is removed on failure or
/// cancellation.
pub fn copy_file_with_progress(
    src: &Path,
    dst: &Path,
    overwrite: bool,
    control: &TaskControl,
    progress: &mut dyn FnMut(u64),
) -> Result<u64, FsError> {
    control.check_cancelled()?;
    if dst.exists() && !overwrite {
        return Err(FsError::Conflict(dst.to_path_buf()));
    }
    if let Some(parent) = dst.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    let mut input = File::open(src)?;
    let mut options = OpenOptions::new();
    options.write(true).create(true);
    if overwrite {
        options.truncate(true);
    } else {
        options.create_new(true);
    }
    let mut output = match options.open(dst) {
        Ok(file) => file,
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
            return Err(FsError::Conflict(dst.to_path_buf()));
        }
        Err(err) => return Err(err.into()),
    };
    let mut buf = vec![0u8; COPY_CHUNK];
    let mut copied = 0u64;
    let mut failed: Option<FsError> = None;
    loop {
        if let Err(err) = control.wait_if_paused() {
            failed = Some(err);
            break;
        }
        let n = match input.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(err) => {
                failed = Some(err.into());
                break;
            }
        };
        if let Err(err) = output.write_all(&buf[..n]) {
            failed = Some(err.into());
            break;
        }
        copied += n as u64;
        progress(copied);
    }
    if failed.is_none()
        && let Err(err) = output.flush()
    {
        failed = Some(err.into());
    }
    drop(output);
    if let Some(err) = failed {
        let _ = fs::remove_file(dst);
        return Err(err);
    }
    let verified = fs::metadata(dst).map(|meta| meta.len()).unwrap_or(copied);
    if verified != copied {
        let _ = fs::remove_file(dst);
        return Err(FsError::Io(format!(
            "verification failed after copying {} -> {}: wrote {copied} byte(s), destination has {verified}",
            src.display(),
            dst.display()
        )));
    }
    Ok(copied)
}

fn is_symlink_meta(meta: &fs::Metadata) -> bool {
    meta.file_type().is_symlink()
}

fn remove_link_at(path: &Path) -> Result<(), FsError> {
    if fs::remove_file(path).is_err() {
        fs::remove_dir(path)?;
    }
    Ok(())
}

fn copy_symlink(
    src: &Path,
    dst: &Path,
    overwrite: bool,
    control: &TaskControl,
) -> Result<(), FsError> {
    control.wait_if_paused()?;
    if fs::symlink_metadata(dst).is_ok() {
        if !overwrite {
            return Err(FsError::Conflict(dst.to_path_buf()));
        }
        let dst_meta = fs::symlink_metadata(dst)?;
        if dst_meta.is_dir() && !is_symlink_meta(&dst_meta) {
            return Err(FsError::Invalid(format!(
                "refusing to replace directory {} with a symbolic link",
                dst.display()
            )));
        }
        remove_link_at(dst)?;
    }
    if let Some(parent) = dst.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    let target = fs::read_link(src)?;
    let result = {
        #[cfg(windows)]
        {
            let target_is_dir = fs::metadata(src).map(|meta| meta.is_dir()).unwrap_or(false);
            if target_is_dir {
                std::os::windows::fs::symlink_dir(&target, dst)
            } else {
                std::os::windows::fs::symlink_file(&target, dst)
            }
        }
        #[cfg(not(windows))]
        {
            std::os::unix::fs::symlink(&target, dst)
        }
    };
    result.map_err(|err| {
        FsError::Io(format!(
            "recreate symbolic link/junction {} -> {}: {err}",
            src.display(),
            dst.display()
        ))
    })
}

/// Recursively copy a file or directory tree with progress and cancellation.
/// Symbolic links and junctions are copied as links rather than followed.
pub fn copy_path_with_progress(
    src: &Path,
    dst: &Path,
    overwrite: bool,
    control: &TaskControl,
    progress: &mut dyn FnMut(u64),
) -> Result<(), FsError> {
    control.wait_if_paused()?;
    let meta = fs::symlink_metadata(src).map_err(|_| FsError::NotFound(src.to_path_buf()))?;
    if is_symlink_meta(&meta) {
        return copy_symlink(src, dst, overwrite, control);
    }
    if meta.is_file() {
        copy_file_with_progress(src, dst, overwrite, control, progress)?;
        return Ok(());
    }
    if meta.is_dir() {
        if dst.exists() {
            if !dst.is_dir() {
                return Err(FsError::Conflict(dst.to_path_buf()));
            }
            // Copying into an existing directory merges; conflicts on files
            // inside still obey `overwrite`.
        } else {
            fs::create_dir_all(dst)?;
        }
        let mut entries: Vec<_> = fs::read_dir(src)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(FsError::from)?;
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            control.wait_if_paused()?;
            let child_src = entry.path();
            let child_dst = dst.join(entry.file_name());
            copy_path_with_progress(&child_src, &child_dst, overwrite, control, progress)?;
        }
        return Ok(());
    }
    Err(FsError::Invalid(format!(
        "unsupported file type: {}",
        src.display()
    )))
}

/// Verify that every file/link represented by `src` exists at `dst` with the
/// same size/type. Used before deleting a move source and after copies.
pub fn verify_copied_path(src: &Path, dst: &Path, control: &TaskControl) -> Result<(), FsError> {
    control.check_cancelled()?;
    let meta = fs::symlink_metadata(src).map_err(|_| FsError::NotFound(src.to_path_buf()))?;
    let dest_meta = fs::symlink_metadata(dst).map_err(|_| {
        FsError::Io(format!(
            "verification failed: missing destination {}",
            dst.display()
        ))
    })?;
    if is_symlink_meta(&meta) {
        if !is_symlink_meta(&dest_meta) {
            return Err(FsError::Io(format!(
                "verification failed: {} is not a link",
                dst.display()
            )));
        }
        let src_target = fs::read_link(src)?;
        let dst_target = fs::read_link(dst)?;
        if src_target != dst_target {
            return Err(FsError::Io(format!(
                "verification failed: link target differs for {}",
                dst.display()
            )));
        }
        return Ok(());
    }
    if meta.is_file() {
        if !dest_meta.is_file() || dest_meta.len() != meta.len() {
            return Err(FsError::Io(format!(
                "verification failed: size mismatch for {}",
                dst.display()
            )));
        }
        return Ok(());
    }
    if meta.is_dir() {
        if !dest_meta.is_dir() || is_symlink_meta(&dest_meta) {
            return Err(FsError::Io(format!(
                "verification failed: {} is not a directory",
                dst.display()
            )));
        }
        for entry in fs::read_dir(src)? {
            let entry = entry?;
            verify_copied_path(&entry.path(), &dst.join(entry.file_name()), control)?;
        }
        return Ok(());
    }
    Err(FsError::Invalid(format!(
        "unsupported file type: {}",
        src.display()
    )))
}

fn remove_tree_with_progress(
    path: &Path,
    control: &TaskControl,
    removed: &mut u64,
) -> Result<(), FsError> {
    control.wait_if_paused()?;
    let meta = fs::symlink_metadata(path).map_err(|_| FsError::NotFound(path.to_path_buf()))?;
    if is_symlink_meta(&meta) {
        remove_link_at(path)?;
        *removed += 1;
        return Ok(());
    }
    if meta.is_dir() {
        let entries = fs::read_dir(path)?.collect::<Result<Vec<_>, _>>()?;
        for entry in entries {
            remove_tree_with_progress(&entry.path(), control, removed)?;
        }
        fs::remove_dir(path)?;
        *removed += 1;
    } else {
        fs::remove_file(path)?;
        *removed += 1;
    }
    Ok(())
}

/// Recursively delete a file or directory tree.
pub fn delete_path_with_progress(
    path: &Path,
    control: &TaskControl,
    progress: &mut dyn FnMut(u64),
) -> Result<u64, FsError> {
    if !path.exists() {
        return Err(FsError::NotFound(path.to_path_buf()));
    }
    let mut removed = 0u64;
    remove_tree_with_progress(path, control, &mut removed)?;
    progress(removed);
    Ok(removed)
}

/// Move a file or directory to the OS recycle bin. On Windows this uses
/// `SHFileOperationW` with `FOF_ALLOWUNDO` so the operation can be undone from
/// Explorer/Recycle Bin; other platforms report an unsupported error.
pub fn move_to_recycle_bin(path: &Path) -> Result<(), String> {
    if !path.exists() {
        return Err(format!("not found: {}", path.display()));
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        #[repr(C)]
        struct ShFileOpStructW {
            hwnd: *mut std::ffi::c_void,
            w_func: u32,
            p_from: *const u16,
            p_to: *const u16,
            f_flags: u16,
            f_any_operations_aborted: i32,
            h_name_mappings: *mut std::ffi::c_void,
            lpsz_progress_title: *const u16,
        }
        #[link(name = "shell32")]
        unsafe extern "system" {
            fn SHFileOperationW(op: *mut ShFileOpStructW) -> i32;
        }
        let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
        let mut from: Vec<u16> = absolute.as_os_str().encode_wide().collect();
        // SHFileOperation requires a double-null-terminated path list.
        from.push(0);
        from.push(0);
        let mut op = ShFileOpStructW {
            hwnd: std::ptr::null_mut(),
            w_func: 3, // FO_DELETE
            p_from: from.as_ptr(),
            p_to: std::ptr::null(),
            f_flags: 0x40 | 0x10 | 0x400 | 0x4, // ALLOWUNDO | NOCONFIRMATION | NOERRORUI | SILENT
            f_any_operations_aborted: 0,
            h_name_mappings: std::ptr::null_mut(),
            lpsz_progress_title: std::ptr::null(),
        };
        let code = unsafe { SHFileOperationW(&mut op) };
        if code == 0 && op.f_any_operations_aborted == 0 {
            Ok(())
        } else {
            Err(format!("recycle operation failed (code {code})"))
        }
    }
    #[cfg(not(windows))]
    {
        Err("recycle bin is only supported on Windows".into())
    }
}

/// Open a path with the operating system's associated application.
pub fn open_with_system(path: &Path) -> Result<(), String> {
    if !path.exists() {
        return Err(format!("not found: {}", path.display()));
    }
    #[cfg(windows)]
    {
        use std::ffi::c_void;
        use std::os::windows::ffi::OsStrExt;
        #[link(name = "shell32")]
        unsafe extern "system" {
            fn ShellExecuteW(
                hwnd: *mut c_void,
                operation: *const u16,
                file: *const u16,
                parameters: *const u16,
                directory: *const u16,
                show_cmd: i32,
            ) -> isize;
        }
        const SW_SHOWNORMAL: i32 = 1;
        let operation: Vec<u16> = "open".encode_utf16().chain(std::iter::once(0)).collect();
        let mut file: Vec<u16> = path.as_os_str().encode_wide().collect();
        file.push(0);
        let code = unsafe {
            ShellExecuteW(
                std::ptr::null_mut(),
                operation.as_ptr(),
                file.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                SW_SHOWNORMAL,
            )
        };
        if code > 32 {
            Ok(())
        } else {
            Err(format!(
                "system open failed for {} (code {code})",
                path.display()
            ))
        }
    }
    #[cfg(not(windows))]
    {
        #[cfg(target_os = "macos")]
        let opener = "open";
        #[cfg(not(target_os = "macos"))]
        let opener = "xdg-open";
        std::process::Command::new(opener)
            .arg(path)
            .spawn()
            .map(|_| ())
            .map_err(|err| format!("system open failed for {}: {err}", path.display()))
    }
}

/// Reveal a path in the system file manager (Explorer / Finder).
pub fn reveal_in_file_manager(path: &Path) -> Result<(), String> {
    if !path.exists() {
        return Err(format!("not found: {}", path.display()));
    }
    let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    #[cfg(windows)]
    {
        let arg = format!("/select,{}", absolute.display());
        std::process::Command::new("explorer.exe")
            .arg(arg)
            .spawn()
            .map(|_| ())
            .map_err(|err| format!("explorer failed for {}: {err}", absolute.display()))
    }
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open")
            .arg("-R")
            .arg(&absolute)
            .spawn()
            .map(|_| ())
            .map_err(|err| format!("Finder failed for {}: {err}", absolute.display()))
    }
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        let folder = if absolute.is_dir() {
            absolute.clone()
        } else {
            absolute
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_else(|| PathBuf::from("."))
        };
        std::process::Command::new("xdg-open")
            .arg(&folder)
            .spawn()
            .map(|_| ())
            .map_err(|err| format!("file manager failed for {}: {err}", folder.display()))
    }
}

fn file_name_string(path: &Path) -> String {
    path.file_name()
        .and_then(OsStr::to_str)
        .map(str::to_string)
        .unwrap_or_else(|| path.display().to_string())
}

/// Human-readable byte size.
pub fn format_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

/// Create a link at `dst` pointing to `src`. Files prefer hard links and fall
/// back to symbolic links; directories use symbolic links.
pub fn link_path(src: &Path, dst: &Path) -> Result<(), String> {
    if !src.exists() {
        return Err(format!("not found: {}", src.display()));
    }
    if dst.exists() {
        return Err(format!("destination already exists: {}", dst.display()));
    }
    if src.is_dir() {
        #[cfg(windows)]
        return std::os::windows::fs::symlink_dir(src, dst)
            .map_err(|err| format!("link {} -> {}: {err}", src.display(), dst.display()));
        #[cfg(not(windows))]
        return std::os::unix::fs::symlink(src, dst)
            .map_err(|err| format!("link {} -> {}: {err}", src.display(), dst.display()));
    }
    match std::fs::hard_link(src, dst) {
        Ok(()) => Ok(()),
        Err(hard_err) => {
            #[cfg(windows)]
            {
                std::os::windows::fs::symlink_file(src, dst).map_err(|sym_err| {
                    format!(
                        "link {} -> {}: hard link failed ({hard_err}), symlink failed ({sym_err})",
                        src.display(),
                        dst.display()
                    )
                })
            }
            #[cfg(not(windows))]
            {
                std::os::unix::fs::symlink(src, dst).map_err(|sym_err| {
                    format!(
                        "link {} -> {}: hard link failed ({hard_err}), symlink failed ({sym_err})",
                        src.display(),
                        dst.display()
                    )
                })
            }
        }
    }
}

fn dir_entry_from(entry: fs::DirEntry) -> DirEntry {
    let meta = entry.metadata().ok();
    let file_type = entry.file_type().ok();
    DirEntry {
        name: file_name_string(&entry.path()),
        path: entry.path(),
        is_dir: file_type.map(|t| t.is_dir()).unwrap_or(false),
        is_symlink: file_type.map(|t| t.is_symlink()).unwrap_or(false),
        size: meta
            .as_ref()
            .map(|m| if m.is_dir() { 0 } else { m.len() })
            .unwrap_or(0),
        modified: meta
            .as_ref()
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .unwrap_or(0),
    }
}

/// Stream a directory listing entry by entry. This lets large directories
/// render progressively while the background reader is still walking them.
pub fn read_directory_with(path: &Path, mut on_entry: impl FnMut(DirEntry)) -> Result<(), FsError> {
    if !path.is_dir() {
        return Err(FsError::NotFound(path.to_path_buf()));
    }
    for entry in fs::read_dir(path)? {
        on_entry(dir_entry_from(entry?));
    }
    Ok(())
}

/// List a directory non-recursively and return its entries.
pub fn read_directory(path: &Path) -> Result<Vec<DirEntry>, FsError> {
    let mut out = Vec::new();
    read_directory_with(path, |entry| out.push(entry))?;
    Ok(out)
}

/// Recursively collect regular files below `root`, sorted by path. Symlinked
/// directories are not followed to avoid cycles and accidental huge walks.
pub fn list_files_recursive(root: &Path) -> Result<Vec<PathBuf>, String> {
    if root.as_os_str().is_empty() || !root.is_dir() {
        return Err(format!("not a directory: {}", root.display()));
    }
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(read) = fs::read_dir(&dir) else {
            if dir == root {
                return Err(format!("cannot read directory: {}", root.display()));
            }
            continue;
        };
        for entry in read.flatten() {
            let path = entry.path();
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if file_type.is_dir() {
                stack.push(path);
            } else if file_type.is_file() || (file_type.is_symlink() && path.is_file()) {
                out.push(path);
            }
        }
    }
    out.sort();
    Ok(out)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CompareResult {
    Identical { size: u64 },
    Different { offset: u64 },
}

/// Stream a file while computing a stable FNV-1a 64-bit digest.
pub fn hash_file_with_progress(
    path: &Path,
    control: &TaskControl,
    progress: &mut dyn FnMut(u64),
) -> Result<String, FsError> {
    const FNV_OFFSET: u64 = 0xcbf29ce484222325;
    const FNV_PRIME: u64 = 0x100000001b3;
    let mut file = File::open(path).map_err(|_| FsError::NotFound(path.to_path_buf()))?;
    let mut buf = vec![0u8; COPY_CHUNK];
    let mut hash = FNV_OFFSET;
    let mut read_total = 0u64;
    loop {
        control.wait_if_paused()?;
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        for byte in &buf[..n] {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(FNV_PRIME);
        }
        read_total += n as u64;
        progress(read_total);
    }
    Ok(format!("fnv1a64:{hash:016x}"))
}

/// Compare two files chunk by chunk, reporting the first differing byte offset.
pub fn compare_files_with_progress(
    left: &Path,
    right: &Path,
    control: &TaskControl,
    progress: &mut dyn FnMut(u64),
) -> Result<CompareResult, FsError> {
    let mut a = File::open(left).map_err(|_| FsError::NotFound(left.to_path_buf()))?;
    let mut b = File::open(right).map_err(|_| FsError::NotFound(right.to_path_buf()))?;
    let size_a = fs::metadata(left).map(|m| m.len()).unwrap_or(0);
    let size_b = fs::metadata(right).map(|m| m.len()).unwrap_or(0);
    let mut buf_a = vec![0u8; COPY_CHUNK];
    let mut buf_b = vec![0u8; COPY_CHUNK];
    let mut compared = 0u64;
    loop {
        control.wait_if_paused()?;
        let n_a = read_up_to(&mut a, &mut buf_a)?;
        let n_b = read_up_to(&mut b, &mut buf_b)?;
        let n = n_a.min(n_b);
        for index in 0..n {
            if buf_a[index] != buf_b[index] {
                return Ok(CompareResult::Different {
                    offset: compared + index as u64,
                });
            }
        }
        compared += n as u64;
        progress(compared);
        if n_a == 0 || n_b == 0 {
            if size_a == size_b && n_a == n_b {
                return Ok(CompareResult::Identical { size: size_a });
            }
            return Ok(CompareResult::Different { offset: compared });
        }
        if n_a != n_b {
            return Ok(CompareResult::Different { offset: compared });
        }
    }
}

/// Deterministic content/structure fingerprint for a file, directory tree, or
/// symlink. Used by conditional undo to detect destination changes before
/// deleting or moving a completed copy/move back.
pub fn fingerprint_path(path: &Path) -> Result<String, FsError> {
    const FNV_OFFSET: u64 = 0xcbf29ce484222325;
    const FNV_PRIME: u64 = 0x100000001b3;
    fn feed(hash: &mut u64, bytes: &[u8]) {
        for byte in bytes {
            *hash ^= u64::from(*byte);
            *hash = hash.wrapping_mul(FNV_PRIME);
        }
    }
    fn feed_u64(hash: &mut u64, value: u64) {
        feed(hash, &value.to_le_bytes());
    }
    fn feed_entry(path: &Path, relative: &Path, hash: &mut u64) -> Result<(), FsError> {
        let meta = fs::symlink_metadata(path)?;
        let file_type = meta.file_type();
        feed(hash, relative.to_string_lossy().as_bytes());
        feed(hash, &[0]);
        let modified = meta
            .modified()
            .ok()
            .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|duration| (duration.as_secs(), u64::from(duration.subsec_nanos())))
            .unwrap_or((0, 0));
        if file_type.is_symlink() {
            feed(hash, b"L");
            if let Ok(target) = fs::read_link(path) {
                feed(hash, target.to_string_lossy().as_bytes());
            }
        } else if file_type.is_dir() {
            feed(hash, b"D");
            feed_u64(hash, modified.0);
            feed_u64(hash, modified.1);
            let mut entries: Vec<_> = fs::read_dir(path)?.collect::<Result<_, _>>()?;
            entries.sort_by_key(|entry| entry.file_name());
            feed_u64(hash, entries.len() as u64);
            for entry in entries {
                feed_entry(&entry.path(), &relative.join(entry.file_name()), hash)?;
            }
        } else if file_type.is_file() {
            feed(hash, b"F");
            feed_u64(hash, meta.len());
            feed_u64(hash, modified.0);
            feed_u64(hash, modified.1);
            feed_u64(hash, u64::from(meta.permissions().readonly()));
            let mut file = File::open(path)?;
            let mut buffer = vec![0u8; COPY_CHUNK];
            loop {
                let read = file.read(&mut buffer)?;
                if read == 0 {
                    break;
                }
                feed(hash, &buffer[..read]);
            }
        } else {
            feed(hash, b"O");
        }
        Ok(())
    }

    let mut hash = FNV_OFFSET;
    feed_entry(path, Path::new(""), &mut hash)?;
    Ok(format!("fnv1a64:{hash:016x}"))
}

fn read_up_to(file: &mut File, buf: &mut [u8]) -> Result<usize, FsError> {
    let mut total = 0usize;
    while total < buf.len() {
        let n = file.read(&mut buf[total..])?;
        if n == 0 {
            break;
        }
        total += n;
    }
    Ok(total)
}

/// Pattern matching options for name and content searches.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SearchOptions {
    pub case_sensitive: bool,
    pub use_regex: bool,
}

impl SearchOptions {
    pub fn name_default() -> Self {
        Self {
            case_sensitive: false,
            use_regex: false,
        }
    }

    pub fn content_default() -> Self {
        Self {
            case_sensitive: false,
            use_regex: true,
        }
    }

    pub fn describe(self) -> &'static str {
        match (self.case_sensitive, self.use_regex) {
            (false, false) => "case-insensitive literal",
            (true, false) => "case-sensitive literal",
            (false, true) => "case-insensitive regex",
            (true, true) => "case-sensitive regex",
        }
    }
}

/// One search result. Name searches only carry `path`; content searches also
/// carry the 1-based line/character column, the matching line snippet, and the
/// matched substring length when known.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchHit {
    pub path: PathBuf,
    pub line: Option<u64>,
    pub column: Option<u64>,
    pub text: Option<String>,
    pub match_len: Option<usize>,
}

impl SearchHit {
    pub fn file(path: PathBuf) -> Self {
        Self {
            path,
            line: None,
            column: None,
            text: None,
            match_len: None,
        }
    }

    pub fn content(
        path: PathBuf,
        line: u64,
        column: u64,
        text: String,
        match_len: Option<usize>,
    ) -> Self {
        Self {
            path,
            line: Some(line),
            column: Some(column),
            text: Some(text),
            match_len,
        }
    }

    pub fn location(&self) -> Option<(u64, u64)> {
        Some((self.line?, self.column?))
    }
}

/// Compile a search pattern using the crate's small regex engine. Inline
/// flags in `pattern` can still override the requested case sensitivity.
pub fn compile_search_regex(
    pattern: &str,
    case_sensitive: bool,
) -> Result<crate::pattern::Regex, FsError> {
    let source = if case_sensitive {
        pattern.to_string()
    } else {
        format!("(?i){pattern}")
    };
    crate::pattern::Regex::new(&source).map_err(FsError::Invalid)
}

fn search_literal_spans(line: &str, pattern: &str, case_sensitive: bool) -> Vec<(usize, usize)> {
    if pattern.is_empty() {
        return Vec::new();
    }
    let hay: Vec<char> = if case_sensitive {
        line.chars().collect()
    } else {
        line.chars()
            .map(|ch| ch.to_lowercase().next().unwrap_or(ch))
            .collect()
    };
    let needle: Vec<char> = if case_sensitive {
        pattern.chars().collect()
    } else {
        pattern
            .chars()
            .map(|ch| ch.to_lowercase().next().unwrap_or(ch))
            .collect()
    };
    if needle.is_empty() || needle.len() > hay.len() {
        return Vec::new();
    }
    let mut spans = Vec::new();
    let mut index = 0usize;
    while index + needle.len() <= hay.len() {
        if hay[index..index + needle.len()] == needle[..] {
            spans.push((index, needle.len()));
            index += needle.len();
        } else {
            index += 1;
        }
    }
    spans
}

/// Character-column and length of the first match of `pattern` in `line`.
pub fn search_match_span(
    line: &str,
    pattern: &str,
    options: SearchOptions,
) -> Option<(usize, usize)> {
    if options.use_regex {
        let regex = compile_search_regex(pattern, options.case_sensitive).ok()?;
        regex.find_span(line)
    } else {
        search_literal_spans(line, pattern, options.case_sensitive)
            .into_iter()
            .next()
    }
}

fn search_progress_hits(hits: &[SearchHit]) -> Vec<PathBuf> {
    let mut seen = std::collections::BTreeSet::new();
    let mut paths = Vec::new();
    for hit in hits {
        if seen.insert(hit.path.clone()) {
            paths.push(hit.path.clone());
        }
    }
    paths
}

/// Recursively search file/directory names, reporting progress and honoring
/// cancellation/pause.
pub fn search_name_with_options(
    root: &Path,
    pattern: &str,
    options: SearchOptions,
    control: &TaskControl,
    progress: &mut dyn FnMut(u64, u64, &[PathBuf]),
) -> Result<Vec<PathBuf>, FsError> {
    let regex = if options.use_regex {
        Some(compile_search_regex(pattern, options.case_sensitive)?)
    } else {
        None
    };
    let needle = pattern.to_lowercase();
    let mut results = Vec::new();
    let mut scanned = 0u64;
    let total = count_entries(root);
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        control.wait_if_paused()?;
        let Ok(read) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in read.flatten() {
            control.wait_if_paused()?;
            scanned += 1;
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().to_string();
            let matched = if pattern.is_empty() {
                false
            } else if let Some(regex) = &regex {
                regex.is_match(&name)
            } else if options.case_sensitive {
                name.contains(pattern)
            } else {
                name.to_lowercase().contains(&needle)
            };
            if matched {
                results.push(path.clone());
            }
            if entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                stack.push(path);
            }
            if scanned.is_multiple_of(32) {
                progress(scanned, total, &results);
            }
        }
    }
    progress(scanned, total, &results);
    Ok(results)
}

/// Recursively search file/directory names containing `pattern`
/// (case-insensitive), reporting progress and honoring cancellation/pause.
pub fn search_name_with_progress(
    root: &Path,
    pattern: &str,
    control: &TaskControl,
    progress: &mut dyn FnMut(u64, u64, &[PathBuf]),
) -> Result<Vec<PathBuf>, FsError> {
    search_name_with_options(
        root,
        pattern,
        SearchOptions::name_default(),
        control,
        progress,
    )
}

/// Built-in fallback content search used when ripgrep is unavailable. Scans
/// text-like files up to 16 MiB and reports line/column matches.
pub fn search_content_with_options(
    root: &Path,
    pattern: &str,
    options: SearchOptions,
    control: &TaskControl,
    progress: &mut dyn FnMut(u64, u64, &[SearchHit]),
) -> Result<Vec<SearchHit>, FsError> {
    if pattern.trim().is_empty() {
        return Err(FsError::Invalid("empty content search pattern".into()));
    }
    let regex = if options.use_regex {
        Some(compile_search_regex(pattern, options.case_sensitive)?)
    } else {
        None
    };
    let total = count_entries(root);
    let mut hits = Vec::new();
    let mut scanned = 0u64;
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        control.wait_if_paused()?;
        let Ok(read) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in read.flatten() {
            control.wait_if_paused()?;
            scanned += 1;
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            let path = entry.path();
            if file_type.is_dir() {
                stack.push(path);
            } else if file_type.is_file() {
                let small = entry
                    .metadata()
                    .map(|meta| meta.len() <= 16 * 1024 * 1024)
                    .unwrap_or(false);
                if small
                    && let Ok(bytes) = fs::read(&path)
                    && !bytes.iter().take(4096).any(|byte| *byte == 0)
                {
                    let text = String::from_utf8_lossy(&bytes);
                    for (line_index, raw_line) in text.lines().enumerate() {
                        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
                        if let Some(regex) = &regex {
                            for (start, end) in regex.find_spans(line) {
                                let mut snippet: String = line.chars().take(2048).collect();
                                if line.chars().count() > 2048 {
                                    snippet.push('…');
                                }
                                hits.push(SearchHit::content(
                                    path.clone(),
                                    line_index as u64 + 1,
                                    start as u64 + 1,
                                    snippet,
                                    Some(end.saturating_sub(start)),
                                ));
                            }
                        } else {
                            for (start, len) in
                                search_literal_spans(line, pattern, options.case_sensitive)
                            {
                                let mut snippet: String = line.chars().take(2048).collect();
                                if line.chars().count() > 2048 {
                                    snippet.push('…');
                                }
                                hits.push(SearchHit::content(
                                    path.clone(),
                                    line_index as u64 + 1,
                                    start as u64 + 1,
                                    snippet,
                                    Some(len),
                                ));
                            }
                        }
                    }
                }
            }
            if scanned.is_multiple_of(32) {
                progress(scanned, total.max(scanned), &hits);
            }
        }
    }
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
    progress(scanned, total.max(scanned), &hits);
    Ok(hits)
}

/// Path-only progress compatibility helper for callers that don't need lines.
pub fn search_content_with_progress(
    root: &Path,
    pattern: &str,
    control: &TaskControl,
    progress: &mut dyn FnMut(u64, u64, &[PathBuf]),
) -> Result<Vec<PathBuf>, FsError> {
    let hits = search_content_with_options(
        root,
        pattern,
        SearchOptions::content_default(),
        control,
        &mut |scanned, total, hits| {
            let paths = search_progress_hits(hits);
            progress(scanned, total, &paths);
        },
    )?;
    Ok(hits.into_iter().map(|hit| hit.path).collect())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirEntry {
    pub name: String,
    pub path: PathBuf,
    pub is_dir: bool,
    pub is_symlink: bool,
    pub size: u64,
    /// Unix seconds (0 when unavailable).
    pub modified: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "engawa-fs-test-{name}-{}-{}",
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
    fn copy_detects_conflict_and_overwrites_when_requested() {
        let dir = temp_dir("conflict");
        let src = dir.join("a.txt");
        let dst = dir.join("b.txt");
        fs::write(&src, b"new").unwrap();
        fs::write(&dst, b"old").unwrap();

        let control = TaskControl::new();
        let err = check_destination_conflict(&src, &dst, false).unwrap_err();
        assert_eq!(err, FsError::Conflict(dst.clone()));
        let mut progress = |_| {};
        let err = copy_file_with_progress(&src, &dst, false, &control, &mut progress).unwrap_err();
        assert!(matches!(err, FsError::Conflict(_)));
        assert_eq!(fs::read(&dst).unwrap(), b"old");

        copy_file_with_progress(&src, &dst, true, &control, &mut progress).unwrap();
        assert_eq!(fs::read(&dst).unwrap(), b"new");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn copying_into_directory_uses_source_file_name() {
        let dir = temp_dir("intodir");
        let src = dir.join("a.txt");
        let dest_dir = dir.join("target");
        fs::create_dir_all(&dest_dir).unwrap();
        fs::write(&src, b"hello").unwrap();
        let resolved = check_destination_conflict(&src, &dest_dir, false).unwrap();
        assert_eq!(resolved, dest_dir.join("a.txt"));
        let control = TaskControl::new();
        let mut progress = |_| {};
        copy_path_with_progress(&src, &resolved, false, &control, &mut progress).unwrap();
        assert_eq!(fs::read(resolved).unwrap(), b"hello");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn cancelled_copy_removes_partial_destination() {
        let dir = temp_dir("cancel");
        let src = dir.join("big.bin");
        let dst = dir.join("out.bin");
        fs::write(&src, vec![7u8; COPY_CHUNK + 10]).unwrap();
        let control = TaskControl::new();
        let cancel = control.clone();
        let mut first = true;
        let mut progress = |_done| {
            if first {
                first = false;
                cancel.cancel();
            }
        };
        let err = copy_file_with_progress(&src, &dst, false, &control, &mut progress).unwrap_err();
        assert_eq!(err, FsError::Cancelled);
        assert!(!dst.exists(), "partial destination must be cleaned up");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn delete_tree_and_copy_tree() {
        let dir = temp_dir("tree");
        let src = dir.join("src");
        fs::create_dir_all(src.join("sub")).unwrap();
        fs::write(src.join("one.txt"), b"1").unwrap();
        fs::write(src.join("sub/two.txt"), b"22").unwrap();
        let dst = dir.join("dst");
        let control = TaskControl::new();
        let mut progress = |_| {};
        copy_path_with_progress(&src, &dst, false, &control, &mut progress).unwrap();
        assert_eq!(fs::read(dst.join("sub/two.txt")).unwrap(), b"22");
        let mut removed = 0;
        delete_path_with_progress(&dst, &control, &mut |n| removed = n).unwrap();
        assert!(removed >= 4);
        assert!(!dst.exists());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn rejects_same_path_and_directory_into_descendant() {
        let dir = temp_dir("self-copy");
        let folder = dir.join("folder");
        fs::create_dir_all(folder.join("sub")).unwrap();
        let file = folder.join("a.txt");
        fs::write(&file, b"x").unwrap();
        let control = TaskControl::new();
        let mut progress = |_| {};
        let err = check_destination_conflict(&file, &file, true).unwrap_err();
        assert!(
            matches!(err, FsError::Invalid(ref message) if message.contains("same")),
            "{err:?}"
        );
        let nested = folder.join("sub").join("nested");
        let err = check_destination_conflict(&folder, &nested, true).unwrap_err();
        assert!(
            matches!(err, FsError::Invalid(ref message) if message.contains("into itself")),
            "{err:?}"
        );
        // A sibling with a shared name prefix is not a descendant.
        let sibling = dir.join("folder-other");
        assert!(check_destination_conflict(&folder, &sibling, true).is_ok());
        copy_path_with_progress(&folder, &sibling, false, &control, &mut progress).unwrap();
        verify_copied_path(&folder, &sibling, &control).unwrap();
        fs::write(sibling.join("a.txt"), b"changed").unwrap();
        let err = verify_copied_path(&folder, &sibling, &control).unwrap_err();
        assert!(matches!(err, FsError::Io(_)), "{err:?}");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn disk_space_check_reports_insufficient_capacity() {
        let dir = temp_dir("space");
        if available_space(&dir).is_some() {
            let err = check_disk_space(&dir, u64::MAX).unwrap_err();
            assert!(
                matches!(
                    err,
                    FsError::InsufficientSpace {
                        needed: u64::MAX,
                        ..
                    }
                ),
                "{err:?}"
            );
            assert!(err.to_string().contains("insufficient disk space"));
        }
        assert!(check_disk_space(&dir, 0).is_ok());
        fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn copy_and_delete_do_not_follow_symlinks() {
        use std::os::unix::fs::symlink;
        let dir = temp_dir("symlink");
        let target_dir = dir.join("target");
        fs::create_dir_all(&target_dir).unwrap();
        fs::write(target_dir.join("inside.txt"), b"inside").unwrap();
        let link = dir.join("link");
        symlink(&target_dir, &link).unwrap();
        let copied_link = dir.join("copied-link");
        let control = TaskControl::new();
        let mut progress = |_| {};
        copy_path_with_progress(&link, &copied_link, false, &control, &mut progress).unwrap();
        assert!(
            fs::symlink_metadata(&copied_link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(fs::read_link(&copied_link).unwrap(), target_dir);
        verify_copied_path(&link, &copied_link, &control).unwrap();
        delete_path_with_progress(&copied_link, &control, &mut |_| {}).unwrap();
        assert!(!copied_link.exists());
        assert!(target_dir.join("inside.txt").exists());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn hash_and_compare_detect_identical_and_different_files() {
        let dir = temp_dir("hashcompare");
        let a = dir.join("a.txt");
        let b = dir.join("b.txt");
        fs::write(&a, b"hello").unwrap();
        fs::write(&b, b"hello").unwrap();
        fs::write(dir.join("c.txt"), b"hallo").unwrap();
        let control = TaskControl::new();
        let mut progress = |_| {};
        let hash = hash_file_with_progress(&a, &control, &mut progress).unwrap();
        assert_eq!(hash, "fnv1a64:a430d84680aabd0b");
        assert_eq!(
            compare_files_with_progress(&a, &b, &control, &mut progress).unwrap(),
            CompareResult::Identical { size: 5 }
        );
        assert_eq!(
            compare_files_with_progress(&a, &dir.join("c.txt"), &control, &mut progress).unwrap(),
            CompareResult::Different { offset: 1 }
        );
        assert_eq!(
            compare_files_with_progress(&a, &dir.join("larger.txt"), &control, &mut progress)
                .unwrap_err(),
            FsError::NotFound(dir.join("larger.txt"))
        );
        fs::write(dir.join("larger.txt"), b"hello!").unwrap();
        assert_eq!(
            compare_files_with_progress(&a, &dir.join("larger.txt"), &control, &mut progress)
                .unwrap(),
            CompareResult::Different { offset: 5 }
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn fingerprint_detects_content_structure_and_metadata_changes() {
        let dir = temp_dir("fingerprint");
        let file = dir.join("a.txt");
        fs::write(&file, b"hello").unwrap();
        let initial_file = fingerprint_path(&file).unwrap();
        let initial_dir = fingerprint_path(&dir).unwrap();
        assert!(initial_file.starts_with("fnv1a64:"));
        assert!(initial_dir.starts_with("fnv1a64:"));
        assert_eq!(fingerprint_path(&file).unwrap(), initial_file);
        assert_eq!(fingerprint_path(&dir).unwrap(), initial_dir);

        // Same-length content change is detected by the content hash.
        fs::write(&file, b"hallo").unwrap();
        assert_ne!(fingerprint_path(&file).unwrap(), initial_file);
        let changed_file = fingerprint_path(&file).unwrap();
        // Adding an entry changes the directory fingerprint.
        assert_ne!(fingerprint_path(&dir).unwrap(), initial_dir);
        fs::write(dir.join("b.txt"), b"b").unwrap();
        assert_ne!(fingerprint_path(&dir).unwrap(), initial_dir);

        // Missing paths report an error.
        assert!(fingerprint_path(&dir.join("missing.txt")).is_err());

        // Symlinks are fingerprinted as links (target text), not followed.
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let link = dir.join("link");
            symlink(&file, &link).unwrap();
            let before = fingerprint_path(&link).unwrap();
            fs::write(&file, b"changed").unwrap();
            let after = fingerprint_path(&link).unwrap();
            assert_eq!(before, after);
            assert_ne!(fingerprint_path(&dir).unwrap(), initial_dir);
        }
        // Keep the changed file fingerprint referenced so the test also
        // documents that a second content change changes it again.
        fs::write(&file, b"world").unwrap();
        assert_ne!(fingerprint_path(&file).unwrap(), changed_file);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn search_name_recurses_and_reports_matches() {
        let dir = temp_dir("search");
        fs::create_dir_all(dir.join("sub")).unwrap();
        fs::write(dir.join("find-me.txt"), b"a").unwrap();
        fs::write(dir.join("sub/find-me-too.txt"), b"b").unwrap();
        fs::write(dir.join("other.txt"), b"c").unwrap();
        let control = TaskControl::new();
        let results =
            search_name_with_progress(&dir, "FIND-ME", &control, &mut |_, _, _| {}).unwrap();
        assert_eq!(results.len(), 2);

        let sensitive = search_name_with_options(
            &dir,
            "FIND-ME",
            SearchOptions {
                case_sensitive: true,
                use_regex: false,
            },
            &control,
            &mut |_, _, _| {},
        )
        .unwrap();
        assert!(sensitive.is_empty(), "{sensitive:?}");
        let regex = search_name_with_options(
            &dir,
            r"^find-me.*\.txt$",
            SearchOptions {
                case_sensitive: false,
                use_regex: true,
            },
            &control,
            &mut |_, _, _| {},
        )
        .unwrap();
        assert_eq!(regex.len(), 2);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn fallback_content_search_reports_lines_columns_and_options() {
        let dir = temp_dir("content-fallback");
        let file = dir.join("notes.txt");
        fs::write(
            &file,
            "first line\nAlpha Needle here and needle again\nNO MATCH\n",
        )
        .unwrap();
        let control = TaskControl::new();
        let mut hits = search_content_with_options(
            &dir,
            "needle",
            SearchOptions::content_default(),
            &control,
            &mut |_, _, _| {},
        )
        .unwrap();
        assert_eq!(hits.len(), 2, "{hits:?}");
        assert_eq!(hits[0].line, Some(2));
        assert_eq!(hits[0].column, Some(7));
        assert_eq!(hits[0].match_len, Some(6));
        assert_eq!(
            hits[0].text.as_deref(),
            Some("Alpha Needle here and needle again")
        );
        assert_eq!(hits[1].column, Some(23));

        let sensitive = search_content_with_options(
            &dir,
            "needle",
            SearchOptions {
                case_sensitive: true,
                use_regex: false,
            },
            &control,
            &mut |_, _, _| {},
        )
        .unwrap();
        assert_eq!(sensitive.len(), 1, "{sensitive:?}");
        assert_eq!(sensitive[0].column, Some(23));

        hits = search_content_with_options(
            &dir,
            r"n[eE]+dle",
            SearchOptions {
                case_sensitive: true,
                use_regex: true,
            },
            &control,
            &mut |_, _, _| {},
        )
        .unwrap();
        assert_eq!(hits.len(), 1, "{hits:?}");
        assert_eq!(hits[0].line, Some(2));
        assert_eq!(hits[0].column, Some(23));
        assert_eq!(hits[0].match_len, Some(6));

        let error = search_content_with_options(
            &dir,
            r"[",
            SearchOptions {
                case_sensitive: false,
                use_regex: true,
            },
            &control,
            &mut |_, _, _| {},
        )
        .unwrap_err();
        assert!(matches!(error, FsError::Invalid(_)));
        fs::remove_dir_all(dir).unwrap();
    }
}
