use super::*;

impl EngawaApp {
    pub(super) fn focused_selection_count(&self) -> usize {
        if self.workspace.focus_command.is_some() {
            return 0;
        }
        let Some(pid) = self.workspace.focus_panel else {
            return 0;
        };
        self.workspace
            .panel(pid)
            .and_then(|panel| panel.content.file_view().map(|view| view.selected_count()))
            .unwrap_or(0)
    }

    pub(super) fn quote_path_for_shell(path: &Path) -> String {
        let mut quoted = String::from("\"");
        for ch in path.display().to_string().chars() {
            if ch == '"' {
                quoted.push_str("\\\"");
            } else {
                quoted.push(ch);
            }
        }
        quoted.push_str("\" ");
        quoted
    }

    pub(super) fn open_paths_in_column(&mut self, column: ColumnId, sources: Vec<PathBuf>) {
        let mut opened = 0usize;
        let mut first_error = None;
        for path in sources {
            if path.is_dir() {
                self.workspace.add_directory_panel(Some(column), path);
                opened += 1;
            } else if path.is_file() {
                match self.workspace.add_editor_panel(Some(column), path) {
                    Ok(_) => opened += 1,
                    Err(err) => {
                        if first_error.is_none() {
                            first_error = Some(err);
                        }
                    }
                }
            } else if first_error.is_none() {
                first_error = Some(format!("not found: {}", path.display()));
            }
        }
        if opened > 0 {
            self.workspace.active_column = Some(column);
            self.workspace.focus_command = None;
            self.set_status(format!("Opened {opened} item(s)"));
        }
        if let Some(err) = first_error {
            self.set_error(err);
        }
    }

    pub(super) fn open_paths_at_panel(&mut self, panel: PanelId, sources: Vec<PathBuf>) {
        let Some(column) = self.workspace.panel_column(panel) else {
            return;
        };
        if sources.len() == 1 {
            let path = sources[0].clone();
            enum PanelKind {
                Directory,
                Editor { dirty: bool },
                Terminal,
                Repl,
                Preview,
                Other,
            }
            let kind = self
                .workspace
                .panel(panel)
                .map(|panel| match &panel.content {
                    PanelContent::Directory(_) => PanelKind::Directory,
                    PanelContent::Editor(ed) => PanelKind::Editor {
                        dirty: ed.is_dirty(),
                    },
                    PanelContent::Terminal(_) => PanelKind::Terminal,
                    PanelContent::Repl(_) => PanelKind::Repl,
                    PanelContent::Preview(_) => PanelKind::Preview,
                    _ => PanelKind::Other,
                })
                .unwrap_or(PanelKind::Other);
            match kind {
                PanelKind::Preview => {
                    if let Some(panel_mut) = self.workspace.panel_mut(panel)
                        && let PanelContent::Preview(preview) = &mut panel_mut.content
                    {
                        preview.set_manual_path(path.clone());
                    }
                    self.workspace.focus_panel = Some(panel);
                    self.workspace.active_column = Some(column);
                    self.workspace.focus_command = None;
                    self.set_status(format!("Preview pinned: {}", path.display()));
                    return;
                }
                PanelKind::Directory if path.is_dir() => {
                    if let Some(panel_mut) = self.workspace.panel_mut(panel)
                        && let PanelContent::Directory(dir) = &mut panel_mut.content
                    {
                        dir.set_path(&path);
                    }
                    self.workspace.note_directory_visit(&path);
                    self.workspace.focus_panel = Some(panel);
                    self.workspace.active_column = Some(column);
                    self.workspace.focus_command = None;
                    self.set_status(format!("Directory: {}", path.display()));
                    return;
                }
                PanelKind::Editor { dirty } if path.is_file() => {
                    if dirty {
                        self.set_error(
                            "Editor has unsaved changes; save or close it before opening another file",
                        );
                        return;
                    }
                    match EditorPanel::open(&path) {
                        Ok(editor) => {
                            if let Some(panel_mut) = self.workspace.panel_mut(panel) {
                                panel_mut.content = PanelContent::Editor(editor);
                            }
                            self.workspace.focus_panel = Some(panel);
                            self.workspace.active_column = Some(column);
                            self.workspace.focus_command = None;
                            self.set_status(format!("Opened {}", path.display()));
                        }
                        Err(err) => self.set_error(err),
                    }
                    return;
                }
                PanelKind::Terminal => {
                    let text: String = sources
                        .iter()
                        .map(|path| Self::quote_path_for_shell(path))
                        .collect();
                    if let Some(panel_mut) = self.workspace.panel_mut(panel)
                        && let PanelContent::Terminal(terminal) = &mut panel_mut.content
                    {
                        terminal.write_bytes(text.as_bytes());
                    }
                    self.workspace.focus_panel = Some(panel);
                    self.workspace.active_column = Some(column);
                    self.workspace.focus_command = None;
                    self.set_status("Inserted path(s) into terminal");
                    return;
                }
                PanelKind::Repl => {
                    let text: String = sources
                        .iter()
                        .map(|path| Self::quote_path_for_shell(path))
                        .collect();
                    if let Some(panel_mut) = self.workspace.panel_mut(panel)
                        && let PanelContent::Repl(repl) = &mut panel_mut.content
                    {
                        let len = repl.input.text().chars().count();
                        repl.input.set_cursor(len);
                        repl.input.insert_text(&text);
                    }
                    self.workspace.focus_panel = Some(panel);
                    self.workspace.active_column = Some(column);
                    self.workspace.focus_command = None;
                    self.set_status("Inserted path(s) into REPL input");
                    return;
                }
                PanelKind::Directory | PanelKind::Editor { .. } | PanelKind::Other => {}
            }
        }
        self.open_paths_in_column(column, sources);
    }

    pub(super) fn handle_panel_mouse(
        &mut self,
        ctx: &mut dyn AppContext,
        geom: PanelGeometry,
        m: MouseEvent,
    ) {
        let pid = geom.id;
        if !matches!(
            m.kind,
            MouseKind::Down(MouseButton::Left)
                | MouseKind::Down(MouseButton::Right)
                | MouseKind::Down(MouseButton::Middle)
        ) {
            return;
        }
        let left_button = matches!(m.kind, MouseKind::Down(MouseButton::Left));
        let gesture = self.drag_gesture();
        let (mouse_left, mouse_right) = self.mouse_left_right();
        if left_button && self.click_repl_completion(geom, m) {
            return;
        }
        let mut open_cursor = false;
        let mut activate_file_view = false;
        let mut task_action: Option<(u64, TaskHotspot)> = None;
        let mut ipc_region: Option<String> = None;
        let mut navigated_path: Option<PathBuf> = None;
        let mut navigated_place: Option<PathBuf> = None;
        let mut edit_path_panel: Option<PanelId> = None;
        let mut help_execute: Option<(String, InvocationContext)> = None;
        let mut pending_paths: Option<Vec<PathBuf>> = None;
        let mut handle_edit = false;
        let mut handle_repl_input = false;
        let mut terminal_drag_kind = None;
        let content_h = geom.content.h.max(1);
        if let Some(panel) = self.workspace.panel_mut(pid) {
            match &mut panel.content {
                PanelContent::Directory(dir) => {
                    if let Some(edit) = dir.edit.as_mut() {
                        if left_button && m.y > geom.content.y {
                            edit.buffer.handle_mouse_edit(m, ctx.ticks());
                        }
                    } else if left_button
                        && let Some(HotspotAction::IpcRegion { command }) =
                            dir.buffer.hotspot_at(m.x, m.y)
                    {
                        ipc_region = Some(command);
                    } else if left_button
                        && let Some(HotspotAction::DirectoryPath(path)) =
                            dir.buffer.hotspot_at(m.x, m.y)
                    {
                        dir.set_path(&path);
                        navigated_path = Some(path);
                    } else if let Some(HotspotAction::DirectoryRow(row)) =
                        dir.buffer.hotspot_at(m.x, m.y)
                    {
                        if left_button && m.clicks >= 2 {
                            if let Some(entry) = dir.entries.get(row).cloned() {
                                if entry.is_dir {
                                    dir.set_path(&entry.path);
                                    navigated_path = Some(entry.path);
                                } else {
                                    dir.cursor = row;
                                    dir.selected.clear();
                                    dir.selected.insert(row);
                                    dir.anchor = Some(row);
                                    open_cursor = true;
                                }
                            }
                        } else {
                            if !left_button && dir.selected.contains(&row) {
                                dir.cursor = row;
                            } else {
                                dir.click_row(row, m.ctrl, m.shift);
                            }
                            dir.ensure_cursor_visible(content_h);
                            pending_paths = Some(dir.selected_paths());
                        }
                    } else if left_button && m.y == geom.content.y {
                        // Click blank space on the path/tag row to edit it.
                        edit_path_panel = Some(pid);
                    }
                }
                PanelContent::Editor(ed) => {
                    if left_button {
                        if let Some(HotspotAction::IpcRegion { command }) =
                            ed.buffer.hotspot_at(m.x, m.y)
                        {
                            ipc_region = Some(command);
                        } else {
                            handle_edit = true;
                        }
                    }
                }
                PanelContent::Repl(repl) => {
                    if left_button {
                        let input_h = repl_input_height(&repl.input, geom.content);
                        let input_top = geom.content.bottom().saturating_sub(input_h);
                        if geom.content.h > 0 && m.y >= input_top && m.y < geom.content.bottom() {
                            handle_repl_input = true;
                        } else if geom.content.h > input_h
                            && m.y >= geom.content.y
                            && m.y < input_top
                        {
                            repl.output.touch(ctx.ticks());
                        }
                    }
                }
                PanelContent::Tasks(tasks) => {
                    if left_button {
                        if let Some(row) = tasks.buffer.row_at(m.x, m.y) {
                            tasks.set_selection_by_row(row);
                        }
                        match tasks.buffer.hotspot_at(m.x, m.y) {
                            Some(HotspotAction::TaskAction { id, action }) => {
                                task_action = Some((id, action));
                            }
                            Some(HotspotAction::IpcRegion { command }) => {
                                ipc_region = Some(command);
                            }
                            _ => {}
                        }
                    }
                }
                PanelContent::Search(search) => {
                    if left_button {
                        match search.buffer.hotspot_at(m.x, m.y) {
                            Some(HotspotAction::SearchResult(path)) => {
                                let path = PathBuf::from(path);
                                if m.ctrl || m.shift {
                                    search.click_path(&path, m.ctrl, m.shift);
                                } else {
                                    search.click_path(&path, false, false);
                                    activate_file_view = true;
                                }
                            }
                            Some(HotspotAction::SearchMatch { index }) => {
                                if m.ctrl || m.shift {
                                    search.click_hit(index, m.ctrl, m.shift);
                                } else if search.hits.get(index).is_some() {
                                    search.click_hit(index, false, false);
                                    activate_file_view = true;
                                }
                            }
                            Some(HotspotAction::IpcRegion { command }) => {
                                ipc_region = Some(command);
                            }
                            _ => {}
                        }
                    }
                }
                PanelContent::FileSet(file_set) => {
                    if left_button {
                        match file_set.buffer.hotspot_at(m.x, m.y) {
                            Some(HotspotAction::FileSetEntry(index)) => {
                                if m.ctrl || m.shift {
                                    file_set.click_row(index, m.ctrl, m.shift);
                                } else if index < file_set.paths.len() {
                                    file_set.click_row(index, false, false);
                                    activate_file_view = true;
                                }
                            }
                            Some(HotspotAction::IpcRegion { command }) => {
                                ipc_region = Some(command);
                            }
                            _ => {}
                        }
                    }
                }
                PanelContent::Help(help) => {
                    if left_button {
                        match help.buffer.hotspot_at(m.x, m.y) {
                            Some(HotspotAction::HelpEntry(index)) => {
                                help.set_selection(index);
                                if m.clicks >= 2
                                    && let Some(name) = help.selected_name()
                                {
                                    help_execute = Some((name, help.target_context.clone()));
                                }
                            }
                            Some(HotspotAction::IpcRegion { command }) => {
                                ipc_region = Some(command);
                            }
                            _ => {}
                        }
                    }
                }
                PanelContent::Output(output) => {
                    if left_button
                        && let Some(HotspotAction::IpcRegion { command }) =
                            output.buffer.hotspot_at(m.x, m.y)
                    {
                        ipc_region = Some(command);
                    }
                }
                PanelContent::Preview(_) => {}
                PanelContent::Properties(_) => {}
                PanelContent::Compare(compare) => {
                    if left_button
                        && let Some(HotspotAction::CompareRow(index)) =
                            compare.buffer.hotspot_at(m.x, m.y)
                    {
                        compare.set_cursor_entry(index);
                    }
                }
                PanelContent::OperationPlan(plan) => {
                    if left_button
                        && let Some(HotspotAction::OperationPlanRow(index)) =
                            plan.buffer.hotspot_at(m.x, m.y)
                    {
                        plan.click_row(index, m.ctrl, m.shift);
                    }
                }
                PanelContent::Places(places) => {
                    if left_button
                        && let Some(HotspotAction::DirectoryPath(path)) =
                            places.buffer.hotspot_at(m.x, m.y)
                    {
                        navigated_place = Some(path);
                    }
                }
                PanelContent::Terminal(terminal) => {
                    let _ = terminal.handle_mouse(m, geom.content, mouse_left, mouse_right);
                    terminal_drag_kind = terminal.pointer_drag_kind();
                }
            }
        }
        if terminal_drag_kind.is_some() {
            self.update_terminal_pointer_feedback(pid, terminal_drag_kind);
        }
        if let Some(path) = navigated_path {
            self.workspace.note_directory_visit(&path);
            self.set_status(format!("Directory: {}", path.display()));
        }
        if let Some(path) = navigated_place {
            if self
                .workspace
                .replace_places_with_directory(pid, path.clone())
            {
                self.workspace.note_directory_visit(&path);
                self.set_status(format!("Directory: {}", path.display()));
            } else {
                self.set_error(format!("cannot open place: {}", path.display()));
            }
        }
        if let Some(pid) = edit_path_panel {
            self.open_path_prompt(pid);
        }
        if handle_edit
            && let Some(panel) = self.workspace.panel_mut(pid)
            && let PanelContent::Editor(ed) = &mut panel.content
        {
            ed.buffer.handle_mouse_edit(m, ctx.ticks());
        }
        if handle_repl_input
            && let Some(panel) = self.workspace.panel_mut(pid)
            && let PanelContent::Repl(repl) = &mut panel.content
        {
            repl.input.handle_mouse_edit(m, ctx.ticks());
        }
        if let Some(paths) = pending_paths
            && !paths.is_empty()
        {
            self.pending_file_drag = Some(PendingFileDrag {
                panel: pid,
                start: (m.x, m.y),
                sources: paths,
                gesture,
            });
        }
        if let Some(command) = ipc_region {
            self.ipc_events.push(IpcEvent::RegionActivated {
                panel: pid.0,
                command: command.clone(),
            });
            let context = self
                .workspace
                .context_for_panel(pid)
                .unwrap_or(InvocationContext::Global);
            if let Err(err) =
                self.dispatch_action(ActionRequest::new(command, context, ActionSource::Mouse))
            {
                self.set_error(err);
            }
        }
        if activate_file_view && let Err(err) = self.activate_file_view(pid) {
            self.set_error(err);
        }
        if let Some((name, target_context)) = help_execute
            && let Err(err) = self.dispatch_action(ActionRequest::new(
                name,
                target_context,
                ActionSource::Mouse,
            ))
        {
            self.set_error(err);
        }
        if let Some((id, action)) = task_action {
            match action {
                TaskHotspot::Cancel => {
                    if self.tasks.cancel(id) {
                        self.set_status(format!("Cancelling task #{id}"));
                    }
                }
                TaskHotspot::Pause => {
                    if self.tasks.set_paused(id, true) {
                        self.set_status(format!("Paused task #{id}"));
                    }
                }
                TaskHotspot::Resume => {
                    if self.tasks.set_paused(id, false) {
                        self.set_status(format!("Resumed task #{id}"));
                    }
                }
            }
            self.workspace.update_task_panels(&self.tasks.snapshot());
        }
        if open_cursor && let Err(err) = self.open_directory_cursor(pid) {
            self.set_error(err);
        }
    }

    pub(super) fn set_drag_feedback(
        &mut self,
        message: String,
        anchor: DragAnchor,
        tone: DragTone,
    ) {
        self.set_status(message.clone());
        self.drag_feedback = Some(DragFeedback {
            message,
            anchor,
            tone,
        });
        self.hover_hint = None;
    }

    pub(super) fn panel_title(&self, id: PanelId) -> String {
        self.workspace
            .panel(id)
            .map(|panel| panel.title())
            .unwrap_or_else(|| "panel".into())
    }

    pub(super) fn begin_panel_drag(
        &mut self,
        geom: PanelGeometry,
        layout: &WorkspaceLayout,
        m: MouseEvent,
    ) {
        let Some((ci, pi)) = self.workspace.panel_location(geom.id) else {
            return;
        };
        let source_column = self.workspace.columns[ci].id;
        let snapshot = self.workspace.snapshot_layout();
        self.drag = Some(DragState::PanelDrag {
            panel: geom.id,
            source_column,
            source_index: pi,
            start_x: m.x,
            start_y: m.y,
            snapshot,
            start_geometry: layout.clone(),
        });
        self.focus_panel(geom.id, layout);
        let title = self.panel_title(geom.id);
        let message = format!(
            "MOVE PANEL '{title}' — drag to reorder/resize · release to apply · Esc cancels"
        );
        self.set_drag_feedback(message, DragAnchor::Panel(geom.id), DragTone::Focus);
    }

    pub(super) fn begin_panel_swap(
        &mut self,
        geom: PanelGeometry,
        layout: &WorkspaceLayout,
        m: MouseEvent,
    ) {
        let Some((ci, _)) = self.workspace.panel_location(geom.id) else {
            return;
        };
        let column = self.workspace.columns[ci].id;
        self.drag = Some(DragState::PanelSwap {
            panel: geom.id,
            column,
            snapshot: self.workspace.snapshot_layout(),
            start_geometry: layout.clone(),
        });
        self.focus_panel(geom.id, layout);
        let _ = m;
        let title = self.panel_title(geom.id);
        let message = format!(
            "SWAP PANEL '{title}' — right-drag onto another panel · release to swap · Esc cancels"
        );
        self.set_drag_feedback(message, DragAnchor::Panel(geom.id), DragTone::Focus);
    }

    pub(super) fn begin_panel_balance(&mut self, geom: PanelGeometry, layout: &WorkspaceLayout) {
        let Some((ci, _)) = self.workspace.panel_location(geom.id) else {
            return;
        };
        let column = self.workspace.columns[ci].id;
        self.drag = Some(DragState::PanelBalance { column });
        self.focus_panel(geom.id, layout);
        let message = format!(
            "BALANCE PANEL HEIGHTS in Column {} · release both buttons · Esc cancels",
            ci + 1
        );
        self.set_drag_feedback(message, DragAnchor::Column(column), DragTone::Focus);
    }

    pub(super) fn preview_column_move(
        &mut self,
        column: ColumnId,
        start_geometry: &WorkspaceLayout,
        x: u16,
    ) {
        let target = start_geometry
            .columns
            .iter()
            .position(|col| x < col.rect.right())
            .unwrap_or_else(|| start_geometry.columns.len().saturating_sub(1));
        if self.workspace.move_column(column, target) {
            self.workspace.active_column = Some(column);
            let position = self
                .workspace
                .column_index(column)
                .map(|index| index + 1)
                .unwrap_or(target + 1);
            let total = self.workspace.columns.len();
            let message = format!(
                "REORDER COLUMN → Position {position} of {total} · release to apply · Esc cancels"
            );
            self.set_drag_feedback(message, DragAnchor::Column(column), DragTone::Focus);
        }
    }

    pub(super) fn preview_panel_swap(
        &mut self,
        panel: PanelId,
        snapshot: &WorkspaceSnapshot,
        start_geometry: &WorkspaceLayout,
        (px, py): (u16, u16),
    ) {
        self.workspace.restore_layout(snapshot);
        let Some(target) = start_geometry.panel_at(px, py) else {
            let title = self.panel_title(panel);
            let message = format!(
                "SWAP PANEL '{title}' → hover another panel · release to swap · Esc cancels"
            );
            self.set_drag_feedback(message, DragAnchor::Panel(panel), DragTone::Focus);
            return;
        };
        if target.id != panel && self.workspace.swap_panels(panel, target.id) {
            let source_title = self.panel_title(panel);
            let target_title = self.panel_title(target.id);
            let message = format!(
                "SWAP PANEL '{source_title}' ↔ '{target_title}' · release to swap · Esc cancels"
            );
            self.set_drag_feedback(message, DragAnchor::Panel(target.id), DragTone::Focus);
        } else {
            let title = self.panel_title(panel);
            let message = format!(
                "SWAP PANEL '{title}' → hover another panel · release to swap · Esc cancels"
            );
            self.set_drag_feedback(message, DragAnchor::Panel(panel), DragTone::Focus);
        }
    }

    pub(super) fn handle_drag_mouse(&mut self, ctx: &mut dyn AppContext, m: MouseEvent) {
        let gesture = self.drag_gesture();
        let release_all = self.drag_buttons_released();
        let Some(mut drag) = self.drag.take() else {
            return;
        };
        match &mut drag {
            DragState::ColumnResize {
                index,
                source_column: _,
                direction,
                start_x,
                start_weights,
                workspace_width,
            } => {
                let delta = (i32::from(m.x) - i32::from(*start_x)) * *direction;
                match m.kind {
                    MouseKind::Drag(MouseButton::Left)
                    | MouseKind::Drag(MouseButton::Right)
                    | MouseKind::Move => {
                        self.workspace.resize_column_divider(
                            *index,
                            start_weights,
                            delta,
                            *workspace_width,
                        );
                        if let Some(column) = self.workspace.columns.get(*index) {
                            let total: f32 = self
                                .workspace
                                .columns
                                .iter()
                                .map(|column| column.weight.max(0.05))
                                .sum();
                            let percent = if total > 0.0 {
                                (column.weight.max(0.05) / total * 100.0).round() as i32
                            } else {
                                0
                            };
                            let message = format!(
                                "RESIZE COLUMN → {percent}% width · release to apply · Esc cancels"
                            );
                            self.set_drag_feedback(
                                message,
                                DragAnchor::Column(column.id),
                                DragTone::Focus,
                            );
                        }
                        self.drag = Some(drag);
                    }
                    MouseKind::Down(MouseButton::Left) | MouseKind::Down(MouseButton::Right) => {
                        if gesture == DragGesture::Both {
                            self.workspace.restore_column_weights(start_weights);
                            self.drag = Some(DragState::ColumnBalance);
                            let message =
                                "BALANCE COLUMN WIDTHS · release both buttons · Esc cancels";
                            self.set_drag_feedback(
                                message.into(),
                                DragAnchor::Footer,
                                DragTone::Focus,
                            );
                        } else {
                            self.drag = Some(drag);
                        }
                    }
                    MouseKind::Up(MouseButton::Left)
                    | MouseKind::Up(MouseButton::Right)
                    | MouseKind::Up(MouseButton::Middle)
                        if release_all =>
                    {
                        self.drag_feedback = None;
                        self.set_status("Column resized");
                        ctx.reset_cursor();
                    }
                    MouseKind::Up(_) => {
                        self.drag = Some(drag);
                    }
                    _ => {
                        self.drag = Some(drag);
                    }
                }
            }
            DragState::ColumnMove {
                column,
                start_order,
                start_geometry,
            } => match m.kind {
                MouseKind::Drag(MouseButton::Left)
                | MouseKind::Drag(MouseButton::Right)
                | MouseKind::Move => {
                    self.preview_column_move(*column, start_geometry, m.x);
                    self.drag = Some(drag);
                }
                MouseKind::Down(MouseButton::Left) | MouseKind::Down(MouseButton::Right) => {
                    if gesture == DragGesture::Both {
                        self.workspace.restore_column_order(start_order);
                        self.drag = Some(DragState::ColumnBalance);
                        let message = "BALANCE COLUMN WIDTHS · release both buttons · Esc cancels";
                        self.set_drag_feedback(message.into(), DragAnchor::Footer, DragTone::Focus);
                    } else {
                        self.drag = Some(drag);
                    }
                }
                MouseKind::Up(MouseButton::Left)
                | MouseKind::Up(MouseButton::Right)
                | MouseKind::Up(MouseButton::Middle)
                    if release_all =>
                {
                    self.drag_feedback = None;
                    self.set_status("Column reordered");
                    ctx.reset_cursor();
                }
                MouseKind::Up(_) => {
                    self.drag = Some(drag);
                }
                _ => {
                    self.drag = Some(drag);
                }
            },
            DragState::ColumnBalance => match m.kind {
                MouseKind::Down(MouseButton::Left) | MouseKind::Down(MouseButton::Right) => {
                    self.drag = Some(drag);
                }
                MouseKind::Up(MouseButton::Left)
                | MouseKind::Up(MouseButton::Right)
                | MouseKind::Up(MouseButton::Middle)
                    if release_all =>
                {
                    self.workspace.equalize_columns();
                    self.drag_feedback = None;
                    self.set_status("Balanced column widths");
                    ctx.reset_cursor();
                }
                MouseKind::Up(_) => {
                    self.drag = Some(drag);
                }
                _ => {
                    self.drag = Some(drag);
                }
            },
            DragState::PanelDrag {
                panel,
                source_column,
                source_index,
                start_x,
                start_y,
                snapshot,
                start_geometry,
            } => match m.kind {
                MouseKind::Drag(MouseButton::Left)
                | MouseKind::Drag(MouseButton::Right)
                | MouseKind::Move => {
                    self.preview_panel_drag(
                        *panel,
                        *source_column,
                        *source_index,
                        (*start_x, *start_y),
                        snapshot,
                        start_geometry,
                        (m.x, m.y),
                    );
                    self.drag = Some(drag);
                }
                MouseKind::Down(MouseButton::Left) | MouseKind::Down(MouseButton::Right) => {
                    if gesture == DragGesture::Both {
                        let column = *source_column;
                        let snapshot = snapshot.clone();
                        self.workspace.restore_layout(&snapshot);
                        self.drag = Some(DragState::PanelBalance { column });
                        let column_number = self
                            .workspace
                            .column_index(column)
                            .map(|index| index + 1)
                            .unwrap_or(0);
                        let message = format!(
                            "BALANCE PANEL HEIGHTS in Column {column_number} · release both buttons · Esc cancels"
                        );
                        self.set_drag_feedback(
                            message,
                            DragAnchor::Column(column),
                            DragTone::Focus,
                        );
                    } else {
                        self.drag = Some(drag);
                    }
                }
                MouseKind::Up(MouseButton::Left)
                | MouseKind::Up(MouseButton::Right)
                | MouseKind::Up(MouseButton::Middle)
                    if release_all =>
                {
                    self.drag_feedback = None;
                    self.set_status("Panel layout updated");
                    ctx.reset_cursor();
                }
                MouseKind::Up(_) => {
                    self.drag = Some(drag);
                }
                _ => {
                    self.drag = Some(drag);
                }
            },
            DragState::PanelSwap {
                panel,
                column,
                snapshot,
                start_geometry,
            } => match m.kind {
                MouseKind::Drag(MouseButton::Left)
                | MouseKind::Drag(MouseButton::Right)
                | MouseKind::Move => {
                    self.preview_panel_swap(*panel, snapshot, start_geometry, (m.x, m.y));
                    self.drag = Some(drag);
                }
                MouseKind::Down(MouseButton::Left) | MouseKind::Down(MouseButton::Right) => {
                    if gesture == DragGesture::Both {
                        let column = *column;
                        let snapshot = snapshot.clone();
                        self.workspace.restore_layout(&snapshot);
                        self.drag = Some(DragState::PanelBalance { column });
                        let column_number = self
                            .workspace
                            .column_index(column)
                            .map(|index| index + 1)
                            .unwrap_or(0);
                        let message = format!(
                            "BALANCE PANEL HEIGHTS in Column {column_number} · release both buttons · Esc cancels"
                        );
                        self.set_drag_feedback(
                            message,
                            DragAnchor::Column(column),
                            DragTone::Focus,
                        );
                    } else {
                        self.drag = Some(drag);
                    }
                }
                MouseKind::Up(MouseButton::Left)
                | MouseKind::Up(MouseButton::Right)
                | MouseKind::Up(MouseButton::Middle)
                    if release_all =>
                {
                    self.drag_feedback = None;
                    self.set_status("Panels swapped");
                    ctx.reset_cursor();
                }
                MouseKind::Up(_) => {
                    self.drag = Some(drag);
                }
                _ => {
                    self.drag = Some(drag);
                }
            },
            DragState::PanelBalance { column } => match m.kind {
                MouseKind::Down(MouseButton::Left) | MouseKind::Down(MouseButton::Right) => {
                    self.drag = Some(drag);
                }
                MouseKind::Up(MouseButton::Left)
                | MouseKind::Up(MouseButton::Right)
                | MouseKind::Up(MouseButton::Middle)
                    if release_all =>
                {
                    self.workspace.equalize_panels(*column);
                    self.drag_feedback = None;
                    self.set_status("Balanced panel heights");
                    ctx.reset_cursor();
                }
                MouseKind::Up(_) => {
                    self.drag = Some(drag);
                }
                _ => {
                    self.drag = Some(drag);
                }
            },
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn preview_panel_drag(
        &mut self,
        panel: PanelId,
        source_column: ColumnId,
        source_index: usize,
        (start_x, start_y): (u16, u16),
        snapshot: &WorkspaceSnapshot,
        start_geometry: &WorkspaceLayout,
        (px, py): (u16, u16),
    ) {
        self.workspace.restore_layout(snapshot);
        let title = self.panel_title(panel);
        let Some(target_col_geom) = start_geometry.column_at_x(px) else {
            let message = format!(
                "MOVE PANEL '{title}' → outside columns; release to keep original · Esc cancels"
            );
            self.set_drag_feedback(message, DragAnchor::Panel(panel), DragTone::Warning);
            return;
        };
        let target_column = target_col_geom.id;
        // Find the panel under/near the pointer in the start geometry.
        if target_column != source_column {
            let target_slots = &target_col_geom.panels;
            let mut insert_index = target_slots.len();
            for (i, slot) in target_slots.iter().enumerate() {
                let mid = slot.rect.y + slot.rect.h / 2;
                if py < mid {
                    insert_index = i;
                    break;
                }
            }
            self.workspace
                .move_panel(panel, target_column, insert_index);
            if let Some((ci, pi)) = self.workspace.panel_location(panel) {
                let total = self.workspace.columns[ci].panels.len();
                let message = format!(
                    "MOVE PANEL '{title}' → Column {} · Slot {}/{} · release to apply · Esc cancels",
                    ci + 1,
                    pi + 1,
                    total
                );
                self.set_drag_feedback(message, DragAnchor::Panel(panel), DragTone::Focus);
            }
            return;
        }
        // Same column: compute insertion index in the remaining panels.
        let source_col_geom = start_geometry.column(source_column);
        if let Some(col_geom) = source_col_geom {
            let mut rem_index = 0usize;
            for (i, slot) in col_geom.panels.iter().enumerate() {
                if i == source_index {
                    continue;
                }
                let mid = slot.rect.y + slot.rect.h / 2;
                if py >= mid {
                    rem_index += 1;
                } else {
                    break;
                }
            }
            if rem_index != source_index {
                let pass_index = if rem_index >= source_index {
                    rem_index + 1
                } else {
                    rem_index
                };
                self.workspace.move_panel(panel, source_column, pass_index);
                if let Some((ci, pi)) = self.workspace.panel_location(panel) {
                    let total = self.workspace.columns[ci].panels.len();
                    let message = format!(
                        "MOVE PANEL '{title}' → Column {} · Slot {}/{} · release to apply · Esc cancels",
                        ci + 1,
                        pi + 1,
                        total
                    );
                    self.set_drag_feedback(message, DragAnchor::Panel(panel), DragTone::Focus);
                }
                return;
            }
            // Pointer is still inside this panel's slot: left-drag adjusts
            // the boundary above the panel (when there is one), matching the
            // original resize-stack grip behavior.
            if source_index > 0 {
                let delta = i32::from(py) - i32::from(start_y);
                self.workspace.resize_panel_boundary(
                    source_column,
                    source_index,
                    delta,
                    col_geom.body.h,
                );
                let column_number = self
                    .workspace
                    .column_index(source_column)
                    .map(|index| index + 1)
                    .unwrap_or(0);
                let weights = self.workspace.column_panel_weights(source_column);
                let upper = weights.get(source_index - 1).copied().unwrap_or(0);
                let lower = weights.get(source_index).copied().unwrap_or(0);
                let message = format!(
                    "RESIZE PANEL STACK in Column {column_number} → {upper}:{lower} rows · release to apply · Esc cancels"
                );
                self.set_drag_feedback(message, DragAnchor::Panel(panel), DragTone::Focus);
            } else {
                let _ = start_x;
                if let Some((ci, pi)) = self.workspace.panel_location(panel) {
                    let total = self.workspace.columns[ci].panels.len();
                    let message = format!(
                        "MOVE PANEL '{title}' → Column {} · Slot {}/{} · release to apply · Esc cancels",
                        ci + 1,
                        pi + 1,
                        total
                    );
                    self.set_drag_feedback(message, DragAnchor::Panel(panel), DragTone::Focus);
                }
            }
        }
    }

    pub(super) fn handle_paste(&mut self, ctx: &mut dyn AppContext, text: String) {
        if let Some(Modal::Prompt { input, error, .. }) = self.modal.as_mut() {
            if input.paste_text(&text) {
                *error = None;
            }
            return;
        }
        if let Some(Modal::QuickPick(state)) = self.modal.as_mut() {
            if state.input.paste_text(&text) {
                state.refresh_filtered(true);
            }
            return;
        }
        if self.modal.is_some() {
            return;
        }
        if let Some(target) = self.workspace.focus_command
            && self.mode == CommandMode::Edit
        {
            if let Some(buffer) = self.workspace.command_buffer_mut(target) {
                buffer.paste_text(&text);
            }
            self.refresh_command_annotations();
            return;
        }
        let Some(pid) = self.workspace.focus_panel else {
            return;
        };
        if matches!(
            self.workspace.panel(pid).map(|p| &p.content),
            Some(PanelContent::Terminal(_))
        ) {
            if let Some(panel) = self.workspace.panel_mut(pid)
                && let PanelContent::Terminal(terminal) = &mut panel.content
            {
                terminal.paste(&text);
            }
            self.ticks = ctx.ticks();
            return;
        }
        if matches!(
            self.workspace.panel(pid).map(|p| &p.content),
            Some(PanelContent::Directory(_))
        ) && self.file_clipboard.is_some()
        {
            if let Err(err) = self.paste_file_clipboard(pid) {
                self.set_error(err);
            }
            return;
        }
        let mut handled_repl = false;
        if let Some(panel) = self.workspace.panel_mut(pid) {
            match &mut panel.content {
                PanelContent::Directory(dir) => {
                    if let Some(edit) = &mut dir.edit {
                        edit.buffer.paste_text(&text);
                    }
                }
                PanelContent::Editor(ed) => {
                    ed.buffer.paste_text(&text);
                }
                PanelContent::Repl(repl) => {
                    repl.input.paste_text(&text);
                    handled_repl = true;
                }
                _ => {}
            }
        }
        if handled_repl {
            self.refresh_repl_completion(pid, false);
        }
        self.ticks = ctx.ticks();
    }
}
