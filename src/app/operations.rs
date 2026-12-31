use super::*;

impl EngawaApp {
    #[cfg(test)]
    pub(super) fn finish_copy_prompt(
        &mut self,
        sources: Vec<PathBuf>,
        target: PathBuf,
        move_op: bool,
    ) {
        let scope_label = format!("{} selected item(s)", sources.len());
        self.finish_copy_prompt_scoped(sources, target, move_op, &scope_label);
    }

    pub(super) fn finish_copy_prompt_scoped(
        &mut self,
        sources: Vec<PathBuf>,
        target: PathBuf,
        move_op: bool,
        scope_label: &str,
    ) {
        let kind = if move_op {
            OperationKind::Move
        } else {
            OperationKind::Copy
        };
        self.request_operation(kind, sources, target, scope_label.to_string(), None);
    }

    pub(super) fn check_transfer_destination(
        &mut self,
        sources: &[PathBuf],
        target: &Path,
    ) -> bool {
        let target_is_dir = target.is_dir();
        if sources.len() > 1 && !target_is_dir {
            self.set_error("destination must be an existing directory for multiple items");
            return false;
        }
        if target_is_dir
            && !sources.is_empty()
            && sources.iter().all(|src| src.parent() == Some(target))
        {
            self.set_status(format!("Items are already in {}", target.display()));
            return false;
        }
        true
    }

    pub(super) fn request_operation(
        &mut self,
        kind: OperationKind,
        sources: Vec<PathBuf>,
        target: PathBuf,
        scope_label: String,
        source_panel: Option<PanelId>,
    ) {
        if !self.check_transfer_destination(&sources, &target) {
            return;
        }
        let conflict_policy = if kind == OperationKind::Link {
            ConflictPolicy::Fail
        } else {
            ConflictPolicy::Ask
        };
        let confirmation = if kind == OperationKind::Move {
            ConfirmationPolicy::Danger
        } else {
            ConfirmationPolicy::Never
        };
        match FileOperationPlan::transfer(
            kind,
            sources,
            target,
            conflict_policy,
            confirmation,
            scope_label,
            source_panel,
        ) {
            Ok(plan) => self.begin_operation_plan(plan),
            Err(err) => self.set_error(err),
        }
    }

    /// Legacy helper retained for tests and simple copy paths; interactive
    /// operations should build a full `FileOperationPlan`.
    pub(super) fn request_transfer(
        &mut self,
        sources: Vec<PathBuf>,
        target: PathBuf,
        move_op: bool,
    ) {
        let kind = if move_op {
            OperationKind::Move
        } else {
            OperationKind::Copy
        };
        let scope_label = format!("{} item(s)", sources.len());
        self.request_operation(kind, sources, target, scope_label, None);
    }

    pub(super) fn begin_operation_plan(&mut self, plan: FileOperationPlan) {
        // Simple plans keep the lightweight confirmation/conflict flow.
        // Multi-entry plans expand into an Operation Plan panel for review.
        if plan.entries.len() > 1 {
            let column = plan
                .source_panel
                .and_then(|pid| self.workspace.panel_column(pid))
                .or_else(|| self.target_column_for_context(&InvocationContext::Global));
            let id = self.workspace.add_operation_plan_panel(column, plan);
            if let Some(column) = self.workspace.panel_column(id) {
                self.workspace.active_column = Some(column);
            }
            self.workspace.focus_panel = Some(id);
            self.workspace.focus_command = None;
            self.set_status(
                "Operation plan: review entries, then run `apply` (or `skip` / `overwrite` / `rename` / `cancel`)",
            );
            return;
        }
        if plan.confirmation == ConfirmationPolicy::Danger {
            let (title, message) = plan.confirm_text();
            self.modal = Some(Modal::Confirm {
                title,
                message,
                purpose: ConfirmPurpose::Operation { plan },
                allow_skip: false,
            });
            return;
        }
        self.continue_operation_plan(plan);
    }

    pub(super) fn compare_panel_for_action(
        &self,
        context: &InvocationContext,
    ) -> Result<PanelId, String> {
        if let Some(pid) = Self::context_panel_id(context) {
            return match self.workspace.panel(pid) {
                Some(panel) if matches!(panel.content, PanelContent::Compare(_)) => Ok(pid),
                Some(_) => Err("command requires a Compare panel context".into()),
                None => Err("context panel no longer exists".into()),
            };
        }
        if matches!(context, InvocationContext::Global)
            && let Some(pid) = self.workspace.focus_panel
            && self
                .workspace
                .panel(pid)
                .is_some_and(|panel| matches!(panel.content, PanelContent::Compare(_)))
        {
            return Ok(pid);
        }
        Err("command requires a Compare panel context".into())
    }

    /// Resolve a Compare panel when the context is a Compare panel or a global
    /// command targeting the focused Compare panel.
    pub(super) fn optional_compare_panel(&self, context: &InvocationContext) -> Option<PanelId> {
        if let Some(pid) = Self::context_panel_id(context) {
            return self
                .workspace
                .panel(pid)
                .is_some_and(|panel| matches!(panel.content, PanelContent::Compare(_)))
                .then_some(pid);
        }
        if matches!(context, InvocationContext::Global) {
            return self.workspace.focus_panel.filter(|pid| {
                self.workspace
                    .panel(*pid)
                    .is_some_and(|panel| matches!(panel.content, PanelContent::Compare(_)))
            });
        }
        None
    }

    pub(super) fn sync_compare_entry(
        &mut self,
        context: &InvocationContext,
        direction: Option<crate::compare::SyncDirection>,
    ) -> Result<(), String> {
        let pid = self.compare_panel_for_action(context)?;
        let (entry, left, right) = {
            let Some(PanelContent::Compare(compare)) =
                self.workspace.panel(pid).map(|panel| &panel.content)
            else {
                return Err("Compare panel no longer exists".into());
            };
            let entry = compare
                .cursor_entry()
                .cloned()
                .ok_or_else(|| "no Compare entry selected".to_string())?;
            (entry, compare.left.clone(), compare.right.clone())
        };
        if entry.status.equal() {
            return Err("cursor entry is identical on both sides".into());
        }
        let (source, target, side) = match direction {
            Some(crate::compare::SyncDirection::Left) => {
                let source = entry
                    .right_path
                    .clone()
                    .ok_or_else(|| "nothing on the right to sync left".to_string())?;
                let target = entry
                    .left_path
                    .clone()
                    .unwrap_or_else(|| left.join(&entry.relative));
                (source, target, "left")
            }
            Some(crate::compare::SyncDirection::Right) => {
                let source = entry
                    .left_path
                    .clone()
                    .ok_or_else(|| "nothing on the left to sync right".to_string())?;
                let target = entry
                    .right_path
                    .clone()
                    .unwrap_or_else(|| right.join(&entry.relative));
                (source, target, "right")
            }
            None => match entry.status {
                crate::compare::CompareStatus::LeftOnly => (
                    entry
                        .left_path
                        .clone()
                        .ok_or_else(|| "no left source path".to_string())?,
                    entry
                        .right_path
                        .clone()
                        .unwrap_or_else(|| right.join(&entry.relative)),
                    "right",
                ),
                crate::compare::CompareStatus::RightOnly => (
                    entry
                        .right_path
                        .clone()
                        .ok_or_else(|| "no right source path".to_string())?,
                    entry
                        .left_path
                        .clone()
                        .unwrap_or_else(|| left.join(&entry.relative)),
                    "left",
                ),
                _ => {
                    return Err(
                        "entry exists on both sides; use `left` or `right` to choose a sync direction"
                            .into(),
                    );
                }
            },
        };
        if entry.status == crate::compare::CompareStatus::TypeDiffers {
            return Err(format!(
                "cannot sync across different entry types: {} (use rm/delete outside Compare first)",
                entry.relative.display()
            ));
        }
        if target.is_dir() {
            return Err(format!(
                "refusing to replace directory {} while syncing {}",
                target.display(),
                entry.relative.display()
            ));
        }
        let scope_label = format!(
            "Compare {} -> {} ({})",
            entry.relative.display(),
            side,
            entry.status.label()
        );
        self.request_operation(
            OperationKind::Copy,
            vec![source],
            target,
            scope_label,
            Some(pid),
        );
        Ok(())
    }

    pub(super) fn operation_plan_panel_for_action(
        &self,
        context: &InvocationContext,
    ) -> Result<PanelId, String> {
        if let Some(pid) = Self::context_panel_id(context) {
            return match self.workspace.panel(pid) {
                Some(panel) if matches!(panel.content, PanelContent::OperationPlan(_)) => Ok(pid),
                Some(_) => Err("command requires an Operation Plan panel context".into()),
                None => Err("context panel no longer exists".into()),
            };
        }
        if matches!(context, InvocationContext::Global)
            && let Some(pid) = self.workspace.focus_panel
            && self
                .workspace
                .panel(pid)
                .is_some_and(|panel| matches!(panel.content, PanelContent::OperationPlan(_)))
        {
            return Ok(pid);
        }
        Err("command requires an Operation Plan panel context".into())
    }

    pub(super) fn continue_operation_plan(&mut self, plan: FileOperationPlan) {
        if plan.kind != OperationKind::Delete {
            match plan.conflict_policy {
                ConflictPolicy::Ask => {
                    let conflicts = plan.pending_conflicts();
                    if !conflicts.is_empty() {
                        self.show_plan_conflict(plan, conflicts, 0);
                        return;
                    }
                }
                ConflictPolicy::Fail => {
                    if let Some(&index) = plan.pending_conflicts().first() {
                        let dest = plan.entries[index]
                            .target
                            .as_ref()
                            .map(|path| path.display().to_string())
                            .unwrap_or_default();
                        self.set_error(format!("destination already exists: {dest}"));
                        return;
                    }
                }
                ConflictPolicy::Overwrite | ConflictPolicy::Skip => {}
            }
        }
        self.dispatch_operation_plan(plan);
    }

    pub(super) fn show_plan_conflict(
        &mut self,
        plan: FileOperationPlan,
        conflicts: Vec<usize>,
        current: usize,
    ) {
        let Some(&index) = conflicts.get(current) else {
            self.dispatch_operation_plan(plan);
            return;
        };
        let Some(entry) = plan.entries.get(index) else {
            return;
        };
        let dest = entry
            .target
            .as_ref()
            .map(|path| path.display().to_string())
            .unwrap_or_default();
        let op = plan.kind.verb();
        let total = plan.entries.len();
        self.modal = Some(Modal::Confirm {
            title: format!("File conflict {}/{}", current + 1, conflicts.len()),
            message: format!(
                "{dest}\n{op} source: {}\n{op} {total} item(s) total — overwrite this file, skip it, or cancel?",
                entry.source.display()
            ),
            purpose: ConfirmPurpose::ResolveConflict {
                plan,
                conflicts,
                current,
            },
            allow_skip: true,
        });
    }

    pub(super) fn dispatch_operation_plan(&mut self, plan: FileOperationPlan) {
        let kind = plan.kind;
        let conflict_policy = plan.conflict_policy;
        let scope_label = plan.scope_label.clone();
        let _source_panel = plan.source_panel;
        let snapshot_dirs = plan
            .entries
            .iter()
            .filter(|entry| entry.source_is_dir)
            .count();
        let snapshot_bytes: u64 = plan.entries.iter().map(|entry| entry.source_len).sum();
        self.record_operation(
            format!(
                "{} {} item(s) ({scope_label}; {snapshot_dirs} dir(s), {snapshot_bytes} byte(s) snapshot)",
                kind.verb(),
                plan.entries.len()
            ),
            None,
        );
        match kind {
            OperationKind::Copy | OperationKind::Move => {
                let mut started = 0usize;
                let mut skipped = 0usize;
                let mut errors = Vec::new();
                let move_sources: Vec<PathBuf> = plan
                    .entries
                    .iter()
                    .map(|entry| entry.source.clone())
                    .collect();
                for entry in plan.entries {
                    let Some(dest) = entry.target else {
                        continue;
                    };
                    let exists = dest.exists();
                    if entry.state == PlanEntryState::Skip
                        || (conflict_policy == ConflictPolicy::Skip && exists)
                    {
                        skipped += 1;
                        continue;
                    }
                    if conflict_policy == ConflictPolicy::Fail && exists {
                        errors.push(format!("destination already exists: {}", dest.display()));
                        continue;
                    }
                    let overwrite = entry.state == PlanEntryState::Overwrite
                        || (conflict_policy == ConflictPolicy::Overwrite && exists);
                    let result = if kind == OperationKind::Move {
                        self.tasks.spawn_move(entry.source, dest, overwrite)
                    } else {
                        self.tasks.spawn_copy(entry.source, dest, overwrite)
                    };
                    match result {
                        Ok(_) => started += 1,
                        Err(err) => errors.push(err),
                    }
                }
                if kind == OperationKind::Move
                    && self
                        .file_clipboard
                        .as_ref()
                        .is_some_and(|clipboard| clipboard.cut && clipboard.paths == move_sources)
                {
                    self.file_clipboard = None;
                }
                if started > 0 {
                    self.set_status(format!(
                        "Started {started} background {} task(s) ({scope_label}){}",
                        kind.lower_verb(),
                        if skipped > 0 {
                            format!(", skipped {skipped}")
                        } else {
                            String::new()
                        }
                    ));
                    self.workspace.update_task_panels(&self.tasks.snapshot());
                } else if skipped > 0 {
                    self.set_status(format!("Skipped {skipped} existing file(s)"));
                }
                if let Some(err) = errors.into_iter().next() {
                    self.set_error(err);
                }
            }
            OperationKind::Link => {
                let mut linked = 0usize;
                let mut skipped = 0usize;
                let mut errors = Vec::new();
                for entry in plan.entries {
                    let Some(dest) = entry.target else {
                        continue;
                    };
                    if entry.state == PlanEntryState::Skip {
                        skipped += 1;
                        continue;
                    }
                    if dest.exists() {
                        if conflict_policy == ConflictPolicy::Skip {
                            skipped += 1;
                        } else {
                            errors.push(format!("destination already exists: {}", dest.display()));
                        }
                        continue;
                    }
                    match crate::fs_ops::link_path(&entry.source, &dest) {
                        Ok(()) => linked += 1,
                        Err(err) => errors.push(err),
                    }
                }
                if linked > 0 {
                    self.workspace.refresh_directories();
                    self.set_status(format!("Linked {linked} item(s) ({scope_label})"));
                }
                if skipped > 0 && linked == 0 {
                    self.set_status(format!("Skipped {skipped} existing file(s)"));
                }
                if let Some(err) = errors.into_iter().next() {
                    self.set_error(err);
                }
            }
            OperationKind::Delete => {
                let mut started = 0usize;
                let mut errors = Vec::new();
                for entry in plan.entries {
                    let result = if cfg!(windows) {
                        self.tasks.spawn_recycle_bin(entry.source)
                    } else {
                        self.tasks.spawn_delete(entry.source)
                    };
                    match result {
                        Ok(_) => started += 1,
                        Err(err) => errors.push(err),
                    }
                }
                if started > 0 {
                    self.set_status(format!(
                        "Started {started} {} task(s) ({scope_label})",
                        if cfg!(windows) { "recycle" } else { "delete" }
                    ));
                    self.workspace.update_task_panels(&self.tasks.snapshot());
                }
                if let Some(err) = errors.into_iter().next() {
                    self.set_error(err);
                }
            }
        }
    }

    #[cfg(test)]
    pub(super) fn start_transfer(
        &mut self,
        sources: Vec<PathBuf>,
        target: PathBuf,
        move_op: bool,
        overwrite: bool,
        skip_existing: bool,
    ) {
        let target_is_dir = target.is_dir();
        if sources.len() > 1 && !target_is_dir {
            self.set_error("destination must be an existing directory for multiple items");
            return;
        }
        let mut ids = Vec::new();
        let mut errors = Vec::new();
        let mut skipped = 0usize;
        for src in &sources {
            let dest = if target_is_dir {
                target.join(src.file_name().unwrap_or_default())
            } else {
                target.clone()
            };
            if skip_existing && dest.exists() {
                skipped += 1;
                continue;
            }
            let result = if move_op {
                self.tasks.spawn_move(src.clone(), dest, overwrite)
            } else {
                self.tasks.spawn_copy(src.clone(), dest, overwrite)
            };
            match result {
                Ok(id) => ids.push(id),
                Err(err) => errors.push(err),
            }
        }
        if !ids.is_empty() {
            self.set_status(format!(
                "Started {} background task(s){}",
                ids.len(),
                if skipped > 0 {
                    format!(", skipped {skipped}")
                } else {
                    String::new()
                }
            ));
            self.workspace.update_task_panels(&self.tasks.snapshot());
        } else if skipped > 0 {
            self.set_status(format!("Skipped {skipped} existing file(s)"));
        }
        if let Some(err) = errors.into_iter().next() {
            self.set_error(err);
        }
    }
    pub(super) fn submit_confirm_all(&mut self, skip_existing: bool) {
        let Some(Modal::Confirm {
            purpose:
                ConfirmPurpose::ResolveConflict {
                    mut plan,
                    conflicts,
                    ..
                },
            ..
        }) = self.modal.take()
        else {
            return;
        };
        for &index in &conflicts {
            if let Some(entry) = plan.entries.get_mut(index) {
                entry.state = if skip_existing {
                    PlanEntryState::Skip
                } else {
                    PlanEntryState::Overwrite
                };
            }
        }
        self.dispatch_operation_plan(plan);
    }

    pub(super) fn submit_confirm(&mut self, ctx: &mut dyn AppContext, skip_existing: bool) {
        let Some(Modal::Confirm { purpose, .. }) = self.modal.take() else {
            return;
        };
        match purpose {
            ConfirmPurpose::Operation { plan } => {
                self.continue_operation_plan(plan);
            }
            ConfirmPurpose::ResolveConflict {
                mut plan,
                conflicts,
                current,
            } => {
                let Some(&index) = conflicts.get(current) else {
                    return;
                };
                if let Some(entry) = plan.entries.get_mut(index) {
                    entry.state = if skip_existing {
                        PlanEntryState::Skip
                    } else {
                        PlanEntryState::Overwrite
                    };
                }
                if current + 1 < conflicts.len() {
                    self.show_plan_conflict(plan, conflicts, current + 1);
                } else {
                    self.dispatch_operation_plan(plan);
                }
            }
            ConfirmPurpose::ClosePanel { panel } => {
                self.workspace.remove_panel(panel);
            }
            ConfirmPurpose::CloseColumn { column } => {
                self.workspace.remove_column(column);
            }
            ConfirmPurpose::BatchRename { pairs, panel } => match apply_batch_rename(&pairs) {
                Ok(()) => {
                    if let Some(pid) = panel
                        && let Some(panel) = self.workspace.panel_mut(pid)
                        && let PanelContent::Directory(dir) = &mut panel.content
                    {
                        dir.cancel_wdir_edit();
                    }
                    self.workspace.refresh_directories();
                    self.workspace.remap_file_set_paths(&pairs);
                    let count = pairs.len();
                    self.record_operation(
                        format!("batch rename {count} file(s)"),
                        Some(UndoAction::Rename {
                            pairs: pairs.clone(),
                        }),
                    );
                    self.set_status(format!("Renamed {count} file(s)"));
                }
                Err(err) => self.set_error(err),
            },
            ConfirmPurpose::CloseApp => {
                self.quit_requested = true;
                ctx.quit();
            }
        }
    }

    pub(super) fn copy_directory_selection(&mut self, ctx: &mut dyn AppContext, cut: bool) -> bool {
        if self.modal.is_some() {
            return false;
        }
        if self.workspace.focus_command.is_some() && self.mode == CommandMode::Edit {
            return false;
        }
        let Some(pid) = self.workspace.focus_panel else {
            return false;
        };
        let paths = self
            .workspace
            .panel(pid)
            .and_then(|panel| match &panel.content {
                PanelContent::Directory(dir) if !dir.is_editing() => Some(dir.selected_paths()),
                _ => None,
            })
            .unwrap_or_default();
        if paths.is_empty() {
            return false;
        }
        let count = paths.len();
        let clipboard_text = paths
            .iter()
            .map(|p| p.display().to_string())
            .collect::<Vec<_>>()
            .join("\n");
        ctx.set_clipboard(clipboard_text);
        self.file_clipboard = Some(FileClipboard { paths, cut });
        self.set_status(format!(
            "{} {count} item(s) to file clipboard{}",
            if cut { "Cut" } else { "Copied" },
            if cut { " (paste moves)" } else { "" }
        ));
        true
    }

    pub(super) fn paste_file_clipboard(&mut self, panel: PanelId) -> Result<(), String> {
        let target = self
            .workspace
            .panel(panel)
            .and_then(|p| match &p.content {
                PanelContent::Directory(dir) => Some(dir.path.clone()),
                _ => None,
            })
            .ok_or_else(|| "paste target must be a directory panel".to_string())?;
        let clip = self
            .file_clipboard
            .clone()
            .ok_or_else(|| "file clipboard is empty".to_string())?;
        let move_op = clip.cut;
        let kind = if move_op {
            OperationKind::Move
        } else {
            OperationKind::Copy
        };
        let scope_label = format!("{} item(s) from file clipboard", clip.paths.len());
        self.request_operation(kind, clip.paths, target, scope_label, Some(panel));
        Ok(())
    }

    pub(super) fn copy_focused_selection(&mut self, ctx: &mut dyn AppContext, cut: bool) -> bool {
        if self.modal.is_some() {
            return false;
        }
        if let Some(target) = self.workspace.focus_command
            && self.mode == CommandMode::Edit
        {
            let selected = if cut {
                self.workspace
                    .command_buffer_mut(target)
                    .and_then(|b| b.cut_selection())
            } else {
                self.workspace
                    .command_buffer(target)
                    .and_then(|b| b.copy_selection())
            };
            if let Some(text) = selected {
                ctx.set_clipboard(text);
                self.refresh_command_annotations();
                return true;
            }
            return false;
        }
        let Some(pid) = self.workspace.focus_panel else {
            return false;
        };
        let selected = if let Some(panel) = self.workspace.panel_mut(pid) {
            match &mut panel.content {
                PanelContent::Directory(dir) => {
                    if let Some(edit) = &mut dir.edit {
                        if cut {
                            edit.buffer.cut_selection()
                        } else {
                            edit.buffer.copy_selection()
                        }
                    } else {
                        None
                    }
                }
                PanelContent::Editor(ed) => {
                    if cut {
                        ed.buffer.cut_selection()
                    } else {
                        ed.buffer.copy_selection()
                    }
                }
                PanelContent::Repl(repl) => {
                    // Repl input or output selection.
                    if let Some(sel) = repl.input.copy_selection() {
                        if cut {
                            repl.input.cut_selection()
                        } else {
                            Some(sel)
                        }
                    } else {
                        None
                    }
                }
                _ => None,
            }
        } else {
            None
        };
        if let Some(text) = selected {
            ctx.set_clipboard(text);
            self.file_clipboard = None;
            true
        } else {
            false
        }
    }
}
