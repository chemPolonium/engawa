use super::*;

/// Static text output panel (for external command results and similar output).
pub struct OutputPanel {
    pub title: String,
    pub buffer: LogicalBuffer,
}

impl OutputPanel {
    pub fn new(title: String, text: String) -> Self {
        let mut buffer = LogicalBuffer::readonly();
        buffer.set_wrap(true);
        let clean = crate::terminal::sanitize_terminal_text(&text);
        buffer.set_text(&clean);
        Self { title, buffer }
    }
}
