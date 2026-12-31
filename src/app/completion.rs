use super::*;

impl EngawaApp {
    pub(super) fn refresh_repl_completion(&mut self, panel: PanelId, explicit: bool) {
        if self.workspace.focus_panel != Some(panel) || self.workspace.focus_command.is_some() {
            self.repl_completion = None;
            return;
        }
        let Some((text, cursor)) = self.workspace.panel(panel).and_then(|p| match &p.content {
            PanelContent::Repl(repl) => Some((repl.input.text().to_string(), repl.input.cursor())),
            _ => None,
        }) else {
            self.repl_completion = None;
            return;
        };
        let chars: Vec<char> = text.chars().collect();
        let cursor = cursor.min(chars.len());
        let mut start = cursor;
        while start > 0 && is_scheme_symbol_char(chars[start - 1]) {
            start -= 1;
        }
        let mut end = cursor;
        while end < chars.len() && is_scheme_symbol_char(chars[end]) {
            end += 1;
        }
        let prefix: String = chars[start..cursor].iter().collect();
        if prefix.is_empty() && !explicit {
            self.repl_completion = None;
            return;
        }
        if self.repl_env.is_empty() {
            self.repl_completion = None;
            return;
        }
        let mut scored: Vec<(i32, String)> = self
            .repl_env
            .iter()
            .filter_map(|name| {
                if prefix.is_empty() {
                    Some((0, name.clone()))
                } else {
                    fuzzy_match_indices(name, &prefix).map(|(score, _)| (score, name.clone()))
                }
            })
            .collect();
        scored.sort_by(|(score_a, name_a), (score_b, name_b)| {
            score_a.cmp(score_b).then_with(|| name_a.cmp(name_b))
        });
        let mut seen = HashSet::new();
        let items: Vec<String> = scored
            .into_iter()
            .filter(|(_, name)| seen.insert(name.to_lowercase()))
            .take(64)
            .map(|(_, name)| name)
            .collect();
        if items.is_empty() {
            self.repl_completion = None;
            return;
        }
        let preserved = self
            .repl_completion
            .as_ref()
            .filter(|c| c.panel == panel && c.prefix == prefix && c.explicit == explicit)
            .map(|c| c.selected.min(items.len().saturating_sub(1)))
            .unwrap_or(0);
        self.repl_completion = Some(ReplCompletion {
            panel,
            replace_start: start,
            replace_end: end,
            prefix,
            items,
            selected: preserved,
            explicit,
        });
    }

    pub(super) fn move_repl_completion(&mut self, delta: i32) {
        if let Some(comp) = self.repl_completion.as_mut() {
            let len = comp.items.len();
            if len == 0 {
                return;
            }
            let current = comp.selected.min(len - 1) as i32;
            comp.selected = (current + delta).rem_euclid(len as i32) as usize;
        }
    }

    pub(super) fn accept_repl_completion(&mut self) {
        let Some(comp) = self.repl_completion.take() else {
            return;
        };
        let Some(item) = comp.items.get(comp.selected).cloned() else {
            return;
        };
        if let Some(panel) = self.workspace.panel_mut(comp.panel)
            && let PanelContent::Repl(repl) = &mut panel.content
        {
            repl.input
                .replace_range(comp.replace_start, comp.replace_end, &item);
        }
    }

    pub(super) fn refresh_command_completion(&mut self, explicit: bool) {
        if self.mode != CommandMode::Edit {
            self.command_completion = None;
            return;
        }
        let Some(target) = self.workspace.focus_command else {
            self.command_completion = None;
            return;
        };
        let Some(buffer) = self.workspace.command_buffer(target) else {
            self.command_completion = None;
            return;
        };
        let text = buffer.text().to_string();
        let cursor = buffer.cursor();
        let chars: Vec<char> = text.chars().collect();
        let cursor = cursor.min(chars.len());
        let mut start = cursor;
        while start > 0 && is_scheme_symbol_char(chars[start - 1]) {
            start -= 1;
        }
        let mut end = cursor;
        while end < chars.len() && is_scheme_symbol_char(chars[end]) {
            end += 1;
        }
        let prefix: String = chars[start..cursor].iter().collect();
        if prefix.is_empty() && !explicit {
            self.command_completion = None;
            return;
        }
        if self.repl_env.is_empty() {
            self.command_completion = None;
            return;
        }
        let mut scored: Vec<(i32, String)> = self
            .repl_env
            .iter()
            .filter_map(|name| {
                if prefix.is_empty() {
                    Some((0, name.clone()))
                } else {
                    fuzzy_match_indices(name, &prefix).map(|(score, _)| (score, name.clone()))
                }
            })
            .collect();
        scored.sort_by(|(score_a, name_a), (score_b, name_b)| {
            score_a.cmp(score_b).then_with(|| name_a.cmp(name_b))
        });
        let mut seen = HashSet::new();
        let items: Vec<String> = scored
            .into_iter()
            .filter(|(_, name)| seen.insert(name.to_lowercase()))
            .take(64)
            .map(|(_, name)| name)
            .collect();
        if items.is_empty() {
            self.command_completion = None;
            return;
        }
        let preserved = self
            .command_completion
            .as_ref()
            .filter(|c| c.target == target && c.prefix == prefix && c.explicit == explicit)
            .map(|c| c.selected.min(items.len().saturating_sub(1)))
            .unwrap_or(0);
        self.command_completion = Some(CommandCompletion {
            target,
            replace_start: start,
            replace_end: end,
            prefix,
            items,
            selected: preserved,
            explicit,
        });
    }

    pub(super) fn move_command_completion(&mut self, delta: i32) {
        if let Some(comp) = self.command_completion.as_mut() {
            let len = comp.items.len();
            if len == 0 {
                return;
            }
            let current = comp.selected.min(len - 1) as i32;
            comp.selected = (current + delta).rem_euclid(len as i32) as usize;
        }
    }

    pub(super) fn accept_command_completion(&mut self) {
        let Some(comp) = self.command_completion.take() else {
            return;
        };
        let Some(item) = comp.items.get(comp.selected).cloned() else {
            return;
        };
        if let Some(buffer) = self.workspace.command_buffer_mut(comp.target) {
            buffer.replace_range(comp.replace_start, comp.replace_end, &item);
            buffer.touch(self.ticks);
        }
        self.refresh_command_annotations();
    }

    pub(super) fn handle_command_completion_key(&mut self, key: KeyEvent) -> bool {
        let Some(comp) = self.command_completion.as_ref() else {
            return false;
        };
        if self.workspace.focus_command != Some(comp.target) || self.mode != CommandMode::Edit {
            self.command_completion = None;
            return false;
        }
        match key.key {
            Key::Up if !key.ctrl && !key.alt => {
                self.move_command_completion(-1);
                true
            }
            Key::Down if !key.ctrl && !key.alt => {
                self.move_command_completion(1);
                true
            }
            Key::PageUp if !key.ctrl && !key.alt => {
                self.move_command_completion(-8);
                true
            }
            Key::PageDown if !key.ctrl && !key.alt => {
                self.move_command_completion(8);
                true
            }
            Key::Tab if !key.ctrl && !key.alt => {
                self.accept_command_completion();
                true
            }
            Key::Enter if !key.ctrl && !key.alt => {
                self.accept_command_completion();
                true
            }
            Key::Esc => {
                self.command_completion = None;
                true
            }
            _ => false,
        }
    }

    pub(super) fn command_bar_rect(
        layout: &WorkspaceLayout,
        target: CommandTarget,
    ) -> Option<Rect> {
        match target {
            CommandTarget::Global => Some(layout.global_bar),
            CommandTarget::Column(id) => layout
                .columns
                .iter()
                .find(|column| column.id == id)
                .map(|column| column.command_bar),
            CommandTarget::Panel(id) => layout.panel(id).map(|panel| panel.command_bar),
        }
    }

    pub(super) fn click_command_completion(
        &mut self,
        layout: &WorkspaceLayout,
        width: u16,
        height: u16,
        m: MouseEvent,
    ) -> bool {
        let Some(comp) = self.command_completion.as_ref() else {
            return false;
        };
        let Some(bar) = Self::command_bar_rect(layout, comp.target) else {
            self.command_completion = None;
            return false;
        };
        let Some((rect, rows, start)) =
            command_completion_layout(bar, width, height, comp.items.len(), comp.selected)
        else {
            self.command_completion = None;
            return false;
        };
        if !rect.contains(m.x, m.y) {
            self.command_completion = None;
            return false;
        }
        let Some(row) = m.y.checked_sub(rect.y.saturating_add(1)).map(usize::from) else {
            return true;
        };
        if row < rows {
            let index = start + row;
            let can_accept = self
                .command_completion
                .as_ref()
                .is_some_and(|c| index < c.items.len());
            if can_accept {
                if let Some(comp) = self.command_completion.as_mut() {
                    comp.selected = index;
                }
                self.accept_command_completion();
            }
        }
        true
    }

    pub(super) fn handle_repl_completion_key(&mut self, key: KeyEvent) -> bool {
        let Some(comp) = self.repl_completion.as_ref() else {
            return false;
        };
        let panel = comp.panel;
        if self.workspace.focus_panel != Some(panel) || self.workspace.focus_command.is_some() {
            self.repl_completion = None;
            return false;
        }
        match key.key {
            Key::Up if !key.ctrl && !key.alt => {
                self.move_repl_completion(-1);
                true
            }
            Key::Down if !key.ctrl && !key.alt => {
                self.move_repl_completion(1);
                true
            }
            Key::PageUp if !key.ctrl && !key.alt => {
                self.move_repl_completion(-8);
                true
            }
            Key::PageDown if !key.ctrl && !key.alt => {
                self.move_repl_completion(8);
                true
            }
            Key::Tab if !key.ctrl && !key.alt => {
                self.accept_repl_completion();
                true
            }
            Key::Enter if !key.ctrl && !key.alt => {
                self.accept_repl_completion();
                true
            }
            Key::Esc => {
                self.repl_completion = None;
                true
            }
            _ => false,
        }
    }

    pub(super) fn click_repl_completion(&mut self, geom: PanelGeometry, m: MouseEvent) -> bool {
        let Some(comp) = self.repl_completion.as_ref() else {
            return false;
        };
        if comp.panel != geom.id {
            self.repl_completion = None;
            return false;
        }
        let Some((rect, rows, start)) =
            repl_completion_layout(geom.content, comp.items.len(), comp.selected)
        else {
            self.repl_completion = None;
            return false;
        };
        if !rect.contains(m.x, m.y) {
            self.repl_completion = None;
            return false;
        }
        let Some(row) = m.y.checked_sub(rect.y.saturating_add(1)).map(usize::from) else {
            return true;
        };
        if row < rows {
            let index = start + row;
            let can_accept = self
                .repl_completion
                .as_ref()
                .is_some_and(|c| index < c.items.len());
            if can_accept {
                if let Some(comp) = self.repl_completion.as_mut() {
                    comp.selected = index;
                }
                self.accept_repl_completion();
            }
        }
        true
    }
}
