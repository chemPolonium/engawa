use super::*;

impl EngawaApp {
    pub fn new() -> Self {
        let start_dir = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        let workspace = Workspace::new_deferred(start_dir);
        let tasks = TaskManager::new();
        let scheme = SchemeRuntime::start();
        let mut repl_env = builtin_names();
        repl_env.sort();
        repl_env.dedup();
        let defined: BTreeSet<String> = repl_env.iter().cloned().collect();
        Self {
            workspace,
            tasks,
            scheme,
            defined,
            status: "Ready. Ctrl+E toggles command bar edit/use; Ctrl+S saves; Ctrl+Q quits."
                .into(),
            mode: CommandMode::Use,
            modal: None,
            drag: None,
            drag_feedback: None,
            hovered_panel: None,
            hovered_grip: None,
            hovered_scrollbar: None,
            hover_hint: None,
            mouse_buttons: 0,
            ticks: 0,
            initialized: false,
            last_task_status: HashMap::new(),
            file_clipboard: None,
            pending_clipboard: None,
            pending_file_drag: None,
            file_drag: None,
            scroll_drag: None,
            inline_rename: None,
            ipc_events: Vec::new(),
            last_saved_layout: None,
            quit_requested: false,
            repl_env,
            repl_completion: None,
            command_completion: None,
            repaint: None,
            state_path: None,
            pending_autosave: false,
            last_autosave: None,
            last_watch_poll: None,
            operations: Vec::new(),
            last_saved_operations: None,
            keymap: Keymap::new(),
            last_action: None,
            last_snapshot_width: 0,
            last_snapshot_height: 0,
        }
    }

    pub fn set_state_path(&mut self, path: PathBuf) {
        self.state_path = Some(path);
    }

    pub(super) fn flush_autosave(&mut self, force: bool) {
        if !self.pending_autosave {
            return;
        }
        let Some(path) = self.state_path.clone() else {
            self.pending_autosave = false;
            return;
        };
        let now = std::time::Instant::now();
        if !force
            && self.last_autosave.is_some_and(|last| {
                now.duration_since(last) < std::time::Duration::from_millis(500)
            })
        {
            return;
        }
        if self.last_saved_layout.is_none() && self.last_saved_operations.is_none() {
            self.pending_autosave = false;
            return;
        }
        let mut persisted = canvat::PersistedState::load(&path);
        if let Some(data) = self.last_saved_layout.as_deref() {
            persisted.set_value("layout", crate::workspace::hex_encode(data));
        }
        if let Some(data) = self.last_saved_operations.as_deref() {
            persisted.set_value("operations", crate::workspace::hex_encode(data));
        }
        if persisted.save(&path).is_ok() {
            self.pending_autosave = false;
            self.last_autosave = Some(now);
        }
    }

    pub(super) fn palette(&self) -> Theme {
        Theme::orange()
    }

    pub(super) fn drag_gesture(&self) -> DragGesture {
        let buttons = self.mouse_buttons;
        if buttons & MOUSE_LEFT != 0 && buttons & MOUSE_RIGHT != 0 {
            DragGesture::Both
        } else if buttons & MOUSE_RIGHT != 0 {
            DragGesture::Right
        } else if buttons & MOUSE_MIDDLE != 0 {
            DragGesture::Middle
        } else {
            DragGesture::Left
        }
    }

    pub(super) fn mouse_left_right(&self) -> (bool, bool) {
        (
            self.mouse_buttons & MOUSE_LEFT != 0,
            self.mouse_buttons & MOUSE_RIGHT != 0,
        )
    }

    pub(super) fn drag_buttons_released(&self) -> bool {
        self.mouse_buttons & (MOUSE_LEFT | MOUSE_RIGHT | MOUSE_MIDDLE) == 0
    }

    pub(super) fn set_status(&mut self, message: impl Into<String>) {
        self.status = message.into();
    }

    pub(super) fn set_error(&mut self, message: impl Into<String>) {
        self.status = format!("Error: {}", message.into());
    }

    pub(super) fn record_operation(&mut self, description: String, undo: Option<UndoAction>) {
        self.operations.push(OperationRecord {
            description,
            undo,
            undone: false,
        });
        if self.operations.len() > MAX_OPERATIONS {
            self.operations.remove(0);
        }
    }

    pub(super) fn persist_operation_journal(&mut self, ctx: &mut dyn AppContext) {
        let data = serialize_operations(&self.operations);
        if self.last_saved_operations.as_deref() != Some(data.as_str()) {
            ctx.set_state_value("operations", crate::workspace::hex_encode(&data));
            self.last_saved_operations = Some(data);
            self.pending_autosave = true;
            self.flush_autosave(false);
        }
    }

    pub(super) fn open_operation_log(&mut self) {
        let mut text = String::new();
        for (index, record) in self.operations.iter().enumerate() {
            let mark = if record.undone {
                " [undone]"
            } else if record.undo.is_some() {
                " [undoable]"
            } else {
                ""
            };
            text.push_str(&format!("#{} {}{}\n", index + 1, record.description, mark));
        }
        if text.is_empty() {
            text.push_str("(no operations recorded yet)\n");
        }
        let column = self.workspace.default_target_column(None);
        self.workspace
            .add_output_panel(column, "Operation log".into(), text);
        self.set_status("Opened operation log");
    }

    pub(super) fn undo_last_operation(&mut self) -> Result<(), String> {
        let Some(index) = self
            .operations
            .iter()
            .rposition(|record| !record.undone && record.undo.is_some())
        else {
            return Err("nothing to undo".into());
        };
        let Some(action) = self.operations[index].undo.clone() else {
            return Err("nothing to undo".into());
        };
        match action {
            UndoAction::Rename { pairs } => {
                let reverse: Vec<(PathBuf, PathBuf)> = pairs
                    .iter()
                    .map(|(old, new)| (new.clone(), old.clone()))
                    .collect();
                let sources: BTreeSet<PathBuf> =
                    reverse.iter().map(|(src, _)| src.clone()).collect();
                for (source, target) in &reverse {
                    if !source.exists() {
                        return Err(format!("cannot undo: {} is missing", source.display()));
                    }
                    if target.exists() && !sources.contains(target) {
                        return Err(format!("cannot undo: {} already exists", target.display()));
                    }
                }
                apply_batch_rename(&reverse).map_err(|err| format!("undo failed: {err}"))?;
                self.workspace.refresh_directories();
                self.workspace.remap_file_set_paths(&reverse);
            }
            UndoAction::Copy {
                source: _,
                destination,
                destination_fingerprint,
            } => {
                if !destination.exists() {
                    return Err(format!(
                        "cannot undo copy: {} is missing",
                        destination.display()
                    ));
                }
                let current = fingerprint_path(&destination)
                    .map_err(|err| format!("cannot undo copy: {err}"))?;
                if current != destination_fingerprint {
                    return Err(format!(
                        "cannot undo copy: {} changed since it was copied",
                        destination.display()
                    ));
                }
                let control = TaskControl::new();
                delete_path_with_progress(&destination, &control, &mut |_| {})
                    .map_err(|err| format!("undo copy failed: {err}"))?;
                self.workspace.refresh_directories();
            }
            UndoAction::Move {
                source,
                destination,
                destination_fingerprint,
            } => {
                if !destination.exists() {
                    return Err(format!(
                        "cannot undo move: {} is missing",
                        destination.display()
                    ));
                }
                if source.exists() {
                    return Err(format!(
                        "cannot undo move: {} already exists",
                        source.display()
                    ));
                }
                let current = fingerprint_path(&destination)
                    .map_err(|err| format!("cannot undo move: {err}"))?;
                if current != destination_fingerprint {
                    return Err(format!(
                        "cannot undo move: {} changed since it was moved",
                        destination.display()
                    ));
                }
                self.undo_move_path(&destination, &source)?;
                self.workspace.refresh_directories();
                self.workspace
                    .remap_file_set_paths(&[(destination, source)]);
            }
        }
        self.operations[index].undone = true;
        let description = self.operations[index].description.clone();
        self.set_status(format!("Undid: {description}"));
        Ok(())
    }

    pub(super) fn undo_move_path(&self, from: &Path, to: &Path) -> Result<(), String> {
        if let Some(parent) = to.parent()
            && !parent.as_os_str().is_empty()
            && !parent.exists()
        {
            return Err(format!(
                "cannot undo move: original directory does not exist: {}",
                parent.display()
            ));
        }
        if std::fs::rename(from, to).is_ok() {
            return Ok(());
        }
        let control = TaskControl::new();
        let mut progress = |_| {};
        if let Err(err) = copy_path_with_progress(from, to, false, &control, &mut progress) {
            return Err(format!("undo move failed: {err}"));
        }
        if let Err(err) = verify_copied_path(from, to, &control) {
            let _ = delete_path_with_progress(to, &control, &mut |_| {});
            return Err(format!("undo move verification failed: {err}"));
        }
        if let Err(err) = delete_path_with_progress(from, &control, &mut |_| {}) {
            return Err(format!(
                "undo move copied the data back but could not remove {}: {err}",
                from.display()
            ));
        }
        Ok(())
    }

    pub(super) fn layout(&self, ctx: &dyn AppContext) -> WorkspaceLayout {
        self.workspace
            .layout(ctx.width(), ctx.height(), ctx.controls_width())
    }

    pub(super) fn refresh_command_annotations(&mut self) {
        let p = self.palette().palette;
        let mode = self.mode;
        let mut jobs = Vec::new();
        jobs.push((
            CommandTarget::Global,
            self.workspace.global_command.text().to_string(),
            InvocationContext::Global,
        ));
        for col in &self.workspace.columns {
            jobs.push((
                CommandTarget::Column(col.id),
                col.command.text().to_string(),
                InvocationContext::Column { column: col.id.0 },
            ));
            for panel in &col.panels {
                let context = self
                    .workspace
                    .context_for_panel(panel.id)
                    .unwrap_or_else(|| InvocationContext::Panel {
                        column: col.id.0,
                        panel: panel.id.0,
                        kind: panel.kind_name().to_string(),
                        path: panel.path_for_context(),
                    });
                jobs.push((
                    CommandTarget::Panel(panel.id),
                    panel.command.text().to_string(),
                    context,
                ));
            }
        }
        let annotated: Vec<_> = jobs
            .into_iter()
            .map(|(target, text, context)| {
                let analysis = analyze_command_bar(&text, &self.defined);
                let mut spans = Vec::new();
                let mut hotspots = Vec::new();
                for &separator in &analysis.separators {
                    spans.push(BufferSpan::new(
                        separator,
                        separator + 1,
                        Style::new().fg(p.accent).bold(),
                    ));
                }
                for token in &analysis.tokens {
                    if !token.executable() {
                        spans.push(BufferSpan::new(
                            token.start,
                            token.end,
                            Style::new().fg(p.error),
                        ));
                    } else if !self
                        .command_availability(&token.name, &context)
                        .is_available()
                    {
                        spans.push(BufferSpan::new(
                            token.start,
                            token.end,
                            Style::new().fg(p.dim),
                        ));
                    }
                    if mode == CommandMode::Use {
                        hotspots.push(BufferHotspot::new(
                            token.start,
                            token.end,
                            HotspotAction::Command {
                                name: token.name.clone(),
                            },
                        ));
                    }
                }
                (target, spans, hotspots)
            })
            .collect();
        for (target, spans, hotspots) in annotated {
            if let Some(buffer) = self.workspace.command_buffer_mut(target) {
                buffer.set_spans(spans);
                buffer.set_hotspots(hotspots);
            }
        }
    }

    pub(super) fn focus_command_bar(&mut self, target: CommandTarget) {
        self.repl_completion = None;
        self.command_completion = None;
        self.workspace.focus_command = Some(target);
        match target {
            CommandTarget::Global => {}
            CommandTarget::Column(id) => {
                self.workspace.active_column = Some(id);
                self.workspace.focus_panel = None;
            }
            CommandTarget::Panel(id) => {
                self.workspace.focus_panel = Some(id);
                if let Some(col) = self.workspace.panel_column(id) {
                    self.workspace.active_column = Some(col);
                }
            }
        }
    }

    pub(super) fn focus_panel(&mut self, id: PanelId, layout: &WorkspaceLayout) {
        if self
            .repl_completion
            .as_ref()
            .is_some_and(|comp| comp.panel != id)
        {
            self.repl_completion = None;
        }
        self.workspace.focus_panel = Some(id);
        self.workspace.focus_command = None;
        if let Some(geom) = layout.panel(id)
            && let Some(col) = self.workspace.columns.get(geom.column_index)
        {
            self.workspace.active_column = Some(col.id);
        }
    }

    pub(super) fn handle_invoke(&mut self, target: CommandTarget, name: &str) {
        if name == "stop" {
            let ok = self.scheme.interrupt();
            self.set_status(if ok {
                "Interrupt requested"
            } else {
                "Scheme runtime is not ready yet"
            });
            return;
        }
        if !self.defined.contains(name) {
            self.set_error(format!("undefined command: {name}"));
            return;
        }
        let Some(context) = self.workspace.context_for_target(target) else {
            self.set_error("command target no longer exists");
            return;
        };
        if name == "filter" {
            if let Err(err) =
                self.dispatch_action(ActionRequest::new(name, context, ActionSource::CommandBar))
            {
                self.set_error(err);
            }
            return;
        }
        match self.scheme.invoke(name.to_string(), context) {
            true => self.set_status(format!("Running {name} ...")),
            false => self.set_error("Scheme runtime is unavailable"),
        }
    }

    pub(super) fn flush_pending_clipboards(&mut self, ctx: &mut dyn AppContext) {
        let mut clipboard_writes = Vec::new();
        if let Some(text) = self.pending_clipboard.take() {
            clipboard_writes.push(text);
        }
        for column in &self.workspace.columns {
            for panel in &column.panels {
                if let PanelContent::Terminal(terminal) = &panel.content
                    && let Some(text) = terminal.take_clipboard_request()
                {
                    clipboard_writes.push(text);
                }
            }
        }
        for text in clipboard_writes {
            ctx.set_clipboard(text);
        }
    }

    pub(super) fn process_background(&mut self, ctx: &mut dyn AppContext) {
        self.flush_autosave(false);
        let now = std::time::Instant::now();
        if self
            .last_watch_poll
            .is_none_or(|last| now.duration_since(last) >= std::time::Duration::from_millis(750))
        {
            self.last_watch_poll = Some(now);
            self.workspace.poll_directory_watches();
        }
        self.workspace.poll_directory_loads();
        self.workspace.poll_compare_panels();
        self.workspace.sync_preview_panels();
        self.poll_quick_pick_scan();
        self.flush_pending_clipboards(ctx);
        let mut defined_changed = false;
        let mut eval_error: Option<String> = None;
        for event in self.scheme.drain_events() {
            match event {
                SchemeEvent::Output { text } => self.repl_output(&text),
                SchemeEvent::EvalDone { context, result } => {
                    let panel_id = context.panel().map(PanelId);
                    let mut delivered = false;
                    if let Some(id) = panel_id
                        && let Some(crate::workspace::Panel {
                            content: PanelContent::Repl(repl),
                            ..
                        }) = self.workspace.panel_mut(id)
                    {
                        repl.pending = repl.pending.saturating_sub(1);
                        match &result {
                            Ok(value) if !value.is_empty() => repl.push_line(value),
                            Ok(_) => {}
                            Err(err) => {
                                repl.push_line(&format!("error: {err}"));
                                eval_error = Some(err.clone());
                            }
                        }
                        delivered = true;
                    }
                    if !delivered {
                        match result {
                            Ok(value) if !value.is_empty() => self.repl_output(&value),
                            Err(err) => eval_error = Some(err),
                            _ => {}
                        }
                    }
                }
                SchemeEvent::InvokeDone { name, result, .. } => match result {
                    Ok(value) => {
                        if !value.is_empty() && !value.starts_with("#<void>") {
                            self.set_status(format!("{name}: {value}"));
                        } else if self.status == format!("Running {name} ...") {
                            self.set_status(format!("{name}: ok"));
                        }
                    }
                    Err(err) => self.set_error(format!("{name}: {err}")),
                },
                SchemeEvent::Defined(names) => {
                    let set: BTreeSet<String> = names.into_iter().collect();
                    if set != self.defined {
                        self.defined = set;
                        defined_changed = true;
                    }
                }
                SchemeEvent::Completions(items) => {
                    if self.repl_env != items {
                        self.repl_env = items;
                        let active = self
                            .repl_completion
                            .as_ref()
                            .map(|comp| (comp.panel, comp.explicit));
                        if let Some((panel, explicit)) = active {
                            self.refresh_repl_completion(panel, explicit);
                        }
                    }
                }
            }
        }
        if let Some(err) = eval_error {
            self.set_error(err);
        }
        if defined_changed {
            self.refresh_command_annotations();
            // Directory panel command markers also need updated annotations.
        }

        let requests = self.scheme.drain_host_requests();
        for request in requests {
            let HostRequest { payload, reply } = request;
            let response = self.handle_host_payload(payload);
            let _ = reply.send(response);
        }

        // Update task panels and refresh directories after tasks finish.
        let snapshot = self.tasks.snapshot();
        let mut task_finished = false;
        let mut finished_processes: Vec<crate::tasks::TaskRecord> = Vec::new();
        for record in &snapshot {
            let prev = self.last_task_status.insert(record.id, record.status);
            let became_finished =
                record.status.finished() && prev.is_none_or(|previous| !previous.finished());
            if became_finished {
                task_finished = true;
                if record.kind == TaskKind::Process {
                    finished_processes.push(record.clone());
                }
                match record.status {
                    TaskStatus::Done => {
                        self.status = record
                            .message
                            .clone()
                            .unwrap_or_else(|| format!("Task #{} done", record.id));
                    }
                    TaskStatus::Cancelled => {
                        self.status = format!("Task #{} cancelled", record.id);
                    }
                    TaskStatus::Failed => {
                        self.set_error(format!(
                            "Task #{} failed: {}",
                            record.id,
                            record.message.clone().unwrap_or_default()
                        ));
                    }
                    _ => {}
                }
                let log_line = match record.status {
                    TaskStatus::Done => record
                        .message
                        .clone()
                        .unwrap_or_else(|| format!("task #{}: {}", record.id, record.label)),
                    TaskStatus::Cancelled => {
                        format!("task #{} cancelled: {}", record.id, record.label)
                    }
                    TaskStatus::Failed => format!(
                        "task #{} failed: {} ({})",
                        record.id,
                        record.label,
                        record.message.clone().unwrap_or_default()
                    ),
                    _ => String::new(),
                };
                let undo = if record.status == TaskStatus::Done {
                    record.undo.as_ref().map(|intent| match intent {
                        TaskUndo::Copy {
                            source,
                            destination,
                            destination_fingerprint,
                        } => UndoAction::Copy {
                            source: source.clone(),
                            destination: destination.clone(),
                            destination_fingerprint: destination_fingerprint.clone(),
                        },
                        TaskUndo::Move {
                            source,
                            destination,
                            destination_fingerprint,
                        } => UndoAction::Move {
                            source: source.clone(),
                            destination: destination.clone(),
                            destination_fingerprint: destination_fingerprint.clone(),
                        },
                    })
                } else {
                    None
                };
                if !log_line.is_empty() {
                    self.record_operation(log_line, undo);
                }
            }
        }
        for record in finished_processes {
            let command = record
                .label
                .strip_prefix("run ")
                .unwrap_or(&record.label)
                .to_string();
            let output = record.message.unwrap_or_default();
            let text = format!("$ {command}\n{output}\n");
            self.workspace
                .add_output_panel(None, format!("#{}", record.id), text);
        }
        self.workspace.update_task_panels(&snapshot);
        self.workspace.update_search_panels(&snapshot);
        if task_finished {
            self.workspace.refresh_directories();
            self.workspace.refresh_compare_panels();
        }

        if self.quit_requested && self.modal.is_none() {
            self.quit_requested = false;
            ctx.quit();
        }
    }

    pub(super) fn repl_output(&mut self, text: &str) {
        let mut delivered = false;
        for panel in self
            .workspace
            .columns
            .iter_mut()
            .flat_map(|c| c.panels.iter_mut())
        {
            if let PanelContent::Repl(repl) = &mut panel.content {
                repl.push_output(text);
                delivered = true;
            }
        }
        if !delivered {
            let single = text.lines().next().unwrap_or(text).trim();
            if !single.is_empty() {
                self.set_status(format!("Scheme: {single}"));
            }
        }
    }

    pub(super) fn handle_host_payload(&mut self, payload: HostPayload) -> HostReply {
        match payload {
            HostPayload::Action { name, context } => {
                match self.dispatch_action(ActionRequest::new(name, context, ActionSource::Scheme))
                {
                    Ok(()) => HostReply::Void,
                    Err(err) => {
                        self.set_error(err.clone());
                        HostReply::Err(err)
                    }
                }
            }
            HostPayload::BindKey {
                scope,
                chord,
                command,
            } => match KeyScope::parse(&scope)
                .and_then(|scope| self.bind_key(scope, &chord, &command).map(|()| scope))
            {
                Ok(scope) => {
                    self.set_status(format!("Bound {chord} ({}) -> {command}", scope.label()));
                    HostReply::Void
                }
                Err(err) => HostReply::Err(err),
            },
            HostPayload::Term {
                command,
                title,
                cwd,
                context,
            } => match self.open_terminal_panel(command, title, cwd, &context) {
                Ok(()) => HostReply::Void,
                Err(err) => {
                    self.set_error(err.clone());
                    HostReply::Err(err)
                }
            },
            HostPayload::OpenPath { path, context } => {
                let base = match &context {
                    InvocationContext::Panel { path: Some(p), .. } => {
                        Path::new(p).parent().map(Path::to_path_buf)
                    }
                    _ => None,
                };
                let resolved = resolve_path(&path, base.as_deref());
                let column = self.target_column_for_context(&context);
                let panel = match &context {
                    InvocationContext::Panel { panel, .. } => Some(PanelId(*panel)),
                    _ => None,
                };
                match self.open_path(&resolved, column, panel) {
                    Ok(()) => HostReply::Void,
                    Err(err) => {
                        self.set_error(err.clone());
                        HostReply::Err(err)
                    }
                }
            }
            HostPayload::Notify { message } => {
                self.set_status(message);
                HostReply::Void
            }
            HostPayload::FsCopy {
                src,
                dst,
                overwrite,
            } => {
                match self
                    .tasks
                    .spawn_copy(PathBuf::from(src), PathBuf::from(dst), overwrite)
                {
                    Ok(id) => HostReply::Int(id as i64),
                    Err(err) => HostReply::Err(err),
                }
            }
            HostPayload::FsMove {
                src,
                dst,
                overwrite,
            } => {
                match self
                    .tasks
                    .spawn_move(PathBuf::from(src), PathBuf::from(dst), overwrite)
                {
                    Ok(id) => HostReply::Int(id as i64),
                    Err(err) => HostReply::Err(err),
                }
            }
            HostPayload::FsDelete { path } => match self.tasks.spawn_delete(PathBuf::from(path)) {
                Ok(id) => HostReply::Int(id as i64),
                Err(err) => HostReply::Err(err),
            },
            HostPayload::TaskCancel { id } => HostReply::Bool(self.tasks.cancel(id)),
            HostPayload::TaskStatus { id } => match self.tasks.get(id) {
                Some(task) => HostReply::String(format!(
                    "{} {} {}/{}",
                    task.status.label(),
                    task.label,
                    task.done,
                    task.total
                )),
                None => HostReply::Err(format!("no such task: {id}")),
            },
            HostPayload::SelectedPaths { context } => {
                match self.paths_for_selection_context(&context) {
                    Ok(paths) => HostReply::List(
                        paths
                            .into_iter()
                            .map(|path| path.display().to_string())
                            .collect(),
                    ),
                    Err(err) => HostReply::Err(err),
                }
            }
            HostPayload::ListFiles { root } => {
                match crate::fs_ops::list_files_recursive(Path::new(&root)) {
                    Ok(paths) => HostReply::List(
                        paths
                            .into_iter()
                            .map(|path| path.display().to_string())
                            .collect(),
                    ),
                    Err(err) => HostReply::Err(err),
                }
            }
            HostPayload::OpenFileSet { paths, context } => {
                let paths = paths.into_iter().map(PathBuf::from).collect::<Vec<_>>();
                let id = self.create_file_set_from_paths(&context, paths);
                let count = self.fileset_paths(id).len();
                self.set_status(format!("Opened file set with {count} file(s)"));
                HostReply::Int(id.0 as i64)
            }
            HostPayload::AddToFileSet { paths, context } => {
                match self.fileset_context_panel(&context) {
                    Ok(pid) => {
                        let paths = paths.into_iter().map(PathBuf::from).collect::<Vec<_>>();
                        match self.add_paths_to_file_set(pid, paths) {
                            Ok(added) => {
                                self.set_status(format!("Added {added} path(s) to file set"));
                                HostReply::Int(added as i64)
                            }
                            Err(err) => HostReply::Err(err),
                        }
                    }
                    Err(err) => HostReply::Err(err),
                }
            }
            HostPayload::HashPath { path } => match self.tasks.spawn_hash(PathBuf::from(path)) {
                Ok(id) => HostReply::Int(id as i64),
                Err(err) => HostReply::Err(err),
            },
            HostPayload::ComparePaths { left, right } => {
                match self
                    .tasks
                    .spawn_compare(PathBuf::from(left), PathBuf::from(right))
                {
                    Ok(id) => HostReply::Int(id as i64),
                    Err(err) => HostReply::Err(err),
                }
            }
            HostPayload::RunCommand { command, context } => {
                let cwd = match &context {
                    InvocationContext::Panel {
                        path: Some(path), ..
                    } => {
                        let path = PathBuf::from(path);
                        if path.is_dir() {
                            Some(path)
                        } else {
                            path.parent().map(Path::to_path_buf)
                        }
                    }
                    _ => None,
                };
                match self.tasks.spawn_process(command, cwd) {
                    Ok(id) => HostReply::Int(id as i64),
                    Err(err) => HostReply::Err(err),
                }
            }
        }
    }
}
