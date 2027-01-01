use super::*;

impl EngawaApp {
    pub(super) fn action_requires_closed_wdired(name: &str) -> bool {
        matches!(
            name,
            "ls" | "up"
                | "open"
                | "cp"
                | "mv"
                | "rm"
                | "ren"
                | "bren"
                | "mkdir"
                | "touch"
                | "hidden"
                | "sort"
                | "dirfirst"
                | "view"
                | "filter"
                | "all"
                | "invert"
                | "select"
                | "select-regex"
                | "collect"
                | "union"
                | "intersect"
                | "exclude"
                | "clear"
                | "paste"
        )
    }

    #[cfg(test)]
    pub(super) fn execute_action(
        &mut self,
        name: &str,
        context: &InvocationContext,
    ) -> Result<(), String> {
        self.dispatch_action(ActionRequest::new(
            name.to_string(),
            context.clone(),
            ActionSource::Internal,
        ))
    }

    /// Unified action entry point used by command bars, shortcuts, mouse,
    /// Scheme, IPC and headless automation.
    pub(super) fn dispatch_action(&mut self, request: ActionRequest) -> Result<(), String> {
        self.last_action = Some(request.clone());
        if Self::action_requires_closed_wdired(&request.name)
            && let Some(pid) = Self::context_panel_id(&request.context)
            && self
                .workspace
                .panel(pid)
                .is_some_and(|panel| match &panel.content {
                    PanelContent::Directory(dir) => dir.is_editing(),
                    _ => false,
                })
        {
            return Err("commit or cancel WDired edit first".into());
        }
        self.execute_action_inner(&request.name, &request.context)
    }

    pub(super) fn command_availability(
        &self,
        name: &str,
        context: &InvocationContext,
    ) -> CommandAvailability {
        if !is_command_name(name) {
            return CommandAvailability::Unavailable(format!("invalid command name: {name}"));
        }
        if !self.defined.contains(name) {
            return CommandAvailability::Unavailable(format!("undefined command: {name}"));
        }
        let static_availability = check_context_availability(name, context);
        if !static_availability.is_available() {
            return static_availability;
        }
        if Self::action_requires_closed_wdired(name)
            && let Some(pid) = Self::context_panel_id(context)
            && self
                .workspace
                .panel(pid)
                .is_some_and(|panel| match &panel.content {
                    PanelContent::Directory(dir) => dir.is_editing(),
                    _ => false,
                })
        {
            return CommandAvailability::Unavailable("commit or cancel WDired edit first".into());
        }
        match name {
            "cmp" => match self.resolve_file_scope(context) {
                Ok(scope) if scope.paths.len() == 2 => CommandAvailability::Available,
                Ok(scope) => CommandAvailability::Unavailable(format!(
                    "requires exactly 2 selected items ({})",
                    scope.describe()
                )),
                Err(err) => CommandAvailability::Unavailable(err),
            },
            "next" | "prev" | "mode" | "diff" | "left" | "right" | "sync" => {
                match self.compare_panel_for_action(context) {
                    Ok(pid) => {
                        if matches!(name, "next" | "prev")
                            && let Some(panel) = self.workspace.panel(pid)
                            && let PanelContent::Compare(compare) = &panel.content
                            && !compare.loading
                            && compare.entries.iter().all(|entry| entry.status.equal())
                        {
                            CommandAvailability::Unavailable("no differences".into())
                        } else {
                            CommandAvailability::Available
                        }
                    }
                    Err(err) => CommandAvailability::Unavailable(err),
                }
            }
            "paste" => {
                if self.file_clipboard.is_none() {
                    CommandAvailability::Unavailable("file clipboard is empty".into())
                } else {
                    CommandAvailability::Available
                }
            }
            "rm" | "cp" | "mv" | "ren" | "bren" | "hash" | "sysopen" | "reveal" | "copypath"
            | "open" => match self.resolve_file_scope(context) {
                Ok(scope) if name == "reveal" && scope.paths.len() != 1 => {
                    CommandAvailability::Unavailable(format!(
                        "requires exactly 1 item ({})",
                        scope.describe()
                    ))
                }
                Ok(_) => CommandAvailability::Available,
                Err(err) => CommandAvailability::Unavailable(err),
            },
            _ => CommandAvailability::Available,
        }
    }

    pub(super) fn command_hint(&self, name: &str, context: &InvocationContext) -> String {
        let summary = command_summary(name).unwrap_or_else(|| {
            if self.defined.contains(name) {
                "user-defined / Scheme command"
            } else {
                "undefined command"
            }
        });
        match self.command_availability(name, context) {
            CommandAvailability::Available => format!("{name} — {summary}"),
            CommandAvailability::Unavailable(reason) => {
                format!("{name} — {summary} · unavailable: {reason}")
            }
        }
    }

    pub(super) fn shortcut_scopes(&self) -> Vec<KeyScope> {
        let mut scopes = Vec::new();
        if self.workspace.focus_command.is_none()
            && let Some(pid) = self.workspace.focus_panel
            && let Some(panel) = self.workspace.panel(pid)
        {
            if let Some(scope) = KeyScope::for_panel_kind(panel.kind_name()) {
                scopes.push(scope);
            }
            scopes.push(KeyScope::Column);
        }
        scopes.push(KeyScope::Global);
        scopes
    }

    pub(super) fn shortcut_context(&self) -> InvocationContext {
        if let Some(pid) = self.workspace.focus_panel
            && let Some(context) = self.workspace.context_for_panel(pid)
        {
            return context;
        }
        if let Some(target) = self.workspace.focus_command
            && let Some(context) = self.workspace.context_for_target(target)
        {
            return context;
        }
        InvocationContext::Global
    }

    pub(super) fn keymap_command_for_key(&self, key: KeyEvent) -> Option<String> {
        let chord = KeyChord::from_event(key);
        let scopes = self.shortcut_scopes();
        self.keymap.resolve(&scopes, chord).map(str::to_string)
    }

    pub fn bind_key(&mut self, scope: KeyScope, chord: &str, command: &str) -> Result<(), String> {
        let chord = KeyChord::parse(chord)?;
        if !is_command_name(command) {
            return Err(format!("invalid command name: {command}"));
        }
        self.keymap.bind(scope, chord, command.to_string());
        Ok(())
    }

    pub fn keymap(&self) -> &Keymap {
        &self.keymap
    }

    pub(super) fn execute_action_inner(
        &mut self,
        name: &str,
        context: &InvocationContext,
    ) -> Result<(), String> {
        match name {
            "ls" => {
                let pid = self.directory_context_panel(context)?;
                if let Some(panel) = self.workspace.panel_mut(pid)
                    && let PanelContent::Directory(dir) = &mut panel.content
                {
                    dir.refresh();
                }
                self.set_status("Directory refreshed");
            }
            "up" => {
                let pid = self.directory_context_panel(context)?;
                let moved = if let Some(panel) = self.workspace.panel_mut(pid)
                    && let PanelContent::Directory(dir) = &mut panel.content
                {
                    dir.go_parent()
                } else {
                    false
                };
                if moved {
                    let path = self
                        .workspace
                        .panel(pid)
                        .and_then(|p| match &p.content {
                            PanelContent::Directory(d) => Some(d.path.clone()),
                            _ => None,
                        });
                    if let Some(path) = path {
                        self.workspace.note_directory_visit(&path);
                        self.set_status(format!("Directory: {}", path.display()));
                    }
                }
            }
            "open" => {
                let scope = self.resolve_file_scope(context)?;
                if scope.paths.len() == 1 {
                    let path = scope.paths[0].clone();
                    if scope.source == FileScopeSource::Directory {
                        let cursor_matches = self
                            .workspace
                            .panel(scope.panel)
                            .and_then(|panel| match &panel.content {
                                PanelContent::Directory(dir) => dir.cursor_path(),
                                _ => None,
                            })
                            .is_some_and(|cursor| cursor == path);
                        if cursor_matches {
                            self.open_directory_cursor(scope.panel)?;
                            return Ok(());
                        }
                    }
                    let column = self.workspace.panel_column(scope.panel);
                    self.open_path(&path, column, Some(scope.panel))?;
                } else {
                    let column = self
                        .workspace
                        .panel_column(scope.panel)
                        .or(self.workspace.active_column)
                        .ok_or_else(|| "no target column".to_string())?;
                    self.open_paths_in_column(column, scope.paths.clone());
                    self.set_status(format!("Opened {} item(s) ({})", scope.paths.len(), scope.describe()));
                }
            }
            "cp" | "mv" => {
                let move_op = name == "mv";
                let scope = self.resolve_file_scope(context)?;
                let sources = scope.paths.clone();
                let base = self.scope_base_dir(&scope);
                let initial = self
                    .workspace
                    .other_directory_path(scope.panel)
                    .unwrap_or_else(|| base.clone());
                let initial = initial.display().to_string();
                let scope_label = scope.describe();
                let title = if move_op {
                    format!("Move {scope_label} to:")
                } else {
                    format!("Copy {scope_label} to:")
                };
                self.open_prompt(
                    &title,
                    &initial,
                    PromptPurpose::CopyTo {
                        sources,
                        move_op,
                        base_dir: base,
                        scope_label,
                    },
                );
            }
            "rm" => {
                let scope = self.resolve_file_scope(context)?;
                let scope_label = scope.describe();
                let plan = FileOperationPlan::delete(
                    scope.paths,
                    scope_label,
                    Some(scope.panel),
                )?;
                self.begin_operation_plan(plan);
            }
            "ren" => {
                let scope = self.resolve_file_scope(context)?;
                self.open_rename_prompt_for_scope(&scope);
            }
            "mkdir" => {
                let pid = self.directory_context_panel(context)?;
                let (column, dir_path) = self
                    .panel_location_info(pid)
                    .ok_or_else(|| "directory panel no longer exists".to_string())?;
                let dir_path = match self.workspace.panel(pid).map(|p| &p.content) {
                    Some(PanelContent::Directory(dir)) => dir.path.clone(),
                    _ => dir_path,
                };
                self.open_prompt(
                    "New directory name:",
                    "",
                    PromptPurpose::Mkdir {
                        column,
                        dir: dir_path,
                    },
                );
            }
            "touch" => {
                let pid = self.directory_context_panel(context)?;
                let (column, dir_path) = self
                    .panel_location_info(pid)
                    .ok_or_else(|| "directory panel no longer exists".to_string())?;
                let dir_path = match self.workspace.panel(pid).map(|p| &p.content) {
                    Some(PanelContent::Directory(dir)) => dir.path.clone(),
                    _ => dir_path,
                };
                self.open_prompt(
                    "New file name:",
                    "",
                    PromptPurpose::NewFile {
                        column,
                        dir: dir_path,
                    },
                );
            }
            "save" => {
                if let Some(pid) = Self::context_panel_id(context)
                    && self.workspace.panel(pid).is_some_and(|panel| {
                        matches!(&panel.content, PanelContent::Directory(dir) if dir.is_editing())
                    })
                {
                    self.commit_wdir_edit(pid)?;
                } else if let Some(fs_pid) = self.fileset_panel_for_action(context) {
                    self.open_export_fileset_prompt(fs_pid)?;
                } else {
                    let pid = self.editor_context_panel(context)?;
                    self.save_editor_panel(pid)?;
                }
            }
            "wdir" => {
                let pid = self.directory_context_panel(context)?;
                let editing = self
                    .workspace
                    .panel(pid)
                    .is_some_and(|panel| match &panel.content {
                        PanelContent::Directory(dir) => dir.is_editing(),
                        _ => false,
                    });
                if editing {
                    self.commit_wdir_edit(pid)?;
                } else {
                    let result = if let Some(panel) = self.workspace.panel_mut(pid)
                        && let PanelContent::Directory(dir) = &mut panel.content
                    {
                        dir.begin_wdir_edit()
                    } else {
                        Err("directory panel no longer exists".into())
                    };
                    result?;
                    self.workspace.focus_panel = Some(pid);
                    self.workspace.focus_command = None;
                    self.set_status("WDired: edit file names; Enter/Ctrl+S commit; Esc cancel");
                }
            }
            "add" => {
                let pid = self.fileset_context_panel(context)?;
                self.open_add_fileset_prompt(pid)?;
            }
            "export" => {
                if let Some(pid) = self.optional_compare_panel(context) {
                    let paths = match self.workspace.panel(pid).map(|panel| &panel.content) {
                        Some(PanelContent::Compare(compare)) => compare.difference_paths(),
                        _ => Vec::new(),
                    };
                    if paths.is_empty() {
                        return Err("no differences to export".into());
                    }
                    let count = paths.len();
                    self.create_file_set_from_paths(context, paths);
                    self.set_status(format!(
                        "Exported {count} difference path(s) to a new File Set"
                    ));
                } else {
                    let pid = self.fileset_context_panel(context)?;
                    self.open_export_fileset_prompt(pid)?;
                }
            }
            "undo" => {
                self.undo_last_operation()?;
            }
            "log" => {
                self.open_operation_log();
            }
            "props" => {
                let context_pid = Self::context_panel_id(context).or(if matches!(
                    context,
                    InvocationContext::Global
                ) {
                    self.workspace.focus_panel
                } else {
                    None
                });
                let existing_props = context_pid.filter(|pid| {
                    self.workspace
                        .panel(*pid)
                        .is_some_and(|panel| matches!(panel.content, PanelContent::Properties(_)))
                });
                if let Some(pid) = existing_props {
                    if let Some(panel) = self.workspace.panel_mut(pid)
                        && let PanelContent::Properties(properties) = &mut panel.content
                    {
                        properties.refresh();
                    }
                    let count = self
                        .workspace
                        .panel(pid)
                        .and_then(|panel| match &panel.content {
                            PanelContent::Properties(properties) => Some(properties.paths.len()),
                            _ => None,
                        })
                        .unwrap_or(0);
                    self.set_status(format!("Properties refreshed ({count} item(s))"));
                } else {
                    let source_pid = context_pid
                        .filter(|pid| self.panel_is_file_view(*pid))
                        .or_else(|| {
                            self.workspace
                                .columns
                                .iter()
                                .flat_map(|column| column.panels.iter())
                                .find(|panel| panel.content.is_file_view())
                                .map(|panel| panel.id)
                        })
                        .ok_or_else(|| {
                            "props requires a Directory, File Set, or Search panel".to_string()
                        })?;
                    let scope = self.resolve_file_scope_for_panel(source_pid)?;
                    let count = scope.paths.len();
                    let label = scope.describe();
                    let target = self.target_column_for_context(context);
                    let id = self.workspace.add_properties_panel(target, scope.paths);
                    if let Some(column) = self.workspace.panel_column(id) {
                        self.workspace.active_column = Some(column);
                    }
                    self.workspace.focus_panel = Some(id);
                    self.workspace.focus_command = None;
                    self.repl_completion = None;
                    self.set_status(format!("Properties: {count} item(s) ({label})"));
                }
            }
            "preview" => {
                let source = Self::context_panel_id(context)
                    .filter(|pid| self.panel_is_file_view(*pid))
                    .or_else(|| {
                        self.workspace
                            .focus_panel
                            .filter(|pid| self.panel_is_file_view(*pid))
                    });
                let source_path = source.and_then(|pid| self.workspace.cursor_path_for_panel(pid));
                let id = if let Some(pid) = self.workspace.preview_panel() {
                    if let Some(panel) = self.workspace.panel_mut(pid)
                        && let PanelContent::Preview(preview) = &mut panel.content
                    {
                        if source.is_some() {
                            preview.mode = crate::panels::PreviewMode::Follow;
                            preview.follow_source = source;
                            if let Some(path) = source_path {
                                preview.update_path(Some(path));
                            }
                        } else if matches!(preview.mode, crate::panels::PreviewMode::Follow) {
                            preview.update_path(source_path);
                        }
                    }
                    if let Some(column) = self.workspace.panel_column(pid) {
                        self.workspace.active_column = Some(column);
                    }
                    self.workspace.focus_panel = Some(pid);
                    self.workspace.focus_command = None;
                    pid
                } else {
                    let target = self.target_column_for_context(context);
                    self.workspace.add_preview_panel(target, source)
                };
                self.workspace.sync_preview_panels();
                let label = self
                    .workspace
                    .panel(id)
                    .map(|panel| panel.title())
                    .unwrap_or_else(|| "Preview".into());
                self.set_status(format!("Opened {label}"));
            }
            "pin" => {
                let pid = Self::context_panel_id(context)
                    .filter(|pid| {
                        self.workspace.panel(*pid).is_some_and(|panel| {
                            matches!(panel.content, PanelContent::Preview(_))
                        })
                    })
                    .or_else(|| {
                        self.workspace.focus_panel.filter(|pid| {
                            self.workspace.panel(*pid).is_some_and(|panel| {
                                matches!(panel.content, PanelContent::Preview(_))
                            })
                        })
                    })
                    .ok_or_else(|| "pin requires a Preview panel context".to_string())?;
                let mut message = String::new();
                if let Some(panel) = self.workspace.panel_mut(pid)
                    && let PanelContent::Preview(preview) = &mut panel.content
                {
                    if matches!(preview.mode, crate::panels::PreviewMode::Pin) {
                        preview.mode = crate::panels::PreviewMode::Follow;
                        message = "Preview: Follow mode".into();
                    } else {
                        preview.mode = crate::panels::PreviewMode::Pin;
                        message = match &preview.path {
                            Some(path) => format!("Preview pinned: {}", path.display()),
                            None => "Preview pinned (no file selected)".into(),
                        };
                    }
                }
                self.workspace.sync_preview_panels();
                self.set_status(message);
            }
            "follow" => {
                let context_pid = Self::context_panel_id(context);
                let file_view = context_pid.filter(|pid| self.panel_is_file_view(*pid));
                let preview_pid = context_pid
                    .filter(|pid| {
                        self.workspace.panel(*pid).is_some_and(|panel| {
                            matches!(panel.content, PanelContent::Preview(_))
                        })
                    })
                    .or_else(|| self.workspace.preview_panel())
                    .ok_or_else(|| "no Preview panel; run `preview` first".to_string())?;
                let focus_source = self
                    .workspace
                    .focus_panel
                    .filter(|pid| self.panel_is_file_view(*pid));
                let current_source = self
                    .workspace
                    .panel(preview_pid)
                    .and_then(|panel| match &panel.content {
                        PanelContent::Preview(preview) => preview.follow_source,
                        _ => None,
                    })
                    .filter(|source| self.panel_is_file_view(*source));
                let source = file_view.or(current_source).or(focus_source);
                let path = source.and_then(|source| self.workspace.cursor_path_for_panel(source));
                if let Some(panel) = self.workspace.panel_mut(preview_pid)
                    && let PanelContent::Preview(preview) = &mut panel.content
                {
                    preview.mode = crate::panels::PreviewMode::Follow;
                    if let Some(source) = source {
                        preview.follow_source = Some(source);
                    }
                    if let Some(path) = path {
                        preview.update_path(Some(path));
                    }
                }
                self.workspace.sync_preview_panels();
                self.set_status("Preview: Follow mode");
            }
            "more" => {
                self.open_command_picker(context.clone());
                self.set_status("Quick command selector");
            }
            "locate" => {
                self.open_locate_picker(context.clone());
                self.set_status("Quick file locator");
            }
            "help" => {
                let scope = context.command_context();
                let builtins: BTreeSet<String> =
                    crate::scheme::builtin_names().into_iter().collect();
                let user_commands: Vec<String> = self
                    .defined
                    .iter()
                    .filter(|name| !builtins.contains(*name))
                    .cloned()
                    .collect();
                let target = self.target_column_for_context(context);
                let panel = HelpPanel::new(scope, context.clone(), user_commands)
                    .with_shortcuts(self.keymap.shortcut_map());
                self.workspace.add_help_panel(target, panel);
                self.set_status(format!("Commands / {}", scope.label()));
            }
            "all" => {
                let count = self.apply_selection_all(context)?;
                self.set_status(format!("Selected {count} item(s)"));
            }
            "invert" => {
                let count = self.apply_selection_invert(context)?;
                self.set_status(format!("Selected {count} item(s)"));
            }
            "select" | "select-regex" => {
                let pid = self.selection_panel_id(context)?;
                let regex = name == "select-regex";
                let title = if regex {
                    "Select files matching regular expression:"
                } else {
                    "Select files matching wildcard (e.g. *.rs):"
                };
                self.open_prompt(title, "", PromptPurpose::SelectPattern { panel: pid, regex });
            }
            "union" | "intersect" | "exclude" => {
                let op = match name {
                    "union" => FileSetOp::Union,
                    "intersect" => FileSetOp::Intersect,
                    _ => FileSetOp::Exclude,
                };
                self.start_fileset_op(context, op)?;
            }
            "collect" => {
                let pid = Self::context_panel_id(context).or(
                    if matches!(context, InvocationContext::Global) {
                        self.workspace.focus_panel
                    } else {
                        None
                    },
                );
                let Some(pid) = pid else {
                    return Err("collect requires a directory, file set, or search panel".into());
                };
                let scope = self
                    .resolve_file_scope_for_panel(pid)
                    .map_err(|_| "collect requires a directory, file set, or search panel".to_string())?;
                let count = scope.paths.len();
                let source = scope.describe();
                self.create_file_set_from_paths(context, scope.paths);
                self.set_status(format!(
                    "Collected {count} file(s) from {source} into File Set"
                ));
            }
            "remove" => {
                let pid = self.fileset_context_panel(context)?;
                let (selected_before, before_len) = self
                    .workspace
                    .panel(pid)
                    .and_then(|panel| match &panel.content {
                        PanelContent::FileSet(file_set) => {
                            Some((file_set.selected_count(), file_set.len()))
                        }
                        _ => None,
                    })
                    .unwrap_or((0, 0));
                let removed = self
                    .workspace
                    .panel_mut(pid)
                    .and_then(|panel| match &mut panel.content {
                        PanelContent::FileSet(file_set) => {
                            Some(file_set.remove_selected_entries())
                        }
                        _ => None,
                    })
                    .unwrap_or_default();
                if removed.is_empty() {
                    return Err("file set is empty".into());
                }
                let remaining = before_len.saturating_sub(removed.len());
                let kind = if selected_before > 0 {
                    "selected"
                } else {
                    "cursor"
                };
                if removed.len() == 1 {
                    self.set_status(format!(
                        "Removed {kind} entry from File Set: {} ({remaining} left)",
                        removed[0].display()
                    ));
                } else {
                    self.set_status(format!(
                        "Removed {} {kind} entries from File Set ({remaining} left)",
                        removed.len()
                    ));
                }
            }
            "pause" => {
                let pid = self.tasks_context_panel(context)?;
                let task_id = self
                    .workspace
                    .panel(pid)
                    .and_then(|panel| match &panel.content {
                        PanelContent::Tasks(tasks) => tasks.selected_task_id(),
                        _ => None,
                    })
                    .ok_or_else(|| "no task selected".to_string())?;
                let Some(task) = self.tasks.get(task_id) else {
                    return Err("selected task no longer exists".into());
                };
                match task.status {
                    TaskStatus::Paused => {
                        if self.tasks.set_paused(task_id, false) {
                            self.set_status(format!("Resumed task #{task_id}"));
                        }
                    }
                    TaskStatus::Running => {
                        if self.tasks.set_paused(task_id, true) {
                            self.set_status(format!("Paused task #{task_id}"));
                        }
                    }
                    _ => {
                        return Err("selected task is not running or paused".into());
                    }
                }
                self.workspace.update_task_panels(&self.tasks.snapshot());
            }
            "apply" => {
                let pid = self.operation_plan_panel_for_action(context)?;
                let plan = match self.workspace.panel(pid).map(|panel| &panel.content) {
                    Some(PanelContent::OperationPlan(plan)) => plan.plan.clone(),
                    _ => return Err("operation plan panel no longer exists".into()),
                };
                self.workspace.remove_panel(pid);
                self.continue_operation_plan(plan);
            }
            "skip" => {
                let pid = self.operation_plan_panel_for_action(context)?;
                let message = match self.workspace.panel_mut(pid).map(|panel| &mut panel.content)
                {
                    Some(PanelContent::OperationPlan(plan)) => plan.toggle_skip()?,
                    _ => return Err("operation plan panel no longer exists".into()),
                };
                self.set_status(format!("Operation plan: {message}"));
            }
            "overwrite" => {
                let pid = self.operation_plan_panel_for_action(context)?;
                let message = match self.workspace.panel_mut(pid).map(|panel| &mut panel.content)
                {
                    Some(PanelContent::OperationPlan(plan)) => plan.toggle_overwrite()?,
                    _ => return Err("operation plan panel no longer exists".into()),
                };
                self.set_status(format!("Operation plan: {message}"));
            }
            "rename" => {
                let pid = self.operation_plan_panel_for_action(context)?;
                let (index, initial) = match self.workspace.panel(pid).map(|panel| &panel.content)
                {
                    Some(PanelContent::OperationPlan(panel)) => {
                        let Some(entry) = panel.current_entry() else {
                            return Err("no plan entry selected".into());
                        };
                        let Some(target) = entry.target.as_ref() else {
                            return Err("delete entries have no target path to rename".into());
                        };
                        (panel.cursor, target.display().to_string())
                    }
                    _ => return Err("operation plan panel no longer exists".into()),
                };
                self.open_prompt(
                    "Plan target path:",
                    &initial,
                    PromptPurpose::RenamePlanTarget { panel: pid, index },
                );
            }
            "cancel" => {
                if let Some(pid) = Self::context_panel_id(context)
                    .filter(|pid| {
                        self.workspace.panel(*pid).is_some_and(|panel| {
                            matches!(panel.content, PanelContent::OperationPlan(_))
                        })
                    })
                    .or_else(|| {
                        if matches!(context, InvocationContext::Global) {
                            self.workspace.focus_panel.filter(|pid| {
                                self.workspace.panel(*pid).is_some_and(|panel| {
                                    matches!(panel.content, PanelContent::OperationPlan(_))
                                })
                            })
                        } else {
                            None
                        }
                    })
                {
                    self.workspace.remove_panel(pid);
                    self.set_status("Operation plan cancelled");
                } else {
                    let pid = self.tasks_context_panel(context)?;
                    let task_id = self
                        .workspace
                        .panel(pid)
                        .and_then(|panel| match &panel.content {
                            PanelContent::Tasks(tasks) => tasks.selected_task_id(),
                            _ => None,
                        })
                        .ok_or_else(|| "no task selected".to_string())?;
                    if !self.tasks.cancel(task_id) {
                        return Err("selected task cannot be cancelled".into());
                    }
                    let st = self.tasks.get(task_id).map(|task| task.status);
                    self.set_status(if st == Some(TaskStatus::Cancelled) {
                        format!("Cancelled task #{task_id}")
                    } else {
                        format!("Cancelling task #{task_id}")
                    });
                    self.workspace.update_task_panels(&self.tasks.snapshot());
                }
            }
            "fset" => {
                let source_pid = Self::context_panel_id(context).or(
                    if matches!(context, InvocationContext::Global) {
                        self.workspace.focus_panel
                    } else {
                        None
                    },
                );
                let mut source_label = None;
                let mut paths = Vec::new();
                if let Some(pid) = source_pid
                    && let Ok(scope) = self.resolve_file_scope_for_panel(pid)
                {
                    source_label = Some(scope.describe());
                    paths = scope.paths;
                }
                let count = paths.len();
                let id = self.create_file_set_from_paths(context, paths);
                self.workspace.focus_panel = Some(id);
                self.set_status(match source_label {
                    Some(label) => {
                        format!("Opened file set with {count} file(s) from {label}")
                    }
                    None => "Opened empty file set".into(),
                });
            }
            "close" => {
                let pid = if let Some(pid) = Self::context_panel_id(context) {
                    Some(pid)
                } else if matches!(context, InvocationContext::Column { .. }) {
                    let col = ColumnId(context.column().unwrap_or(0));
                    self.request_close_column(col, context)?;
                    return Ok(());
                } else {
                    self.workspace.focus_panel
                };
                let Some(pid) = pid else {
                    return Err("no panel to close".into());
                };
                self.request_close_panel(pid);
            }
            "collapse" | "maximize" => {
                let pid = self.panel_state_target(context)?;
                self.toggle_panel_state_action(pid, name == "maximize")?;
            }
            "col" => {
                let id = self.workspace.add_column();
                self.set_status(format!(
                    "Added column {}",
                    self.workspace.column_index(id).map(|i| i + 1).unwrap_or(0)
                ));
            }
            "dir" => {
                let target = self.target_column_for_context(context);
                let base = match context {
                    InvocationContext::Panel {
                        path: Some(p),
                        kind,
                        ..
                    } if kind == "directory" => PathBuf::from(p),
                    _ => self
                        .target_column_for_context(context)
                        .and_then(|cid| self.workspace.column(cid))
                        .and_then(|c| {
                            c.panels.iter().find_map(|p| match &p.content {
                                PanelContent::Directory(d) => Some(d.path.clone()),
                                _ => None,
                            })
                        })
                        .or_else(|| std::env::current_dir().ok())
                        .unwrap_or_else(|| PathBuf::from(".")),
                };
                self.workspace.add_directory_panel(target, base);
                self.set_status("Opened directory panel");
            }
            "edit" => {
                let target = self
                    .target_column_for_context(context)
                    .ok_or_else(|| "no target column".to_string())?;
                let id = self.workspace.add_untitled_editor_panel(Some(target));
                self.workspace.focus_panel = Some(id);
                self.workspace.active_column = Some(target);
                self.workspace.focus_command = None;
                self.repl_completion = None;
                self.set_status("Opened new untitled buffer");
            }
            "repl" => {
                let target = self.target_column_for_context(context);
                self.workspace.add_repl_panel(target);
                self.set_status("Opened shared Scheme REPL");
            }
            "tasks" => {
                let target = self.target_column_for_context(context);
                self.workspace.add_tasks_panel(target);
                self.workspace.update_task_panels(&self.tasks.snapshot());
                self.set_status("Opened task panel");
            }
            "find" => {
                // In an editor `find` searches the buffer; in a Help panel it
                // filters commands; in a search panel it starts a name search;
                // elsewhere it opens a new search panel.
                if let Some(pid) = Self::context_panel_id(context) {
                    let kind = self.workspace.panel(pid).map(|panel| match &panel.content {
                        PanelContent::Editor(_) => 1,
                        PanelContent::Help(_) => 2,
                        _ => 0,
                    });
                    if kind == Some(1) {
                        self.open_prompt(
                            "Find in buffer:",
                            "",
                            PromptPurpose::EditorFind { panel: pid },
                        );
                        return Ok(());
                    }
                    if kind == Some(2) {
                        let initial = self
                            .workspace
                            .panel(pid)
                            .and_then(|panel| match &panel.content {
                                PanelContent::Help(help) => Some(help.filter.clone()),
                                _ => None,
                            })
                            .unwrap_or_default();
                        self.open_prompt(
                            "Filter commands contains:",
                            &initial,
                            PromptPurpose::HelpFilter { panel: pid },
                        );
                        return Ok(());
                    }
                }
                let search_pid = Self::context_panel_id(context)
                    .filter(|pid| {
                        matches!(
                            self.workspace.panel(*pid).map(|p| &p.content),
                            Some(PanelContent::Search(_))
                        )
                    })
                    .or_else(|| {
                        self.workspace.focus_panel.filter(|pid| {
                            matches!(
                                self.workspace.panel(*pid).map(|p| &p.content),
                                Some(PanelContent::Search(_))
                            )
                        })
                    })
                    .filter(|_| {
                        matches!(
                            context,
                            InvocationContext::Panel { .. } | InvocationContext::Global
                        )
                    });
                if let Some(pid) = search_pid {
                    let initial = self
                        .workspace
                        .panel(pid)
                        .and_then(|p| match &p.content {
                            PanelContent::Search(s) => Some(s.pattern.clone()),
                            _ => None,
                        })
                        .unwrap_or_default();
                    self.open_prompt(
                        "Search name contains:",
                        &initial,
                        PromptPurpose::SearchPattern { panel: pid },
                    );
                } else {
                    let target = self.target_column_for_context(context);
                    let root = self
                        .directory_context_panel(context)
                        .ok()
                        .and_then(|pid| {
                            self.workspace.panel(pid).map(|p| match &p.content {
                                PanelContent::Directory(d) => d.path.clone(),
                                _ => PathBuf::from("."),
                            })
                        })
                        .or_else(|| std::env::current_dir().ok())
                        .unwrap_or_else(|| PathBuf::from("."));
                    self.workspace.add_search_panel(target, root);
                    self.set_status("Opened search panel; use `find` there");
                }
            }
            "grep" => {
                let search_pid = Self::context_panel_id(context)
                    .filter(|pid| {
                        matches!(
                            self.workspace.panel(*pid).map(|p| &p.content),
                            Some(PanelContent::Search(_))
                        )
                    })
                    .or_else(|| {
                        self.workspace.focus_panel.filter(|pid| {
                            matches!(
                                self.workspace.panel(*pid).map(|p| &p.content),
                                Some(PanelContent::Search(_))
                            )
                        })
                    })
                    .filter(|_| {
                        matches!(
                            context,
                            InvocationContext::Panel { .. } | InvocationContext::Global
                        )
                    });
                let pid = if let Some(pid) = search_pid {
                    pid
                } else {
                    let target = self.target_column_for_context(context);
                    let root = self
                        .directory_context_panel(context)
                        .ok()
                        .and_then(|pid| {
                            self.workspace.panel(pid).map(|p| match &p.content {
                                PanelContent::Directory(d) => d.path.clone(),
                                _ => PathBuf::from("."),
                            })
                        })
                        .or_else(|| std::env::current_dir().ok())
                        .unwrap_or_else(|| PathBuf::from("."));
                    self.workspace.add_search_panel(target, root)
                };
                let initial = self
                    .workspace
                    .panel(pid)
                    .and_then(|p| match &p.content {
                        PanelContent::Search(search) if search.mode == SearchMode::Content => {
                            Some(search.pattern.clone())
                        }
                        _ => None,
                    })
                    .unwrap_or_default();
                self.workspace.focus_panel = Some(pid);
                self.open_prompt(
                    "Search content contains:",
                    &initial,
                    PromptPurpose::ContentSearchPattern { panel: pid },
                );
            }
            "hidden" => {
                let pid = self.directory_context_panel(context)?;
                if let Some(panel) = self.workspace.panel_mut(pid)
                    && let PanelContent::Directory(dir) = &mut panel.content
                {
                    dir.toggle_hidden();
                    let mode = if dir.show_hidden { "shown" } else { "hidden" };
                    self.set_status(format!("Hidden files {mode}"));
                }
            }
            "sort" => {
                let pid = self.directory_context_panel(context)?;
                if let Some(panel) = self.workspace.panel_mut(pid)
                    && let PanelContent::Directory(dir) = &mut panel.content
                {
                    let next = dir.cycle_sort();
                    let dirs_note = if dir.dirs_first { ", dirs first" } else { "" };
                    self.set_status(format!("Sorted by {}{dirs_note}", next.label()));
                }
            }
            "view" => {
                let search_pid = Self::context_panel_id(context)
                    .filter(|pid| {
                        self.workspace
                            .panel(*pid)
                            .is_some_and(|p| matches!(p.content, PanelContent::Search(_)))
                    })
                    .or_else(|| {
                        if matches!(context, InvocationContext::Global) {
                            self.workspace.focus_panel.filter(|pid| {
                                self.workspace
                                    .panel(*pid)
                                    .is_some_and(|p| matches!(p.content, PanelContent::Search(_)))
                            })
                        } else {
                            None
                        }
                    });
                if let Some(pid) = search_pid {
                    let mut label = "Files";
                    if let Some(panel) = self.workspace.panel_mut(pid)
                        && let PanelContent::Search(search) = &mut panel.content
                    {
                        label = search.toggle_view();
                    }
                    self.set_status(format!("Search view: {label}"));
                } else {
                    let pid = self.directory_context_panel(context)?;
                    let mut label = "compact columns";
                    if let Some(panel) = self.workspace.panel_mut(pid)
                        && let PanelContent::Directory(dir) = &mut panel.content
                    {
                        label = dir.toggle_view();
                    }
                    self.set_status(format!("Directory view: {label}"));
                }
            }
            "case" | "regex" => {
                self.toggle_search_option(context, name == "case")?;
            }
            "dirfirst" => {
                let pid = self.directory_context_panel(context)?;
                let mut dirs_first = true;
                if let Some(panel) = self.workspace.panel_mut(pid)
                    && let PanelContent::Directory(dir) = &mut panel.content
                {
                    dirs_first = dir.toggle_dirs_first();
                }
                self.set_status(format!(
                    "Directory sorting: {}",
                    if dirs_first {
                        "directories first"
                    } else {
                        "mixed directories and files"
                    }
                ));
            }
            "places" => {
                let target = self.target_column_for_context(context);
                let id = self.workspace.add_places_panel(target);
                if let Some(column) = self.workspace.panel_column(id) {
                    self.workspace.active_column = Some(column);
                }
                self.workspace.focus_panel = Some(id);
                self.workspace.focus_command = None;
                self.set_status("Places: favorites, drives, and recent directories");
            }
            "fav" => {
                let path = match context {
                    InvocationContext::Panel {
                        kind,
                        path: Some(path),
                        ..
                    } if kind == "directory" => PathBuf::from(path),
                    _ => self
                        .workspace
                        .focus_panel
                        .and_then(|pid| self.workspace.panel(pid))
                        .and_then(|panel| match &panel.content {
                            PanelContent::Directory(dir) => Some(dir.path.clone()),
                            _ => None,
                        })
                        .ok_or_else(|| "favorite requires a directory panel".to_string())?,
                };
                let added = self.workspace.toggle_favorite_dir(&path);
                self.set_status(format!(
                    "{} favorite: {}",
                    if added { "Added" } else { "Removed" },
                    path.display()
                ));
            }
            "sysopen" => {
                let scope = self.resolve_file_scope(context)?;
                let scope_label = scope.describe();
                let mut opened = 0usize;
                let mut first_error = None;
                for path in &scope.paths {
                    match crate::fs_ops::open_with_system(path) {
                        Ok(()) => opened += 1,
                        Err(err) => {
                            if first_error.is_none() {
                                first_error = Some(err);
                            }
                        }
                    }
                }
                if let Some(err) = first_error {
                    return Err(err);
                }
                self.set_status(format!(
                    "Opened {opened} item(s) with the system application ({scope_label})"
                ));
            }
            "reveal" => {
                let scope = self.resolve_file_scope(context)?;
                if scope.paths.len() != 1 {
                    return Err(format!(
                        "reveal requires exactly 1 item ({}); select one item first",
                        scope.describe()
                    ));
                }
                let path = &scope.paths[0];
                crate::fs_ops::reveal_in_file_manager(path)?;
                self.set_status(format!(
                    "Revealed {} in file manager ({})",
                    path.display(),
                    scope.describe()
                ));
            }
            "copypath" => {
                let scope = self.resolve_file_scope(context)?;
                let text = scope
                    .paths
                    .iter()
                    .map(|path| path.display().to_string())
                    .collect::<Vec<_>>()
                    .join("\n");
                let count = scope.paths.len();
                self.pending_clipboard = Some(text);
                self.set_status(format!(
                    "Copied {count} path(s) to the system clipboard ({})",
                    scope.describe()
                ));
            }
            "filter" => {
                if let Some(pid) = Self::context_panel_id(context) {
                    let kind = self.workspace.panel(pid).map(|panel| match &panel.content {
                        PanelContent::Search(_) => 1,
                        PanelContent::Help(_) => 2,
                        _ => 0,
                    });
                    if kind == Some(1) {
                        let initial = self
                            .workspace
                            .panel(pid)
                            .and_then(|panel| match &panel.content {
                                PanelContent::Search(search) => {
                                    Some(search.result_filter.clone())
                                }
                                _ => None,
                            })
                            .unwrap_or_default();
                        self.open_prompt(
                            "Filter results contains:",
                            &initial,
                            PromptPurpose::SearchFilter { panel: pid },
                        );
                        return Ok(());
                    }
                    if kind == Some(2) {
                        let initial = self
                            .workspace
                            .panel(pid)
                            .and_then(|panel| match &panel.content {
                                PanelContent::Help(help) => Some(help.filter.clone()),
                                _ => None,
                            })
                            .unwrap_or_default();
                        self.open_prompt(
                            "Filter commands contains:",
                            &initial,
                            PromptPurpose::HelpFilter { panel: pid },
                        );
                        return Ok(());
                    }
                }
                let pid = self.directory_context_panel(context)?;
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
            "clear" => {
                let pid = Self::context_panel_id(context).or(self.workspace.focus_panel);
                let mut message = String::from("Cleared");
                if let Some(pid) = pid
                    && let Some(panel) = self.workspace.panel_mut(pid)
                {
                    match &mut panel.content {
                        PanelContent::Directory(dir) => {
                            dir.clear_filter();
                            message = "Filter cleared".into();
                        }
                        PanelContent::Repl(repl) => {
                            repl.clear_output();
                            message = "REPL output cleared".into();
                        }
                        PanelContent::Tasks(_) => {
                            let n = self.tasks.clear_finished();
                            message = if n == 0 {
                                "No finished tasks to clear".into()
                            } else {
                                "Finished tasks cleared".into()
                            };
                        }
                        PanelContent::Search(search) => {
                            if let Some(id) = search.task_id
                                && self.tasks.get(id).is_some_and(|t| t.status.active())
                            {
                                self.tasks.cancel(id);
                            }
                            search.task_id = None;
                            search.shared_results = None;
                            search.results.clear();
                            search.hits.clear();
                            search.result_filter.clear();
                            search.done = false;
                            search.error = None;
                            search.mode = SearchMode::Name;
                            search.options = SearchOptions::name_default();
                            search.view = crate::panels::SearchView::Files;
                            search.pattern.clear();
                            search.cursor = None;
                            search.cursor_hit = None;
                            search.selected.clear();
                            search.rebuild();
                            message = "Search results cleared".into();
                        }
                        PanelContent::FileSet(file_set) => {
                            let count = file_set.len();
                            file_set.clear();
                            message = if count == 0 {
                                "File set already empty".into()
                            } else {
                                format!("Cleared entire File Set ({count} file(s))")
                            };
                        }
                        PanelContent::Help(help) => {
                            help.clear_filter();
                            message = "Help filter cleared".into();
                        }
                        PanelContent::Terminal(terminal) => {
                            terminal.clear();
                            message = "Terminal cleared".into();
                        }
                        PanelContent::Places(_) => {
                            message = "Places are updated automatically".into();
                        }
                        PanelContent::Preview(preview) => {
                            preview.path = None;
                            preview.mode = crate::panels::PreviewMode::Manual;
                            preview.refresh_if_changed();
                            message = "Preview cleared".into();
                        }
                        PanelContent::Editor(_)
                        | PanelContent::Output(_)
                        | PanelContent::Properties(_)
                        | PanelContent::Compare(_)
                        | PanelContent::OperationPlan(_) => {
                            return Err("clear is not available in this panel".into());
                        }
                    }
                }
                self.workspace.update_task_panels(&self.tasks.snapshot());
                self.set_status(message);
            }
            "stop" => {
                if self.scheme.interrupt() {
                    self.set_status("Interrupt requested");
                } else {
                    return Err("Scheme runtime is not ready".into());
                }
            }
            "bren" => {
                let scope = self.resolve_file_scope(context)?;
                self.open_batch_rename_prompt(&scope);
            }
            "hash" => {
                let scope = self.resolve_file_scope(context)?;
                let mut started = 0;
                for path in scope.paths.iter().cloned() {
                    match self.tasks.spawn_hash(path) {
                        Ok(_) => started += 1,
                        Err(err) => self.set_error(err),
                    }
                }
                if started > 0 {
                    self.set_status(format!(
                        "Started {started} hash task(s) for {}",
                        scope.describe()
                    ));
                    self.workspace.update_task_panels(&self.tasks.snapshot());
                }
            }
            "cmp" => {
                let scope = self.resolve_file_scope(context)?;
                if scope.paths.len() != 2 {
                    return Err(format!(
                        "select exactly two items to compare ({})",
                        scope.describe()
                    ));
                }
                let left = scope.paths[0].clone();
                let right = scope.paths[1].clone();
                let target = self.target_column_for_context(context);
                let id = self.workspace.add_compare_panel(target, left.clone(), right.clone());
                if let Some(column) = self.workspace.panel_column(id) {
                    self.workspace.active_column = Some(column);
                }
                self.workspace.focus_panel = Some(id);
                self.workspace.focus_command = None;
                self.repl_completion = None;
                self.set_status(format!(
                    "Comparing {} ↔ {} ({})",
                    left.display(),
                    right.display(),
                    scope.describe()
                ));
            }
            "next" | "prev" => {
                let pid = self.compare_panel_for_action(context)?;
                let delta = if name == "next" { 1 } else { -1 };
                let (moved, summary) = match self.workspace.panel_mut(pid).map(|panel| &mut panel.content)
                {
                    Some(PanelContent::Compare(compare)) => {
                        let moved = compare.jump_difference(delta);
                        let summary = compare.difference_position();
                        (moved, summary)
                    }
                    _ => return Err("Compare panel no longer exists".into()),
                };
                if !moved {
                    return Err("no differences to jump to".into());
                }
                if let Some((position, total)) = summary {
                    self.set_status(format!("Compare difference {position} of {total}"));
                }
            }
            "mode" => {
                let pid = self.compare_panel_for_action(context)?;
                let mode = match self.workspace.panel_mut(pid).map(|panel| &mut panel.content) {
                    Some(PanelContent::Compare(compare)) => compare.cycle_mode(),
                    _ => return Err("Compare panel no longer exists".into()),
                };
                self.set_status(format!(
                    "Compare mode: {} (recomputing...)",
                    mode.label()
                ));
            }
            "diff" => {
                let pid = self.compare_panel_for_action(context)?;
                let only = match self.workspace.panel_mut(pid).map(|panel| &mut panel.content) {
                    Some(PanelContent::Compare(compare)) => compare.toggle_only_differences(),
                    _ => return Err("Compare panel no longer exists".into()),
                };
                self.set_status(if only {
                    "Compare: showing differences only"
                } else {
                    "Compare: showing all entries"
                });
            }
            "left" => self.sync_compare_entry(
                context,
                Some(crate::compare::SyncDirection::Left),
            )?,
            "right" => self.sync_compare_entry(
                context,
                Some(crate::compare::SyncDirection::Right),
            )?,
            "sync" => self.sync_compare_entry(context, None)?,
            "paste" => {
                let pid = self.directory_context_panel(context)?;
                self.paste_file_clipboard(pid)?;
            }
            "run" => {
                let target = self
                    .target_column_for_context(context)
                    .ok_or_else(|| "no target column".to_string())?;
                let cwd = match context {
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
                };
                self.open_prompt(
                    "Command (non-interactive; shells open a terminal):",
                    "",
                    PromptPurpose::RunCommand {
                        column: target,
                        cwd,
                    },
                );
            }
            "term" => {
                self.open_terminal_panel(default_shell_command(), None, None, context)?;
            }
            "colleft" | "colright" => {
                let col = self
                    .target_column_for_context(context)
                    .ok_or_else(|| "no column context".to_string())?;
                let Some(index) = self.workspace.column_index(col) else {
                    return Err("column no longer exists".into());
                };
                let target_index = if name == "colleft" {
                    index.saturating_sub(1)
                } else {
                    (index + 1).min(self.workspace.columns.len().saturating_sub(1))
                };
                if self.workspace.move_column(col, target_index) {
                    self.set_status(format!("Moved column to position {}", target_index + 1));
                }
            }
            other => return Err(format!("unknown action: {other}")),
        }
        Ok(())
    }
}
