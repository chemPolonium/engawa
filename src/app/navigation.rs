use super::*;

impl EngawaApp {
    pub(super) fn open_path_prompt(&mut self, pid: PanelId) {
        let Some(path) = self
            .workspace
            .panel(pid)
            .and_then(|panel| match &panel.content {
                PanelContent::Directory(dir) => Some(dir.path.display().to_string()),
                _ => None,
            })
        else {
            return;
        };
        self.open_prompt(
            "Directory path:",
            &path,
            PromptPurpose::NavigatePath { panel: pid },
        );
    }

    pub(super) fn open_filter_prompt(&mut self, pid: PanelId) {
        let initial = self
            .workspace
            .panel(pid)
            .and_then(|p| match &p.content {
                PanelContent::Directory(d) => Some(d.filter.clone()),
                _ => None,
            })
            .unwrap_or_default();
        self.open_prompt(
            "Filter name contains:",
            &initial,
            PromptPurpose::SetFilter { panel: pid },
        );
    }

    pub(super) fn begin_inline_rename(&mut self, pid: PanelId) {
        let Some(path) = self
            .workspace
            .panel(pid)
            .and_then(|panel| match &panel.content {
                PanelContent::Directory(dir) => dir.cursor_entry().map(|entry| entry.path.clone()),
                _ => None,
            })
        else {
            self.set_status("No item selected");
            return;
        };
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_default();
        let mut input = LogicalBuffer::editable(true);
        input.set_show_scrollbar(false);
        input.set_text(&name);
        let len = input.text().chars().count();
        input.set_cursor(len);
        self.inline_rename = Some(InlineRename {
            panel: pid,
            path,
            input,
        });
    }

    pub(super) fn commit_inline_rename(&mut self) {
        let Some(existing) = self.inline_rename.as_ref() else {
            return;
        };
        let value = existing.input.text().trim().to_string();
        let path = existing.path.clone();
        if value.is_empty() {
            self.set_error("Name cannot be empty");
            return;
        }
        if value.contains('/') || value.contains('\\') {
            self.set_error("Name cannot contain path separators");
            return;
        }
        let parent = path.parent().unwrap_or(Path::new("."));
        let target = parent.join(&value);
        if target == path {
            self.inline_rename = None;
            self.set_status("Rename unchanged");
            return;
        }
        if target.exists() {
            self.set_error(format!("destination already exists: {}", target.display()));
            return;
        }
        self.inline_rename = None;
        match std::fs::rename(&path, &target) {
            Ok(()) => {
                self.workspace.refresh_directories();
                let old_name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_else(|| path.display().to_string());
                let new_name = target
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_else(|| value.clone());
                self.record_operation(
                    format!("rename {old_name} -> {new_name}"),
                    Some(UndoAction::Rename {
                        pairs: vec![(path.clone(), target.clone())],
                    }),
                );
                self.set_status(format!("Renamed to {}", target.display()));
            }
            Err(err) => self.set_error(format!("rename failed: {err}")),
        }
    }

    pub(super) fn preview_cursor_entry(&mut self, pid: PanelId) {
        const PREVIEW_LIMIT: u64 = 256 * 1024;
        let Some((path, is_dir, column)) = self.workspace.panel(pid).and_then(|panel| match &panel
            .content
        {
            PanelContent::Directory(dir) => {
                let entry = dir.cursor_entry()?;
                Some((
                    entry.path.clone(),
                    entry.is_dir,
                    self.workspace.panel_column(pid),
                ))
            }
            _ => None,
        }) else {
            return;
        };
        if is_dir {
            self.set_status(format!("Directory: {}", path.display()));
            return;
        }
        let file = match std::fs::File::open(&path) {
            Ok(file) => file,
            Err(err) => {
                self.set_error(format!("preview {}: {err}", path.display()));
                return;
            }
        };
        let mut bytes = Vec::new();
        let mut reader = file.take(PREVIEW_LIMIT + 1);
        if let Err(err) = reader.read_to_end(&mut bytes) {
            self.set_error(format!("preview {}: {err}", path.display()));
            return;
        }
        let truncated = bytes.len() as u64 > PREVIEW_LIMIT;
        if truncated {
            bytes.truncate(PREVIEW_LIMIT as usize);
            for _ in 0..4 {
                if std::str::from_utf8(&bytes).is_ok() {
                    break;
                }
                bytes.pop();
            }
        }
        let mut text = match String::from_utf8(bytes) {
            Ok(text) => text,
            Err(_) => {
                self.set_status(format!(
                    "Preview unavailable (binary file): {}",
                    path.display()
                ));
                return;
            }
        };
        if truncated {
            text.push_str("\n… (truncated)");
        }
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_else(|| path.display().to_string());
        self.workspace
            .add_output_panel(column, format!("Preview {name}"), text);
        self.set_status(format!("Previewing {}", path.display()));
    }

    pub(super) fn toggle_panel_state_action(
        &mut self,
        pid: PanelId,
        maximize: bool,
    ) -> Result<(), String> {
        let state = if maximize {
            self.workspace.toggle_panel_maximized(pid)
        } else {
            self.workspace.toggle_panel_collapsed(pid)
        };
        let Some(state) = state else {
            return Err("panel no longer exists".into());
        };
        self.workspace.focus_panel = Some(pid);
        if let Some(column) = self.workspace.panel_column(pid) {
            self.workspace.active_column = Some(column);
        }
        self.workspace.focus_command = None;
        self.repl_completion = None;
        let title = self
            .workspace
            .panel(pid)
            .map(|panel| panel.title())
            .unwrap_or_default();
        let detail = match state {
            PanelState::Normal => "Normal".to_string(),
            PanelState::Collapsed => "Collapsed (title bar only)".to_string(),
            PanelState::Maximized => match self
                .workspace
                .panel_maximize_scope(pid)
                .unwrap_or(MaximizeScope::Column)
            {
                MaximizeScope::Column => "Maximized (column)".to_string(),
                MaximizeScope::Window => "Maximized (window)".to_string(),
            },
        };
        self.set_status(format!("Panel '{title}': {detail}"));
        Ok(())
    }

    pub(super) fn cycle_focus_panel(&mut self, reverse: bool) {
        let ids: Vec<PanelId> = self.workspace.visible_panel_ids();
        if ids.is_empty() {
            return;
        }
        let current = self
            .workspace
            .focus_panel
            .and_then(|id| ids.iter().position(|panel| *panel == id));
        let next = match (current, reverse) {
            (Some(index), false) => (index + 1) % ids.len(),
            (Some(index), true) => (index + ids.len() - 1) % ids.len(),
            (None, false) => 0,
            (None, true) => ids.len() - 1,
        };
        let id = ids[next];
        self.workspace.focus_panel = Some(id);
        self.workspace.focus_command = None;
        self.repl_completion = None;
        if let Some(column) = self.workspace.panel_column(id) {
            self.workspace.active_column = Some(column);
        }
    }

    pub(super) fn open_directory_cursor(&mut self, pid: PanelId) -> Result<(), String> {
        let target = self
            .workspace
            .panel(pid)
            .and_then(|panel| panel.content.file_view())
            .and_then(|view| view.open_target())
            .ok_or_else(|| "no item selected".to_string())?;
        self.open_file_view_target(pid, target)
    }

    /// Activate the cursor item of a Directory / Search / File Set panel via
    /// the shared [`FileView`] contract.
    pub(super) fn activate_file_view(&mut self, pid: PanelId) -> Result<(), String> {
        let Some(target) = self
            .workspace
            .panel(pid)
            .and_then(|panel| panel.content.file_view())
            .and_then(|view| view.open_target())
        else {
            return Ok(());
        };
        self.open_file_view_target(pid, target)
    }

    pub(super) fn open_file_view_target(
        &mut self,
        pid: PanelId,
        target: FileViewOpenTarget,
    ) -> Result<(), String> {
        let column = self.workspace.panel_column(pid);
        self.open_path_at(&target.path, column, Some(pid), target.location())
    }

    pub(super) fn open_path(
        &mut self,
        path: &Path,
        column: Option<ColumnId>,
        context_panel: Option<PanelId>,
    ) -> Result<(), String> {
        self.open_path_at(path, column, context_panel, None)
    }

    pub(super) fn open_path_at(
        &mut self,
        path: &Path,
        column: Option<ColumnId>,
        context_panel: Option<PanelId>,
        location: Option<OpenLocation>,
    ) -> Result<(), String> {
        if path.is_dir() {
            if let Some(pid) = context_panel
                && let Some(panel) = self.workspace.panel_mut(pid)
                && let PanelContent::Directory(dir) = &mut panel.content
            {
                dir.set_path(path);
                self.workspace.focus_panel = Some(pid);
                self.workspace.note_directory_visit(path);
                self.set_status(format!("Directory: {}", path.display()));
                return Ok(());
            }
            let target = column.or_else(|| self.workspace.default_target_column(None));
            self.workspace
                .add_directory_panel(target, path.to_path_buf());
            self.set_status(format!("Directory: {}", path.display()));
            return Ok(());
        }
        if path.is_file() {
            let target = column
                .or_else(|| context_panel.and_then(|pid| self.workspace.panel_column(pid)))
                .or_else(|| self.workspace.default_target_column(None));
            let id = self
                .workspace
                .add_editor_panel(target, path.to_path_buf())?;
            if let Some((line, column, match_len)) = location
                && let Some(panel) = self.workspace.panel_mut(id)
                && let PanelContent::Editor(editor) = &mut panel.content
            {
                editor.goto_line_column(line, column, match_len);
                self.workspace.focus_panel = Some(id);
                self.set_status(format!("Opened {}:{}:{}", path.display(), line, column));
                return Ok(());
            }
            self.workspace.focus_panel = Some(id);
            self.set_status(format!("Opened {}", path.display()));
            return Ok(());
        }
        Err(format!("not found: {}", path.display()))
    }

    pub(super) fn request_close_panel(&mut self, pid: PanelId) {
        let dirty = self
            .workspace
            .panel(pid)
            .map(|p| match &p.content {
                PanelContent::Editor(ed) => ed.is_dirty(),
                _ => false,
            })
            .unwrap_or(false);
        let title = self
            .workspace
            .panel(pid)
            .map(|p| p.title())
            .unwrap_or_else(|| "panel".into());
        if dirty {
            self.modal = Some(Modal::Confirm {
                title: "Unsaved changes".into(),
                message: format!("Discard unsaved changes in \"{title}\"?"),
                purpose: ConfirmPurpose::ClosePanel { panel: pid },
                allow_skip: false,
            });
        } else {
            self.workspace.remove_panel(pid);
        }
    }

    pub(super) fn request_close_column(
        &mut self,
        col: ColumnId,
        _context: &InvocationContext,
    ) -> Result<(), String> {
        if self.workspace.columns.len() <= 1 {
            return Err("cannot close the last column".into());
        }
        if self.workspace.column(col).is_none() {
            return Err("column no longer exists".into());
        }
        let dirty = self
            .workspace
            .column(col)
            .map(|c| {
                c.panels.iter().any(|p| match &p.content {
                    PanelContent::Editor(ed) => ed.is_dirty(),
                    _ => false,
                })
            })
            .unwrap_or(false);
        if dirty {
            self.modal = Some(Modal::Confirm {
                title: "Unsaved changes".into(),
                message: "This column contains an editor with unsaved changes. Close it anyway?"
                    .into(),
                purpose: ConfirmPurpose::CloseColumn { column: col },
                allow_skip: false,
            });
        } else {
            self.workspace.remove_column(col);
        }
        Ok(())
    }
}
