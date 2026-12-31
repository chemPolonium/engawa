use super::*;

pub struct HelpItem {
    pub name: String,
    pub summary: String,
    pub needs_selection: bool,
    pub destructive: bool,
    pub asynchronous: bool,
}

/// Shared searchable command discovery panel. It lists contextual metadata
/// catalog entries plus user-defined Scheme procedures and executes the
/// selected command in the context from which Help was opened.
pub struct HelpPanel {
    pub scope: CommandContext,
    pub target_context: InvocationContext,
    pub filter: String,
    pub entries: Vec<HelpItem>,
    pub selected: usize,
    pub user_commands: Vec<String>,
    pub shortcuts: BTreeMap<String, Vec<String>>,
    pub buffer: LogicalBuffer,
}

impl HelpPanel {
    pub fn new(
        scope: CommandContext,
        target_context: InvocationContext,
        user_commands: Vec<String>,
    ) -> Self {
        let mut buffer = LogicalBuffer::readonly();
        buffer.set_wrap(true);
        buffer.set_show_scrollbar(true);
        let mut panel = Self {
            scope,
            target_context,
            filter: String::new(),
            entries: Vec::new(),
            selected: 0,
            user_commands,
            shortcuts: BTreeMap::new(),
            buffer,
        };
        panel.rebuild();
        panel
    }

    pub fn with_shortcuts(mut self, shortcuts: BTreeMap<String, Vec<String>>) -> Self {
        self.shortcuts = shortcuts;
        self.rebuild();
        self
    }

    pub fn selected_name(&self) -> Option<String> {
        self.entries
            .get(self.selected)
            .map(|item| item.name.clone())
    }

    pub fn move_selection(&mut self, delta: i32) {
        if self.entries.is_empty() {
            self.selected = 0;
            return;
        }
        let max = self.entries.len().saturating_sub(1) as i32;
        self.selected = (self.selected as i32 + delta).clamp(0, max) as usize;
        self.rebuild();
    }

    pub fn set_selection(&mut self, index: usize) {
        if self.entries.is_empty() {
            self.selected = 0;
        } else {
            self.selected = index.min(self.entries.len() - 1);
        }
        self.rebuild();
    }

    pub fn push_filter_char(&mut self, ch: char) {
        self.filter.push(ch);
        self.rebuild();
    }

    pub fn pop_filter(&mut self) {
        if self.filter.pop().is_some() {
            self.rebuild();
        }
    }

    pub fn clear_filter(&mut self) {
        if !self.filter.is_empty() {
            self.filter.clear();
            self.rebuild();
        }
    }

    pub fn rebuild(&mut self) {
        let theme = palette();
        let p = theme.palette;
        let needle = self.filter.to_lowercase();
        let mut entries = Vec::new();
        for meta in COMMAND_CATALOG
            .iter()
            .filter(|meta| meta.applies_to(self.scope))
        {
            if needle.is_empty()
                || meta.name.to_lowercase().contains(&needle)
                || meta.summary.to_lowercase().contains(&needle)
            {
                entries.push(HelpItem {
                    name: meta.name.to_string(),
                    summary: meta.summary.to_string(),
                    needs_selection: meta.needs_selection,
                    destructive: meta.destructive,
                    asynchronous: meta.asynchronous,
                });
            }
        }
        for name in &self.user_commands {
            if !entries.iter().any(|item| item.name == *name)
                && (needle.is_empty()
                    || name.to_lowercase().contains(&needle)
                    || "user-defined scheme command".contains(&needle))
            {
                entries.push(HelpItem {
                    name: name.clone(),
                    summary: "user-defined Scheme command".into(),
                    needs_selection: false,
                    destructive: false,
                    asynchronous: false,
                });
            }
        }
        self.entries = entries;
        if self.entries.is_empty() {
            self.selected = 0;
        } else {
            self.selected = self.selected.min(self.entries.len() - 1);
        }
        let mut text = String::new();
        let mut spans = Vec::new();
        let mut hotspots = Vec::new();
        if self.entries.is_empty() {
            let message = if self.filter.is_empty() {
                "(no contextual commands)"
            } else {
                "(no matching commands)"
            };
            let start = text.chars().count();
            text.push_str(message);
            let end = text.chars().count();
            text.push('\n');
            spans.push(BufferSpan::new(
                start,
                end,
                Style::new().fg(p.muted).italic(),
            ));
        } else {
            for (index, item) in self.entries.iter().enumerate() {
                let line_start = text.chars().count();
                let name_start = line_start;
                text.push_str(&item.name);
                let name_end = text.chars().count();
                text.push_str(&format!(
                    "{:<width$}",
                    "",
                    width = 12usize.saturating_sub(item.name.chars().count())
                ));
                text.push_str(&item.summary);
                let mut flags = String::new();
                if item.needs_selection {
                    flags.push_str(" [selection]");
                }
                if item.destructive {
                    flags.push_str(" [destructive]");
                }
                if item.asynchronous {
                    flags.push_str(" [async]");
                }
                text.push_str(&flags);
                if let Some(shortcuts) = self.shortcuts.get(&item.name.to_ascii_lowercase())
                    && !shortcuts.is_empty()
                {
                    text.push_str(&format!("  ·  {}", shortcuts.join(", ")));
                }
                let line_end = text.chars().count();
                text.push('\n');
                spans.push(BufferSpan::new(
                    name_start,
                    name_end,
                    Style::new().fg(p.accent).bold(),
                ));
                if index == self.selected {
                    spans.push(BufferSpan::new(
                        line_start,
                        line_end,
                        Style::new().fg(p.strong).bg(p.selection_row).bold(),
                    ));
                }
                hotspots.push(BufferHotspot::new(
                    line_start,
                    line_end,
                    HotspotAction::HelpEntry(index),
                ));
            }
        }
        let prev_view_row = self.buffer.view_row();
        self.buffer.set_text(&text);
        self.buffer.set_spans(spans);
        self.buffer.set_hotspots(hotspots);
        self.buffer.set_view_row(prev_view_row);
        let height = self.buffer.last_content_height();
        if height > 0 && !self.entries.is_empty() {
            self.buffer
                .ensure_logical_row_visible(self.selected, height);
        }
    }
}
