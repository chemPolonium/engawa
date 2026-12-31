use super::*;

pub struct ReplPanel {
    pub output: LogicalBuffer,
    pub input: LogicalBuffer,
    pub history: Vec<String>,
    pub history_index: usize,
    pub pending: usize,
}

impl Default for ReplPanel {
    fn default() -> Self {
        Self::new()
    }
}

impl ReplPanel {
    pub fn new() -> Self {
        let mut output = LogicalBuffer::readonly();
        output.set_follow_tail(true);
        output.set_wrap(true);
        output.set_text(
            "Engawa shared Scheme REPL (Steel).\nDefine procedures with (define (name ...) ...), then type their names in any command bar.\n",
        );
        let mut input = LogicalBuffer::editable(true);
        input.set_wrap(true);
        Self {
            output,
            input,
            history: Vec::new(),
            history_index: 0,
            pending: 0,
        }
    }

    pub fn push_output(&mut self, text: &str) {
        self.output.append_text(text);
    }

    pub fn push_line(&mut self, text: &str) {
        self.output.append_text(text);
        self.output.append_text("\n");
    }

    pub fn take_input(&mut self) -> Option<String> {
        let code = self.input.text().trim().to_string();
        if code.is_empty() {
            self.input.set_text("");
            return None;
        }
        if self.history.last().map(|s| s.as_str()) != Some(code.as_str()) {
            self.history.push(code.clone());
        }
        self.history_index = self.history.len();
        self.input.set_text("");
        self.push_line(&format!("> {code}"));
        Some(code)
    }

    pub fn history_prev(&mut self) -> bool {
        if self.history.is_empty() {
            return false;
        }
        if self.history_index > 0 {
            self.history_index -= 1;
        }
        let text = self.history[self.history_index].clone();
        self.input.set_text(text);
        let len = self.input.text().chars().count();
        self.input.set_cursor(len);
        true
    }

    pub fn history_next(&mut self) -> bool {
        if self.history.is_empty() || self.history_index + 1 >= self.history.len() {
            return false;
        }
        self.history_index += 1;
        let text = self.history[self.history_index].clone();
        self.input.set_text(text);
        let len = self.input.text().chars().count();
        self.input.set_cursor(len);
        true
    }

    pub fn clear_output(&mut self) {
        self.output.set_text("");
    }
}
