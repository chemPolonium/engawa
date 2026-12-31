//! Canvat application shell: event routing, drawing and command dispatch.

use std::cmp::Ordering;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use canvat::{
    App, Color, Context, Event, Key, KeyEvent, Line, MouseButton, MouseEvent, MouseKind,
    PointerShape, Rect, RepaintHandle, Style, Theme, ThemePalette, View, text_width,
};

use crate::buffer::{BufferHotspot, BufferSpan, HotspotAction, LogicalBuffer, TaskHotspot};
use crate::commands::{InvocationContext, analyze_command_bar, is_command_name};
use crate::dispatch::{
    ActionRequest, ActionSource, CommandAvailability, check_context_availability, command_summary,
    metadata_for,
};
use crate::file_view::{FileView, FileViewKind, FileViewOpenTarget};
use crate::fs_ops::{
    SearchHit, SearchOptions, TaskControl, copy_path_with_progress, delete_path_with_progress,
    fingerprint_path, verify_copied_path,
};
use crate::ipc::{IpcEvent, IpcRequest, IpcResponse, IpcValue, PanelInfo};
use crate::keymap::{KeyChord, KeyScope, Keymap};
use crate::layout::{ColumnId, PanelGeometry, PanelId, WorkspaceLayout};
use crate::operation_journal::{
    MAX_OPERATIONS, OperationRecord, UndoAction, parse_operations, serialize_operations,
};
use crate::operation_plan::{
    ConfirmationPolicy, ConflictPolicy, FileOperationPlan, OperationKind, PlanEntryState,
};
use crate::panels::{
    EditorPanel, HelpPanel, SearchMode, apply_batch_rename, build_batch_rename_pairs,
};
use crate::quick_pick::{
    LOCATE_PATH_LIMIT, QuickPickItem, QuickPickKind, QuickPickState, QuickPickValue,
    fuzzy_match_indices, quick_pick_input_rect, quick_pick_list_rect, quick_pick_rect,
    spawn_locate_scan,
};
use crate::scheme::{
    HostPayload, HostReply, HostRequest, SchemeEvent, SchemeRuntime, builtin_names,
};
use crate::tasks::{TaskKind, TaskManager, TaskStatus, TaskUndo};
use crate::terminal::default_shell_command;
use crate::workspace::{CommandTarget, PanelContent, Workspace, WorkspaceSnapshot};

/// 1-based line, 1-based character column, and optional matched span length.
type OpenLocation = (u64, u64, Option<usize>);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DragGesture {
    Left,
    Right,
    Both,
    Middle,
}

impl DragGesture {
    #[cfg(test)]
    fn verb(self) -> &'static str {
        match self {
            DragGesture::Left => "move",
            DragGesture::Right => "copy",
            DragGesture::Both => "link",
            DragGesture::Middle => "open",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FileDropHover {
    Panel(PanelId),
    Column(ColumnId),
    Global,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum FileDropTarget {
    Transfer { panel: PanelId, path: PathBuf },
    AddToFileSet { panel: PanelId },
    OpenPanel { panel: PanelId },
    OpenColumn { column: ColumnId },
    OpenActiveColumn,
}

impl FileDropTarget {
    fn hover(&self) -> FileDropHover {
        match self {
            FileDropTarget::Transfer { panel, .. }
            | FileDropTarget::AddToFileSet { panel }
            | FileDropTarget::OpenPanel { panel } => FileDropHover::Panel(*panel),
            FileDropTarget::OpenColumn { column } => FileDropHover::Column(*column),
            FileDropTarget::OpenActiveColumn => FileDropHover::Global,
        }
    }
}

/// Abstraction over Canvat's window [`Context`] and the headless context so
/// the complete event pipeline can be driven without a window.
pub trait AppContext {
    fn ticks(&self) -> u64;
    fn width(&self) -> u16;
    fn height(&self) -> u16;
    fn controls_width(&self) -> u16;
    fn set_state_value(&mut self, key: &str, value: String) -> Option<String>;
    fn state_value(&self, key: &str) -> Option<String>;
    fn set_clipboard(&mut self, text: String);
    fn reset_cursor(&mut self);
    fn set_cursor(&mut self, shape: PointerShape);
    fn quit(&mut self);
    fn cancel_close(&mut self);
    fn repaint_handle(&self) -> RepaintHandle;
}

impl AppContext for Context {
    fn ticks(&self) -> u64 {
        self.ticks
    }

    fn width(&self) -> u16 {
        self.width
    }

    fn height(&self) -> u16 {
        self.height
    }

    fn controls_width(&self) -> u16 {
        self.window_controls_width()
    }

    fn set_state_value(&mut self, key: &str, value: String) -> Option<String> {
        Context::set_state_value(self, key, value)
    }

    fn state_value(&self, key: &str) -> Option<String> {
        Context::state_value(self, key).map(str::to_owned)
    }

    fn set_clipboard(&mut self, text: String) {
        Context::set_clipboard(self, text);
    }

    fn reset_cursor(&mut self) {
        Context::reset_cursor(self);
    }

    fn set_cursor(&mut self, shape: PointerShape) {
        Context::set_cursor(self, shape);
    }

    fn quit(&mut self) {
        Context::quit(self);
    }

    fn cancel_close(&mut self) {
        Context::cancel_close(self);
    }

    fn repaint_handle(&self) -> RepaintHandle {
        Context::repaint_handle(self)
    }
}

const MOUSE_LEFT: u8 = 1;
const MOUSE_RIGHT: u8 = 2;
const MOUSE_MIDDLE: u8 = 4;

#[derive(Clone)]
struct FileClipboard {
    paths: Vec<PathBuf>,
    cut: bool,
}

#[derive(Clone)]
struct PendingFileDrag {
    panel: PanelId,
    start: (u16, u16),
    sources: Vec<PathBuf>,
    gesture: DragGesture,
}

#[derive(Clone)]
struct FileDragState {
    source_panel: PanelId,
    sources: Vec<PathBuf>,
    hover_drop: Option<FileDropHover>,
    gesture: DragGesture,
}

struct InlineRename {
    panel: PanelId,
    path: PathBuf,
    input: LogicalBuffer,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ScrollTarget {
    Directory,
    DirectoryEdit,
    Editor,
    ReplOutput,
    Tasks,
    Search,
    FileSet,
    Help,
    Output,
    Preview,
    Properties,
    Compare,
    OperationPlan,
    Places,
}

#[derive(Clone, Copy, Debug)]
struct ScrollDragState {
    panel: PanelId,
    target: ScrollTarget,
    grab: f32,
    start_row: usize,
}

#[derive(Clone, Debug)]
struct ReplCompletion {
    panel: PanelId,
    replace_start: usize,
    replace_end: usize,
    prefix: String,
    items: Vec<String>,
    selected: usize,
    explicit: bool,
}

struct CommandCompletion {
    target: CommandTarget,
    replace_start: usize,
    replace_end: usize,
    prefix: String,
    items: Vec<String>,
    selected: usize,
    explicit: bool,
}

enum ModalKeyAction {
    None,
    Cancel,
    SubmitPrompt,
    SubmitConfirm,
    SubmitConfirmSkip,
    SubmitConfirmOverwriteAll,
    SubmitConfirmSkipAll,
    SubmitQuickPick,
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
        allow_skip: bool,
    },
    QuickPick(Box<QuickPickState>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FileSetOp {
    Union,
    Intersect,
    Exclude,
}

#[derive(Clone)]
enum PromptPurpose {
    CopyTo {
        sources: Vec<PathBuf>,
        move_op: bool,
        base_dir: PathBuf,
        scope_label: String,
    },
    Rename {
        path: PathBuf,
    },
    RenamePlanTarget {
        panel: PanelId,
        index: usize,
    },
    Mkdir {
        column: ColumnId,
        dir: PathBuf,
    },
    NewFile {
        column: ColumnId,
        dir: PathBuf,
    },
    SaveEditorAs {
        panel: PanelId,
        base_dir: PathBuf,
    },
    SetFilter {
        panel: PanelId,
    },
    NavigatePath {
        panel: PanelId,
    },
    SearchPattern {
        panel: PanelId,
    },
    ContentSearchPattern {
        panel: PanelId,
    },
    SearchFilter {
        panel: PanelId,
    },
    HelpFilter {
        panel: PanelId,
    },
    EditorFind {
        panel: PanelId,
    },
    BatchRename {
        paths: Vec<PathBuf>,
    },
    AddToFileSet {
        panel: PanelId,
        base_dir: PathBuf,
    },
    ExportFileSet {
        panel: PanelId,
        base_dir: PathBuf,
    },
    RunCommand {
        column: ColumnId,
        cwd: PathBuf,
    },
    SelectPattern {
        panel: PanelId,
        regex: bool,
    },
    FileSetCombine {
        panel: PanelId,
        op: FileSetOp,
        base_dir: PathBuf,
    },
}

#[derive(Clone)]
enum ConfirmPurpose {
    Operation {
        plan: FileOperationPlan,
    },
    ResolveConflict {
        plan: FileOperationPlan,
        conflicts: Vec<usize>,
        current: usize,
    },
    ClosePanel {
        panel: PanelId,
    },
    CloseColumn {
        column: ColumnId,
    },
    BatchRename {
        pairs: Vec<(PathBuf, PathBuf)>,
        panel: Option<PanelId>,
    },
    CloseApp,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FileScopeSource {
    Directory,
    FileSet,
    Search,
}

impl FileScopeSource {
    fn panel_name(self) -> &'static str {
        match self {
            FileScopeSource::Directory => "Directory",
            FileScopeSource::FileSet => "File Set",
            FileScopeSource::Search => "Search",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FileScopeKind {
    Selection,
    Cursor,
    WholeFileSet,
}

#[derive(Clone, Debug)]
struct FileScope {
    panel: PanelId,
    source: FileScopeSource,
    kind: FileScopeKind,
    paths: Vec<PathBuf>,
    hidden_selected: Vec<PathBuf>,
}

impl FileScope {
    fn describe(&self) -> String {
        let base = match self.kind {
            FileScopeKind::Selection => format!(
                "{} selected item(s) in {}",
                self.paths.len(),
                self.source.panel_name()
            ),
            FileScopeKind::Cursor => {
                format!("1 cursor item in {}", self.source.panel_name())
            }
            FileScopeKind::WholeFileSet => {
                format!("entire File Set ({} file(s))", self.paths.len())
            }
        };
        if self.hidden_selected.is_empty() {
            base
        } else {
            format!(
                "{base} · {} selected item(s) are hidden by the current filter (ignored)",
                self.hidden_selected.len()
            )
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DragTone {
    Focus,
    Info,
    Success,
    Warning,
    Danger,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DragAnchor {
    Panel(PanelId),
    Column(ColumnId),
    Global,
    Footer,
}

#[derive(Clone, Debug)]
struct DragFeedback {
    message: String,
    anchor: DragAnchor,
    tone: DragTone,
}

enum DragState {
    ColumnResize {
        index: usize,
        direction: i32,
        start_x: u16,
        start_weights: Vec<f32>,
        workspace_width: u16,
    },
    ColumnMove {
        column: ColumnId,
        start_order: Vec<ColumnId>,
        start_geometry: WorkspaceLayout,
    },
    ColumnBalance,
    PanelDrag {
        panel: PanelId,
        source_column: ColumnId,
        source_index: usize,
        start_x: u16,
        start_y: u16,
        snapshot: WorkspaceSnapshot,
        start_geometry: WorkspaceLayout,
    },
    PanelSwap {
        panel: PanelId,
        column: ColumnId,
        snapshot: WorkspaceSnapshot,
        start_geometry: WorkspaceLayout,
    },
    PanelBalance {
        column: ColumnId,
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
    drag_feedback: Option<DragFeedback>,
    hovered_panel: Option<PanelId>,
    hover_hint: Option<String>,
    mouse_buttons: u8,
    ticks: u64,
    initialized: bool,
    last_task_status: HashMap<u64, TaskStatus>,
    file_clipboard: Option<FileClipboard>,
    pending_clipboard: Option<String>,
    pending_file_drag: Option<PendingFileDrag>,
    file_drag: Option<FileDragState>,
    scroll_drag: Option<ScrollDragState>,
    inline_rename: Option<InlineRename>,
    ipc_events: Vec<IpcEvent>,
    last_saved_layout: Option<String>,
    quit_requested: bool,
    repl_env: Vec<String>,
    repl_completion: Option<ReplCompletion>,
    command_completion: Option<CommandCompletion>,
    repaint: Option<RepaintHandle>,
    state_path: Option<PathBuf>,
    pending_autosave: bool,
    last_autosave: Option<std::time::Instant>,
    last_watch_poll: Option<std::time::Instant>,
    operations: Vec<OperationRecord>,
    last_saved_operations: Option<String>,
    keymap: Keymap,
    last_action: Option<ActionRequest>,
    last_snapshot_width: u16,
    last_snapshot_height: u16,
}

impl Default for EngawaApp {
    fn default() -> Self {
        Self::new()
    }
}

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

    fn flush_autosave(&mut self, force: bool) {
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

    fn palette(&self) -> Theme {
        Theme::orange()
    }

    fn drag_gesture(&self) -> DragGesture {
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

    fn mouse_left_right(&self) -> (bool, bool) {
        (
            self.mouse_buttons & MOUSE_LEFT != 0,
            self.mouse_buttons & MOUSE_RIGHT != 0,
        )
    }

    fn drag_buttons_released(&self) -> bool {
        self.mouse_buttons & (MOUSE_LEFT | MOUSE_RIGHT | MOUSE_MIDDLE) == 0
    }

    fn set_status(&mut self, message: impl Into<String>) {
        self.status = message.into();
    }

    fn set_error(&mut self, message: impl Into<String>) {
        self.status = format!("Error: {}", message.into());
    }

    fn record_operation(&mut self, description: String, undo: Option<UndoAction>) {
        self.operations.push(OperationRecord {
            description,
            undo,
            undone: false,
        });
        if self.operations.len() > MAX_OPERATIONS {
            self.operations.remove(0);
        }
    }

    fn persist_operation_journal(&mut self, ctx: &mut dyn AppContext) {
        let data = serialize_operations(&self.operations);
        if self.last_saved_operations.as_deref() != Some(data.as_str()) {
            ctx.set_state_value("operations", crate::workspace::hex_encode(&data));
            self.last_saved_operations = Some(data);
            self.pending_autosave = true;
            self.flush_autosave(false);
        }
    }

    fn open_operation_log(&mut self) {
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

    fn undo_last_operation(&mut self) -> Result<(), String> {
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

    fn undo_move_path(&self, from: &Path, to: &Path) -> Result<(), String> {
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

    fn layout(&self, ctx: &dyn AppContext) -> WorkspaceLayout {
        self.workspace
            .layout(ctx.width(), ctx.height(), ctx.controls_width())
    }

    fn refresh_command_annotations(&mut self) {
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

    fn focus_command_bar(&mut self, target: CommandTarget) {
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

    fn focus_panel(&mut self, id: PanelId, layout: &WorkspaceLayout) {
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

    fn flush_pending_clipboards(&mut self, ctx: &mut dyn AppContext) {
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

    fn process_background(&mut self, ctx: &mut dyn AppContext) {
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

    fn fileset_context_panel(&self, context: &InvocationContext) -> Result<PanelId, String> {
        if let Some(pid) = Self::context_panel_id(context) {
            return match self.workspace.panel(pid) {
                Some(crate::workspace::Panel {
                    content: PanelContent::FileSet(_),
                    ..
                }) => Ok(pid),
                Some(_) => Err("command requires a file set panel context".into()),
                None => Err("context panel no longer exists".into()),
            };
        }
        if matches!(context, InvocationContext::Global)
            && let Some(pid) = self.workspace.focus_panel
            && matches!(
                self.workspace.panel(pid),
                Some(crate::workspace::Panel {
                    content: PanelContent::FileSet(_),
                    ..
                })
            )
        {
            return Ok(pid);
        }
        Err("command requires a file set panel context".into())
    }

    fn fileset_panel_for_action(&self, context: &InvocationContext) -> Option<PanelId> {
        if let Some(pid) = Self::context_panel_id(context) {
            return self
                .workspace
                .panel(pid)
                .is_some_and(|panel| matches!(panel.content, PanelContent::FileSet(_)))
                .then_some(pid);
        }
        if matches!(context, InvocationContext::Global) {
            return self.workspace.focus_panel.filter(|pid| {
                self.workspace
                    .panel(*pid)
                    .is_some_and(|panel| matches!(panel.content, PanelContent::FileSet(_)))
            });
        }
        None
    }

    fn panel_is_file_view(&self, pid: PanelId) -> bool {
        self.workspace
            .panel(pid)
            .is_some_and(|panel| panel.content.is_file_view())
    }

    fn file_scope_panel_for_context(&self, context: &InvocationContext) -> Result<PanelId, String> {
        if let Some(pid) = Self::context_panel_id(context) {
            let Some(panel) = self.workspace.panel(pid) else {
                return Err("context panel no longer exists".into());
            };
            return if panel.content.is_file_view() {
                Ok(pid)
            } else {
                Err("command requires a directory, file set, or search panel".into())
            };
        }
        if matches!(context, InvocationContext::Global) {
            if let Some(pid) = self.workspace.focus_panel
                && self.panel_is_file_view(pid)
            {
                return Ok(pid);
            }
            if let Some(panel) = self
                .workspace
                .columns
                .iter()
                .flat_map(|column| column.panels.iter())
                .find(|panel| matches!(panel.content, PanelContent::Directory(_)))
            {
                return Ok(panel.id);
            }
        }
        Err("command requires a directory, file set, or search panel".into())
    }

    /// Resolve the unified file-operation scope for one panel:
    /// explicit selection first, otherwise the cursor item. Never silently
    /// falls back to every File Set path or every visible search result.
    fn resolve_file_scope_for_panel(&self, pid: PanelId) -> Result<FileScope, String> {
        let Some(panel) = self.workspace.panel(pid) else {
            return Err("panel no longer exists".into());
        };
        let Some(view) = panel.content.file_view() else {
            return Err("command requires a directory, file set, or search panel".into());
        };
        let source = match view.kind() {
            FileViewKind::Directory => FileScopeSource::Directory,
            FileViewKind::Search => FileScopeSource::Search,
            FileViewKind::FileSet => FileScopeSource::FileSet,
        };
        let selection = view.selection();
        if selection.explicit && selection.paths.is_empty() && view.kind() == FileViewKind::Search {
            return Err(format!(
                "{} selected item(s) are hidden by the current filter; clear the filter to operate on them",
                selection.hidden_selected.len()
            ));
        }
        let paths = if selection.paths.is_empty() {
            view.cursor_path().into_iter().collect()
        } else {
            selection.paths
        };
        if paths.is_empty() {
            return Err(match source {
                FileScopeSource::Directory => "directory has no entries",
                FileScopeSource::FileSet => "file set is empty",
                FileScopeSource::Search => "no search result selected",
            }
            .into());
        }
        Ok(FileScope {
            panel: pid,
            source,
            kind: if selection.explicit {
                FileScopeKind::Selection
            } else {
                FileScopeKind::Cursor
            },
            paths,
            hidden_selected: selection.hidden_selected,
        })
    }

    fn resolve_file_scope(&self, context: &InvocationContext) -> Result<FileScope, String> {
        let pid = self.file_scope_panel_for_context(context)?;
        self.resolve_file_scope_for_panel(pid)
    }

    fn whole_fileset_scope(&self, pid: PanelId) -> FileScope {
        FileScope {
            panel: pid,
            source: FileScopeSource::FileSet,
            kind: FileScopeKind::WholeFileSet,
            paths: self.fileset_paths(pid),
            hidden_selected: Vec::new(),
        }
    }

    fn scope_base_dir(&self, scope: &FileScope) -> PathBuf {
        match scope.source {
            FileScopeSource::Directory => self
                .workspace
                .panel(scope.panel)
                .and_then(|panel| match &panel.content {
                    PanelContent::Directory(dir) => Some(dir.path.clone()),
                    _ => None,
                })
                .unwrap_or_else(|| PathBuf::from(".")),
            FileScopeSource::FileSet => scope
                .paths
                .first()
                .and_then(|path| path.parent().map(Path::to_path_buf))
                .unwrap_or_else(|| PathBuf::from(".")),
            FileScopeSource::Search => self
                .workspace
                .panel(scope.panel)
                .and_then(|panel| match &panel.content {
                    PanelContent::Search(search) => Some(search.root.clone()),
                    _ => None,
                })
                .unwrap_or_else(|| PathBuf::from(".")),
        }
    }

    fn fileset_paths(&self, pid: PanelId) -> Vec<PathBuf> {
        self.workspace
            .panel(pid)
            .and_then(|panel| match &panel.content {
                PanelContent::FileSet(file_set) => Some(file_set.paths.clone()),
                _ => None,
            })
            .unwrap_or_default()
    }

    fn add_paths_to_file_set(
        &mut self,
        pid: PanelId,
        paths: Vec<PathBuf>,
    ) -> Result<usize, String> {
        let Some(panel) = self.workspace.panel_mut(pid) else {
            return Err("file set panel no longer exists".into());
        };
        let PanelContent::FileSet(file_set) = &mut panel.content else {
            return Err("not a file set panel".into());
        };
        Ok(file_set.add_paths(paths))
    }

    fn create_file_set_from_paths(
        &mut self,
        context: &InvocationContext,
        paths: Vec<PathBuf>,
    ) -> PanelId {
        let target = self.target_column_for_context(context);
        let id = self.workspace.add_file_set_panel(target, paths);
        self.workspace.focus_panel = Some(id);
        self.workspace.focus_command = None;
        self.repl_completion = None;
        id
    }

    fn fileset_base_dir(&self, pid: PanelId) -> PathBuf {
        self.fileset_paths(pid)
            .into_iter()
            .next()
            .and_then(|path| path.parent().map(Path::to_path_buf))
            .or_else(|| {
                self.workspace
                    .panel_column(pid)
                    .and_then(|column| self.workspace.column(column))
                    .and_then(|column| {
                        column.panels.iter().find_map(|panel| match &panel.content {
                            PanelContent::Directory(dir) => Some(dir.path.clone()),
                            _ => None,
                        })
                    })
            })
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_else(|| PathBuf::from("."))
    }

    fn open_add_fileset_prompt(&mut self, pid: PanelId) -> Result<(), String> {
        let base_dir = self.fileset_base_dir(pid);
        self.open_prompt(
            "Add path(s) or .fset file (; separated):",
            "",
            PromptPurpose::AddToFileSet {
                panel: pid,
                base_dir,
            },
        );
        Ok(())
    }

    fn open_export_fileset_prompt(&mut self, pid: PanelId) -> Result<(), String> {
        let base_dir = self.fileset_base_dir(pid);
        let scope = self.whole_fileset_scope(pid);
        self.open_prompt(
            &format!("Export {} to:", scope.describe()),
            "files.fset",
            PromptPurpose::ExportFileSet {
                panel: pid,
                base_dir,
            },
        );
        Ok(())
    }

    fn open_batch_rename_prompt(&mut self, scope: &FileScope) {
        let title = format!(
            "Batch rename {} — {{n}} index, {{name}}, {{ext}}, {{old}}:",
            scope.describe()
        );
        self.open_prompt(
            &title,
            "{name}_{n}{ext}",
            PromptPurpose::BatchRename {
                paths: scope.paths.clone(),
            },
        );
    }

    fn open_rename_prompt_for_scope(&mut self, scope: &FileScope) {
        if scope.paths.len() > 1 {
            self.open_batch_rename_prompt(scope);
            return;
        }
        let Some(path) = scope.paths.first().cloned() else {
            return;
        };
        let initial = path
            .file_name()
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_default();
        self.open_prompt(
            &format!("Rename {}:", scope.describe()),
            &initial,
            PromptPurpose::Rename { path },
        );
    }

    fn paths_for_selection_context(
        &self,
        context: &InvocationContext,
    ) -> Result<Vec<PathBuf>, String> {
        let pid = Self::context_panel_id(context)
            .or(self.workspace.focus_panel)
            .ok_or_else(|| "no active panel".to_string())?;
        self.resolve_file_scope_for_panel(pid)
            .map(|scope| scope.paths)
            .map_err(|_| "selected paths require a directory, file set, or search panel".into())
    }

    fn selection_panel_id(&self, context: &InvocationContext) -> Result<PanelId, String> {
        let pid = Self::context_panel_id(context)
            .or(if matches!(context, InvocationContext::Global) {
                self.workspace.focus_panel
            } else {
                None
            })
            .ok_or_else(|| "no active directory, file set, or search panel".to_string())?;
        let Some(panel) = self.workspace.panel(pid) else {
            return Err("panel no longer exists".into());
        };
        if panel.content.is_file_view() {
            Ok(pid)
        } else {
            Err("selection requires a directory, file set, or search panel".into())
        }
    }

    fn file_view_mut_for_selection(
        &mut self,
        context: &InvocationContext,
    ) -> Result<&mut dyn FileView, String> {
        let pid = self.selection_panel_id(context)?;
        self.workspace
            .panel_mut(pid)
            .and_then(|panel| panel.content.file_view_mut())
            .ok_or_else(|| "selection requires a directory, file set, or search panel".into())
    }

    fn apply_selection_all(&mut self, context: &InvocationContext) -> Result<usize, String> {
        Ok(self.file_view_mut_for_selection(context)?.select_all())
    }

    fn apply_selection_invert(&mut self, context: &InvocationContext) -> Result<usize, String> {
        Ok(self
            .file_view_mut_for_selection(context)?
            .invert_selection())
    }

    fn apply_select_pattern(
        &mut self,
        panel: PanelId,
        pattern: &str,
        regex: bool,
    ) -> Result<usize, String> {
        let Some(view) = self
            .workspace
            .panel_mut(panel)
            .and_then(|panel| panel.content.file_view_mut())
        else {
            return Err("panel no longer exists".into());
        };
        view.select_matching(pattern, regex)
    }

    fn find_other_fileset_paths(&self, current: PanelId) -> Option<Vec<PathBuf>> {
        let mut empty_fallback = None;
        for column in &self.workspace.columns {
            for panel in &column.panels {
                if panel.id == current {
                    continue;
                }
                if let PanelContent::FileSet(file_set) = &panel.content {
                    if !file_set.paths.is_empty() {
                        return Some(file_set.paths.clone());
                    }
                    if empty_fallback.is_none() {
                        empty_fallback = Some(Vec::new());
                    }
                }
            }
        }
        empty_fallback
    }

    fn apply_fileset_op(
        &mut self,
        panel: PanelId,
        op: FileSetOp,
        other: &[PathBuf],
    ) -> Result<String, String> {
        let Some(panel) = self.workspace.panel_mut(panel) else {
            return Err("file set panel no longer exists".into());
        };
        let PanelContent::FileSet(file_set) = &mut panel.content else {
            return Err("command requires a file set panel".into());
        };
        let before = file_set.len();
        let message = match op {
            FileSetOp::Union => {
                let added = file_set.union_paths(other);
                format!(
                    "Union entire File Set ({before} -> {} file(s)): added {added} path(s)",
                    file_set.len()
                )
            }
            FileSetOp::Intersect => {
                file_set.intersect_paths(other);
                format!(
                    "Intersect entire File Set ({before} file(s)): kept {}",
                    file_set.len()
                )
            }
            FileSetOp::Exclude => {
                let removed = file_set.exclude_paths(other);
                format!(
                    "Exclude from entire File Set ({before} file(s)): removed {removed}, {} left",
                    file_set.len()
                )
            }
        };
        Ok(message)
    }

    fn start_fileset_op(
        &mut self,
        context: &InvocationContext,
        op: FileSetOp,
    ) -> Result<(), String> {
        let pid = self.fileset_context_panel(context)?;
        if let Some(other) = self.find_other_fileset_paths(pid) {
            let message = self.apply_fileset_op(pid, op, &other)?;
            self.set_status(message);
            return Ok(());
        }
        let base_dir = self.fileset_base_dir(pid);
        let scope_label = self.whole_fileset_scope(pid).describe();
        let title = match op {
            FileSetOp::Union => {
                format!("Union {scope_label} with path(s) or .fset file:")
            }
            FileSetOp::Intersect => {
                format!("Intersect {scope_label} with path(s) or .fset file:")
            }
            FileSetOp::Exclude => format!("Exclude path(s) or .fset file from {scope_label}:"),
        };
        self.open_prompt(
            &title,
            "",
            PromptPurpose::FileSetCombine {
                panel: pid,
                op,
                base_dir,
            },
        );
        Ok(())
    }

    fn load_fileset_operand_paths(
        &self,
        value: &str,
        base_dir: &Path,
    ) -> Result<Vec<PathBuf>, String> {
        let entries: Vec<&str> = value
            .split(';')
            .map(str::trim)
            .filter(|entry| !entry.is_empty())
            .collect();
        if entries.is_empty() {
            return Err("no paths given".into());
        }
        let mut paths = Vec::new();
        for entry in entries {
            let candidate = resolve_path(entry, Some(base_dir));
            let is_fset = candidate
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("fset"));
            if is_fset && candidate.is_file() {
                let content = std::fs::read_to_string(&candidate)
                    .map_err(|err| format!("read {}: {err}", candidate.display()))?;
                let list_base = candidate.parent().unwrap_or(base_dir);
                for line in content.lines() {
                    let line = line.trim();
                    if line.is_empty() || line.starts_with('#') {
                        continue;
                    }
                    paths.push(resolve_path(line, Some(list_base)));
                }
            } else {
                paths.push(candidate);
            }
        }
        Ok(paths)
    }

    fn tasks_context_panel(&self, context: &InvocationContext) -> Result<PanelId, String> {
        if let Some(pid) = Self::context_panel_id(context) {
            return match self.workspace.panel(pid) {
                Some(crate::workspace::Panel {
                    content: PanelContent::Tasks(_),
                    ..
                }) => Ok(pid),
                Some(_) => Err("command requires a tasks panel context".into()),
                None => Err("context panel no longer exists".into()),
            };
        }
        if matches!(context, InvocationContext::Global)
            && let Some(pid) = self.workspace.focus_panel
            && matches!(
                self.workspace.panel(pid),
                Some(crate::workspace::Panel {
                    content: PanelContent::Tasks(_),
                    ..
                })
            )
        {
            return Ok(pid);
        }
        Err("command requires a tasks panel context".into())
    }

    fn find_in_editor(&mut self, panel: PanelId, needle: &str) -> Result<usize, String> {
        let Some(panel_ref) = self.workspace.panel_mut(panel) else {
            return Err("editor panel no longer exists".into());
        };
        let PanelContent::Editor(editor) = &mut panel_ref.content else {
            return Err("find requires an editor panel".into());
        };
        let text = editor.buffer.text().to_string();
        let hay: Vec<char> = text
            .chars()
            .map(|ch| ch.to_lowercase().next().unwrap_or(ch))
            .collect();
        let needle_chars: Vec<char> = needle
            .chars()
            .map(|ch| ch.to_lowercase().next().unwrap_or(ch))
            .collect();
        if needle_chars.is_empty() {
            return Err("search text cannot be empty".into());
        }
        if needle_chars.len() > hay.len() {
            return Err(format!("not found: {needle}"));
        }
        let cursor = editor.buffer.cursor().min(hay.len());
        let find_from = |start: usize| -> Option<usize> {
            let last = hay.len().saturating_sub(needle_chars.len());
            (start..=last).find(|&index| hay[index..index + needle_chars.len()] == needle_chars[..])
        };
        let position = find_from(cursor).or_else(|| if cursor > 0 { find_from(0) } else { None });
        let Some(position) = position else {
            return Err(format!("not found: {needle}"));
        };
        editor
            .buffer
            .reveal_range(position, position + needle_chars.len());
        let line = text.chars().take(position).filter(|ch| *ch == '\n').count() + 1;
        Ok(line)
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

    fn editor_base_dir(&self, pid: PanelId) -> PathBuf {
        if let Some(column_id) = self.workspace.panel_column(pid)
            && let Some(column) = self.workspace.column(column_id)
        {
            for panel in &column.panels {
                if let PanelContent::Directory(dir) = &panel.content {
                    return dir.path.clone();
                }
            }
        }
        self.workspace
            .first_directory_path()
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_else(|| PathBuf::from("."))
    }

    fn save_editor_panel(&mut self, pid: PanelId) -> Result<(), String> {
        let result = if let Some(panel) = self.workspace.panel_mut(pid)
            && let PanelContent::Editor(ed) = &mut panel.content
        {
            if ed.path.is_some() {
                let label = ed
                    .path
                    .as_ref()
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|| ed.file_name());
                ed.save().map(|_| Some(label))
            } else {
                Ok(None)
            }
        } else {
            Err("not an editor panel".into())
        };
        match result {
            Ok(Some(label)) => {
                self.set_status(format!("Saved {label}"));
                Ok(())
            }
            Ok(None) => {
                let base_dir = self.editor_base_dir(pid);
                self.open_prompt(
                    "Save untitled buffer as:",
                    "untitled.txt",
                    PromptPurpose::SaveEditorAs {
                        panel: pid,
                        base_dir,
                    },
                );
                Ok(())
            }
            Err(err) => {
                self.set_error(err.clone());
                Err(err)
            }
        }
    }

    fn open_terminal_panel(
        &mut self,
        command: String,
        title: Option<String>,
        cwd: Option<String>,
        context: &InvocationContext,
    ) -> Result<(), String> {
        let command = command.trim().to_string();
        if command.is_empty() {
            return Err("terminal command is empty".into());
        }
        let target = self
            .target_column_for_context(context)
            .ok_or_else(|| "no target column".to_string())?;
        let cwd = if let Some(cwd) = cwd {
            let path = PathBuf::from(cwd);
            if !path.is_dir() {
                return Err(format!(
                    "terminal cwd is not a directory: {}",
                    path.display()
                ));
            }
            path
        } else {
            match context {
                InvocationContext::Panel {
                    path: Some(path), ..
                } => {
                    let path = PathBuf::from(path);
                    if path.is_dir() {
                        path
                    } else {
                        path.parent().map(Path::to_path_buf).unwrap_or_else(|| {
                            std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
                        })
                    }
                }
                _ => std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
            }
        };
        let id = self
            .workspace
            .add_terminal_panel_titled(
                Some(target),
                Some(command.clone()),
                title.clone(),
                Some(cwd),
                self.repaint.clone(),
            )
            .map_err(|err| format!("open terminal: {err}"))?;
        self.workspace.focus_panel = Some(id);
        self.workspace.active_column = Some(target);
        self.workspace.focus_command = None;
        self.repl_completion = None;
        self.set_status(format!("Opened terminal ({command})"));
        Ok(())
    }

    fn action_requires_closed_wdired(name: &str) -> bool {
        matches!(
            name,
            "ls" | "up"
                | "open"
                | "cp"
                | "mv"
                | "rm"
                | "ren"
                | "bren"
                | "mkdir"
                | "touch"
                | "hidden"
                | "sort"
                | "dirfirst"
                | "view"
                | "filter"
                | "all"
                | "invert"
                | "select"
                | "select-regex"
                | "collect"
                | "union"
                | "intersect"
                | "exclude"
                | "clear"
                | "paste"
        )
    }

    #[cfg(test)]
    fn execute_action(&mut self, name: &str, context: &InvocationContext) -> Result<(), String> {
        self.dispatch_action(ActionRequest::new(
            name.to_string(),
            context.clone(),
            ActionSource::Internal,
        ))
    }

    /// Unified action entry point used by command bars, shortcuts, mouse,
    /// Scheme, IPC and headless automation.
    fn dispatch_action(&mut self, request: ActionRequest) -> Result<(), String> {
        self.last_action = Some(request.clone());
        if Self::action_requires_closed_wdired(&request.name)
            && let Some(pid) = Self::context_panel_id(&request.context)
            && self
                .workspace
                .panel(pid)
                .is_some_and(|panel| match &panel.content {
                    PanelContent::Directory(dir) => dir.is_editing(),
                    _ => false,
                })
        {
            return Err("commit or cancel WDired edit first".into());
        }
        self.execute_action_inner(&request.name, &request.context)
    }

    fn command_availability(&self, name: &str, context: &InvocationContext) -> CommandAvailability {
        if !is_command_name(name) {
            return CommandAvailability::Unavailable(format!("invalid command name: {name}"));
        }
        if !self.defined.contains(name) {
            return CommandAvailability::Unavailable(format!("undefined command: {name}"));
        }
        let static_availability = check_context_availability(name, context);
        if !static_availability.is_available() {
            return static_availability;
        }
        if Self::action_requires_closed_wdired(name)
            && let Some(pid) = Self::context_panel_id(context)
            && self
                .workspace
                .panel(pid)
                .is_some_and(|panel| match &panel.content {
                    PanelContent::Directory(dir) => dir.is_editing(),
                    _ => false,
                })
        {
            return CommandAvailability::Unavailable("commit or cancel WDired edit first".into());
        }
        match name {
            "cmp" => match self.resolve_file_scope(context) {
                Ok(scope) if scope.paths.len() == 2 => CommandAvailability::Available,
                Ok(scope) => CommandAvailability::Unavailable(format!(
                    "requires exactly 2 selected items ({})",
                    scope.describe()
                )),
                Err(err) => CommandAvailability::Unavailable(err),
            },
            "next" | "prev" | "mode" | "diff" | "left" | "right" | "sync" => {
                match self.compare_panel_for_action(context) {
                    Ok(pid) => {
                        if matches!(name, "next" | "prev")
                            && let Some(panel) = self.workspace.panel(pid)
                            && let PanelContent::Compare(compare) = &panel.content
                            && !compare.loading
                            && compare.entries.iter().all(|entry| entry.status.equal())
                        {
                            CommandAvailability::Unavailable("no differences".into())
                        } else {
                            CommandAvailability::Available
                        }
                    }
                    Err(err) => CommandAvailability::Unavailable(err),
                }
            }
            "paste" => {
                if self.file_clipboard.is_none() {
                    CommandAvailability::Unavailable("file clipboard is empty".into())
                } else {
                    CommandAvailability::Available
                }
            }
            "rm" | "cp" | "mv" | "ren" | "bren" | "hash" | "sysopen" | "reveal" | "copypath"
            | "open" => match self.resolve_file_scope(context) {
                Ok(scope) if name == "reveal" && scope.paths.len() != 1 => {
                    CommandAvailability::Unavailable(format!(
                        "requires exactly 1 item ({})",
                        scope.describe()
                    ))
                }
                Ok(_) => CommandAvailability::Available,
                Err(err) => CommandAvailability::Unavailable(err),
            },
            _ => CommandAvailability::Available,
        }
    }

    fn command_hint(&self, name: &str, context: &InvocationContext) -> String {
        let summary = command_summary(name).unwrap_or_else(|| {
            if self.defined.contains(name) {
                "user-defined / Scheme command"
            } else {
                "undefined command"
            }
        });
        match self.command_availability(name, context) {
            CommandAvailability::Available => format!("{name} — {summary}"),
            CommandAvailability::Unavailable(reason) => {
                format!("{name} — {summary} · unavailable: {reason}")
            }
        }
    }

    fn shortcut_scopes(&self) -> Vec<KeyScope> {
        let mut scopes = Vec::new();
        if self.workspace.focus_command.is_none()
            && let Some(pid) = self.workspace.focus_panel
            && let Some(panel) = self.workspace.panel(pid)
        {
            if let Some(scope) = KeyScope::for_panel_kind(panel.kind_name()) {
                scopes.push(scope);
            }
            scopes.push(KeyScope::Column);
        }
        scopes.push(KeyScope::Global);
        scopes
    }

    fn shortcut_context(&self) -> InvocationContext {
        if let Some(pid) = self.workspace.focus_panel
            && let Some(context) = self.workspace.context_for_panel(pid)
        {
            return context;
        }
        if let Some(target) = self.workspace.focus_command
            && let Some(context) = self.workspace.context_for_target(target)
        {
            return context;
        }
        InvocationContext::Global
    }

    fn keymap_command_for_key(&self, key: KeyEvent) -> Option<String> {
        let chord = KeyChord::from_event(key);
        let scopes = self.shortcut_scopes();
        self.keymap.resolve(&scopes, chord).map(str::to_string)
    }

    pub fn bind_key(&mut self, scope: KeyScope, chord: &str, command: &str) -> Result<(), String> {
        let chord = KeyChord::parse(chord)?;
        if !is_command_name(command) {
            return Err(format!("invalid command name: {command}"));
        }
        self.keymap.bind(scope, chord, command.to_string());
        Ok(())
    }

    pub fn keymap(&self) -> &Keymap {
        &self.keymap
    }

    fn execute_action_inner(
        &mut self,
        name: &str,
        context: &InvocationContext,
    ) -> Result<(), String> {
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
                            PanelContent::Directory(d) => Some(d.path.clone()),
                            _ => None,
                        });
                    if let Some(path) = path {
                        self.workspace.note_directory_visit(&path);
                        self.set_status(format!("Directory: {}", path.display()));
                    }
                }
            }
            "open" => {
                let scope = self.resolve_file_scope(context)?;
                if scope.paths.len() == 1 {
                    let path = scope.paths[0].clone();
                    if scope.source == FileScopeSource::Directory {
                        let cursor_matches = self
                            .workspace
                            .panel(scope.panel)
                            .and_then(|panel| match &panel.content {
                                PanelContent::Directory(dir) => dir.cursor_path(),
                                _ => None,
                            })
                            .is_some_and(|cursor| cursor == path);
                        if cursor_matches {
                            self.open_directory_cursor(scope.panel)?;
                            return Ok(());
                        }
                    }
                    let column = self.workspace.panel_column(scope.panel);
                    self.open_path(&path, column, Some(scope.panel))?;
                } else {
                    let column = self
                        .workspace
                        .panel_column(scope.panel)
                        .or(self.workspace.active_column)
                        .ok_or_else(|| "no target column".to_string())?;
                    self.open_paths_in_column(column, scope.paths.clone());
                    self.set_status(format!("Opened {} item(s) ({})", scope.paths.len(), scope.describe()));
                }
            }
            "cp" | "mv" => {
                let move_op = name == "mv";
                let scope = self.resolve_file_scope(context)?;
                let sources = scope.paths.clone();
                let base = self.scope_base_dir(&scope);
                let initial = self
                    .workspace
                    .other_directory_path(scope.panel)
                    .unwrap_or_else(|| base.clone());
                let initial = initial.display().to_string();
                let scope_label = scope.describe();
                let title = if move_op {
                    format!("Move {scope_label} to:")
                } else {
                    format!("Copy {scope_label} to:")
                };
                self.open_prompt(
                    &title,
                    &initial,
                    PromptPurpose::CopyTo {
                        sources,
                        move_op,
                        base_dir: base,
                        scope_label,
                    },
                );
            }
            "rm" => {
                let scope = self.resolve_file_scope(context)?;
                let scope_label = scope.describe();
                let plan = FileOperationPlan::delete(
                    scope.paths,
                    scope_label,
                    Some(scope.panel),
                )?;
                self.begin_operation_plan(plan);
            }
            "ren" => {
                let scope = self.resolve_file_scope(context)?;
                self.open_rename_prompt_for_scope(&scope);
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
                if let Some(pid) = Self::context_panel_id(context)
                    && self.workspace.panel(pid).is_some_and(|panel| {
                        matches!(&panel.content, PanelContent::Directory(dir) if dir.is_editing())
                    })
                {
                    self.commit_wdir_edit(pid)?;
                } else if let Some(fs_pid) = self.fileset_panel_for_action(context) {
                    self.open_export_fileset_prompt(fs_pid)?;
                } else {
                    let pid = self.editor_context_panel(context)?;
                    self.save_editor_panel(pid)?;
                }
            }
            "wdir" => {
                let pid = self.directory_context_panel(context)?;
                let editing = self
                    .workspace
                    .panel(pid)
                    .is_some_and(|panel| match &panel.content {
                        PanelContent::Directory(dir) => dir.is_editing(),
                        _ => false,
                    });
                if editing {
                    self.commit_wdir_edit(pid)?;
                } else {
                    let result = if let Some(panel) = self.workspace.panel_mut(pid)
                        && let PanelContent::Directory(dir) = &mut panel.content
                    {
                        dir.begin_wdir_edit()
                    } else {
                        Err("directory panel no longer exists".into())
                    };
                    result?;
                    self.workspace.focus_panel = Some(pid);
                    self.workspace.focus_command = None;
                    self.set_status("WDired: edit file names; Enter/Ctrl+S commit; Esc cancel");
                }
            }
            "add" => {
                let pid = self.fileset_context_panel(context)?;
                self.open_add_fileset_prompt(pid)?;
            }
            "export" => {
                if let Some(pid) = self.optional_compare_panel(context) {
                    let paths = match self.workspace.panel(pid).map(|panel| &panel.content) {
                        Some(PanelContent::Compare(compare)) => compare.difference_paths(),
                        _ => Vec::new(),
                    };
                    if paths.is_empty() {
                        return Err("no differences to export".into());
                    }
                    let count = paths.len();
                    self.create_file_set_from_paths(context, paths);
                    self.set_status(format!(
                        "Exported {count} difference path(s) to a new File Set"
                    ));
                } else {
                    let pid = self.fileset_context_panel(context)?;
                    self.open_export_fileset_prompt(pid)?;
                }
            }
            "undo" => {
                self.undo_last_operation()?;
            }
            "log" => {
                self.open_operation_log();
            }
            "props" => {
                let context_pid = Self::context_panel_id(context).or(if matches!(
                    context,
                    InvocationContext::Global
                ) {
                    self.workspace.focus_panel
                } else {
                    None
                });
                let existing_props = context_pid.filter(|pid| {
                    self.workspace
                        .panel(*pid)
                        .is_some_and(|panel| matches!(panel.content, PanelContent::Properties(_)))
                });
                if let Some(pid) = existing_props {
                    if let Some(panel) = self.workspace.panel_mut(pid)
                        && let PanelContent::Properties(properties) = &mut panel.content
                    {
                        properties.refresh();
                    }
                    let count = self
                        .workspace
                        .panel(pid)
                        .and_then(|panel| match &panel.content {
                            PanelContent::Properties(properties) => Some(properties.paths.len()),
                            _ => None,
                        })
                        .unwrap_or(0);
                    self.set_status(format!("Properties refreshed ({count} item(s))"));
                } else {
                    let source_pid = context_pid
                        .filter(|pid| self.panel_is_file_view(*pid))
                        .or_else(|| {
                            self.workspace
                                .columns
                                .iter()
                                .flat_map(|column| column.panels.iter())
                                .find(|panel| panel.content.is_file_view())
                                .map(|panel| panel.id)
                        })
                        .ok_or_else(|| {
                            "props requires a Directory, File Set, or Search panel".to_string()
                        })?;
                    let scope = self.resolve_file_scope_for_panel(source_pid)?;
                    let count = scope.paths.len();
                    let label = scope.describe();
                    let target = self.target_column_for_context(context);
                    let id = self.workspace.add_properties_panel(target, scope.paths);
                    if let Some(column) = self.workspace.panel_column(id) {
                        self.workspace.active_column = Some(column);
                    }
                    self.workspace.focus_panel = Some(id);
                    self.workspace.focus_command = None;
                    self.repl_completion = None;
                    self.set_status(format!("Properties: {count} item(s) ({label})"));
                }
            }
            "preview" => {
                let source = Self::context_panel_id(context)
                    .filter(|pid| self.panel_is_file_view(*pid))
                    .or_else(|| {
                        self.workspace
                            .focus_panel
                            .filter(|pid| self.panel_is_file_view(*pid))
                    });
                let source_path = source.and_then(|pid| self.workspace.cursor_path_for_panel(pid));
                let id = if let Some(pid) = self.workspace.preview_panel() {
                    if let Some(panel) = self.workspace.panel_mut(pid)
                        && let PanelContent::Preview(preview) = &mut panel.content
                    {
                        if source.is_some() {
                            preview.mode = crate::panels::PreviewMode::Follow;
                            preview.follow_source = source;
                            if let Some(path) = source_path {
                                preview.update_path(Some(path));
                            }
                        } else if matches!(preview.mode, crate::panels::PreviewMode::Follow) {
                            preview.update_path(source_path);
                        }
                    }
                    if let Some(column) = self.workspace.panel_column(pid) {
                        self.workspace.active_column = Some(column);
                    }
                    self.workspace.focus_panel = Some(pid);
                    self.workspace.focus_command = None;
                    pid
                } else {
                    let target = self.target_column_for_context(context);
                    self.workspace.add_preview_panel(target, source)
                };
                self.workspace.sync_preview_panels();
                let label = self
                    .workspace
                    .panel(id)
                    .map(|panel| panel.title())
                    .unwrap_or_else(|| "Preview".into());
                self.set_status(format!("Opened {label}"));
            }
            "pin" => {
                let pid = Self::context_panel_id(context)
                    .filter(|pid| {
                        self.workspace.panel(*pid).is_some_and(|panel| {
                            matches!(panel.content, PanelContent::Preview(_))
                        })
                    })
                    .or_else(|| {
                        self.workspace.focus_panel.filter(|pid| {
                            self.workspace.panel(*pid).is_some_and(|panel| {
                                matches!(panel.content, PanelContent::Preview(_))
                            })
                        })
                    })
                    .ok_or_else(|| "pin requires a Preview panel context".to_string())?;
                let mut message = String::new();
                if let Some(panel) = self.workspace.panel_mut(pid)
                    && let PanelContent::Preview(preview) = &mut panel.content
                {
                    if matches!(preview.mode, crate::panels::PreviewMode::Pin) {
                        preview.mode = crate::panels::PreviewMode::Follow;
                        message = "Preview: Follow mode".into();
                    } else {
                        preview.mode = crate::panels::PreviewMode::Pin;
                        message = match &preview.path {
                            Some(path) => format!("Preview pinned: {}", path.display()),
                            None => "Preview pinned (no file selected)".into(),
                        };
                    }
                }
                self.workspace.sync_preview_panels();
                self.set_status(message);
            }
            "follow" => {
                let context_pid = Self::context_panel_id(context);
                let file_view = context_pid.filter(|pid| self.panel_is_file_view(*pid));
                let preview_pid = context_pid
                    .filter(|pid| {
                        self.workspace.panel(*pid).is_some_and(|panel| {
                            matches!(panel.content, PanelContent::Preview(_))
                        })
                    })
                    .or_else(|| self.workspace.preview_panel())
                    .ok_or_else(|| "no Preview panel; run `preview` first".to_string())?;
                let focus_source = self
                    .workspace
                    .focus_panel
                    .filter(|pid| self.panel_is_file_view(*pid));
                let current_source = self
                    .workspace
                    .panel(preview_pid)
                    .and_then(|panel| match &panel.content {
                        PanelContent::Preview(preview) => preview.follow_source,
                        _ => None,
                    })
                    .filter(|source| self.panel_is_file_view(*source));
                let source = file_view.or(current_source).or(focus_source);
                let path = source.and_then(|source| self.workspace.cursor_path_for_panel(source));
                if let Some(panel) = self.workspace.panel_mut(preview_pid)
                    && let PanelContent::Preview(preview) = &mut panel.content
                {
                    preview.mode = crate::panels::PreviewMode::Follow;
                    if let Some(source) = source {
                        preview.follow_source = Some(source);
                    }
                    if let Some(path) = path {
                        preview.update_path(Some(path));
                    }
                }
                self.workspace.sync_preview_panels();
                self.set_status("Preview: Follow mode");
            }
            "more" => {
                self.open_command_picker(context.clone());
                self.set_status("Quick command selector");
            }
            "locate" => {
                self.open_locate_picker(context.clone());
                self.set_status("Quick file locator");
            }
            "help" => {
                let scope = context.command_context();
                let builtins: BTreeSet<String> =
                    crate::scheme::builtin_names().into_iter().collect();
                let user_commands: Vec<String> = self
                    .defined
                    .iter()
                    .filter(|name| !builtins.contains(*name))
                    .cloned()
                    .collect();
                let target = self.target_column_for_context(context);
                let panel = HelpPanel::new(scope, context.clone(), user_commands)
                    .with_shortcuts(self.keymap.shortcut_map());
                self.workspace.add_help_panel(target, panel);
                self.set_status(format!("Commands / {}", scope.label()));
            }
            "all" => {
                let count = self.apply_selection_all(context)?;
                self.set_status(format!("Selected {count} item(s)"));
            }
            "invert" => {
                let count = self.apply_selection_invert(context)?;
                self.set_status(format!("Selected {count} item(s)"));
            }
            "select" | "select-regex" => {
                let pid = self.selection_panel_id(context)?;
                let regex = name == "select-regex";
                let title = if regex {
                    "Select files matching regular expression:"
                } else {
                    "Select files matching wildcard (e.g. *.rs):"
                };
                self.open_prompt(title, "", PromptPurpose::SelectPattern { panel: pid, regex });
            }
            "union" | "intersect" | "exclude" => {
                let op = match name {
                    "union" => FileSetOp::Union,
                    "intersect" => FileSetOp::Intersect,
                    _ => FileSetOp::Exclude,
                };
                self.start_fileset_op(context, op)?;
            }
            "collect" => {
                let pid = Self::context_panel_id(context).or(
                    if matches!(context, InvocationContext::Global) {
                        self.workspace.focus_panel
                    } else {
                        None
                    },
                );
                let Some(pid) = pid else {
                    return Err("collect requires a directory, file set, or search panel".into());
                };
                let scope = self
                    .resolve_file_scope_for_panel(pid)
                    .map_err(|_| "collect requires a directory, file set, or search panel".to_string())?;
                let count = scope.paths.len();
                let source = scope.describe();
                self.create_file_set_from_paths(context, scope.paths);
                self.set_status(format!(
                    "Collected {count} file(s) from {source} into File Set"
                ));
            }
            "remove" => {
                let pid = self.fileset_context_panel(context)?;
                let (selected_before, before_len) = self
                    .workspace
                    .panel(pid)
                    .and_then(|panel| match &panel.content {
                        PanelContent::FileSet(file_set) => {
                            Some((file_set.selected_count(), file_set.len()))
                        }
                        _ => None,
                    })
                    .unwrap_or((0, 0));
                let removed = self
                    .workspace
                    .panel_mut(pid)
                    .and_then(|panel| match &mut panel.content {
                        PanelContent::FileSet(file_set) => {
                            Some(file_set.remove_selected_entries())
                        }
                        _ => None,
                    })
                    .unwrap_or_default();
                if removed.is_empty() {
                    return Err("file set is empty".into());
                }
                let remaining = before_len.saturating_sub(removed.len());
                let kind = if selected_before > 0 {
                    "selected"
                } else {
                    "cursor"
                };
                if removed.len() == 1 {
                    self.set_status(format!(
                        "Removed {kind} entry from File Set: {} ({remaining} left)",
                        removed[0].display()
                    ));
                } else {
                    self.set_status(format!(
                        "Removed {} {kind} entries from File Set ({remaining} left)",
                        removed.len()
                    ));
                }
            }
            "pause" => {
                let pid = self.tasks_context_panel(context)?;
                let task_id = self
                    .workspace
                    .panel(pid)
                    .and_then(|panel| match &panel.content {
                        PanelContent::Tasks(tasks) => tasks.selected_task_id(),
                        _ => None,
                    })
                    .ok_or_else(|| "no task selected".to_string())?;
                let Some(task) = self.tasks.get(task_id) else {
                    return Err("selected task no longer exists".into());
                };
                match task.status {
                    TaskStatus::Paused => {
                        if self.tasks.set_paused(task_id, false) {
                            self.set_status(format!("Resumed task #{task_id}"));
                        }
                    }
                    TaskStatus::Running => {
                        if self.tasks.set_paused(task_id, true) {
                            self.set_status(format!("Paused task #{task_id}"));
                        }
                    }
                    _ => {
                        return Err("selected task is not running or paused".into());
                    }
                }
                self.workspace.update_task_panels(&self.tasks.snapshot());
            }
            "apply" => {
                let pid = self.operation_plan_panel_for_action(context)?;
                let plan = match self.workspace.panel(pid).map(|panel| &panel.content) {
                    Some(PanelContent::OperationPlan(plan)) => plan.plan.clone(),
                    _ => return Err("operation plan panel no longer exists".into()),
                };
                self.workspace.remove_panel(pid);
                self.continue_operation_plan(plan);
            }
            "skip" => {
                let pid = self.operation_plan_panel_for_action(context)?;
                let message = match self.workspace.panel_mut(pid).map(|panel| &mut panel.content)
                {
                    Some(PanelContent::OperationPlan(plan)) => plan.toggle_skip()?,
                    _ => return Err("operation plan panel no longer exists".into()),
                };
                self.set_status(format!("Operation plan: {message}"));
            }
            "overwrite" => {
                let pid = self.operation_plan_panel_for_action(context)?;
                let message = match self.workspace.panel_mut(pid).map(|panel| &mut panel.content)
                {
                    Some(PanelContent::OperationPlan(plan)) => plan.toggle_overwrite()?,
                    _ => return Err("operation plan panel no longer exists".into()),
                };
                self.set_status(format!("Operation plan: {message}"));
            }
            "rename" => {
                let pid = self.operation_plan_panel_for_action(context)?;
                let (index, initial) = match self.workspace.panel(pid).map(|panel| &panel.content)
                {
                    Some(PanelContent::OperationPlan(panel)) => {
                        let Some(entry) = panel.current_entry() else {
                            return Err("no plan entry selected".into());
                        };
                        let Some(target) = entry.target.as_ref() else {
                            return Err("delete entries have no target path to rename".into());
                        };
                        (panel.cursor, target.display().to_string())
                    }
                    _ => return Err("operation plan panel no longer exists".into()),
                };
                self.open_prompt(
                    "Plan target path:",
                    &initial,
                    PromptPurpose::RenamePlanTarget { panel: pid, index },
                );
            }
            "cancel" => {
                if let Some(pid) = Self::context_panel_id(context)
                    .filter(|pid| {
                        self.workspace.panel(*pid).is_some_and(|panel| {
                            matches!(panel.content, PanelContent::OperationPlan(_))
                        })
                    })
                    .or_else(|| {
                        if matches!(context, InvocationContext::Global) {
                            self.workspace.focus_panel.filter(|pid| {
                                self.workspace.panel(*pid).is_some_and(|panel| {
                                    matches!(panel.content, PanelContent::OperationPlan(_))
                                })
                            })
                        } else {
                            None
                        }
                    })
                {
                    self.workspace.remove_panel(pid);
                    self.set_status("Operation plan cancelled");
                } else {
                    let pid = self.tasks_context_panel(context)?;
                    let task_id = self
                        .workspace
                        .panel(pid)
                        .and_then(|panel| match &panel.content {
                            PanelContent::Tasks(tasks) => tasks.selected_task_id(),
                            _ => None,
                        })
                        .ok_or_else(|| "no task selected".to_string())?;
                    if !self.tasks.cancel(task_id) {
                        return Err("selected task cannot be cancelled".into());
                    }
                    let st = self.tasks.get(task_id).map(|task| task.status);
                    self.set_status(if st == Some(TaskStatus::Cancelled) {
                        format!("Cancelled task #{task_id}")
                    } else {
                        format!("Cancelling task #{task_id}")
                    });
                    self.workspace.update_task_panels(&self.tasks.snapshot());
                }
            }
            "fset" => {
                let source_pid = Self::context_panel_id(context).or(
                    if matches!(context, InvocationContext::Global) {
                        self.workspace.focus_panel
                    } else {
                        None
                    },
                );
                let mut source_label = None;
                let mut paths = Vec::new();
                if let Some(pid) = source_pid
                    && let Ok(scope) = self.resolve_file_scope_for_panel(pid)
                {
                    source_label = Some(scope.describe());
                    paths = scope.paths;
                }
                let count = paths.len();
                let id = self.create_file_set_from_paths(context, paths);
                self.workspace.focus_panel = Some(id);
                self.set_status(match source_label {
                    Some(label) => {
                        format!("Opened file set with {count} file(s) from {label}")
                    }
                    None => "Opened empty file set".into(),
                });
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
                let id = self.workspace.add_untitled_editor_panel(Some(target));
                self.workspace.focus_panel = Some(id);
                self.workspace.active_column = Some(target);
                self.workspace.focus_command = None;
                self.repl_completion = None;
                self.set_status("Opened new untitled buffer");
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
                // In an editor `find` searches the buffer; in a Help panel it
                // filters commands; in a search panel it starts a name search;
                // elsewhere it opens a new search panel.
                if let Some(pid) = Self::context_panel_id(context) {
                    let kind = self.workspace.panel(pid).map(|panel| match &panel.content {
                        PanelContent::Editor(_) => 1,
                        PanelContent::Help(_) => 2,
                        _ => 0,
                    });
                    if kind == Some(1) {
                        self.open_prompt(
                            "Find in buffer:",
                            "",
                            PromptPurpose::EditorFind { panel: pid },
                        );
                        return Ok(());
                    }
                    if kind == Some(2) {
                        let initial = self
                            .workspace
                            .panel(pid)
                            .and_then(|panel| match &panel.content {
                                PanelContent::Help(help) => Some(help.filter.clone()),
                                _ => None,
                            })
                            .unwrap_or_default();
                        self.open_prompt(
                            "Filter commands contains:",
                            &initial,
                            PromptPurpose::HelpFilter { panel: pid },
                        );
                        return Ok(());
                    }
                }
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
            "grep" => {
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
                let pid = if let Some(pid) = search_pid {
                    pid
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
                    self.workspace.add_search_panel(target, root)
                };
                let initial = self
                    .workspace
                    .panel(pid)
                    .and_then(|p| match &p.content {
                        PanelContent::Search(search) if search.mode == SearchMode::Content => {
                            Some(search.pattern.clone())
                        }
                        _ => None,
                    })
                    .unwrap_or_default();
                self.workspace.focus_panel = Some(pid);
                self.open_prompt(
                    "Search content contains:",
                    &initial,
                    PromptPurpose::ContentSearchPattern { panel: pid },
                );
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
                    let next = dir.cycle_sort();
                    let dirs_note = if dir.dirs_first { ", dirs first" } else { "" };
                    self.set_status(format!("Sorted by {}{dirs_note}", next.label()));
                }
            }
            "view" => {
                let search_pid = Self::context_panel_id(context)
                    .filter(|pid| {
                        self.workspace
                            .panel(*pid)
                            .is_some_and(|p| matches!(p.content, PanelContent::Search(_)))
                    })
                    .or_else(|| {
                        if matches!(context, InvocationContext::Global) {
                            self.workspace.focus_panel.filter(|pid| {
                                self.workspace
                                    .panel(*pid)
                                    .is_some_and(|p| matches!(p.content, PanelContent::Search(_)))
                            })
                        } else {
                            None
                        }
                    });
                if let Some(pid) = search_pid {
                    let mut label = "Files";
                    if let Some(panel) = self.workspace.panel_mut(pid)
                        && let PanelContent::Search(search) = &mut panel.content
                    {
                        label = search.toggle_view();
                    }
                    self.set_status(format!("Search view: {label}"));
                } else {
                    let pid = self.directory_context_panel(context)?;
                    let mut label = "compact columns";
                    if let Some(panel) = self.workspace.panel_mut(pid)
                        && let PanelContent::Directory(dir) = &mut panel.content
                    {
                        label = dir.toggle_view();
                    }
                    self.set_status(format!("Directory view: {label}"));
                }
            }
            "case" | "regex" => {
                self.toggle_search_option(context, name == "case")?;
            }
            "dirfirst" => {
                let pid = self.directory_context_panel(context)?;
                let mut dirs_first = true;
                if let Some(panel) = self.workspace.panel_mut(pid)
                    && let PanelContent::Directory(dir) = &mut panel.content
                {
                    dirs_first = dir.toggle_dirs_first();
                }
                self.set_status(format!(
                    "Directory sorting: {}",
                    if dirs_first {
                        "directories first"
                    } else {
                        "mixed directories and files"
                    }
                ));
            }
            "places" => {
                let target = self.target_column_for_context(context);
                let id = self.workspace.add_places_panel(target);
                if let Some(column) = self.workspace.panel_column(id) {
                    self.workspace.active_column = Some(column);
                }
                self.workspace.focus_panel = Some(id);
                self.workspace.focus_command = None;
                self.set_status("Places: favorites, drives, and recent directories");
            }
            "fav" => {
                let path = match context {
                    InvocationContext::Panel {
                        kind,
                        path: Some(path),
                        ..
                    } if kind == "directory" => PathBuf::from(path),
                    _ => self
                        .workspace
                        .focus_panel
                        .and_then(|pid| self.workspace.panel(pid))
                        .and_then(|panel| match &panel.content {
                            PanelContent::Directory(dir) => Some(dir.path.clone()),
                            _ => None,
                        })
                        .ok_or_else(|| "favorite requires a directory panel".to_string())?,
                };
                let added = self.workspace.toggle_favorite_dir(&path);
                self.set_status(format!(
                    "{} favorite: {}",
                    if added { "Added" } else { "Removed" },
                    path.display()
                ));
            }
            "sysopen" => {
                let scope = self.resolve_file_scope(context)?;
                let scope_label = scope.describe();
                let mut opened = 0usize;
                let mut first_error = None;
                for path in &scope.paths {
                    match crate::fs_ops::open_with_system(path) {
                        Ok(()) => opened += 1,
                        Err(err) => {
                            if first_error.is_none() {
                                first_error = Some(err);
                            }
                        }
                    }
                }
                if let Some(err) = first_error {
                    return Err(err);
                }
                self.set_status(format!(
                    "Opened {opened} item(s) with the system application ({scope_label})"
                ));
            }
            "reveal" => {
                let scope = self.resolve_file_scope(context)?;
                if scope.paths.len() != 1 {
                    return Err(format!(
                        "reveal requires exactly 1 item ({}); select one item first",
                        scope.describe()
                    ));
                }
                let path = &scope.paths[0];
                crate::fs_ops::reveal_in_file_manager(path)?;
                self.set_status(format!(
                    "Revealed {} in file manager ({})",
                    path.display(),
                    scope.describe()
                ));
            }
            "copypath" => {
                let scope = self.resolve_file_scope(context)?;
                let text = scope
                    .paths
                    .iter()
                    .map(|path| path.display().to_string())
                    .collect::<Vec<_>>()
                    .join("\n");
                let count = scope.paths.len();
                self.pending_clipboard = Some(text);
                self.set_status(format!(
                    "Copied {count} path(s) to the system clipboard ({})",
                    scope.describe()
                ));
            }
            "filter" => {
                if let Some(pid) = Self::context_panel_id(context) {
                    let kind = self.workspace.panel(pid).map(|panel| match &panel.content {
                        PanelContent::Search(_) => 1,
                        PanelContent::Help(_) => 2,
                        _ => 0,
                    });
                    if kind == Some(1) {
                        let initial = self
                            .workspace
                            .panel(pid)
                            .and_then(|panel| match &panel.content {
                                PanelContent::Search(search) => {
                                    Some(search.result_filter.clone())
                                }
                                _ => None,
                            })
                            .unwrap_or_default();
                        self.open_prompt(
                            "Filter results contains:",
                            &initial,
                            PromptPurpose::SearchFilter { panel: pid },
                        );
                        return Ok(());
                    }
                    if kind == Some(2) {
                        let initial = self
                            .workspace
                            .panel(pid)
                            .and_then(|panel| match &panel.content {
                                PanelContent::Help(help) => Some(help.filter.clone()),
                                _ => None,
                            })
                            .unwrap_or_default();
                        self.open_prompt(
                            "Filter commands contains:",
                            &initial,
                            PromptPurpose::HelpFilter { panel: pid },
                        );
                        return Ok(());
                    }
                }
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
                let mut message = String::from("Cleared");
                if let Some(pid) = pid
                    && let Some(panel) = self.workspace.panel_mut(pid)
                {
                    match &mut panel.content {
                        PanelContent::Directory(dir) => {
                            dir.clear_filter();
                            message = "Filter cleared".into();
                        }
                        PanelContent::Repl(repl) => {
                            repl.clear_output();
                            message = "REPL output cleared".into();
                        }
                        PanelContent::Tasks(_) => {
                            let n = self.tasks.clear_finished();
                            message = if n == 0 {
                                "No finished tasks to clear".into()
                            } else {
                                "Finished tasks cleared".into()
                            };
                        }
                        PanelContent::Search(search) => {
                            if let Some(id) = search.task_id
                                && self.tasks.get(id).is_some_and(|t| t.status.active())
                            {
                                self.tasks.cancel(id);
                            }
                            search.task_id = None;
                            search.shared_results = None;
                            search.results.clear();
                            search.hits.clear();
                            search.result_filter.clear();
                            search.done = false;
                            search.error = None;
                            search.mode = SearchMode::Name;
                            search.options = SearchOptions::name_default();
                            search.view = crate::panels::SearchView::Files;
                            search.pattern.clear();
                            search.cursor = None;
                            search.cursor_hit = None;
                            search.selected.clear();
                            search.rebuild();
                            message = "Search results cleared".into();
                        }
                        PanelContent::FileSet(file_set) => {
                            let count = file_set.len();
                            file_set.clear();
                            message = if count == 0 {
                                "File set already empty".into()
                            } else {
                                format!("Cleared entire File Set ({count} file(s))")
                            };
                        }
                        PanelContent::Help(help) => {
                            help.clear_filter();
                            message = "Help filter cleared".into();
                        }
                        PanelContent::Terminal(terminal) => {
                            terminal.clear();
                            message = "Terminal cleared".into();
                        }
                        PanelContent::Places(_) => {
                            message = "Places are updated automatically".into();
                        }
                        PanelContent::Preview(preview) => {
                            preview.path = None;
                            preview.mode = crate::panels::PreviewMode::Manual;
                            preview.refresh_if_changed();
                            message = "Preview cleared".into();
                        }
                        PanelContent::Editor(_)
                        | PanelContent::Output(_)
                        | PanelContent::Properties(_)
                        | PanelContent::Compare(_)
                        | PanelContent::OperationPlan(_) => {
                            return Err("clear is not available in this panel".into());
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
            "bren" => {
                let scope = self.resolve_file_scope(context)?;
                self.open_batch_rename_prompt(&scope);
            }
            "hash" => {
                let scope = self.resolve_file_scope(context)?;
                let mut started = 0;
                for path in scope.paths.iter().cloned() {
                    match self.tasks.spawn_hash(path) {
                        Ok(_) => started += 1,
                        Err(err) => self.set_error(err),
                    }
                }
                if started > 0 {
                    self.set_status(format!(
                        "Started {started} hash task(s) for {}",
                        scope.describe()
                    ));
                    self.workspace.update_task_panels(&self.tasks.snapshot());
                }
            }
            "cmp" => {
                let scope = self.resolve_file_scope(context)?;
                if scope.paths.len() != 2 {
                    return Err(format!(
                        "select exactly two items to compare ({})",
                        scope.describe()
                    ));
                }
                let left = scope.paths[0].clone();
                let right = scope.paths[1].clone();
                let target = self.target_column_for_context(context);
                let id = self.workspace.add_compare_panel(target, left.clone(), right.clone());
                if let Some(column) = self.workspace.panel_column(id) {
                    self.workspace.active_column = Some(column);
                }
                self.workspace.focus_panel = Some(id);
                self.workspace.focus_command = None;
                self.repl_completion = None;
                self.set_status(format!(
                    "Comparing {} ↔ {} ({})",
                    left.display(),
                    right.display(),
                    scope.describe()
                ));
            }
            "next" | "prev" => {
                let pid = self.compare_panel_for_action(context)?;
                let delta = if name == "next" { 1 } else { -1 };
                let (moved, summary) = match self.workspace.panel_mut(pid).map(|panel| &mut panel.content)
                {
                    Some(PanelContent::Compare(compare)) => {
                        let moved = compare.jump_difference(delta);
                        let summary = compare.difference_position();
                        (moved, summary)
                    }
                    _ => return Err("Compare panel no longer exists".into()),
                };
                if !moved {
                    return Err("no differences to jump to".into());
                }
                if let Some((position, total)) = summary {
                    self.set_status(format!("Compare difference {position} of {total}"));
                }
            }
            "mode" => {
                let pid = self.compare_panel_for_action(context)?;
                let mode = match self.workspace.panel_mut(pid).map(|panel| &mut panel.content) {
                    Some(PanelContent::Compare(compare)) => compare.cycle_mode(),
                    _ => return Err("Compare panel no longer exists".into()),
                };
                self.set_status(format!(
                    "Compare mode: {} (recomputing...)",
                    mode.label()
                ));
            }
            "diff" => {
                let pid = self.compare_panel_for_action(context)?;
                let only = match self.workspace.panel_mut(pid).map(|panel| &mut panel.content) {
                    Some(PanelContent::Compare(compare)) => compare.toggle_only_differences(),
                    _ => return Err("Compare panel no longer exists".into()),
                };
                self.set_status(if only {
                    "Compare: showing differences only"
                } else {
                    "Compare: showing all entries"
                });
            }
            "left" => self.sync_compare_entry(
                context,
                Some(crate::compare::SyncDirection::Left),
            )?,
            "right" => self.sync_compare_entry(
                context,
                Some(crate::compare::SyncDirection::Right),
            )?,
            "sync" => self.sync_compare_entry(context, None)?,
            "paste" => {
                let pid = self.directory_context_panel(context)?;
                self.paste_file_clipboard(pid)?;
            }
            "run" => {
                let target = self
                    .target_column_for_context(context)
                    .ok_or_else(|| "no target column".to_string())?;
                let cwd = match context {
                    InvocationContext::Panel {
                        path: Some(path), ..
                    } => {
                        let path = PathBuf::from(path);
                        if path.is_dir() {
                            path
                        } else {
                            path.parent().map(Path::to_path_buf).unwrap_or_else(|| {
                                std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
                            })
                        }
                    }
                    _ => std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
                };
                self.open_prompt(
                    "Command (non-interactive; shells open a terminal):",
                    "",
                    PromptPurpose::RunCommand {
                        column: target,
                        cwd,
                    },
                );
            }
            "term" => {
                self.open_terminal_panel(default_shell_command(), None, None, context)?;
            }
            "colleft" | "colright" => {
                let col = self
                    .target_column_for_context(context)
                    .ok_or_else(|| "no column context".to_string())?;
                let Some(index) = self.workspace.column_index(col) else {
                    return Err("column no longer exists".into());
                };
                let target_index = if name == "colleft" {
                    index.saturating_sub(1)
                } else {
                    (index + 1).min(self.workspace.columns.len().saturating_sub(1))
                };
                if self.workspace.move_column(col, target_index) {
                    self.set_status(format!("Moved column to position {}", target_index + 1));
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

    fn open_rename_confirm(&mut self, pairs: Vec<(PathBuf, PathBuf)>, panel: Option<PanelId>) {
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

    fn commit_wdir_edit(&mut self, pid: PanelId) -> Result<(), String> {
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

    fn open_prompt(&mut self, title: &str, initial: &str, purpose: PromptPurpose) {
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

    fn build_quick_command_items(&self, context: &InvocationContext) -> Vec<QuickPickItem> {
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

    fn open_command_picker(&mut self, context: InvocationContext) {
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

    fn locate_root_for_context(&self, context: &InvocationContext) -> PathBuf {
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

    fn open_locate_picker(&mut self, context: InvocationContext) {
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

    fn submit_quick_pick(&mut self) {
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

    fn open_located_path(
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

    fn poll_quick_pick_scan(&mut self) {
        if let Some(Modal::QuickPick(state)) = self.modal.as_mut()
            && state.kind == QuickPickKind::Locate
        {
            state.poll_scan();
        }
    }

    fn open_path_prompt(&mut self, pid: PanelId) {
        let Some(path) = self
            .workspace
            .panel(pid)
            .and_then(|panel| match &panel.content {
                PanelContent::Directory(dir) => Some(dir.path.display().to_string()),
                _ => None,
            })
        else {
            return;
        };
        self.open_prompt(
            "Directory path:",
            &path,
            PromptPurpose::NavigatePath { panel: pid },
        );
    }

    fn open_filter_prompt(&mut self, pid: PanelId) {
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

    fn begin_inline_rename(&mut self, pid: PanelId) {
        let Some(path) = self
            .workspace
            .panel(pid)
            .and_then(|panel| match &panel.content {
                PanelContent::Directory(dir) => dir.cursor_entry().map(|entry| entry.path.clone()),
                _ => None,
            })
        else {
            self.set_status("No item selected");
            return;
        };
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_default();
        let mut input = LogicalBuffer::editable(true);
        input.set_show_scrollbar(false);
        input.set_text(&name);
        let len = input.text().chars().count();
        input.set_cursor(len);
        self.inline_rename = Some(InlineRename {
            panel: pid,
            path,
            input,
        });
    }

    fn commit_inline_rename(&mut self) {
        let Some(existing) = self.inline_rename.as_ref() else {
            return;
        };
        let value = existing.input.text().trim().to_string();
        let path = existing.path.clone();
        if value.is_empty() {
            self.set_error("Name cannot be empty");
            return;
        }
        if value.contains('/') || value.contains('\\') {
            self.set_error("Name cannot contain path separators");
            return;
        }
        let parent = path.parent().unwrap_or(Path::new("."));
        let target = parent.join(&value);
        if target == path {
            self.inline_rename = None;
            self.set_status("Rename unchanged");
            return;
        }
        if target.exists() {
            self.set_error(format!("destination already exists: {}", target.display()));
            return;
        }
        self.inline_rename = None;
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
                    .unwrap_or_else(|| value.clone());
                self.record_operation(
                    format!("rename {old_name} -> {new_name}"),
                    Some(UndoAction::Rename {
                        pairs: vec![(path.clone(), target.clone())],
                    }),
                );
                self.set_status(format!("Renamed to {}", target.display()));
            }
            Err(err) => self.set_error(format!("rename failed: {err}")),
        }
    }

    fn preview_cursor_entry(&mut self, pid: PanelId) {
        const PREVIEW_LIMIT: u64 = 256 * 1024;
        let Some((path, is_dir, column)) = self.workspace.panel(pid).and_then(|panel| match &panel
            .content
        {
            PanelContent::Directory(dir) => {
                let entry = dir.cursor_entry()?;
                Some((
                    entry.path.clone(),
                    entry.is_dir,
                    self.workspace.panel_column(pid),
                ))
            }
            _ => None,
        }) else {
            return;
        };
        if is_dir {
            self.set_status(format!("Directory: {}", path.display()));
            return;
        }
        let file = match std::fs::File::open(&path) {
            Ok(file) => file,
            Err(err) => {
                self.set_error(format!("preview {}: {err}", path.display()));
                return;
            }
        };
        let mut bytes = Vec::new();
        let mut reader = file.take(PREVIEW_LIMIT + 1);
        if let Err(err) = reader.read_to_end(&mut bytes) {
            self.set_error(format!("preview {}: {err}", path.display()));
            return;
        }
        let truncated = bytes.len() as u64 > PREVIEW_LIMIT;
        if truncated {
            bytes.truncate(PREVIEW_LIMIT as usize);
            for _ in 0..4 {
                if std::str::from_utf8(&bytes).is_ok() {
                    break;
                }
                bytes.pop();
            }
        }
        let mut text = match String::from_utf8(bytes) {
            Ok(text) => text,
            Err(_) => {
                self.set_status(format!(
                    "Preview unavailable (binary file): {}",
                    path.display()
                ));
                return;
            }
        };
        if truncated {
            text.push_str("\n… (truncated)");
        }
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_else(|| path.display().to_string());
        self.workspace
            .add_output_panel(column, format!("Preview {name}"), text);
        self.set_status(format!("Previewing {}", path.display()));
    }

    fn cycle_focus_panel(&mut self, reverse: bool) {
        let ids: Vec<PanelId> = self
            .workspace
            .columns
            .iter()
            .flat_map(|column| column.panels.iter().map(|panel| panel.id))
            .collect();
        if ids.is_empty() {
            return;
        }
        let current = self
            .workspace
            .focus_panel
            .and_then(|id| ids.iter().position(|panel| *panel == id));
        let next = match (current, reverse) {
            (Some(index), false) => (index + 1) % ids.len(),
            (Some(index), true) => (index + ids.len() - 1) % ids.len(),
            (None, false) => 0,
            (None, true) => ids.len() - 1,
        };
        let id = ids[next];
        self.workspace.focus_panel = Some(id);
        self.workspace.focus_command = None;
        self.repl_completion = None;
        if let Some(column) = self.workspace.panel_column(id) {
            self.workspace.active_column = Some(column);
        }
    }

    fn open_directory_cursor(&mut self, pid: PanelId) -> Result<(), String> {
        let target = self
            .workspace
            .panel(pid)
            .and_then(|panel| panel.content.file_view())
            .and_then(|view| view.open_target())
            .ok_or_else(|| "no item selected".to_string())?;
        self.open_file_view_target(pid, target)
    }

    /// Activate the cursor item of a Directory / Search / File Set panel via
    /// the shared [`FileView`] contract.
    fn activate_file_view(&mut self, pid: PanelId) -> Result<(), String> {
        let Some(target) = self
            .workspace
            .panel(pid)
            .and_then(|panel| panel.content.file_view())
            .and_then(|view| view.open_target())
        else {
            return Ok(());
        };
        self.open_file_view_target(pid, target)
    }

    fn open_file_view_target(
        &mut self,
        pid: PanelId,
        target: FileViewOpenTarget,
    ) -> Result<(), String> {
        let column = self.workspace.panel_column(pid);
        self.open_path_at(&target.path, column, Some(pid), target.location())
    }

    fn open_path(
        &mut self,
        path: &Path,
        column: Option<ColumnId>,
        context_panel: Option<PanelId>,
    ) -> Result<(), String> {
        self.open_path_at(path, column, context_panel, None)
    }

    fn open_path_at(
        &mut self,
        path: &Path,
        column: Option<ColumnId>,
        context_panel: Option<PanelId>,
        location: Option<OpenLocation>,
    ) -> Result<(), String> {
        if path.is_dir() {
            if let Some(pid) = context_panel
                && let Some(panel) = self.workspace.panel_mut(pid)
                && let PanelContent::Directory(dir) = &mut panel.content
            {
                dir.set_path(path);
                self.workspace.focus_panel = Some(pid);
                self.workspace.note_directory_visit(path);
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
            if let Some((line, column, match_len)) = location
                && let Some(panel) = self.workspace.panel_mut(id)
                && let PanelContent::Editor(editor) = &mut panel.content
            {
                editor.goto_line_column(line, column, match_len);
                self.workspace.focus_panel = Some(id);
                self.set_status(format!("Opened {}:{}:{}", path.display(), line, column));
                return Ok(());
            }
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
                allow_skip: false,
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
                allow_skip: false,
            });
        } else {
            self.workspace.remove_column(col);
        }
        Ok(())
    }

    fn submit_prompt(&mut self, _ctx: &mut dyn AppContext) {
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

    #[cfg(test)]
    fn finish_copy_prompt(&mut self, sources: Vec<PathBuf>, target: PathBuf, move_op: bool) {
        let scope_label = format!("{} selected item(s)", sources.len());
        self.finish_copy_prompt_scoped(sources, target, move_op, &scope_label);
    }

    fn finish_copy_prompt_scoped(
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

    fn check_transfer_destination(&mut self, sources: &[PathBuf], target: &Path) -> bool {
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

    fn request_operation(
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
    fn request_transfer(&mut self, sources: Vec<PathBuf>, target: PathBuf, move_op: bool) {
        let kind = if move_op {
            OperationKind::Move
        } else {
            OperationKind::Copy
        };
        let scope_label = format!("{} item(s)", sources.len());
        self.request_operation(kind, sources, target, scope_label, None);
    }

    fn begin_operation_plan(&mut self, plan: FileOperationPlan) {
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

    fn compare_panel_for_action(&self, context: &InvocationContext) -> Result<PanelId, String> {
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
    fn optional_compare_panel(&self, context: &InvocationContext) -> Option<PanelId> {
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

    fn sync_compare_entry(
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

    fn operation_plan_panel_for_action(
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

    fn continue_operation_plan(&mut self, plan: FileOperationPlan) {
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

    fn show_plan_conflict(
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

    fn dispatch_operation_plan(&mut self, plan: FileOperationPlan) {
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
    fn start_transfer(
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

    fn start_search(&mut self, panel: PanelId, pattern: String) {
        let options = self
            .workspace
            .panel(panel)
            .and_then(|p| match &p.content {
                PanelContent::Search(s) if s.mode == SearchMode::Name => Some(s.options),
                _ => None,
            })
            .unwrap_or_else(SearchOptions::name_default);
        if let Err(err) = self.start_search_with_options(panel, pattern, options) {
            self.set_error(err);
        }
    }

    fn start_search_with_options(
        &mut self,
        panel: PanelId,
        pattern: String,
        options: SearchOptions,
    ) -> Result<(), String> {
        let Some(root) = self.workspace.panel(panel).and_then(|p| match &p.content {
            PanelContent::Search(s) => Some(s.root.clone()),
            _ => None,
        }) else {
            return Err("search panel no longer exists".into());
        };
        // Cancel a previous search task attached to this panel if still active.
        let previous_task = self.workspace.panel(panel).and_then(|p| match &p.content {
            PanelContent::Search(s) => s.task_id,
            _ => None,
        });
        if let Some(id) = previous_task
            && self.tasks.get(id).is_some_and(|t| t.status.active())
        {
            self.tasks.cancel(id);
        }
        let shared = Arc::new(Mutex::new(Vec::<SearchHit>::new()));
        match self
            .tasks
            .spawn_search(root.clone(), pattern.clone(), options, Arc::clone(&shared))
        {
            Ok(task_id) => {
                if let Some(p) = self.workspace.panel_mut(panel)
                    && let PanelContent::Search(s) = &mut p.content
                {
                    s.root = root;
                    s.pattern = pattern.clone();
                    s.mode = SearchMode::Name;
                    s.options = options;
                    s.attach_task(task_id, shared);
                }
                self.set_status(format!("Searching names for \"{pattern}\"..."));
                self.workspace.update_task_panels(&self.tasks.snapshot());
                Ok(())
            }
            Err(err) => {
                if let Some(p) = self.workspace.panel_mut(panel)
                    && let PanelContent::Search(s) = &mut p.content
                {
                    s.root = root;
                    s.pattern = pattern;
                    s.mode = SearchMode::Name;
                    s.options = options;
                    s.task_id = None;
                    s.shared_results = None;
                    s.results.clear();
                    s.hits.clear();
                    s.cursor = None;
                    s.cursor_hit = None;
                    s.error = Some(err.clone());
                    s.done = true;
                    s.rebuild();
                }
                Err(err)
            }
        }
    }

    fn start_content_search(&mut self, panel: PanelId, pattern: String) {
        if pattern.trim().is_empty() {
            self.set_error("content pattern cannot be empty");
            return;
        }
        let options = self
            .workspace
            .panel(panel)
            .and_then(|p| match &p.content {
                PanelContent::Search(s) if s.mode == SearchMode::Content => Some(s.options),
                _ => None,
            })
            .unwrap_or_else(SearchOptions::content_default);
        if let Err(err) = self.start_content_search_with_options(panel, pattern, options) {
            self.set_error(err);
        }
    }

    fn start_content_search_with_options(
        &mut self,
        panel: PanelId,
        pattern: String,
        options: SearchOptions,
    ) -> Result<(), String> {
        if pattern.trim().is_empty() {
            return Err("content pattern cannot be empty".into());
        }
        let Some(root) = self.workspace.panel(panel).and_then(|p| match &p.content {
            PanelContent::Search(s) => Some(s.root.clone()),
            _ => None,
        }) else {
            return Err("search panel no longer exists".into());
        };
        let previous_task = self.workspace.panel(panel).and_then(|p| match &p.content {
            PanelContent::Search(s) => s.task_id,
            _ => None,
        });
        if let Some(id) = previous_task
            && self.tasks.get(id).is_some_and(|t| t.status.active())
        {
            self.tasks.cancel(id);
        }
        let shared = Arc::new(Mutex::new(Vec::<SearchHit>::new()));
        match self.tasks.spawn_content_search(
            root.clone(),
            pattern.clone(),
            options,
            Arc::clone(&shared),
        ) {
            Ok(task_id) => {
                if let Some(p) = self.workspace.panel_mut(panel)
                    && let PanelContent::Search(s) = &mut p.content
                {
                    s.root = root;
                    s.pattern = pattern.clone();
                    s.mode = SearchMode::Content;
                    s.options = options;
                    s.attach_task(task_id, shared);
                }
                self.set_status(format!("Searching contents for \"{pattern}\"..."));
                self.workspace.update_task_panels(&self.tasks.snapshot());
                Ok(())
            }
            Err(err) => {
                if let Some(p) = self.workspace.panel_mut(panel)
                    && let PanelContent::Search(s) = &mut p.content
                {
                    s.root = root;
                    s.pattern = pattern;
                    s.mode = SearchMode::Content;
                    s.options = options;
                    s.task_id = None;
                    s.shared_results = None;
                    s.results.clear();
                    s.hits.clear();
                    s.cursor = None;
                    s.cursor_hit = None;
                    s.error = Some(err.clone());
                    s.done = true;
                    s.rebuild();
                }
                Err(err)
            }
        }
    }

    fn search_panel_for_action(&self, context: &InvocationContext) -> Result<PanelId, String> {
        if let Some(pid) = Self::context_panel_id(context) {
            return match self.workspace.panel(pid) {
                Some(panel) if matches!(panel.content, PanelContent::Search(_)) => Ok(pid),
                Some(_) => Err("command requires a search panel context".into()),
                None => Err("context panel no longer exists".into()),
            };
        }
        if matches!(context, InvocationContext::Global)
            && let Some(pid) = self.workspace.focus_panel
            && self
                .workspace
                .panel(pid)
                .is_some_and(|panel| matches!(panel.content, PanelContent::Search(_)))
        {
            return Ok(pid);
        }
        Err("command requires a search panel context".into())
    }

    fn toggle_search_option(
        &mut self,
        context: &InvocationContext,
        case_sensitive: bool,
    ) -> Result<(), String> {
        let pid = self.search_panel_for_action(context)?;
        let (mode, pattern, mut options) = {
            let Some(panel) = self.workspace.panel(pid) else {
                return Err("search panel no longer exists".into());
            };
            let PanelContent::Search(search) = &panel.content else {
                return Err("command requires a search panel context".into());
            };
            (search.mode, search.pattern.clone(), search.options)
        };
        if case_sensitive {
            options.case_sensitive = !options.case_sensitive;
        } else {
            options.use_regex = !options.use_regex;
        }
        if let Some(panel) = self.workspace.panel_mut(pid)
            && let PanelContent::Search(search) = &mut panel.content
        {
            search.options = options;
            search.rebuild();
        }
        if pattern.trim().is_empty() {
            self.set_status(format!(
                "Search options: {} (no active pattern)",
                options.describe()
            ));
            return Ok(());
        }
        let result = match mode {
            SearchMode::Name => self.start_search_with_options(pid, pattern, options),
            SearchMode::Content => self.start_content_search_with_options(pid, pattern, options),
        };
        match result {
            Ok(()) => {
                self.set_status(format!("Search options: {}", options.describe()));
                Ok(())
            }
            Err(err) => Err(err),
        }
    }

    fn submit_confirm_all(&mut self, skip_existing: bool) {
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

    fn submit_confirm(&mut self, ctx: &mut dyn AppContext, skip_existing: bool) {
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

    fn copy_directory_selection(&mut self, ctx: &mut dyn AppContext, cut: bool) -> bool {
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

    fn paste_file_clipboard(&mut self, panel: PanelId) -> Result<(), String> {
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

    fn copy_focused_selection(&mut self, ctx: &mut dyn AppContext, cut: bool) -> bool {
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

    fn refresh_repl_completion(&mut self, panel: PanelId, explicit: bool) {
        if self.workspace.focus_panel != Some(panel) || self.workspace.focus_command.is_some() {
            self.repl_completion = None;
            return;
        }
        let Some((text, cursor)) = self.workspace.panel(panel).and_then(|p| match &p.content {
            PanelContent::Repl(repl) => Some((repl.input.text().to_string(), repl.input.cursor())),
            _ => None,
        }) else {
            self.repl_completion = None;
            return;
        };
        let chars: Vec<char> = text.chars().collect();
        let cursor = cursor.min(chars.len());
        let mut start = cursor;
        while start > 0 && is_scheme_symbol_char(chars[start - 1]) {
            start -= 1;
        }
        let mut end = cursor;
        while end < chars.len() && is_scheme_symbol_char(chars[end]) {
            end += 1;
        }
        let prefix: String = chars[start..cursor].iter().collect();
        if prefix.is_empty() && !explicit {
            self.repl_completion = None;
            return;
        }
        if self.repl_env.is_empty() {
            self.repl_completion = None;
            return;
        }
        let mut scored: Vec<(i32, String)> = self
            .repl_env
            .iter()
            .filter_map(|name| {
                if prefix.is_empty() {
                    Some((0, name.clone()))
                } else {
                    fuzzy_match_indices(name, &prefix).map(|(score, _)| (score, name.clone()))
                }
            })
            .collect();
        scored.sort_by(|(score_a, name_a), (score_b, name_b)| {
            score_a.cmp(score_b).then_with(|| name_a.cmp(name_b))
        });
        let mut seen = HashSet::new();
        let items: Vec<String> = scored
            .into_iter()
            .filter(|(_, name)| seen.insert(name.to_lowercase()))
            .take(64)
            .map(|(_, name)| name)
            .collect();
        if items.is_empty() {
            self.repl_completion = None;
            return;
        }
        let preserved = self
            .repl_completion
            .as_ref()
            .filter(|c| c.panel == panel && c.prefix == prefix && c.explicit == explicit)
            .map(|c| c.selected.min(items.len().saturating_sub(1)))
            .unwrap_or(0);
        self.repl_completion = Some(ReplCompletion {
            panel,
            replace_start: start,
            replace_end: end,
            prefix,
            items,
            selected: preserved,
            explicit,
        });
    }

    fn move_repl_completion(&mut self, delta: i32) {
        if let Some(comp) = self.repl_completion.as_mut() {
            let len = comp.items.len();
            if len == 0 {
                return;
            }
            let current = comp.selected.min(len - 1) as i32;
            comp.selected = (current + delta).rem_euclid(len as i32) as usize;
        }
    }

    fn accept_repl_completion(&mut self) {
        let Some(comp) = self.repl_completion.take() else {
            return;
        };
        let Some(item) = comp.items.get(comp.selected).cloned() else {
            return;
        };
        if let Some(panel) = self.workspace.panel_mut(comp.panel)
            && let PanelContent::Repl(repl) = &mut panel.content
        {
            repl.input
                .replace_range(comp.replace_start, comp.replace_end, &item);
        }
    }

    fn refresh_command_completion(&mut self, explicit: bool) {
        if self.mode != CommandMode::Edit {
            self.command_completion = None;
            return;
        }
        let Some(target) = self.workspace.focus_command else {
            self.command_completion = None;
            return;
        };
        let Some(buffer) = self.workspace.command_buffer(target) else {
            self.command_completion = None;
            return;
        };
        let text = buffer.text().to_string();
        let cursor = buffer.cursor();
        let chars: Vec<char> = text.chars().collect();
        let cursor = cursor.min(chars.len());
        let mut start = cursor;
        while start > 0 && is_scheme_symbol_char(chars[start - 1]) {
            start -= 1;
        }
        let mut end = cursor;
        while end < chars.len() && is_scheme_symbol_char(chars[end]) {
            end += 1;
        }
        let prefix: String = chars[start..cursor].iter().collect();
        if prefix.is_empty() && !explicit {
            self.command_completion = None;
            return;
        }
        if self.repl_env.is_empty() {
            self.command_completion = None;
            return;
        }
        let mut scored: Vec<(i32, String)> = self
            .repl_env
            .iter()
            .filter_map(|name| {
                if prefix.is_empty() {
                    Some((0, name.clone()))
                } else {
                    fuzzy_match_indices(name, &prefix).map(|(score, _)| (score, name.clone()))
                }
            })
            .collect();
        scored.sort_by(|(score_a, name_a), (score_b, name_b)| {
            score_a.cmp(score_b).then_with(|| name_a.cmp(name_b))
        });
        let mut seen = HashSet::new();
        let items: Vec<String> = scored
            .into_iter()
            .filter(|(_, name)| seen.insert(name.to_lowercase()))
            .take(64)
            .map(|(_, name)| name)
            .collect();
        if items.is_empty() {
            self.command_completion = None;
            return;
        }
        let preserved = self
            .command_completion
            .as_ref()
            .filter(|c| c.target == target && c.prefix == prefix && c.explicit == explicit)
            .map(|c| c.selected.min(items.len().saturating_sub(1)))
            .unwrap_or(0);
        self.command_completion = Some(CommandCompletion {
            target,
            replace_start: start,
            replace_end: end,
            prefix,
            items,
            selected: preserved,
            explicit,
        });
    }

    fn move_command_completion(&mut self, delta: i32) {
        if let Some(comp) = self.command_completion.as_mut() {
            let len = comp.items.len();
            if len == 0 {
                return;
            }
            let current = comp.selected.min(len - 1) as i32;
            comp.selected = (current + delta).rem_euclid(len as i32) as usize;
        }
    }

    fn accept_command_completion(&mut self) {
        let Some(comp) = self.command_completion.take() else {
            return;
        };
        let Some(item) = comp.items.get(comp.selected).cloned() else {
            return;
        };
        if let Some(buffer) = self.workspace.command_buffer_mut(comp.target) {
            buffer.replace_range(comp.replace_start, comp.replace_end, &item);
            buffer.touch(self.ticks);
        }
        self.refresh_command_annotations();
    }

    fn handle_command_completion_key(&mut self, key: KeyEvent) -> bool {
        let Some(comp) = self.command_completion.as_ref() else {
            return false;
        };
        if self.workspace.focus_command != Some(comp.target) || self.mode != CommandMode::Edit {
            self.command_completion = None;
            return false;
        }
        match key.key {
            Key::Up if !key.ctrl && !key.alt => {
                self.move_command_completion(-1);
                true
            }
            Key::Down if !key.ctrl && !key.alt => {
                self.move_command_completion(1);
                true
            }
            Key::PageUp if !key.ctrl && !key.alt => {
                self.move_command_completion(-8);
                true
            }
            Key::PageDown if !key.ctrl && !key.alt => {
                self.move_command_completion(8);
                true
            }
            Key::Tab if !key.ctrl && !key.alt => {
                self.accept_command_completion();
                true
            }
            Key::Enter if !key.ctrl && !key.alt => {
                self.accept_command_completion();
                true
            }
            Key::Esc => {
                self.command_completion = None;
                true
            }
            _ => false,
        }
    }

    fn command_bar_rect(layout: &WorkspaceLayout, target: CommandTarget) -> Option<Rect> {
        match target {
            CommandTarget::Global => Some(layout.global_bar),
            CommandTarget::Column(id) => layout
                .columns
                .iter()
                .find(|column| column.id == id)
                .map(|column| column.command_bar),
            CommandTarget::Panel(id) => layout.panel(id).map(|panel| panel.command_bar),
        }
    }

    fn click_command_completion(
        &mut self,
        layout: &WorkspaceLayout,
        width: u16,
        height: u16,
        m: MouseEvent,
    ) -> bool {
        let Some(comp) = self.command_completion.as_ref() else {
            return false;
        };
        let Some(bar) = Self::command_bar_rect(layout, comp.target) else {
            self.command_completion = None;
            return false;
        };
        let Some((rect, rows, start)) =
            command_completion_layout(bar, width, height, comp.items.len(), comp.selected)
        else {
            self.command_completion = None;
            return false;
        };
        if !rect.contains(m.x, m.y) {
            self.command_completion = None;
            return false;
        }
        let Some(row) = m.y.checked_sub(rect.y.saturating_add(1)).map(usize::from) else {
            return true;
        };
        if row < rows {
            let index = start + row;
            let can_accept = self
                .command_completion
                .as_ref()
                .is_some_and(|c| index < c.items.len());
            if can_accept {
                if let Some(comp) = self.command_completion.as_mut() {
                    comp.selected = index;
                }
                self.accept_command_completion();
            }
        }
        true
    }

    fn handle_repl_completion_key(&mut self, key: KeyEvent) -> bool {
        let Some(comp) = self.repl_completion.as_ref() else {
            return false;
        };
        let panel = comp.panel;
        if self.workspace.focus_panel != Some(panel) || self.workspace.focus_command.is_some() {
            self.repl_completion = None;
            return false;
        }
        match key.key {
            Key::Up if !key.ctrl && !key.alt => {
                self.move_repl_completion(-1);
                true
            }
            Key::Down if !key.ctrl && !key.alt => {
                self.move_repl_completion(1);
                true
            }
            Key::PageUp if !key.ctrl && !key.alt => {
                self.move_repl_completion(-8);
                true
            }
            Key::PageDown if !key.ctrl && !key.alt => {
                self.move_repl_completion(8);
                true
            }
            Key::Tab if !key.ctrl && !key.alt => {
                self.accept_repl_completion();
                true
            }
            Key::Enter if !key.ctrl && !key.alt => {
                self.accept_repl_completion();
                true
            }
            Key::Esc => {
                self.repl_completion = None;
                true
            }
            _ => false,
        }
    }

    fn click_repl_completion(&mut self, geom: PanelGeometry, m: MouseEvent) -> bool {
        let Some(comp) = self.repl_completion.as_ref() else {
            return false;
        };
        if comp.panel != geom.id {
            self.repl_completion = None;
            return false;
        }
        let Some((rect, rows, start)) =
            repl_completion_layout(geom.content, comp.items.len(), comp.selected)
        else {
            self.repl_completion = None;
            return false;
        };
        if !rect.contains(m.x, m.y) {
            self.repl_completion = None;
            return false;
        }
        let Some(row) = m.y.checked_sub(rect.y.saturating_add(1)).map(usize::from) else {
            return true;
        };
        if row < rows {
            let index = start + row;
            let can_accept = self
                .repl_completion
                .as_ref()
                .is_some_and(|c| index < c.items.len());
            if can_accept {
                if let Some(comp) = self.repl_completion.as_mut() {
                    comp.selected = index;
                }
                self.accept_repl_completion();
            }
        }
        true
    }

    fn complete_prompt_path(&mut self) {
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

    fn modal_key_action(&mut self, ctx: &mut dyn AppContext, key: KeyEvent) -> ModalKeyAction {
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

    fn cancel_active_text_drag(&mut self) -> bool {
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

    fn cancel_terminal_pointer_drags(&mut self) -> bool {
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
    fn cancel_active_drag(&mut self, ctx: &mut dyn AppContext) -> bool {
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

    fn handle_text_drag_mouse(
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

    fn update_terminal_pointer_feedback(&mut self, panel: PanelId, kind: Option<&'static str>) {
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

    fn handle_key(&mut self, ctx: &mut dyn AppContext, key: KeyEvent) {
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

    fn handle_mouse(&mut self, ctx: &mut dyn AppContext, m: MouseEvent) {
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
                if let Some(geom) = layout.panel_at(m.x, m.y) {
                    self.scroll_panel(geom.id, geom, m, delta);
                }
            }
            MouseKind::Up(MouseButton::Left)
            | MouseKind::Up(MouseButton::Right)
            | MouseKind::Up(MouseButton::Middle) => {
                ctx.reset_cursor();
            }
            MouseKind::ScrollLeft | MouseKind::ScrollRight => {}
            MouseKind::Drag(_) => {}
        }
    }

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

    fn ipc_panel_buffer(&self, id: PanelId) -> Option<&LogicalBuffer> {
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

    fn ipc_panel_buffer_mut(&mut self, id: PanelId) -> Option<&mut LogicalBuffer> {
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

    fn apply_composition(&mut self, text: Option<String>) {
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

    fn handle_files_dropped(&mut self, paths: Vec<PathBuf>) {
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

    fn persist_layout(&mut self, ctx: &mut dyn AppContext) {
        let data = self.workspace.serialize_persistence();
        if self.last_saved_layout.as_deref() != Some(data.as_str()) {
            let encoded = crate::workspace::hex_encode(&data);
            ctx.set_state_value("layout", encoded);
            self.last_saved_layout = Some(data);
            self.pending_autosave = true;
            self.flush_autosave(false);
        }
    }

    fn directory_path_segment_at(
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

    fn directory_entry_at(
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

    fn update_directory_path_hover(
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

    fn update_directory_entry_hover(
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

    fn update_list_hover(&mut self, layout: &WorkspaceLayout, m: MouseEvent) {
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

    fn clear_directory_hover(&mut self) {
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
        self.hover_hint = None;
    }

    fn update_hover_cursor(
        &mut self,
        ctx: &mut dyn AppContext,
        layout: &WorkspaceLayout,
        m: MouseEvent,
    ) {
        self.hovered_panel = layout.panel_at(m.x, m.y).map(|geom| geom.id);
        self.hover_hint = None;
        let path_hit = self.directory_path_segment_at(layout, m.x, m.y);
        self.update_directory_path_hover(layout, path_hit);
        let entry_hit = self.directory_entry_at(layout, m.x, m.y);
        self.update_directory_entry_hover(layout, entry_hit);
        self.update_list_hover(layout, m);
        if layout.grip_at(m.x, m.y).is_some() {
            self.hover_hint = Some(
                "Panel █ — left-drag: move/resize · right-drag: swap · both: equalize · Esc cancels"
                    .into(),
            );
            ctx.set_cursor(PointerShape::ResizeVertical);
            return;
        }
        if layout.column_grip_at(m.x, m.y).is_some() {
            self.hover_hint = Some(
                "Column █ — left-drag: resize · right-drag: reorder · both: equalize · Esc cancels"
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
        if self.scrollbar_target_at(layout, m.x, m.fy()).is_some() {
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

    fn scrollbar_target_at(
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

    fn scroll_buffer_mut(&mut self, drag: &ScrollDragState) -> Option<&mut LogicalBuffer> {
        let panel = self.workspace.panel_mut(drag.panel)?;
        match (&mut panel.content, drag.target) {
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

    fn scroll_panel(&mut self, _pid: PanelId, geom: PanelGeometry, m: MouseEvent, delta: i32) {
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

    fn file_drop_target(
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

    fn gesture_operation_label(gesture: DragGesture) -> &'static str {
        match gesture {
            DragGesture::Left => "MOVE — deletes source after transfer",
            DragGesture::Right => "COPY",
            DragGesture::Both => "LINK (creates links)",
            DragGesture::Middle => "OPEN",
        }
    }

    fn gesture_tone(gesture: DragGesture) -> DragTone {
        match gesture {
            DragGesture::Left => DragTone::Danger,
            DragGesture::Right => DragTone::Focus,
            DragGesture::Both => DragTone::Success,
            DragGesture::Middle => DragTone::Info,
        }
    }

    fn update_file_drag(&mut self, layout: &WorkspaceLayout, m: MouseEvent) {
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

    fn finish_file_drag(&mut self, layout: &WorkspaceLayout, m: MouseEvent) {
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

    fn drag_tone_color(palette: &ThemePalette, tone: DragTone) -> Color {
        match tone {
            DragTone::Focus => palette.accent,
            DragTone::Info => palette.info,
            DragTone::Success => palette.success,
            DragTone::Warning => palette.warning,
            DragTone::Danger => palette.error,
        }
    }

    fn draw_drag_feedback(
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

    fn focused_selection_count(&self) -> usize {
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

    fn quote_path_for_shell(path: &Path) -> String {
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

    fn open_paths_in_column(&mut self, column: ColumnId, sources: Vec<PathBuf>) {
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

    fn open_paths_at_panel(&mut self, panel: PanelId, sources: Vec<PathBuf>) {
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

    fn handle_panel_mouse(&mut self, ctx: &mut dyn AppContext, geom: PanelGeometry, m: MouseEvent) {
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

    fn set_drag_feedback(&mut self, message: String, anchor: DragAnchor, tone: DragTone) {
        self.set_status(message.clone());
        self.drag_feedback = Some(DragFeedback {
            message,
            anchor,
            tone,
        });
        self.hover_hint = None;
    }

    fn panel_title(&self, id: PanelId) -> String {
        self.workspace
            .panel(id)
            .map(|panel| panel.title())
            .unwrap_or_else(|| "panel".into())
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
        let title = self.panel_title(geom.id);
        let message = format!(
            "MOVE PANEL '{title}' — drag to reorder/resize · release to apply · Esc cancels"
        );
        self.set_drag_feedback(message, DragAnchor::Panel(geom.id), DragTone::Focus);
    }

    fn begin_panel_swap(&mut self, geom: PanelGeometry, layout: &WorkspaceLayout, m: MouseEvent) {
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

    fn begin_panel_balance(&mut self, geom: PanelGeometry, layout: &WorkspaceLayout) {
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

    fn preview_column_move(&mut self, column: ColumnId, start_geometry: &WorkspaceLayout, x: u16) {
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

    fn preview_panel_swap(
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

    fn handle_drag_mouse(&mut self, ctx: &mut dyn AppContext, m: MouseEvent) {
        let gesture = self.drag_gesture();
        let release_all = self.drag_buttons_released();
        let Some(mut drag) = self.drag.take() else {
            return;
        };
        match &mut drag {
            DragState::ColumnResize {
                index,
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
                self.workspace
                    .resize_panel_boundary(source_column, source_index, delta);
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

    fn handle_paste(&mut self, ctx: &mut dyn AppContext, text: String) {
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

fn fit_line(text: &str, width: usize) -> String {
    if width == 0 {
        return String::new();
    }
    if text.chars().count() <= width {
        return text.to_string();
    }
    if width == 1 {
        return "…".into();
    }
    let mut fitted: String = text.chars().take(width - 1).collect();
    fitted.push('…');
    fitted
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
    let (yes, _, no) = confirm_button_rects(mrect, false);
    (mrect, yes, no)
}

fn confirm_button_rects(mrect: Rect, allow_skip: bool) -> (Rect, Option<Rect>, Rect) {
    let y = mrect
        .y
        .saturating_add(6)
        .min(mrect.bottom().saturating_sub(1));
    let x = mrect.x.saturating_add(3);
    let available = mrect.w.saturating_sub(6);
    let yes_w = if allow_skip { 11 } else { 7 }.min(available);
    let yes = Rect::new(x, y, yes_w, 1);
    if allow_skip {
        let skip_x = yes.right().saturating_add(2);
        let skip_w = 6.min(available.saturating_sub(yes_w.saturating_add(2)));
        let skip = Rect::new(skip_x, y, skip_w, 1);
        let no_x = skip.right().saturating_add(2);
        let no_w = 8.min(
            available.saturating_sub(
                yes_w
                    .saturating_add(2)
                    .saturating_add(skip_w)
                    .saturating_add(2),
            ),
        );
        let no = Rect::new(no_x, y, no_w, 1);
        (yes, Some(skip), no)
    } else {
        let no_x = yes.right().saturating_add(2);
        let no_w = 10.min(available.saturating_sub(yes_w.saturating_add(2)));
        let no = Rect::new(no_x, y, no_w, 1);
        (yes, None, no)
    }
}

fn is_scheme_symbol_char(ch: char) -> bool {
    ch.is_alphanumeric() || "!$%&*+-./:<=>?@^_~".contains(ch)
}

fn repl_input_height(input: &LogicalBuffer, content: Rect) -> u16 {
    if content.h == 0 {
        return 0;
    }
    let needed = input.wrapped_line_count(content.w).max(1) as u16;
    // Keep at least one output row when the panel has room for it.
    let max_h = if content.h > 1 {
        content.h.saturating_sub(1).max(1)
    } else {
        content.h
    };
    needed.min(max_h).min(content.h)
}

fn repl_completion_layout(
    content: Rect,
    item_count: usize,
    selected: usize,
) -> Option<(Rect, usize, usize)> {
    if item_count == 0 || content.h < 4 || content.w < 8 {
        return None;
    }
    let max_rows = usize::from(content.h.saturating_sub(3)).min(8);
    if max_rows == 0 {
        return None;
    }
    let rows = item_count.min(max_rows);
    let height = rows as u16 + 2;
    let width = content.w.saturating_sub(2).min(52);
    if width < 4 {
        return None;
    }
    let input_y = content.bottom().saturating_sub(1);
    let y = input_y.saturating_sub(height);
    let rect = Rect::new(content.x.saturating_add(2), y, width, height);
    let max_start = item_count.saturating_sub(rows);
    let start = selected.saturating_sub(rows / 2).min(max_start);
    Some((rect, rows, start))
}

fn command_completion_layout(
    bar: Rect,
    width: u16,
    height: u16,
    item_count: usize,
    selected: usize,
) -> Option<(Rect, usize, usize)> {
    if item_count == 0 || bar.is_empty() || width < 8 || height < 4 {
        return None;
    }
    let rows = item_count.min(8);
    let popup_h = rows as u16 + 2;
    let max_w = width.saturating_sub(2).max(8);
    let desired = bar.w.saturating_sub(2).clamp(12, 52);
    let popup_w = desired.min(max_w).max(8);
    let max_x = width.saturating_sub(popup_w);
    let x = bar.x.saturating_add(1).min(max_x);
    let below = bar.bottom();
    let y = if below.saturating_add(popup_h) <= height {
        below
    } else if bar.y >= popup_h {
        bar.y - popup_h
    } else {
        height.saturating_sub(popup_h)
    };
    let max_start = item_count.saturating_sub(rows);
    let start = selected.saturating_sub(rows / 2).min(max_start);
    Some((Rect::new(x, y, popup_w, popup_h), rows, start))
}

#[allow(clippy::too_many_arguments)]
fn draw_completion_items(
    view: &mut View<'_>,
    rect: Rect,
    rows: usize,
    start: usize,
    items: &[String],
    selected_item: usize,
    prefix: &str,
    p: &canvat::ThemePalette,
) {
    let mut pop = view.region(rect);
    let area = Rect::new(0, 0, rect.w, rect.h);
    pop.fill_style(area, Style::new().fg(p.text).bg(p.popup));
    pop.outline(area, Line::thin(p.border));
    for row in 0..rows {
        let index = start + row;
        let Some(item) = items.get(index) else {
            break;
        };
        let selected = index == selected_item;
        let row_area = Rect::new(1, (row + 1) as u16, rect.w.saturating_sub(2), 1);
        let mut row_view = pop.region(row_area);
        if selected {
            row_view.fill_style(
                Rect::new(0, 0, row_area.w, 1),
                Style::new().fg(p.background).bg(p.primary),
            );
            row_view.print(
                1,
                0,
                item,
                Style::new().fg(p.background).bg(p.primary).bold(),
            );
        } else {
            let matched = fuzzy_match_indices(item, prefix)
                .map(|(_, indices)| indices)
                .unwrap_or_default();
            let mut used = 0u16;
            for (index, ch) in item.chars().enumerate() {
                let style = if matched.contains(&index) {
                    Style::new().fg(p.accent).bg(p.popup).bold()
                } else {
                    Style::new().fg(p.text).bg(p.popup)
                };
                let mut buf = [0u8; 4];
                let text = ch.encode_utf8(&mut buf);
                used =
                    used.saturating_add(row_view.print(1u16.saturating_add(used), 0, text, style));
            }
        }
    }
}

fn draw_command_completion_popup(
    view: &mut View<'_>,
    bar: Rect,
    width: u16,
    height: u16,
    comp: &CommandCompletion,
    p: &canvat::ThemePalette,
) {
    let Some((rect, rows, start)) =
        command_completion_layout(bar, width, height, comp.items.len(), comp.selected)
    else {
        return;
    };
    draw_completion_items(
        view,
        rect,
        rows,
        start,
        &comp.items,
        comp.selected,
        &comp.prefix,
        p,
    );
}

fn draw_repl_completion_popup(
    view: &mut View<'_>,
    content: Rect,
    comp: &ReplCompletion,
    p: &canvat::ThemePalette,
) {
    let Some((rect, rows, start)) =
        repl_completion_layout(content, comp.items.len(), comp.selected)
    else {
        return;
    };
    draw_completion_items(
        view,
        rect,
        rows,
        start,
        &comp.items,
        comp.selected,
        &comp.prefix,
        p,
    );
}

fn is_interactive_shell_command(line: &str) -> bool {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return false;
    }
    let first = if let Some(rest) = trimmed.strip_prefix('"') {
        rest.split('"').next().unwrap_or(rest)
    } else {
        trimmed.split_whitespace().next().unwrap_or(trimmed)
    };
    let stem = Path::new(first)
        .file_stem()
        .and_then(|name| name.to_str())
        .unwrap_or(first)
        .to_ascii_lowercase();
    if !matches!(
        stem.as_str(),
        "pwsh" | "powershell" | "cmd" | "bash" | "sh" | "zsh" | "fish" | "wsl"
    ) {
        return false;
    }
    let lower = format!(" {} ", trimmed.to_ascii_lowercase());
    let non_interactive = [
        " -command ",
        " -c ",
        " -file ",
        " /c ",
        " /k ",
        " -encodedcommand ",
    ];
    !non_interactive.iter().any(|flag| lower.contains(flag))
}

fn expand_path_with(input: &str, lookup: &impl Fn(&str) -> Option<String>) -> String {
    let chars: Vec<char> = input.chars().collect();
    let mut out = String::with_capacity(input.len());
    let mut index = 0usize;
    while index < chars.len() {
        let ch = chars[index];
        if ch == '%' {
            if let Some(end) = (index + 1..chars.len()).find(|&i| chars[i] == '%')
                && end > index + 1
            {
                let name: String = chars[index + 1..end].iter().collect();
                if let Some(value) = lookup(&name) {
                    out.push_str(&value);
                    index = end + 1;
                    continue;
                }
            }
            out.push(ch);
            index += 1;
        } else if ch == '$' {
            if index + 1 < chars.len() && chars[index + 1] == '{' {
                if let Some(close) = (index + 2..chars.len()).find(|&i| chars[i] == '}') {
                    let name: String = chars[index + 2..close].iter().collect();
                    if let Some(value) = lookup(&name) {
                        out.push_str(&value);
                        index = close + 1;
                        continue;
                    }
                }
            } else {
                let mut end = index + 1;
                while end < chars.len() && (chars[end].is_ascii_alphanumeric() || chars[end] == '_')
                {
                    end += 1;
                }
                if end > index + 1 {
                    let name: String = chars[index + 1..end].iter().collect();
                    if let Some(value) = lookup(&name) {
                        out.push_str(&value);
                        index = end;
                        continue;
                    }
                }
            }
            out.push(ch);
            index += 1;
        } else {
            out.push(ch);
            index += 1;
        }
    }
    let home = || lookup("HOME").or_else(|| lookup("USERPROFILE"));
    if out == "~" {
        if let Some(home) = home() {
            return home;
        }
    } else if let Some(rest) = out.strip_prefix("~/").or_else(|| out.strip_prefix("~\\"))
        && let Some(mut home) = home()
    {
        if !home.ends_with('/') && !home.ends_with('\\') {
            home.push(std::path::MAIN_SEPARATOR);
        }
        home.push_str(rest);
        return home;
    }
    out
}

fn expand_path(input: &str) -> String {
    expand_path_with(input, &|name| std::env::var(name).ok())
}

fn resolve_path(input: &str, base: Option<&Path>) -> PathBuf {
    let cleaned = input.trim().trim_matches('"');
    let path = PathBuf::from(expand_path(cleaned));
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

fn path_is_absolute_like(path: &str) -> bool {
    if Path::new(path).is_absolute() {
        return true;
    }
    let bytes = path.as_bytes();
    cfg!(windows) && bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

fn complete_path_candidates(input: &str, base: &Path) -> Vec<String> {
    let expanded = expand_path(input.trim());
    let trailing_sep = expanded.ends_with('/') || expanded.ends_with('\\');
    let sep_index = expanded.rfind(['/', '\\']);
    let (display_parent, leaf) = if trailing_sep {
        (expanded.clone(), String::new())
    } else if let Some(index) = sep_index {
        (
            expanded[..=index].to_string(),
            expanded[index + 1..].to_string(),
        )
    } else {
        (String::new(), expanded.clone())
    };
    let lookup_dir = if path_is_absolute_like(&expanded) {
        if trailing_sep {
            PathBuf::from(&expanded)
        } else if let Some(index) = sep_index {
            PathBuf::from(&expanded[..=index])
        } else {
            PathBuf::from(&expanded)
        }
    } else if display_parent.is_empty() {
        base.to_path_buf()
    } else {
        base.join(&display_parent)
    };
    let Ok(entries) = std::fs::read_dir(&lookup_dir) else {
        return Vec::new();
    };
    let needle = leaf.to_lowercase();
    let sep = if display_parent.contains('/') && !display_parent.contains('\\') {
        '/'
    } else {
        std::path::MAIN_SEPARATOR
    };
    let mut candidates = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if !name.to_lowercase().starts_with(&needle) {
            continue;
        }
        let mut candidate = format!("{display_parent}{name}");
        let is_dir = entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false);
        if is_dir {
            candidate.push(sep);
        }
        candidates.push(candidate);
    }
    candidates.sort_by(|a, b| natural_path_cmp(a, b));
    candidates
}

fn natural_path_cmp(left: &str, right: &str) -> Ordering {
    let mut left_chars = left.chars().peekable();
    let mut right_chars = right.chars().peekable();
    loop {
        match (left_chars.peek().copied(), right_chars.peek().copied()) {
            (Some(a), Some(b)) if a.is_ascii_digit() && b.is_ascii_digit() => {
                let mut a_digits = String::new();
                while let Some(&ch) = left_chars.peek() {
                    if !ch.is_ascii_digit() {
                        break;
                    }
                    a_digits.push(ch);
                    left_chars.next();
                }
                let mut b_digits = String::new();
                while let Some(&ch) = right_chars.peek() {
                    if !ch.is_ascii_digit() {
                        break;
                    }
                    b_digits.push(ch);
                    right_chars.next();
                }
                let a_trim = a_digits.trim_start_matches('0');
                let b_trim = b_digits.trim_start_matches('0');
                let ordering = a_trim
                    .len()
                    .cmp(&b_trim.len())
                    .then_with(|| a_trim.cmp(b_trim));
                if ordering != Ordering::Equal {
                    return ordering;
                }
            }
            (Some(a), Some(b)) => {
                let af = a.to_lowercase().next().unwrap_or(a);
                let bf = b.to_lowercase().next().unwrap_or(b);
                let ordering = af.cmp(&bf);
                if ordering != Ordering::Equal {
                    return ordering;
                }
                left_chars.next();
                right_chars.next();
            }
            (Some(_), None) => return Ordering::Greater,
            (None, Some(_)) => return Ordering::Less,
            (None, None) => return Ordering::Equal,
        }
    }
}

fn longest_common_prefix(candidates: &[String]) -> String {
    let Some(first) = candidates.first() else {
        return String::new();
    };
    let mut prefix: Vec<char> = first.chars().collect();
    for candidate in &candidates[1..] {
        let chars: Vec<char> = candidate.chars().collect();
        let mut len = 0usize;
        while len < prefix.len() && len < chars.len() && prefix[len] == chars[len] {
            len += 1;
        }
        prefix.truncate(len);
        if prefix.is_empty() {
            break;
        }
    }
    prefix.into_iter().collect()
}

fn prompt_completion_context(
    purpose: &PromptPurpose,
    workspace: &Workspace,
) -> Option<(PathBuf, bool)> {
    match purpose {
        PromptPurpose::CopyTo { base_dir, .. } => Some((base_dir.clone(), false)),
        PromptPurpose::Rename { path } => {
            Some((path.parent().unwrap_or(Path::new(".")).to_path_buf(), false))
        }
        PromptPurpose::RenamePlanTarget { panel, index } => {
            let target = workspace
                .panel(*panel)
                .and_then(|panel| match &panel.content {
                    PanelContent::OperationPlan(plan) => plan
                        .plan
                        .entries
                        .get(*index)
                        .and_then(|entry| entry.target.clone()),
                    _ => None,
                })?;
            Some((
                target.parent().unwrap_or(Path::new(".")).to_path_buf(),
                false,
            ))
        }
        PromptPurpose::Mkdir { dir, .. } | PromptPurpose::NewFile { dir, .. } => {
            Some((dir.clone(), false))
        }
        PromptPurpose::SaveEditorAs { base_dir, .. } => Some((base_dir.clone(), false)),
        PromptPurpose::NavigatePath { panel } => {
            let base = workspace
                .panel(*panel)
                .and_then(|panel| match &panel.content {
                    PanelContent::Directory(dir) => Some(dir.path.clone()),
                    _ => None,
                })
                .or_else(|| std::env::current_dir().ok())
                .unwrap_or_else(|| PathBuf::from("."));
            Some((base, false))
        }
        PromptPurpose::AddToFileSet { base_dir, .. }
        | PromptPurpose::FileSetCombine { base_dir, .. } => Some((base_dir.clone(), true)),
        PromptPurpose::ExportFileSet { base_dir, .. } => Some((base_dir.clone(), false)),
        _ => None,
    }
}

impl EngawaApp {
    /// Drive the full application event pipeline with any [`AppContext`].
    pub fn handle_event(&mut self, ctx: &mut dyn AppContext, event: Event) {
        self.ticks = ctx.ticks();
        self.last_snapshot_width = ctx.width();
        self.last_snapshot_height = ctx.height();
        if !self.initialized {
            let handle = ctx.repaint_handle();
            self.repaint = Some(handle.clone());
            self.scheme.set_repaint_handle(handle.clone());
            self.tasks.set_repaint_handle(handle.clone());
            self.initialized = true;
            if let Some(encoded) = ctx.state_value("layout")
                && let Some(data) = crate::workspace::hex_decode(&encoded)
                && self
                    .workspace
                    .restore_persistence_with(&data, Some(handle.clone()))
            {
                self.last_saved_layout = Some(data);
            }
            if let Some(encoded) = ctx.state_value("operations")
                && let Some(data) = crate::workspace::hex_decode(&encoded)
            {
                self.operations = parse_operations(&data);
                self.last_saved_operations = Some(data);
            }
            self.workspace.set_repaint_handle(handle);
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
                self.cancel_active_drag(ctx);
                self.mouse_buttons = 0;
                self.drag_feedback = None;
                self.hover_hint = None;
                self.hovered_panel = None;
                self.clear_directory_hover();
                self.apply_composition(None);
                ctx.reset_cursor();
            }
            Event::CloseRequested => {
                self.flush_autosave(true);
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
                        allow_skip: false,
                    });
                }
            }
            Event::Composition(text) => self.apply_composition(text),
            Event::FilesDropped(paths) => self.handle_files_dropped(paths),
        }
        self.flush_pending_clipboards(ctx);
        self.refresh_command_annotations();
        self.persist_layout(ctx);
        self.persist_operation_journal(ctx);
    }

    pub fn new_headless(start_dir: impl AsRef<Path>) -> Self {
        let workspace = Workspace::new(start_dir);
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
            status: "Ready. Headless session.".into(),
            mode: CommandMode::Use,
            modal: None,
            drag: None,
            drag_feedback: None,
            hovered_panel: None,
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
            last_snapshot_width: 120,
            last_snapshot_height: 36,
        }
    }

    pub fn status_text(&self) -> &str {
        &self.status
    }

    pub fn workspace_ref(&self) -> &Workspace {
        &self.workspace
    }

    pub fn workspace_mut(&mut self) -> &mut Workspace {
        &mut self.workspace
    }

    pub fn is_command_defined(&self, name: &str) -> bool {
        self.defined.contains(name)
    }

    pub fn snapshot_json(&self) -> String {
        let mut out = String::new();
        out.push('{');
        out.push_str(&format!(
            "\"width\":{},\"height\":{},\"ticks\":{},\"mode\":\"{}\",\"status\":\"{}\"",
            self.last_snapshot_width,
            self.last_snapshot_height,
            self.ticks,
            match self.mode {
                CommandMode::Edit => "edit",
                CommandMode::Use => "use",
            },
            json_escape(&self.status),
        ));
        out.push_str(&format!(
            ",\"modal\":{},\"focus_panel\":{}",
            self.modal.is_some(),
            self.workspace
                .focus_panel
                .map(|id| id.0.to_string())
                .unwrap_or_else(|| "null".into())
        ));
        out.push_str(",\"panels\":[");
        let mut first = true;
        for column in &self.workspace.columns {
            for panel in &column.panels {
                if !first {
                    out.push(',');
                }
                first = false;
                let path = panel
                    .path_for_context()
                    .map(|value| format!("\"{}\"", json_escape(&value)))
                    .unwrap_or_else(|| "null".into());
                let entries = match &panel.content {
                    PanelContent::Directory(dir) => dir.entries.len(),
                    PanelContent::FileSet(file_set) => file_set.len(),
                    PanelContent::Search(search) => search.visible_result_count(),
                    PanelContent::Help(help) => help.entries.len(),
                    PanelContent::Properties(properties) => properties.paths.len(),
                    PanelContent::Compare(compare) => compare.entries.len(),
                    PanelContent::OperationPlan(plan) => plan.len(),
                    _ => 0,
                };
                out.push_str(&format!(
                    "{{\"id\":{},\"kind\":\"{}\",\"title\":\"{}\",\"path\":{},\"entries\":{}}}",
                    panel.id.0,
                    panel.kind_name(),
                    json_escape(&panel.title()),
                    path,
                    entries
                ));
            }
        }
        out.push_str("]}");
        out
    }

    pub fn set_snapshot_size(&mut self, width: u16, height: u16) {
        self.last_snapshot_width = width;
        self.last_snapshot_height = height;
    }
}

fn json_escape(text: &str) -> String {
    let mut out = String::new();
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            ch if ch.is_control() => out.push_str(&format!("\\u{:04x}", ch as u32)),
            ch => out.push(ch),
        }
    }
    out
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
                view.print(
                    col_geom.grip.x,
                    col_geom.grip.y,
                    "█",
                    Style::new().fg(p.accent).bg(p.status_bar).bold(),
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
                let hovered = !focused && self.hovered_panel == Some(panel_geom.id);
                let cmd_focused = mode == CommandMode::Edit
                    && self.workspace.focus_command == Some(CommandTarget::Panel(panel_geom.id));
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
            row0.contains("col tasks help"),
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
        let mut bars: Vec<String> = vec![app.workspace.global_command.text().to_string()];
        for col in &mut app.workspace.columns {
            bars.push(col.command.text().to_string());
            for panel in &mut col.panels {
                bars.push(panel.command.text().to_string());
            }
        }
        // Also check every panel kind default bar text.
        for kind in [
            "directory",
            "editor",
            "repl",
            "tasks",
            "search",
            "fileset",
            "help",
            "output",
            "preview",
            "properties",
            "compare",
            "operation-plan",
            "terminal",
        ] {
            let mut buf = LogicalBuffer::editable(true);
            let default = match kind {
                "directory" => "view find mkdir cp mv ren rm close",
                "editor" => "save find close",
                "repl" => "stop clear close",
                "tasks" => "pause cancel clear close",
                "search" => "find view filter collect close",
                "fileset" => "add remove cp mv ren close",
                "help" => "filter clear close",
                "preview" => "pin follow close",
                "properties" => "props close",
                "compare" => "next prev left right sync",
                "operation-plan" => "apply skip overwrite rename cancel",
                "terminal" => "clear close",
                _ => "close",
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
                    token.name.chars().count() <= 10,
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
        // Executable command names render as plain text; only unknown tokens
        // keep a quiet error color.
        assert_eq!(spans.len(), 1);
        assert_eq!(spans[0].style.fg, p.error);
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
        assert_eq!(app.workspace.global_command.spans().len(), 1);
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
    fn file_drag_gestures_map_to_move_copy_link_and_open() {
        assert_eq!(DragGesture::Left.verb(), "move");
        assert_eq!(DragGesture::Right.verb(), "copy");
        assert_eq!(DragGesture::Both.verb(), "link");
        assert_eq!(DragGesture::Middle.verb(), "open");
    }

    #[test]
    fn breadcrumb_segment_is_a_drop_target_inside_the_source_panel() {
        let mut app = EngawaApp::new();
        let panel_id = app.workspace.columns[0].panels[0].id;
        let mut screen = Buffer::new(120, 30);
        let mut view = screen.view();
        app.draw(&mut view);
        let layout = app.workspace.layout(120, 30, 0);
        let geom = layout.panel(panel_id).unwrap();
        let (start, expected) = match &app.workspace.panel(panel_id).unwrap().content {
            PanelContent::Directory(dir) => {
                let segment = dir.path_segments.first().unwrap();
                (segment.start, segment.path.clone())
            }
            _ => panic!("expected directory panel"),
        };
        let m = MouseEvent {
            x: geom.content.x + start as u16,
            y: geom.content.y,
            x_frac: 0,
            y_frac: 0,
            kind: MouseKind::Move,
            clicks: 0,
            ctrl: false,
            alt: false,
            shift: false,
            wheel_x: 0,
            wheel_y: 0,
        };
        app.file_drag = Some(FileDragState {
            source_panel: panel_id,
            sources: vec![expected.clone()],
            hover_drop: None,
            gesture: DragGesture::Left,
        });
        assert_eq!(
            app.file_drop_target(&layout, m, DragGesture::Left, Some(panel_id)),
            Some(FileDropTarget::Transfer {
                panel: panel_id,
                path: expected
            })
        );
    }

    #[test]
    fn panel_drag_preview_resizes_stack_within_same_slot() {
        let mut app = EngawaApp::new();
        let left = app.workspace.columns[0].id;
        let second = app.workspace.add_repl_panel(Some(left));
        let before = app.workspace.column_panel_weights(left);
        assert_eq!(before.len(), 2);
        let layout = app.workspace.layout(120, 34, 0);
        let snapshot = app.workspace.snapshot_layout();
        let geom = layout.panel(second).unwrap();
        let start_y = geom.grip.y;
        assert!(before[1] > 5);
        app.preview_panel_drag(
            second,
            left,
            1,
            (geom.grip.x, start_y),
            &snapshot,
            &layout,
            (geom.grip.x, start_y + 4),
        );
        let after = app.workspace.column_panel_weights(left);
        assert_eq!(after[0], before[0] + 4);
        assert_eq!(after[1], before[1] - 4);
        assert_eq!(app.workspace.panel_location(second), Some((0, 1)));
    }

    #[test]
    fn compact_grid_enter_opens_selected_directory() {
        let base = temp_base("compact-enter");
        let inner = base.join("inner");
        std::fs::create_dir_all(&inner).unwrap();
        std::fs::write(base.join("file.txt"), b"x").unwrap();
        let mut app = EngawaApp::new();
        app.workspace = Workspace::new(&base);
        let pid = app.workspace.columns[0].panels[0].id;
        if let Some(panel) = app.workspace.panel_mut(pid)
            && let PanelContent::Directory(dir) = &mut panel.content
        {
            dir.click_row(0, false, false);
            assert_eq!(dir.cursor_entry().unwrap().name, "inner");
        }
        app.open_directory_cursor(pid).unwrap();
        if let Some(panel) = app.workspace.panel(pid)
            && let PanelContent::Directory(dir) = &panel.content
        {
            assert_eq!(dir.path, inner);
        }
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn drag_drop_classifies_transfer_open_column_and_global_targets() {
        let base = temp_base("drop-targets");
        let inner = base.join("inner");
        std::fs::create_dir_all(&inner).unwrap();
        std::fs::write(base.join("note.txt"), b"hello").unwrap();
        let mut app = EngawaApp::new();
        app.workspace = Workspace::new(&base);
        let layout = app.workspace.layout(120, 30, 0);
        let dir_panel = app.workspace.columns[0].panels[0].id;
        let geom = layout.panel(dir_panel).unwrap();
        let mouse = |x, y, kind| MouseEvent {
            x,
            y,
            x_frac: 0,
            y_frac: 0,
            kind,
            clicks: 0,
            ctrl: false,
            alt: false,
            shift: false,
            wheel_x: 0,
            wheel_y: 0,
        };
        // Directory body transfers; header opens in place.
        let body = mouse(geom.content.x + 1, geom.content.y + 2, MouseKind::Move);
        assert!(matches!(
            app.file_drop_target(&layout, body, DragGesture::Left, Some(PanelId(999))),
            Some(FileDropTarget::Transfer { .. })
        ));
        let header = mouse(geom.rect.x + 1, geom.header.y, MouseKind::Move);
        assert_eq!(
            app.file_drop_target(&layout, header, DragGesture::Left, Some(dir_panel)),
            Some(FileDropTarget::OpenPanel { panel: dir_panel })
        );
        // Middle-dragging anywhere on a panel opens there.
        assert_eq!(
            app.file_drop_target(&layout, body, DragGesture::Middle, Some(dir_panel)),
            Some(FileDropTarget::OpenPanel { panel: dir_panel })
        );
        // Empty column opens in that column; global bar opens in active column.
        let right = layout.columns[1].rect;
        let empty_col = mouse(right.x + 2, right.y + 2, MouseKind::Move);
        let right_id = app.workspace.columns[1].id;
        assert_eq!(
            app.file_drop_target(&layout, empty_col, DragGesture::Left, Some(dir_panel)),
            Some(FileDropTarget::OpenColumn { column: right_id })
        );
        let global = mouse(1, 0, MouseKind::Move);
        assert_eq!(
            app.file_drop_target(&layout, global, DragGesture::Left, Some(dir_panel)),
            Some(FileDropTarget::OpenActiveColumn)
        );
        // Drop on the panel header opens the file as an editor in that column.
        let source = base.join("note.txt");
        app.file_drag = Some(FileDragState {
            source_panel: dir_panel,
            sources: vec![source.clone()],
            hover_drop: None,
            gesture: DragGesture::Left,
        });
        let panels_before = app.workspace.columns[0].panels.len();
        app.finish_file_drag(&layout, header);
        assert_eq!(app.workspace.columns[0].panels.len(), panels_before + 1);
        assert!(app.workspace.columns[0].panels.iter().any(|panel| {
            matches!(&panel.content, PanelContent::Editor(editor) if editor.path.as_deref() == Some(source.as_path()))
        }));
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn command_bar_edit_mode_has_fuzzy_completion() {
        let mut app = EngawaApp::new();
        app.mode = CommandMode::Edit;
        app.workspace.focus_command = Some(CommandTarget::Global);
        app.workspace.global_command.set_text("col r");
        let len = app.workspace.global_command.text().chars().count();
        app.workspace.global_command.set_cursor(len);
        app.refresh_command_completion(false);
        let comp = app
            .command_completion
            .as_ref()
            .expect("command completion popup");
        assert!(
            comp.items.iter().any(|item| item == "run"),
            "{:?}",
            comp.items
        );
        let run_index = comp.items.iter().position(|item| item == "run").unwrap();
        app.command_completion.as_mut().unwrap().selected = run_index;
        app.accept_command_completion();
        assert_eq!(app.workspace.global_command.text(), "col run");
    }

    #[test]
    fn keyboard_inline_rename_preview_panel_cycle_and_autosave() {
        let base = temp_base("ux");
        let note = base.join("old.txt");
        std::fs::write(&note, b"preview body").unwrap();
        let mut app = EngawaApp::new();
        app.workspace = Workspace::new(&base);
        let pid = app.workspace.columns[0].panels[0].id;
        // Inline rename.
        app.begin_inline_rename(pid);
        if let Some(rename) = app.inline_rename.as_mut() {
            rename.input.set_text("new.txt");
        }
        app.commit_inline_rename();
        assert!(base.join("new.txt").is_file());
        // Quick preview opens an output panel.
        app.preview_cursor_entry(pid);
        assert!(app.workspace.columns.iter().flat_map(|c| c.panels.iter()).any(|panel| {
            matches!(&panel.content, PanelContent::Output(out) if out.title.contains("Preview") && out.buffer.text().contains("preview body"))
        }));
        // Tab cycling between panels.
        let ids: Vec<PanelId> = app
            .workspace
            .columns
            .iter()
            .flat_map(|c| c.panels.iter().map(|p| p.id))
            .collect();
        app.workspace.focus_panel = Some(ids[0]);
        app.cycle_focus_panel(false);
        assert_eq!(app.workspace.focus_panel, Some(ids[1 % ids.len()]));
        app.cycle_focus_panel(true);
        assert_eq!(app.workspace.focus_panel, Some(ids[0]));
        // Debounced autosave writes the layout key immediately on force.
        let state = base.join("state.txt");
        app.set_state_path(state.clone());
        app.last_saved_layout = Some("engawa-layout-v1".into());
        app.pending_autosave = true;
        app.flush_autosave(true);
        let loaded = canvat::PersistedState::load(&state);
        assert!(loaded.value("layout").is_some());
        let _ = std::fs::remove_dir_all(base);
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

    fn temp_base(label: &str) -> PathBuf {
        let base = std::env::temp_dir().join(format!(
            "engawa-app-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&base).unwrap();
        base
    }

    #[test]
    fn file_set_collects_drops_search_results_and_directory_selection() {
        let base = temp_base("fileset-drop");
        let dir_a = base.join("a");
        let dir_b = base.join("b");
        std::fs::create_dir_all(&dir_a).unwrap();
        std::fs::create_dir_all(&dir_b).unwrap();
        let file_a = dir_a.join("alpha.txt");
        let file_b = dir_b.join("beta.txt");
        std::fs::write(&file_a, b"a").unwrap();
        std::fs::write(&file_b, b"b").unwrap();

        let mut app = EngawaApp::new();
        app.workspace = Workspace::new(&dir_a);
        let dir_panel = app.workspace.columns[0].panels[0].id;
        let right = app.workspace.columns[1].id;
        let file_set = app.workspace.add_file_set_panel(Some(right), Vec::new());
        let layout = app.workspace.layout(120, 34, 0);
        let geom = layout.panel(file_set).unwrap();
        let drop = MouseEvent {
            x: geom.content.x + 1,
            y: geom.content.y + 1,
            x_frac: 0,
            y_frac: 0,
            kind: MouseKind::Up(MouseButton::Left),
            clicks: 0,
            ctrl: false,
            alt: false,
            shift: false,
            wheel_x: 0,
            wheel_y: 0,
        };
        assert_eq!(
            app.file_drop_target(&layout, drop, DragGesture::Left, Some(dir_panel)),
            Some(FileDropTarget::AddToFileSet { panel: file_set })
        );
        app.file_drag = Some(FileDragState {
            source_panel: dir_panel,
            sources: vec![file_a.clone()],
            hover_drop: None,
            gesture: DragGesture::Left,
        });
        app.finish_file_drag(&layout, drop);
        // Dropping from a second directory appends to the same set.
        app.file_drag = Some(FileDragState {
            source_panel: PanelId(999),
            sources: vec![file_b.clone()],
            hover_drop: None,
            gesture: DragGesture::Right,
        });
        app.finish_file_drag(&layout, drop);
        // Duplicate drops are ignored.
        app.file_drag = Some(FileDragState {
            source_panel: PanelId(999),
            sources: vec![file_a.clone()],
            hover_drop: None,
            gesture: DragGesture::Left,
        });
        app.finish_file_drag(&layout, drop);
        match &app.workspace.panel(file_set).unwrap().content {
            PanelContent::FileSet(set) => {
                assert_eq!(set.paths, vec![file_a.clone(), file_b.clone()]);
            }
            _ => panic!("expected file set panel"),
        }

        // Search results convert into a new file set: without an explicit
        // selection only the cursor result is used; `all` widens the scope.
        let search = app.workspace.add_search_panel(Some(right), base.clone());
        if let Some(panel) = app.workspace.panel_mut(search)
            && let PanelContent::Search(search) = &mut panel.content
        {
            search.results = vec![file_a.clone(), file_b.clone()];
            search.done = true;
            search.rebuild();
        }
        let search_ctx = app.workspace.context_for_panel(search).unwrap();
        app.execute_action("fset", &search_ctx).unwrap();
        let from_search = app.workspace.focus_panel.unwrap();
        match &app.workspace.panel(from_search).unwrap().content {
            PanelContent::FileSet(set) => {
                assert_eq!(set.paths, vec![file_a.clone()]);
            }
            _ => panic!("expected file set from search cursor"),
        }
        app.execute_action("all", &search_ctx).unwrap();
        app.execute_action("fset", &search_ctx).unwrap();
        let from_search = app.workspace.focus_panel.unwrap();
        match &app.workspace.panel(from_search).unwrap().content {
            PanelContent::FileSet(set) => {
                assert_eq!(set.paths, vec![file_a.clone(), file_b.clone()]);
            }
            _ => panic!("expected file set from selected search results"),
        }

        // The directory panel's current selection also converts to a set.
        let dir_ctx = app.workspace.context_for_panel(dir_panel).unwrap();
        app.execute_action("fset", &dir_ctx).unwrap();
        let from_dir = app.workspace.focus_panel.unwrap();
        match &app.workspace.panel(from_dir).unwrap().content {
            PanelContent::FileSet(set) => {
                assert!(set.paths.contains(&file_a));
            }
            _ => panic!("expected file set from directory selection"),
        }
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn file_set_add_export_import_and_batch_rename_roundtrip() {
        let base = temp_base("fileset-ops");
        let alpha = base.join("alpha.txt");
        let beta = base.join("beta.txt");
        std::fs::write(&alpha, b"a").unwrap();
        std::fs::write(&beta, b"b").unwrap();
        let mut app = EngawaApp::new();
        app.workspace = Workspace::new(&base);
        let file_set = app.workspace.add_file_set_panel(None, vec![alpha.clone()]);
        app.workspace.focus_panel = Some(file_set);
        let context = app.workspace.context_for_panel(file_set).unwrap();
        let mut ctx = crate::headless::HeadlessContext::new(120, 34);

        app.execute_action("add", &context).unwrap();
        if let Some(Modal::Prompt { input, .. }) = app.modal.as_mut() {
            input.set_text(format!("{};{}", beta.display(), alpha.display()));
        }
        app.submit_prompt(&mut ctx);
        match &app.workspace.panel(file_set).unwrap().content {
            PanelContent::FileSet(set) => {
                assert_eq!(set.paths, vec![alpha.clone(), beta.clone()]);
            }
            _ => panic!("expected file set"),
        }

        let export_path = base.join("exported.fset");
        app.execute_action("export", &context).unwrap();
        if let Some(Modal::Prompt { input, .. }) = app.modal.as_mut() {
            input.set_text(export_path.display().to_string());
        }
        app.submit_prompt(&mut ctx);
        let exported = std::fs::read_to_string(&export_path).unwrap();
        assert!(exported.contains(&alpha.display().to_string()));
        assert!(exported.contains(&beta.display().to_string()));

        // Importing the exported .fset file through `add` restores the paths.
        let imported = app.workspace.add_file_set_panel(None, Vec::new());
        app.workspace.focus_panel = Some(imported);
        let imported_ctx = app.workspace.context_for_panel(imported).unwrap();
        app.execute_action("add", &imported_ctx).unwrap();
        if let Some(Modal::Prompt { input, .. }) = app.modal.as_mut() {
            input.set_text(export_path.display().to_string());
        }
        app.submit_prompt(&mut ctx);
        match &app.workspace.panel(imported).unwrap().content {
            PanelContent::FileSet(set) => {
                assert_eq!(set.paths, vec![alpha.clone(), beta.clone()]);
            }
            _ => panic!("expected imported file set"),
        }

        // Explicitly selecting the whole set makes `ren` batch-rename every
        // member and remap the set paths.
        app.execute_action("all", &context).unwrap();
        app.execute_action("ren", &context).unwrap();
        if let Some(Modal::Prompt { input, .. }) = app.modal.as_mut() {
            input.set_text("{name}_{n}{ext}");
        }
        app.submit_prompt(&mut ctx);
        assert!(matches!(app.modal, Some(Modal::Confirm { .. })));
        app.submit_confirm(&mut ctx, false);
        let alpha_renamed = base.join("alpha_1.txt");
        let beta_renamed = base.join("beta_2.txt");
        assert!(alpha_renamed.exists());
        assert!(beta_renamed.exists());
        match &app.workspace.panel(file_set).unwrap().content {
            PanelContent::FileSet(set) => {
                assert_eq!(set.paths, vec![alpha_renamed, beta_renamed]);
            }
            _ => panic!("expected file set"),
        }
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn file_operations_follow_unified_selection_and_cursor_scope() {
        let base = temp_base("fileset-commands");
        let alpha = base.join("alpha.txt");
        let beta = base.join("beta.txt");
        std::fs::write(&alpha, b"a").unwrap();
        std::fs::write(&beta, b"b").unwrap();
        let mut app = EngawaApp::new();
        app.workspace = Workspace::new(&base);
        let file_set = app
            .workspace
            .add_file_set_panel(None, vec![alpha.clone(), beta.clone()]);
        app.workspace.focus_panel = Some(file_set);
        let context = app.workspace.context_for_panel(file_set).unwrap();

        // No explicit selection: the File Set cursor is the only target.
        app.execute_action("cp", &context).unwrap();
        match app.modal.take() {
            Some(Modal::Prompt {
                title,
                purpose:
                    PromptPurpose::CopyTo {
                        sources,
                        move_op,
                        scope_label,
                        ..
                    },
                ..
            }) => {
                assert_eq!(sources, vec![alpha.clone()]);
                assert!(!move_op);
                assert!(scope_label.contains("1 cursor item in File Set"));
                assert!(title.contains("1 cursor item in File Set"), "{title}");
            }
            _ => panic!("copy prompt missing"),
        }

        app.execute_action("mv", &context).unwrap();
        match app.modal.take() {
            Some(Modal::Prompt {
                title,
                purpose:
                    PromptPurpose::CopyTo {
                        sources,
                        move_op,
                        scope_label,
                        ..
                    },
                ..
            }) => {
                assert_eq!(sources, vec![alpha.clone()]);
                assert!(move_op);
                assert!(scope_label.contains("1 cursor item in File Set"));
                assert!(title.contains("1 cursor item in File Set"), "{title}");
            }
            _ => panic!("move prompt missing"),
        }

        app.execute_action("rm", &context).unwrap();
        match app.modal.take() {
            Some(Modal::Confirm {
                title,
                message,
                purpose: ConfirmPurpose::Operation { plan },
                ..
            }) => {
                assert_eq!(plan.kind, OperationKind::Delete);
                assert_eq!(plan.source_paths(), vec![alpha.clone()]);
                assert!(title.contains("1 item(s)"), "{title}");
                assert!(message.contains("1 cursor item in File Set"), "{message}");
                assert!(message.contains(&alpha.display().to_string()));
                assert!(!message.contains(&beta.display().to_string()));
            }
            _ => panic!("delete confirmation missing"),
        }

        app.execute_action("hash", &context).unwrap();
        assert_eq!(app.tasks.snapshot().len(), 1);

        // An explicit selection widens the scope to the selected items only.
        app.execute_action("all", &context).unwrap();
        app.execute_action("cp", &context).unwrap();
        match app.modal.take() {
            Some(Modal::Prompt {
                title,
                purpose:
                    PromptPurpose::CopyTo {
                        sources,
                        scope_label,
                        ..
                    },
                ..
            }) => {
                assert_eq!(sources, vec![alpha.clone(), beta.clone()]);
                assert!(scope_label.contains("2 selected item(s) in File Set"));
                assert!(title.contains("2 selected item(s) in File Set"));
            }
            _ => panic!("copy prompt missing"),
        }
        app.execute_action("mv", &context).unwrap();
        match app.modal.take() {
            Some(Modal::Prompt {
                purpose:
                    PromptPurpose::CopyTo {
                        sources, move_op, ..
                    },
                ..
            }) => {
                assert_eq!(sources, vec![alpha.clone(), beta.clone()]);
                assert!(move_op);
            }
            _ => panic!("move prompt missing"),
        }
        app.execute_action("rm", &context).unwrap();
        let plan_panel = app.workspace.focus_panel.expect("plan panel focused");
        match &app.workspace.panel(plan_panel).unwrap().content {
            PanelContent::OperationPlan(panel) => {
                assert_eq!(panel.plan.kind, OperationKind::Delete);
                assert_eq!(panel.plan.source_paths(), vec![alpha.clone(), beta.clone()]);
                let text = panel.buffer.text();
                assert!(text.contains("2 item(s)"), "{text}");
                assert!(text.contains("2 selected item(s) in File Set"), "{text}");
                assert!(text.contains(&alpha.display().to_string()), "{text}");
                assert!(text.contains(&beta.display().to_string()), "{text}");
                assert!(text.contains("irreversible"), "{text}");
            }
            _ => panic!("expected operation plan panel"),
        }
        let plan_context = app.workspace.context_for_panel(plan_panel).unwrap();
        app.execute_action("cancel", &plan_context).unwrap();
        assert!(app.workspace.panel(plan_panel).is_none());
        app.execute_action("hash", &context).unwrap();
        assert_eq!(app.tasks.snapshot().len(), 3);
        app.execute_action("clear", &context).unwrap();
        assert!(app.status.contains("Cleared entire File Set (2 file(s))"));
        match &app.workspace.panel(file_set).unwrap().content {
            PanelContent::FileSet(set) => assert!(set.is_empty()),
            _ => panic!("expected file set"),
        }
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn wdir_edit_commits_through_confirmation_and_esc_cancels() {
        let base = temp_base("wdir");
        let a = base.join("a.txt");
        let b = base.join("b.txt");
        std::fs::write(&a, b"a").unwrap();
        std::fs::write(&b, b"b").unwrap();
        let mut app = EngawaApp::new();
        app.workspace = Workspace::new(&base);
        let pid = app.workspace.columns[0].panels[0].id;
        app.workspace.focus_panel = Some(pid);
        let context = app.workspace.context_for_panel(pid).unwrap();
        let mut ctx = crate::headless::HeadlessContext::new(120, 34);

        app.execute_action("wdir", &context).unwrap();
        {
            let Some(crate::workspace::Panel {
                content: PanelContent::Directory(dir),
                ..
            }) = app.workspace.panel_mut(pid)
            else {
                panic!("directory panel missing");
            };
            assert!(dir.is_editing());
            let edit = dir.edit.as_mut().unwrap();
            assert_eq!(edit.buffer.text(), "a.txt\nb.txt");
            edit.buffer.set_text("photo_1.txt\nphoto_2.txt");
        }
        // No filesystem change while editing.
        assert!(a.exists() && b.exists());
        let mut screen = Buffer::new(120, 34);
        let mut view = screen.view();
        app.draw(&mut view);
        let rendered: String = (0..34)
            .map(|y| (0..120).map(|x| screen.cell(x, y).ch).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(rendered.contains("WDired"), "{rendered}");
        assert!(rendered.contains("photo_1.txt"), "{rendered}");
        app.execute_action("save", &context).unwrap();
        assert!(matches!(
            app.modal,
            Some(Modal::Confirm {
                purpose: ConfirmPurpose::BatchRename { .. },
                ..
            })
        ));
        app.submit_confirm(&mut ctx, false);
        assert!(base.join("photo_1.txt").exists());
        assert!(base.join("photo_2.txt").exists());
        assert!(!a.exists() && !b.exists());
        match &app.workspace.panel(pid).unwrap().content {
            PanelContent::Directory(dir) => assert!(!dir.is_editing()),
            _ => panic!("directory panel missing"),
        }

        // Esc cancels edits without touching the filesystem.
        let context = app.workspace.context_for_panel(pid).unwrap();
        app.execute_action("wdir", &context).unwrap();
        {
            let Some(crate::workspace::Panel {
                content: PanelContent::Directory(dir),
                ..
            }) = app.workspace.panel_mut(pid)
            else {
                panic!("directory panel missing");
            };
            dir.edit
                .as_mut()
                .unwrap()
                .buffer
                .set_text("cancelled_1.txt\ncancelled_2.txt");
        }
        app.handle_key(
            &mut ctx,
            KeyEvent {
                key: Key::Esc,
                ctrl: false,
                alt: false,
                shift: false,
            },
        );
        match &app.workspace.panel(pid).unwrap().content {
            PanelContent::Directory(dir) => assert!(!dir.is_editing()),
            _ => panic!("directory panel missing"),
        }
        assert!(base.join("photo_1.txt").exists());
        assert!(base.join("photo_2.txt").exists());
        assert!(!base.join("cancelled_1.txt").exists());

        // Conflicting names stay in edit mode and report an error.
        app.execute_action("wdir", &context).unwrap();
        {
            let Some(crate::workspace::Panel {
                content: PanelContent::Directory(dir),
                ..
            }) = app.workspace.panel_mut(pid)
            else {
                panic!("directory panel missing");
            };
            dir.edit
                .as_mut()
                .unwrap()
                .buffer
                .set_text("same.txt\nsame.txt");
        }
        let err = app.execute_action("save", &context).unwrap_err();
        assert!(err.contains("duplicate"), "{err}");
        assert!(matches!(
            &app.workspace.panel(pid).unwrap().content,
            PanelContent::Directory(dir) if dir.is_editing()
        ));
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn operation_log_records_renames_and_undo_reverses_them_safely() {
        let base = temp_base("undo");
        let original = base.join("a.txt");
        let renamed = base.join("renamed.txt");
        std::fs::write(&original, b"a").unwrap();
        std::fs::write(base.join("b.txt"), b"b").unwrap();
        let mut app = EngawaApp::new();
        app.workspace = Workspace::new(&base);
        let pid = app.workspace.columns[0].panels[0].id;
        app.workspace.focus_panel = Some(pid);
        let context = app.workspace.context_for_panel(pid).unwrap();
        let mut ctx = crate::headless::HeadlessContext::new(120, 34);

        app.execute_action("ren", &context).unwrap();
        if let Some(Modal::Prompt { input, .. }) = app.modal.as_mut() {
            input.set_text("renamed.txt");
        }
        app.submit_prompt(&mut ctx);
        assert!(renamed.exists());
        assert!(!original.exists());

        app.execute_action("undo", &context).unwrap();
        assert!(original.exists());
        assert!(!renamed.exists());
        assert!(app.status.contains("Undid"), "{}", app.status);
        let err = app.execute_action("undo", &context).unwrap_err();
        assert!(err.contains("nothing to undo"), "{err}");

        app.execute_action("log", &InvocationContext::Global)
            .unwrap();
        let panel = app.workspace.focus_panel.expect("log panel focused");
        match &app.workspace.panel(panel).unwrap().content {
            PanelContent::Output(output) => {
                assert!(output.title.contains("Operation log"));
                let text = output.buffer.text();
                assert!(text.contains("rename a.txt -> renamed.txt"), "{text}");
                assert!(text.contains("[undone]"), "{text}");
            }
            _ => panic!("expected operation log output panel"),
        }
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn safe_undo_reverses_copy_and_move_only_when_destinations_are_unchanged() {
        let base = temp_base("conditional-undo");
        let source_dir = base.join("src");
        let dest_dir = base.join("dst");
        std::fs::create_dir_all(&source_dir).unwrap();
        std::fs::create_dir_all(&dest_dir).unwrap();
        let source = source_dir.join("source.txt");
        let copy_dest = dest_dir.join("source.txt");
        std::fs::write(&source, b"payload").unwrap();
        let mut app = EngawaApp::new();
        app.workspace = Workspace::new(&source_dir);
        let pid = app.workspace.columns[0].panels[0].id;
        app.workspace.focus_panel = Some(pid);
        let context = app.workspace.context_for_panel(pid).unwrap();
        let mut ctx = crate::headless::HeadlessContext::new(120, 34);
        let wait_all = |app: &EngawaApp| {
            for task in app.tasks.snapshot() {
                if !task.status.finished() {
                    let rec = app
                        .tasks
                        .wait_for(task.id, std::time::Duration::from_secs(10))
                        .unwrap();
                    assert_eq!(rec.status, TaskStatus::Done, "{:?}", rec.message);
                }
            }
        };

        // Copy -> task completes -> undo deletes only the untouched copy.
        app.finish_copy_prompt(vec![source.clone()], dest_dir.clone(), false);
        wait_all(&app);
        app.handle_event(&mut ctx, Event::Tick);
        assert!(
            app.operations
                .last()
                .is_some_and(|record| matches!(record.undo, Some(UndoAction::Copy { .. }))),
            "{:?}",
            app.operations
        );
        app.execute_action("undo", &context).unwrap();
        assert!(!copy_dest.exists());
        assert!(source.exists());
        assert!(app.status.contains("Undid"), "{}", app.status);
        let err = app.execute_action("undo", &context).unwrap_err();
        assert!(err.contains("nothing to undo"), "{err}");

        // A changed copy is refused instead of deleting user-modified data.
        app.finish_copy_prompt(vec![source.clone()], dest_dir.clone(), false);
        wait_all(&app);
        app.handle_event(&mut ctx, Event::Tick);
        std::fs::write(&copy_dest, b"PAYLOAD").unwrap();
        let err = app.execute_action("undo", &context).unwrap_err();
        assert!(err.contains("changed since it was copied"), "{err}");
        assert!(copy_dest.exists());

        // Move -> undo moves the unchanged destination back to its source.
        let move_source = source_dir.join("move.txt");
        let move_dest = dest_dir.join("move.txt");
        std::fs::write(&move_source, b"move payload").unwrap();
        app.finish_copy_prompt(vec![move_source.clone()], dest_dir.clone(), true);
        app.submit_confirm(&mut ctx, false);
        wait_all(&app);
        app.handle_event(&mut ctx, Event::Tick);
        assert!(move_dest.exists() && !move_source.exists());
        app.execute_action("undo", &context).unwrap();
        assert!(move_source.exists() && !move_dest.exists());
        assert_eq!(std::fs::read(&move_source).unwrap(), b"move payload");

        // A changed moved destination is refused and left in place.
        app.finish_copy_prompt(vec![move_source.clone()], dest_dir.clone(), true);
        app.submit_confirm(&mut ctx, false);
        wait_all(&app);
        app.handle_event(&mut ctx, Event::Tick);
        std::fs::write(&move_dest, b"changed destination").unwrap();
        let err = app.execute_action("undo", &context).unwrap_err();
        assert!(err.contains("changed since it was moved"), "{err}");
        assert!(move_dest.exists() && !move_source.exists());

        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn operation_journal_persists_and_safe_undo_works_after_reload() {
        let base = temp_base("journal-persist");
        let source_dir = base.join("src");
        let dest_dir = base.join("dst");
        std::fs::create_dir_all(&source_dir).unwrap();
        std::fs::create_dir_all(&dest_dir).unwrap();
        let source = source_dir.join("copy.txt");
        let copy_dest = dest_dir.join("copy.txt");
        std::fs::write(&source, b"persisted payload").unwrap();
        let mut app = EngawaApp::new();
        app.workspace = Workspace::new(&source_dir);
        let mut ctx = crate::headless::HeadlessContext::new(120, 34);
        app.finish_copy_prompt(vec![source.clone()], dest_dir.clone(), false);
        for task in app.tasks.snapshot() {
            let rec = app
                .tasks
                .wait_for(task.id, std::time::Duration::from_secs(10))
                .unwrap();
            assert_eq!(rec.status, TaskStatus::Done);
        }
        app.handle_event(&mut ctx, Event::Tick);
        let encoded = ctx
            .state_values
            .get("operations")
            .cloned()
            .expect("operation journal persisted to context state");
        assert!(copy_dest.exists());

        let mut reloaded = EngawaApp::new_headless(&base);
        let mut reload_ctx = crate::headless::HeadlessContext::new(120, 34);
        reload_ctx
            .state_values
            .insert("operations".to_string(), encoded);
        reloaded.handle_event(&mut reload_ctx, Event::Tick);
        assert!(
            reloaded
                .operations
                .iter()
                .any(|record| matches!(record.undo, Some(UndoAction::Copy { .. }))),
            "{:?}",
            reloaded.operations
        );
        reloaded
            .execute_action("undo", &InvocationContext::Global)
            .unwrap();
        assert!(!copy_dest.exists());
        assert!(source.exists());
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn help_panel_lists_context_commands_filters_and_executes() {
        let base = temp_base("help");
        let mut app = EngawaApp::new();
        app.workspace = Workspace::new(&base);
        let dir_panel = app.workspace.columns[0].panels[0].id;
        let dir_context = app.workspace.context_for_panel(dir_panel).unwrap();
        app.execute_action("help", &dir_context).unwrap();
        let help_panel = app.workspace.focus_panel.expect("help panel focused");
        match &app.workspace.panel(help_panel).unwrap().content {
            PanelContent::Help(help) => {
                assert_eq!(help.scope, crate::commands::CommandContext::Directory);
                let text = help.buffer.text();
                assert!(text.contains("bren"), "{text}");
                assert!(text.contains("wdir"), "{text}");
                assert!(!text.contains("pause"), "{text}");
                // Keymap shortcuts are shown inline in Help entries.
                assert!(text.contains("Ctrl+F (Directory)"), "{text}");
                assert!(text.contains("F5"), "{text}");
            }
            _ => panic!("expected help panel"),
        }
        let help_context = app
            .workspace
            .context_for_panel(help_panel)
            .expect("help context");
        let mut ctx = crate::headless::HeadlessContext::new(120, 34);
        app.execute_action("filter", &help_context).unwrap();
        if let Some(Modal::Prompt { input, .. }) = app.modal.as_mut() {
            input.set_text("mkdir");
        }
        app.submit_prompt(&mut ctx);
        match &app.workspace.panel(help_panel).unwrap().content {
            PanelContent::Help(help) => {
                assert_eq!(help.entries.len(), 1);
                assert_eq!(help.selected_name().as_deref(), Some("mkdir"));
            }
            _ => panic!("expected help panel"),
        }
        // Enter executes the selected command in the original Dir context.
        app.handle_key(
            &mut ctx,
            KeyEvent {
                key: Key::Enter,
                ctrl: false,
                alt: false,
                shift: false,
            },
        );
        assert!(matches!(
            app.modal,
            Some(Modal::Prompt {
                purpose: PromptPurpose::Mkdir { dir, .. },
                ..
            }) if dir == base
        ));
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn editor_find_selects_match_and_reports_missing_text() {
        let base = temp_base("editor-find");
        let path = base.join("doc.txt");
        std::fs::write(&path, "alpha beta alpha").unwrap();
        let mut app = EngawaApp::new();
        app.workspace = Workspace::new(&base);
        let editor = app.workspace.add_editor_panel(None, path).unwrap();
        let context = app.workspace.context_for_panel(editor).unwrap();
        let mut ctx = crate::headless::HeadlessContext::new(120, 34);
        app.execute_action("find", &context).unwrap();
        assert!(matches!(
            app.modal,
            Some(Modal::Prompt {
                purpose: PromptPurpose::EditorFind { panel },
                ..
            }) if panel == editor
        ));
        if let Some(Modal::Prompt { input, .. }) = app.modal.as_mut() {
            input.set_text("beta");
        }
        app.submit_prompt(&mut ctx);
        match &app.workspace.panel(editor).unwrap().content {
            PanelContent::Editor(editor) => {
                assert_eq!(editor.buffer.selection(), Some((6, 10)));
            }
            _ => panic!("expected editor"),
        }
        app.execute_action("find", &context).unwrap();
        if let Some(Modal::Prompt { input, .. }) = app.modal.as_mut() {
            input.set_text("missing");
        }
        app.submit_prompt(&mut ctx);
        assert!(app.status.contains("not found"), "{}", app.status);
        assert!(matches!(
            app.modal,
            Some(Modal::Prompt {
                purpose: PromptPurpose::EditorFind { .. },
                error: Some(_),
                ..
            })
        ));
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn search_filter_limits_visible_results_and_collect_creates_file_set() {
        let base = temp_base("collect");
        let keep = base.join("keep-me.txt");
        let drop = base.join("drop-me.txt");
        std::fs::write(&keep, b"k").unwrap();
        std::fs::write(&drop, b"d").unwrap();
        let mut app = EngawaApp::new();
        app.workspace = Workspace::new(&base);
        let search = app.workspace.add_search_panel(None, base.clone());
        if let Some(panel) = app.workspace.panel_mut(search)
            && let PanelContent::Search(search) = &mut panel.content
        {
            search.results = vec![keep.clone(), drop.clone()];
            search.done = true;
            search.rebuild();
        }
        let context = app.workspace.context_for_panel(search).unwrap();
        let mut ctx = crate::headless::HeadlessContext::new(120, 34);
        app.execute_action("filter", &context).unwrap();
        assert!(matches!(
            app.modal,
            Some(Modal::Prompt {
                purpose: PromptPurpose::SearchFilter { .. },
                ..
            })
        ));
        if let Some(Modal::Prompt { input, .. }) = app.modal.as_mut() {
            input.set_text("keep");
        }
        app.submit_prompt(&mut ctx);
        match &app.workspace.panel(search).unwrap().content {
            PanelContent::Search(search) => {
                assert_eq!(search.result_filter, "keep");
                assert_eq!(search.visible_results(), vec![keep.clone()]);
            }
            _ => panic!("expected search panel"),
        }
        app.execute_action("collect", &context).unwrap();
        let file_set = app.workspace.focus_panel.expect("file set focused");
        match &app.workspace.panel(file_set).unwrap().content {
            PanelContent::FileSet(file_set) => {
                assert_eq!(file_set.paths, vec![keep.clone()]);
            }
            _ => panic!("expected file set"),
        }
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn search_matches_enter_opens_editor_at_match_location() {
        let base = temp_base("search-open-match");
        let file = base.join("doc.txt");
        std::fs::write(&file, "zero\nalpha needle omega\nlast\n").unwrap();
        let mut app = EngawaApp::new();
        app.workspace = Workspace::new(&base);
        let search = app.workspace.add_search_panel(None, base.clone());
        if let Some(panel) = app.workspace.panel_mut(search)
            && let PanelContent::Search(search) = &mut panel.content
        {
            search.pattern = "needle".into();
            search.mode = SearchMode::Content;
            search.options = SearchOptions::content_default();
            search.view = crate::panels::SearchView::Matches;
            search.hits = vec![crate::fs_ops::SearchHit::content(
                file.clone(),
                2,
                7,
                "alpha needle omega".into(),
                Some(6),
            )];
            search.results = vec![file.clone()];
            search.done = true;
            search.rebuild();
        }
        app.workspace.focus_panel = Some(search);
        app.workspace.focus_command = None;
        let mut ctx = crate::headless::HeadlessContext::new(120, 34);
        app.handle_key(&mut ctx, test_key(Key::Enter));
        let editor = app.workspace.focus_panel.expect("editor focused");
        assert_ne!(editor, search);
        match &app.workspace.panel(editor).unwrap().content {
            PanelContent::Editor(editor) => {
                // "zero\n" = 5 chars, "alpha " = 6 chars -> match at 11..17.
                assert_eq!(editor.buffer.selection(), Some((11, 17)));
            }
            _ => panic!("expected editor panel"),
        }
        assert!(app.status.contains("doc.txt:2:7"), "{}", app.status);
        // Enter in Files view only opens the file without a location jump.
        let search = app.workspace.add_search_panel(None, base.clone());
        if let Some(panel) = app.workspace.panel_mut(search)
            && let PanelContent::Search(search) = &mut panel.content
        {
            search.pattern = "doc".into();
            search.mode = SearchMode::Name;
            search.results = vec![file.clone()];
            search.done = true;
            search.rebuild();
        }
        app.workspace.focus_panel = Some(search);
        app.handle_key(&mut ctx, test_key(Key::Enter));
        let editor = app.workspace.focus_panel.expect("editor focused");
        match &app.workspace.panel(editor).unwrap().content {
            PanelContent::Editor(editor) => {
                assert!(editor.buffer.selection().is_none());
                assert_eq!(editor.buffer.cursor(), 0);
            }
            _ => panic!("expected editor panel"),
        }
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn search_view_and_case_regex_actions_rerun_search() {
        let base = temp_base("search-options");
        let lower = base.join("findme.txt");
        let upper = base.join("FindMe-2.txt");
        std::fs::write(&lower, b"findme").unwrap();
        std::fs::write(&upper, b"findme").unwrap();
        let mut app = EngawaApp::new();
        app.workspace = Workspace::new(&base);
        let search = app.workspace.add_search_panel(None, base.clone());
        app.workspace.focus_panel = Some(search);
        app.workspace.focus_command = None;
        app.start_search_with_options(search, "findme".into(), SearchOptions::name_default())
            .unwrap();
        let wait = |app: &mut EngawaApp, search: PanelId| {
            let task_id = match &app.workspace.panel(search).unwrap().content {
                PanelContent::Search(search) => search.task_id.unwrap(),
                _ => panic!("expected search"),
            };
            let record = app
                .tasks
                .wait_for(task_id, std::time::Duration::from_secs(15))
                .unwrap();
            assert_eq!(record.status, TaskStatus::Done, "{:?}", record.message);
            app.workspace.update_search_panels(&app.tasks.snapshot());
        };
        wait(&mut app, search);
        let search_state = |app: &EngawaApp| match &app.workspace.panel(search).unwrap().content {
            PanelContent::Search(search) => (
                search.options,
                search.view,
                search.results.clone(),
                search
                    .hits
                    .iter()
                    .map(|hit| (hit.line, hit.column, hit.text.clone()))
                    .collect::<Vec<_>>(),
            ),
            _ => panic!("expected search"),
        };
        let (options, view, results, _) = search_state(&app);
        assert_eq!(options, SearchOptions::name_default());
        assert_eq!(view, crate::panels::SearchView::Files);
        assert_eq!(results.len(), 2);

        let context = app.workspace.context_for_panel(search).unwrap();
        app.execute_action("view", &context).unwrap();
        assert_eq!(search_state(&app).1, crate::panels::SearchView::Matches);
        assert!(
            app.status.contains("Search view: Matches"),
            "{}",
            app.status
        );
        app.execute_action("view", &context).unwrap();
        assert_eq!(search_state(&app).1, crate::panels::SearchView::Files);

        app.execute_action("case", &context).unwrap();
        wait(&mut app, search);
        let (options, _, results, _) = search_state(&app);
        assert!(options.case_sensitive);
        assert_eq!(results, vec![lower.clone()], "{results:?}");

        app.execute_action("case", &context).unwrap();
        wait(&mut app, search);
        assert!(!search_state(&app).0.case_sensitive);
        assert_eq!(search_state(&app).2.len(), 2);

        app.execute_action("regex", &context).unwrap();
        wait(&mut app, search);
        let (options, _, results, _) = search_state(&app);
        assert!(options.use_regex);
        assert_eq!(results.len(), 2, "{results:?}");
        assert!(
            app.status.contains("case-insensitive regex"),
            "{}",
            app.status
        );
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn unified_selection_commands_collect_from_directory_and_fileset() {
        let base = temp_base("unified-select");
        let a = base.join("a.rs");
        let b = base.join("b.rs");
        let c = base.join("c.txt");
        for path in [&a, &b, &c] {
            std::fs::write(path, b"x").unwrap();
        }
        let mut app = EngawaApp::new();
        app.workspace = Workspace::new(&base);
        let pid = app.workspace.columns[0].panels[0].id;
        let dir_ctx = app.workspace.context_for_panel(pid).unwrap();
        let mut ctx = crate::headless::HeadlessContext::new(120, 34);

        app.execute_action("all", &dir_ctx).unwrap();
        let selected_count =
            |app: &EngawaApp, panel: PanelId| match &app.workspace.panel(panel).unwrap().content {
                PanelContent::Directory(dir) => dir.selected.len(),
                PanelContent::FileSet(set) => set.selected_count(),
                _ => 0,
            };
        assert_eq!(selected_count(&app, pid), 3);
        app.execute_action("invert", &dir_ctx).unwrap();
        assert_eq!(selected_count(&app, pid), 0);
        app.execute_action("invert", &dir_ctx).unwrap();
        assert_eq!(selected_count(&app, pid), 3);

        app.execute_action("select", &dir_ctx).unwrap();
        assert!(matches!(
            app.modal,
            Some(Modal::Prompt {
                purpose: PromptPurpose::SelectPattern { panel, regex: false },
                ..
            }) if panel == pid
        ));
        if let Some(Modal::Prompt { input, .. }) = app.modal.as_mut() {
            input.set_text("*.rs");
        }
        app.submit_prompt(&mut ctx);
        match &app.workspace.panel(pid).unwrap().content {
            PanelContent::Directory(dir) => {
                assert_eq!(dir.selected_paths(), vec![a.clone(), b.clone()]);
            }
            _ => panic!("expected directory"),
        }

        app.execute_action("collect", &dir_ctx).unwrap();
        let file_set = app.workspace.focus_panel.expect("file set focused");
        match &app.workspace.panel(file_set).unwrap().content {
            PanelContent::FileSet(set) => {
                assert_eq!(set.paths, vec![a.clone(), b.clone()]);
            }
            _ => panic!("expected file set"),
        }
        let set_ctx = app.workspace.context_for_panel(file_set).unwrap();
        app.execute_action("select-regex", &set_ctx).unwrap();
        assert!(matches!(
            app.modal,
            Some(Modal::Prompt {
                purpose: PromptPurpose::SelectPattern { regex: true, .. },
                ..
            })
        ));
        if let Some(Modal::Prompt { input, .. }) = app.modal.as_mut() {
            input.set_text(r"b\.rs$");
        }
        app.submit_prompt(&mut ctx);
        match &app.workspace.panel(file_set).unwrap().content {
            PanelContent::FileSet(set) => {
                assert_eq!(set.selected_paths(), vec![b.clone()]);
            }
            _ => panic!("expected file set"),
        }
        app.execute_action("collect", &set_ctx).unwrap();
        let subset = app.workspace.focus_panel.unwrap();
        match &app.workspace.panel(subset).unwrap().content {
            PanelContent::FileSet(set) => assert_eq!(set.paths, vec![b]),
            _ => panic!("expected subset file set"),
        }
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn fileset_union_intersect_exclude_direct_and_prompt_fallback() {
        let base = temp_base("fileset-algebra");
        let a = base.join("a.rs");
        let b = base.join("b.rs");
        let c = base.join("c.txt");
        let d = base.join("d.md");
        for path in [&a, &b, &c, &d] {
            std::fs::write(path, b"x").unwrap();
        }
        let mut app = EngawaApp::new();
        app.workspace = Workspace::new(&base);
        let right = app.workspace.columns[1].id;
        let fs1 = app
            .workspace
            .add_file_set_panel(Some(right), vec![a.clone(), b.clone()]);
        let fs2 = app
            .workspace
            .add_file_set_panel(Some(right), vec![b.clone(), c.clone(), d.clone()]);
        let ctx1 = app.workspace.context_for_panel(fs1).unwrap();
        let mut ctx = crate::headless::HeadlessContext::new(120, 34);

        app.execute_action("union", &ctx1).unwrap();
        match &app.workspace.panel(fs1).unwrap().content {
            PanelContent::FileSet(set) => {
                assert_eq!(set.paths, vec![a.clone(), b.clone(), c.clone(), d.clone()]);
            }
            _ => panic!("expected file set"),
        }
        app.execute_action("intersect", &ctx1).unwrap();
        match &app.workspace.panel(fs1).unwrap().content {
            PanelContent::FileSet(set) => {
                assert_eq!(set.paths, vec![b.clone(), c.clone(), d.clone()]);
            }
            _ => panic!("expected file set"),
        }
        app.execute_action("exclude", &ctx1).unwrap();
        match &app.workspace.panel(fs1).unwrap().content {
            PanelContent::FileSet(set) => assert!(set.is_empty()),
            _ => panic!("expected file set"),
        }

        // With only one File Set left, the commands prompt for paths or a
        // .fset file as the operand.
        app.workspace.remove_panel(fs2);
        if let Some(panel) = app.workspace.panel_mut(fs1) {
            panel.content = PanelContent::FileSet(crate::panels::FileSetPanel::from_paths(vec![
                a.clone(),
                b.clone(),
            ]));
        }
        let operand_file = base.join("operand.fset");
        std::fs::write(&operand_file, format!("{}\n{}\n", c.display(), d.display())).unwrap();
        app.execute_action("union", &ctx1).unwrap();
        assert!(matches!(
            app.modal,
            Some(Modal::Prompt {
                purpose: PromptPurpose::FileSetCombine {
                    op: FileSetOp::Union,
                    ..
                },
                ..
            })
        ));
        if let Some(Modal::Prompt { input, .. }) = app.modal.as_mut() {
            input.set_text(operand_file.display().to_string());
        }
        app.submit_prompt(&mut ctx);
        match &app.workspace.panel(fs1).unwrap().content {
            PanelContent::FileSet(set) => {
                assert_eq!(set.paths, vec![a.clone(), b.clone(), c.clone(), d.clone()]);
            }
            _ => panic!("expected file set"),
        }
        app.execute_action("exclude", &ctx1).unwrap();
        if let Some(Modal::Prompt { input, .. }) = app.modal.as_mut() {
            input.set_text(d.display().to_string());
        }
        app.submit_prompt(&mut ctx);
        match &app.workspace.panel(fs1).unwrap().content {
            PanelContent::FileSet(set) => {
                assert_eq!(set.paths, vec![a, b, c]);
            }
            _ => panic!("expected file set"),
        }
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn scheme_file_predicates_generate_filtered_file_sets() {
        let base = temp_base("scheme-file-predicates");
        let small = base.join("small.txt");
        let matching = base.join("big.rs");
        let other = base.join("other.rs");
        std::fs::write(&small, b"hello").unwrap();
        std::fs::write(&matching, b"TODO fix bug in code").unwrap();
        std::fs::write(&other, b"nothing to see").unwrap();
        let mut app = EngawaApp::new_headless(&base);
        let mut ctx = crate::headless::HeadlessContext::new(120, 34);
        app.handle_event(&mut ctx, Event::Tick);
        let root = base
            .display()
            .to_string()
            .replace('\\', "/")
            .replace('"', "\\\"");
        let code = format!(
            r#"(file-set (filter (lambda (p) (and (string=? (file-extension p) "rs") (file-contains? p "TODO") (> (file-size p) 5) (> (file-mtime p) 0) (file-matches? p "TODO.*bug") (string=? (file-name p) "big.rs") (file-exists? p))) (list-files "{root}")))"#
        );
        assert!(app.scheme.eval(code, InvocationContext::Global));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        let mut found = false;
        while std::time::Instant::now() < deadline {
            app.handle_event(&mut ctx, Event::Tick);
            found = app
                .workspace
                .columns
                .iter()
                .flat_map(|column| column.panels.iter())
                .any(|panel| match &panel.content {
                    PanelContent::FileSet(set) => {
                        set.paths == vec![crate::panels::normalize_file_set_path(&matching)]
                    }
                    _ => false,
                });
            if found {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(found, "scheme file predicate set failed: {}", app.status);
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn file_set_remove_removes_only_from_collection() {
        let base = temp_base("fileset-remove");
        let file = base.join("keep-on-disk.txt");
        std::fs::write(&file, b"x").unwrap();
        let mut app = EngawaApp::new();
        app.workspace = Workspace::new(&base);
        let file_set = app.workspace.add_file_set_panel(None, vec![file.clone()]);
        app.workspace.focus_panel = Some(file_set);
        let context = app.workspace.context_for_panel(file_set).unwrap();
        app.execute_action("remove", &context).unwrap();
        assert!(file.exists());
        match &app.workspace.panel(file_set).unwrap().content {
            PanelContent::FileSet(file_set) => assert!(file_set.is_empty()),
            _ => panic!("expected file set"),
        }
        assert!(app.execute_action("remove", &context).is_err());
        std::fs::remove_dir_all(base).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn tasks_pause_and_cancel_commands_act_on_selected_task() {
        let mut app = EngawaApp::new();
        let tasks_panel = app.workspace.add_tasks_panel(None);
        app.workspace.focus_panel = Some(tasks_panel);
        let task_id = app
            .tasks
            .spawn_process("ping -n 8 127.0.0.1 > nul".into(), None)
            .unwrap();
        app.workspace.update_task_panels(&app.tasks.snapshot());
        let context = app.workspace.context_for_panel(tasks_panel).unwrap();
        // Ensure the task is running before pausing.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while std::time::Instant::now() < deadline
            && app.tasks.get(task_id).map(|t| t.status) != Some(TaskStatus::Running)
        {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        app.execute_action("pause", &context).unwrap();
        assert_eq!(app.tasks.get(task_id).unwrap().status, TaskStatus::Paused);
        app.execute_action("pause", &context).unwrap();
        assert_eq!(app.tasks.get(task_id).unwrap().status, TaskStatus::Running);
        app.execute_action("cancel", &context).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while std::time::Instant::now() < deadline {
            if app
                .tasks
                .get(task_id)
                .is_some_and(|task| task.status.finished())
            {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(app.tasks.get(task_id).unwrap().status.finished());
    }

    #[test]
    fn file_set_can_be_generated_from_scheme() {
        let base = temp_base("fileset-scheme");
        std::fs::write(base.join("one.txt"), b"1").unwrap();
        std::fs::create_dir_all(base.join("nested")).unwrap();
        std::fs::write(base.join("nested").join("two.txt"), b"2").unwrap();
        let mut app = EngawaApp::new_headless(&base);
        let mut ctx = crate::headless::HeadlessContext::new(120, 34);
        app.handle_event(&mut ctx, Event::Tick);
        let root = base
            .display()
            .to_string()
            .replace('\\', "/")
            .replace('"', "\\\"");
        let code = format!("(file-set (filter (lambda (p) #t) (list-files \"{root}\")))");
        assert!(app.scheme.eval(code, InvocationContext::Global));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        let mut found = false;
        while std::time::Instant::now() < deadline {
            app.handle_event(&mut ctx, Event::Tick);
            found = app
                .workspace
                .columns
                .iter()
                .flat_map(|column| column.panels.iter())
                .any(|panel| match &panel.content {
                    PanelContent::FileSet(set) => set.len() == 2,
                    _ => false,
                });
            if found {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(found, "scheme file-set failed: {}", app.status);
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn filter_command_opens_prompt_without_shadowing_scheme_filter() {
        let mut app = EngawaApp::new();
        let pid = app.workspace.columns[0].panels[0].id;
        app.handle_invoke(CommandTarget::Panel(pid), "filter");
        assert!(matches!(
            app.modal,
            Some(Modal::Prompt {
                purpose: PromptPurpose::SetFilter { panel },
                ..
            }) if panel == pid
        ));
    }

    #[test]
    fn ipc_requests_list_create_read_write_region_and_invoke() {
        let mut app = EngawaApp::new();
        let initial = app.handle_ipc_request(IpcRequest::ListPanels);
        assert!(matches!(initial, IpcResponse::Ok(IpcValue::Panels(ref p)) if !p.is_empty()));
        let created = app.handle_ipc_request(IpcRequest::CreatePanel {
            column: None,
            kind: "output".into(),
            path: Some("click me".into()),
            title: Some("plugin".into()),
        });
        let IpcResponse::Ok(IpcValue::PanelIds(ids)) = created else {
            panic!("create panel failed: {created:?}");
        };
        let panel = ids[0];
        let response = app.handle_ipc_request(IpcRequest::WriteBuffer {
            panel,
            text: "click me".into(),
        });
        assert_eq!(response, IpcResponse::Ok(IpcValue::Void));
        assert_eq!(
            app.handle_ipc_request(IpcRequest::ReadBuffer { panel }),
            IpcResponse::Ok(IpcValue::Text("click me".into()))
        );
        let response = app.handle_ipc_request(IpcRequest::AddRegion {
            panel,
            start: 0,
            end: 5,
            command: "ls".into(),
        });
        assert_eq!(response, IpcResponse::Ok(IpcValue::Void));
        {
            let Some(crate::workspace::Panel {
                content: PanelContent::Output(out),
                ..
            }) = app.workspace.panel_mut(PanelId(panel))
            else {
                panic!("output panel missing");
            };
            let mut screen = Buffer::new(30, 5);
            let mut view = screen.view();
            let theme = Theme::orange();
            out.buffer.render(
                &mut view,
                Rect::new(0, 0, 30, 5),
                &theme.palette,
                theme.palette.panel,
                true,
                0,
            );
            assert_eq!(
                out.buffer.hotspot_at(1, 0),
                Some(HotspotAction::IpcRegion {
                    command: "ls".into()
                })
            );
        }
        let columns_before = app.workspace.columns.len();
        let response = app.handle_ipc_request(IpcRequest::InvokeCommand {
            panel: None,
            name: "col".into(),
        });
        assert_eq!(response, IpcResponse::Ok(IpcValue::Void));
        assert_eq!(app.workspace.columns.len(), columns_before + 1);
        assert!(matches!(
            app.handle_ipc_request(IpcRequest::ClosePanel { panel }),
            IpcResponse::Ok(IpcValue::Void)
        ));
        assert!(app.workspace.panel(PanelId(panel)).is_none());
        assert!(app.drain_ipc_events().is_empty());
    }

    #[test]
    fn file_clipboard_paste_and_skip_existing_policy() {
        let base = temp_base("clipboard");
        let dir_a = base.join("a");
        let dir_b = base.join("b");
        std::fs::create_dir_all(&dir_a).unwrap();
        std::fs::create_dir_all(&dir_b).unwrap();
        std::fs::write(dir_a.join("x.txt"), b"x").unwrap();
        let mut app = EngawaApp::new();
        app.workspace = Workspace::new(&dir_a);
        let right = app.workspace.columns[1].id;
        let target_panel = app
            .workspace
            .add_directory_panel(Some(right), dir_b.clone());
        app.file_clipboard = Some(FileClipboard {
            paths: vec![dir_a.join("x.txt")],
            cut: false,
        });
        app.paste_file_clipboard(target_panel).unwrap();
        let tasks = app.tasks.snapshot();
        assert_eq!(tasks.len(), 1);
        let rec = app
            .tasks
            .wait_for(tasks[0].id, std::time::Duration::from_secs(5))
            .unwrap();
        assert_eq!(rec.status, TaskStatus::Done);
        assert_eq!(std::fs::read(dir_b.join("x.txt")).unwrap(), b"x");

        // Skip policy keeps the existing destination and copies non-conflicts.
        std::fs::write(dir_a.join("conflict.txt"), b"new").unwrap();
        std::fs::write(dir_b.join("conflict.txt"), b"old").unwrap();
        std::fs::write(dir_a.join("fresh.txt"), b"fresh").unwrap();
        app.start_transfer(
            vec![dir_a.join("conflict.txt"), dir_a.join("fresh.txt")],
            dir_b.clone(),
            false,
            false,
            true,
        );
        let tasks = app.tasks.snapshot();
        for task in &tasks {
            let rec = app
                .tasks
                .wait_for(task.id, std::time::Duration::from_secs(5))
                .unwrap();
            assert_eq!(rec.status, TaskStatus::Done);
        }
        assert_eq!(std::fs::read(dir_b.join("conflict.txt")).unwrap(), b"old");
        assert_eq!(std::fs::read(dir_b.join("fresh.txt")).unwrap(), b"fresh");
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn per_file_conflict_resolution_overwrites_or_skips_each_file() {
        let base = temp_base("conflicts");
        let source = base.join("src");
        let target = base.join("dst");
        std::fs::create_dir_all(&source).unwrap();
        std::fs::create_dir_all(&target).unwrap();
        let first = source.join("first.txt");
        let second = source.join("second.txt");
        let fresh = source.join("fresh.txt");
        std::fs::write(&first, b"new-first").unwrap();
        std::fs::write(&second, b"new-second").unwrap();
        std::fs::write(&fresh, b"fresh").unwrap();
        std::fs::write(target.join("first.txt"), b"old-first").unwrap();
        std::fs::write(target.join("second.txt"), b"old-second").unwrap();
        let mut app = EngawaApp::new();
        app.workspace = Workspace::new(&source);
        let mut ctx = crate::headless::HeadlessContext::new(120, 34);
        app.request_transfer(vec![first, second, fresh], target.clone(), false);
        let plan_panel = app.workspace.focus_panel.expect("operation plan panel");
        let plan_context = app.workspace.context_for_panel(plan_panel).unwrap();
        app.execute_action("apply", &plan_context).unwrap();
        match &app.modal {
            Some(Modal::Confirm { title, purpose, .. }) => {
                assert!(title.contains("File conflict 1/2"), "{title}");
                assert!(matches!(purpose, ConfirmPurpose::ResolveConflict { .. }));
            }
            _ => panic!("expected first conflict modal"),
        }
        // Skip the first conflict, overwrite the second.
        app.submit_confirm(&mut ctx, true);
        match &app.modal {
            Some(Modal::Confirm { title, purpose, .. }) => {
                assert!(title.contains("File conflict 2/2"), "{title}");
                assert!(matches!(purpose, ConfirmPurpose::ResolveConflict { .. }));
            }
            _ => panic!("expected second conflict modal"),
        }
        app.submit_confirm(&mut ctx, false);
        let tasks = app.tasks.snapshot();
        assert_eq!(tasks.len(), 2, "fresh copy + overwrite for second");
        for task in tasks {
            let rec = app
                .tasks
                .wait_for(task.id, std::time::Duration::from_secs(5))
                .unwrap();
            assert_eq!(rec.status, TaskStatus::Done, "{:?}", rec.message);
        }
        assert_eq!(
            std::fs::read(target.join("first.txt")).unwrap(),
            b"old-first"
        );
        assert_eq!(
            std::fs::read(target.join("second.txt")).unwrap(),
            b"new-second"
        );
        assert_eq!(std::fs::read(target.join("fresh.txt")).unwrap(), b"fresh");
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn edit_action_opens_untitled_editor_without_prompt() {
        let mut app = EngawaApp::new();
        let before = app
            .workspace
            .columns
            .iter()
            .flat_map(|column| column.panels.iter())
            .filter(|panel| matches!(panel.content, PanelContent::Editor(_)))
            .count();
        app.execute_action("edit", &InvocationContext::Global)
            .unwrap();
        assert!(app.modal.is_none(), "edit must not open a path prompt");
        let editors: Vec<_> = app
            .workspace
            .columns
            .iter()
            .flat_map(|column| column.panels.iter())
            .filter_map(|panel| match &panel.content {
                PanelContent::Editor(editor) => Some(editor),
                _ => None,
            })
            .collect();
        assert_eq!(editors.len(), before + 1);
        assert!(editors.last().unwrap().path.is_none());
        let focused = app.workspace.focus_panel.unwrap();
        assert!(matches!(
            app.workspace.panel(focused).map(|p| &p.content),
            Some(PanelContent::Editor(_))
        ));
        app.save_editor_panel(focused).unwrap();
        assert!(matches!(
            app.modal,
            Some(Modal::Prompt {
                purpose: PromptPurpose::SaveEditorAs { .. },
                ..
            })
        ));
    }

    #[test]
    fn repl_completion_filters_navigates_accepts_and_renders() {
        let mut app = EngawaApp::new();
        app.repl_env = vec![
            "columnwidth".into(),
            "define".into(),
            "display".into(),
            "displayln".into(),
            "my-variable".into(),
            "repl-answer".into(),
        ];
        let repl = app.workspace.add_repl_panel(None);
        app.workspace.focus_panel = Some(repl);
        if let Some(panel) = app.workspace.panel_mut(repl)
            && let PanelContent::Repl(state) = &mut panel.content
        {
            state.input.set_text("my-");
            state.input.set_cursor(3);
        }
        app.refresh_repl_completion(repl, false);
        let comp = app.repl_completion.as_ref().expect("completion popup");
        assert_eq!(comp.items, vec!["my-variable".to_string()]);
        app.accept_repl_completion();
        let text = match app.workspace.panel(repl).map(|p| &p.content) {
            Some(PanelContent::Repl(state)) => state.input.text().to_string(),
            _ => panic!("repl missing"),
        };
        assert_eq!(text, "my-variable");

        // Explicit completion shows the full environment and Tab accepts it.
        if let Some(panel) = app.workspace.panel_mut(repl)
            && let PanelContent::Repl(state) = &mut panel.content
        {
            state.input.set_text("re");
            state.input.set_cursor(2);
        }
        app.refresh_repl_completion(repl, false);
        let comp = app.repl_completion.as_ref().unwrap();
        assert_eq!(comp.items.first().map(String::as_str), Some("repl-answer"));
        assert!(comp.items.contains(&"my-variable".to_string()));
        let tab = KeyEvent {
            key: Key::Tab,
            ctrl: false,
            alt: false,
            shift: false,
        };
        assert!(app.handle_repl_completion_key(tab));
        let text = match app.workspace.panel(repl).map(|p| &p.content) {
            Some(PanelContent::Repl(state)) => state.input.text().to_string(),
            _ => panic!("repl missing"),
        };
        assert_eq!(text, "repl-answer");

        if let Some(panel) = app.workspace.panel_mut(repl)
            && let PanelContent::Repl(state) = &mut panel.content
        {
            state.input.set_text("");
        }
        app.refresh_repl_completion(repl, true);
        let comp = app.repl_completion.as_ref().unwrap();
        assert_eq!(comp.items.len(), 6);

        // Fuzzy subsequence completion: "clwd" matches "columnwidth".
        if let Some(panel) = app.workspace.panel_mut(repl)
            && let PanelContent::Repl(state) = &mut panel.content
        {
            state.input.set_text("clwd");
            state.input.set_cursor(4);
        }
        app.refresh_repl_completion(repl, false);
        let comp = app.repl_completion.as_ref().unwrap();
        assert_eq!(comp.items.first().map(String::as_str), Some("columnwidth"));
        // roxy-can script-editor fuzzy rules: prefix < contiguous substring <
        // ordered subsequence; a single char only matches the first char.
        let score = |candidate: &str, needle: &str| {
            fuzzy_match_indices(candidate, needle).map(|(score, _)| score)
        };
        assert!(score("fread", "fre") < score("fread_s", "fre"));
        assert!(score("fread_s", "fre") < score("frame", "fre"));
        assert!(score("EngineStatus", "engs").is_some());
        assert!(score("_Field_range_", "fre").is_some());
        assert!(score("ferror", "fre").is_none());
        assert!(score("cos", "o").is_none());
        assert!(score("now", "o").is_none());
        assert!(score("on", "o").is_some());
        assert!(score("column-width", "clwd").is_some());
        assert!(score("columnwidth", "cwdt").is_some());
        assert!(score("columnwidth", "dc").is_none());
        // Filter-style candidate cap (roxy-can picker limits to 64).
        app.repl_env = (0..80).map(|index| format!("value-{index:02}")).collect();
        if let Some(panel) = app.workspace.panel_mut(repl)
            && let PanelContent::Repl(state) = &mut panel.content
        {
            state.input.set_text("value");
            state.input.set_cursor(5);
        }
        app.refresh_repl_completion(repl, false);
        assert_eq!(app.repl_completion.as_ref().unwrap().items.len(), 64);
        app.repl_env = vec![
            "columnwidth".into(),
            "define".into(),
            "display".into(),
            "displayln".into(),
            "my-variable".into(),
            "repl-answer".into(),
        ];

        if let Some(panel) = app.workspace.panel_mut(repl)
            && let PanelContent::Repl(state) = &mut panel.content
        {
            state.input.set_text("");
        }
        app.refresh_repl_completion(repl, true);
        let comp = app.repl_completion.as_ref().unwrap();

        // Popup renders and fits above the input row.
        let content = Rect::new(0, 0, 50, 12);
        let mut screen = Buffer::new(50, 12);
        let mut view = screen.view();
        let p = app.palette().palette;
        draw_repl_completion_popup(&mut view, content, comp, &p);
        let rendered: String = (0..12)
            .map(|y| (0..50).map(|x| screen.cell(x, y).ch).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(rendered.contains("define"), "{rendered}");
        assert!(rendered.contains("repl-answer"), "{rendered}");
        let (rect, rows, _) = repl_completion_layout(content, comp.items.len(), 0).unwrap();
        assert_eq!(rows, 6);
        assert_eq!(rect.bottom(), content.bottom() - 1);
    }

    #[test]
    fn run_prompt_detects_interactive_shells() {
        assert!(is_interactive_shell_command("pwsh"));
        assert!(is_interactive_shell_command("powershell -NoLogo"));
        assert!(is_interactive_shell_command("cmd"));
        assert!(!is_interactive_shell_command("pwsh -Command echo hi"));
        assert!(!is_interactive_shell_command("cmd /C dir"));
        assert!(!is_interactive_shell_command("python --version"));
    }

    #[cfg(windows)]
    #[test]
    fn term_action_opens_terminal_panel() {
        let mut app = EngawaApp::new();
        app.execute_action("term", &InvocationContext::Global)
            .unwrap();
        let focused = app.workspace.focus_panel.expect("terminal focused");
        assert!(matches!(
            app.workspace.panel(focused).map(|panel| &panel.content),
            Some(PanelContent::Terminal(_))
        ));
        let text = app.handle_ipc_request(IpcRequest::ReadBuffer { panel: focused.0 });
        assert!(matches!(text, IpcResponse::Ok(IpcValue::Text(_))));
    }

    #[cfg(windows)]
    #[test]
    fn scroll_panel_wheel_scrolls_terminal_history() {
        use canvat::MouseEvent;
        let mut app = EngawaApp::new();
        let pid = app
            .workspace
            .add_terminal_panel(
                None,
                Some("cmd.exe /C \"for /L %i in (1,1,80) do @echo line-%i\"".into()),
                None,
                None,
            )
            .unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while std::time::Instant::now() < deadline {
            let ready = app
                .workspace
                .panel(pid)
                .is_some_and(|panel| match &panel.content {
                    PanelContent::Terminal(terminal) => terminal.scrollback_len() >= 3,
                    _ => false,
                });
            if ready {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        let layout = app.workspace.layout(120, 36, 0);
        let geom = layout.panel(pid).expect("terminal panel geometry");
        let m = MouseEvent {
            x: geom.content.x + 2,
            y: geom.content.y + 2,
            x_frac: 0,
            y_frac: 0,
            kind: MouseKind::ScrollUp,
            clicks: 0,
            ctrl: false,
            alt: false,
            shift: false,
            wheel_x: 0,
            wheel_y: 120,
        };
        app.scroll_panel(pid, geom, m, -3);
        let offset = app
            .workspace
            .panel(pid)
            .and_then(|panel| match &panel.content {
                PanelContent::Terminal(terminal) => Some(terminal.history_offset()),
                _ => None,
            })
            .unwrap_or(0);
        assert_eq!(offset, 3);
    }

    #[test]
    fn scrollbar_drag_works_for_output_and_follow_tail_repl() {
        use crate::headless::HeadlessContext;
        let mut app = EngawaApp::new();
        let right = app.workspace.columns[1].id;
        let output_text = (0..120)
            .map(|index| format!("line {index:02}"))
            .collect::<Vec<_>>()
            .join("\n");
        let output_panel =
            app.workspace
                .add_output_panel(Some(right), "Long output".into(), output_text);
        let repl_panel = app.workspace.add_repl_panel(Some(right));
        if let Some(panel) = app.workspace.panel_mut(repl_panel)
            && let PanelContent::Repl(repl) = &mut panel.content
        {
            for index in 0..120 {
                repl.push_line(&format!("repl line {index:02}"));
            }
        }
        let mut ctx = HeadlessContext::new(120, 30);
        let mut screen = Buffer::new(120, 30);
        let mut view = screen.view();
        app.draw(&mut view);
        let layout = app.workspace.layout(120, 30, 0);
        let geom = layout.panel(output_panel).expect("output geometry");
        let mouse = |x, y, kind| MouseEvent {
            x,
            y,
            x_frac: 0,
            y_frac: 0,
            kind,
            clicks: 0,
            ctrl: false,
            alt: false,
            shift: false,
            wheel_x: 0,
            wheel_y: 0,
        };
        let output_view_row =
            |app: &EngawaApp| match &app.workspace.panel(output_panel).unwrap().content {
                PanelContent::Output(output) => output.buffer.view_row(),
                _ => panic!("expected output panel"),
            };
        let sx = geom.content.right().saturating_sub(1);
        let top_y = geom.content.y;
        let bottom_y = geom.content.bottom().saturating_sub(1);
        app.handle_mouse(
            &mut ctx,
            mouse(sx, bottom_y, MouseKind::Down(MouseButton::Left)),
        );
        let bottom_row = output_view_row(&app);
        let expected_max = 120usize.saturating_sub(geom.content.h as usize);
        assert_eq!(
            bottom_row, expected_max,
            "clicking track bottom reaches end"
        );
        app.handle_mouse(
            &mut ctx,
            mouse(sx, top_y, MouseKind::Drag(MouseButton::Left)),
        );
        assert_eq!(output_view_row(&app), 0, "dragging to top reaches start");
        app.handle_mouse(
            &mut ctx,
            mouse(sx, bottom_y, MouseKind::Drag(MouseButton::Left)),
        );
        assert_eq!(
            output_view_row(&app),
            expected_max,
            "dragging to bottom reaches end"
        );
        app.handle_mouse(
            &mut ctx,
            mouse(sx, bottom_y, MouseKind::Up(MouseButton::Left)),
        );
        assert!(app.scroll_drag.is_none());
        app.handle_mouse(&mut ctx, mouse(sx, top_y, MouseKind::Move));
        assert_eq!(ctx.cursor, PointerShape::ResizeVertical);

        // REPL output follows its tail once, but dragging the scrollbar must
        // not be snapped back on the next frame, and new output should not
        // pull the view down while the user is reading history.
        let mut screen = Buffer::new(120, 30);
        let mut view = screen.view();
        app.draw(&mut view);
        let layout = app.workspace.layout(120, 30, 0);
        let geom = layout.panel(repl_panel).expect("repl geometry");
        let repl_view_row =
            |app: &EngawaApp| match &app.workspace.panel(repl_panel).unwrap().content {
                PanelContent::Repl(repl) => repl.output.view_row(),
                _ => panic!("expected repl panel"),
            };
        let sx = geom.content.right().saturating_sub(1);
        app.handle_mouse(
            &mut ctx,
            mouse(sx, geom.content.y, MouseKind::Down(MouseButton::Left)),
        );
        assert_eq!(repl_view_row(&app), 0);
        app.handle_mouse(
            &mut ctx,
            mouse(sx, geom.content.y, MouseKind::Up(MouseButton::Left)),
        );
        let mut screen = Buffer::new(120, 30);
        let mut view = screen.view();
        app.draw(&mut view);
        assert_eq!(repl_view_row(&app), 0, "scroll position survives redraw");
        if let Some(panel) = app.workspace.panel_mut(repl_panel)
            && let PanelContent::Repl(repl) = &mut panel.content
        {
            repl.push_line("new output while reading history");
        }
        let mut screen = Buffer::new(120, 30);
        let mut view = screen.view();
        app.draw(&mut view);
        assert_eq!(repl_view_row(&app), 0, "tail does not yank while scrolled");
    }

    #[test]
    fn path_expansion_handles_env_vars_and_tilde() {
        let lookup = |name: &str| match name {
            "FOO" => Some("C:/tmp/foo".to_string()),
            "HOME" => Some("/home/me".to_string()),
            _ => None,
        };
        assert_eq!(expand_path_with("%FOO%/sub", &lookup), "C:/tmp/foo/sub");
        assert_eq!(expand_path_with("$FOO\\sub", &lookup), "C:/tmp/foo\\sub");
        assert_eq!(expand_path_with("${FOO}/sub", &lookup), "C:/tmp/foo/sub");
        assert_eq!(
            expand_path_with("~/docs", &lookup),
            format!("/home/me{}docs", std::path::MAIN_SEPARATOR)
        );
        assert_eq!(expand_path_with("%UNKNOWN%/x", &lookup), "%UNKNOWN%/x");
    }

    #[test]
    fn path_completion_suggests_matches_common_prefix_and_directories() {
        let base = temp_base("path-complete");
        std::fs::write(base.join("alpha.txt"), b"1").unwrap();
        std::fs::write(base.join("alps.txt"), b"2").unwrap();
        std::fs::create_dir_all(base.join("gamma")).unwrap();
        let candidates = complete_path_candidates("al", &base);
        assert_eq!(candidates, vec!["alpha.txt", "alps.txt"]);
        assert_eq!(longest_common_prefix(&candidates), "alp");
        assert_eq!(complete_path_candidates("alph", &base), vec!["alpha.txt"]);
        let dir_candidates = complete_path_candidates("gam", &base);
        assert_eq!(dir_candidates.len(), 1);
        assert!(dir_candidates[0].starts_with("gamma"));
        assert!(dir_candidates[0].ends_with(std::path::MAIN_SEPARATOR));
        let absolute_prefix = base.join("alph").display().to_string();
        let absolute_candidates = complete_path_candidates(&absolute_prefix, &base);
        assert_eq!(absolute_candidates.len(), 1);
        assert!(Path::new(&absolute_candidates[0]).ends_with("alpha.txt"));

        let mut app = EngawaApp::new();
        app.workspace = Workspace::new(&base);
        let pid = app.workspace.columns[0].panels[0].id;
        app.open_path_prompt(pid);
        if let Some(Modal::Prompt { input, .. }) = app.modal.as_mut() {
            input.set_text("al");
            input.set_cursor(2);
        }
        let mut ctx = crate::headless::HeadlessContext::new(120, 30);
        let tab = KeyEvent {
            key: Key::Tab,
            ctrl: false,
            alt: false,
            shift: false,
        };
        app.modal_key_action(&mut ctx, tab);
        if let Some(Modal::Prompt { input, error, .. }) = app.modal.as_ref() {
            assert_eq!(input.text(), "alp");
            assert!(error.is_none());
        }
        app.modal_key_action(&mut ctx, tab);
        if let Some(Modal::Prompt { error, input, .. }) = app.modal.as_ref() {
            assert_eq!(input.text(), "alp");
            assert!(
                error
                    .as_deref()
                    .is_some_and(|error| error.contains("2 matches")),
                "{error:?}"
            );
        }
        if let Some(Modal::Prompt { input, .. }) = app.modal.as_mut() {
            input.set_text("alph");
            input.set_cursor(4);
        }
        app.modal_key_action(&mut ctx, tab);
        if let Some(Modal::Prompt { input, error, .. }) = app.modal.as_ref() {
            assert!(input.text().ends_with("alpha.txt"), "{:?}", input.text());
            assert!(error.is_none());
        }
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn places_favorite_dirfirst_and_copypath_actions_work() {
        let base = temp_base("places-actions");
        let child = base.join("child");
        std::fs::create_dir_all(&child).unwrap();
        std::fs::write(child.join("note.txt"), b"x").unwrap();
        let mut app = EngawaApp::new();
        app.workspace = Workspace::new(&base);
        let pid = app.workspace.columns[0].panels[0].id;
        let context = app.workspace.context_for_panel(pid).unwrap();

        app.execute_action("fav", &context).unwrap();
        assert!(app.workspace.is_favorite_dir(&base));
        app.execute_action("dirfirst", &context).unwrap();
        if let Some(PanelContent::Directory(dir)) =
            app.workspace.panel(pid).map(|panel| &panel.content)
        {
            assert!(!dir.dirs_first);
        }
        app.execute_action("dirfirst", &context).unwrap();

        app.execute_action("places", &context).unwrap();
        let places_panel = app.workspace.focus_panel.unwrap();
        let places_text = match &app.workspace.panel(places_panel).unwrap().content {
            PanelContent::Places(places) => places.buffer.text().to_string(),
            other => panic!("expected places panel, got {}", other.kind_name()),
        };
        assert!(places_text.contains(&base.display().to_string()));
        assert!(
            app.workspace
                .replace_places_with_directory(places_panel, base.clone())
        );
        assert!(matches!(
            app.workspace.panel(places_panel).map(|panel| &panel.content),
            Some(PanelContent::Directory(dir)) if dir.path == base
        ));

        if let Some(PanelContent::Directory(dir)) =
            app.workspace.panel_mut(pid).map(|panel| &mut panel.content)
        {
            dir.set_path(&child);
            dir.click_row(0, false, false);
        }
        let child_context = app.workspace.context_for_panel(pid).unwrap();
        app.execute_action("copypath", &child_context).unwrap();
        let mut ctx = crate::headless::HeadlessContext::new(120, 30);
        app.flush_pending_clipboards(&mut ctx);
        let expected_path = child.join("note.txt").display().to_string();
        assert_eq!(ctx.clipboard.as_deref(), Some(expected_path.as_str()));
        // Missing paths fail cleanly instead of launching a shell/application.
        assert!(crate::fs_ops::open_with_system(&base.join("missing")).is_err());
        assert!(crate::fs_ops::reveal_in_file_manager(&base.join("missing")).is_err());
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn hidden_selected_search_results_are_never_operated_on() {
        let base = temp_base("hidden-selection");
        let visible = base.join("alpha.txt");
        let hidden_one = base.join("beta.txt");
        let hidden_two = base.join("gamma.txt");
        for path in [&visible, &hidden_one, &hidden_two] {
            std::fs::write(path, b"x").unwrap();
        }
        let mut app = EngawaApp::new();
        app.workspace = Workspace::new(&base);
        let search = app.workspace.add_search_panel(None, base.clone());
        if let Some(PanelContent::Search(search)) = app
            .workspace
            .panel_mut(search)
            .map(|panel| &mut panel.content)
        {
            search.results = vec![visible.clone(), hidden_one.clone(), hidden_two.clone()];
            search.done = true;
            search.rebuild();
        }
        app.workspace.focus_panel = Some(search);
        let context = app.workspace.context_for_panel(search).unwrap();
        app.execute_action("all", &context).unwrap();
        if let Some(PanelContent::Search(search)) = app
            .workspace
            .panel_mut(search)
            .map(|panel| &mut panel.content)
        {
            search.result_filter = "alpha".into();
            search.rebuild();
            assert_eq!(search.visible_selected_paths(), vec![visible.clone()]);
            assert_eq!(
                search.hidden_selected_paths(),
                vec![hidden_one.clone(), hidden_two.clone()]
            );
        }

        // The visible selected item is operated on; hidden selected items are
        // reported and ignored rather than silently included.
        app.execute_action("rm", &context).unwrap();
        match app.modal.take() {
            Some(Modal::Confirm {
                message,
                purpose: ConfirmPurpose::Operation { plan },
                ..
            }) => {
                assert_eq!(plan.source_paths(), vec![visible.clone()]);
                assert!(
                    message
                        .contains("2 selected item(s) are hidden by the current filter (ignored)"),
                    "{message}"
                );
                assert!(message.contains("alpha.txt"), "{message}");
                assert!(!message.contains("beta.txt"), "{message}");
                assert!(!message.contains("gamma.txt"), "{message}");
            }
            _ => panic!("expected delete confirmation for visible selection"),
        }

        // If every selected item is hidden, refuse instead of targeting
        // something else or silently operating on invisible files.
        if let Some(PanelContent::Search(search)) = app
            .workspace
            .panel_mut(search)
            .map(|panel| &mut panel.content)
        {
            search.selected.clear();
            search.selected.insert(hidden_one.clone());
            search.selected.insert(hidden_two.clone());
            search.rebuild();
        }
        let err = app.execute_action("rm", &context).unwrap_err();
        assert!(err.contains("hidden by the current filter"), "{err}");
        assert!(app.modal.is_none());
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn drag_move_builds_confirmed_operation_plan() {
        let base = temp_base("drag-plan");
        let source_dir = base.join("src");
        let dest_dir = base.join("dst");
        std::fs::create_dir_all(&source_dir).unwrap();
        std::fs::create_dir_all(&dest_dir).unwrap();
        let source = source_dir.join("payload.txt");
        std::fs::write(&source, b"payload").unwrap();
        let mut app = EngawaApp::new();
        app.workspace = Workspace::new(&source_dir);
        let source_panel = app.workspace.columns[0].panels[0].id;
        let right = app.workspace.columns[1].id;
        let dest_panel = app
            .workspace
            .add_directory_panel(Some(right), dest_dir.clone());
        let mut ctx = crate::headless::HeadlessContext::new(120, 34);
        let mut screen = Buffer::new(120, 34);
        let mut view = screen.view();
        app.draw(&mut view);
        let layout = app.workspace.layout(120, 34, 0);
        let dest_geom = layout.panel(dest_panel).unwrap();
        let drop = test_mouse(
            dest_geom.content.x + 2,
            dest_geom.content.y + 2,
            MouseKind::Up(MouseButton::Left),
        );
        app.file_drag = Some(FileDragState {
            source_panel,
            sources: vec![source.clone()],
            hover_drop: None,
            gesture: DragGesture::Left,
        });
        app.finish_file_drag(&layout, drop);
        match app.modal.as_ref() {
            Some(Modal::Confirm {
                title,
                message,
                purpose: ConfirmPurpose::Operation { plan },
                allow_skip,
            }) => {
                assert!(!allow_skip);
                assert_eq!(plan.kind, OperationKind::Move);
                assert_eq!(plan.confirmation, ConfirmationPolicy::Danger);
                assert_eq!(plan.source_paths(), vec![source.clone()]);
                assert_eq!(plan.target.as_deref(), Some(dest_dir.as_path()));
                assert_eq!(plan.entries.len(), 1);
                assert_eq!(plan.entries[0].source_len, 7);
                assert!(!plan.entries[0].source_is_dir);
                assert!(title.contains("Confirm move"), "{title}");
                assert!(message.contains("1 dragged item(s)"), "{message}");
                assert!(message.contains(&source.display().to_string()));
            }
            _ => panic!("expected drag move confirmation"),
        }
        assert!(source.exists());
        assert!(!dest_dir.join("payload.txt").exists());
        app.submit_confirm(&mut ctx, false);
        let tasks = app.tasks.snapshot();
        assert_eq!(tasks.len(), 1);
        let rec = app
            .tasks
            .wait_for(tasks[0].id, std::time::Duration::from_secs(5))
            .unwrap();
        assert_eq!(rec.status, TaskStatus::Done);
        assert!(!source.exists());
        assert_eq!(
            std::fs::read(dest_dir.join("payload.txt")).unwrap(),
            b"payload"
        );
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn keymap_routes_shortcuts_and_custom_bindings_through_dispatcher() {
        let base = temp_base("keymap-dispatch");
        std::fs::write(base.join("alpha.txt"), b"a").unwrap();
        let mut app = EngawaApp::new();
        app.workspace = Workspace::new(&base);
        let pid = app.workspace.columns[0].panels[0].id;
        app.workspace.focus_panel = Some(pid);
        app.workspace.focus_command = None;
        let mut ctx = crate::headless::HeadlessContext::new(100, 30);

        // Default global binding F1 -> help.
        app.handle_key(&mut ctx, test_key(Key::F(1)));
        let action = app.last_action.as_ref().expect("dispatched help");
        assert_eq!(action.name, "help");
        assert_eq!(action.source, ActionSource::Shortcut);
        assert!(
            app.workspace
                .columns
                .iter()
                .flat_map(|c| c.panels.iter())
                .any(|panel| matches!(panel.content, PanelContent::Help(_)))
        );

        // Default Directory binding F5 -> ls.
        app.workspace.focus_panel = Some(pid);
        app.workspace.focus_command = None;
        app.handle_key(&mut ctx, test_key(Key::F(5)));
        let action = app.last_action.as_ref().expect("dispatched ls");
        assert_eq!(action.name, "ls");
        assert_eq!(action.source, ActionSource::Shortcut);
        assert_eq!(app.status, "Directory refreshed");

        // Runtime-configurable binding via bind-key.
        app.bind_key(KeyScope::Directory, "F6", "hash").unwrap();
        assert_eq!(
            app.keymap().resolve(
                &[KeyScope::Directory, KeyScope::Global],
                KeyChord::parse("F6").unwrap()
            ),
            Some("hash")
        );
        app.handle_key(&mut ctx, test_key(Key::F(6)));
        let action = app.last_action.as_ref().expect("dispatched hash");
        assert_eq!(action.name, "hash");
        assert_eq!(action.source, ActionSource::Shortcut);
        assert_eq!(app.tasks.snapshot().len(), 1);

        // Direct non-shortcut entry points also pass through the dispatcher
        // with their source recorded.
        let context = app.workspace.context_for_panel(pid).unwrap();
        let reply = app.handle_host_payload(HostPayload::Action {
            name: "ls".into(),
            context: context.clone(),
        });
        assert!(matches!(reply, HostReply::Void));
        assert_eq!(
            app.last_action.as_ref().map(|action| action.source),
            Some(ActionSource::Scheme)
        );
        let response = app.handle_ipc_request(crate::ipc::IpcRequest::InvokeCommand {
            panel: Some(pid.0),
            name: "ls".into(),
        });
        assert!(matches!(response, crate::ipc::IpcResponse::Ok(_)));
        assert_eq!(
            app.last_action.as_ref().map(|action| action.source),
            Some(ActionSource::Ipc)
        );
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn bind_key_host_message_installs_custom_shortcut() {
        let base = temp_base("scheme-bind-key");
        std::fs::write(base.join("alpha.txt"), b"a").unwrap();
        let mut app = EngawaApp::new_headless(&base);
        let mut ctx = crate::headless::HeadlessContext::new(100, 30);
        app.handle_event(&mut ctx, Event::Tick);
        assert!(
            crate::scheme::builtin_names()
                .iter()
                .any(|name| name == "bind-key"),
            "Scheme bind-key builtin must be registered"
        );
        let reply = app.handle_host_payload(HostPayload::BindKey {
            scope: "Directory".into(),
            chord: "F6".into(),
            command: "ls".into(),
        });
        assert!(matches!(reply, HostReply::Void));
        let chord = KeyChord::parse("F6").unwrap();
        assert_eq!(
            app.keymap().resolve(&[KeyScope::Directory], chord),
            Some("ls")
        );
        let pid = app.workspace.columns[0].panels[0].id;
        app.workspace.focus_panel = Some(pid);
        app.workspace.focus_command = None;
        app.handle_key(&mut ctx, test_key(Key::F(6)));
        assert_eq!(
            app.last_action.as_ref().map(|action| action.name.as_str()),
            Some("ls")
        );
        assert_eq!(
            app.last_action.as_ref().map(|action| action.source),
            Some(ActionSource::Shortcut)
        );
        let bad_scope = app.handle_host_payload(HostPayload::BindKey {
            scope: "no-such-scope".into(),
            chord: "F6".into(),
            command: "ls".into(),
        });
        assert!(matches!(bad_scope, HostReply::Err(_)));
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn command_availability_and_hover_hint_explain_unavailable_actions() {
        let base = temp_base("command-hints");
        std::fs::write(base.join("alpha.txt"), b"a").unwrap();
        let mut app = EngawaApp::new();
        app.workspace = Workspace::new(&base);
        let pid = app.workspace.columns[0].panels[0].id;
        app.workspace.focus_panel = Some(pid);
        app.workspace.focus_command = None;
        let context = app.workspace.context_for_panel(pid).unwrap();

        let cmp = app.command_hint("cmp", &context);
        assert!(
            cmp.contains("Open a Compare panel for exactly two selected items"),
            "{cmp}"
        );
        assert!(cmp.contains("unavailable"), "{cmp}");
        assert!(cmp.contains("requires exactly 2"), "{cmp}");
        let paste = app.command_hint("paste", &context);
        assert!(paste.contains("unavailable"), "{paste}");
        assert!(paste.contains("file clipboard is empty"), "{paste}");
        let help = app.command_hint("help", &context);
        assert!(
            help.contains("List commands for the current context"),
            "{help}"
        );
        assert!(!help.contains("unavailable"), "{help}");

        // Hovering a command bar token shows its summary in the drag strip.
        app.workspace.global_command.set_text("help");
        app.refresh_command_annotations();
        let mut screen = Buffer::new(100, 30);
        let mut view = screen.view();
        app.draw(&mut view);
        let mut ctx = crate::headless::HeadlessContext::new(100, 30);
        app.handle_mouse(&mut ctx, test_mouse(1, 0, MouseKind::Move));
        let hint = app.hover_hint.clone().expect("command hover hint");
        assert!(hint.contains("help — List commands"), "{hint}");
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn conflict_modal_supports_overwrite_all_and_skip_all() {
        let base = temp_base("conflict-all");
        let src = base.join("src");
        let dst = base.join("dst");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::create_dir_all(&dst).unwrap();
        let first = src.join("first.txt");
        let second = src.join("second.txt");
        let fresh = src.join("fresh.txt");
        std::fs::write(&first, b"new-first").unwrap();
        std::fs::write(&second, b"new-second").unwrap();
        std::fs::write(&fresh, b"fresh").unwrap();
        std::fs::write(dst.join("first.txt"), b"old-first").unwrap();
        std::fs::write(dst.join("second.txt"), b"old-second").unwrap();
        let mut app = EngawaApp::new();
        app.workspace = Workspace::new(&src);
        let mut ctx = crate::headless::HeadlessContext::new(120, 34);
        let sources = vec![first.clone(), second.clone(), fresh.clone()];

        // K skips every conflicting file while still copying non-conflicting
        // files from the same plan.
        app.request_transfer(sources.clone(), dst.clone(), false);
        let plan_panel = app.workspace.focus_panel.expect("operation plan panel");
        let plan_context = app.workspace.context_for_panel(plan_panel).unwrap();
        app.execute_action("apply", &plan_context).unwrap();
        assert!(matches!(
            app.modal,
            Some(Modal::Confirm {
                purpose: ConfirmPurpose::ResolveConflict { .. },
                ..
            })
        ));
        app.handle_key(&mut ctx, test_key(Key::Char('k')));
        assert!(app.modal.is_none());
        let tasks = app.tasks.snapshot();
        assert_eq!(tasks.len(), 1, "only the fresh file should be copied");
        let rec = app
            .tasks
            .wait_for(tasks[0].id, std::time::Duration::from_secs(5))
            .unwrap();
        assert_eq!(rec.status, TaskStatus::Done, "{:?}", rec.message);
        assert_eq!(std::fs::read(dst.join("first.txt")).unwrap(), b"old-first");
        assert_eq!(
            std::fs::read(dst.join("second.txt")).unwrap(),
            b"old-second"
        );
        assert_eq!(std::fs::read(dst.join("fresh.txt")).unwrap(), b"fresh");

        // O overwrites all conflicts and copies the non-conflicting file.
        app.tasks.clear_finished();
        app.request_transfer(sources, dst.clone(), false);
        let plan_panel = app.workspace.focus_panel.expect("operation plan panel");
        let plan_context = app.workspace.context_for_panel(plan_panel).unwrap();
        app.execute_action("apply", &plan_context).unwrap();
        app.handle_key(&mut ctx, test_key(Key::Char('o')));
        let tasks = app.tasks.snapshot();
        assert_eq!(tasks.len(), 3);
        for task in tasks {
            let rec = app
                .tasks
                .wait_for(task.id, std::time::Duration::from_secs(5))
                .unwrap();
            assert_eq!(rec.status, TaskStatus::Done, "{:?}", rec.message);
        }
        assert_eq!(std::fs::read(dst.join("first.txt")).unwrap(), b"new-first");
        assert_eq!(
            std::fs::read(dst.join("second.txt")).unwrap(),
            b"new-second"
        );
        assert_eq!(std::fs::read(dst.join("fresh.txt")).unwrap(), b"fresh");
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn preview_panel_follows_cursor_pins_and_accepts_manual_drop() {
        let base = temp_base("preview-modes");
        let alpha = base.join("alpha.txt");
        let beta = base.join("beta.txt");
        let manual = base.join("manual.txt");
        std::fs::write(&alpha, "alpha-content").unwrap();
        std::fs::write(&beta, "beta-content").unwrap();
        std::fs::write(&manual, "manual-content").unwrap();
        let mut app = EngawaApp::new();
        app.workspace = Workspace::new(&base);
        let dir_panel = app.workspace.columns[0].panels[0].id;
        app.workspace.focus_panel = Some(dir_panel);
        app.workspace.focus_command = None;
        let dir_ctx = app.workspace.context_for_panel(dir_panel).unwrap();

        app.execute_action("preview", &dir_ctx).unwrap();
        let preview_panel = app.workspace.preview_panel().expect("preview panel");
        let preview_state =
            |app: &EngawaApp| match &app.workspace.panel(preview_panel).unwrap().content {
                PanelContent::Preview(preview) => (
                    preview.mode,
                    preview.path.clone(),
                    preview.buffer.text().to_string(),
                ),
                _ => panic!("expected preview panel"),
            };
        let (mode, path, text) = preview_state(&app);
        assert_eq!(mode, crate::panels::PreviewMode::Follow);
        assert_eq!(path.as_deref(), Some(alpha.as_path()));
        assert!(text.contains("alpha-content"), "{text}");
        assert!(
            app.workspace
                .panel(preview_panel)
                .unwrap()
                .title()
                .contains("Follow"),
            "{}",
            app.workspace.panel(preview_panel).unwrap().title()
        );

        // Moving the directory cursor updates Follow preview without stealing focus.
        app.workspace.focus_panel = Some(dir_panel);
        if let Some(PanelContent::Directory(dir)) = app
            .workspace
            .panel_mut(dir_panel)
            .map(|panel| &mut panel.content)
        {
            dir.move_cursor(1, false);
        }
        app.workspace.sync_preview_panels();
        assert_eq!(app.workspace.focus_panel, Some(dir_panel));
        let (mode, path, text) = preview_state(&app);
        assert_eq!(mode, crate::panels::PreviewMode::Follow);
        assert_eq!(path.as_deref(), Some(beta.as_path()));
        assert!(text.contains("beta-content"), "{text}");

        // Pin freezes the preview; moving the cursor no longer changes it.
        let preview_ctx = app.workspace.context_for_panel(preview_panel).unwrap();
        app.execute_action("pin", &preview_ctx).unwrap();
        assert_eq!(preview_state(&app).0, crate::panels::PreviewMode::Pin);
        if let Some(PanelContent::Directory(dir)) = app
            .workspace
            .panel_mut(dir_panel)
            .map(|panel| &mut panel.content)
        {
            dir.move_cursor(-1, false);
        }
        app.workspace.sync_preview_panels();
        let (mode, path, text) = preview_state(&app);
        assert_eq!(mode, crate::panels::PreviewMode::Pin);
        assert_eq!(path.as_deref(), Some(beta.as_path()));
        assert!(text.contains("beta-content"), "{text}");

        // Toggling pin resumes Follow and immediately follows the current cursor.
        app.execute_action("pin", &preview_ctx).unwrap();
        app.workspace.sync_preview_panels();
        let (mode, path, text) = preview_state(&app);
        assert_eq!(mode, crate::panels::PreviewMode::Follow);
        assert_eq!(path.as_deref(), Some(alpha.as_path()));
        assert!(text.contains("alpha-content"), "{text}");

        // Dropping/opening a file onto a Preview panel pins it as Manual.
        app.open_paths_at_panel(preview_panel, vec![manual.clone()]);
        let (mode, path, text) = preview_state(&app);
        assert_eq!(mode, crate::panels::PreviewMode::Manual);
        assert_eq!(path.as_deref(), Some(manual.as_path()));
        assert!(text.contains("manual-content"), "{text}");
        if let Some(PanelContent::Directory(dir)) = app
            .workspace
            .panel_mut(dir_panel)
            .map(|panel| &mut panel.content)
        {
            dir.move_cursor(1, false);
        }
        app.workspace.sync_preview_panels();
        let (mode, path, _) = preview_state(&app);
        assert_eq!(mode, crate::panels::PreviewMode::Manual);
        assert_eq!(path.as_deref(), Some(manual.as_path()));

        // Preview mode/path/follow source persist with the workspace layout.
        let persisted = app.workspace.serialize_persistence();
        let mut restored = Workspace::new(&base);
        assert!(restored.restore_persistence(&persisted));
        let restored_preview = restored.preview_panel().expect("restored preview");
        match &restored.panel(restored_preview).unwrap().content {
            PanelContent::Preview(preview) => {
                assert_eq!(preview.mode, crate::panels::PreviewMode::Manual);
                assert_eq!(preview.path.as_deref(), Some(manual.as_path()));
            }
            _ => panic!("expected restored preview"),
        }
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn f3_opens_persistent_preview_through_keymap() {
        let base = temp_base("preview-f3");
        std::fs::write(base.join("note.txt"), b"hello preview").unwrap();
        let mut app = EngawaApp::new();
        app.workspace = Workspace::new(&base);
        let dir_panel = app.workspace.columns[0].panels[0].id;
        app.workspace.focus_panel = Some(dir_panel);
        app.workspace.focus_command = None;
        let mut ctx = crate::headless::HeadlessContext::new(100, 30);
        app.handle_key(&mut ctx, test_key(Key::F(3)));
        assert_eq!(
            app.last_action.as_ref().map(|action| action.name.as_str()),
            Some("preview")
        );
        assert_eq!(
            app.last_action.as_ref().map(|action| action.source),
            Some(ActionSource::Shortcut)
        );
        let preview_panel = app.workspace.preview_panel().expect("preview panel");
        match &app.workspace.panel(preview_panel).unwrap().content {
            PanelContent::Preview(preview) => {
                assert_eq!(preview.mode, crate::panels::PreviewMode::Follow);
                assert!(preview.buffer.text().contains("hello preview"));
            }
            _ => panic!("expected preview panel"),
        }
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn quick_command_selector_filters_shows_shortcuts_and_dispatches() {
        let base = temp_base("quick-command");
        let mut app = EngawaApp::new();
        app.workspace = Workspace::new(&base);
        let dir_panel = app.workspace.columns[0].panels[0].id;
        app.workspace.focus_panel = Some(dir_panel);
        app.workspace.focus_command = None;
        let mut ctx = crate::headless::HeadlessContext::new(120, 34);

        app.handle_key(
            &mut ctx,
            KeyEvent {
                key: Key::Char('P'),
                ctrl: true,
                alt: false,
                shift: true,
            },
        );
        assert_eq!(
            app.last_action.as_ref().map(|action| action.name.as_str()),
            Some("more")
        );
        assert_eq!(
            app.last_action.as_ref().map(|action| action.source),
            Some(ActionSource::Shortcut)
        );
        match &app.modal {
            Some(Modal::QuickPick(state)) => {
                assert_eq!(state.kind, QuickPickKind::Command);
                let find = state
                    .items
                    .iter()
                    .find(|item| item.label == "find")
                    .expect("find command item");
                assert!(
                    find.detail.contains("Find in this directory"),
                    "{}",
                    find.detail
                );
                assert!(
                    find.detail.contains("Ctrl+F (Directory)"),
                    "{}",
                    find.detail
                );
                assert!(state.items.iter().any(|item| item.label == "more"));
                assert!(state.items.iter().any(|item| item.label == "locate"));
            }
            _ => panic!("expected quick command picker"),
        }
        for ch in "mkd".chars() {
            app.handle_key(&mut ctx, test_key(Key::Char(ch)));
        }
        {
            let Some(Modal::QuickPick(state)) = app.modal.as_ref() else {
                panic!("expected quick command picker");
            };
            assert_eq!(state.input.text(), "mkd");
            assert_eq!(
                state.selected_item().map(|item| item.label.as_str()),
                Some("mkdir")
            );
        }
        let mut screen = Buffer::new(120, 34);
        let mut view = screen.view();
        app.draw(&mut view);
        let rendered: String = (0..34)
            .map(|y| (0..120).map(|x| screen.cell(x, y).ch).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(rendered.contains("Commands"), "{rendered}");
        assert!(rendered.contains("mkdir"), "{rendered}");
        assert!(rendered.contains("Create a directory"), "{rendered}");

        app.handle_key(&mut ctx, test_key(Key::Enter));
        assert_eq!(
            app.last_action.as_ref().map(|action| action.name.as_str()),
            Some("mkdir")
        );
        assert_eq!(
            app.last_action.as_ref().map(|action| action.source),
            Some(ActionSource::Picker)
        );
        assert!(matches!(
            app.modal,
            Some(Modal::Prompt {
                purpose: PromptPurpose::Mkdir { .. },
                ..
            })
        ));

        // Commands unavailable in the invocation context stay visible but are
        // refused when submitted, with the reason shown in the picker.
        app.modal = None;
        let search = app.workspace.add_search_panel(None, base.clone());
        let search_ctx = app.workspace.context_for_panel(search).unwrap();
        app.execute_action("more", &search_ctx).unwrap();
        {
            let Some(Modal::QuickPick(state)) = app.modal.as_mut() else {
                panic!("expected quick command picker");
            };
            state.input.set_text("wdir");
            state.refresh_filtered(true);
            let item = state.selected_item().expect("wdir item");
            assert_eq!(item.label, "wdir");
            assert!(item.unavailable.is_some());
        }
        app.handle_key(&mut ctx, test_key(Key::Enter));
        match &app.modal {
            Some(Modal::QuickPick(state)) => {
                assert!(
                    state
                        .error
                        .as_deref()
                        .is_some_and(|error| error.contains("wdir")),
                    "{:?}",
                    state.error
                );
            }
            _ => panic!("picker should stay open for unavailable command"),
        }
        app.handle_key(&mut ctx, test_key(Key::Esc));
        assert!(app.modal.is_none());
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn quick_file_locate_scans_filters_and_opens_file_and_directory() {
        let base = temp_base("quick-locate");
        std::fs::create_dir_all(base.join("src")).unwrap();
        std::fs::write(base.join("alpha.txt"), b"a").unwrap();
        let main = base.join("src").join("main.rs");
        std::fs::write(&main, b"fn main() {}\n").unwrap();
        let mut app = EngawaApp::new();
        app.workspace = Workspace::new(&base);
        let dir_panel = app.workspace.columns[0].panels[0].id;
        app.workspace.focus_panel = Some(dir_panel);
        app.workspace.focus_command = None;
        let mut ctx = crate::headless::HeadlessContext::new(120, 34);
        let wait_scan = |app: &mut EngawaApp, ctx: &mut crate::headless::HeadlessContext| {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            loop {
                app.process_background(ctx);
                let done = matches!(
                    &app.modal,
                    Some(Modal::QuickPick(state))
                        if state.kind == QuickPickKind::Locate && !state.loading
                );
                if done {
                    break;
                }
                assert!(
                    std::time::Instant::now() < deadline,
                    "locate scan did not finish"
                );
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        };

        app.handle_key(
            &mut ctx,
            KeyEvent {
                key: Key::Char('p'),
                ctrl: true,
                alt: false,
                shift: false,
            },
        );
        assert_eq!(
            app.last_action.as_ref().map(|action| action.name.as_str()),
            Some("locate")
        );
        match &app.modal {
            Some(Modal::QuickPick(state)) => {
                assert_eq!(state.kind, QuickPickKind::Locate);
                assert_eq!(state.root.as_deref(), Some(base.as_path()));
            }
            _ => panic!("expected locate picker"),
        }
        wait_scan(&mut app, &mut ctx);
        {
            let Some(Modal::QuickPick(state)) = app.modal.as_mut() else {
                panic!("expected locate picker");
            };
            let labels: Vec<&str> = state.items.iter().map(|item| item.label.as_str()).collect();
            assert!(labels.contains(&"alpha.txt"), "{labels:?}");
            assert!(
                labels.iter().any(|label| label.ends_with("main.rs")),
                "{labels:?}"
            );
            state.input.set_text("main");
            state.refresh_filtered(true);
            assert!(
                state
                    .selected_item()
                    .is_some_and(|item| item.label.ends_with("main.rs")),
                "{:?}",
                state.selected_item().map(|item| &item.label)
            );
        }
        let mut screen = Buffer::new(120, 34);
        let mut view = screen.view();
        app.draw(&mut view);
        let rendered: String = (0..34)
            .map(|y| (0..120).map(|x| screen.cell(x, y).ch).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(rendered.contains("Locate in"), "{rendered}");
        assert!(rendered.contains("main.rs"), "{rendered}");
        app.handle_key(&mut ctx, test_key(Key::Enter));
        let editor = app.workspace.focus_panel.expect("editor focused");
        match &app.workspace.panel(editor).unwrap().content {
            PanelContent::Editor(editor) => {
                assert_eq!(editor.path.as_deref(), Some(main.as_path()))
            }
            _ => panic!("expected editor panel"),
        }

        // Locating a directory from a Directory context navigates it in place.
        let dir_ctx = app.workspace.context_for_panel(dir_panel).unwrap();
        app.execute_action("locate", &dir_ctx).unwrap();
        wait_scan(&mut app, &mut ctx);
        {
            let Some(Modal::QuickPick(state)) = app.modal.as_mut() else {
                panic!("expected locate picker");
            };
            state.input.set_text("src");
            state.refresh_filtered(true);
            assert!(
                state
                    .selected_item()
                    .is_some_and(|item| item.label == "src/"),
                "{:?}",
                state.selected_item().map(|item| &item.label)
            );
        }
        app.handle_key(&mut ctx, test_key(Key::Enter));
        assert_eq!(app.workspace.focus_panel, Some(dir_panel));
        match &app.workspace.panel(dir_panel).unwrap().content {
            PanelContent::Directory(dir) => assert_eq!(dir.path, base.join("src")),
            _ => panic!("expected directory panel"),
        }
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn colleft_and_colright_reorder_columns() {
        let mut app = EngawaApp::new();
        let first = app.workspace.columns[0].id;
        let second = app.workspace.columns[1].id;
        app.execute_action("colright", &InvocationContext::Column { column: first.0 })
            .unwrap();
        assert_eq!(app.workspace.columns[0].id, second);
        assert_eq!(app.workspace.columns[1].id, first);
        app.execute_action("colleft", &InvocationContext::Column { column: first.0 })
            .unwrap();
        assert_eq!(app.workspace.columns[0].id, first);
    }

    #[test]
    fn properties_command_opens_refreshes_and_supports_selection_summary() {
        let base = temp_base("properties-command");
        let file = base.join("note.txt");
        let sub = base.join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(&file, b"hello").unwrap();
        let mut app = EngawaApp::new();
        app.workspace = Workspace::new(&base);
        let dir_panel = app.workspace.columns[0].panels[0].id;
        if let Some(PanelContent::Directory(dir)) = app
            .workspace
            .panel_mut(dir_panel)
            .map(|panel| &mut panel.content)
        {
            let index = dir
                .entries
                .iter()
                .position(|entry| entry.name == "note.txt")
                .unwrap();
            dir.click_row(index, false, false);
        }
        app.workspace.focus_panel = Some(dir_panel);
        let dir_ctx = app.workspace.context_for_panel(dir_panel).unwrap();
        app.execute_action("props", &dir_ctx).unwrap();
        let props_panel = app.workspace.focus_panel.expect("properties panel");
        assert_eq!(
            app.workspace.panel(props_panel).unwrap().title(),
            "Properties (1)"
        );
        match &app.workspace.panel(props_panel).unwrap().content {
            PanelContent::Properties(properties) => {
                assert_eq!(properties.paths, vec![file.clone()]);
                let text = properties.buffer.text();
                assert!(text.contains(&file.display().to_string()), "{text}");
                assert!(text.contains("type: file"), "{text}");
                assert!(text.contains("size: 5 (5 B)"), "{text}");
                assert!(text.contains("encoding: utf-8"), "{text}");
                assert!(text.contains("hash: fnv1a64:"), "{text}");
            }
            _ => panic!("expected properties panel"),
        }
        // Re-running `props` in a Properties panel refreshes metadata in place.
        std::fs::write(&file, b"hello world").unwrap();
        let props_ctx = app.workspace.context_for_panel(props_panel).unwrap();
        app.execute_action("props", &props_ctx).unwrap();
        match &app.workspace.panel(props_panel).unwrap().content {
            PanelContent::Properties(properties) => {
                assert!(properties.buffer.text().contains("size: 11 (11 B)"));
            }
            _ => panic!("expected properties panel"),
        }
        assert!(
            app.status.contains("Properties refreshed"),
            "{}",
            app.status
        );

        // Explicit selection opens a multi-item summary in a new panel.
        app.workspace.focus_panel = Some(dir_panel);
        app.execute_action("all", &dir_ctx).unwrap();
        app.execute_action("props", &dir_ctx).unwrap();
        let multi_panel = app.workspace.focus_panel.expect("properties panel");
        assert_ne!(multi_panel, props_panel);
        assert_eq!(
            app.workspace.panel(multi_panel).unwrap().title(),
            "Properties (2)"
        );
        match &app.workspace.panel(multi_panel).unwrap().content {
            PanelContent::Properties(properties) => {
                assert_eq!(properties.paths.len(), 2);
                let text = properties.buffer.text();
                assert!(text.contains("items: 2"), "{text}");
                assert!(text.contains("files: 1"), "{text}");
                assert!(text.contains("directories: 1"), "{text}");
                assert!(text.contains("recursive"), "{text}");
            }
            _ => panic!("expected properties panel"),
        }
        std::fs::remove_dir_all(base).unwrap();
    }

    fn wait_for_compare_loaded(app: &mut EngawaApp, panel: PanelId) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            let loading = match app.workspace.panel(panel).map(|panel| &panel.content) {
                Some(PanelContent::Compare(compare)) => compare.loading,
                _ => panic!("expected compare panel"),
            };
            if !loading {
                return;
            }
            app.workspace.poll_compare_panels();
            assert!(
                std::time::Instant::now() < deadline,
                "compare panel timed out"
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    fn select_compare_entry(app: &mut EngawaApp, panel: PanelId, relative: &str) {
        let Some(PanelContent::Compare(compare)) = app
            .workspace
            .panel_mut(panel)
            .map(|panel| &mut panel.content)
        else {
            panic!("expected compare panel");
        };
        let index = compare
            .entries
            .iter()
            .position(|entry| entry.relative == Path::new(relative))
            .unwrap_or_else(|| panic!("missing compare entry {relative}"));
        compare.set_cursor_entry(index);
    }

    #[test]
    fn cmp_action_opens_compare_panel_for_two_selected_items() {
        let base = temp_base("cmp-open");
        let alpha = base.join("alpha.txt");
        let beta = base.join("beta.txt");
        std::fs::write(&alpha, b"alpha").unwrap();
        std::fs::write(&beta, b"beta!").unwrap();
        let mut app = EngawaApp::new();
        app.workspace = Workspace::new(&base);
        let dir_panel = app.workspace.columns[0].panels[0].id;
        if let Some(PanelContent::Directory(dir)) = app
            .workspace
            .panel_mut(dir_panel)
            .map(|panel| &mut panel.content)
        {
            let first = dir
                .entries
                .iter()
                .position(|entry| entry.name == "alpha.txt")
                .unwrap();
            let second = dir
                .entries
                .iter()
                .position(|entry| entry.name == "beta.txt")
                .unwrap();
            dir.click_row(first, false, false);
            dir.click_row(second, true, false);
        }
        app.workspace.focus_panel = Some(dir_panel);
        let dir_ctx = app.workspace.context_for_panel(dir_panel).unwrap();
        app.execute_action("cmp", &dir_ctx).unwrap();
        let compare_panel = app.workspace.focus_panel.expect("compare panel");
        assert_eq!(
            app.workspace.panel(compare_panel).unwrap().kind_name(),
            "compare"
        );
        assert_eq!(
            app.workspace.panel(compare_panel).unwrap().title(),
            "Compare alpha.txt ↔ beta.txt"
        );
        assert_eq!(
            app.workspace.panel(compare_panel).unwrap().command.text(),
            "next prev left right sync"
        );
        wait_for_compare_loaded(&mut app, compare_panel);
        match &app.workspace.panel(compare_panel).unwrap().content {
            PanelContent::Compare(compare) => {
                assert_eq!(compare.left, alpha);
                assert_eq!(compare.right, beta);
                assert_eq!(compare.entries.len(), 1);
                assert_eq!(
                    compare.entries[0].status,
                    crate::compare::CompareStatus::Modified
                );
                let text = compare.buffer.text();
                assert!(text.contains("[Modified"), "{text}");
                assert!(text.contains("differs at byte offset"), "{text}");
            }
            _ => panic!("expected compare panel"),
        }
        let compare_ctx = app.workspace.context_for_panel(compare_panel).unwrap();
        assert!(matches!(
            compare_ctx,
            InvocationContext::Panel { ref kind, .. } if kind == "compare"
        ));
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn compare_panel_navigates_modes_syncs_selectively_and_exports_differences() {
        let base = temp_base("compare-actions");
        let left = base.join("left");
        let right = base.join("right");
        std::fs::create_dir_all(left.join("nested")).unwrap();
        std::fs::create_dir_all(&right).unwrap();
        std::fs::write(left.join("a.txt"), b"same").unwrap();
        std::fs::write(right.join("a.txt"), b"same").unwrap();
        std::fs::write(left.join("changed.txt"), b"left-new").unwrap();
        std::fs::write(right.join("changed.txt"), b"right-old").unwrap();
        std::fs::write(left.join("pull.txt"), b"left-side").unwrap();
        std::fs::write(right.join("pull.txt"), b"right-source").unwrap();
        std::fs::write(left.join("both.txt"), b"left-both").unwrap();
        std::fs::write(right.join("both.txt"), b"right-both").unwrap();
        std::fs::write(left.join("only-left.txt"), b"added").unwrap();
        std::fs::write(right.join("only-right.txt"), b"extra").unwrap();
        std::fs::write(left.join("nested").join("deep.txt"), b"deep").unwrap();
        let mut app = EngawaApp::new();
        app.workspace = Workspace::new(&left);
        let compare_panel = app
            .workspace
            .add_compare_panel(None, left.clone(), right.clone());
        app.workspace.focus_panel = Some(compare_panel);
        let mut ctx = crate::headless::HeadlessContext::new(140, 42);
        wait_for_compare_loaded(&mut app, compare_panel);
        let compare_ctx = app.workspace.context_for_panel(compare_panel).unwrap();
        let (difference_count, total_entries) =
            match &app.workspace.panel(compare_panel).unwrap().content {
                PanelContent::Compare(compare) => (
                    compare
                        .entries
                        .iter()
                        .filter(|entry| !entry.status.equal())
                        .count(),
                    compare.entries.len(),
                ),
                _ => panic!("expected compare panel"),
            };
        assert!(difference_count >= 7, "{difference_count}");
        assert!(total_entries > difference_count);

        // `next` / `prev` jump between differences and wrap around.
        app.execute_action("next", &compare_ctx).unwrap();
        assert!(
            app.status.contains("Compare difference 1 of"),
            "{}",
            app.status
        );
        let first_diff_cursor = match &app.workspace.panel(compare_panel).unwrap().content {
            PanelContent::Compare(compare) => compare.cursor,
            _ => 0,
        };
        assert_eq!(first_diff_cursor, 1, "cursor 0 is the equal a.txt entry");
        app.execute_action("prev", &compare_ctx).unwrap();
        assert!(
            app.status.contains(&format!("of {difference_count}")),
            "{}",
            app.status
        );
        let wrapped_cursor = match &app.workspace.panel(compare_panel).unwrap().content {
            PanelContent::Compare(compare) => compare.cursor,
            _ => 0,
        };
        assert_ne!(wrapped_cursor, first_diff_cursor);

        // Differences-only filtering hides equal entries and restores on toggle.
        app.execute_action("diff", &compare_ctx).unwrap();
        match &app.workspace.panel(compare_panel).unwrap().content {
            PanelContent::Compare(compare) => {
                assert!(compare.only_differences);
                assert_eq!(compare.visible_indices().len(), difference_count);
                assert!(compare.buffer.text().contains("differences only"));
            }
            _ => panic!("expected compare panel"),
        }
        app.execute_action("diff", &compare_ctx).unwrap();

        // Mode cycling runs the worker and reaches size/time modes.
        app.execute_action("mode", &compare_ctx).unwrap();
        assert!(app.status.contains("size"), "{}", app.status);
        wait_for_compare_loaded(&mut app, compare_panel);
        assert!(matches!(
            &app.workspace.panel(compare_panel).unwrap().content,
            PanelContent::Compare(compare) if compare.mode == crate::compare::CompareMode::Size
        ));
        app.execute_action("mode", &compare_ctx).unwrap();
        wait_for_compare_loaded(&mut app, compare_panel);
        assert!(matches!(
            &app.workspace.panel(compare_panel).unwrap().content,
            PanelContent::Compare(compare) if compare.mode == crate::compare::CompareMode::Time
        ));
        app.execute_action("mode", &compare_ctx).unwrap();
        wait_for_compare_loaded(&mut app, compare_panel);
        assert!(matches!(
            &app.workspace.panel(compare_panel).unwrap().content,
            PanelContent::Compare(compare) if compare.mode == crate::compare::CompareMode::Content
        ));

        // `sync` copies an entry that exists on only one side and refreshes.
        select_compare_entry(&mut app, compare_panel, "only-left.txt");
        app.execute_action("sync", &compare_ctx).unwrap();
        let tasks = app.tasks.snapshot();
        assert_eq!(tasks.len(), 1);
        let rec = app
            .tasks
            .wait_for(tasks[0].id, std::time::Duration::from_secs(5))
            .unwrap();
        assert_eq!(rec.status, TaskStatus::Done, "{:?}", rec.message);
        app.process_background(&mut ctx);
        wait_for_compare_loaded(&mut app, compare_panel);
        assert_eq!(
            std::fs::read(right.join("only-left.txt")).unwrap(),
            b"added"
        );
        match &app.workspace.panel(compare_panel).unwrap().content {
            PanelContent::Compare(compare) => {
                let entry = compare
                    .entries
                    .iter()
                    .find(|entry| entry.relative == Path::new("only-left.txt"))
                    .unwrap();
                assert_eq!(entry.status, crate::compare::CompareStatus::Equal);
            }
            _ => panic!("expected compare panel"),
        }

        select_compare_entry(&mut app, compare_panel, "only-right.txt");
        app.execute_action("sync", &compare_ctx).unwrap();
        let tasks = app.tasks.snapshot();
        for task in tasks {
            let rec = app
                .tasks
                .wait_for(task.id, std::time::Duration::from_secs(5))
                .unwrap();
            assert_eq!(rec.status, TaskStatus::Done, "{:?}", rec.message);
        }
        app.process_background(&mut ctx);
        wait_for_compare_loaded(&mut app, compare_panel);
        assert_eq!(
            std::fs::read(left.join("only-right.txt")).unwrap(),
            b"extra"
        );

        // `sync` refuses an entry present on both sides; `left`/`right` pick a
        // destination and go through the conflict confirmation for overwrites.
        select_compare_entry(&mut app, compare_panel, "both.txt");
        let err = app.execute_action("sync", &compare_ctx).unwrap_err();
        assert!(err.contains("exists on both sides"), "{err}");

        select_compare_entry(&mut app, compare_panel, "changed.txt");
        app.execute_action("right", &compare_ctx).unwrap();
        assert!(matches!(
            app.modal,
            Some(Modal::Confirm {
                purpose: ConfirmPurpose::ResolveConflict { .. },
                ..
            })
        ));
        app.submit_confirm(&mut ctx, false);
        let tasks = app.tasks.snapshot();
        for task in tasks {
            let rec = app
                .tasks
                .wait_for(task.id, std::time::Duration::from_secs(5))
                .unwrap();
            assert_eq!(rec.status, TaskStatus::Done, "{:?}", rec.message);
        }
        app.process_background(&mut ctx);
        wait_for_compare_loaded(&mut app, compare_panel);
        assert_eq!(
            std::fs::read(right.join("changed.txt")).unwrap(),
            b"left-new"
        );

        select_compare_entry(&mut app, compare_panel, "pull.txt");
        app.execute_action("left", &compare_ctx).unwrap();
        assert!(matches!(
            app.modal,
            Some(Modal::Confirm {
                purpose: ConfirmPurpose::ResolveConflict { .. },
                ..
            })
        ));
        app.submit_confirm(&mut ctx, false);
        let tasks = app.tasks.snapshot();
        for task in tasks {
            let rec = app
                .tasks
                .wait_for(task.id, std::time::Duration::from_secs(5))
                .unwrap();
            assert_eq!(rec.status, TaskStatus::Done, "{:?}", rec.message);
        }
        app.process_background(&mut ctx);
        wait_for_compare_loaded(&mut app, compare_panel);
        assert_eq!(
            std::fs::read(left.join("pull.txt")).unwrap(),
            b"right-source"
        );

        // Export remaining differences to a new File Set panel.
        let mut expected = match &app.workspace.panel(compare_panel).unwrap().content {
            PanelContent::Compare(compare) => compare.difference_paths(),
            _ => panic!("expected compare panel"),
        };
        expected.sort();
        assert!(!expected.is_empty());
        app.execute_action("export", &compare_ctx).unwrap();
        let file_set_panel = app.workspace.focus_panel.expect("exported file set");
        assert_ne!(file_set_panel, compare_panel);
        assert_eq!(
            app.workspace.panel(file_set_panel).unwrap().kind_name(),
            "fileset"
        );
        match &app.workspace.panel(file_set_panel).unwrap().content {
            PanelContent::FileSet(set) => {
                let mut paths = set.paths.clone();
                paths.sort();
                assert_eq!(paths, expected);
            }
            _ => panic!("expected file set panel"),
        }
        assert!(app.status.contains("Exported"), "{}", app.status);
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn operation_plan_panel_reviews_skips_overwrites_renames_and_applies() {
        let base = temp_base("plan-panel");
        let src = base.join("src");
        let dst = base.join("dst");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::create_dir_all(&dst).unwrap();
        let first = src.join("a.txt");
        let second = src.join("b.txt");
        let renamed = dst.join("renamed.txt");
        std::fs::write(&first, b"new-a").unwrap();
        std::fs::write(&second, b"new-b").unwrap();
        std::fs::write(dst.join("b.txt"), b"old-b").unwrap();
        let mut app = EngawaApp::new();
        app.workspace = Workspace::new(&src);
        let mut ctx = crate::headless::HeadlessContext::new(120, 34);

        app.request_transfer(vec![first.clone(), second.clone()], dst.clone(), false);
        let panel = app.workspace.focus_panel.expect("operation plan panel");
        match &app.workspace.panel(panel).unwrap().content {
            PanelContent::OperationPlan(plan) => {
                assert_eq!(plan.plan.kind, OperationKind::Copy);
                assert_eq!(plan.len(), 2);
                let text = plan.buffer.text();
                assert!(text.contains("plan: Copy 2 item(s)"), "{text}");
                assert!(text.contains("conflict(s): 1"), "{text}");
                assert!(text.contains("[Conflict]"), "{text}");
                assert!(text.contains(&first.display().to_string()), "{text}");
                assert!(text.contains(&second.display().to_string()), "{text}");
            }
            _ => panic!("expected operation plan panel"),
        }
        let plan_ctx = app.workspace.context_for_panel(panel).unwrap();
        assert!(matches!(
            plan_ctx,
            InvocationContext::Panel { ref kind, .. } if kind == "operation-plan"
        ));
        assert_eq!(app.workspace.panel(panel).unwrap().title(), "Plan Copy (2)");

        // Navigate to the conflicting entry and exercise skip/overwrite toggles.
        app.handle_key(&mut ctx, test_key(Key::Down));
        match &app.workspace.panel(panel).unwrap().content {
            PanelContent::OperationPlan(plan) => assert_eq!(plan.cursor, 1),
            _ => panic!("expected operation plan panel"),
        }
        app.execute_action("skip", &plan_ctx).unwrap();
        match &app.workspace.panel(panel).unwrap().content {
            PanelContent::OperationPlan(plan) => {
                assert_eq!(plan.plan.entries[1].state, PlanEntryState::Skip);
                assert!(plan.buffer.text().contains("[Skip"));
            }
            _ => panic!("expected operation plan panel"),
        }
        app.execute_action("skip", &plan_ctx).unwrap();
        app.execute_action("overwrite", &plan_ctx).unwrap();
        match &app.workspace.panel(panel).unwrap().content {
            PanelContent::OperationPlan(plan) => {
                assert_eq!(plan.plan.entries[1].state, PlanEntryState::Overwrite);
                assert!(plan.buffer.text().contains("[Overwrite]"));
            }
            _ => panic!("expected operation plan panel"),
        }

        // Rename the target path through the prompt; state resets to Pending.
        app.execute_action("rename", &plan_ctx).unwrap();
        assert!(matches!(
            app.modal,
            Some(Modal::Prompt {
                purpose: PromptPurpose::RenamePlanTarget { panel: p, index: 1 },
                ..
            }) if p == panel
        ));
        if let Some(Modal::Prompt { input, .. }) = app.modal.as_mut() {
            input.set_text(renamed.display().to_string());
        }
        app.submit_prompt(&mut ctx);
        match &app.workspace.panel(panel).unwrap().content {
            PanelContent::OperationPlan(plan) => {
                assert_eq!(
                    plan.plan.entries[1].target.as_deref(),
                    Some(renamed.as_path())
                );
                assert_eq!(plan.plan.entries[1].state, PlanEntryState::Pending);
                assert!(plan.buffer.text().contains("renamed.txt"));
            }
            _ => panic!("expected operation plan panel"),
        }
        let err = app.execute_action("overwrite", &plan_ctx).unwrap_err();
        assert!(err.contains("no existing target"), "{err}");

        // Skip the first entry, then apply: only the renamed second entry runs.
        app.handle_key(&mut ctx, test_key(Key::Home));
        app.execute_action("skip", &plan_ctx).unwrap();
        app.execute_action("apply", &plan_ctx).unwrap();
        assert!(app.workspace.panel(panel).is_none());
        let tasks = app.tasks.snapshot();
        assert_eq!(tasks.len(), 1, "skipped entry must not spawn a task");
        for task in tasks {
            let rec = app
                .tasks
                .wait_for(task.id, std::time::Duration::from_secs(10))
                .unwrap();
            assert_eq!(rec.status, TaskStatus::Done, "{:?}", rec.message);
        }
        assert!(!dst.join("a.txt").exists());
        assert_eq!(std::fs::read(&renamed).unwrap(), b"new-b");
        assert_eq!(std::fs::read(dst.join("b.txt")).unwrap(), b"old-b");
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn move_confirmation_lists_scope_count_sources_and_destination() {
        let base = temp_base("move-confirm");
        let source_dir = base.join("src");
        let dest_dir = base.join("dst");
        std::fs::create_dir_all(&source_dir).unwrap();
        std::fs::create_dir_all(&dest_dir).unwrap();
        let first = source_dir.join("one.txt");
        let second = source_dir.join("two.txt");
        std::fs::write(&first, b"one").unwrap();
        std::fs::write(&second, b"two").unwrap();
        let mut app = EngawaApp::new();
        app.workspace = Workspace::new(&source_dir);
        let source_panel = app.workspace.columns[0].panels[0].id;
        let right = app.workspace.columns[1].id;
        app.workspace
            .add_directory_panel(Some(right), dest_dir.clone());
        app.workspace.focus_panel = Some(source_panel);
        if let Some(PanelContent::Directory(dir)) = app
            .workspace
            .panel_mut(source_panel)
            .map(|panel| &mut panel.content)
        {
            let one = dir
                .entries
                .iter()
                .position(|e| e.name == "one.txt")
                .unwrap();
            let two = dir
                .entries
                .iter()
                .position(|e| e.name == "two.txt")
                .unwrap();
            dir.click_row(one, false, false);
            dir.click_row(two, true, false);
        }
        let context = app.workspace.context_for_panel(source_panel).unwrap();
        let mut ctx = crate::headless::HeadlessContext::new(120, 34);

        app.execute_action("mv", &context).unwrap();
        match app.modal.as_ref() {
            Some(Modal::Prompt {
                title,
                purpose:
                    PromptPurpose::CopyTo {
                        sources,
                        move_op,
                        scope_label,
                        ..
                    },
                ..
            }) => {
                assert!(move_op);
                assert_eq!(sources.len(), 2);
                assert_eq!(scope_label, "2 selected item(s) in Directory");
                assert!(
                    title.contains("Move 2 selected item(s) in Directory"),
                    "{title}"
                );
            }
            _ => panic!("move prompt missing"),
        }
        if let Some(Modal::Prompt { input, .. }) = app.modal.as_mut() {
            input.set_text(dest_dir.display().to_string());
        }
        app.submit_prompt(&mut ctx);
        let plan_panel = app.workspace.focus_panel.expect("plan panel focused");
        match &app.workspace.panel(plan_panel).unwrap().content {
            PanelContent::OperationPlan(panel) => {
                assert_eq!(panel.plan.kind, OperationKind::Move);
                let sources = panel.plan.source_paths();
                assert_eq!(sources.len(), 2);
                assert!(sources.contains(&first) && sources.contains(&second));
                assert_eq!(panel.plan.target.as_deref(), Some(dest_dir.as_path()));
                let text = panel.buffer.text();
                assert!(text.contains("Move 2 item(s)"), "{text}");
                assert!(text.contains("2 selected item(s) in Directory"), "{text}");
                assert!(text.contains(&dest_dir.display().to_string()), "{text}");
                assert!(text.contains(&first.display().to_string()), "{text}");
                assert!(text.contains(&second.display().to_string()), "{text}");
                assert!(text.contains("irreversible"), "{text}");
            }
            _ => panic!("expected operation plan panel"),
        }
        // Cancelling the plan moves nothing.
        let plan_context = app.workspace.context_for_panel(plan_panel).unwrap();
        app.execute_action("cancel", &plan_context).unwrap();
        assert!(app.workspace.panel(plan_panel).is_none());
        assert!(first.exists() && second.exists());

        // Applying performs the move for exactly the listed files.
        app.execute_action("mv", &context).unwrap();
        if let Some(Modal::Prompt { input, .. }) = app.modal.as_mut() {
            input.set_text(dest_dir.display().to_string());
        }
        app.submit_prompt(&mut ctx);
        let plan_panel = app.workspace.focus_panel.expect("plan panel focused");
        let mut screen = Buffer::new(100, 30);
        let mut view = screen.view();
        app.draw(&mut view);
        let rendered: String = (0..30)
            .map(|y| (0..100).map(|x| screen.cell(x, y).ch).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(rendered.contains("Plan Move (2)"), "{rendered}");
        assert!(rendered.contains("irreversible"), "{rendered}");
        let plan_context = app.workspace.context_for_panel(plan_panel).unwrap();
        app.execute_action("apply", &plan_context).unwrap();
        let tasks = app.tasks.snapshot();
        assert_eq!(tasks.len(), 2, "one move task per source file");
        for task in &tasks {
            let rec = app
                .tasks
                .wait_for(task.id, std::time::Duration::from_secs(5))
                .unwrap();
            assert_eq!(rec.status, TaskStatus::Done);
        }
        assert!(!first.exists() && !second.exists());
        assert_eq!(std::fs::read(dest_dir.join("one.txt")).unwrap(), b"one");
        assert_eq!(std::fs::read(dest_dir.join("two.txt")).unwrap(), b"two");
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn search_file_scope_uses_cursor_then_explicit_selection() {
        let base = temp_base("search-scope");
        let first = base.join("first.txt");
        let second = base.join("second.txt");
        std::fs::write(&first, b"1").unwrap();
        std::fs::write(&second, b"2").unwrap();
        let mut app = EngawaApp::new();
        app.workspace = Workspace::new(&base);
        let search = app.workspace.add_search_panel(None, base.clone());
        if let Some(PanelContent::Search(search)) = app
            .workspace
            .panel_mut(search)
            .map(|panel| &mut panel.content)
        {
            search.results = vec![first.clone(), second.clone()];
            search.done = true;
            search.rebuild();
            assert_eq!(search.cursor_path(), Some(first.clone()));
            assert_eq!(search.selected_paths(), vec![first.clone()]);
        }
        app.workspace.focus_panel = Some(search);
        let context = app.workspace.context_for_panel(search).unwrap();

        // No selection: `rm` targets only the cursor result, never all results.
        app.execute_action("rm", &context).unwrap();
        match app.modal.take() {
            Some(Modal::Confirm {
                title,
                message,
                purpose: ConfirmPurpose::Operation { plan },
                ..
            }) => {
                assert_eq!(plan.kind, OperationKind::Delete);
                assert_eq!(plan.source_paths(), vec![first.clone()]);
                assert!(title.contains("1 item(s)"), "{title}");
                assert!(message.contains("1 cursor item in Search"), "{message}");
                assert!(message.contains(&first.display().to_string()));
                assert!(!message.contains("second.txt"), "{message}");
            }
            _ => panic!("expected search cursor delete confirmation"),
        }

        // `collect` also uses the cursor result when nothing is selected.
        app.execute_action("collect", &context).unwrap();
        let collected = app.workspace.focus_panel.unwrap();
        match &app.workspace.panel(collected).unwrap().content {
            PanelContent::FileSet(set) => assert_eq!(set.paths, vec![first.clone()]),
            _ => panic!("expected file set"),
        }

        // Explicitly selecting all results widens operations to that selection.
        app.execute_action("all", &context).unwrap();
        app.execute_action("rm", &context).unwrap();
        let plan_panel = app.workspace.focus_panel.expect("plan panel focused");
        match &app.workspace.panel(plan_panel).unwrap().content {
            PanelContent::OperationPlan(panel) => {
                assert_eq!(panel.plan.kind, OperationKind::Delete);
                assert_eq!(
                    panel.plan.source_paths(),
                    vec![first.clone(), second.clone()]
                );
                let text = panel.buffer.text();
                assert!(text.contains("2 selected item(s) in Search"), "{text}");
                assert!(text.contains(&first.display().to_string()), "{text}");
                assert!(text.contains(&second.display().to_string()), "{text}");
            }
            _ => panic!("expected operation plan panel"),
        }
        let plan_context = app.workspace.context_for_panel(plan_panel).unwrap();
        app.execute_action("cancel", &plan_context).unwrap();
        app.execute_action("fset", &context).unwrap();
        let from_selection = app.workspace.focus_panel.unwrap();
        match &app.workspace.panel(from_selection).unwrap().content {
            PanelContent::FileSet(set) => {
                assert_eq!(set.paths, vec![first.clone(), second.clone()]);
            }
            _ => panic!("expected file set from search selection"),
        }
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn fileset_rename_follows_cursor_selection_and_batch_scope() {
        let base = temp_base("fileset-rename-scope");
        let alpha = base.join("alpha.txt");
        let beta = base.join("beta.txt");
        std::fs::write(&alpha, b"a").unwrap();
        std::fs::write(&beta, b"b").unwrap();
        let mut app = EngawaApp::new();
        app.workspace = Workspace::new(&base);
        let file_set = app
            .workspace
            .add_file_set_panel(None, vec![alpha.clone(), beta.clone()]);
        app.workspace.focus_panel = Some(file_set);
        let context = app.workspace.context_for_panel(file_set).unwrap();

        app.execute_action("ren", &context).unwrap();
        match app.modal.take() {
            Some(Modal::Prompt {
                title,
                purpose: PromptPurpose::Rename { path },
                ..
            }) => {
                assert_eq!(path, alpha);
                assert!(title.contains("1 cursor item in File Set"), "{title}");
            }
            _ => panic!("expected cursor rename prompt"),
        }

        if let Some(PanelContent::FileSet(set)) = app
            .workspace
            .panel_mut(file_set)
            .map(|panel| &mut panel.content)
        {
            set.set_cursor(1);
        }
        app.execute_action("ren", &context).unwrap();
        match app.modal.take() {
            Some(Modal::Prompt {
                purpose: PromptPurpose::Rename { path },
                ..
            }) => assert_eq!(path, beta),
            _ => panic!("expected second cursor rename prompt"),
        }

        app.execute_action("all", &context).unwrap();
        app.execute_action("ren", &context).unwrap();
        match app.modal.take() {
            Some(Modal::Prompt {
                title,
                purpose: PromptPurpose::BatchRename { paths },
                ..
            }) => {
                assert_eq!(paths, vec![alpha, beta]);
                assert!(title.contains("2 selected item(s) in File Set"), "{title}");
            }
            _ => panic!("expected batch rename prompt for explicit selection"),
        }
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn whole_fileset_operations_report_scope_and_count() {
        let base = temp_base("fileset-whole-scope");
        let alpha = base.join("alpha.txt");
        let beta = base.join("beta.txt");
        std::fs::write(&alpha, b"a").unwrap();
        std::fs::write(&beta, b"b").unwrap();
        let mut app = EngawaApp::new();
        app.workspace = Workspace::new(&base);
        let file_set = app.workspace.add_file_set_panel(None, vec![alpha, beta]);
        app.workspace.focus_panel = Some(file_set);
        let context = app.workspace.context_for_panel(file_set).unwrap();

        app.execute_action("export", &context).unwrap();
        match app.modal.take() {
            Some(Modal::Prompt {
                title,
                purpose: PromptPurpose::ExportFileSet { .. },
                ..
            }) => assert!(
                title.contains("entire File Set (2 file(s))"),
                "export title: {title}"
            ),
            _ => panic!("expected export prompt"),
        }
        for op in ["union", "intersect", "exclude"] {
            app.execute_action(op, &context).unwrap();
            match app.modal.take() {
                Some(Modal::Prompt {
                    title,
                    purpose: PromptPurpose::FileSetCombine { .. },
                    ..
                }) => assert!(
                    title.contains("entire File Set (2 file(s))"),
                    "{op} title: {title}"
                ),
                _ => panic!("expected {op} prompt"),
            }
        }
        app.execute_action("clear", &context).unwrap();
        assert!(
            app.status.contains("Cleared entire File Set (2 file(s))"),
            "{}",
            app.status
        );
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn confirmation_target_lists_keep_scope_count_and_remainder() {
        let paths: Vec<PathBuf> = (0..5)
            .map(|index| PathBuf::from(format!("item-{index}.txt")))
            .collect();
        let delete = crate::operation_plan::confirm_target_message(
            &["Delete 5 item(s) (entire File Set (5 file(s)))".into()],
            &paths,
        );
        let lines: Vec<&str> = delete.lines().collect();
        assert_eq!(lines.len(), 4);
        assert!(lines[0].contains("entire File Set (5 file(s))"));
        assert_eq!(lines[1], "item-0.txt");
        assert_eq!(lines[2], "item-1.txt");
        assert_eq!(lines[3], "… and 3 more");

        let move_message = crate::operation_plan::confirm_target_message(
            &[
                "Move 4 item(s) (4 selected item(s) in Directory)".into(),
                "To: C:\\dest".into(),
            ],
            &paths[..4],
        );
        let lines: Vec<&str> = move_message.lines().collect();
        assert_eq!(lines.len(), 4);
        assert!(lines[0].contains("4 selected item(s) in Directory"));
        assert_eq!(lines[1], "To: C:\\dest");
        assert_eq!(lines[2], "item-0.txt");
        assert_eq!(lines[3], "… and 3 more");
    }

    #[test]
    fn selected_paths_helper_matches_unified_scope() {
        let base = temp_base("selected-paths-scope");
        let alpha = base.join("alpha.txt");
        let beta = base.join("beta.txt");
        std::fs::write(&alpha, b"a").unwrap();
        std::fs::write(&beta, b"b").unwrap();
        let mut app = EngawaApp::new();
        app.workspace = Workspace::new(&base);
        let file_set = app
            .workspace
            .add_file_set_panel(None, vec![alpha.clone(), beta.clone()]);
        app.workspace.focus_panel = Some(file_set);
        let set_ctx = app.workspace.context_for_panel(file_set).unwrap();
        assert_eq!(
            app.paths_for_selection_context(&set_ctx).unwrap(),
            vec![alpha.clone()]
        );
        app.execute_action("all", &set_ctx).unwrap();
        assert_eq!(
            app.paths_for_selection_context(&set_ctx).unwrap(),
            vec![alpha.clone(), beta.clone()]
        );

        let search = app.workspace.add_search_panel(None, base.clone());
        if let Some(PanelContent::Search(search)) = app
            .workspace
            .panel_mut(search)
            .map(|panel| &mut panel.content)
        {
            search.results = vec![alpha.clone(), beta.clone()];
            search.done = true;
            search.rebuild();
        }
        let search_ctx = app.workspace.context_for_panel(search).unwrap();
        assert_eq!(
            app.paths_for_selection_context(&search_ctx).unwrap(),
            vec![alpha.clone()]
        );
        app.execute_action("all", &search_ctx).unwrap();
        assert_eq!(
            app.paths_for_selection_context(&search_ctx).unwrap(),
            vec![alpha, beta]
        );
        let _ = std::fs::remove_dir_all(base);
    }

    fn test_mouse(x: u16, y: u16, kind: MouseKind) -> MouseEvent {
        MouseEvent {
            x,
            y,
            x_frac: 0,
            y_frac: 0,
            kind,
            clicks: 0,
            ctrl: false,
            alt: false,
            shift: false,
            wheel_x: 0,
            wheel_y: 0,
        }
    }

    fn test_key(key: Key) -> KeyEvent {
        KeyEvent {
            key,
            ctrl: false,
            alt: false,
            shift: false,
        }
    }

    fn test_mouse_frac(x: u16, y: u16, y_frac: u8, kind: MouseKind) -> MouseEvent {
        let mut event = test_mouse(x, y, kind);
        event.y_frac = y_frac;
        event
    }

    #[test]
    fn file_drag_feedback_uses_semantic_tone_operation_and_target() {
        let base = temp_base("drag-feedback");
        let source_dir = base.join("source");
        let dest_dir = base.join("dest");
        std::fs::create_dir_all(&source_dir).unwrap();
        std::fs::create_dir_all(&dest_dir).unwrap();
        let source_file = source_dir.join("alpha.txt");
        std::fs::write(&source_file, b"alpha").unwrap();

        let mut app = EngawaApp::new();
        app.workspace = Workspace::new(&source_dir);
        let source_panel = app.workspace.columns[0].panels[0].id;
        let right = app.workspace.columns[1].id;
        let dest_panel = app
            .workspace
            .add_directory_panel(Some(right), dest_dir.clone());
        let file_set = app.workspace.add_file_set_panel(Some(right), Vec::new());
        let layout = app.workspace.layout(120, 40, 0);
        let dest_geom = layout.panel(dest_panel).unwrap();
        let body = test_mouse(
            dest_geom.content.x + 1,
            dest_geom.content.y + 1,
            MouseKind::Move,
        );
        app.file_drag = Some(FileDragState {
            source_panel,
            sources: vec![source_file],
            hover_drop: None,
            gesture: DragGesture::Left,
        });

        app.update_file_drag(&layout, body);
        let feedback = app.drag_feedback.as_ref().unwrap();
        assert_eq!(feedback.tone, DragTone::Danger);
        assert_eq!(feedback.anchor, DragAnchor::Panel(dest_panel));
        assert!(
            feedback.message.contains("MOVE")
                && feedback.message.contains("deletes source")
                && feedback.message.contains("item(s)"),
            "{}",
            feedback.message
        );
        assert_eq!(
            app.file_drag.as_ref().unwrap().hover_drop,
            Some(FileDropHover::Panel(dest_panel))
        );

        app.file_drag.as_mut().unwrap().gesture = DragGesture::Right;
        app.update_file_drag(&layout, body);
        let feedback = app.drag_feedback.as_ref().unwrap();
        assert_eq!(feedback.tone, DragTone::Focus);
        assert!(feedback.message.starts_with("COPY"), "{}", feedback.message);

        app.file_drag.as_mut().unwrap().gesture = DragGesture::Both;
        app.update_file_drag(&layout, body);
        let feedback = app.drag_feedback.as_ref().unwrap();
        assert_eq!(feedback.tone, DragTone::Success);
        assert!(feedback.message.starts_with("LINK"), "{}", feedback.message);

        app.file_drag.as_mut().unwrap().gesture = DragGesture::Middle;
        app.update_file_drag(&layout, body);
        let feedback = app.drag_feedback.as_ref().unwrap();
        assert_eq!(feedback.tone, DragTone::Info);
        assert!(feedback.message.starts_with("OPEN"), "{}", feedback.message);
        assert_eq!(feedback.anchor, DragAnchor::Panel(dest_panel));

        let set_geom = layout.panel(file_set).unwrap();
        let set_body = test_mouse(
            set_geom.content.x + 1,
            set_geom.content.y + 1,
            MouseKind::Move,
        );
        app.file_drag.as_mut().unwrap().gesture = DragGesture::Left;
        app.update_file_drag(&layout, set_body);
        let feedback = app.drag_feedback.as_ref().unwrap();
        assert_eq!(feedback.tone, DragTone::Focus);
        assert_eq!(feedback.anchor, DragAnchor::Panel(file_set));
        assert!(feedback.message.starts_with("ADD"), "{}", feedback.message);
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn esc_cancels_column_drags_and_restores_sizes_and_order() {
        let mut app = EngawaApp::new();
        let mut ctx = crate::headless::HeadlessContext::new(120, 34);
        let layout = app.workspace.layout(120, 34, 0);
        let weights_before = app.workspace.column_weights();

        // Left-drag resizes a divider; Esc restores the starting weights.
        let grip = layout.columns[0].grip;
        app.handle_mouse(
            &mut ctx,
            test_mouse(grip.x, grip.y, MouseKind::Down(MouseButton::Left)),
        );
        assert!(matches!(app.drag, Some(DragState::ColumnResize { .. })));
        assert!(
            app.drag_feedback
                .as_ref()
                .is_some_and(|feedback| feedback.message.contains("RESIZE COLUMN"))
        );
        let drag_x = grip.x.saturating_add(20);
        app.handle_mouse(
            &mut ctx,
            test_mouse(drag_x, grip.y, MouseKind::Drag(MouseButton::Left)),
        );
        assert_ne!(app.workspace.column_weights(), weights_before);
        app.handle_key(&mut ctx, test_key(Key::Esc));
        assert!(app.drag.is_none());
        assert_eq!(app.workspace.column_weights(), weights_before);
        assert!(app.drag_feedback.is_none());
        assert_eq!(app.status, "Drag cancelled");
        app.handle_mouse(
            &mut ctx,
            test_mouse(drag_x, grip.y, MouseKind::Up(MouseButton::Left)),
        );

        // Right-drag reorders columns; Esc restores the original order.
        let layout = app.workspace.layout(120, 34, 0);
        let order_before = app.workspace.column_order();
        let grip = layout.columns[1].grip;
        app.handle_mouse(
            &mut ctx,
            test_mouse(grip.x, grip.y, MouseKind::Down(MouseButton::Right)),
        );
        assert!(matches!(app.drag, Some(DragState::ColumnMove { .. })));
        assert!(
            app.drag_feedback
                .as_ref()
                .is_some_and(|feedback| feedback.message.contains("REORDER COLUMN"))
        );
        app.handle_mouse(
            &mut ctx,
            test_mouse(3, grip.y, MouseKind::Drag(MouseButton::Right)),
        );
        assert_ne!(app.workspace.column_order(), order_before);
        app.handle_key(&mut ctx, test_key(Key::Esc));
        assert!(app.drag.is_none());
        assert_eq!(app.workspace.column_order(), order_before);
        assert_eq!(app.status, "Drag cancelled");
        app.handle_mouse(
            &mut ctx,
            test_mouse(3, grip.y, MouseKind::Up(MouseButton::Right)),
        );
    }

    #[test]
    fn esc_cancels_panel_move_and_swap_restoring_layout() {
        let mut app = EngawaApp::new();
        let mut ctx = crate::headless::HeadlessContext::new(120, 34);
        let left = app.workspace.columns[0].id;
        let right = app.workspace.columns[1].id;
        let repl = app.workspace.add_repl_panel(Some(right));

        // Left-drag moves a panel across columns; Esc restores the snapshot.
        let layout = app.workspace.layout(120, 34, 0);
        let panel = layout.columns[0].panels[0].id;
        let grip = layout.panel(panel).unwrap().grip;
        app.handle_mouse(
            &mut ctx,
            test_mouse(grip.x, grip.y, MouseKind::Down(MouseButton::Left)),
        );
        assert!(matches!(app.drag, Some(DragState::PanelDrag { .. })));
        let target = layout.column(right).unwrap().rect;
        let px = target.x.saturating_add(2);
        let py = target.y.saturating_add(4);
        app.handle_mouse(
            &mut ctx,
            test_mouse(px, py, MouseKind::Drag(MouseButton::Left)),
        );
        assert_eq!(app.workspace.panel_location(panel).unwrap().0, 1);
        assert!(
            app.drag_feedback
                .as_ref()
                .is_some_and(|feedback| feedback.message.contains("MOVE PANEL"))
        );
        app.handle_key(&mut ctx, test_key(Key::Esc));
        assert!(app.drag.is_none());
        assert_eq!(app.workspace.panel_location(panel), Some((0, 0)));
        assert_eq!(app.workspace.panel_location(repl), Some((1, 0)));
        assert_eq!(app.status, "Drag cancelled");
        app.handle_mouse(
            &mut ctx,
            test_mouse(px, py, MouseKind::Up(MouseButton::Left)),
        );

        // Right-drag swaps two panels; Esc restores the snapshot again.
        let layout = app.workspace.layout(120, 34, 0);
        let repl_geom = layout.panel(repl).unwrap();
        let swap_x = repl_geom.rect.x + repl_geom.rect.w / 2;
        let swap_y = repl_geom.rect.y + repl_geom.rect.h / 2;
        let grip = layout.panel(panel).unwrap().grip;
        app.handle_mouse(
            &mut ctx,
            test_mouse(grip.x, grip.y, MouseKind::Down(MouseButton::Right)),
        );
        assert!(matches!(app.drag, Some(DragState::PanelSwap { .. })));
        app.handle_mouse(
            &mut ctx,
            test_mouse(swap_x, swap_y, MouseKind::Drag(MouseButton::Right)),
        );
        assert_ne!(app.workspace.panel_location(panel), Some((0, 0)));
        assert!(
            app.drag_feedback
                .as_ref()
                .is_some_and(|feedback| feedback.message.contains("SWAP PANEL"))
        );
        app.handle_key(&mut ctx, test_key(Key::Esc));
        assert!(app.drag.is_none());
        assert_eq!(app.workspace.panel_location(panel), Some((0, 0)));
        assert_eq!(app.workspace.panel_location(repl), Some((1, 0)));
        app.handle_mouse(
            &mut ctx,
            test_mouse(swap_x, swap_y, MouseKind::Up(MouseButton::Right)),
        );
        let _ = left;
    }

    #[test]
    fn esc_cancels_file_and_pending_drags_without_transfer() {
        let mut app = EngawaApp::new();
        let mut ctx = crate::headless::HeadlessContext::new(120, 34);
        app.file_drag = Some(FileDragState {
            source_panel: PanelId(1),
            sources: vec![PathBuf::from("alpha.txt")],
            hover_drop: Some(FileDropHover::Panel(PanelId(2))),
            gesture: DragGesture::Left,
        });
        app.drag_feedback = Some(DragFeedback {
            message: "MOVE alpha".into(),
            anchor: DragAnchor::Panel(PanelId(2)),
            tone: DragTone::Danger,
        });
        app.handle_key(&mut ctx, test_key(Key::Esc));
        assert!(app.file_drag.is_none());
        assert!(app.drag_feedback.is_none());
        assert_eq!(app.status, "File drag cancelled");

        app.pending_file_drag = Some(PendingFileDrag {
            panel: PanelId(1),
            start: (4, 4),
            sources: vec![PathBuf::from("beta.txt")],
            gesture: DragGesture::Left,
        });
        app.handle_key(&mut ctx, test_key(Key::Esc));
        assert!(app.pending_file_drag.is_none());
        assert_eq!(app.status, "File drag cancelled");
    }

    #[test]
    fn esc_cancels_scrollbar_drag_and_restores_view_row() {
        let mut app = EngawaApp::new();
        let right = app.workspace.columns[1].id;
        let output_text = (0..120)
            .map(|index| format!("line {index:02}"))
            .collect::<Vec<_>>()
            .join("\n");
        let pid = app
            .workspace
            .add_output_panel(Some(right), "History".into(), output_text);
        let mut ctx = crate::headless::HeadlessContext::new(120, 30);
        let mut screen = Buffer::new(120, 30);
        let mut view = screen.view();
        app.draw(&mut view);
        let layout = app.workspace.layout(120, 30, 0);
        let geom = layout.panel(pid).unwrap();
        if let Some(panel) = app.workspace.panel_mut(pid)
            && let PanelContent::Output(output) = &mut panel.content
        {
            output.buffer.set_view_row(0);
        }
        let view_row = |app: &EngawaApp| match &app.workspace.panel(pid).unwrap().content {
            PanelContent::Output(output) => output.buffer.view_row(),
            _ => panic!("expected output panel"),
        };
        let sx = geom.content.right().saturating_sub(1);
        let bottom_y = geom.content.bottom().saturating_sub(1);
        app.handle_mouse(
            &mut ctx,
            test_mouse(sx, bottom_y, MouseKind::Down(MouseButton::Left)),
        );
        assert!(app.scroll_drag.is_some());
        assert!(view_row(&app) > 0);
        assert!(
            app.drag_feedback
                .as_ref()
                .is_some_and(|feedback| feedback.message.contains("SCROLLBAR DRAG"))
        );
        app.handle_key(&mut ctx, test_key(Key::Esc));
        assert!(app.scroll_drag.is_none());
        assert!(app.drag_feedback.is_none());
        assert_eq!(view_row(&app), 0);
        assert_eq!(app.status, "Scrollbar drag cancelled");
        app.handle_mouse(
            &mut ctx,
            test_mouse(sx, bottom_y, MouseKind::Up(MouseButton::Left)),
        );
    }

    #[test]
    fn scrollbar_drag_uses_fractional_pointer_position() {
        let mut app = EngawaApp::new();
        let right = app.workspace.columns[1].id;
        let output_text = (0..600)
            .map(|index| format!("line {index:03}"))
            .collect::<Vec<_>>()
            .join("\n");
        let pid = app
            .workspace
            .add_output_panel(Some(right), "Long text".into(), output_text);
        let mut ctx = crate::headless::HeadlessContext::new(100, 30);
        let mut screen = Buffer::new(100, 30);
        let mut view = screen.view();
        app.draw(&mut view);
        let layout = app.workspace.layout(100, 30, 0);
        let geom = layout.panel(pid).unwrap();
        let view_row = |app: &EngawaApp| match &app.workspace.panel(pid).unwrap().content {
            PanelContent::Output(output) => output.buffer.view_row(),
            _ => panic!("expected output panel"),
        };
        if let Some(panel) = app.workspace.panel_mut(pid)
            && let PanelContent::Output(output) = &mut panel.content
        {
            output.buffer.set_view_row(0);
        }
        let sx = geom.content.right().saturating_sub(1);
        let top_y = geom.content.y;
        app.handle_mouse(
            &mut ctx,
            test_mouse(sx, top_y, MouseKind::Down(MouseButton::Left)),
        );
        let drag_y = top_y + 5;
        app.handle_mouse(
            &mut ctx,
            test_mouse_frac(sx, drag_y, 0, MouseKind::Drag(MouseButton::Left)),
        );
        let low = view_row(&app);
        app.handle_mouse(
            &mut ctx,
            test_mouse_frac(sx, drag_y, 128, MouseKind::Drag(MouseButton::Left)),
        );
        let mid = view_row(&app);
        app.handle_mouse(
            &mut ctx,
            test_mouse_frac(sx, drag_y, 255, MouseKind::Drag(MouseButton::Left)),
        );
        let high = view_row(&app);
        assert!(low < mid && mid < high, "{low} {mid} {high}");
        assert!(
            mid - low < 120,
            "half-cell pointer motion must not jump the whole document: {low} -> {mid}"
        );
        app.handle_mouse(
            &mut ctx,
            test_mouse_frac(sx, drag_y, 255, MouseKind::Up(MouseButton::Left)),
        );
        assert!(app.scroll_drag.is_none());
    }

    #[test]
    fn scrollbar_drag_waits_for_both_buttons_before_release() {
        let mut app = EngawaApp::new();
        let right = app.workspace.columns[1].id;
        let output_text = (0..80)
            .map(|index| format!("line {index:02}"))
            .collect::<Vec<_>>()
            .join("\n");
        let pid = app
            .workspace
            .add_output_panel(Some(right), "History".into(), output_text);
        let mut ctx = crate::headless::HeadlessContext::new(100, 26);
        let mut screen = Buffer::new(100, 26);
        let mut view = screen.view();
        app.draw(&mut view);
        let layout = app.workspace.layout(100, 26, 0);
        let geom = layout.panel(pid).unwrap();
        let sx = geom.content.right().saturating_sub(1);
        let top_y = geom.content.y;
        let bottom_y = geom.content.bottom().saturating_sub(1);
        app.handle_mouse(
            &mut ctx,
            test_mouse(sx, bottom_y, MouseKind::Down(MouseButton::Left)),
        );
        app.handle_mouse(
            &mut ctx,
            test_mouse(sx, top_y, MouseKind::Drag(MouseButton::Left)),
        );
        app.handle_mouse(
            &mut ctx,
            test_mouse(sx, top_y, MouseKind::Down(MouseButton::Right)),
        );
        // Releasing only the left button does not finish the drag while the
        // right button is still held.
        app.handle_mouse(
            &mut ctx,
            test_mouse(sx, top_y, MouseKind::Up(MouseButton::Left)),
        );
        assert!(app.scroll_drag.is_some());
        assert!(app.drag_feedback.is_some());
        app.handle_mouse(
            &mut ctx,
            test_mouse(sx, top_y, MouseKind::Up(MouseButton::Right)),
        );
        assert!(app.scroll_drag.is_none());
        assert!(app.drag_feedback.is_none());
    }

    #[test]
    fn esc_cancels_text_selection_drag_and_restores_caret() {
        let base = temp_base("text-drag");
        let path = base.join("doc.txt");
        std::fs::write(&path, "hello world").unwrap();
        let mut app = EngawaApp::new();
        app.workspace = Workspace::new(&base);
        let editor = app.workspace.add_editor_panel(None, path).unwrap();
        app.workspace.focus_panel = Some(editor);
        app.workspace.focus_command = None;
        let mut ctx = crate::headless::HeadlessContext::new(100, 30);
        let mut screen = Buffer::new(100, 30);
        let mut view = screen.view();
        app.draw(&mut view);
        let layout = app.workspace.layout(100, 30, 0);
        let geom = layout.panel(editor).unwrap();
        let x0 = geom.content.x.saturating_add(1);
        let y = geom.content.y;
        app.handle_mouse(
            &mut ctx,
            test_mouse(x0, y, MouseKind::Down(MouseButton::Left)),
        );
        app.handle_mouse(
            &mut ctx,
            test_mouse(x0.saturating_add(5), y, MouseKind::Drag(MouseButton::Left)),
        );
        match &app.workspace.panel(editor).unwrap().content {
            PanelContent::Editor(editor) => {
                assert!(editor.buffer.selection().is_some());
                assert!(editor.buffer.is_text_dragging());
            }
            _ => panic!("expected editor"),
        }
        assert!(
            app.drag_feedback
                .as_ref()
                .is_some_and(|feedback| feedback.message.starts_with("SELECTION"))
        );
        app.handle_key(&mut ctx, test_key(Key::Esc));
        match &app.workspace.panel(editor).unwrap().content {
            PanelContent::Editor(editor) => {
                assert!(editor.buffer.selection().is_none());
                assert_eq!(editor.buffer.cursor(), 0);
                assert!(!editor.buffer.is_text_dragging());
            }
            _ => panic!("expected editor"),
        }
        assert!(app.drag_feedback.is_none());
        assert_eq!(app.status, "Selection drag cancelled");
        app.handle_mouse(
            &mut ctx,
            test_mouse(x0.saturating_add(5), y, MouseKind::Up(MouseButton::Left)),
        );
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn chord_grip_drags_wait_for_full_release_and_recover_originals() {
        let mut app = EngawaApp::new();
        let mut ctx = crate::headless::HeadlessContext::new(120, 34);
        let left = app.workspace.columns[0].id;
        let _second = app.workspace.add_repl_panel(Some(left));
        app.workspace.columns[0].panels[0].weight = 1;
        app.workspace.columns[0].panels[1].weight = 3;
        let layout = app.workspace.layout(120, 34, 0);
        let first = layout.columns[0].panels[0].id;
        let grip = layout.columns[0].panels[0].grip;
        let target = layout.columns[1].rect;
        let px = target.x.saturating_add(2);
        let py = target.y.saturating_add(4);

        // Pressing left starts a panel move; adding right converts it to a
        // balance chord, restoring the pre-move snapshot instead of committing
        // the move on either single-button release.
        app.handle_mouse(
            &mut ctx,
            test_mouse(grip.x, grip.y, MouseKind::Down(MouseButton::Left)),
        );
        assert!(matches!(app.drag, Some(DragState::PanelDrag { .. })));
        app.handle_mouse(
            &mut ctx,
            test_mouse(px, py, MouseKind::Drag(MouseButton::Left)),
        );
        assert_eq!(app.workspace.panel_location(first).unwrap().0, 1);
        app.handle_mouse(
            &mut ctx,
            test_mouse(px, py, MouseKind::Down(MouseButton::Right)),
        );
        assert!(matches!(app.drag, Some(DragState::PanelBalance { .. })));
        assert_eq!(app.workspace.panel_location(first), Some((0, 0)));
        assert_eq!(app.workspace.column_panel_weights(left), vec![1, 3]);
        assert!(
            app.drag_feedback
                .as_ref()
                .is_some_and(|feedback| feedback.message.contains("BALANCE PANEL HEIGHTS"))
        );
        app.handle_mouse(
            &mut ctx,
            test_mouse(px, py, MouseKind::Up(MouseButton::Right)),
        );
        assert!(matches!(app.drag, Some(DragState::PanelBalance { .. })));
        assert_eq!(app.workspace.column_panel_weights(left), vec![1, 3]);
        app.handle_mouse(
            &mut ctx,
            test_mouse(px, py, MouseKind::Up(MouseButton::Left)),
        );
        assert!(app.drag.is_none());
        assert_eq!(app.workspace.column_panel_weights(left), vec![1, 1]);
        assert_eq!(app.status, "Balanced panel heights");

        // Right-button first starts a swap; adding left must restore the swap
        // preview and keep the balance result until both buttons are released.
        let mut app = EngawaApp::new();
        let right = app.workspace.columns[1].id;
        let repl = app.workspace.add_repl_panel(Some(right));
        let layout = app.workspace.layout(120, 34, 0);
        let first = layout.columns[0].panels[0].id;
        let grip = layout.columns[0].panels[0].grip;
        let repl_geom = layout.panel(repl).unwrap();
        let cx = repl_geom.rect.x + repl_geom.rect.w / 2;
        let cy = repl_geom.rect.y + repl_geom.rect.h / 2;
        app.handle_mouse(
            &mut ctx,
            test_mouse(grip.x, grip.y, MouseKind::Down(MouseButton::Right)),
        );
        assert!(matches!(app.drag, Some(DragState::PanelSwap { .. })));
        app.handle_mouse(
            &mut ctx,
            test_mouse(cx, cy, MouseKind::Drag(MouseButton::Right)),
        );
        assert_ne!(app.workspace.panel_location(first), Some((0, 0)));
        app.handle_mouse(
            &mut ctx,
            test_mouse(cx, cy, MouseKind::Down(MouseButton::Left)),
        );
        assert!(matches!(app.drag, Some(DragState::PanelBalance { .. })));
        assert_eq!(app.workspace.panel_location(first), Some((0, 0)));
        assert_eq!(app.workspace.panel_location(repl), Some((1, 0)));
        app.handle_mouse(
            &mut ctx,
            test_mouse(cx, cy, MouseKind::Up(MouseButton::Left)),
        );
        assert!(matches!(app.drag, Some(DragState::PanelBalance { .. })));
        app.handle_mouse(
            &mut ctx,
            test_mouse(cx, cy, MouseKind::Up(MouseButton::Right)),
        );
        assert!(app.drag.is_none());
    }

    #[test]
    fn chord_column_grips_wait_for_full_release_and_equalize() {
        let mut app = EngawaApp::new();
        let mut ctx = crate::headless::HeadlessContext::new(120, 34);
        app.workspace.columns[0].weight = 1.0;
        app.workspace.columns[1].weight = 3.0;
        let layout = app.workspace.layout(120, 34, 0);
        let grip = layout.columns[0].grip;
        app.handle_mouse(
            &mut ctx,
            test_mouse(grip.x, grip.y, MouseKind::Down(MouseButton::Left)),
        );
        assert!(matches!(app.drag, Some(DragState::ColumnResize { .. })));
        app.handle_mouse(
            &mut ctx,
            test_mouse(
                grip.x.saturating_add(20),
                grip.y,
                MouseKind::Drag(MouseButton::Left),
            ),
        );
        assert_ne!(app.workspace.column_weights(), vec![1.0, 3.0]);
        app.handle_mouse(
            &mut ctx,
            test_mouse(
                grip.x.saturating_add(20),
                grip.y,
                MouseKind::Down(MouseButton::Right),
            ),
        );
        assert!(matches!(app.drag, Some(DragState::ColumnBalance)));
        assert_eq!(app.workspace.column_weights(), vec![1.0, 3.0]);
        assert!(
            app.drag_feedback
                .as_ref()
                .is_some_and(|feedback| feedback.message.contains("BALANCE COLUMN WIDTHS"))
        );
        app.handle_mouse(
            &mut ctx,
            test_mouse(
                grip.x.saturating_add(20),
                grip.y,
                MouseKind::Up(MouseButton::Right),
            ),
        );
        assert!(matches!(app.drag, Some(DragState::ColumnBalance)));
        app.handle_mouse(
            &mut ctx,
            test_mouse(
                grip.x.saturating_add(20),
                grip.y,
                MouseKind::Up(MouseButton::Left),
            ),
        );
        assert!(app.drag.is_none());
        assert_eq!(app.workspace.column_weights(), vec![1.0, 1.0]);
        assert_eq!(app.status, "Balanced column widths");

        // Right-first reorder chord restores column order before balancing.
        app.workspace.columns[0].weight = 1.0;
        app.workspace.columns[1].weight = 3.0;
        let layout = app.workspace.layout(120, 34, 0);
        let order_before = app.workspace.column_order();
        let grip = layout.columns[1].grip;
        app.handle_mouse(
            &mut ctx,
            test_mouse(grip.x, grip.y, MouseKind::Down(MouseButton::Right)),
        );
        assert!(matches!(app.drag, Some(DragState::ColumnMove { .. })));
        app.handle_mouse(
            &mut ctx,
            test_mouse(2, grip.y, MouseKind::Drag(MouseButton::Right)),
        );
        assert_ne!(app.workspace.column_order(), order_before);
        app.handle_mouse(
            &mut ctx,
            test_mouse(2, grip.y, MouseKind::Down(MouseButton::Left)),
        );
        assert!(matches!(app.drag, Some(DragState::ColumnBalance)));
        assert_eq!(app.workspace.column_order(), order_before);
        app.handle_mouse(
            &mut ctx,
            test_mouse(2, grip.y, MouseKind::Up(MouseButton::Left)),
        );
        assert!(matches!(app.drag, Some(DragState::ColumnBalance)));
        app.handle_mouse(
            &mut ctx,
            test_mouse(2, grip.y, MouseKind::Up(MouseButton::Right)),
        );
        assert!(app.drag.is_none());
        assert_eq!(app.workspace.column_weights(), vec![1.0, 1.0]);
    }

    #[test]
    fn file_drag_chord_links_only_after_both_buttons_release() {
        let base = temp_base("file-chord");
        let source_dir = base.join("source");
        let dest_dir = base.join("dest");
        std::fs::create_dir_all(&source_dir).unwrap();
        std::fs::create_dir_all(&dest_dir).unwrap();
        let source_file = source_dir.join("alpha.txt");
        std::fs::write(&source_file, b"alpha").unwrap();
        let mut app = EngawaApp::new();
        app.workspace = Workspace::new(&source_dir);
        let source_panel = app.workspace.columns[0].panels[0].id;
        let right = app.workspace.columns[1].id;
        let dest_panel = app
            .workspace
            .add_directory_panel(Some(right), dest_dir.clone());
        let mut ctx = crate::headless::HeadlessContext::new(120, 34);
        let mut screen = Buffer::new(120, 34);
        let mut view = screen.view();
        app.draw(&mut view);
        let layout = app.workspace.layout(120, 34, 0);
        let src_geom = layout.panel(source_panel).unwrap();
        let row = match &app.workspace.panel(source_panel).unwrap().content {
            PanelContent::Directory(dir) => dir
                .entries
                .iter()
                .position(|entry| entry.name == "alpha.txt")
                .expect("alpha entry"),
            _ => panic!("expected directory panel"),
        };
        let mut hit = None;
        'scan: for y in src_geom.content.y..src_geom.content.bottom() {
            for x in src_geom.content.x..src_geom.content.right() {
                let matches_row = match &app.workspace.panel(source_panel).unwrap().content {
                    PanelContent::Directory(dir) => {
                        matches!(
                            dir.buffer.hotspot_at(x, y),
                            Some(HotspotAction::DirectoryRow(found)) if found == row
                        )
                    }
                    _ => false,
                };
                if matches_row {
                    hit = Some((x, y));
                    break 'scan;
                }
            }
        }
        let (hx, hy) = hit.expect("directory row hotspot");
        let dest_geom = layout.panel(dest_panel).unwrap();
        let drop_x = dest_geom.content.x + 2;
        let drop_y = dest_geom.content.y + 2;

        app.handle_mouse(
            &mut ctx,
            test_mouse(hx, hy, MouseKind::Down(MouseButton::Left)),
        );
        assert!(
            app.pending_file_drag
                .as_ref()
                .is_some_and(|pending| pending.gesture == DragGesture::Left)
        );
        app.handle_mouse(
            &mut ctx,
            test_mouse(hx, hy, MouseKind::Down(MouseButton::Right)),
        );
        assert_eq!(
            app.pending_file_drag
                .as_ref()
                .map(|pending| pending.gesture),
            Some(DragGesture::Both)
        );
        assert!(app.file_drag.is_none());
        app.handle_mouse(
            &mut ctx,
            test_mouse(drop_x, drop_y, MouseKind::Drag(MouseButton::Left)),
        );
        assert_eq!(
            app.file_drag.as_ref().map(|drag| drag.gesture),
            Some(DragGesture::Both)
        );
        let feedback = app.drag_feedback.as_ref().expect("chord feedback");
        assert_eq!(feedback.tone, DragTone::Success);
        assert!(feedback.message.starts_with("LINK"), "{}", feedback.message);
        assert_eq!(feedback.anchor, DragAnchor::Panel(dest_panel));
        assert!(!dest_dir.join("alpha.txt").exists());
        // Releasing one chord button must not apply the link yet.
        app.handle_mouse(
            &mut ctx,
            test_mouse(drop_x, drop_y, MouseKind::Up(MouseButton::Left)),
        );
        assert!(app.file_drag.is_some());
        assert!(!dest_dir.join("alpha.txt").exists());
        // Releasing the second button applies the chord's link operation.
        app.handle_mouse(
            &mut ctx,
            test_mouse(drop_x, drop_y, MouseKind::Up(MouseButton::Right)),
        );
        assert!(app.file_drag.is_none());
        assert!(dest_dir.join("alpha.txt").exists());
        assert_eq!(std::fs::read(dest_dir.join("alpha.txt")).unwrap(), b"alpha");
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn grip_hover_hints_describe_drag_actions_without_overwriting_status() {
        let mut app = EngawaApp::new();
        app.set_status("Persistent status");
        let mut ctx = crate::headless::HeadlessContext::new(120, 30);
        let mut screen = Buffer::new(120, 30);
        let layout = app.workspace.layout(120, 30, 0);
        let col_grip = layout.columns[0].grip;
        app.handle_mouse(
            &mut ctx,
            test_mouse(col_grip.x, col_grip.y, MouseKind::Move),
        );
        let hint = app.hover_hint.clone().expect("column grip hint");
        assert!(hint.contains("Column █"), "{hint}");
        assert!(
            hint.contains("left-drag: resize")
                && hint.contains("right-drag: reorder")
                && hint.contains("both: equalize")
                && hint.contains("Esc cancels"),
            "{hint}"
        );
        let mut view = screen.view();
        app.draw(&mut view);
        let strip: String = (layout.drag_rect.x..layout.drag_rect.right())
            .map(|x| screen.cell(x, 0).ch)
            .collect();
        assert!(strip.contains("Column █"), "{strip:?}");
        let footer: String = (0..120).map(|x| screen.cell(x, 29).ch).collect();
        assert!(footer.contains("Persistent status"), "{footer:?}");

        let panel_grip = layout.columns[0].panels[0].grip;
        app.handle_mouse(
            &mut ctx,
            test_mouse(panel_grip.x, panel_grip.y, MouseKind::Move),
        );
        let hint = app.hover_hint.clone().expect("panel grip hint");
        assert!(hint.contains("Panel █"), "{hint}");
        assert!(
            hint.contains("left-drag: move/resize")
                && hint.contains("right-drag: swap")
                && hint.contains("both: equalize")
                && hint.contains("Esc cancels"),
            "{hint}"
        );
        let mut screen = Buffer::new(120, 30);
        let mut view = screen.view();
        app.draw(&mut view);
        let strip: String = (layout.drag_rect.x..layout.drag_rect.right())
            .map(|x| screen.cell(x, 0).ch)
            .collect();
        assert!(strip.contains("Panel █"), "{strip:?}");
        let footer: String = (0..120).map(|x| screen.cell(x, 29).ch).collect();
        assert!(footer.contains("Persistent status"), "{footer:?}");

        let drag_x = layout.drag_rect.x + layout.drag_rect.w / 2;
        app.handle_mouse(&mut ctx, test_mouse(drag_x, 0, MouseKind::Move));
        let hint = app.hover_hint.clone().expect("window drag hint");
        assert!(hint.contains("Window drag strip"), "{hint}");
        assert!(hint.contains("drag to move"), "{hint}");
        let mut screen = Buffer::new(120, 30);
        let mut view = screen.view();
        app.draw(&mut view);
        let strip: String = (layout.drag_rect.x..layout.drag_rect.right())
            .map(|x| screen.cell(x, 0).ch)
            .collect();
        assert!(strip.contains("Window drag strip"), "{strip:?}");
        let footer: String = (0..120).map(|x| screen.cell(x, 29).ch).collect();
        assert!(footer.contains("Persistent status"), "{footer:?}");
    }

    #[test]
    fn focus_hover_selection_and_drop_states_have_distinct_styles() {
        let base = temp_base("visual-states");
        for name in ["one.txt", "two.txt", "three.txt"] {
            std::fs::write(base.join(name), b"x").unwrap();
        }
        let dest = base.join("dest");
        std::fs::create_dir_all(&dest).unwrap();
        let mut app = EngawaApp::new();
        app.workspace = Workspace::new(&base);
        let dir_id = app.workspace.columns[0].panels[0].id;
        let right = app.workspace.columns[1].id;
        let dest_id = app.workspace.add_directory_panel(Some(right), dest);
        app.workspace.focus_panel = Some(dir_id);
        app.workspace.focus_command = None;
        app.set_status("Ready");
        let mut ctx = crate::headless::HeadlessContext::new(140, 34);
        let mut screen = Buffer::new(140, 34);
        let mut view = screen.view();
        app.draw(&mut view);
        let p = app.palette().palette;
        let layout = app.workspace.layout(140, 34, 0);
        let dir_geom = layout.panel(dir_id).unwrap();
        let dest_geom = layout.panel(dest_id).unwrap();

        // Focused panel: accent title on header background; unfocused panel:
        // normal text on panel_alt background.
        let focused_title = screen.cell(dir_geom.header.x, dir_geom.header.y);
        assert_eq!(focused_title.style.fg, p.accent);
        assert_eq!(focused_title.style.bg, p.header);
        let unfocused_title = screen.cell(dest_geom.header.x, dest_geom.header.y);
        assert_eq!(unfocused_title.style.fg, p.text);
        assert_eq!(unfocused_title.style.bg, p.panel_alt);

        // Hovering a non-focused panel distinguishes it from both focus and
        // inactivity: strong title on header bg, with a subtle boundary rule.
        app.handle_mouse(
            &mut ctx,
            test_mouse(dest_geom.header.x + 1, dest_geom.header.y, MouseKind::Move),
        );
        let mut screen = Buffer::new(140, 34);
        let mut view = screen.view();
        app.draw(&mut view);
        let hovered_title = screen.cell(dest_geom.header.x, dest_geom.header.y);
        assert_eq!(hovered_title.style.fg, p.strong);
        assert_eq!(hovered_title.style.bg, p.header);
        let focused_rule = screen
            .horizontal_rule(dir_geom.header.x + 2, dir_geom.header.bottom())
            .expect("focused panel rule");
        let hovered_rule = screen
            .horizontal_rule(dest_geom.header.x + 2, dest_geom.header.bottom())
            .expect("hovered panel rule");
        assert_eq!(focused_rule.color, p.accent);
        assert_eq!(hovered_rule.color, p.border);

        // Multi-selection uses the selection row fill and reports its count,
        // while row hover uses the separate hover fill.
        if let Some(PanelContent::Directory(dir)) = app
            .workspace
            .panel_mut(dir_id)
            .map(|panel| &mut panel.content)
        {
            dir.click_row(0, false, false);
            dir.click_row(1, true, false);
            dir.click_row(2, true, false);
            dir.click_row(0, false, false);
            dir.click_row(1, true, false);
        }
        let mut screen = Buffer::new(140, 34);
        let mut view = screen.view();
        app.draw(&mut view);
        let footer: String = (0..140).map(|x| screen.cell(x, 33).ch).collect();
        assert!(footer.contains("2 selected"), "{footer:?}");
        let selected_cells = (dir_geom.content.y..dir_geom.content.bottom())
            .flat_map(|y| (dir_geom.content.x..dir_geom.content.right()).map(move |x| (x, y)))
            .filter(|(x, y)| screen.cell(*x, *y).style.bg == p.selection_row)
            .count();
        assert!(selected_cells > 0);

        // Find a hover hotspot on a non-selected row and verify the hover fill.
        let hover_hit = match &app.workspace.panel(dir_id).unwrap().content {
            PanelContent::Directory(dir) => {
                let selected = &dir.selected;
                let mut found = None;
                'rows: for y in dir_geom.content.y..dir_geom.content.bottom() {
                    for x in dir_geom.content.x..dir_geom.content.right() {
                        if let Some(HotspotAction::DirectoryRow(row)) = dir.buffer.hotspot_at(x, y)
                            && !selected.contains(&row)
                        {
                            found = Some((x, y));
                            break 'rows;
                        }
                    }
                }
                found
            }
            _ => None,
        };
        if let Some((hx, hy)) = hover_hit {
            app.handle_mouse(&mut ctx, test_mouse(hx, hy, MouseKind::Move));
            let mut screen = Buffer::new(140, 34);
            let mut view = screen.view();
            app.draw(&mut view);
            let hover_cells = (dir_geom.content.y..dir_geom.content.bottom())
                .flat_map(|y| (dir_geom.content.x..dir_geom.content.right()).map(move |x| (x, y)))
                .filter(|(x, y)| screen.cell(*x, *y).style.bg == p.accent_bg)
                .count();
            assert!(
                hover_cells > 0,
                "hovered directory row should use accent_bg"
            );
        }

        // Drop target feedback uses the move=danger tone and paints a bright
        // banner on the target panel.
        app.file_drag = Some(FileDragState {
            source_panel: dir_id,
            sources: vec![base.join("one.txt")],
            hover_drop: None,
            gesture: DragGesture::Left,
        });
        app.update_file_drag(
            &layout,
            test_mouse(
                dest_geom.content.x + 2,
                dest_geom.content.y + 1,
                MouseKind::Move,
            ),
        );
        let feedback = app.drag_feedback.as_ref().unwrap();
        assert_eq!(feedback.tone, DragTone::Danger);
        let mut screen = Buffer::new(140, 34);
        let mut view = screen.view();
        app.draw(&mut view);
        let banner_y = dest_geom.rect.bottom() - 1;
        let banner = screen.cell(dest_geom.rect.x + 1, banner_y);
        assert_eq!(banner.style.bg, p.error);
        assert_eq!(banner.style.fg, p.background);
        assert_eq!(banner.ch, 'M');
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn narrow_frame_clips_footer_banner_and_danger_modal() {
        let mut app = EngawaApp::new();
        let pid = app.workspace.columns[0].panels[0].id;
        app.set_status("a very long status message that cannot possibly fit in a narrow footer");
        app.drag_feedback = Some(DragFeedback {
            message: "MOVE — deletes source after transfer → a very long destination path · drop to apply · Esc cancels".into(),
            anchor: DragAnchor::Panel(pid),
            tone: DragTone::Danger,
        });
        let (w, h) = (32u16, 12u16);
        let mut screen = Buffer::new(w, h);
        let mut view = screen.view();
        app.draw(&mut view);
        let layout = app.workspace.layout(w, h, 0);
        let p = app.palette().palette;
        let footer: String = (0..w).map(|x| screen.cell(x, h - 1).ch).collect();
        assert_eq!(footer.chars().count(), w as usize);
        assert!(
            footer.contains('…'),
            "footer should be ellipsized: {footer:?}"
        );
        assert!(
            !footer.contains("Ctrl+E"),
            "hint must hide on narrow footer"
        );
        let geom = layout.panel(pid).unwrap();
        assert!(geom.rect.right() <= w && geom.rect.bottom() <= h);
        assert!(geom.content.y >= geom.header.bottom());
        let banner_y = geom.rect.bottom() - 1;
        let banner: String = (geom.rect.x..geom.rect.right())
            .map(|x| screen.cell(x, banner_y).ch)
            .collect();
        assert!(
            banner.contains('…'),
            "banner should be ellipsized: {banner:?}"
        );
        assert!(
            banner.contains('M'),
            "banner should keep the operation prefix: {banner:?}"
        );
        let first = screen.cell(geom.rect.x + 1, banner_y);
        assert_eq!(first.style.bg, p.error);
        assert_eq!(first.style.fg, p.background);

        // Dangerous confirmations use the error-toned border/title/button.
        let mut app = EngawaApp::new();
        let plan = FileOperationPlan::delete(
            vec![PathBuf::from("item.txt")],
            "1 selected item(s) in Directory".into(),
            None,
        )
        .unwrap();
        app.modal = Some(Modal::Confirm {
            title: "Delete 1 item".into(),
            message: "Move 1 item to the Recycle Bin?".into(),
            purpose: ConfirmPurpose::Operation { plan },
            allow_skip: false,
        });
        let mut screen = Buffer::new(80, 24);
        let mut view = screen.view();
        app.draw(&mut view);
        let p = app.palette().palette;
        let (mrect, _, _) = modal_confirm_rects(80, 24);
        let title: String = (mrect.x..mrect.right())
            .map(|x| screen.cell(x, mrect.y + 1).ch)
            .collect();
        assert!(title.contains("DANGER"), "{title:?}");
        let (yes, _, _) = confirm_button_rects(mrect, false);
        let yes_cell = screen.cell(yes.x + 1, yes.y);
        assert_eq!(yes_cell.style.bg, p.error);
        assert_eq!(yes_cell.style.fg, p.background);
    }
}
