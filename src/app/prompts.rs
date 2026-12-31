use super::*;

impl EngawaApp {
    pub(super) fn submit_prompt(&mut self, _ctx: &mut dyn AppContext) {
        let Some(Modal::Prompt {
            title,
            input,
            purpose,
            error: _,
        }) = self.modal.take()
        else {
            return;
        };
        let value = input.text().trim().to_string();
        if value.is_empty() {
            self.modal = Some(Modal::Prompt {
                title,
                input,
                purpose,
                error: Some("Please enter a value".into()),
            });
            return;
        }
        let result = match purpose.clone() {
            PromptPurpose::CopyTo {
                sources,
                move_op,
                base_dir,
                scope_label,
            } => {
                let target = resolve_path(&value, Some(&base_dir));
                self.finish_copy_prompt_scoped(sources, target, move_op, &scope_label);
                Ok(())
            }
            PromptPurpose::Rename { path } => {
                let parent = path.parent().unwrap_or(Path::new("."));
                let target = resolve_path(&value, Some(parent));
                if target.exists() {
                    Err(format!("destination already exists: {}", target.display()))
                } else {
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
                                .unwrap_or_else(|| target.display().to_string());
                            self.record_operation(
                                format!("rename {old_name} -> {new_name}"),
                                Some(UndoAction::Rename {
                                    pairs: vec![(path.clone(), target.clone())],
                                }),
                            );
                            self.set_status(format!("Renamed to {}", target.display()));
                            Ok(())
                        }
                        Err(err) => Err(format!("rename failed: {err}")),
                    }
                }
            }
            PromptPurpose::RenamePlanTarget { panel, index } => (|| -> Result<(), String> {
                let Some(old_target) =
                    self.workspace
                        .panel(panel)
                        .and_then(|panel| match &panel.content {
                            PanelContent::OperationPlan(plan) => plan
                                .plan
                                .entries
                                .get(index)
                                .and_then(|entry| entry.target.clone()),
                            _ => None,
                        })
                else {
                    return Err("operation plan entry no longer exists".into());
                };
                let base = old_target.parent().unwrap_or(Path::new(".")).to_path_buf();
                let target = resolve_path(&value, Some(&base));
                let Some(panel_mut) = self.workspace.panel_mut(panel) else {
                    return Err("operation plan panel no longer exists".into());
                };
                let PanelContent::OperationPlan(plan) = &mut panel_mut.content else {
                    return Err("operation plan panel no longer exists".into());
                };
                plan.set_target(index, target.clone())?;
                self.set_status(format!("Plan target updated: {}", target.display()));
                Ok(())
            })(),
            PromptPurpose::Mkdir { column, dir } => {
                let target = resolve_path(&value, Some(&dir));
                std::fs::create_dir(&target)
                    .map_err(|e| format!("mkdir failed: {e}"))
                    .map(|_| {
                        self.workspace.refresh_directories();
                        self.workspace.active_column = Some(column);
                        self.set_status(format!("Created directory {}", target.display()));
                    })
            }
            PromptPurpose::NewFile { column, dir } => {
                let target = resolve_path(&value, Some(&dir));
                if target.exists() {
                    Err(format!("file already exists: {}", target.display()))
                } else {
                    std::fs::write(&target, b"")
                        .map_err(|e| format!("create failed: {e}"))
                        .and_then(|_| {
                            self.workspace
                                .add_editor_panel(Some(column), target.clone())
                                .map(|_| {
                                    self.workspace.refresh_directories();
                                    self.set_status(format!("Created {}", target.display()));
                                })
                        })
                }
            }
            PromptPurpose::SaveEditorAs { panel, base_dir } => {
                let target = resolve_path(&value, Some(&base_dir));
                if target.is_dir() {
                    Err("destination is a directory".to_string())
                } else if target.exists() {
                    Err(format!("file already exists: {}", target.display()))
                } else {
                    let result = if let Some(editor_panel) = self.workspace.panel_mut(panel)
                        && let PanelContent::Editor(ed) = &mut editor_panel.content
                    {
                        ed.save_as(&target)
                    } else {
                        Err("editor panel no longer exists".into())
                    };
                    match result {
                        Ok(()) => {
                            self.workspace.refresh_directories();
                            self.set_status(format!("Saved {}", target.display()));
                            Ok(())
                        }
                        Err(err) => Err(err),
                    }
                }
            }
            PromptPurpose::SetFilter { panel } => {
                if let Some(panel) = self.workspace.panel_mut(panel)
                    && let PanelContent::Directory(dir) = &mut panel.content
                {
                    dir.set_filter(value);
                }
                self.set_status("Filter applied");
                Ok(())
            }
            PromptPurpose::NavigatePath { panel } => (|| -> Result<(), String> {
                let current = match self.workspace.panel(panel) {
                    Some(panel) => match &panel.content {
                        PanelContent::Directory(dir) => dir.path.clone(),
                        _ => return Err("panel is not a directory".into()),
                    },
                    None => return Err("directory panel no longer exists".into()),
                };
                let target = resolve_path(&value, Some(&current));
                if !target.is_dir() {
                    return Err(format!("not a directory: {}", target.display()));
                }
                if let Some(panel) = self.workspace.panel_mut(panel)
                    && let PanelContent::Directory(dir) = &mut panel.content
                {
                    dir.set_path(&target);
                }
                self.workspace.note_directory_visit(&target);
                self.workspace.focus_panel = Some(panel);
                self.workspace.focus_command = None;
                self.set_status(format!("Directory: {}", target.display()));
                Ok(())
            })(),
            PromptPurpose::SearchPattern { panel } => {
                self.start_search(panel, value);
                Ok(())
            }
            PromptPurpose::ContentSearchPattern { panel } => {
                self.start_content_search(panel, value);
                Ok(())
            }
            PromptPurpose::SearchFilter { panel } => {
                let message = if let Some(panel) = self.workspace.panel_mut(panel)
                    && let PanelContent::Search(search) = &mut panel.content
                {
                    search.result_filter = value;
                    search.rebuild();
                    let visible = search.visible_result_count();
                    let total = if search.view == crate::panels::SearchView::Matches {
                        search.hits.len()
                    } else {
                        search.results.len()
                    };
                    let unit = if search.view == crate::panels::SearchView::Matches {
                        "match(es)"
                    } else {
                        "file(s)"
                    };
                    Some(format!("Showing {visible} of {total} search {unit}"))
                } else {
                    None
                };
                match message {
                    Some(message) => {
                        self.set_status(message);
                        Ok(())
                    }
                    None => Err("search panel no longer exists".into()),
                }
            }
            PromptPurpose::HelpFilter { panel } => {
                let message = if let Some(panel) = self.workspace.panel_mut(panel)
                    && let PanelContent::Help(help) = &mut panel.content
                {
                    help.filter = value;
                    help.rebuild();
                    Some(format!("Command filter: {}", help.filter))
                } else {
                    None
                };
                match message {
                    Some(message) => {
                        self.set_status(message);
                        Ok(())
                    }
                    None => Err("help panel no longer exists".into()),
                }
            }
            PromptPurpose::EditorFind { panel } => match self.find_in_editor(panel, &value) {
                Ok(line) => {
                    self.set_status(format!("Found at line {line}: {value}"));
                    Ok(())
                }
                Err(err) => Err(err),
            },
            PromptPurpose::BatchRename { paths } => {
                match build_batch_rename_pairs(&paths, &value) {
                    Ok(pairs) => {
                        self.open_rename_confirm(pairs, None);
                        Ok(())
                    }
                    Err(err) => Err(err),
                }
            }
            PromptPurpose::AddToFileSet { panel, base_dir } => (|| -> Result<(), String> {
                let paths = self.load_fileset_operand_paths(&value, &base_dir)?;
                let added = self.add_paths_to_file_set(panel, paths)?;
                let total = self.fileset_paths(panel).len();
                if added == 0 {
                    self.set_status(format!(
                        "File set already contains those paths ({total} file(s) total)"
                    ));
                } else {
                    self.set_status(format!(
                        "Added {added} path(s) to File Set ({total} file(s) total)"
                    ));
                }
                Ok(())
            })(),
            PromptPurpose::ExportFileSet { panel, base_dir } => (|| -> Result<(), String> {
                let target = resolve_path(&value, Some(&base_dir));
                if target.is_dir() {
                    return Err("destination is a directory".into());
                }
                if let Some(parent) = target.parent()
                    && !parent.as_os_str().is_empty()
                {
                    std::fs::create_dir_all(parent)
                        .map_err(|err| format!("create {}: {err}", parent.display()))?;
                }
                let paths = self.fileset_paths(panel);
                let mut content = paths
                    .iter()
                    .map(|path| path.display().to_string())
                    .collect::<Vec<_>>()
                    .join("\n");
                if !content.is_empty() {
                    content.push('\n');
                }
                std::fs::write(&target, content)
                    .map_err(|err| format!("write {}: {err}", target.display()))?;
                self.set_status(format!(
                    "Exported entire File Set ({} file(s)) to {}",
                    paths.len(),
                    target.display()
                ));
                Ok(())
            })(),
            PromptPurpose::SelectPattern { panel, regex } => {
                match self.apply_select_pattern(panel, &value, regex) {
                    Ok(count) => {
                        self.set_status(format!("Selected {count} item(s) matching {value:?}"));
                        Ok(())
                    }
                    Err(err) => Err(err),
                }
            }
            PromptPurpose::FileSetCombine {
                panel,
                op,
                base_dir,
            } => (|| -> Result<(), String> {
                let other = self.load_fileset_operand_paths(&value, &base_dir)?;
                let message = self.apply_fileset_op(panel, op, &other)?;
                self.set_status(message);
                Ok(())
            })(),
            PromptPurpose::RunCommand { column, cwd } => {
                if is_interactive_shell_command(&value) {
                    match self.workspace.add_terminal_panel(
                        Some(column),
                        Some(value.clone()),
                        Some(cwd),
                        self.repaint.clone(),
                    ) {
                        Ok(id) => {
                            self.workspace.focus_panel = Some(id);
                            self.workspace.active_column = Some(column);
                            self.workspace.focus_command = None;
                            self.set_status(format!("Opened terminal: {value}"));
                            Ok(())
                        }
                        Err(err) => Err(err),
                    }
                } else {
                    match self.tasks.spawn_process(value.clone(), Some(cwd)) {
                        Ok(id) => {
                            self.workspace.update_task_panels(&self.tasks.snapshot());
                            self.set_status(format!("Started process task #{id}"));
                            Ok(())
                        }
                        Err(err) => Err(err),
                    }
                }
            }
        };
        if let Err(err) = result {
            self.set_error(err.clone());
            self.modal = Some(Modal::Prompt {
                title,
                input,
                purpose,
                error: Some(err),
            });
        }
    }
    pub(super) fn complete_prompt_path(&mut self) {
        let Some(purpose) = self.modal.as_ref().and_then(|modal| match modal {
            Modal::Prompt { purpose, .. } => Some(purpose.clone()),
            _ => None,
        }) else {
            return;
        };
        let Some((base, multi)) = prompt_completion_context(&purpose, &self.workspace) else {
            return;
        };
        let Some(Modal::Prompt { input, error, .. }) = self.modal.as_mut() else {
            return;
        };
        let current = input.text().to_string();
        let (prefix, path_part) = if multi {
            if let Some(index) = current.rfind(';') {
                (
                    current[..=index].to_string(),
                    current[index + 1..].trim_start().to_string(),
                )
            } else {
                (String::new(), current.trim_start().to_string())
            }
        } else {
            (String::new(), current)
        };
        let candidates = complete_path_candidates(&path_part, &base);
        if candidates.is_empty() {
            *error = Some("No path matches".into());
            return;
        }
        let replacement = if candidates.len() == 1 {
            candidates[0].clone()
        } else {
            let common = longest_common_prefix(&candidates);
            if common.chars().count() > path_part.chars().count() {
                common
            } else {
                let preview = candidates
                    .iter()
                    .take(3)
                    .map(|candidate| candidate.trim_end_matches(['/', '\\']).to_string())
                    .collect::<Vec<_>>()
                    .join(", ");
                let more = if candidates.len() > 3 { ", …" } else { "" };
                *error = Some(format!("{} matches: {preview}{more}", candidates.len()));
                return;
            }
        };
        let new_text = format!("{prefix}{replacement}");
        input.set_text(&new_text);
        let len = input.text().chars().count();
        input.set_cursor(len);
        *error = None;
    }

    pub(super) fn modal_key_action(
        &mut self,
        ctx: &mut dyn AppContext,
        key: KeyEvent,
    ) -> ModalKeyAction {
        let is_prompt = matches!(self.modal, Some(Modal::Prompt { .. }));
        if is_prompt && key.key == Key::Tab && !key.ctrl && !key.alt {
            self.complete_prompt_path();
            return ModalKeyAction::None;
        }
        let Some(modal) = self.modal.as_mut() else {
            return ModalKeyAction::None;
        };
        match modal {
            Modal::Prompt { input, error, .. } => match key.key {
                Key::Esc => ModalKeyAction::Cancel,
                Key::Enter => ModalKeyAction::SubmitPrompt,
                _ => {
                    if input.handle_key(key, ctx.ticks()) {
                        *error = None;
                    }
                    ModalKeyAction::None
                }
            },
            Modal::Confirm {
                allow_skip,
                purpose,
                ..
            } => {
                let batch_conflict = *allow_skip
                    && matches!(
                        purpose,
                        ConfirmPurpose::ResolveConflict { conflicts, .. } if conflicts.len() > 1
                    );
                match key.key {
                    Key::Esc => ModalKeyAction::Cancel,
                    Key::Enter => ModalKeyAction::SubmitConfirm,
                    Key::Char('y') | Key::Char('Y') if !key.ctrl && !key.alt => {
                        ModalKeyAction::SubmitConfirm
                    }
                    Key::Char('s') | Key::Char('S') if *allow_skip && !key.ctrl && !key.alt => {
                        ModalKeyAction::SubmitConfirmSkip
                    }
                    Key::Char('o') | Key::Char('O') if batch_conflict && !key.ctrl && !key.alt => {
                        ModalKeyAction::SubmitConfirmOverwriteAll
                    }
                    Key::Char('k') | Key::Char('K') if batch_conflict && !key.ctrl && !key.alt => {
                        ModalKeyAction::SubmitConfirmSkipAll
                    }
                    Key::Char('n') | Key::Char('N') if !key.ctrl && !key.alt => {
                        ModalKeyAction::Cancel
                    }
                    _ => ModalKeyAction::None,
                }
            }
            Modal::QuickPick(state) => match key.key {
                Key::Esc => ModalKeyAction::Cancel,
                Key::Enter => ModalKeyAction::SubmitQuickPick,
                Key::Up => {
                    state.move_selection(-1);
                    ModalKeyAction::None
                }
                Key::Down => {
                    state.move_selection(1);
                    ModalKeyAction::None
                }
                Key::PageUp => {
                    state.move_selection(-8);
                    ModalKeyAction::None
                }
                Key::PageDown => {
                    state.move_selection(8);
                    ModalKeyAction::None
                }
                Key::Home => {
                    state.set_selection(0);
                    ModalKeyAction::None
                }
                Key::End => {
                    state.set_selection(usize::MAX);
                    ModalKeyAction::None
                }
                Key::Tab => {
                    state.move_selection(if key.shift { -1 } else { 1 });
                    ModalKeyAction::None
                }
                Key::BackTab => {
                    state.move_selection(-1);
                    ModalKeyAction::None
                }
                _ => {
                    if state.input.handle_key(key, ctx.ticks()) {
                        state.refresh_filtered(true);
                    }
                    ModalKeyAction::None
                }
            },
        }
    }
}
