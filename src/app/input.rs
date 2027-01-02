use super::*;

impl EngawaApp {
    pub(super) fn cancel_active_text_drag(&mut self) -> bool {
        for column in &mut self.workspace.columns {
            for panel in &mut column.panels {
                let cancelled = match &mut panel.content {
                    PanelContent::Directory(dir) => dir
                        .edit
                        .as_mut()
                        .is_some_and(|edit| edit.buffer.cancel_text_drag()),
                    PanelContent::Editor(editor) => editor.buffer.cancel_text_drag(),
                    PanelContent::Repl(repl) => repl.input.cancel_text_drag(),
                    _ => false,
                };
                if cancelled {
                    return true;
                }
            }
        }
        false
    }

    pub(super) fn cancel_terminal_pointer_drags(&mut self) -> bool {
        let mut cancelled = false;
        for column in &mut self.workspace.columns {
            for panel in &mut column.panels {
                if let PanelContent::Terminal(terminal) = &mut panel.content {
                    cancelled |= terminal.cancel_pointer_drag();
                }
            }
        }
        cancelled
    }

    /// Cancel whichever pointer gesture is currently active, restoring the
    /// pre-drag layout, column sizes/order, scroll position, or selection.
    pub(super) fn cancel_active_drag(&mut self, ctx: &mut dyn AppContext) -> bool {
        let mut message = None;
        if let Some(drag) = self.drag.take() {
            match &drag {
                DragState::ColumnResize { start_weights, .. } => {
                    self.workspace.restore_column_weights(start_weights);
                }
                DragState::ColumnMove { start_order, .. } => {
                    self.workspace.restore_column_order(start_order);
                }
                DragState::PanelDrag { snapshot, .. } | DragState::PanelSwap { snapshot, .. } => {
                    self.workspace.restore_layout(snapshot);
                }
                DragState::ColumnBalance | DragState::PanelBalance { .. } => {}
            }
            message = Some("Drag cancelled");
        }
        if let Some(drag) = self.scroll_drag.take() {
            if let Some(buffer) = self.scroll_buffer_mut(&drag) {
                buffer.set_view_row(drag.start_row);
            }
            self.set_hovered_scrollbar(None);
            message = Some("Scrollbar drag cancelled");
        }
        if self.file_drag.take().is_some() || self.pending_file_drag.take().is_some() {
            message = Some("File drag cancelled");
        }
        if message.is_none() {
            if self.cancel_active_text_drag() {
                message = Some("Selection drag cancelled");
            } else if self.cancel_terminal_pointer_drags() {
                message = Some("Terminal drag cancelled");
            }
        }
        let Some(message) = message else {
            return false;
        };
        self.drag_feedback = None;
        self.hover_hint = None;
        self.clear_directory_hover();
        ctx.reset_cursor();
        self.set_status(message);
        true
    }

    pub(super) fn handle_text_drag_mouse(
        &mut self,
        ctx: &mut dyn AppContext,
        layout: &WorkspaceLayout,
        m: MouseEvent,
    ) -> bool {
        if !matches!(m.kind, MouseKind::Drag(_) | MouseKind::Up(_)) {
            return false;
        }
        let Some(pid) = self.workspace.focus_panel else {
            return false;
        };
        if layout.panel(pid).is_none() {
            return false;
        }
        let mut handled = false;
        let mut still_dragging = false;
        if let Some(panel) = self.workspace.panel_mut(pid) {
            match &mut panel.content {
                PanelContent::Directory(dir)
                    if dir
                        .edit
                        .as_ref()
                        .is_some_and(|edit| edit.buffer.is_text_dragging()) =>
                {
                    let edit = dir.edit.as_mut().expect("checked above");
                    handled = edit.buffer.handle_mouse_edit(m, ctx.ticks());
                    still_dragging = edit.buffer.is_text_dragging();
                }
                PanelContent::Editor(editor) if editor.buffer.is_text_dragging() => {
                    handled = editor.buffer.handle_mouse_edit(m, ctx.ticks());
                    still_dragging = editor.buffer.is_text_dragging();
                }
                PanelContent::Repl(repl) if repl.input.is_text_dragging() => {
                    handled = repl.input.handle_mouse_edit(m, ctx.ticks());
                    still_dragging = repl.input.is_text_dragging();
                }
                _ => {}
            }
        }
        if !handled {
            return false;
        }
        if still_dragging {
            self.drag_feedback = Some(DragFeedback {
                message: "SELECTION — drag to select text · release to finish · Esc cancels".into(),
                anchor: DragAnchor::Panel(pid),
                tone: DragTone::Focus,
            });
            ctx.set_cursor(PointerShape::IBeam);
        } else {
            if self
                .drag_feedback
                .as_ref()
                .is_some_and(|feedback| feedback.message.starts_with("SELECTION "))
            {
                self.drag_feedback = None;
            }
            ctx.reset_cursor();
        }
        true
    }

    pub(super) fn update_terminal_pointer_feedback(
        &mut self,
        panel: PanelId,
        kind: Option<&'static str>,
    ) {
        match kind {
            Some("scrollbar") => {
                self.drag_feedback = Some(DragFeedback {
                    message:
                        "TERMINAL SCROLLBAR — drag to scroll history · release to finish · Esc cancels"
                            .into(),
                    anchor: DragAnchor::Panel(panel),
                    tone: DragTone::Focus,
                });
            }
            Some("selection") => {
                self.drag_feedback = Some(DragFeedback {
                    message:
                        "TERMINAL SELECTION — drag to select text · release to finish · Esc cancels"
                            .into(),
                    anchor: DragAnchor::Panel(panel),
                    tone: DragTone::Focus,
                });
            }
            _ => {
                if self
                    .drag_feedback
                    .as_ref()
                    .is_some_and(|feedback| feedback.message.starts_with("TERMINAL "))
                {
                    self.drag_feedback = None;
                }
            }
        }
    }

    pub(super) fn handle_key(&mut self, ctx: &mut dyn AppContext, key: KeyEvent) {
        self.ticks = ctx.ticks();
        if self.modal.is_some() {
            self.repl_completion = None;
            match self.modal_key_action(ctx, key) {
                ModalKeyAction::Cancel => self.modal = None,
                ModalKeyAction::SubmitPrompt => self.submit_prompt(ctx),
                ModalKeyAction::SubmitConfirm => self.submit_confirm(ctx, false),
                ModalKeyAction::SubmitConfirmSkip => self.submit_confirm(ctx, true),
                ModalKeyAction::SubmitConfirmOverwriteAll => self.submit_confirm_all(false),
                ModalKeyAction::SubmitConfirmSkipAll => self.submit_confirm_all(true),
                ModalKeyAction::SubmitQuickPick => self.submit_quick_pick(),
                ModalKeyAction::None => {}
            }
            return;
        }
        if self.inline_rename.is_some() {
            if key.key == Key::Esc {
                self.inline_rename = None;
                self.set_status("Rename cancelled");
                return;
            }
            if key.key == Key::Enter && !key.ctrl && !key.alt {
                self.commit_inline_rename();
                return;
            }
            if let Some(rename) = self.inline_rename.as_mut() {
                rename.input.handle_key(key, ctx.ticks());
            }
            return;
        }
        if self.drag.is_some()
            || self.scroll_drag.is_some()
            || self.file_drag.is_some()
            || self.pending_file_drag.is_some()
        {
            if key.key == Key::Esc {
                self.cancel_active_drag(ctx);
            }
            return;
        }
        if key.key == Key::Esc && !key.ctrl && !key.alt && self.cancel_active_drag(ctx) {
            return;
        }
        if self.workspace.focus_command.is_none()
            && let Some(pid) = self.workspace.focus_panel
            && matches!(
                self.workspace.panel(pid).map(|p| &p.content),
                Some(PanelContent::Terminal(_))
            )
        {
            self.repl_completion = None;
            if key.shift && !key.alt {
                let scroll_action = match key.key {
                    Key::PageUp if !key.ctrl => Some(0),
                    Key::PageDown if !key.ctrl => Some(1),
                    Key::Home if key.ctrl => Some(2),
                    Key::End if key.ctrl => Some(3),
                    _ => None,
                };
                if let Some(action) = scroll_action {
                    if let Some(panel) = self.workspace.panel_mut(pid)
                        && let PanelContent::Terminal(terminal) = &mut panel.content
                    {
                        match action {
                            0 => terminal.scroll_page(true),
                            1 => terminal.scroll_page(false),
                            2 => terminal.scroll_to_top(),
                            3 => terminal.scroll_to_bottom(),
                            _ => {}
                        }
                    }
                    return;
                }
            }
            if key.ctrl && key.shift && key.is_ctrl('c') {
                let (text, selected) = self
                    .workspace
                    .panel(pid)
                    .and_then(|panel| match &panel.content {
                        PanelContent::Terminal(terminal) => Some(terminal.copy_text()),
                        _ => None,
                    })
                    .unwrap_or_default();
                ctx.set_clipboard(text);
                self.set_status(if selected {
                    "Copied terminal selection"
                } else {
                    "Copied terminal screen"
                });
                return;
            }
            if key.ctrl && key.shift && key.is_ctrl('w') {
                self.request_close_panel(pid);
                return;
            }
            if key.ctrl && key.shift && key.is_ctrl('q') {
                let dirty = self
                    .workspace
                    .columns
                    .iter()
                    .flat_map(|c| c.panels.iter())
                    .any(|p| matches!(&p.content, PanelContent::Editor(ed) if ed.is_dirty()));
                if dirty {
                    self.modal = Some(Modal::Confirm {
                        title: "Unsaved changes".into(),
                        message: "There are editors with unsaved changes. Quit anyway?".into(),
                        purpose: ConfirmPurpose::CloseApp,
                        allow_skip: false,
                    });
                } else {
                    ctx.quit();
                }
                return;
            }
            if let Some(panel) = self.workspace.panel_mut(pid)
                && let PanelContent::Terminal(terminal) = &mut panel.content
            {
                terminal.handle_key(key);
            }
            return;
        }
        if let Some(command) = self.keymap_command_for_key(key) {
            let context = self.shortcut_context();
            if let Err(err) =
                self.dispatch_action(ActionRequest::new(command, context, ActionSource::Shortcut))
            {
                self.set_error(err);
            }
            return;
        }
        if key.ctrl && !key.alt && key.is_ctrl('q') {
            let dirty = self
                .workspace
                .columns
                .iter()
                .flat_map(|c| c.panels.iter())
                .any(|p| matches!(&p.content, PanelContent::Editor(ed) if ed.is_dirty()));
            if dirty {
                self.modal = Some(Modal::Confirm {
                    title: "Unsaved changes".into(),
                    message: "There are editors with unsaved changes. Quit anyway?".into(),
                    purpose: ConfirmPurpose::CloseApp,
                    allow_skip: false,
                });
            } else {
                ctx.quit();
            }
            return;
        }
        if key.ctrl && !key.alt && key.is_ctrl('e') {
            self.mode.toggle();
            if self.mode == CommandMode::Use {
                self.workspace.focus_command = None;
            }
            self.refresh_command_annotations();
            self.set_status(match self.mode {
                CommandMode::Edit => "Command bars: EDIT mode (type names; Ctrl+E to use)",
                CommandMode::Use => "Command bars: USE mode (click command names; Ctrl+E to edit)",
            });
            return;
        }
        if key.ctrl
            && !key.alt
            && key.is_ctrl('l')
            && let Some(pid) = self.workspace.focus_panel
            && self.workspace.panel(pid).is_some_and(
                |panel| matches!(&panel.content, PanelContent::Directory(dir) if !dir.is_editing()),
            )
        {
            self.open_path_prompt(pid);
            return;
        }
        if key.ctrl && !key.alt && key.is_ctrl('c') {
            if self.copy_focused_selection(ctx, false) {
                return;
            }
            // Ctrl+C with no selection interrupts a running REPL evaluation.
            if let Some(pid) = self.workspace.focus_panel
                && let Some(crate::workspace::Panel {
                    content: PanelContent::Repl(repl),
                    ..
                }) = self.workspace.panel_mut(pid)
                && repl.pending > 0
            {
                self.scheme.interrupt();
                self.set_status("Interrupt requested");
                return;
            }
            if self.copy_directory_selection(ctx, false) {
                return;
            }
        }
        if key.ctrl && !key.alt && key.is_ctrl('x') {
            if self.copy_focused_selection(ctx, true) {
                return;
            }
            if self.copy_directory_selection(ctx, true) {
                return;
            }
        }
        if key.ctrl
            && !key.alt
            && key.is_ctrl('v')
            && let Some(pid) = self.workspace.focus_panel
            && self.workspace.panel(pid).is_some_and(
                |panel| matches!(&panel.content, PanelContent::Directory(dir) if !dir.is_editing()),
            )
            && self.file_clipboard.is_some()
        {
            if let Err(err) = self.paste_file_clipboard(pid) {
                self.set_error(err);
            }
            return;
        }

        let layout = self.layout(ctx);
        if let Some(target) = self.workspace.focus_command
            && self.mode == CommandMode::Edit
        {
            if key.ctrl && !key.alt && key.is_ctrl(' ') {
                self.refresh_command_completion(true);
                return;
            }
            if self.handle_command_completion_key(key) {
                return;
            }
            if key.key == Key::Enter && !key.ctrl && !key.alt {
                // Enter finishes editing and switches to use mode, matching
                // the edit -> use click-command workflow.
                self.command_completion = None;
                self.mode = CommandMode::Use;
                self.workspace.focus_command = None;
                self.refresh_command_annotations();
                self.set_status("Command bars: USE mode (click command names)");
                return;
            }
            let handled = self
                .workspace
                .command_buffer_mut(target)
                .map(|b| b.handle_key(key, ctx.ticks()))
                .unwrap_or(false);
            if handled {
                self.refresh_command_annotations();
                self.refresh_command_completion(false);
            }
            return;
        }
        if self.handle_repl_completion_key(key) {
            return;
        }
        let directory_editing = self.workspace.focus_panel.is_some_and(|pid| {
            self.workspace.panel(pid).is_some_and(
                |panel| matches!(&panel.content, PanelContent::Directory(dir) if dir.is_editing()),
            )
        });
        if key.key == Key::Tab && !key.ctrl && !key.alt && !directory_editing {
            self.cycle_focus_panel(key.shift);
            return;
        }

        let Some(pid) = self.workspace.focus_panel else {
            return;
        };
        let content_height = layout.panel(pid).map(|p| p.content.h).unwrap_or(10).max(1);
        let mut status_update: Option<String> = None;
        let mut visited_directory: Option<PathBuf> = None;
        let mut activate_file_view = false;
        let mut help_execute: Option<(String, InvocationContext)> = None;
        let mut submit_repl = false;
        let mut parent_dir = false;
        let mut rename_cursor = false;
        let mut filter_prompt = false;
        let mut preview_cursor = false;
        let mut repl_completion_update: Option<bool> = None;
        let mut close_repl_completion = false;
        let mut cancel_dir_edit = false;
        let mut commit_dir_edit = false;

        if let Some(panel) = self.workspace.panel_mut(pid) {
            match &mut panel.content {
                PanelContent::Directory(dir) => {
                    if let Some(edit) = dir.edit.as_mut() {
                        match key.key {
                            Key::Esc if !key.ctrl && !key.alt => cancel_dir_edit = true,
                            Key::Enter if !key.ctrl && !key.alt => commit_dir_edit = true,
                            _ => {
                                edit.buffer.handle_key(key, ctx.ticks());
                            }
                        }
                    } else {
                        match key.key {
                            Key::Left if key.alt => {
                                if dir.go_back() {
                                    visited_directory = Some(dir.path.clone());
                                    status_update =
                                        Some(format!("Directory: {}", dir.path.display()));
                                }
                            }
                            Key::Right if key.alt => {
                                if dir.go_forward() {
                                    visited_directory = Some(dir.path.clone());
                                    status_update =
                                        Some(format!("Directory: {}", dir.path.display()));
                                }
                            }
                            Key::Up => dir.move_cursor_rows(-1, key.shift),
                            Key::Down => dir.move_cursor_rows(1, key.shift),
                            Key::Left => dir.move_cursor(-1, key.shift),
                            Key::Right => dir.move_cursor(1, key.shift),
                            Key::PageUp => {
                                dir.move_cursor_rows(-(content_height as i32), key.shift)
                            }
                            Key::PageDown => dir.move_cursor_rows(content_height as i32, key.shift),
                            Key::Home => dir.move_cursor(-(dir.cursor as i32), key.shift),
                            Key::End => {
                                let max = dir.entries.len().saturating_sub(1) as i32;
                                dir.move_cursor(max, key.shift);
                            }
                            Key::Char('/') if !key.ctrl && !key.alt => filter_prompt = true,
                            Key::Char(' ') if !key.ctrl && !key.alt => preview_cursor = true,
                            Key::Char(' ') if key.ctrl => dir.toggle_cursor(),
                            Key::Char(ch) if !key.ctrl && !key.alt => {
                                if dir.type_ahead(ch, ctx.ticks())
                                    && !dir.type_ahead_query().is_empty()
                                {
                                    status_update =
                                        Some(format!("Go to: {}", dir.type_ahead_query()));
                                }
                            }
                            Key::Enter => activate_file_view = true,
                            Key::Backspace => parent_dir = true,
                            Key::Esc => dir.clear_selection(),
                            Key::Delete => {
                                status_update =
                                    Some("Use the `rm` command to delete selected files".into());
                            }
                            Key::F(2) if !key.shift => rename_cursor = true,
                            _ => {}
                        }
                    }
                }
                PanelContent::Editor(ed) => {
                    let before = ed.buffer.text().to_string();
                    if ed.buffer.handle_key(key, ctx.ticks()) && ed.buffer.text() != before {
                        status_update = Some(format!("{} (modified)", ed.file_name()));
                    }
                }
                PanelContent::Repl(repl) => match key.key {
                    Key::Char(' ') if key.ctrl => {
                        repl_completion_update = Some(true);
                    }
                    Key::Tab if !key.ctrl && !key.alt => {
                        repl_completion_update = Some(true);
                    }
                    Key::Enter if !key.ctrl => {
                        submit_repl = true;
                        close_repl_completion = true;
                    }
                    Key::Up if !key.ctrl => {
                        repl.history_prev();
                        close_repl_completion = true;
                    }
                    Key::Down if !key.ctrl => {
                        repl.history_next();
                        close_repl_completion = true;
                    }
                    Key::Char('l') if key.ctrl => {
                        repl.clear_output();
                        close_repl_completion = true;
                    }
                    Key::Esc => {
                        repl.input.clear_selection();
                        close_repl_completion = true;
                    }
                    _ => {
                        repl.input.handle_key(key, ctx.ticks());
                        repl_completion_update = Some(false);
                    }
                },
                PanelContent::Tasks(tasks) => match key.key {
                    Key::Up => tasks.move_selection(-1),
                    Key::Down => tasks.move_selection(1),
                    Key::PageUp => tasks.move_selection(-(content_height as i32)),
                    Key::PageDown => tasks.move_selection(content_height as i32),
                    Key::Home => tasks.set_selection(0),
                    Key::End => {
                        let max = tasks.task_ids.len().saturating_sub(1);
                        tasks.set_selection(max);
                    }
                    _ => {}
                },
                PanelContent::Search(search) => match key.key {
                    Key::Up => search.move_cursor(-1),
                    Key::Down => search.move_cursor(1),
                    Key::PageUp => search.move_cursor(-(content_height as i32)),
                    Key::PageDown => search.move_cursor(content_height as i32),
                    Key::Home => search.move_cursor(i32::MIN),
                    Key::End => search.move_cursor(i32::MAX),
                    Key::Enter if !key.ctrl && !key.alt => {
                        activate_file_view = true;
                    }
                    _ => {}
                },
                PanelContent::FileSet(file_set) => match key.key {
                    Key::Up => file_set.move_cursor(-1),
                    Key::Down => file_set.move_cursor(1),
                    Key::PageUp => file_set.move_cursor(-(content_height as i32)),
                    Key::PageDown => file_set.move_cursor(content_height as i32),
                    Key::Home => file_set.move_cursor(-(file_set.cursor as i32)),
                    Key::End => {
                        let max = file_set.paths.len().saturating_sub(1) as i32;
                        file_set.move_cursor(max);
                    }
                    Key::Enter => {
                        activate_file_view = true;
                    }
                    _ => {}
                },
                PanelContent::Help(help) => match key.key {
                    Key::Up if !key.ctrl && !key.alt => help.move_selection(-1),
                    Key::Down if !key.ctrl && !key.alt => help.move_selection(1),
                    Key::PageUp if !key.ctrl && !key.alt => {
                        help.move_selection(-(content_height as i32))
                    }
                    Key::PageDown if !key.ctrl && !key.alt => {
                        help.move_selection(content_height as i32)
                    }
                    Key::Home if !key.ctrl && !key.alt => help.set_selection(0),
                    Key::End if !key.ctrl && !key.alt => {
                        let max = help.entries.len().saturating_sub(1);
                        help.set_selection(max);
                    }
                    Key::Enter if !key.ctrl && !key.alt => {
                        if let Some(name) = help.selected_name() {
                            help_execute = Some((name, help.target_context.clone()));
                        }
                    }
                    Key::Backspace if !key.ctrl && !key.alt => {
                        help.pop_filter();
                        status_update = Some(format!("Help filter: {}", help.filter));
                    }
                    Key::Esc if !key.ctrl && !key.alt => {
                        if !help.filter.is_empty() {
                            help.clear_filter();
                            status_update = Some("Help filter cleared".into());
                        }
                    }
                    Key::Char(ch) if !key.ctrl && !key.alt => {
                        help.push_filter_char(ch);
                        status_update = Some(format!("Help filter: {}", help.filter));
                    }
                    _ => {}
                },
                PanelContent::Output(output) => match key.key {
                    Key::Up => {
                        output.buffer.scroll_by(-3);
                    }
                    Key::Down => {
                        output.buffer.scroll_by(3);
                    }
                    Key::PageUp => {
                        output.buffer.scroll_by(-(content_height as i32));
                    }
                    Key::PageDown => {
                        output.buffer.scroll_by(content_height as i32);
                    }
                    _ => {}
                },
                PanelContent::Preview(preview) => match key.key {
                    Key::Up => {
                        preview.buffer.scroll_by(-3);
                    }
                    Key::Down => {
                        preview.buffer.scroll_by(3);
                    }
                    Key::PageUp => {
                        preview.buffer.scroll_by(-(content_height as i32));
                    }
                    Key::PageDown => {
                        preview.buffer.scroll_by(content_height as i32);
                    }
                    _ => {}
                },
                PanelContent::OperationPlan(plan) => match key.key {
                    Key::Up => plan.move_cursor(-1),
                    Key::Down => plan.move_cursor(1),
                    Key::PageUp => plan.move_cursor(-(content_height as i32)),
                    Key::PageDown => plan.move_cursor(content_height as i32),
                    Key::Home => plan.set_cursor(0),
                    Key::End => {
                        let max = plan.len().saturating_sub(1);
                        plan.set_cursor(max);
                    }
                    Key::Char(' ') if !key.ctrl && !key.alt => plan.toggle_cursor_selection(),
                    Key::Esc if !key.ctrl && !key.alt => plan.clear_selection(),
                    _ => {}
                },
                PanelContent::Properties(properties) => match key.key {
                    Key::Up => {
                        properties.buffer.scroll_by(-3);
                    }
                    Key::Down => {
                        properties.buffer.scroll_by(3);
                    }
                    Key::PageUp => {
                        properties.buffer.scroll_by(-(content_height as i32));
                    }
                    Key::PageDown => {
                        properties.buffer.scroll_by(content_height as i32);
                    }
                    _ => {}
                },
                PanelContent::Compare(compare) => match key.key {
                    Key::Up => compare.move_cursor(-1),
                    Key::Down => compare.move_cursor(1),
                    Key::PageUp => compare.move_cursor(-(content_height as i32)),
                    Key::PageDown => compare.move_cursor(content_height as i32),
                    Key::Home => compare.set_cursor(0),
                    Key::End => compare.set_cursor(usize::MAX),
                    _ => {}
                },
                PanelContent::Terminal(_) => {}
                PanelContent::Places(places) => match key.key {
                    Key::Up => {
                        places.buffer.scroll_by(-3);
                    }
                    Key::Down => {
                        places.buffer.scroll_by(3);
                    }
                    Key::PageUp => {
                        places.buffer.scroll_by(-(content_height as i32));
                    }
                    Key::PageDown => {
                        places.buffer.scroll_by(content_height as i32);
                    }
                    _ => {}
                },
            }
        }
        if let Some(path) = visited_directory {
            self.workspace.note_directory_visit(&path);
        }
        if close_repl_completion {
            self.repl_completion = None;
        } else if let Some(explicit) = repl_completion_update {
            self.refresh_repl_completion(pid, explicit);
        }
        if let Some(msg) = status_update {
            self.set_status(msg);
        }
        if cancel_dir_edit {
            if let Some(panel) = self.workspace.panel_mut(pid)
                && let PanelContent::Directory(dir) = &mut panel.content
            {
                dir.cancel_wdir_edit();
            }
            self.set_status("WDired edit cancelled");
        }
        if commit_dir_edit && let Err(err) = self.commit_wdir_edit(pid) {
            self.set_error(err);
        }
        if let Some(panel) = self.workspace.panel_mut(pid) {
            match &mut panel.content {
                PanelContent::Directory(dir) => dir.ensure_cursor_visible(content_height),
                PanelContent::FileSet(file_set) => file_set.ensure_cursor_visible(content_height),
                PanelContent::Compare(compare) => compare.ensure_cursor_visible(content_height),
                PanelContent::OperationPlan(plan) => plan.ensure_cursor_visible(content_height),
                _ => {}
            }
        }
        if activate_file_view && let Err(err) = self.activate_file_view(pid) {
            self.set_error(err);
        }
        if rename_cursor {
            self.begin_inline_rename(pid);
        }
        if filter_prompt {
            self.open_filter_prompt(pid);
        }
        if preview_cursor {
            self.preview_cursor_entry(pid);
        }
        if let Some((name, target_context)) = help_execute
            && let Err(err) = self.dispatch_action(ActionRequest::new(
                name,
                target_context,
                ActionSource::Shortcut,
            ))
        {
            self.set_error(err);
        }
        if parent_dir {
            let moved_path = if let Some(panel) = self.workspace.panel_mut(pid)
                && let PanelContent::Directory(dir) = &mut panel.content
                && dir.go_parent()
            {
                Some(dir.path.clone())
            } else {
                None
            };
            if let Some(path) = moved_path {
                self.workspace.note_directory_visit(&path);
                self.set_status(format!("Directory: {}", path.display()));
            } else {
                self.set_status("Already at filesystem root");
            }
        }
        if submit_repl {
            let (code, context) = {
                let context = self
                    .workspace
                    .context_for_target(CommandTarget::Panel(pid))
                    .unwrap_or(InvocationContext::Repl {
                        column: 0,
                        panel: pid.0,
                    });
                let code = if let Some(panel) = self.workspace.panel_mut(pid)
                    && let PanelContent::Repl(repl) = &mut panel.content
                {
                    repl.take_input()
                } else {
                    None
                };
                (code, context)
            };
            if let Some(code) = code {
                if let Some(panel) = self.workspace.panel_mut(pid)
                    && let PanelContent::Repl(repl) = &mut panel.content
                {
                    repl.pending = repl.pending.saturating_add(1);
                }
                if !self.scheme.eval(code, context) {
                    self.set_error("Scheme runtime is unavailable");
                }
            }
        }
    }
}
