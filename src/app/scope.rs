use super::*;

impl EngawaApp {
    pub(super) fn panel_state_target(
        &self,
        context: &InvocationContext,
    ) -> Result<PanelId, String> {
        if let Some(pid) = Self::context_panel_id(context) {
            return match self.workspace.panel(pid) {
                Some(_) => Ok(pid),
                None => Err("context panel no longer exists".into()),
            };
        }
        if matches!(context, InvocationContext::Global)
            && let Some(pid) = self.workspace.focus_panel
            && self.workspace.panel(pid).is_some()
        {
            return Ok(pid);
        }
        Err("command requires a focused panel".into())
    }

    pub(super) fn target_column_for_context(
        &self,
        context: &InvocationContext,
    ) -> Option<ColumnId> {
        match context {
            InvocationContext::Global => self.workspace.default_target_column(None),
            InvocationContext::Column { column }
            | InvocationContext::Panel { column, .. }
            | InvocationContext::Repl { column, .. } => Some(ColumnId(*column))
                .filter(|id| self.workspace.column(*id).is_some())
                .or_else(|| self.workspace.default_target_column(None)),
        }
    }

    pub(super) fn context_panel_id(context: &InvocationContext) -> Option<PanelId> {
        match context {
            InvocationContext::Panel { panel, .. } | InvocationContext::Repl { panel, .. } => {
                Some(PanelId(*panel))
            }
            _ => None,
        }
    }

    pub(super) fn directory_context_panel(
        &self,
        context: &InvocationContext,
    ) -> Result<PanelId, String> {
        if let Some(pid) = Self::context_panel_id(context) {
            match self.workspace.panel(pid) {
                Some(crate::workspace::Panel {
                    content: PanelContent::Directory(_),
                    ..
                }) => return Ok(pid),
                Some(_) => return Err("command requires a directory panel context".into()),
                None => return Err("context panel no longer exists".into()),
            }
        }
        if matches!(context, InvocationContext::Global) {
            if let Some(pid) = self.workspace.focus_panel
                && matches!(
                    self.workspace.panel(pid),
                    Some(crate::workspace::Panel {
                        content: PanelContent::Directory(_),
                        ..
                    })
                )
            {
                return Ok(pid);
            }
            if let Some(panel) = self
                .workspace
                .columns
                .iter()
                .flat_map(|c| c.panels.iter())
                .find(|p| matches!(p.content, PanelContent::Directory(_)))
            {
                return Ok(panel.id);
            }
        }
        Err("command requires a directory panel context".into())
    }

    pub(super) fn fileset_context_panel(
        &self,
        context: &InvocationContext,
    ) -> Result<PanelId, String> {
        if let Some(pid) = Self::context_panel_id(context) {
            return match self.workspace.panel(pid) {
                Some(crate::workspace::Panel {
                    content: PanelContent::FileSet(_),
                    ..
                }) => Ok(pid),
                Some(_) => Err("command requires a file set panel context".into()),
                None => Err("context panel no longer exists".into()),
            };
        }
        if matches!(context, InvocationContext::Global)
            && let Some(pid) = self.workspace.focus_panel
            && matches!(
                self.workspace.panel(pid),
                Some(crate::workspace::Panel {
                    content: PanelContent::FileSet(_),
                    ..
                })
            )
        {
            return Ok(pid);
        }
        Err("command requires a file set panel context".into())
    }

    pub(super) fn fileset_panel_for_action(&self, context: &InvocationContext) -> Option<PanelId> {
        if let Some(pid) = Self::context_panel_id(context) {
            return self
                .workspace
                .panel(pid)
                .is_some_and(|panel| matches!(panel.content, PanelContent::FileSet(_)))
                .then_some(pid);
        }
        if matches!(context, InvocationContext::Global) {
            return self.workspace.focus_panel.filter(|pid| {
                self.workspace
                    .panel(*pid)
                    .is_some_and(|panel| matches!(panel.content, PanelContent::FileSet(_)))
            });
        }
        None
    }

    pub(super) fn panel_is_file_view(&self, pid: PanelId) -> bool {
        self.workspace
            .panel(pid)
            .is_some_and(|panel| panel.content.is_file_view())
    }

    pub(super) fn file_scope_panel_for_context(
        &self,
        context: &InvocationContext,
    ) -> Result<PanelId, String> {
        if let Some(pid) = Self::context_panel_id(context) {
            let Some(panel) = self.workspace.panel(pid) else {
                return Err("context panel no longer exists".into());
            };
            return if panel.content.is_file_view() {
                Ok(pid)
            } else {
                Err("command requires a directory, file set, or search panel".into())
            };
        }
        if matches!(context, InvocationContext::Global) {
            if let Some(pid) = self.workspace.focus_panel
                && self.panel_is_file_view(pid)
            {
                return Ok(pid);
            }
            if let Some(panel) = self
                .workspace
                .columns
                .iter()
                .flat_map(|column| column.panels.iter())
                .find(|panel| matches!(panel.content, PanelContent::Directory(_)))
            {
                return Ok(panel.id);
            }
        }
        Err("command requires a directory, file set, or search panel".into())
    }

    /// Resolve the unified file-operation scope for one panel:
    /// explicit selection first, otherwise the cursor item. Never silently
    /// falls back to every File Set path or every visible search result.
    pub(super) fn resolve_file_scope_for_panel(&self, pid: PanelId) -> Result<FileScope, String> {
        let Some(panel) = self.workspace.panel(pid) else {
            return Err("panel no longer exists".into());
        };
        let Some(view) = panel.content.file_view() else {
            return Err("command requires a directory, file set, or search panel".into());
        };
        let source = match view.kind() {
            FileViewKind::Directory => FileScopeSource::Directory,
            FileViewKind::Search => FileScopeSource::Search,
            FileViewKind::FileSet => FileScopeSource::FileSet,
        };
        let selection = view.selection();
        if selection.explicit && selection.paths.is_empty() && view.kind() == FileViewKind::Search {
            return Err(format!(
                "{} selected item(s) are hidden by the current filter; clear the filter to operate on them",
                selection.hidden_selected.len()
            ));
        }
        let paths = if selection.paths.is_empty() {
            view.cursor_path().into_iter().collect()
        } else {
            selection.paths
        };
        if paths.is_empty() {
            return Err(match source {
                FileScopeSource::Directory => "directory has no entries",
                FileScopeSource::FileSet => "file set is empty",
                FileScopeSource::Search => "no search result selected",
            }
            .into());
        }
        Ok(FileScope {
            panel: pid,
            source,
            kind: if selection.explicit {
                FileScopeKind::Selection
            } else {
                FileScopeKind::Cursor
            },
            paths,
            hidden_selected: selection.hidden_selected,
        })
    }

    pub(super) fn resolve_file_scope(
        &self,
        context: &InvocationContext,
    ) -> Result<FileScope, String> {
        let pid = self.file_scope_panel_for_context(context)?;
        self.resolve_file_scope_for_panel(pid)
    }

    pub(super) fn whole_fileset_scope(&self, pid: PanelId) -> FileScope {
        FileScope {
            panel: pid,
            source: FileScopeSource::FileSet,
            kind: FileScopeKind::WholeFileSet,
            paths: self.fileset_paths(pid),
            hidden_selected: Vec::new(),
        }
    }

    pub(super) fn scope_base_dir(&self, scope: &FileScope) -> PathBuf {
        match scope.source {
            FileScopeSource::Directory => self
                .workspace
                .panel(scope.panel)
                .and_then(|panel| match &panel.content {
                    PanelContent::Directory(dir) => Some(dir.path.clone()),
                    _ => None,
                })
                .unwrap_or_else(|| PathBuf::from(".")),
            FileScopeSource::FileSet => scope
                .paths
                .first()
                .and_then(|path| path.parent().map(Path::to_path_buf))
                .unwrap_or_else(|| PathBuf::from(".")),
            FileScopeSource::Search => self
                .workspace
                .panel(scope.panel)
                .and_then(|panel| match &panel.content {
                    PanelContent::Search(search) => Some(search.root.clone()),
                    _ => None,
                })
                .unwrap_or_else(|| PathBuf::from(".")),
        }
    }

    pub(super) fn fileset_paths(&self, pid: PanelId) -> Vec<PathBuf> {
        self.workspace
            .panel(pid)
            .and_then(|panel| match &panel.content {
                PanelContent::FileSet(file_set) => Some(file_set.paths.clone()),
                _ => None,
            })
            .unwrap_or_default()
    }

    pub(super) fn add_paths_to_file_set(
        &mut self,
        pid: PanelId,
        paths: Vec<PathBuf>,
    ) -> Result<usize, String> {
        let Some(panel) = self.workspace.panel_mut(pid) else {
            return Err("file set panel no longer exists".into());
        };
        let PanelContent::FileSet(file_set) = &mut panel.content else {
            return Err("not a file set panel".into());
        };
        Ok(file_set.add_paths(paths))
    }

    pub(super) fn create_file_set_from_paths(
        &mut self,
        context: &InvocationContext,
        paths: Vec<PathBuf>,
    ) -> PanelId {
        let target = self.target_column_for_context(context);
        let id = self.workspace.add_file_set_panel(target, paths);
        self.workspace.focus_panel = Some(id);
        self.workspace.focus_command = None;
        self.repl_completion = None;
        id
    }

    pub(super) fn fileset_base_dir(&self, pid: PanelId) -> PathBuf {
        self.fileset_paths(pid)
            .into_iter()
            .next()
            .and_then(|path| path.parent().map(Path::to_path_buf))
            .or_else(|| {
                self.workspace
                    .panel_column(pid)
                    .and_then(|column| self.workspace.column(column))
                    .and_then(|column| {
                        column.panels.iter().find_map(|panel| match &panel.content {
                            PanelContent::Directory(dir) => Some(dir.path.clone()),
                            _ => None,
                        })
                    })
            })
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_else(|| PathBuf::from("."))
    }

    pub(super) fn open_add_fileset_prompt(&mut self, pid: PanelId) -> Result<(), String> {
        let base_dir = self.fileset_base_dir(pid);
        self.open_prompt(
            "Add path(s) or .fset file (; separated):",
            "",
            PromptPurpose::AddToFileSet {
                panel: pid,
                base_dir,
            },
        );
        Ok(())
    }

    pub(super) fn open_export_fileset_prompt(&mut self, pid: PanelId) -> Result<(), String> {
        let base_dir = self.fileset_base_dir(pid);
        let scope = self.whole_fileset_scope(pid);
        self.open_prompt(
            &format!("Export {} to:", scope.describe()),
            "files.fset",
            PromptPurpose::ExportFileSet {
                panel: pid,
                base_dir,
            },
        );
        Ok(())
    }

    pub(super) fn open_batch_rename_prompt(&mut self, scope: &FileScope) {
        let title = format!(
            "Batch rename {} — {{n}} index, {{name}}, {{ext}}, {{old}}:",
            scope.describe()
        );
        self.open_prompt(
            &title,
            "{name}_{n}{ext}",
            PromptPurpose::BatchRename {
                paths: scope.paths.clone(),
            },
        );
    }

    pub(super) fn open_rename_prompt_for_scope(&mut self, scope: &FileScope) {
        if scope.paths.len() > 1 {
            self.open_batch_rename_prompt(scope);
            return;
        }
        let Some(path) = scope.paths.first().cloned() else {
            return;
        };
        let initial = path
            .file_name()
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_default();
        self.open_prompt(
            &format!("Rename {}:", scope.describe()),
            &initial,
            PromptPurpose::Rename { path },
        );
    }

    pub(super) fn paths_for_selection_context(
        &self,
        context: &InvocationContext,
    ) -> Result<Vec<PathBuf>, String> {
        let pid = Self::context_panel_id(context)
            .or(self.workspace.focus_panel)
            .ok_or_else(|| "no active panel".to_string())?;
        self.resolve_file_scope_for_panel(pid)
            .map(|scope| scope.paths)
            .map_err(|_| "selected paths require a directory, file set, or search panel".into())
    }

    pub(super) fn selection_panel_id(
        &self,
        context: &InvocationContext,
    ) -> Result<PanelId, String> {
        let pid = Self::context_panel_id(context)
            .or(if matches!(context, InvocationContext::Global) {
                self.workspace.focus_panel
            } else {
                None
            })
            .ok_or_else(|| "no active directory, file set, or search panel".to_string())?;
        let Some(panel) = self.workspace.panel(pid) else {
            return Err("panel no longer exists".into());
        };
        if panel.content.is_file_view() {
            Ok(pid)
        } else {
            Err("selection requires a directory, file set, or search panel".into())
        }
    }

    pub(super) fn file_view_mut_for_selection(
        &mut self,
        context: &InvocationContext,
    ) -> Result<&mut dyn FileView, String> {
        let pid = self.selection_panel_id(context)?;
        self.workspace
            .panel_mut(pid)
            .and_then(|panel| panel.content.file_view_mut())
            .ok_or_else(|| "selection requires a directory, file set, or search panel".into())
    }

    pub(super) fn apply_selection_all(
        &mut self,
        context: &InvocationContext,
    ) -> Result<usize, String> {
        Ok(self.file_view_mut_for_selection(context)?.select_all())
    }

    pub(super) fn apply_selection_invert(
        &mut self,
        context: &InvocationContext,
    ) -> Result<usize, String> {
        Ok(self
            .file_view_mut_for_selection(context)?
            .invert_selection())
    }

    pub(super) fn apply_select_pattern(
        &mut self,
        panel: PanelId,
        pattern: &str,
        regex: bool,
    ) -> Result<usize, String> {
        let Some(view) = self
            .workspace
            .panel_mut(panel)
            .and_then(|panel| panel.content.file_view_mut())
        else {
            return Err("panel no longer exists".into());
        };
        view.select_matching(pattern, regex)
    }

    pub(super) fn find_other_fileset_paths(&self, current: PanelId) -> Option<Vec<PathBuf>> {
        let mut empty_fallback = None;
        for column in &self.workspace.columns {
            for panel in &column.panels {
                if panel.id == current {
                    continue;
                }
                if let PanelContent::FileSet(file_set) = &panel.content {
                    if !file_set.paths.is_empty() {
                        return Some(file_set.paths.clone());
                    }
                    if empty_fallback.is_none() {
                        empty_fallback = Some(Vec::new());
                    }
                }
            }
        }
        empty_fallback
    }

    pub(super) fn apply_fileset_op(
        &mut self,
        panel: PanelId,
        op: FileSetOp,
        other: &[PathBuf],
    ) -> Result<String, String> {
        let Some(panel) = self.workspace.panel_mut(panel) else {
            return Err("file set panel no longer exists".into());
        };
        let PanelContent::FileSet(file_set) = &mut panel.content else {
            return Err("command requires a file set panel".into());
        };
        let before = file_set.len();
        let message = match op {
            FileSetOp::Union => {
                let added = file_set.union_paths(other);
                format!(
                    "Union entire File Set ({before} -> {} file(s)): added {added} path(s)",
                    file_set.len()
                )
            }
            FileSetOp::Intersect => {
                file_set.intersect_paths(other);
                format!(
                    "Intersect entire File Set ({before} file(s)): kept {}",
                    file_set.len()
                )
            }
            FileSetOp::Exclude => {
                let removed = file_set.exclude_paths(other);
                format!(
                    "Exclude from entire File Set ({before} file(s)): removed {removed}, {} left",
                    file_set.len()
                )
            }
        };
        Ok(message)
    }

    pub(super) fn start_fileset_op(
        &mut self,
        context: &InvocationContext,
        op: FileSetOp,
    ) -> Result<(), String> {
        let pid = self.fileset_context_panel(context)?;
        if let Some(other) = self.find_other_fileset_paths(pid) {
            let message = self.apply_fileset_op(pid, op, &other)?;
            self.set_status(message);
            return Ok(());
        }
        let base_dir = self.fileset_base_dir(pid);
        let scope_label = self.whole_fileset_scope(pid).describe();
        let title = match op {
            FileSetOp::Union => {
                format!("Union {scope_label} with path(s) or .fset file:")
            }
            FileSetOp::Intersect => {
                format!("Intersect {scope_label} with path(s) or .fset file:")
            }
            FileSetOp::Exclude => format!("Exclude path(s) or .fset file from {scope_label}:"),
        };
        self.open_prompt(
            &title,
            "",
            PromptPurpose::FileSetCombine {
                panel: pid,
                op,
                base_dir,
            },
        );
        Ok(())
    }

    pub(super) fn load_fileset_operand_paths(
        &self,
        value: &str,
        base_dir: &Path,
    ) -> Result<Vec<PathBuf>, String> {
        let entries: Vec<&str> = value
            .split(';')
            .map(str::trim)
            .filter(|entry| !entry.is_empty())
            .collect();
        if entries.is_empty() {
            return Err("no paths given".into());
        }
        let mut paths = Vec::new();
        for entry in entries {
            let candidate = resolve_path(entry, Some(base_dir));
            let is_fset = candidate
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("fset"));
            if is_fset && candidate.is_file() {
                let content = std::fs::read_to_string(&candidate)
                    .map_err(|err| format!("read {}: {err}", candidate.display()))?;
                let list_base = candidate.parent().unwrap_or(base_dir);
                for line in content.lines() {
                    let line = line.trim();
                    if line.is_empty() || line.starts_with('#') {
                        continue;
                    }
                    paths.push(resolve_path(line, Some(list_base)));
                }
            } else {
                paths.push(candidate);
            }
        }
        Ok(paths)
    }

    pub(super) fn tasks_context_panel(
        &self,
        context: &InvocationContext,
    ) -> Result<PanelId, String> {
        if let Some(pid) = Self::context_panel_id(context) {
            return match self.workspace.panel(pid) {
                Some(crate::workspace::Panel {
                    content: PanelContent::Tasks(_),
                    ..
                }) => Ok(pid),
                Some(_) => Err("command requires a tasks panel context".into()),
                None => Err("context panel no longer exists".into()),
            };
        }
        if matches!(context, InvocationContext::Global)
            && let Some(pid) = self.workspace.focus_panel
            && matches!(
                self.workspace.panel(pid),
                Some(crate::workspace::Panel {
                    content: PanelContent::Tasks(_),
                    ..
                })
            )
        {
            return Ok(pid);
        }
        Err("command requires a tasks panel context".into())
    }

    pub(super) fn find_in_editor(&mut self, panel: PanelId, needle: &str) -> Result<usize, String> {
        let Some(panel_ref) = self.workspace.panel_mut(panel) else {
            return Err("editor panel no longer exists".into());
        };
        let PanelContent::Editor(editor) = &mut panel_ref.content else {
            return Err("find requires an editor panel".into());
        };
        let text = editor.buffer.text().to_string();
        let hay: Vec<char> = text
            .chars()
            .map(|ch| ch.to_lowercase().next().unwrap_or(ch))
            .collect();
        let needle_chars: Vec<char> = needle
            .chars()
            .map(|ch| ch.to_lowercase().next().unwrap_or(ch))
            .collect();
        if needle_chars.is_empty() {
            return Err("search text cannot be empty".into());
        }
        if needle_chars.len() > hay.len() {
            return Err(format!("not found: {needle}"));
        }
        let cursor = editor.buffer.cursor().min(hay.len());
        let find_from = |start: usize| -> Option<usize> {
            let last = hay.len().saturating_sub(needle_chars.len());
            (start..=last).find(|&index| hay[index..index + needle_chars.len()] == needle_chars[..])
        };
        let position = find_from(cursor).or_else(|| if cursor > 0 { find_from(0) } else { None });
        let Some(position) = position else {
            return Err(format!("not found: {needle}"));
        };
        editor
            .buffer
            .reveal_range(position, position + needle_chars.len());
        let line = text.chars().take(position).filter(|ch| *ch == '\n').count() + 1;
        Ok(line)
    }

    pub(super) fn editor_context_panel(
        &self,
        context: &InvocationContext,
    ) -> Result<PanelId, String> {
        if let Some(pid) = Self::context_panel_id(context) {
            match self.workspace.panel(pid) {
                Some(crate::workspace::Panel {
                    content: PanelContent::Editor(_),
                    ..
                }) => return Ok(pid),
                Some(_) => return Err("command requires an editor panel context".into()),
                None => return Err("context panel no longer exists".into()),
            }
        }
        if matches!(context, InvocationContext::Global)
            && let Some(pid) = self.workspace.focus_panel
            && matches!(
                self.workspace.panel(pid),
                Some(crate::workspace::Panel {
                    content: PanelContent::Editor(_),
                    ..
                })
            )
        {
            return Ok(pid);
        }
        Err("command requires an editor panel context".into())
    }

    pub(super) fn editor_base_dir(&self, pid: PanelId) -> PathBuf {
        if let Some(column_id) = self.workspace.panel_column(pid)
            && let Some(column) = self.workspace.column(column_id)
        {
            for panel in &column.panels {
                if let PanelContent::Directory(dir) = &panel.content {
                    return dir.path.clone();
                }
            }
        }
        self.workspace
            .first_directory_path()
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_else(|| PathBuf::from("."))
    }

    pub(super) fn save_editor_panel(&mut self, pid: PanelId) -> Result<(), String> {
        let result = if let Some(panel) = self.workspace.panel_mut(pid)
            && let PanelContent::Editor(ed) = &mut panel.content
        {
            if ed.path.is_some() {
                let label = ed
                    .path
                    .as_ref()
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|| ed.file_name());
                ed.save().map(|_| Some(label))
            } else {
                Ok(None)
            }
        } else {
            Err("not an editor panel".into())
        };
        match result {
            Ok(Some(label)) => {
                self.set_status(format!("Saved {label}"));
                Ok(())
            }
            Ok(None) => {
                let base_dir = self.editor_base_dir(pid);
                self.open_prompt(
                    "Save untitled buffer as:",
                    "untitled.txt",
                    PromptPurpose::SaveEditorAs {
                        panel: pid,
                        base_dir,
                    },
                );
                Ok(())
            }
            Err(err) => {
                self.set_error(err.clone());
                Err(err)
            }
        }
    }

    pub(super) fn open_terminal_panel(
        &mut self,
        command: String,
        title: Option<String>,
        cwd: Option<String>,
        context: &InvocationContext,
    ) -> Result<(), String> {
        let command = command.trim().to_string();
        if command.is_empty() {
            return Err("terminal command is empty".into());
        }
        let target = self
            .target_column_for_context(context)
            .ok_or_else(|| "no target column".to_string())?;
        let cwd = if let Some(cwd) = cwd {
            let path = PathBuf::from(cwd);
            if !path.is_dir() {
                return Err(format!(
                    "terminal cwd is not a directory: {}",
                    path.display()
                ));
            }
            path
        } else {
            match context {
                InvocationContext::Panel {
                    path: Some(path), ..
                } => {
                    let path = PathBuf::from(path);
                    if path.is_dir() {
                        path
                    } else {
                        path.parent().map(Path::to_path_buf).unwrap_or_else(|| {
                            std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
                        })
                    }
                }
                _ => std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
            }
        };
        let id = self
            .workspace
            .add_terminal_panel_titled(
                Some(target),
                Some(command.clone()),
                title.clone(),
                Some(cwd),
                self.repaint.clone(),
            )
            .map_err(|err| format!("open terminal: {err}"))?;
        self.workspace.focus_panel = Some(id);
        self.workspace.active_column = Some(target);
        self.workspace.focus_command = None;
        self.repl_completion = None;
        self.set_status(format!("Opened terminal ({command})"));
        Ok(())
    }
}
