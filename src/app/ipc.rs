use super::*;

impl EngawaApp {
    /// Handle a request from an external IPC host or plugin transport.
    pub fn handle_ipc_request(&mut self, request: IpcRequest) -> IpcResponse {
        match request {
            IpcRequest::ListPanels => {
                let panels = self
                    .workspace
                    .columns
                    .iter()
                    .flat_map(|column| column.panels.iter())
                    .map(|panel| {
                        let path = match &panel.content {
                            PanelContent::Directory(dir) => Some(dir.path.display().to_string()),
                            PanelContent::Editor(ed) => {
                                ed.path.as_ref().map(|path| path.display().to_string())
                            }
                            PanelContent::Search(search) => Some(search.root.display().to_string()),
                            PanelContent::Terminal(terminal) => {
                                Some(terminal.cwd().display().to_string())
                            }
                            _ => None,
                        };
                        PanelInfo {
                            id: panel.id.0,
                            kind: panel.content.kind_name().to_string(),
                            title: panel.title(),
                            path,
                        }
                    })
                    .collect();
                IpcResponse::Ok(IpcValue::Panels(panels))
            }
            IpcRequest::CreatePanel {
                column,
                kind,
                path,
                title,
            } => {
                let column = column.map(ColumnId);
                let default_root =
                    || std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
                let id = match kind.as_str() {
                    "directory" => self.workspace.add_directory_panel(
                        column,
                        PathBuf::from(path.unwrap_or_else(|| default_root().display().to_string())),
                    ),
                    "editor" => match path {
                        Some(path) => {
                            match self.workspace.add_editor_panel(column, PathBuf::from(path)) {
                                Ok(id) => id,
                                Err(err) => return IpcResponse::Err(err),
                            }
                        }
                        None => self.workspace.add_untitled_editor_panel(column),
                    },
                    "repl" => self.workspace.add_repl_panel(column),
                    "tasks" => self.workspace.add_tasks_panel(column),
                    "search" => self.workspace.add_search_panel(
                        column,
                        PathBuf::from(path.unwrap_or_else(|| default_root().display().to_string())),
                    ),
                    "fileset" => {
                        let raw = path.unwrap_or_default();
                        let paths: Vec<PathBuf> = raw
                            .lines()
                            .map(str::trim)
                            .filter(|line| !line.is_empty())
                            .map(PathBuf::from)
                            .collect();
                        self.workspace.add_file_set_panel(column, paths)
                    }
                    "help" => {
                        let context = if let Some(column) = column {
                            InvocationContext::Column { column: column.0 }
                        } else {
                            InvocationContext::Global
                        };
                        let scope = context.command_context();
                        let builtins: BTreeSet<String> =
                            crate::scheme::builtin_names().into_iter().collect();
                        let user_commands: Vec<String> = self
                            .defined
                            .iter()
                            .filter(|name| !builtins.contains(*name))
                            .cloned()
                            .collect();
                        let panel = HelpPanel::new(scope, context, user_commands)
                            .with_shortcuts(self.keymap.shortcut_map());
                        self.workspace.add_help_panel(column, panel)
                    }
                    "output" => self.workspace.add_output_panel(
                        column,
                        title.unwrap_or_else(|| "output".into()),
                        path.unwrap_or_default(),
                    ),
                    "terminal" => match self.workspace.add_terminal_panel(
                        column,
                        path,
                        None,
                        self.repaint.clone(),
                    ) {
                        Ok(id) => id,
                        Err(err) => return IpcResponse::Err(err),
                    },
                    other => return IpcResponse::Err(format!("unknown panel kind: {other}")),
                };
                IpcResponse::Ok(IpcValue::PanelIds(vec![id.0]))
            }
            IpcRequest::ClosePanel { panel } => {
                let id = PanelId(panel);
                if self.workspace.panel(id).is_none() {
                    return IpcResponse::Err(format!("panel not found: {panel}"));
                }
                self.workspace.remove_panel(id);
                IpcResponse::Ok(IpcValue::Void)
            }
            IpcRequest::ReadBuffer { panel } => {
                if let Some(panel_ref) = self.workspace.panel(PanelId(panel))
                    && let PanelContent::Terminal(terminal) = &panel_ref.content
                {
                    return IpcResponse::Ok(IpcValue::Text(terminal.plain_text()));
                }
                match self.ipc_panel_buffer(PanelId(panel)) {
                    Some(buffer) => IpcResponse::Ok(IpcValue::Text(buffer.text().to_string())),
                    None => IpcResponse::Err(format!("panel has no readable buffer: {panel}")),
                }
            }
            IpcRequest::WriteBuffer { panel, text } => {
                let id = PanelId(panel);
                if self
                    .workspace
                    .panel(id)
                    .is_some_and(|panel| matches!(panel.content, PanelContent::Terminal(_)))
                {
                    if let Some(panel) = self.workspace.panel_mut(id)
                        && let PanelContent::Terminal(terminal) = &mut panel.content
                    {
                        terminal.paste(&text);
                    }
                    return IpcResponse::Ok(IpcValue::Void);
                }
                let Some(panel_ref) = self.workspace.panel_mut(id) else {
                    return IpcResponse::Err(format!("panel not found: {panel}"));
                };
                match &mut panel_ref.content {
                    PanelContent::Editor(ed) => ed.buffer.set_text(&text),
                    PanelContent::Output(output) => output.buffer.set_text(&text),
                    PanelContent::Search(search) => search.buffer.set_text(&text),
                    PanelContent::Repl(repl) => repl.input.set_text(&text),
                    _ => {
                        return IpcResponse::Err(format!("panel has no writable buffer: {panel}"));
                    }
                }
                IpcResponse::Ok(IpcValue::Void)
            }
            IpcRequest::AddRegion {
                panel,
                start,
                end,
                command,
            } => {
                let id = PanelId(panel);
                let Some(buffer) = self.ipc_panel_buffer_mut(id) else {
                    return IpcResponse::Err(format!("panel has no buffer: {panel}"));
                };
                let len = buffer.text().chars().count();
                if start >= end || end > len {
                    return IpcResponse::Err(format!(
                        "invalid region {start}..{end} for buffer length {len}"
                    ));
                }
                buffer.add_hotspot(BufferHotspot::new(
                    start,
                    end,
                    HotspotAction::IpcRegion {
                        command: command.clone(),
                    },
                ));
                let mut spans = buffer.spans().to_vec();
                spans.push(BufferSpan::new(
                    start,
                    end,
                    Style::new().fg(canvat::Color::hex(0xffb74d)).underline(),
                ));
                buffer.set_spans(spans);
                IpcResponse::Ok(IpcValue::Void)
            }
            IpcRequest::InvokeCommand { panel, name } => {
                let context = panel
                    .map(PanelId)
                    .and_then(|id| self.workspace.context_for_panel(id))
                    .unwrap_or(InvocationContext::Global);
                match self.dispatch_action(ActionRequest::new(name, context, ActionSource::Ipc)) {
                    Ok(()) => IpcResponse::Ok(IpcValue::Void),
                    Err(err) => IpcResponse::Err(err),
                }
            }
        }
    }

    /// Take queued IPC events (for example interactive region activations).
    pub fn drain_ipc_events(&mut self) -> Vec<IpcEvent> {
        std::mem::take(&mut self.ipc_events)
    }

    pub(super) fn ipc_panel_buffer(&self, id: PanelId) -> Option<&LogicalBuffer> {
        let panel = self.workspace.panel(id)?;
        match &panel.content {
            PanelContent::Directory(dir) => Some(&dir.buffer),
            PanelContent::Editor(ed) => Some(&ed.buffer),
            PanelContent::Repl(repl) => Some(&repl.output),
            PanelContent::Tasks(tasks) => Some(&tasks.buffer),
            PanelContent::Search(search) => Some(&search.buffer),
            PanelContent::FileSet(file_set) => Some(&file_set.buffer),
            PanelContent::Help(help) => Some(&help.buffer),
            PanelContent::Output(output) => Some(&output.buffer),
            PanelContent::Preview(preview) => Some(&preview.buffer),
            PanelContent::Properties(properties) => Some(&properties.buffer),
            PanelContent::Compare(compare) => Some(&compare.buffer),
            PanelContent::OperationPlan(plan) => Some(&plan.buffer),
            PanelContent::Places(places) => Some(&places.buffer),
            PanelContent::Terminal(_) => None,
        }
    }

    pub(super) fn ipc_panel_buffer_mut(&mut self, id: PanelId) -> Option<&mut LogicalBuffer> {
        let panel = self.workspace.panel_mut(id)?;
        match &mut panel.content {
            PanelContent::Directory(dir) => Some(&mut dir.buffer),
            PanelContent::Editor(ed) => Some(&mut ed.buffer),
            PanelContent::Repl(repl) => Some(&mut repl.input),
            PanelContent::Tasks(tasks) => Some(&mut tasks.buffer),
            PanelContent::Search(search) => Some(&mut search.buffer),
            PanelContent::FileSet(file_set) => Some(&mut file_set.buffer),
            PanelContent::Help(help) => Some(&mut help.buffer),
            PanelContent::Output(output) => Some(&mut output.buffer),
            PanelContent::Preview(preview) => Some(&mut preview.buffer),
            PanelContent::Properties(properties) => Some(&mut properties.buffer),
            PanelContent::Compare(compare) => Some(&mut compare.buffer),
            PanelContent::OperationPlan(plan) => Some(&mut plan.buffer),
            PanelContent::Places(places) => Some(&mut places.buffer),
            PanelContent::Terminal(_) => None,
        }
    }
}
