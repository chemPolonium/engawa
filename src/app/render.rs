use super::*;

impl EngawaApp {
    fn column_grip_state(&self, column: ColumnId) -> ResizeGripState {
        if matches!(
            &self.drag,
            Some(DragState::ColumnResize { source_column, .. }) if *source_column == column
        ) || matches!(
            &self.drag,
            Some(DragState::ColumnMove { column: moved, .. }) if *moved == column
        ) || matches!(self.drag, Some(DragState::ColumnBalance))
        {
            ResizeGripState::Dragging
        } else if self.hovered_grip == Some(GripHover::Column(column)) {
            ResizeGripState::Hovered
        } else {
            ResizeGripState::Normal
        }
    }

    fn panel_grip_state(&self, panel: PanelId, column: ColumnId) -> ResizeGripState {
        if matches!(
            &self.drag,
            Some(DragState::PanelDrag { panel: dragged, .. }) if *dragged == panel
        ) || matches!(
            &self.drag,
            Some(DragState::PanelSwap { panel: dragged, .. }) if *dragged == panel
        ) || matches!(
            &self.drag,
            Some(DragState::PanelBalance { column: balanced }) if *balanced == column
        ) {
            ResizeGripState::Dragging
        } else if self.hovered_grip == Some(GripHover::Panel(panel)) {
            ResizeGripState::Hovered
        } else {
            ResizeGripState::Normal
        }
    }

    fn draw_modal(&mut self, view: &mut View<'_>, width: u16, height: u16) {
        let theme = self.palette();
        let p = theme.palette;
        let has_modal = match self.modal.as_ref() {
            Some(Modal::Prompt { .. }) => 1,
            Some(Modal::Confirm { .. }) => 2,
            Some(Modal::QuickPick(_)) => 3,
            None => 0,
        };
        if has_modal == 0 {
            return;
        }
        view.darken(view.rect(), 0.25);
        if has_modal == 1 {
            let (title, hint, error) = match self.modal.as_ref() {
                Some(Modal::Prompt {
                    title,
                    purpose,
                    error,
                    ..
                }) => {
                    let hint = match purpose {
                        PromptPurpose::CopyTo { .. } => {
                            "Enter destination (Tab completes, %VAR%/$VAR expands)  ·  Enter confirm  ·  Esc cancel"
                        }
                        PromptPurpose::Rename { .. } => {
                            "Enter new name (Tab completes)  ·  Enter confirm  ·  Esc cancel"
                        }
                        PromptPurpose::RenamePlanTarget { .. } => {
                            "Enter plan target path (Tab completes)  ·  Enter update  ·  Esc cancel"
                        }
                        PromptPurpose::Mkdir { .. } => {
                            "Enter directory name (Tab completes)  ·  Enter confirm  ·  Esc cancel"
                        }
                        PromptPurpose::NewFile { .. } => {
                            "Enter file name (Tab completes)  ·  Enter confirm  ·  Esc cancel"
                        }
                        PromptPurpose::SaveEditorAs { .. } => {
                            "Enter file path (Tab completes, %VAR%/$VAR expands)  ·  Enter save  ·  Esc cancel"
                        }
                        PromptPurpose::SetFilter { .. } => {
                            "Enter filter text  ·  Enter apply  ·  Esc cancel"
                        }
                        PromptPurpose::NavigatePath { .. } => {
                            "Enter directory path (Tab completes, %VAR%/$VAR expands)  ·  Enter go  ·  Esc cancel"
                        }
                        PromptPurpose::SearchPattern { .. } => {
                            "Enter name pattern  ·  Enter search  ·  Esc cancel"
                        }
                        PromptPurpose::ContentSearchPattern { .. } => {
                            "Enter content pattern  ·  Enter grep  ·  Esc cancel"
                        }
                        PromptPurpose::SearchFilter { .. } => {
                            "Enter result filter  ·  Enter apply  ·  Esc cancel"
                        }
                        PromptPurpose::HelpFilter { .. } => {
                            "Enter command filter  ·  Enter apply  ·  Esc cancel"
                        }
                        PromptPurpose::EditorFind { .. } => {
                            "Enter text to find  ·  Enter select match  ·  Esc cancel"
                        }
                        PromptPurpose::AddToFileSet { .. } => {
                            "Enter path(s) or .fset file (Tab completes)  ·  Enter add  ·  Esc cancel"
                        }
                        PromptPurpose::ExportFileSet { .. } => {
                            "Enter .fset path (Tab completes)  ·  Enter export  ·  Esc cancel"
                        }
                        PromptPurpose::BatchRename { .. } => {
                            "Enter rename pattern  ·  Enter preview  ·  Esc cancel"
                        }
                        PromptPurpose::RunCommand { .. } => {
                            "Enter command line (shells open terminal)  ·  Enter run  ·  Esc cancel"
                        }
                        PromptPurpose::SelectPattern { regex: false, .. } => {
                            "Enter wildcard (*, ?, [..])  ·  Enter select  ·  Esc cancel"
                        }
                        PromptPurpose::SelectPattern { regex: true, .. } => {
                            "Enter regular expression (indexed text matches)  ·  Enter select  ·  Esc cancel"
                        }
                        PromptPurpose::FileSetCombine { op, .. } => match op {
                            FileSetOp::Union => {
                                "Enter path(s) or .fset file to merge (; separated)  ·  Enter apply  ·  Esc cancel"
                            }
                            FileSetOp::Intersect => {
                                "Enter path(s) or .fset file to intersect with  ·  Enter apply  ·  Esc cancel"
                            }
                            FileSetOp::Exclude => {
                                "Enter path(s) or .fset file to exclude  ·  Enter apply  ·  Esc cancel"
                            }
                        },
                    };
                    (title.clone(), hint, error.clone())
                }
                _ => return,
            };
            let (mrect, _) = modal_geometry(width, height);
            let h = if error.is_some() { 9 } else { 8 };
            let mrect = Rect::new(
                mrect.x,
                mrect.y,
                mrect.w,
                h.min(height.saturating_sub(mrect.y)),
            );
            view.cover(mrect, Style::new().fg(p.text).bg(p.popup));
            view.outline(mrect, Line::medium(p.border));
            view.print(
                mrect.x.saturating_add(2),
                mrect.y.saturating_add(1),
                &title,
                Style::new().fg(p.text).bold(),
            );
            let input_y = mrect.y.saturating_add(3);
            let input_rect = Rect::new(
                mrect.x.saturating_add(2),
                input_y,
                mrect.w.saturating_sub(4),
                1,
            );
            if let Some(Modal::Prompt { input, .. }) = self.modal.as_mut() {
                input.render(view, input_rect, &p, p.input, true, self.ticks);
            }
            view.print(
                mrect.x.saturating_add(2),
                mrect.y.saturating_add(5),
                hint,
                Style::new().fg(p.muted),
            );
            if let Some(error) = error {
                view.print(
                    mrect.x.saturating_add(2),
                    mrect.y.saturating_add(6),
                    &format!("! {error}"),
                    Style::new().fg(p.error).bold(),
                );
            }
        } else if has_modal == 2 {
            let (title, message, allow_skip, dangerous) = match self.modal.as_ref() {
                Some(Modal::Confirm {
                    title,
                    message,
                    purpose,
                    allow_skip,
                }) => (
                    title.clone(),
                    message.clone(),
                    *allow_skip,
                    matches!(
                        purpose,
                        ConfirmPurpose::Operation { plan }
                            if plan.confirmation == ConfirmationPolicy::Danger
                                || plan.kind.destructive()
                    ) || matches!(purpose, ConfirmPurpose::ResolveConflict { .. }),
                ),
                _ => return,
            };
            let (mrect, _, _) = modal_confirm_rects(width, height);
            let (yes, skip, no) = confirm_button_rects(mrect, allow_skip);
            view.cover(mrect, Style::new().fg(p.text).bg(p.popup));
            view.outline(
                mrect,
                Line::medium(if dangerous { p.error } else { p.border }),
            );
            let display_title = if dangerous {
                format!("DANGER — {title}")
            } else {
                title
            };
            view.print(
                mrect.x.saturating_add(2),
                mrect.y.saturating_add(1),
                &display_title,
                Style::new()
                    .fg(if dangerous { p.error } else { p.text })
                    .bold(),
            );
            for (i, line) in message.lines().take(4).enumerate() {
                view.print(
                    mrect.x.saturating_add(2),
                    mrect.y.saturating_add(2 + i as u16),
                    line,
                    Style::new().fg(p.text),
                );
            }
            let confirm_color = if dangerous { p.error } else { p.primary };
            view.fill_style(yes, Style::new().fg(p.background).bg(confirm_color).bold());
            view.print(
                yes.x + 1,
                yes.y,
                if allow_skip { "Overwrite" } else { "Yes" },
                Style::new().fg(p.background).bg(confirm_color).bold(),
            );
            if let Some(skip) = skip {
                view.fill_style(skip, Style::new().fg(p.background).bg(p.secondary));
                view.print(
                    skip.x + 1,
                    skip.y,
                    "Skip",
                    Style::new().fg(p.background).bg(p.secondary),
                );
            }
            view.fill_style(no, Style::new().fg(p.text).bg(p.secondary));
            view.print(
                no.x + 1,
                no.y,
                "Cancel",
                Style::new().fg(p.text).bg(p.secondary),
            );
            let batch_conflict = matches!(
                self.modal.as_ref(),
                Some(Modal::Confirm {
                    purpose: ConfirmPurpose::ResolveConflict { conflicts, .. },
                    ..
                }) if conflicts.len() > 1
            );
            let hint = if batch_conflict {
                "Enter = Overwrite · S = Skip · O = Overwrite all · K = Skip all · Esc = Cancel"
            } else if allow_skip {
                "Enter = Overwrite · S = Skip (per file) · Esc = Cancel"
            } else {
                "Enter = Yes · Esc = Cancel"
            };
            view.print(
                mrect.x.saturating_add(2),
                mrect.y.saturating_add(8),
                hint,
                Style::new().fg(p.muted),
            );
        } else {
            let ticks = self.ticks;
            let rect = quick_pick_rect(width, height);
            view.cover(rect, Style::new().fg(p.text).bg(p.popup));
            view.outline(rect, Line::medium(p.border));
            let Some(Modal::QuickPick(state)) = self.modal.as_mut() else {
                return;
            };
            view.print(
                rect.x.saturating_add(2),
                rect.y.saturating_add(1),
                &fit_line(&state.title, rect.w.saturating_sub(4) as usize),
                Style::new().fg(p.text).bold(),
            );
            view.print(
                rect.x.saturating_add(2),
                rect.y.saturating_add(2),
                ">",
                Style::new().fg(p.accent).bold(),
            );
            let input_rect = quick_pick_input_rect(rect);
            state
                .input
                .render(view, input_rect, &p, p.input, true, ticks);
            let list_rect = quick_pick_list_rect(rect);
            let rows = list_rect.h as usize;
            let start = state.visible_start(rows);
            let list_width = list_rect.w.saturating_sub(2) as usize;
            for row in 0..rows {
                let index = start + row;
                let Some(item_index) = state.filtered.get(index).copied() else {
                    break;
                };
                let Some(item) = state.items.get(item_index) else {
                    continue;
                };
                let y = list_rect.y.saturating_add(row as u16);
                let selected = index == state.selected;
                let style = if selected {
                    Style::new().fg(p.background).bg(p.accent).bold()
                } else if item.unavailable.is_some() {
                    Style::new().fg(p.dim)
                } else {
                    Style::new().fg(p.text)
                };
                if selected {
                    view.fill_style(Rect::new(list_rect.x, y, list_rect.w, 1), style);
                }
                let row_text = if item.detail.is_empty() {
                    item.label.clone()
                } else {
                    format!("{}  {}", item.label, item.detail)
                };
                view.print(
                    list_rect.x.saturating_add(1),
                    y,
                    &fit_line(&row_text, list_width),
                    style,
                );
            }
            let status_y = rect.bottom().saturating_sub(2);
            let status = if let Some(err) = &state.error {
                format!("! {err}")
            } else if state.loading {
                format!("Scanning... {} path(s) found", state.items.len())
            } else if state.filtered.is_empty() {
                "No matches".into()
            } else {
                let capped = if state.capped {
                    format!(" (capped at {LOCATE_PATH_LIMIT})")
                } else {
                    String::new()
                };
                format!(
                    "{} / {} result(s){}",
                    state.selected + 1,
                    state.filtered.len(),
                    capped
                )
            };
            view.print(
                rect.x.saturating_add(2),
                status_y,
                &fit_line(&status, rect.w.saturating_sub(4) as usize),
                Style::new().fg(if state.error.is_some() {
                    p.error
                } else {
                    p.muted
                }),
            );
            let hint = match state.kind {
                QuickPickKind::Command => {
                    "Type to filter  ·  Up/Down select  ·  Enter run  ·  Esc cancel"
                }
                QuickPickKind::Locate => {
                    "Type to filter paths  ·  Up/Down select  ·  Enter open  ·  Esc cancel"
                }
            };
            view.print(
                rect.x.saturating_add(2),
                rect.bottom().saturating_sub(1),
                &fit_line(hint, rect.w.saturating_sub(4) as usize),
                Style::new().fg(p.muted),
            );
        }
    }
}

impl App for EngawaApp {
    fn update(&mut self, ctx: &mut Context, event: Event) {
        self.handle_event(ctx, event);
    }

    fn draw(&mut self, view: &mut View<'_>) {
        let theme = self.palette();
        let p = theme.palette;
        let width = view.width();
        let height = view.height();
        let controls_width = view.window_controls_rect().map(|r| r.w).unwrap_or(0);
        self.workspace.sync_preview_panels();
        let layout = self.workspace.layout(width, height, controls_width);
        self.refresh_command_annotations();

        view.fill_style(view.rect(), Style::new().fg(p.text).bg(p.background));

        // Global command bar.
        let mode = self.mode;
        let global_focused = mode == CommandMode::Edit
            && self.workspace.focus_command == Some(CommandTarget::Global);
        self.workspace.global_command.render(
            view,
            layout.global_bar,
            &p,
            p.input,
            global_focused,
            self.ticks,
        );

        // Status / drag strip.
        if !layout.drag_rect.is_empty() {
            view.fill_style(layout.drag_rect, Style::new().fg(p.muted).bg(p.status_bar));
            let mut reg = view.region(layout.drag_rect);
            let (text, text_style) = if let Some(feedback) = &self.drag_feedback {
                (
                    feedback.message.clone(),
                    Style::new()
                        .fg(Self::drag_tone_color(&p, feedback.tone))
                        .bg(p.status_bar)
                        .bold(),
                )
            } else if let Some(hint) = &self.hover_hint {
                (
                    hint.clone(),
                    Style::new().fg(p.strong).bg(p.status_bar).bold(),
                )
            } else {
                (
                    self.status.clone(),
                    Style::new().fg(p.muted).bg(p.status_bar),
                )
            };
            let msg = fit_line(&text, layout.drag_rect.w.saturating_sub(2) as usize);
            reg.print(1.min(reg.width()), 0, &msg, text_style);
            view.add_window_drag_rect(layout.drag_rect);
        }

        // Mode toggle button.
        if !layout.mode_button.is_empty() {
            let bg = if mode == CommandMode::Edit {
                p.warning_bg
            } else {
                p.accent_bg
            };
            view.fill_style(layout.mode_button, Style::new().fg(p.text).bg(bg).bold());
            view.print(
                layout.mode_button.x,
                0,
                mode.label(),
                Style::new().fg(p.text).bg(bg).bold(),
            );
        }

        // Columns, command bars and panels.
        for col_geom in &layout.columns {
            let Some(col_index) = self.workspace.column_index(col_geom.id) else {
                continue;
            };
            let col_focused_cmd = mode == CommandMode::Edit
                && self.workspace.focus_command == Some(CommandTarget::Column(col_geom.id));
            {
                let col = &mut self.workspace.columns[col_index];
                col.command.render(
                    view,
                    col_geom.command_bar,
                    &p,
                    p.status_bar,
                    col_focused_cmd,
                    self.ticks,
                );
            }
            if !col_geom.grip.is_empty() {
                let _ =
                    render_resize_grip(view, col_geom.grip, self.column_grip_state(col_geom.id));
            }
            if col_geom.panels.is_empty() && col_geom.body.h > 0 {
                view.fill_style(col_geom.body, Style::new().fg(p.muted).bg(p.background));
                view.print(
                    col_geom.body.x.saturating_add(1),
                    col_geom.body.y,
                    "(empty column — add a panel from the column command bar)",
                    Style::new().fg(p.muted).italic(),
                );
            }
            for panel_geom in &col_geom.panels {
                let Some(pi) = self.workspace.columns[col_index]
                    .panels
                    .iter()
                    .position(|p| p.id == panel_geom.id)
                else {
                    continue;
                };
                let focused = self.workspace.focus_panel == Some(panel_geom.id)
                    && self.workspace.focus_command.is_none();
                let hovered = !focused && self.hovered_panel == Some(panel_geom.id);
                let cmd_focused = mode == CommandMode::Edit
                    && self.workspace.focus_command == Some(CommandTarget::Panel(panel_geom.id));
                let panel_grip_state = self.panel_grip_state(panel_geom.id, col_geom.id);
                let panel = &mut self.workspace.columns[col_index].panels[pi];
                let title = panel.title();
                let header_bg = if focused || hovered {
                    p.header
                } else {
                    p.panel_alt
                };
                view.fill_style(panel_geom.header, Style::new().fg(p.text).bg(header_bg));
                panel.command.set_wrap_prefix(
                    &title,
                    Style::new()
                        .fg(if focused {
                            p.accent
                        } else if hovered {
                            p.strong
                        } else {
                            p.text
                        })
                        .bg(header_bg)
                        .bold(),
                );
                panel.command.render(
                    view,
                    panel_geom.command_bar,
                    &p,
                    header_bg,
                    cmd_focused,
                    self.ticks,
                );
                // Default Canvat 3×1 resize grip at the top-right corner.
                if !panel_geom.grip.is_empty() {
                    let _ = render_resize_grip(view, panel_geom.grip, panel_grip_state);
                }
                // Panel content.
                match &mut panel.content {
                    PanelContent::Directory(dir) => {
                        let content = panel_geom.content;
                        if dir.edit.is_none() {
                            let scrollbar = u16::from(content.w > 4);
                            dir.set_view_width(content.w.saturating_sub(scrollbar));
                        }
                        if let Some(edit) = dir.edit.as_mut() {
                            if content.h > 0 {
                                let header = Rect::new(content.x, content.y, content.w, 1);
                                let header_bg = if focused { p.header } else { p.panel_alt };
                                let label = format!(
                                    "WDired {} · {} file(s) · Enter/Ctrl+S commit · Esc cancel",
                                    dir.path.display(),
                                    edit.originals.len()
                                );
                                let mut header_view = view.region(header);
                                header_view.fill_style(
                                    Rect::new(0, 0, header.w, 1),
                                    Style::new().fg(p.accent).bg(header_bg),
                                );
                                header_view.print(
                                    0,
                                    0,
                                    &label,
                                    Style::new().fg(p.accent).bg(header_bg).bold(),
                                );
                            }
                            if content.h > 1 {
                                let edit_rect = Rect::new(
                                    content.x,
                                    content.y.saturating_add(1),
                                    content.w,
                                    content.h.saturating_sub(1),
                                );
                                edit.buffer.render(
                                    view,
                                    edit_rect,
                                    &p,
                                    p.input,
                                    focused && self.modal.is_none(),
                                    self.ticks,
                                );
                            }
                        } else {
                            dir.buffer
                                .render(view, content, &p, p.panel, focused, self.ticks);
                        }
                    }
                    PanelContent::Editor(ed) => {
                        ed.buffer.render(
                            view,
                            panel_geom.content,
                            &p,
                            p.panel,
                            focused,
                            self.ticks,
                        );
                    }
                    PanelContent::Repl(repl) => {
                        let content = panel_geom.content;
                        // The prompt is a non-editable prefix flowing with the
                        // input text, so long expressions wrap like Acme tags
                        // and the input area grows upward as needed.
                        repl.input
                            .set_wrap_prefix("> ", Style::new().fg(p.accent).bg(p.input).bold());
                        let input_h = repl_input_height(&repl.input, content);
                        let output_h = content.h.saturating_sub(input_h);
                        if output_h > 0 {
                            let output_rect = Rect::new(content.x, content.y, content.w, output_h);
                            repl.output
                                .render(view, output_rect, &p, p.panel, false, self.ticks);
                        }
                        if input_h > 0 {
                            let input_y = content.y.saturating_add(output_h);
                            let input_rect = Rect::new(content.x, input_y, content.w, input_h);
                            repl.input
                                .render(view, input_rect, &p, p.input, focused, self.ticks);
                            if repl.pending > 0 {
                                view.print(
                                    content.right().saturating_sub(2),
                                    input_y.saturating_add(input_h.saturating_sub(1)),
                                    "…",
                                    Style::new().fg(p.muted).bg(p.input),
                                );
                            }
                        }
                        if focused
                            && let Some(comp) = self.repl_completion.as_ref()
                            && comp.panel == panel_geom.id
                        {
                            draw_repl_completion_popup(view, content, comp, &p);
                        }
                    }
                    PanelContent::Tasks(tasks) => {
                        tasks.buffer.render(
                            view,
                            panel_geom.content,
                            &p,
                            p.panel,
                            focused,
                            self.ticks,
                        );
                    }
                    PanelContent::Search(search) => {
                        search.buffer.render(
                            view,
                            panel_geom.content,
                            &p,
                            p.panel,
                            focused,
                            self.ticks,
                        );
                    }
                    PanelContent::FileSet(file_set) => {
                        file_set.buffer.render(
                            view,
                            panel_geom.content,
                            &p,
                            p.panel,
                            focused,
                            self.ticks,
                        );
                    }
                    PanelContent::Help(help) => {
                        help.buffer.render(
                            view,
                            panel_geom.content,
                            &p,
                            p.panel,
                            focused,
                            self.ticks,
                        );
                    }
                    PanelContent::Output(output) => {
                        output.buffer.render(
                            view,
                            panel_geom.content,
                            &p,
                            p.panel,
                            focused,
                            self.ticks,
                        );
                    }
                    PanelContent::Preview(preview) => {
                        preview.buffer.render(
                            view,
                            panel_geom.content,
                            &p,
                            p.panel,
                            focused,
                            self.ticks,
                        );
                    }
                    PanelContent::Properties(properties) => {
                        properties.buffer.render(
                            view,
                            panel_geom.content,
                            &p,
                            p.panel,
                            focused,
                            self.ticks,
                        );
                    }
                    PanelContent::Compare(compare) => {
                        compare.buffer.render(
                            view,
                            panel_geom.content,
                            &p,
                            p.panel,
                            focused,
                            self.ticks,
                        );
                    }
                    PanelContent::OperationPlan(plan) => {
                        plan.buffer.render(
                            view,
                            panel_geom.content,
                            &p,
                            p.panel,
                            focused,
                            self.ticks,
                        );
                    }
                    PanelContent::Places(places) => {
                        places.buffer.render(
                            view,
                            panel_geom.content,
                            &p,
                            p.panel,
                            focused,
                            self.ticks,
                        );
                    }
                    PanelContent::Terminal(terminal) => {
                        terminal.render(
                            view,
                            panel_geom.content,
                            &p,
                            focused && self.modal.is_none(),
                            self.ticks,
                        );
                    }
                }
                if focused && !panel_geom.header.is_empty() {
                    view.hline(
                        panel_geom.header.x,
                        panel_geom.header.bottom(),
                        panel_geom.header.w,
                        Line::medium(p.accent),
                    );
                } else if hovered && !panel_geom.header.is_empty() {
                    view.hline(
                        panel_geom.header.x,
                        panel_geom.header.bottom(),
                        panel_geom.header.w,
                        Line::thin(p.border),
                    );
                }
                // Boundary rule at panel top (does not occupy a cell).
                if panel_geom.rect.y > col_geom.body.y {
                    let line = if focused {
                        Line::medium(p.accent)
                    } else if hovered {
                        Line::thin(p.border)
                    } else {
                        Line::thin(p.border_soft)
                    };
                    view.hline(
                        panel_geom.rect.x,
                        panel_geom.rect.y,
                        panel_geom.rect.w,
                        line,
                    );
                }
            }
        }
        self.draw_drag_feedback(view, &layout, &p);
        if let Some(comp) = self.command_completion.as_ref()
            && let Some(bar) = Self::command_bar_rect(&layout, comp.target)
        {
            draw_command_completion_popup(view, bar, width, height, comp, &p);
        }
        let ticks = self.ticks;
        if let Some(rename) = self.inline_rename.as_mut()
            && let Some(geom) = layout.panel(rename.panel)
            && geom.content.h > 0
        {
            let area = Rect::new(geom.content.x, geom.content.y, geom.content.w, 1);
            view.fill_style(area, Style::new().fg(p.text).bg(p.input));
            view.outline(area, Line::medium(p.accent));
            let label = "Rename: ";
            view.print(
                area.x.saturating_add(1),
                area.y,
                label,
                Style::new().fg(p.accent).bg(p.input).bold(),
            );
            let label_w = text_width(label);
            let input_x = area.x.saturating_add(1).saturating_add(label_w);
            let input_w = area.w.saturating_sub(label_w).saturating_sub(2);
            if input_w > 0 {
                rename.input.render(
                    view,
                    Rect::new(input_x, area.y, input_w, 1),
                    &p,
                    p.input,
                    true,
                    ticks,
                );
            }
        }

        // Pixel divider rules between columns (never occupy a character cell).
        for divider in &layout.dividers {
            let active = matches!(
                &self.drag,
                Some(DragState::ColumnResize { index, .. }) if *index == divider.index
            );
            if divider.boundary_x > 0 && divider.boundary_x < width {
                view.vline(
                    divider.boundary_x,
                    layout.workspace.y,
                    layout.workspace.h,
                    if active {
                        Line::medium(p.accent)
                    } else {
                        Line::thin(p.border)
                    },
                );
            }
        }

        // Footer status bar.
        if !layout.footer.is_empty() {
            view.fill_style(layout.footer, Style::new().fg(p.muted).bg(p.status_bar));
            let selected = self.focused_selection_count();
            let left = if selected > 1 {
                format!(
                    "{} · {} task(s) active · {} selected",
                    self.status,
                    self.tasks.active_count(),
                    selected
                )
            } else {
                format!(
                    "{} · {} task(s) active",
                    self.status,
                    self.tasks.active_count()
                )
            };
            let hint = "Ctrl+E edit/use · Ctrl+S save · Ctrl+W close · Ctrl+Q quit";
            let hint_w = text_width(hint);
            let show_hint = layout.footer.w > hint_w + 12;
            let left_width = if show_hint {
                layout.footer.w.saturating_sub(hint_w + 3)
            } else {
                layout.footer.w.saturating_sub(2)
            };
            let left = fit_line(&left, left_width as usize);
            view.print(
                1.min(layout.footer.w),
                layout.footer.y,
                &left,
                Style::new().fg(p.muted).bg(p.status_bar),
            );
            if show_hint {
                view.print(
                    layout.footer.right().saturating_sub(hint_w + 1),
                    layout.footer.y,
                    hint,
                    Style::new().fg(p.dim).bg(p.status_bar).dim(),
                );
            }
        }

        // Modal overlay.
        if self.modal.is_some() {
            self.draw_modal(view, width, height);
        }
    }
}
