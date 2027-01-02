use super::*;

impl EngawaApp {
    pub(super) fn handle_mouse(&mut self, ctx: &mut dyn AppContext, m: MouseEvent) {
        self.ticks = ctx.ticks();
        match m.kind {
            MouseKind::Down(MouseButton::Left) => self.mouse_buttons |= MOUSE_LEFT,
            MouseKind::Down(MouseButton::Right) => self.mouse_buttons |= MOUSE_RIGHT,
            MouseKind::Down(MouseButton::Middle) => self.mouse_buttons |= MOUSE_MIDDLE,
            MouseKind::Up(MouseButton::Left) => self.mouse_buttons &= !MOUSE_LEFT,
            MouseKind::Up(MouseButton::Right) => self.mouse_buttons &= !MOUSE_RIGHT,
            MouseKind::Up(MouseButton::Middle) => self.mouse_buttons &= !MOUSE_MIDDLE,
            _ => {}
        }
        let modal_kind = match self.modal.as_ref() {
            Some(Modal::Prompt { .. }) => 1,
            Some(Modal::Confirm { .. }) => 2,
            Some(Modal::QuickPick(_)) => 3,
            None => 0,
        };
        if modal_kind != 0 {
            self.repl_completion = None;
            let width = ctx.width();
            let height = ctx.height();
            if modal_kind == 1 {
                if matches!(m.kind, MouseKind::Down(MouseButton::Left)) {
                    let (trect, _) = modal_geometry(width, height);
                    let input_y = trect.y + 3;
                    if m.y == input_y
                        && let Some(Modal::Prompt { input, .. }) = self.modal.as_mut()
                    {
                        input.cursor_from_screen(m.x, m.y);
                    }
                }
            } else if modal_kind == 3 {
                if matches!(m.kind, MouseKind::Down(MouseButton::Left)) {
                    let rect = quick_pick_rect(width, height);
                    let input_rect = quick_pick_input_rect(rect);
                    let list_rect = quick_pick_list_rect(rect);
                    if input_rect.contains(m.x, m.y) {
                        if let Some(Modal::QuickPick(state)) = self.modal.as_mut() {
                            state.input.cursor_from_screen(m.x, m.y);
                        }
                    } else if list_rect.contains(m.x, m.y) {
                        let row = usize::from(m.y.saturating_sub(list_rect.y));
                        let mut submit = false;
                        if let Some(Modal::QuickPick(state)) = self.modal.as_mut() {
                            let start = state.visible_start(list_rect.h as usize);
                            let index = start + row;
                            if index < state.filtered.len() {
                                state.set_selection(index);
                                submit = m.clicks >= 2;
                            }
                        }
                        if submit {
                            self.submit_quick_pick();
                        }
                    }
                }
            } else if matches!(m.kind, MouseKind::Down(MouseButton::Left)) {
                let allow_skip = matches!(
                    self.modal.as_ref(),
                    Some(Modal::Confirm {
                        allow_skip: true,
                        ..
                    })
                );
                let (mrect, _, _) = modal_confirm_rects(width, height);
                let (yes, skip, no) = confirm_button_rects(mrect, allow_skip);
                if yes.contains(m.x, m.y) {
                    self.submit_confirm(ctx, false);
                } else if skip.is_some_and(|r| r.contains(m.x, m.y)) {
                    self.submit_confirm(ctx, true);
                } else if no.contains(m.x, m.y) {
                    self.modal = None;
                }
            }
            return;
        }
        if self.command_completion.is_some() && matches!(m.kind, MouseKind::Down(MouseButton::Left))
        {
            let layout = self.layout(ctx);
            if self.click_command_completion(&layout, ctx.width(), ctx.height(), m) {
                return;
            }
        }
        if self.inline_rename.is_some()
            && matches!(
                m.kind,
                MouseKind::Down(MouseButton::Left)
                    | MouseKind::Down(MouseButton::Right)
                    | MouseKind::Down(MouseButton::Middle)
            )
        {
            self.inline_rename = None;
        }
        if self.drag.is_some() {
            self.handle_drag_mouse(ctx, m);
            return;
        }
        if let Some(drag) = self.scroll_drag {
            match m.kind {
                MouseKind::Drag(MouseButton::Left) | MouseKind::Move => {
                    let mut row = 0usize;
                    if let Some(buffer) = self.scroll_buffer_mut(&drag) {
                        buffer.scrollbar_drag_to_frac(m.fy(), drag.grab);
                        row = buffer.view_row();
                    }
                    self.drag_feedback = Some(DragFeedback {
                        message: format!(
                            "SCROLLBAR DRAG — view row {row} · release to finish · Esc cancels"
                        ),
                        anchor: DragAnchor::Panel(drag.panel),
                        tone: DragTone::Focus,
                    });
                    ctx.set_cursor(PointerShape::ResizeVertical);
                    return;
                }
                MouseKind::Up(_) => {
                    if self.drag_buttons_released() {
                        self.scroll_drag = None;
                        self.drag_feedback = None;
                        ctx.reset_cursor();
                        let layout = self.layout(ctx);
                        let hover = self
                            .scrollbar_target_at(&layout, m.x, m.fy())
                            .map(|(panel, target, _)| (panel, target));
                        self.set_hovered_scrollbar(hover);
                    }
                    return;
                }
                MouseKind::Down(_) => return,
                _ => {}
            }
        }
        let layout = self.layout(ctx);
        let (left, right) = self.mouse_left_right();
        if !matches!(
            m.kind,
            MouseKind::Down(MouseButton::Left)
                | MouseKind::Down(MouseButton::Right)
                | MouseKind::Down(MouseButton::Middle)
                | MouseKind::ScrollUp
                | MouseKind::ScrollDown
        ) && let Some(pid) = self.workspace.focus_panel
            && let Some(geom) = layout.panel(pid)
            && (geom.content.contains(m.x, m.y) || !matches!(m.kind, MouseKind::Move))
        {
            let mut terminal_drag_kind = None;
            let mut handled_terminal = false;
            if let Some(panel) = self.workspace.panel_mut(pid)
                && let PanelContent::Terminal(terminal) = &mut panel.content
            {
                terminal.handle_mouse(m, geom.content, left, right);
                terminal_drag_kind = terminal.pointer_drag_kind();
                handled_terminal = true;
            }
            if handled_terminal {
                if matches!(m.kind, MouseKind::Move) {
                    self.update_directory_path_hover(&layout, None);
                    self.update_directory_entry_hover(&layout, None);
                }
                self.update_terminal_pointer_feedback(pid, terminal_drag_kind);
                return;
            }
        }
        if self.handle_text_drag_mouse(ctx, &layout, m) {
            return;
        }
        let gesture = self.drag_gesture();
        if self.file_drag.is_some() || self.pending_file_drag.is_some() {
            match m.kind {
                MouseKind::Drag(MouseButton::Left)
                | MouseKind::Drag(MouseButton::Right)
                | MouseKind::Drag(MouseButton::Middle) => {
                    if let Some(pending) = self.pending_file_drag.as_mut() {
                        pending.gesture = gesture;
                    }
                    if self.file_drag.is_none()
                        && let Some(pending) = self.pending_file_drag.take()
                    {
                        let dx = i32::from(m.x).abs_diff(i32::from(pending.start.0));
                        let dy = i32::from(m.y).abs_diff(i32::from(pending.start.1));
                        if dx + dy >= 2 {
                            self.file_drag = Some(FileDragState {
                                source_panel: pending.panel,
                                sources: pending.sources,
                                hover_drop: None,
                                gesture: pending.gesture,
                            });
                        } else {
                            self.pending_file_drag = Some(pending);
                        }
                    }
                    if let Some(drag) = self.file_drag.as_mut() {
                        drag.gesture = gesture;
                    }
                    if self.file_drag.is_some() {
                        let layout = self.layout(ctx);
                        self.update_file_drag(&layout, m);
                        return;
                    }
                }
                MouseKind::Move => {
                    if self.file_drag.is_some() {
                        let layout = self.layout(ctx);
                        self.update_file_drag(&layout, m);
                        return;
                    }
                }
                MouseKind::Up(MouseButton::Left)
                | MouseKind::Up(MouseButton::Right)
                | MouseKind::Up(MouseButton::Middle) => {
                    if self.mouse_buttons & (MOUSE_LEFT | MOUSE_RIGHT | MOUSE_MIDDLE) != 0 {
                        return;
                    }
                    let layout = self.layout(ctx);
                    self.finish_file_drag(&layout, m);
                    self.pending_file_drag = None;
                    ctx.reset_cursor();
                    return;
                }
                MouseKind::Down(MouseButton::Left)
                | MouseKind::Down(MouseButton::Right)
                | MouseKind::Down(MouseButton::Middle) => {
                    if let Some(pending) = self.pending_file_drag.as_mut() {
                        pending.gesture = gesture;
                    }
                    if let Some(drag) = self.file_drag.as_mut() {
                        drag.gesture = gesture;
                        let layout = self.layout(ctx);
                        self.update_file_drag(&layout, m);
                    }
                    return;
                }
                _ => {}
            }
        }
        let layout = self.layout(ctx);
        match m.kind {
            MouseKind::Down(MouseButton::Left)
            | MouseKind::Down(MouseButton::Right)
            | MouseKind::Down(MouseButton::Middle) => {
                let primary = matches!(m.kind, MouseKind::Down(MouseButton::Left));
                if primary
                    && let Some((pid, target, grab)) =
                        self.scrollbar_target_at(&layout, m.x, m.fy())
                {
                    self.focus_panel(pid, &layout);
                    let mut state = ScrollDragState {
                        panel: pid,
                        target,
                        grab,
                        start_row: 0,
                    };
                    let mut row = 0usize;
                    if let Some(buffer) = self.scroll_buffer_mut(&state) {
                        state.start_row = buffer.view_row();
                        buffer.scrollbar_drag_to_frac(m.fy(), grab);
                        row = buffer.view_row();
                    }
                    self.scroll_drag = Some(state);
                    self.set_hovered_scrollbar(Some((pid, target)));
                    self.drag_feedback = Some(DragFeedback {
                        message: format!(
                            "SCROLLBAR DRAG — view row {row} · release to finish · Esc cancels"
                        ),
                        anchor: DragAnchor::Panel(pid),
                        tone: DragTone::Focus,
                    });
                    ctx.set_cursor(PointerShape::ResizeVertical);
                    return;
                }
                if primary && layout.mode_button.contains(m.x, m.y) {
                    self.mode.toggle();
                    if self.mode == CommandMode::Use {
                        self.workspace.focus_command = None;
                    }
                    self.refresh_command_annotations();
                    self.set_status(match self.mode {
                        CommandMode::Edit => "Command bars: EDIT mode",
                        CommandMode::Use => "Command bars: USE mode",
                    });
                    return;
                }
                // Panel drag squares take precedence over the column grip.
                if let Some(geom) = layout.grip_at(m.x, m.y) {
                    // Double-click maximizes/restores; middle-click toggles the
                    // compact title-bar-only Collapsed state.
                    if primary && m.clicks >= 2 {
                        if let Err(err) = self.toggle_panel_state_action(geom.id, true) {
                            self.set_error(err);
                        }
                        return;
                    }
                    if matches!(m.kind, MouseKind::Down(MouseButton::Middle)) {
                        if let Err(err) = self.toggle_panel_state_action(geom.id, false) {
                            self.set_error(err);
                        }
                        return;
                    }
                    match gesture {
                        DragGesture::Left => self.begin_panel_drag(geom, &layout, m),
                        DragGesture::Right => self.begin_panel_swap(geom, &layout, m),
                        DragGesture::Both => self.begin_panel_balance(geom, &layout),
                        DragGesture::Middle => {}
                    }
                    return;
                }
                if let Some(column) = layout.column_grip_at(m.x, m.y)
                    && self.workspace.columns.len() > 1
                {
                    match gesture {
                        DragGesture::Left => {
                            let last = self.workspace.columns.len().saturating_sub(1);
                            let index = column.index.min(last.saturating_sub(1));
                            let direction = if column.index == last { -1 } else { 1 };
                            self.drag = Some(DragState::ColumnResize {
                                index,
                                source_column: column.id,
                                direction,
                                start_x: m.x,
                                start_weights: self.workspace.column_weights(),
                                workspace_width: layout.workspace.w,
                            });
                            let message = format!(
                                "RESIZE COLUMN {} → drag divider · release to apply · Esc cancels",
                                column.index + 1
                            );
                            self.set_drag_feedback(
                                message,
                                DragAnchor::Column(column.id),
                                DragTone::Focus,
                            );
                            ctx.set_cursor(PointerShape::ResizeHorizontal);
                        }
                        DragGesture::Right => {
                            self.drag = Some(DragState::ColumnMove {
                                column: column.id,
                                start_order: self.workspace.column_order(),
                                start_geometry: layout.clone(),
                            });
                            ctx.set_cursor(PointerShape::ResizeAll);
                            let message = format!(
                                "REORDER COLUMN {} → drag left/right · release to apply · Esc cancels",
                                column.index + 1
                            );
                            self.set_drag_feedback(
                                message,
                                DragAnchor::Column(column.id),
                                DragTone::Focus,
                            );
                        }
                        DragGesture::Both => {
                            self.drag = Some(DragState::ColumnBalance);
                            let message =
                                "BALANCE COLUMN WIDTHS · release both buttons · Esc cancels";
                            self.set_drag_feedback(
                                message.into(),
                                DragAnchor::Footer,
                                DragTone::Focus,
                            );
                        }
                        DragGesture::Middle => {}
                    }
                    return;
                }
                if let Some((hit, _)) = layout.command_bar_at(m.x, m.y) {
                    if !primary {
                        return;
                    }
                    let target = Workspace::command_target_from_hit(hit);
                    match self.mode {
                        CommandMode::Edit => {
                            self.focus_command_bar(target);
                            if let Some(buffer) = self.workspace.command_buffer_mut(target) {
                                buffer.cursor_from_screen(m.x, m.y);
                                buffer.touch(self.ticks);
                            }
                        }
                        CommandMode::Use => {
                            let hotspot = self
                                .workspace
                                .command_buffer(target)
                                .and_then(|b| b.hotspot_at(m.x, m.y));
                            if let Some(HotspotAction::Command { name }) = hotspot {
                                self.handle_invoke(target, &name);
                            } else if let Some(buffer) = self.workspace.command_buffer_mut(target) {
                                // Clicking whitespace still indicates the
                                // command bar's level target for status.
                                let _ = buffer;
                            }
                        }
                    }
                    return;
                }
                if let Some(geom) = layout.panel_at(m.x, m.y) {
                    self.focus_panel(geom.id, &layout);
                    if geom.content.contains(m.x, m.y) {
                        self.handle_panel_mouse(ctx, geom, m);
                    }
                    return;
                }
                if primary && let Some(col) = layout.column_at_x(m.x) {
                    self.workspace.active_column = Some(col.id);
                    self.workspace.focus_panel = None;
                    self.workspace.focus_command = None;
                }
            }
            MouseKind::Move => {
                self.update_hover_cursor(ctx, &layout, m);
            }
            MouseKind::ScrollUp | MouseKind::ScrollDown => {
                let delta = if matches!(m.kind, MouseKind::ScrollUp) {
                    -3
                } else {
                    3
                };
                if let Some(geom) = layout.panel_at(m.x, m.y)
                    && self.workspace.panel_state(geom.id) != Some(PanelState::Collapsed)
                {
                    self.scroll_panel(geom.id, geom, m, delta);
                }
            }
            MouseKind::Up(MouseButton::Left)
            | MouseKind::Up(MouseButton::Right)
            | MouseKind::Up(MouseButton::Middle) => {
                self.hovered_grip = None;
                ctx.reset_cursor();
            }
            MouseKind::ScrollLeft | MouseKind::ScrollRight => {}
            MouseKind::Drag(_) => {}
        }
    }
    pub(super) fn apply_composition(&mut self, text: Option<String>) {
        self.workspace.clear_compositions();
        if let Some(Modal::Prompt { input, .. }) = self.modal.as_mut() {
            if let Some(text) = text {
                input.set_composition(text);
            } else {
                input.clear_composition();
            }
            return;
        }
        if self.modal.is_some() {
            return;
        }
        if self.mode == CommandMode::Edit
            && let Some(target) = self.workspace.focus_command
        {
            if let Some(text) = text
                && let Some(buffer) = self.workspace.command_buffer_mut(target)
            {
                buffer.set_composition(text);
            }
            return;
        }
        let Some(pid) = self.workspace.focus_panel else {
            return;
        };
        if let Some(panel) = self.workspace.panel_mut(pid) {
            match &mut panel.content {
                PanelContent::Directory(dir) => {
                    if let Some(edit) = &mut dir.edit
                        && let Some(text) = text
                    {
                        edit.buffer.set_composition(text);
                    }
                }
                PanelContent::Editor(ed) => {
                    if let Some(text) = text {
                        ed.buffer.set_composition(text);
                    }
                }
                PanelContent::Repl(repl) => {
                    if let Some(text) = text {
                        repl.input.set_composition(text);
                    }
                }
                _ => {}
            }
        }
    }

    pub(super) fn handle_files_dropped(&mut self, paths: Vec<PathBuf>) {
        if paths.is_empty() {
            return;
        }
        if let Some(pid) = self.workspace.focus_panel
            && self
                .workspace
                .panel(pid)
                .is_some_and(|panel| matches!(panel.content, PanelContent::FileSet(_)))
        {
            match self.add_paths_to_file_set(pid, paths) {
                Ok(added) => self.set_status(format!("Added {added} path(s) to file set")),
                Err(err) => self.set_error(err),
            }
            return;
        }
        let target = self
            .workspace
            .focus_panel
            .and_then(|pid| match self.workspace.panel(pid).map(|p| &p.content) {
                Some(PanelContent::Directory(dir)) => Some(dir.path.clone()),
                _ => None,
            })
            .or_else(|| self.workspace.first_directory_path())
            .or_else(|| std::env::current_dir().ok());
        if let Some(target) = target {
            self.request_transfer(paths, target, false);
        } else {
            self.set_error("Drop requires an open directory panel");
        }
    }

    pub(super) fn persist_layout(&mut self, ctx: &mut dyn AppContext) {
        let data = self.workspace.serialize_persistence();
        if self.last_saved_layout.as_deref() != Some(data.as_str()) {
            let encoded = crate::workspace::hex_encode(&data);
            ctx.set_state_value("layout", encoded);
            self.last_saved_layout = Some(data);
            self.pending_autosave = true;
            self.flush_autosave(false);
        }
    }

    pub(super) fn directory_path_segment_at(
        &self,
        layout: &WorkspaceLayout,
        x: u16,
        y: u16,
    ) -> Option<(PanelId, PathBuf)> {
        let geom = layout.panel_at(x, y)?;
        let panel = self.workspace.panel(geom.id)?;
        let PanelContent::Directory(dir) = &panel.content else {
            return None;
        };
        if dir.is_editing() {
            return None;
        }
        match dir.buffer.hotspot_at(x, y) {
            Some(HotspotAction::DirectoryPath(path)) => Some((geom.id, path)),
            _ => None,
        }
    }

    pub(super) fn directory_entry_at(
        &self,
        layout: &WorkspaceLayout,
        x: u16,
        y: u16,
    ) -> Option<(PanelId, usize)> {
        let geom = layout.panel_at(x, y)?;
        let panel = self.workspace.panel(geom.id)?;
        let PanelContent::Directory(dir) = &panel.content else {
            return None;
        };
        if dir.is_editing() {
            return None;
        }
        match dir.buffer.hotspot_at(x, y) {
            Some(HotspotAction::DirectoryRow(row)) => Some((geom.id, row)),
            _ => None,
        }
    }

    pub(super) fn update_directory_path_hover(
        &mut self,
        layout: &WorkspaceLayout,
        hovered: Option<(PanelId, PathBuf)>,
    ) {
        let ids: Vec<PanelId> = layout
            .columns
            .iter()
            .flat_map(|column| column.panels.iter().map(|panel| panel.id))
            .collect();
        for id in ids {
            let next = match &hovered {
                Some((hovered_id, path)) if *hovered_id == id => Some(path.clone()),
                _ => None,
            };
            if let Some(panel) = self.workspace.panel_mut(id)
                && let PanelContent::Directory(dir) = &mut panel.content
            {
                dir.set_hovered_path(next);
            }
        }
    }

    pub(super) fn update_directory_entry_hover(
        &mut self,
        layout: &WorkspaceLayout,
        hovered: Option<(PanelId, usize)>,
    ) {
        let ids: Vec<PanelId> = layout
            .columns
            .iter()
            .flat_map(|column| column.panels.iter().map(|panel| panel.id))
            .collect();
        for id in ids {
            let next = match hovered {
                Some((hovered_id, row)) if hovered_id == id => Some(row),
                _ => None,
            };
            if let Some(panel) = self.workspace.panel_mut(id)
                && let PanelContent::Directory(dir) = &mut panel.content
            {
                dir.set_hovered_entry(next);
            }
        }
    }

    pub(super) fn update_list_hover(&mut self, layout: &WorkspaceLayout, m: MouseEvent) {
        let mut file_set_hit: Option<(PanelId, usize)> = None;
        let mut search_hit: Option<(PanelId, PathBuf)> = None;
        let mut places_hit: Option<(PanelId, PathBuf)> = None;
        if let Some(geom) = layout.panel_at(m.x, m.y)
            && geom.content.contains(m.x, m.y)
            && let Some(panel) = self.workspace.panel(geom.id)
        {
            match &panel.content {
                PanelContent::FileSet(file_set) => {
                    if let Some(HotspotAction::FileSetEntry(index)) =
                        file_set.buffer.hotspot_at(m.x, m.y)
                    {
                        file_set_hit = Some((geom.id, index));
                    }
                }
                PanelContent::Search(search) => match search.buffer.hotspot_at(m.x, m.y) {
                    Some(HotspotAction::SearchResult(path)) => {
                        search_hit = Some((geom.id, PathBuf::from(path)));
                    }
                    Some(HotspotAction::SearchMatch { index }) => {
                        if let Some(hit) = search.hits.get(index) {
                            search_hit = Some((geom.id, hit.path.clone()));
                        }
                    }
                    _ => {}
                },
                PanelContent::Places(places) => {
                    if let Some(HotspotAction::DirectoryPath(path)) =
                        places.buffer.hotspot_at(m.x, m.y)
                    {
                        places_hit = Some((geom.id, path));
                    }
                }
                _ => {}
            }
        }
        for column in &mut self.workspace.columns {
            for panel in &mut column.panels {
                match &mut panel.content {
                    PanelContent::FileSet(file_set) => {
                        let hovered = match file_set_hit {
                            Some((id, index)) if id == panel.id => Some(index),
                            _ => None,
                        };
                        file_set.set_hovered_entry(hovered);
                    }
                    PanelContent::Search(search) => {
                        let hovered = match &search_hit {
                            Some((id, path)) if *id == panel.id => Some(path.clone()),
                            _ => None,
                        };
                        search.set_hovered_path(hovered);
                    }
                    PanelContent::Places(places) => {
                        let hovered = match &places_hit {
                            Some((id, path)) if *id == panel.id => Some(path.clone()),
                            _ => None,
                        };
                        places.set_hovered_path(hovered);
                    }
                    _ => {}
                }
            }
        }
    }

    pub(super) fn clear_directory_hover(&mut self) {
        for column in &mut self.workspace.columns {
            for panel in &mut column.panels {
                match &mut panel.content {
                    PanelContent::Directory(dir) => {
                        dir.set_hovered_path(None);
                        dir.set_hovered_entry(None);
                    }
                    PanelContent::FileSet(file_set) => file_set.set_hovered_entry(None),
                    PanelContent::Search(search) => search.set_hovered_path(None),
                    PanelContent::Places(places) => places.set_hovered_path(None),
                    _ => {}
                }
            }
        }
        self.hovered_panel = None;
        self.hovered_grip = None;
        self.set_hovered_scrollbar(None);
        self.hover_hint = None;
    }

    pub(super) fn update_hover_cursor(
        &mut self,
        ctx: &mut dyn AppContext,
        layout: &WorkspaceLayout,
        m: MouseEvent,
    ) {
        self.hovered_panel = layout.panel_at(m.x, m.y).map(|geom| geom.id);
        self.hovered_grip = None;
        for column in &mut self.workspace.columns {
            for panel in &mut column.panels {
                if let PanelContent::Terminal(terminal) = &mut panel.content {
                    terminal.clear_scrollbar_hover();
                }
            }
        }
        let scrollbar_hit = self.scrollbar_target_at(layout, m.x, m.fy());
        self.set_hovered_scrollbar(scrollbar_hit.map(|(panel, target, _)| (panel, target)));
        self.hover_hint = None;
        let path_hit = self.directory_path_segment_at(layout, m.x, m.y);
        self.update_directory_path_hover(layout, path_hit);
        let entry_hit = self.directory_entry_at(layout, m.x, m.y);
        self.update_directory_entry_hover(layout, entry_hit);
        self.update_list_hover(layout, m);
        if let Some(geom) = layout.grip_at(m.x, m.y) {
            self.hovered_grip = Some(GripHover::Panel(geom.id));
            let state = self.workspace.panel_state(geom.id);
            let state_hint = match state {
                Some(PanelState::Collapsed) => " · collapsed (middle-click to expand)",
                Some(PanelState::Maximized) => " · maximized (double-click to restore)",
                _ => "",
            };
            self.hover_hint = Some(format!(
                "Panel ■ — left-drag: move/resize · right-drag: swap · both: equalize · double-click: maximize/restore · middle-click: collapse · Esc cancels{state_hint}"
            ));
            ctx.set_cursor(PointerShape::ResizeVertical);
            return;
        }
        if let Some(column) = layout.column_grip_at(m.x, m.y) {
            self.hovered_grip = Some(GripHover::Column(column.id));
            self.hover_hint = Some(
                "Column ■ — left-drag: resize · right-drag: reorder · both: equalize · Esc cancels"
                    .into(),
            );
            ctx.set_cursor(PointerShape::ResizeHorizontal);
            return;
        }
        if layout.drag_rect.contains(m.x, m.y) {
            self.hover_hint = Some("Window drag strip — drag to move the window".into());
            ctx.set_cursor(PointerShape::Arrow);
            return;
        }
        if let Some((hit, _)) = layout.command_bar_at(m.x, m.y) {
            let target = Workspace::command_target_from_hit(hit);
            if self.mode == CommandMode::Use
                && let Some(HotspotAction::Command { name }) = self
                    .workspace
                    .command_buffer(target)
                    .and_then(|b| b.hotspot_at(m.x, m.y))
            {
                let context = self
                    .workspace
                    .context_for_target(target)
                    .unwrap_or(InvocationContext::Global);
                self.hover_hint = Some(self.command_hint(&name, &context));
                ctx.set_cursor(PointerShape::Hand);
                return;
            }
            if self.mode == CommandMode::Edit {
                ctx.set_cursor(PointerShape::IBeam);
                return;
            }
        }
        if scrollbar_hit.is_some() {
            self.hover_hint = Some("Scrollbar — drag to scroll · click track to jump".into());
            ctx.set_cursor(PointerShape::ResizeVertical);
            return;
        }
        if let Some(geom) = layout.panel_at(m.x, m.y)
            && geom.content.contains(m.x, m.y)
            && let Some(comp) = self.repl_completion.as_ref()
            && comp.panel == geom.id
            && let Some((rect, _, _)) =
                repl_completion_layout(geom.content, comp.items.len(), comp.selected)
            && rect.contains(m.x, m.y)
        {
            ctx.set_cursor(PointerShape::Hand);
            return;
        }
        if let Some(geom) = layout.panel_at(m.x, m.y)
            && geom.content.contains(m.x, m.y)
            && let Some(panel) = self.workspace.panel(geom.id)
        {
            let hotspot = match &panel.content {
                PanelContent::Directory(dir) => {
                    if dir.is_editing() {
                        None
                    } else {
                        dir.buffer.hotspot_at(m.x, m.y)
                    }
                }
                PanelContent::Editor(ed) => ed.buffer.hotspot_at(m.x, m.y),
                PanelContent::Tasks(tasks) => tasks.buffer.hotspot_at(m.x, m.y),
                PanelContent::Search(search) => search.buffer.hotspot_at(m.x, m.y),
                PanelContent::FileSet(file_set) => file_set.buffer.hotspot_at(m.x, m.y),
                PanelContent::Help(help) => help.buffer.hotspot_at(m.x, m.y),
                PanelContent::Output(output) => output.buffer.hotspot_at(m.x, m.y),
                PanelContent::Preview(preview) => preview.buffer.hotspot_at(m.x, m.y),
                PanelContent::Properties(_) => None,
                PanelContent::Compare(compare) => compare.buffer.hotspot_at(m.x, m.y),
                PanelContent::OperationPlan(plan) => plan.buffer.hotspot_at(m.x, m.y),
                PanelContent::Places(places) => places.buffer.hotspot_at(m.x, m.y),
                PanelContent::Repl(_) | PanelContent::Terminal(_) => None,
            };
            if matches!(
                hotspot,
                Some(
                    HotspotAction::DirectoryPath(_)
                        | HotspotAction::DirectoryRow(_)
                        | HotspotAction::SearchResult(_)
                        | HotspotAction::SearchMatch { .. }
                        | HotspotAction::FileSetEntry(_)
                        | HotspotAction::HelpEntry(_)
                        | HotspotAction::CompareRow(_)
                        | HotspotAction::OperationPlanRow(_)
                        | HotspotAction::IpcRegion { .. }
                        | HotspotAction::Command { .. }
                        | HotspotAction::TaskAction { .. }
                )
            ) {
                ctx.set_cursor(PointerShape::Hand);
                return;
            }
            if matches!(&panel.content, PanelContent::Terminal(_))
                && m.x == geom.content.right().saturating_sub(1)
                && self
                    .workspace
                    .panel(geom.id)
                    .is_some_and(|panel| match &panel.content {
                        PanelContent::Terminal(terminal) => terminal.has_scrollback(),
                        _ => false,
                    })
            {
                ctx.set_cursor(PointerShape::ResizeVertical);
                return;
            }
            let editable = match &panel.content {
                PanelContent::Directory(dir) => dir.is_editing() && m.y > geom.content.y,
                PanelContent::Editor(_) => true,
                PanelContent::Repl(repl) => {
                    let input_top = geom
                        .content
                        .bottom()
                        .saturating_sub(repl_input_height(&repl.input, geom.content));
                    m.y >= input_top && m.y < geom.content.bottom()
                }
                PanelContent::Terminal(_) => true,
                _ => false,
            };
            if editable {
                ctx.set_cursor(PointerShape::IBeam);
                return;
            }
        }
        ctx.set_cursor(PointerShape::Arrow);
    }

    pub(super) fn scrollbar_target_at(
        &self,
        layout: &WorkspaceLayout,
        x: u16,
        pointer_y: f32,
    ) -> Option<(PanelId, ScrollTarget, f32)> {
        let y = pointer_y.floor().clamp(0.0, f32::from(u16::MAX)) as u16;
        let geom = layout.panel_at(x, y)?;
        let panel = self.workspace.panel(geom.id)?;
        let (target, buffer): (ScrollTarget, &LogicalBuffer) = match &panel.content {
            PanelContent::Directory(dir) => {
                if let Some(edit) = &dir.edit {
                    (ScrollTarget::DirectoryEdit, &edit.buffer)
                } else {
                    (ScrollTarget::Directory, &dir.buffer)
                }
            }
            PanelContent::Editor(editor) => (ScrollTarget::Editor, &editor.buffer),
            PanelContent::Repl(repl) => (ScrollTarget::ReplOutput, &repl.output),
            PanelContent::Tasks(tasks) => (ScrollTarget::Tasks, &tasks.buffer),
            PanelContent::Search(search) => (ScrollTarget::Search, &search.buffer),
            PanelContent::FileSet(file_set) => (ScrollTarget::FileSet, &file_set.buffer),
            PanelContent::Help(help) => (ScrollTarget::Help, &help.buffer),
            PanelContent::Output(output) => (ScrollTarget::Output, &output.buffer),
            PanelContent::Preview(preview) => (ScrollTarget::Preview, &preview.buffer),
            PanelContent::Properties(properties) => (ScrollTarget::Properties, &properties.buffer),
            PanelContent::Compare(compare) => (ScrollTarget::Compare, &compare.buffer),
            PanelContent::OperationPlan(plan) => (ScrollTarget::OperationPlan, &plan.buffer),
            PanelContent::Places(places) => (ScrollTarget::Places, &places.buffer),
            PanelContent::Terminal(_) => return None,
        };
        let grab = buffer.scrollbar_grab_offset_frac(x, pointer_y)?;
        Some((geom.id, target, grab))
    }

    fn scroll_buffer_mut_for(
        &mut self,
        panel_id: PanelId,
        target: ScrollTarget,
    ) -> Option<&mut LogicalBuffer> {
        let panel = self.workspace.panel_mut(panel_id)?;
        match (&mut panel.content, target) {
            (PanelContent::Directory(dir), ScrollTarget::Directory) => Some(&mut dir.buffer),
            (PanelContent::Directory(dir), ScrollTarget::DirectoryEdit) => {
                dir.edit.as_mut().map(|edit| &mut edit.buffer)
            }
            (PanelContent::Editor(editor), ScrollTarget::Editor) => Some(&mut editor.buffer),
            (PanelContent::Repl(repl), ScrollTarget::ReplOutput) => Some(&mut repl.output),
            (PanelContent::Tasks(tasks), ScrollTarget::Tasks) => Some(&mut tasks.buffer),
            (PanelContent::Search(search), ScrollTarget::Search) => Some(&mut search.buffer),
            (PanelContent::FileSet(file_set), ScrollTarget::FileSet) => Some(&mut file_set.buffer),
            (PanelContent::Help(help), ScrollTarget::Help) => Some(&mut help.buffer),
            (PanelContent::Output(output), ScrollTarget::Output) => Some(&mut output.buffer),
            (PanelContent::Preview(preview), ScrollTarget::Preview) => Some(&mut preview.buffer),
            (PanelContent::Properties(properties), ScrollTarget::Properties) => {
                Some(&mut properties.buffer)
            }
            (PanelContent::Compare(compare), ScrollTarget::Compare) => Some(&mut compare.buffer),
            (PanelContent::OperationPlan(plan), ScrollTarget::OperationPlan) => {
                Some(&mut plan.buffer)
            }
            (PanelContent::Places(places), ScrollTarget::Places) => Some(&mut places.buffer),
            _ => None,
        }
    }

    pub(super) fn scroll_buffer_mut(
        &mut self,
        drag: &ScrollDragState,
    ) -> Option<&mut LogicalBuffer> {
        self.scroll_buffer_mut_for(drag.panel, drag.target)
    }

    pub(super) fn set_hovered_scrollbar(&mut self, target: Option<(PanelId, ScrollTarget)>) {
        if self.hovered_scrollbar == target {
            return;
        }
        if let Some((panel, target)) = self.hovered_scrollbar.take() {
            let dragging_same = self
                .scroll_drag
                .is_some_and(|drag| drag.panel == panel && drag.target == target);
            if !dragging_same && let Some(buffer) = self.scroll_buffer_mut_for(panel, target) {
                buffer.clear_scrollbar_hover();
            }
        }
        self.hovered_scrollbar = target;
        if let Some((panel, target)) = target
            && let Some(buffer) = self.scroll_buffer_mut_for(panel, target)
        {
            buffer.set_scrollbar_hover(true);
        }
    }

    pub(super) fn scroll_panel(
        &mut self,
        _pid: PanelId,
        geom: PanelGeometry,
        m: MouseEvent,
        delta: i32,
    ) {
        let (mouse_left, mouse_right) = self.mouse_left_right();
        if let Some(panel) = self.workspace.panel_mut(geom.id) {
            match &mut panel.content {
                PanelContent::Directory(dir) => {
                    if let Some(edit) = &mut dir.edit {
                        edit.buffer.scroll_by(delta);
                    } else {
                        dir.buffer.scroll_by(delta);
                    }
                }
                PanelContent::Editor(ed) => {
                    ed.buffer.scroll_by(delta);
                }
                PanelContent::Repl(repl) => {
                    let input_h = repl_input_height(&repl.input, geom.content);
                    let input_top = geom.content.bottom().saturating_sub(input_h);
                    if m.y < input_top {
                        repl.output.scroll_by(delta);
                    }
                }
                PanelContent::Tasks(tasks) => {
                    tasks.buffer.scroll_by(delta);
                }
                PanelContent::Search(search) => {
                    search.buffer.scroll_by(delta);
                }
                PanelContent::FileSet(file_set) => {
                    file_set.buffer.scroll_by(delta);
                }
                PanelContent::Help(help) => {
                    help.buffer.scroll_by(delta);
                }
                PanelContent::Output(output) => {
                    output.buffer.scroll_by(delta);
                }
                PanelContent::Preview(preview) => {
                    preview.buffer.scroll_by(delta);
                }
                PanelContent::Properties(properties) => {
                    properties.buffer.scroll_by(delta);
                }
                PanelContent::Compare(compare) => {
                    compare.buffer.scroll_by(delta);
                }
                PanelContent::OperationPlan(plan) => {
                    plan.buffer.scroll_by(delta);
                }
                PanelContent::Places(places) => {
                    places.buffer.scroll_by(delta);
                }
                PanelContent::Terminal(terminal) => {
                    let reported = terminal.mouse_reporting()
                        && !m.shift
                        && terminal.handle_mouse(m, geom.content, mouse_left, mouse_right);
                    if !reported {
                        terminal.scroll(delta);
                    }
                }
            }
        }
    }

    pub(super) fn file_drop_target(
        &self,
        layout: &WorkspaceLayout,
        m: MouseEvent,
        gesture: DragGesture,
        source_panel: Option<PanelId>,
    ) -> Option<FileDropTarget> {
        if layout.global_bar.contains(m.x, m.y) {
            return Some(FileDropTarget::OpenActiveColumn);
        }
        if let Some(geom) = layout.panel_at(m.x, m.y) {
            // A File Set accepts drops anywhere on the panel and accumulates
            // paths from any directory without moving/copying them.
            if let Some(panel) = self.workspace.panel(geom.id)
                && matches!(panel.content, PanelContent::FileSet(_))
            {
                return Some(FileDropTarget::AddToFileSet { panel: geom.id });
            }
            // Dropping on a panel tag/title (or middle-dragging anywhere on a
            // panel) opens the item here instead of transferring it.
            if geom.header.contains(m.x, m.y) || gesture == DragGesture::Middle {
                return Some(FileDropTarget::OpenPanel { panel: geom.id });
            }
            let panel = self.workspace.panel(geom.id)?;
            if let PanelContent::Directory(dir) = &panel.content {
                // A breadcrumb segment is a directory target even inside the
                // panel the drag started from.
                if let Some(HotspotAction::DirectoryPath(path)) = dir.buffer.hotspot_at(m.x, m.y) {
                    return Some(FileDropTarget::Transfer {
                        panel: geom.id,
                        path,
                    });
                }
                if source_panel == Some(geom.id) {
                    return None;
                }
                return Some(FileDropTarget::Transfer {
                    panel: geom.id,
                    path: dir.path.clone(),
                });
            }
            return Some(FileDropTarget::OpenPanel { panel: geom.id });
        }
        if let Some(column) = layout.column_at_x(m.x)
            && m.y >= column.rect.y
            && m.y < column.rect.bottom()
        {
            return Some(FileDropTarget::OpenColumn { column: column.id });
        }
        None
    }

    pub(super) fn gesture_operation_label(gesture: DragGesture) -> &'static str {
        match gesture {
            DragGesture::Left => "MOVE — deletes source after transfer",
            DragGesture::Right => "COPY",
            DragGesture::Both => "LINK (creates links)",
            DragGesture::Middle => "OPEN",
        }
    }

    pub(super) fn gesture_tone(gesture: DragGesture) -> DragTone {
        match gesture {
            DragGesture::Left => DragTone::Danger,
            DragGesture::Right => DragTone::Focus,
            DragGesture::Both => DragTone::Success,
            DragGesture::Middle => DragTone::Info,
        }
    }

    pub(super) fn update_file_drag(&mut self, layout: &WorkspaceLayout, m: MouseEvent) {
        let path_hit = self.directory_path_segment_at(layout, m.x, m.y);
        self.update_directory_path_hover(layout, path_hit);
        self.update_directory_entry_hover(layout, None);
        self.update_list_hover(
            layout,
            MouseEvent {
                kind: MouseKind::Move,
                ..m
            },
        );
        let (gesture, source_panel, count) = self
            .file_drag
            .as_ref()
            .map(|drag| (drag.gesture, Some(drag.source_panel), drag.sources.len()))
            .unwrap_or((DragGesture::Left, None, 0));
        let target = self.file_drop_target(layout, m, gesture, source_panel);
        if let Some(drag) = self.file_drag.as_mut() {
            drag.hover_drop = target.as_ref().map(FileDropTarget::hover);
        }
        let operation = Self::gesture_operation_label(gesture);
        let gesture_tone = Self::gesture_tone(gesture);
        let (message, anchor, tone) = match &target {
            Some(FileDropTarget::Transfer { panel, path }) => (
                format!(
                    "{operation} {count} item(s) → {} · drop to apply · Esc cancels",
                    path.display()
                ),
                DragAnchor::Panel(*panel),
                gesture_tone,
            ),
            Some(FileDropTarget::AddToFileSet { panel }) => (
                format!("ADD {count} item(s) → File Set · drop to add · Esc cancels"),
                DragAnchor::Panel(*panel),
                DragTone::Focus,
            ),
            Some(FileDropTarget::OpenPanel { panel }) => {
                let title = self.panel_title(*panel);
                (
                    format!("OPEN {count} item(s) → panel '{title}' · drop to open · Esc cancels"),
                    DragAnchor::Panel(*panel),
                    DragTone::Info,
                )
            }
            Some(FileDropTarget::OpenColumn { column }) => {
                let position = layout
                    .columns
                    .iter()
                    .position(|candidate| candidate.id == *column)
                    .map(|index| index + 1)
                    .unwrap_or(0);
                (
                    format!(
                        "OPEN {count} item(s) → Column {position} · drop to open · Esc cancels"
                    ),
                    DragAnchor::Column(*column),
                    DragTone::Info,
                )
            }
            Some(FileDropTarget::OpenActiveColumn) => (
                format!("OPEN {count} item(s) → active column · drop to open · Esc cancels"),
                DragAnchor::Global,
                DragTone::Info,
            ),
            None => (
                format!("{operation} {count} item(s) — no valid drop target · Esc cancels"),
                DragAnchor::Footer,
                gesture_tone,
            ),
        };
        self.set_status(message.clone());
        self.drag_feedback = Some(DragFeedback {
            message,
            anchor,
            tone,
        });
    }

    pub(super) fn finish_file_drag(&mut self, layout: &WorkspaceLayout, m: MouseEvent) {
        let Some(drag) = self.file_drag.take() else {
            return;
        };
        self.clear_directory_hover();
        self.drag_feedback = None;
        self.hover_hint = None;
        self.hovered_panel = layout.panel_at(m.x, m.y).map(|geom| geom.id);
        match self.file_drop_target(layout, m, drag.gesture, Some(drag.source_panel)) {
            Some(FileDropTarget::Transfer { path, .. }) => {
                let count = drag.sources.len();
                let scope_label = format!("{count} dragged item(s)");
                match drag.gesture {
                    DragGesture::Left => self.request_operation(
                        OperationKind::Move,
                        drag.sources,
                        path,
                        scope_label,
                        Some(drag.source_panel),
                    ),
                    DragGesture::Right => self.request_operation(
                        OperationKind::Copy,
                        drag.sources,
                        path,
                        scope_label,
                        Some(drag.source_panel),
                    ),
                    DragGesture::Both => self.request_operation(
                        OperationKind::Link,
                        drag.sources,
                        path,
                        scope_label,
                        Some(drag.source_panel),
                    ),
                    DragGesture::Middle => {
                        if let Some(column) = self.workspace.active_column {
                            self.open_paths_in_column(column, drag.sources);
                        }
                    }
                }
            }
            Some(FileDropTarget::AddToFileSet { panel }) => {
                match self.add_paths_to_file_set(panel, drag.sources) {
                    Ok(added) => self.set_status(format!("Added {added} path(s) to file set")),
                    Err(err) => self.set_error(err),
                }
            }
            Some(FileDropTarget::OpenPanel { panel }) => {
                self.open_paths_at_panel(panel, drag.sources);
            }
            Some(FileDropTarget::OpenColumn { column }) => {
                self.open_paths_in_column(column, drag.sources);
            }
            Some(FileDropTarget::OpenActiveColumn) => {
                if let Some(column) = self
                    .workspace
                    .active_column
                    .or_else(|| self.workspace.default_target_column(None))
                {
                    self.open_paths_in_column(column, drag.sources);
                }
            }
            None => {
                self.set_status(
                    "File drag cancelled — drop on a directory to transfer, or a panel/column to open",
                );
            }
        }
    }

    pub(super) fn drag_tone_color(palette: &ThemePalette, tone: DragTone) -> Color {
        match tone {
            DragTone::Focus => palette.accent,
            DragTone::Info => palette.info,
            DragTone::Success => palette.success,
            DragTone::Warning => palette.warning,
            DragTone::Danger => palette.error,
        }
    }

    pub(super) fn draw_drag_feedback(
        &self,
        view: &mut View<'_>,
        layout: &WorkspaceLayout,
        palette: &ThemePalette,
    ) {
        let Some(feedback) = &self.drag_feedback else {
            return;
        };
        let rect = match feedback.anchor {
            DragAnchor::Panel(id) => layout.panel(id).map(|geom| geom.rect),
            DragAnchor::Column(id) => layout.column(id).map(|column| column.rect),
            DragAnchor::Global => Some(layout.global_bar),
            DragAnchor::Footer => Some(layout.footer),
        };
        let Some(rect) = rect.filter(|rect| !rect.is_empty()) else {
            return;
        };
        let color = Self::drag_tone_color(palette, feedback.tone);
        if !matches!(feedback.anchor, DragAnchor::Footer) {
            view.outline(rect, Line::medium(color));
        }
        if rect.w < 3 || rect.h == 0 {
            return;
        }
        let banner_y = if matches!(feedback.anchor, DragAnchor::Footer | DragAnchor::Global) {
            rect.y
        } else {
            rect.bottom().saturating_sub(1)
        };
        let area = Rect::new(rect.x, banner_y, rect.w, 1);
        let style = Style::new().fg(palette.background).bg(color).bold();
        view.fill_style(area, style);
        let available = area.w.saturating_sub(2) as usize;
        let message = fit_line(&feedback.message, available);
        view.print(area.x.saturating_add(1), area.y, &message, style);
    }
}
