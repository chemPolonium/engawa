//! Canvat application shell: event routing, drawing and command dispatch.

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use canvat::{
    App, Context, Event, Key, KeyEvent, Line, MouseButton, MouseEvent, MouseKind, PointerShape,
    Rect, Style, Theme, View, text_width,
};

use crate::buffer::{BufferHotspot, BufferSpan, HotspotAction, LogicalBuffer, TaskHotspot};
use crate::commands::{InvocationContext, analyze_command_bar};
use crate::layout::{ColumnId, PanelGeometry, PanelId, WorkspaceLayout};
use crate::panels::SortKey;
use crate::scheme::{
    HostPayload, HostReply, HostRequest, SchemeEvent, SchemeRuntime, builtin_names,
};
use crate::tasks::{TaskManager, TaskStatus};
use crate::workspace::{CommandTarget, PanelContent, Workspace, WorkspaceSnapshot};

enum ModalKeyAction {
    None,
    Cancel,
    SubmitPrompt,
    SubmitConfirm,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommandMode {
    Edit,
    Use,
}

impl CommandMode {
    fn toggle(&mut self) {
        *self = match self {
            CommandMode::Edit => CommandMode::Use,
            CommandMode::Use => CommandMode::Edit,
        };
    }

    fn label(self) -> &'static str {
        match self {
            CommandMode::Edit => " EDIT ",
            CommandMode::Use => " USE  ",
        }
    }
}

enum Modal {
    Prompt {
        title: String,
        input: Box<LogicalBuffer>,
        purpose: PromptPurpose,
        error: Option<String>,
    },
    Confirm {
        title: String,
        message: String,
        purpose: ConfirmPurpose,
    },
}

#[derive(Clone)]
enum PromptPurpose {
    CopyTo {
        sources: Vec<PathBuf>,
        move_op: bool,
        base_dir: PathBuf,
    },
    Rename {
        path: PathBuf,
    },
    Mkdir {
        column: ColumnId,
        dir: PathBuf,
    },
    NewFile {
        column: ColumnId,
        dir: PathBuf,
    },
    OpenEditor {
        column: ColumnId,
        base_dir: PathBuf,
    },
    SetFilter {
        panel: PanelId,
    },
    SearchPattern {
        panel: PanelId,
    },
}

#[derive(Clone)]
enum ConfirmPurpose {
    Delete {
        paths: Vec<PathBuf>,
    },
    Overwrite {
        sources: Vec<PathBuf>,
        target: PathBuf,
        move_op: bool,
    },
    ClosePanel {
        panel: PanelId,
    },
    CloseColumn {
        column: ColumnId,
    },
    CloseApp,
}

struct SearchJob {
    panel: PanelId,
    state: Arc<Mutex<SearchJobState>>,
    cancel: Arc<AtomicBool>,
}

#[derive(Default)]
struct SearchJobState {
    results: Vec<PathBuf>,
    scanned: u64,
    total: u64,
    done: bool,
    error: Option<String>,
}

enum DragState {
    ColumnResize {
        index: usize,
        start_x: u16,
        start_weights: Vec<f32>,
        workspace_width: u16,
    },
    PanelDrag {
        panel: PanelId,
        source_column: ColumnId,
        source_index: usize,
        start_x: u16,
        start_y: u16,
        snapshot: WorkspaceSnapshot,
        start_geometry: WorkspaceLayout,
    },
}

pub struct EngawaApp {
    workspace: Workspace,
    tasks: Arc<TaskManager>,
    scheme: SchemeRuntime,
    defined: BTreeSet<String>,
    status: String,
    mode: CommandMode,
    modal: Option<Modal>,
    drag: Option<DragState>,
    ticks: u64,
    initialized: bool,
    last_task_status: HashMap<u64, TaskStatus>,
    search_jobs: Vec<SearchJob>,
    quit_requested: bool,
}

impl Default for EngawaApp {
    fn default() -> Self {
        Self::new()
    }
}

impl EngawaApp {
    pub fn new() -> Self {
        let start_dir = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        let workspace = Workspace::new(start_dir);
        let tasks = TaskManager::new();
        let scheme = SchemeRuntime::start();
        let defined: BTreeSet<String> = builtin_names().into_iter().collect();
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
            ticks: 0,
            initialized: false,
            last_task_status: HashMap::new(),
            search_jobs: Vec::new(),
            quit_requested: false,
        }
    }

    fn palette(&self) -> Theme {
        Theme::orange()
    }

    fn set_status(&mut self, message: impl Into<String>) {
        self.status = message.into();
    }

    fn set_error(&mut self, message: impl Into<String>) {
        self.status = format!("Error: {}", message.into());
    }

    fn layout(&self, ctx: &Context) -> WorkspaceLayout {
        self.workspace
            .layout(ctx.width, ctx.height, ctx.window_controls_width())
    }

    fn refresh_command_annotations(&mut self) {
        let theme = self.palette();
        let p = theme.palette;
        let defined = &self.defined;
        let mode = self.mode;
        let apply = |buffer: &mut LogicalBuffer| {
            let text = buffer.text().to_string();
            let analysis = analyze_command_bar(&text, defined);
            let mut spans = Vec::new();
            let mut hotspots = Vec::new();
            for token in &analysis.tokens {
                let style = if token.executable() {
                    Style::new().fg(p.accent).bold().underline()
                } else {
                    Style::new().fg(p.error).underline()
                };
                spans.push(BufferSpan::new(token.start, token.end, style));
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
            buffer.set_spans(spans);
            buffer.set_hotspots(hotspots);
        };
        apply(&mut self.workspace.global_command);
        for col in &mut self.workspace.columns {
            apply(&mut col.command);
            for panel in &mut col.panels {
                apply(&mut panel.command);
            }
        }
    }

    fn focus_command_bar(&mut self, target: CommandTarget) {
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

    fn focus_panel(&mut self, id: PanelId, layout: &WorkspaceLayout) {
        self.workspace.focus_panel = Some(id);
        self.workspace.focus_command = None;
        if let Some(geom) = layout.panel(id)
            && let Some(col) = self.workspace.columns.get(geom.column_index)
        {
            self.workspace.active_column = Some(col.id);
        }
    }

    fn handle_invoke(&mut self, target: CommandTarget, name: &str) {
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
        match self.scheme.invoke(name.to_string(), context) {
            true => self.set_status(format!("Running {name} ...")),
            false => self.set_error("Scheme runtime is unavailable"),
        }
    }

    fn process_background(&mut self, ctx: &mut Context) {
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
        for record in &snapshot {
            let prev = self.last_task_status.insert(record.id, record.status);
            if let Some(prev) = prev
                && !prev.finished()
                && record.status.finished()
            {
                task_finished = true;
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
            }
        }
        self.workspace.update_task_panels(&snapshot);
        if task_finished {
            self.workspace.refresh_directories();
        }

        // Poll search jobs.
        let notifier = self.scheme.notifier();
        let mut remaining_jobs = Vec::new();
        for job in self.search_jobs.drain(..) {
            let state_snapshot = job
                .state
                .lock()
                .map(|s| {
                    (
                        s.results.clone(),
                        s.scanned,
                        s.total,
                        s.done,
                        s.error.clone(),
                    )
                })
                .ok();
            if let Some((results, scanned, total, done, error)) = state_snapshot {
                if let Some(crate::workspace::Panel {
                    content: PanelContent::Search(search),
                    ..
                }) = self.workspace.panel_mut(job.panel)
                {
                    search.results = results;
                    search.scanned = scanned;
                    search.total = total;
                    search.done = done;
                    search.error = error;
                    search.rebuild();
                }
                if done {
                    if !job.cancel.load(Ordering::Relaxed) {
                        // finished; drop job
                    }
                } else {
                    remaining_jobs.push(job);
                }
            } else {
                remaining_jobs.push(job);
            }
        }
        self.search_jobs = remaining_jobs;
        let _ = notifier;

        if self.quit_requested && self.modal.is_none() {
            self.quit_requested = false;
            ctx.quit();
        }
    }

    fn repl_output(&mut self, text: &str) {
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

    fn handle_host_payload(&mut self, payload: HostPayload) -> HostReply {
        match payload {
            HostPayload::Action { name, context } => match self.execute_action(&name, &context) {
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
                match self.directory_context_panel(&context) {
                    Ok(pid) => {
                        let paths = self
                            .workspace
                            .panel(pid)
                            .and_then(|p| match &p.content {
                                PanelContent::Directory(d) => Some(
                                    d.selected_paths()
                                        .into_iter()
                                        .map(|p| p.display().to_string())
                                        .collect(),
                                ),
                                _ => None,
                            })
                            .unwrap_or_default();
                        HostReply::List(paths)
                    }
                    Err(err) => HostReply::Err(err),
                }
            }
        }
    }

    fn target_column_for_context(&self, context: &InvocationContext) -> Option<ColumnId> {
        match context {
            InvocationContext::Global => self.workspace.default_target_column(None),
            InvocationContext::Column { column }
            | InvocationContext::Panel { column, .. }
            | InvocationContext::Repl { column, .. } => Some(ColumnId(*column))
                .filter(|id| self.workspace.column(*id).is_some())
                .or_else(|| self.workspace.default_target_column(None)),
        }
    }

    fn context_panel_id(context: &InvocationContext) -> Option<PanelId> {
        match context {
            InvocationContext::Panel { panel, .. } | InvocationContext::Repl { panel, .. } => {
                Some(PanelId(*panel))
            }
            _ => None,
        }
    }

    fn directory_context_panel(&self, context: &InvocationContext) -> Result<PanelId, String> {
        if let Some(pid) = Self::context_panel_id(context) {
            match self.workspace.panel(pid) {
                Some(crate::workspace::Panel {
                    content: PanelContent::Directory(_),
                    ..
                }) => return Ok(pid),
                Some(_) => return Err("command requires a directory panel context".into()),
                None => return Err("context panel no longer exists".into()),
            }
        }
        if matches!(context, InvocationContext::Global) {
            if let Some(pid) = self.workspace.focus_panel
                && matches!(
                    self.workspace.panel(pid),
                    Some(crate::workspace::Panel {
                        content: PanelContent::Directory(_),
                        ..
                    })
                )
            {
                return Ok(pid);
            }
            if let Some(panel) = self
                .workspace
                .columns
                .iter()
                .flat_map(|c| c.panels.iter())
                .find(|p| matches!(p.content, PanelContent::Directory(_)))
            {
                return Ok(panel.id);
            }
        }
        Err("command requires a directory panel context".into())
    }

    fn editor_context_panel(&self, context: &InvocationContext) -> Result<PanelId, String> {
        if let Some(pid) = Self::context_panel_id(context) {
            match self.workspace.panel(pid) {
                Some(crate::workspace::Panel {
                    content: PanelContent::Editor(_),
                    ..
                }) => return Ok(pid),
                Some(_) => return Err("command requires an editor panel context".into()),
                None => return Err("context panel no longer exists".into()),
            }
        }
        if matches!(context, InvocationContext::Global)
            && let Some(pid) = self.workspace.focus_panel
            && matches!(
                self.workspace.panel(pid),
                Some(crate::workspace::Panel {
                    content: PanelContent::Editor(_),
                    ..
                })
            )
        {
            return Ok(pid);
        }
        Err("command requires an editor panel context".into())
    }

    fn execute_action(&mut self, name: &str, context: &InvocationContext) -> Result<(), String> {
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
                            PanelContent::Directory(d) => Some(d.path.display().to_string()),
                            _ => None,
                        })
                        .unwrap_or_default();
                    self.set_status(format!("Directory: {path}"));
                }
            }
            "open" => {
                let pid = self.directory_context_panel(context)?;
                self.open_directory_cursor(pid)?;
            }
            "cp" | "mv" => {
                let move_op = name == "mv";
                let pid = self.directory_context_panel(context)?;
                let (sources, base) = match self.workspace.panel(pid).map(|p| &p.content) {
                    Some(PanelContent::Directory(dir)) => (dir.selected_paths(), dir.path.clone()),
                    _ => return Err("not a directory panel".into()),
                };
                if sources.is_empty() {
                    return Err("no file selected".into());
                }
                let initial = self
                    .workspace
                    .other_directory_path(pid)
                    .unwrap_or_else(|| base.clone());
                let initial = initial.display().to_string();
                let title = if move_op {
                    format!("Move {} item(s) to:", sources.len())
                } else {
                    format!("Copy {} item(s) to:", sources.len())
                };
                self.open_prompt(
                    &title,
                    &initial,
                    PromptPurpose::CopyTo {
                        sources,
                        move_op,
                        base_dir: base,
                    },
                );
            }
            "rm" => {
                let pid = self.directory_context_panel(context)?;
                let paths = self
                    .workspace
                    .panel(pid)
                    .and_then(|p| match &p.content {
                        PanelContent::Directory(d) => Some(d.selected_paths()),
                        _ => None,
                    })
                    .unwrap_or_default();
                if paths.is_empty() {
                    return Err("no file selected".into());
                }
                let message = format!(
                    "Delete {} item(s)?\n{}",
                    paths.len(),
                    paths
                        .iter()
                        .take(3)
                        .map(|p| p.display().to_string())
                        .collect::<Vec<_>>()
                        .join("\n")
                );
                self.modal = Some(Modal::Confirm {
                    title: "Confirm delete".into(),
                    message,
                    purpose: ConfirmPurpose::Delete { paths },
                });
            }
            "ren" => {
                let pid = self.directory_context_panel(context)?;
                let (path, dir_path) = match self.workspace.panel(pid).map(|p| &p.content) {
                    Some(PanelContent::Directory(dir)) => {
                        let selected = dir.selection_or_cursor();
                        if selected.len() != 1 {
                            return Err("select exactly one item to rename".into());
                        }
                        let path = dir.entries.get(selected[0]).map(|e| e.path.clone());
                        (path, dir.path.clone())
                    }
                    _ => return Err("not a directory panel".into()),
                };
                let Some(path) = path else {
                    return Err("no item selected".into());
                };
                let _ = dir_path;
                let initial = path
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_default();
                self.open_prompt("Rename to:", &initial, PromptPurpose::Rename { path });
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
                let pid = self.editor_context_panel(context)?;
                let result = if let Some(panel) = self.workspace.panel_mut(pid)
                    && let PanelContent::Editor(ed) = &mut panel.content
                {
                    ed.save()
                } else {
                    Err("not an editor panel".into())
                };
                match result {
                    Ok(()) => {
                        let path = self
                            .workspace
                            .panel(pid)
                            .map(|p| match &p.content {
                                PanelContent::Editor(ed) => ed.path.display().to_string(),
                                _ => String::new(),
                            })
                            .unwrap_or_default();
                        self.set_status(format!("Saved {path}"));
                    }
                    Err(err) => {
                        self.set_error(err.clone());
                        return Err(err);
                    }
                }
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
                let (initial, base_dir) = match context {
                    InvocationContext::Panel { panel, .. } => {
                        match self.workspace.panel(PanelId(*panel)).map(|p| &p.content) {
                            Some(PanelContent::Directory(dir)) => {
                                let initial = dir
                                    .cursor_path()
                                    .or_else(|| Some(dir.path.clone()))
                                    .unwrap_or_default();
                                (initial.display().to_string(), dir.path.clone())
                            }
                            Some(PanelContent::Editor(ed)) => (
                                ed.path.display().to_string(),
                                ed.path.parent().unwrap_or(Path::new(".")).to_path_buf(),
                            ),
                            _ => (
                                String::new(),
                                std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
                            ),
                        }
                    }
                    _ => (
                        String::new(),
                        std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
                    ),
                };
                self.open_prompt(
                    "Open file path:",
                    &initial,
                    PromptPurpose::OpenEditor {
                        column: target,
                        base_dir,
                    },
                );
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
                // On a search panel `find` asks for the pattern; elsewhere it
                // opens a new search panel rooted at the current directory.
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
                    let next = match dir.sort {
                        SortKey::Name => SortKey::Size,
                        SortKey::Size => SortKey::Modified,
                        SortKey::Modified => SortKey::Name,
                    };
                    dir.set_sort(next);
                    self.set_status(format!("Sorted by {}", next.label()));
                }
            }
            "filter" => {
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
                let mut message = "Cleared";
                if let Some(pid) = pid
                    && let Some(panel) = self.workspace.panel_mut(pid)
                {
                    match &mut panel.content {
                        PanelContent::Directory(dir) => {
                            dir.clear_filter();
                            message = "Filter cleared";
                        }
                        PanelContent::Repl(repl) => {
                            repl.clear_output();
                            message = "REPL output cleared";
                        }
                        PanelContent::Tasks(_) => {
                            let n = self.tasks.clear_finished();
                            message = if n == 0 {
                                "No finished tasks to clear"
                            } else {
                                "Finished tasks cleared"
                            };
                        }
                        PanelContent::Search(search) => {
                            search.results.clear();
                            search.done = false;
                            search.rebuild();
                            message = "Search results cleared";
                        }
                        PanelContent::Editor(_) => {
                            return Err("clear is not available in the editor".into());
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
            other => return Err(format!("unknown action: {other}")),
        }
        Ok(())
    }

    fn panel_location_info(&self, pid: PanelId) -> Option<(ColumnId, PathBuf)> {
        let (ci, _) = self.workspace.panel_location(pid)?;
        let column = self.workspace.columns.get(ci)?.id;
        Some((
            column,
            std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
        ))
    }

    fn open_prompt(&mut self, title: &str, initial: &str, purpose: PromptPurpose) {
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

    fn open_directory_cursor(&mut self, pid: PanelId) -> Result<(), String> {
        let Some((column, entry_path, is_dir)) = ({
            let Some((ci, _)) = self.workspace.panel_location(pid) else {
                return Err("directory panel no longer exists".into());
            };
            let column = self.workspace.columns[ci].id;
            let entry = match self.workspace.panel(pid).map(|p| &p.content) {
                Some(PanelContent::Directory(dir)) => {
                    dir.cursor_entry().map(|e| (e.path.clone(), e.is_dir))
                }
                _ => None,
            };
            entry.map(|(path, is_dir)| (column, path, is_dir))
        }) else {
            return Err("no item selected".into());
        };
        if is_dir {
            if let Some(panel) = self.workspace.panel_mut(pid)
                && let PanelContent::Directory(dir) = &mut panel.content
            {
                dir.set_path(&entry_path);
                dir.ensure_cursor_visible(dir.buffer.last_content_height().max(1));
            }
            self.set_status(format!("Directory: {}", entry_path.display()));
            Ok(())
        } else {
            self.open_path(&entry_path, Some(column), Some(pid))
        }
    }

    fn open_path(
        &mut self,
        path: &Path,
        column: Option<ColumnId>,
        context_panel: Option<PanelId>,
    ) -> Result<(), String> {
        if path.is_dir() {
            if let Some(pid) = context_panel
                && let Some(panel) = self.workspace.panel_mut(pid)
                && let PanelContent::Directory(dir) = &mut panel.content
            {
                dir.set_path(path);
                self.workspace.focus_panel = Some(pid);
                self.set_status(format!("Directory: {}", path.display()));
                return Ok(());
            }
            let target = column.or_else(|| self.workspace.default_target_column(None));
            self.workspace
                .add_directory_panel(target, path.to_path_buf());
            self.set_status(format!("Directory: {}", path.display()));
            return Ok(());
        }
        if path.is_file() {
            let target = column
                .or_else(|| context_panel.and_then(|pid| self.workspace.panel_column(pid)))
                .or_else(|| self.workspace.default_target_column(None));
            let id = self
                .workspace
                .add_editor_panel(target, path.to_path_buf())?;
            self.workspace.focus_panel = Some(id);
            self.set_status(format!("Opened {}", path.display()));
            return Ok(());
        }
        Err(format!("not found: {}", path.display()))
    }

    fn request_close_panel(&mut self, pid: PanelId) {
        let dirty = self
            .workspace
            .panel(pid)
            .map(|p| match &p.content {
                PanelContent::Editor(ed) => ed.is_dirty(),
                _ => false,
            })
            .unwrap_or(false);
        let title = self
            .workspace
            .panel(pid)
            .map(|p| p.title())
            .unwrap_or_else(|| "panel".into());
        if dirty {
            self.modal = Some(Modal::Confirm {
                title: "Unsaved changes".into(),
                message: format!("Discard unsaved changes in \"{title}\"?"),
                purpose: ConfirmPurpose::ClosePanel { panel: pid },
            });
        } else {
            self.workspace.remove_panel(pid);
        }
    }

    fn request_close_column(
        &mut self,
        col: ColumnId,
        _context: &InvocationContext,
    ) -> Result<(), String> {
        if self.workspace.columns.len() <= 1 {
            return Err("cannot close the last column".into());
        }
        if self.workspace.column(col).is_none() {
            return Err("column no longer exists".into());
        }
        let dirty = self
            .workspace
            .column(col)
            .map(|c| {
                c.panels.iter().any(|p| match &p.content {
                    PanelContent::Editor(ed) => ed.is_dirty(),
                    _ => false,
                })
            })
            .unwrap_or(false);
        if dirty {
            self.modal = Some(Modal::Confirm {
                title: "Unsaved changes".into(),
                message: "This column contains an editor with unsaved changes. Close it anyway?"
                    .into(),
                purpose: ConfirmPurpose::CloseColumn { column: col },
            });
        } else {
            self.workspace.remove_column(col);
        }
        Ok(())
    }

    fn submit_prompt(&mut self, _ctx: &mut Context) {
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
            } => {
                let target = resolve_path(&value, Some(&base_dir));
                self.finish_copy_prompt(sources, target, move_op);
                Ok(())
            }
            PromptPurpose::Rename { path } => {
                let parent = path.parent().unwrap_or(Path::new("."));
                let target = if Path::new(&value).is_absolute()
                    || value.contains('/')
                    || value.contains('\\')
                {
                    resolve_path(&value, Some(parent))
                } else {
                    parent.join(&value)
                };
                if target.exists() {
                    Err(format!("destination already exists: {}", target.display()))
                } else {
                    std::fs::rename(&path, &target)
                        .map_err(|e| format!("rename failed: {e}"))
                        .map(|_| {
                            self.workspace.refresh_directories();
                            self.set_status(format!("Renamed to {}", target.display()));
                        })
                }
            }
            PromptPurpose::Mkdir { column, dir } => {
                let target = dir.join(&value);
                std::fs::create_dir(&target)
                    .map_err(|e| format!("mkdir failed: {e}"))
                    .map(|_| {
                        self.workspace.refresh_directories();
                        self.workspace.active_column = Some(column);
                        self.set_status(format!("Created directory {}", target.display()));
                    })
            }
            PromptPurpose::NewFile { column, dir } => {
                let target = dir.join(&value);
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
            PromptPurpose::OpenEditor { column, base_dir } => {
                let target = resolve_path(&value, Some(&base_dir));
                self.open_path(&target, Some(column), None)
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
            PromptPurpose::SearchPattern { panel } => {
                self.start_search(panel, value);
                Ok(())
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

    fn finish_copy_prompt(&mut self, sources: Vec<PathBuf>, target: PathBuf, move_op: bool) {
        let mut destinations = Vec::new();
        let target_is_dir = target.is_dir();
        if sources.len() > 1 && !target_is_dir {
            self.set_error("destination must be an existing directory for multiple items");
            return;
        }
        for src in &sources {
            let dest = if target_is_dir {
                target.join(src.file_name().unwrap_or_default())
            } else {
                target.clone()
            };
            destinations.push((src.clone(), dest));
        }
        let conflict = destinations.iter().any(|(_, dest)| dest.exists());
        if conflict {
            self.modal = Some(Modal::Confirm {
                title: "Overwrite files".into(),
                message: format!(
                    "{} destination file(s) already exist. Overwrite them?",
                    destinations.iter().filter(|(_, d)| d.exists()).count()
                ),
                purpose: ConfirmPurpose::Overwrite {
                    sources,
                    target,
                    move_op,
                },
            });
            return;
        }
        self.start_transfer(sources, target, move_op, false);
    }

    fn start_transfer(
        &mut self,
        sources: Vec<PathBuf>,
        target: PathBuf,
        move_op: bool,
        overwrite: bool,
    ) {
        let target_is_dir = target.is_dir();
        if sources.len() > 1 && !target_is_dir {
            self.set_error("destination must be an existing directory for multiple items");
            return;
        }
        let mut ids = Vec::new();
        let mut errors = Vec::new();
        for src in &sources {
            let dest = if target_is_dir {
                target.join(src.file_name().unwrap_or_default())
            } else {
                target.clone()
            };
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
            self.set_status(format!("Started {} background task(s)", ids.len()));
            self.workspace.update_task_panels(&self.tasks.snapshot());
        }
        if let Some(err) = errors.into_iter().next() {
            self.set_error(err);
        }
    }

    fn start_search(&mut self, panel: PanelId, pattern: String) {
        let Some(root) = self.workspace.panel(panel).and_then(|p| match &p.content {
            PanelContent::Search(s) => Some(s.root.clone()),
            _ => None,
        }) else {
            self.set_error("search panel no longer exists");
            return;
        };
        if let Some(p) = self.workspace.panel_mut(panel)
            && let PanelContent::Search(s) = &mut p.content
        {
            s.pattern = pattern.clone();
            s.results.clear();
            s.scanned = 0;
            s.total = 0;
            s.done = false;
            s.error = None;
            s.rebuild();
        }
        let status_msg = format!("Searching for \"{pattern}\"...");
        let pattern_worker = pattern.clone();
        let state = Arc::new(Mutex::new(SearchJobState::default()));
        let cancel = Arc::new(AtomicBool::new(false));
        let state_worker = Arc::clone(&state);
        let cancel_worker = Arc::clone(&cancel);
        let notifier = self.scheme.notifier();
        std::thread::Builder::new()
            .name("engawa-search".into())
            .spawn(move || {
                let result = crate::panels::scan_search(
                    &root,
                    &pattern_worker,
                    |scanned, total, results| {
                        if let Ok(mut guard) = state_worker.lock() {
                            guard.scanned = scanned;
                            guard.total = total;
                            guard.results = results.to_vec();
                        }
                        notifier.wake();
                    },
                    || cancel_worker.load(Ordering::Relaxed),
                );
                if let Ok(mut guard) = state_worker.lock() {
                    match result {
                        Ok(results) => guard.results = results,
                        Err(err) => guard.error = Some(err.to_string()),
                    }
                    guard.done = true;
                }
                notifier.wake();
            })
            .ok();
        self.search_jobs.push(SearchJob {
            panel,
            state,
            cancel,
        });
        self.set_status(status_msg);
    }

    fn submit_confirm(&mut self, ctx: &mut Context) {
        let Some(Modal::Confirm { purpose, .. }) = self.modal.take() else {
            return;
        };
        match purpose {
            ConfirmPurpose::Delete { paths } => {
                let mut started = 0;
                for path in paths {
                    match self.tasks.spawn_delete(path) {
                        Ok(_) => started += 1,
                        Err(err) => self.set_error(err),
                    }
                }
                if started > 0 {
                    self.set_status(format!("Started {started} delete task(s)"));
                    self.workspace.update_task_panels(&self.tasks.snapshot());
                }
            }
            ConfirmPurpose::Overwrite {
                sources,
                target,
                move_op,
            } => {
                self.start_transfer(sources, target, move_op, true);
            }
            ConfirmPurpose::ClosePanel { panel } => {
                self.workspace.remove_panel(panel);
            }
            ConfirmPurpose::CloseColumn { column } => {
                self.workspace.remove_column(column);
            }
            ConfirmPurpose::CloseApp => {
                self.quit_requested = true;
                ctx.quit();
            }
        }
    }

    fn copy_focused_selection(&mut self, ctx: &mut Context, cut: bool) -> bool {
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
            true
        } else {
            false
        }
    }

    fn modal_key_action(&mut self, ctx: &mut Context, key: KeyEvent) -> ModalKeyAction {
        let Some(modal) = self.modal.as_mut() else {
            return ModalKeyAction::None;
        };
        match modal {
            Modal::Prompt { input, error, .. } => match key.key {
                Key::Esc => ModalKeyAction::Cancel,
                Key::Enter => ModalKeyAction::SubmitPrompt,
                _ => {
                    if input.handle_key(key, ctx.ticks) {
                        *error = None;
                    }
                    ModalKeyAction::None
                }
            },
            Modal::Confirm { .. } => match key.key {
                Key::Esc => ModalKeyAction::Cancel,
                Key::Enter => ModalKeyAction::SubmitConfirm,
                Key::Char('y') | Key::Char('Y') if !key.ctrl && !key.alt => {
                    ModalKeyAction::SubmitConfirm
                }
                Key::Char('n') | Key::Char('N') if !key.ctrl && !key.alt => ModalKeyAction::Cancel,
                _ => ModalKeyAction::None,
            },
        }
    }

    fn handle_key(&mut self, ctx: &mut Context, key: KeyEvent) {
        self.ticks = ctx.ticks;
        if self.modal.is_some() {
            match self.modal_key_action(ctx, key) {
                ModalKeyAction::Cancel => self.modal = None,
                ModalKeyAction::SubmitPrompt => self.submit_prompt(ctx),
                ModalKeyAction::SubmitConfirm => self.submit_confirm(ctx),
                ModalKeyAction::None => {}
            }
            return;
        }
        if let Some(drag) = self.drag.take() {
            if key.key == Key::Esc {
                if let DragState::PanelDrag { snapshot, .. } = &drag {
                    self.workspace.restore_layout(snapshot);
                }
                self.drag = None;
                self.set_status("Drag cancelled");
                ctx.reset_cursor();
                return;
            }
            self.drag = Some(drag);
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
        if key.ctrl && !key.alt && key.is_ctrl('s') {
            let save_msg: Result<Option<String>, String> =
                if let Some(pid) = self.workspace.focus_panel {
                    if let Some(panel) = self.workspace.panel_mut(pid)
                        && let PanelContent::Editor(ed) = &mut panel.content
                    {
                        ed.save()
                            .map(|_| Some(format!("Saved {}", ed.path.display())))
                    } else {
                        let context = self
                            .workspace
                            .context_for_panel(pid)
                            .unwrap_or(InvocationContext::Global);
                        self.execute_action("save", &context).map(|_| None)
                    }
                } else {
                    Ok(None)
                };
            match save_msg {
                Ok(Some(msg)) => self.set_status(msg),
                Ok(None) => {}
                Err(err) => self.set_error(err),
            }
            return;
        }
        if key.ctrl && !key.alt && key.is_ctrl('w') {
            if let Some(pid) = self.workspace.focus_panel {
                self.request_close_panel(pid);
            }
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
        }
        if key.ctrl && !key.alt && key.is_ctrl('x') && self.copy_focused_selection(ctx, true) {
            return;
        }

        let layout = self.layout(ctx);
        if let Some(target) = self.workspace.focus_command
            && self.mode == CommandMode::Edit
        {
            if key.key == Key::Enter && !key.ctrl && !key.alt {
                // Enter finishes editing and switches to use mode, matching
                // the edit -> use click-command workflow.
                self.mode = CommandMode::Use;
                self.workspace.focus_command = None;
                self.refresh_command_annotations();
                self.set_status("Command bars: USE mode (click command names)");
                return;
            }
            let handled = self
                .workspace
                .command_buffer_mut(target)
                .map(|b| b.handle_key(key, ctx.ticks))
                .unwrap_or(false);
            if handled {
                self.refresh_command_annotations();
            }
            return;
        }

        let Some(pid) = self.workspace.focus_panel else {
            return;
        };
        let content_height = layout.panel(pid).map(|p| p.content.h).unwrap_or(10).max(1);
        let mut status_update: Option<String> = None;
        let mut open_dir = false;
        let mut submit_repl = false;
        let mut parent_dir = false;

        if let Some(panel) = self.workspace.panel_mut(pid) {
            match &mut panel.content {
                PanelContent::Directory(dir) => match key.key {
                    Key::Up => dir.move_cursor(-1, key.shift),
                    Key::Down => dir.move_cursor(1, key.shift),
                    Key::PageUp => dir.move_cursor(-(content_height as i32), key.shift),
                    Key::PageDown => dir.move_cursor(content_height as i32, key.shift),
                    Key::Home => dir.move_cursor(-(dir.cursor as i32), key.shift),
                    Key::End => {
                        let max = dir.entries.len().saturating_sub(1) as i32;
                        dir.move_cursor(max, key.shift);
                    }
                    Key::Char(' ') if !key.ctrl => dir.toggle_cursor(),
                    Key::Enter => open_dir = true,
                    Key::Backspace => parent_dir = true,
                    Key::Esc => dir.clear_selection(),
                    Key::Delete => {
                        status_update =
                            Some("Use the `rm` command to delete selected files".into());
                    }
                    Key::F(2) => {
                        status_update = Some("Use the `ren` command to rename a file".into());
                    }
                    _ => {}
                },
                PanelContent::Editor(ed) => {
                    let before = ed.buffer.text().to_string();
                    if ed.buffer.handle_key(key, ctx.ticks) && ed.buffer.text() != before {
                        status_update = Some(format!("{} (modified)", ed.path.display()));
                    }
                }
                PanelContent::Repl(repl) => match key.key {
                    Key::Enter if !key.ctrl => submit_repl = true,
                    Key::Up if !key.ctrl => {
                        repl.history_prev();
                    }
                    Key::Down if !key.ctrl => {
                        repl.history_next();
                    }
                    Key::Char('l') if key.ctrl => repl.clear_output(),
                    _ => {
                        repl.input.handle_key(key, ctx.ticks);
                    }
                },
                PanelContent::Tasks(tasks) => match key.key {
                    Key::Up => {
                        tasks.buffer.scroll_by(-3);
                    }
                    Key::Down => {
                        tasks.buffer.scroll_by(3);
                    }
                    Key::PageUp => {
                        tasks.buffer.scroll_by(-(content_height as i32));
                    }
                    Key::PageDown => {
                        tasks.buffer.scroll_by(content_height as i32);
                    }
                    _ => {}
                },
                PanelContent::Search(search) => match key.key {
                    Key::Up => {
                        search.buffer.scroll_by(-3);
                    }
                    Key::Down => {
                        search.buffer.scroll_by(3);
                    }
                    Key::PageUp => {
                        search.buffer.scroll_by(-(content_height as i32));
                    }
                    Key::PageDown => {
                        search.buffer.scroll_by(content_height as i32);
                    }
                    _ => {}
                },
            }
        }
        if let Some(msg) = status_update {
            self.set_status(msg);
        }
        if let Some(panel) = self.workspace.panel_mut(pid)
            && let PanelContent::Directory(dir) = &mut panel.content
        {
            dir.ensure_cursor_visible(content_height);
        }
        if open_dir && let Err(err) = self.open_directory_cursor(pid) {
            self.set_error(err);
        }
        if parent_dir {
            let moved = if let Some(panel) = self.workspace.panel_mut(pid)
                && let PanelContent::Directory(dir) = &mut panel.content
            {
                dir.go_parent()
            } else {
                false
            };
            if !moved {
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

    fn handle_mouse(&mut self, ctx: &mut Context, m: MouseEvent) {
        self.ticks = ctx.ticks;
        let modal_kind = match self.modal.as_ref() {
            Some(Modal::Prompt { .. }) => 1,
            Some(Modal::Confirm { .. }) => 2,
            None => 0,
        };
        if modal_kind != 0 {
            let width = ctx.width;
            let height = ctx.height;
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
            } else if matches!(m.kind, MouseKind::Down(MouseButton::Left)) {
                let (_, yes, no) = modal_confirm_rects(width, height);
                if yes.contains(m.x, m.y) {
                    self.submit_confirm(ctx);
                } else if no.contains(m.x, m.y) {
                    self.modal = None;
                }
            }
            return;
        }
        if self.drag.is_some() {
            self.handle_drag_mouse(ctx, m);
            return;
        }
        let layout = self.layout(ctx);
        match m.kind {
            MouseKind::Down(MouseButton::Left) => {
                if layout.mode_button.contains(m.x, m.y) {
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
                // Panel drag squares take precedence over the nearby column
                // divider hit zone.
                if let Some(geom) = layout.grip_at(m.x, m.y) {
                    self.begin_panel_drag(geom, &layout, m);
                    return;
                }
                if let Some(divider) = layout.divider_at(m.x, m.y) {
                    self.drag = Some(DragState::ColumnResize {
                        index: divider.index,
                        start_x: m.x,
                        start_weights: self.workspace.column_weights(),
                        workspace_width: layout.workspace.w,
                    });
                    ctx.set_cursor(PointerShape::ResizeHorizontal);
                    return;
                }
                if let Some((hit, _)) = layout.command_bar_at(m.x, m.y) {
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
                if let Some(col) = layout.column_at_x(m.x) {
                    self.workspace.active_column = Some(col.id);
                    self.workspace.focus_panel = None;
                    self.workspace.focus_command = None;
                }
            }
            MouseKind::Drag(MouseButton::Left) => {}
            MouseKind::Up(MouseButton::Left) => {
                ctx.reset_cursor();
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
                if let Some(geom) = layout.panel_at(m.x, m.y) {
                    self.scroll_panel(geom.id, geom, m, delta);
                }
            }
            MouseKind::ScrollLeft | MouseKind::ScrollRight => {}
            MouseKind::Down(MouseButton::Right) => {}
            MouseKind::Down(MouseButton::Middle) => {}
            MouseKind::Drag(_) | MouseKind::Up(_) => {}
        }
    }

    fn update_hover_cursor(&mut self, ctx: &mut Context, layout: &WorkspaceLayout, m: MouseEvent) {
        if layout.grip_at(m.x, m.y).is_some() {
            ctx.set_cursor(PointerShape::ResizeVertical);
            return;
        }
        if layout.divider_at(m.x, m.y).is_some() {
            ctx.set_cursor(PointerShape::ResizeHorizontal);
            return;
        }
        if let Some((hit, _)) = layout.command_bar_at(m.x, m.y) {
            let target = Workspace::command_target_from_hit(hit);
            if self.mode == CommandMode::Use
                && matches!(
                    self.workspace
                        .command_buffer(target)
                        .and_then(|b| b.hotspot_at(m.x, m.y)),
                    Some(HotspotAction::Command { .. })
                )
            {
                ctx.set_cursor(PointerShape::Hand);
                return;
            }
            if self.mode == CommandMode::Edit {
                ctx.set_cursor(PointerShape::IBeam);
                return;
            }
        }
        if let Some(geom) = layout.panel_at(m.x, m.y)
            && geom.content.contains(m.x, m.y)
            && let Some(panel) = self.workspace.panel(geom.id)
        {
            let editable = match &panel.content {
                PanelContent::Editor(_) => true,
                PanelContent::Repl(_) => m.y == geom.content.bottom().saturating_sub(1),
                _ => false,
            };
            if editable {
                ctx.set_cursor(PointerShape::IBeam);
                return;
            }
            if matches!(&panel.content, PanelContent::Directory(_)) {
                let hotspot = self
                    .workspace
                    .panel(geom.id)
                    .and_then(|p| match &p.content {
                        PanelContent::Directory(d) => d.buffer.hotspot_at(m.x, m.y),
                        _ => None,
                    });
                if matches!(hotspot, Some(HotspotAction::DirectoryRow(_))) {
                    ctx.set_cursor(PointerShape::Hand);
                    return;
                }
            }
        }
        ctx.set_cursor(PointerShape::Arrow);
    }

    fn scroll_panel(&mut self, _pid: PanelId, geom: PanelGeometry, m: MouseEvent, delta: i32) {
        if let Some(panel) = self.workspace.panel_mut(geom.id) {
            match &mut panel.content {
                PanelContent::Directory(dir) => {
                    dir.buffer.scroll_by(delta);
                }
                PanelContent::Editor(ed) => {
                    ed.buffer.scroll_by(delta);
                }
                PanelContent::Repl(repl) => {
                    if m.y < geom.content.bottom().saturating_sub(1) {
                        repl.output.scroll_by(delta);
                    }
                }
                PanelContent::Tasks(tasks) => {
                    tasks.buffer.scroll_by(delta);
                }
                PanelContent::Search(search) => {
                    search.buffer.scroll_by(delta);
                }
            }
        }
    }

    fn handle_panel_mouse(&mut self, ctx: &mut Context, geom: PanelGeometry, m: MouseEvent) {
        let pid = geom.id;
        if !matches!(m.kind, MouseKind::Down(MouseButton::Left)) {
            return;
        }
        let mut open_cursor = false;
        let mut task_action: Option<(u64, TaskHotspot)> = None;
        let mut handle_edit = false;
        let mut handle_repl_input = false;
        let content_h = geom.content.h.max(1);
        if let Some(panel) = self.workspace.panel_mut(pid) {
            match &mut panel.content {
                PanelContent::Directory(dir) => {
                    if let Some(HotspotAction::DirectoryRow(row)) = dir.buffer.hotspot_at(m.x, m.y)
                    {
                        if m.clicks >= 2 {
                            if let Some(entry) = dir.entries.get(row).cloned() {
                                if entry.is_dir {
                                    dir.set_path(&entry.path);
                                    dir.ensure_cursor_visible(content_h);
                                } else {
                                    dir.cursor = row;
                                    dir.selected.clear();
                                    dir.selected.insert(row);
                                    dir.anchor = Some(row);
                                    open_cursor = true;
                                }
                            }
                        } else {
                            dir.click_row(row, m.ctrl, m.shift);
                            dir.ensure_cursor_visible(content_h);
                        }
                    }
                }
                PanelContent::Editor(_) => {
                    handle_edit = true;
                }
                PanelContent::Repl(repl) => {
                    let input_y = geom.content.bottom().saturating_sub(1);
                    if m.y == input_y && geom.content.h > 0 {
                        handle_repl_input = true;
                    } else if geom.content.h > 1 && m.y >= geom.content.y && m.y < input_y {
                        repl.output.touch(ctx.ticks);
                    }
                }
                PanelContent::Tasks(tasks) => {
                    if let Some(HotspotAction::TaskAction { id, action }) =
                        tasks.buffer.hotspot_at(m.x, m.y)
                    {
                        task_action = Some((id, action));
                    }
                }
                PanelContent::Search(_) => {}
            }
        }
        if handle_edit
            && let Some(panel) = self.workspace.panel_mut(pid)
            && let PanelContent::Editor(ed) = &mut panel.content
        {
            ed.buffer.handle_mouse_edit(m, ctx.ticks);
        }
        if handle_repl_input
            && let Some(panel) = self.workspace.panel_mut(pid)
            && let PanelContent::Repl(repl) = &mut panel.content
        {
            repl.input.handle_mouse_edit(m, ctx.ticks);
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

    fn begin_panel_drag(&mut self, geom: PanelGeometry, layout: &WorkspaceLayout, m: MouseEvent) {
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
    }

    fn handle_drag_mouse(&mut self, ctx: &mut Context, m: MouseEvent) {
        let Some(mut drag) = self.drag.take() else {
            return;
        };
        match &mut drag {
            DragState::ColumnResize {
                index,
                start_x,
                start_weights,
                workspace_width,
            } => {
                let delta = i32::from(m.x) - i32::from(*start_x);
                match m.kind {
                    MouseKind::Drag(MouseButton::Left) | MouseKind::Move => {
                        self.workspace.resize_column_divider(
                            *index,
                            start_weights,
                            delta,
                            *workspace_width,
                        );
                        self.drag = Some(drag);
                    }
                    MouseKind::Up(MouseButton::Left) => {
                        ctx.reset_cursor();
                    }
                    MouseKind::Down(MouseButton::Left) => {
                        self.drag = Some(drag);
                    }
                    _ => {
                        self.drag = Some(drag);
                    }
                }
            }
            DragState::PanelDrag {
                panel,
                source_column,
                source_index,
                start_x,
                start_y,
                snapshot,
                start_geometry,
            } => {
                match m.kind {
                    MouseKind::Drag(MouseButton::Left) | MouseKind::Move => {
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
                    MouseKind::Up(MouseButton::Left) => {
                        ctx.reset_cursor();
                        // Layout preview is already committed.
                    }
                    MouseKind::Down(MouseButton::Left) => {
                        self.drag = Some(drag);
                    }
                    _ => {
                        self.drag = Some(drag);
                    }
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn preview_panel_drag(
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
        let Some(target_col_geom) = start_geometry.column_at_x(px) else {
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
                return;
            }
            // Otherwise resize the boundary above this panel (if any).
            if source_index > 0 {
                let delta = i32::from(py) - i32::from(start_y);
                if delta != 0 {
                    let weights = self.workspace.column_panel_weights(source_column);
                    let mut new_weights = weights.clone();
                    let idx = source_index;
                    if idx - 1 < new_weights.len() && idx < new_weights.len() {
                        let upper = weights[idx - 1] as i32;
                        let lower = weights[idx] as i32;
                        let adj = delta.max(-(lower - 1)).min(upper - 1);
                        new_weights[idx - 1] = (upper + adj).max(1) as u16;
                        new_weights[idx] = (lower - adj).max(1) as u16;
                        self.workspace
                            .set_column_panels_weights(source_column, &new_weights);
                    }
                }
            } else {
                let _ = start_x;
            }
        }
    }

    fn handle_paste(&mut self, ctx: &mut Context, text: String) {
        if let Some(Modal::Prompt { input, error, .. }) = self.modal.as_mut() {
            if input.paste_text(&text) {
                *error = None;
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
        if let Some(panel) = self.workspace.panel_mut(pid) {
            match &mut panel.content {
                PanelContent::Editor(ed) => {
                    ed.buffer.paste_text(&text);
                }
                PanelContent::Repl(repl) => {
                    repl.input.paste_text(&text);
                }
                _ => {}
            }
        }
        self.ticks = ctx.ticks;
    }

    fn draw_modal(&mut self, view: &mut View<'_>, width: u16, height: u16) {
        let theme = self.palette();
        let p = theme.palette;
        let has_modal = match self.modal.as_ref() {
            Some(Modal::Prompt { .. }) => 1,
            Some(Modal::Confirm { .. }) => 2,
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
                            "Enter destination path  ·  Enter confirm  ·  Esc cancel"
                        }
                        PromptPurpose::Rename { .. } => {
                            "Enter new name  ·  Enter confirm  ·  Esc cancel"
                        }
                        PromptPurpose::Mkdir { .. } => {
                            "Enter directory name  ·  Enter confirm  ·  Esc cancel"
                        }
                        PromptPurpose::NewFile { .. } => {
                            "Enter file name  ·  Enter confirm  ·  Esc cancel"
                        }
                        PromptPurpose::OpenEditor { .. } => {
                            "Enter file path  ·  Enter open  ·  Esc cancel"
                        }
                        PromptPurpose::SetFilter { .. } => {
                            "Enter filter text  ·  Enter apply  ·  Esc cancel"
                        }
                        PromptPurpose::SearchPattern { .. } => {
                            "Enter search pattern  ·  Enter search  ·  Esc cancel"
                        }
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
        } else {
            let (title, message) = match self.modal.as_ref() {
                Some(Modal::Confirm { title, message, .. }) => (title.clone(), message.clone()),
                _ => return,
            };
            let (mrect, yes, no) = modal_confirm_rects(width, height);
            view.cover(mrect, Style::new().fg(p.text).bg(p.popup));
            view.outline(mrect, Line::medium(p.border));
            view.print(
                mrect.x.saturating_add(2),
                mrect.y.saturating_add(1),
                &title,
                Style::new().fg(p.text).bold(),
            );
            for (i, line) in message.lines().take(3).enumerate() {
                view.print(
                    mrect.x.saturating_add(2),
                    mrect.y.saturating_add(2 + i as u16),
                    line,
                    Style::new().fg(p.text),
                );
            }
            view.fill_style(yes, Style::new().fg(p.background).bg(p.primary).bold());
            view.print(
                yes.x + 1,
                yes.y,
                "Yes",
                Style::new().fg(p.background).bg(p.primary).bold(),
            );
            view.fill_style(no, Style::new().fg(p.text).bg(p.secondary));
            view.print(
                no.x + 1,
                no.y,
                "Cancel",
                Style::new().fg(p.text).bg(p.secondary),
            );
            view.print(
                no.right().saturating_add(2),
                no.y,
                "Enter = Yes · Esc = Cancel",
                Style::new().fg(p.muted),
            );
        }
    }
}

fn modal_geometry(width: u16, height: u16) -> (Rect, Rect) {
    let w = width.saturating_sub(8).clamp(24.min(width), 78).min(width);
    let h = 9u16.min(height);
    let x = width.saturating_sub(w) / 2;
    let y = height.saturating_sub(h) / 2;
    let rect = Rect::new(x, y, w, h);
    (rect, rect)
}

fn modal_confirm_rects(width: u16, height: u16) -> (Rect, Rect, Rect) {
    let (base, _) = modal_geometry(width, height);
    let mrect = Rect::new(
        base.x,
        base.y,
        base.w,
        9u16.min(height.saturating_sub(base.y)).max(1),
    );
    let yes = Rect::new(
        mrect.x.saturating_add(3),
        mrect
            .y
            .saturating_add(6)
            .min(mrect.bottom().saturating_sub(1)),
        7.min(mrect.w.saturating_sub(6)),
        1,
    );
    let no = Rect::new(
        yes.right().saturating_add(2),
        yes.y,
        10.min(
            mrect
                .w
                .saturating_sub(yes.right().saturating_sub(mrect.x) + 2),
        ),
        1,
    );
    (mrect, yes, no)
}

fn resolve_path(input: &str, base: Option<&Path>) -> PathBuf {
    let cleaned = input.trim().trim_matches('"');
    let path = PathBuf::from(cleaned);
    if path.is_absolute() {
        path
    } else if let Some(base) = base {
        base.join(path)
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(path)
    }
}

impl App for EngawaApp {
    fn update(&mut self, ctx: &mut Context, event: Event) {
        self.ticks = ctx.ticks;
        if !self.initialized {
            let handle = ctx.repaint_handle();
            self.scheme.set_repaint_handle(handle.clone());
            self.tasks.set_repaint_handle(handle);
            self.initialized = true;
            self.refresh_command_annotations();
        }
        self.process_background(ctx);
        match event {
            Event::Key(key) => self.handle_key(ctx, key),
            Event::Mouse(mouse) => self.handle_mouse(ctx, mouse),
            Event::Paste(text) => self.handle_paste(ctx, text),
            Event::Wake | Event::Tick => {}
            Event::Resize(_, _) => {}
            Event::Blur => {
                if let Some(DragState::PanelDrag { snapshot, .. }) = self.drag.take() {
                    self.workspace.restore_layout(&snapshot);
                } else {
                    self.drag = None;
                }
                ctx.reset_cursor();
            }
            Event::CloseRequested => {
                let dirty = self
                    .workspace
                    .columns
                    .iter()
                    .flat_map(|c| c.panels.iter())
                    .any(|p| matches!(&p.content, PanelContent::Editor(ed) if ed.is_dirty()));
                if dirty {
                    ctx.cancel_close();
                    self.modal = Some(Modal::Confirm {
                        title: "Unsaved changes".into(),
                        message: "There are editors with unsaved changes. Close anyway?".into(),
                        purpose: ConfirmPurpose::CloseApp,
                    });
                }
            }
            Event::Composition(_) | Event::FilesDropped(_) => {}
        }
        self.refresh_command_annotations();
    }

    fn draw(&mut self, view: &mut View<'_>) {
        let theme = self.palette();
        let p = theme.palette;
        let width = view.width();
        let height = view.height();
        let controls_width = view.window_controls_rect().map(|r| r.w).unwrap_or(0);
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
            let msg = if self.status.chars().count() > layout.drag_rect.w as usize {
                format!(
                    "{}…",
                    self.status
                        .chars()
                        .take(layout.drag_rect.w.saturating_sub(1) as usize)
                        .collect::<String>()
                )
            } else {
                self.status.clone()
            };
            reg.print(1.min(reg.width()), 0, &msg, Style::new().fg(p.muted));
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
                let cmd_focused = mode == CommandMode::Edit
                    && self.workspace.focus_command == Some(CommandTarget::Panel(panel_geom.id));
                let panel = &mut self.workspace.columns[col_index].panels[pi];
                let title = panel.title();
                let header_bg = if focused { p.header } else { p.panel_alt };
                view.fill_style(panel_geom.header, Style::new().fg(p.text).bg(header_bg));
                {
                    let mut reg = view.region(panel_geom.title_rect);
                    reg.print(
                        0,
                        0,
                        &title,
                        Style::new()
                            .fg(if focused { p.strong } else { p.text })
                            .bg(header_bg)
                            .bold(),
                    );
                }
                panel.command.render(
                    view,
                    panel_geom.command_bar,
                    &p,
                    header_bg,
                    cmd_focused,
                    self.ticks,
                );
                // Drag square at the top-right corner.
                if !panel_geom.grip.is_empty() {
                    view.print(
                        panel_geom.grip.x,
                        panel_geom.grip.y,
                        "█",
                        Style::new().fg(p.accent).bg(header_bg).bold(),
                    );
                }
                // Panel content.
                match &mut panel.content {
                    PanelContent::Directory(dir) => {
                        dir.buffer.render(
                            view,
                            panel_geom.content,
                            &p,
                            p.panel,
                            focused,
                            self.ticks,
                        );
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
                        if content.h >= 2 {
                            let output_rect =
                                Rect::new(content.x, content.y, content.w, content.h - 1);
                            repl.output
                                .render(view, output_rect, &p, p.panel, false, self.ticks);
                        }
                        let input_y = content.bottom().saturating_sub(1);
                        if content.h >= 1 {
                            let prompt_rect = Rect::new(content.x, input_y, content.w, 1);
                            view.fill_style(prompt_rect, Style::new().fg(p.text).bg(p.input));
                            view.print(
                                content.x,
                                input_y,
                                "> ",
                                Style::new().fg(p.accent).bg(p.input).bold(),
                            );
                            let input_rect = Rect::new(
                                content.x.saturating_add(2),
                                input_y,
                                content.w.saturating_sub(2),
                                1,
                            );
                            repl.input
                                .render(view, input_rect, &p, p.input, focused, self.ticks);
                            if repl.pending > 0 {
                                view.print(
                                    input_rect.right().saturating_sub(2),
                                    input_y,
                                    "…",
                                    Style::new().fg(p.muted).bg(p.input),
                                );
                            }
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
                }
                // Boundary rule at panel top (does not occupy a cell).
                if panel_geom.rect.y > col_geom.body.y {
                    view.hline(
                        panel_geom.rect.x,
                        panel_geom.rect.y,
                        panel_geom.rect.w,
                        Line::thin(p.border_soft),
                    );
                }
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
            let left = format!(
                "{} · {} task(s) active",
                self.status,
                self.tasks.active_count()
            );
            view.print(
                1.min(layout.footer.w),
                layout.footer.y,
                &left,
                Style::new().fg(p.muted).bg(p.status_bar),
            );
            let hint = "Ctrl+E edit/use · Ctrl+S save · Ctrl+W close · Ctrl+Q quit";
            let hint_w = text_width(hint);
            if layout.footer.w > hint_w + 4 {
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

#[cfg(test)]
mod tests {
    use super::*;
    use canvat::Buffer;

    #[test]
    fn initial_workspace_layout_has_two_columns_and_directory_only_on_left() {
        let app = EngawaApp::new();
        assert_eq!(app.workspace.columns.len(), 2);
        assert!(!app.workspace.columns[0].panels.is_empty());
        assert!(matches!(
            app.workspace.columns[0].panels[0].content,
            PanelContent::Directory(_)
        ));
        assert!(app.workspace.columns[1].panels.is_empty());
    }

    #[test]
    fn modal_covers_underlying_column_divider_rules() {
        let mut app = EngawaApp::new();
        app.open_prompt(
            "Test prompt",
            "",
            PromptPurpose::SetFilter { panel: PanelId(1) },
        );
        let layout = app.workspace.layout(100, 30, 0);
        assert_eq!(layout.dividers.len(), 1);
        let boundary = layout.dividers[0].boundary_x;
        let (mrect, _) = modal_geometry(100, 30);
        assert!(boundary > mrect.x && boundary < mrect.right());
        let check_y = mrect.y + 4;
        assert!(check_y > mrect.y && check_y < mrect.bottom());
        let mut screen = Buffer::new(100, 30);
        let mut view = screen.view();
        app.draw(&mut view);
        assert!(
            screen.vertical_rule(boundary, check_y).is_none(),
            "divider rule must not show through the modal"
        );
    }

    #[test]
    fn modal_rects_are_inside_the_frame() {
        for (w, h) in [(80u16, 24u16), (120, 40), (40, 12)] {
            let (rect, _) = modal_geometry(w, h);
            assert!(rect.x + rect.w <= w);
            assert!(rect.y + rect.h <= h);
            let (_, yes, no) = modal_confirm_rects(w, h);
            assert!(yes.right() <= w);
            assert!(no.right() <= w || w < 24, "no rect {no:?} frame {w}x{h}");
        }
    }

    #[test]
    fn command_mode_toggles_between_use_and_edit() {
        let mut mode = CommandMode::Use;
        mode.toggle();
        assert_eq!(mode, CommandMode::Edit);
        mode.toggle();
        assert_eq!(mode, CommandMode::Use);
    }

    #[test]
    fn draw_smoke_does_not_panic_and_shows_command_bars() {
        let mut app = EngawaApp::new();
        app.refresh_command_annotations();
        let mut screen = Buffer::new(100, 30);
        let mut view = screen.view();
        app.draw(&mut view);
        let row0: String = (0..40).map(|x| screen.cell(x, 0).ch).collect();
        assert!(
            row0.contains("col dir edit repl tasks find"),
            "global command bar: {row0:?}"
        );
        let grip_count = app
            .workspace
            .layout(100, 30, 9)
            .columns
            .iter()
            .flat_map(|c| c.panels.iter())
            .count();
        assert!(grip_count >= 1);
        // Window drag rect was registered.
        assert!(!screen.window_drag_rects().is_empty());
    }

    #[test]
    fn default_command_bars_contain_only_defined_short_names() {
        let mut app = EngawaApp::new();
        app.workspace
            .global_command
            .set_text("col dir edit repl tasks find");
        let mut bars: Vec<String> = vec![app.workspace.global_command.text().to_string()];
        for col in &mut app.workspace.columns {
            bars.push(col.command.text().to_string());
            for panel in &mut col.panels {
                bars.push(panel.command.text().to_string());
            }
        }
        // Also check every panel kind default bar text.
        for kind in ["directory", "editor", "repl", "tasks", "search"] {
            let mut buf = LogicalBuffer::editable(true);
            let default = match kind {
                "directory" => "up cp mv rm ren mkdir touch ls",
                "editor" => "save close",
                "repl" => "stop clear close",
                "tasks" => "clear close",
                _ => "find close",
            };
            buf.set_text(default);
            bars.push(buf.text().to_string());
        }
        let mut seen = 0;
        for text in bars {
            for token in analyze_command_bar(&text, &app.defined).tokens {
                assert!(
                    token.executable(),
                    "command `{}` should be defined",
                    token.name
                );
                assert!(
                    token.name.chars().count() <= 7,
                    "command name too long: {}",
                    token.name
                );
                seen += 1;
            }
        }
        assert!(seen >= 10);
    }

    #[test]
    fn command_bar_marks_unknown_tokens_and_hotspots_only_in_use_mode() {
        let mut app = EngawaApp::new();
        let p = app.palette().palette;
        app.workspace.global_command.set_text("ls not-a-command");
        app.mode = CommandMode::Use;
        app.refresh_command_annotations();
        let spans = app.workspace.global_command.spans().to_vec();
        assert_eq!(spans.len(), 2);
        assert_eq!(spans[0].style.fg, p.accent);
        assert_eq!(spans[1].style.fg, p.error);
        assert_eq!(app.workspace.global_command.hotspots().len(), 2);
        // Hotspot click on the known token yields its command name.
        let mut screen = Buffer::new(80, 5);
        let mut view = screen.view();
        {
            let buf = &mut app.workspace.global_command;
            buf.render(&mut view, Rect::new(0, 0, 60, 1), &p, p.input, false, 0);
        }
        assert_eq!(
            app.workspace.global_command.hotspot_at(1, 0),
            Some(HotspotAction::Command { name: "ls".into() })
        );
        // Edit mode removes clickable hotspots but keeps error marks.
        app.mode = CommandMode::Edit;
        app.refresh_command_annotations();
        assert!(app.workspace.global_command.hotspots().is_empty());
        assert_eq!(app.workspace.global_command.spans().len(), 2);
    }

    #[test]
    fn panel_drag_preview_moves_panel_across_columns() {
        let mut app = EngawaApp::new();
        let left_panel = app.workspace.columns[0].panels[0].id;
        let right = app.workspace.columns[1].id;
        let right_panel = app.workspace.add_repl_panel(Some(right));
        let layout = app.workspace.layout(120, 34, 0);
        let snapshot = app.workspace.snapshot_layout();
        // Pointer lands in the right column near its bottom to append.
        let target = layout.column(right).unwrap();
        let px = target.rect.x + 2;
        let py = target.rect.bottom().saturating_sub(2);
        app.preview_panel_drag(
            left_panel,
            app.workspace.columns[0].id,
            0,
            (0, 0),
            &snapshot,
            &layout,
            (px, py),
        );
        assert_eq!(app.workspace.panel_location(left_panel).unwrap().0, 1);
        assert_eq!(app.workspace.columns[0].panels.len(), 0);
        assert!(app.workspace.panel(right_panel).is_some());
    }

    #[test]
    fn transfer_between_two_directory_panels_runs_in_background() {
        let base = std::env::temp_dir().join(format!(
            "engawa-app-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let dir_a = base.join("a");
        let dir_b = base.join("b");
        std::fs::create_dir_all(&dir_a).unwrap();
        std::fs::create_dir_all(&dir_b).unwrap();
        std::fs::write(dir_a.join("source.txt"), b"payload").unwrap();
        let mut app = EngawaApp::new();
        app.workspace = Workspace::new(&dir_a);
        let right = app.workspace.columns[1].id;
        app.workspace
            .add_directory_panel(Some(right), dir_b.clone());
        // Simulate the copy prompt finishing with destination = second panel.
        app.finish_copy_prompt(vec![dir_a.join("source.txt")], dir_b.clone(), false);
        let tasks = app.tasks.snapshot();
        assert_eq!(tasks.len(), 1, "copy task should be created");
        let rec = app
            .tasks
            .wait_for(tasks[0].id, std::time::Duration::from_secs(5))
            .unwrap();
        assert_eq!(rec.status, TaskStatus::Done);
        assert_eq!(std::fs::read(dir_b.join("source.txt")).unwrap(), b"payload");
        // Conflict opens an overwrite confirmation instead of overwriting.
        std::fs::write(dir_a.join("source.txt"), b"newpayload").unwrap();
        app.finish_copy_prompt(vec![dir_a.join("source.txt")], dir_b.clone(), false);
        assert!(matches!(app.modal, Some(Modal::Confirm { .. })));
        assert_eq!(std::fs::read(dir_b.join("source.txt")).unwrap(), b"payload");
        let _ = std::fs::remove_dir_all(base);
    }
}
