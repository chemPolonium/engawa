use super::*;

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
