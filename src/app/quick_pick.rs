use super::*;

impl EngawaApp {
    pub(super) fn panel_location_info(&self, pid: PanelId) -> Option<(ColumnId, PathBuf)> {
        let (ci, _) = self.workspace.panel_location(pid)?;
        let column = self.workspace.columns.get(ci)?.id;
        Some((
            column,
            std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
        ))
    }

    pub(super) fn open_rename_confirm(
        &mut self,
        pairs: Vec<(PathBuf, PathBuf)>,
        panel: Option<PanelId>,
    ) {
        let mut message = String::new();
        for (index, (source, target)) in pairs.iter().take(3).enumerate() {
            if index > 0 {
                message.push('\n');
            }
            let source_name = source
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default();
            let target_name = target
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default();
            message.push_str(&format!("{source_name} -> {target_name}"));
        }
        if pairs.len() > 3 {
            message.push_str(&format!("\n… and {} more file(s)", pairs.len() - 3));
        }
        self.modal = Some(Modal::Confirm {
            title: format!("Confirm batch rename ({} file(s))", pairs.len()),
            message,
            purpose: ConfirmPurpose::BatchRename { pairs, panel },
            allow_skip: false,
        });
    }

    pub(super) fn commit_wdir_edit(&mut self, pid: PanelId) -> Result<(), String> {
        let Some(panel) = self.workspace.panel(pid) else {
            return Err("directory panel no longer exists".into());
        };
        let PanelContent::Directory(dir) = &panel.content else {
            return Err("not a directory panel".into());
        };
        let pairs = dir.wdir_rename_plan()?;
        if pairs.is_empty() {
            if let Some(panel) = self.workspace.panel_mut(pid)
                && let PanelContent::Directory(dir) = &mut panel.content
            {
                dir.cancel_wdir_edit();
            }
            self.set_status("No file name changes");
            return Ok(());
        }
        self.open_rename_confirm(pairs, Some(pid));
        Ok(())
    }

    pub(super) fn open_prompt(&mut self, title: &str, initial: &str, purpose: PromptPurpose) {
        self.repl_completion = None;
        let mut input = LogicalBuffer::editable(true);
        input.set_text(initial);
        let len = input.text().chars().count();
        input.set_cursor(len);
        self.workspace.focus_command = None;
        self.modal = Some(Modal::Prompt {
            title: title.to_string(),
            input: Box::new(input),
            purpose,
            error: None,
        });
    }

    pub(super) fn build_quick_command_items(
        &self,
        context: &InvocationContext,
    ) -> Vec<QuickPickItem> {
        let mut items: Vec<QuickPickItem> = self
            .defined
            .iter()
            .filter(|name| is_command_name(name))
            .map(|name| {
                let mut detail = metadata_for(name)
                    .map(|meta| meta.summary.to_string())
                    .unwrap_or_else(|| "Scheme command".into());
                let shortcuts = self.keymap.shortcuts_for_command(name);
                if !shortcuts.is_empty() {
                    detail.push_str("  ·  ");
                    detail.push_str(&shortcuts.join(", "));
                }
                let availability = self.command_availability(name, context);
                let unavailable = if availability.is_available() {
                    None
                } else {
                    Some(
                        availability
                            .reason()
                            .unwrap_or("unavailable in this context")
                            .to_string(),
                    )
                };
                QuickPickItem {
                    label: name.clone(),
                    detail,
                    value: QuickPickValue::Command(name.clone()),
                    unavailable,
                }
            })
            .collect();
        items.sort_by(|left, right| left.label.cmp(&right.label));
        items
    }

    pub(super) fn open_command_picker(&mut self, context: InvocationContext) {
        let items = self.build_quick_command_items(&context);
        let title = format!("Commands · {}", context.command_context().label());
        let mut state = QuickPickState {
            kind: QuickPickKind::Command,
            title,
            input: LogicalBuffer::editable(true),
            context,
            items,
            filtered: Vec::new(),
            selected: 0,
            loading: false,
            capped: false,
            error: None,
            receiver: None,
            root: None,
        };
        state.refresh_filtered(true);
        self.repl_completion = None;
        self.command_completion = None;
        self.workspace.focus_command = None;
        self.modal = Some(Modal::QuickPick(Box::new(state)));
    }

    pub(super) fn locate_root_for_context(&self, context: &InvocationContext) -> PathBuf {
        let focus_pid = if matches!(context, InvocationContext::Global) {
            self.workspace.focus_panel
        } else {
            None
        };
        let pid = Self::context_panel_id(context).or(focus_pid);
        let from_panel = pid
            .and_then(|pid| self.workspace.panel(pid))
            .and_then(|panel| match &panel.content {
                PanelContent::Directory(dir) => Some(dir.path.clone()),
                PanelContent::Search(search) => Some(search.root.clone()),
                PanelContent::FileSet(file_set) => file_set
                    .selected_path()
                    .and_then(|path| path.parent().map(Path::to_path_buf))
                    .or_else(|| {
                        file_set
                            .paths
                            .first()
                            .and_then(|path| path.parent().map(Path::to_path_buf))
                    }),
                PanelContent::Editor(editor) => editor
                    .path
                    .as_ref()
                    .and_then(|path| path.parent().map(Path::to_path_buf)),
                PanelContent::Preview(preview) => preview.path.as_ref().and_then(|path| {
                    if path.is_dir() {
                        Some(path.clone())
                    } else {
                        path.parent().map(Path::to_path_buf)
                    }
                }),
                PanelContent::Terminal(terminal) => Some(terminal.cwd().to_path_buf()),
                _ => None,
            })
            .filter(|path| path.is_dir());
        from_panel
            .or_else(|| self.workspace.first_directory_path())
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_else(|| PathBuf::from("."))
    }

    pub(super) fn open_locate_picker(&mut self, context: InvocationContext) {
        let root = self.locate_root_for_context(&context);
        let receiver = spawn_locate_scan(root.clone());
        let title = format!("Locate in {}", root.display());
        let mut state = QuickPickState {
            kind: QuickPickKind::Locate,
            title,
            input: LogicalBuffer::editable(true),
            context,
            items: Vec::new(),
            filtered: Vec::new(),
            selected: 0,
            loading: true,
            capped: false,
            error: None,
            receiver: Some(receiver),
            root: Some(root),
        };
        state.refresh_filtered(true);
        self.repl_completion = None;
        self.command_completion = None;
        self.workspace.focus_command = None;
        self.modal = Some(Modal::QuickPick(Box::new(state)));
    }

    pub(super) fn submit_quick_pick(&mut self) {
        let Some(modal) = self.modal.take() else {
            return;
        };
        let Modal::QuickPick(mut state) = modal else {
            self.modal = Some(modal);
            return;
        };
        let Some(item) = state.selected_item().cloned() else {
            state.error = Some("No matching item".into());
            self.modal = Some(Modal::QuickPick(state));
            return;
        };
        match item.value {
            QuickPickValue::Command(name) => {
                if let Some(reason) = item.unavailable {
                    state.error = Some(format!("{name}: {reason}"));
                    self.modal = Some(Modal::QuickPick(state));
                    return;
                }
                let context = state.context;
                if let Err(err) =
                    self.dispatch_action(ActionRequest::new(name, context, ActionSource::Picker))
                {
                    self.set_error(err);
                }
            }
            QuickPickValue::Path(path) => {
                let context = state.context;
                if let Err(err) = self.open_located_path(&path, &context) {
                    self.set_error(err);
                }
            }
        }
    }

    pub(super) fn open_located_path(
        &mut self,
        path: &Path,
        context: &InvocationContext,
    ) -> Result<(), String> {
        let focus_pid = if matches!(context, InvocationContext::Global) {
            self.workspace.focus_panel
        } else {
            None
        };
        let pid = Self::context_panel_id(context).or(focus_pid);
        let column = pid
            .and_then(|pid| self.workspace.panel_column(pid))
            .or_else(|| self.target_column_for_context(context));
        let directory_context = pid.filter(|pid| {
            path.is_dir()
                && self
                    .workspace
                    .panel(*pid)
                    .is_some_and(|panel| matches!(panel.content, PanelContent::Directory(_)))
        });
        self.open_path_at(path, column, directory_context, None)
    }

    pub(super) fn poll_quick_pick_scan(&mut self) {
        if let Some(Modal::QuickPick(state)) = self.modal.as_mut()
            && state.kind == QuickPickKind::Locate
        {
            state.poll_scan();
        }
    }
}
