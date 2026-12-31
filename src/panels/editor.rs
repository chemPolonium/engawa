use super::*;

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
