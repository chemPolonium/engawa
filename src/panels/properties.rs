use super::*;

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
        let probe = if dir.as_os_str().is_empty() {
            Path::new(".")
        } else {
            dir
        };
        if probe.join(".git").exists() {
            return Some(probe.to_path_buf());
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
