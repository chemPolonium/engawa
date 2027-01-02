//! Canvat application shell: event routing, drawing and command dispatch.

use std::cmp::Ordering;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use canvat::{
    App, Color, Context, Event, Key, KeyEvent, Line, MouseButton, MouseEvent, MouseKind,
    PointerShape, Rect, RepaintHandle, ResizeGripState, Style, Theme, ThemePalette, View,
    render_resize_grip, text_width,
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
use crate::workspace::{
    CommandTarget, MaximizeScope, PanelContent, PanelState, Workspace, WorkspaceSnapshot,
};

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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GripHover {
    Panel(PanelId),
    Column(ColumnId),
}

enum DragState {
    ColumnResize {
        index: usize,
        source_column: ColumnId,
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
    hovered_grip: Option<GripHover>,
    hovered_scrollbar: Option<(PanelId, ScrollTarget)>,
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

mod completion;
mod dispatch;
mod drag;
mod input;
mod ipc;
mod mouse;
mod navigation;
mod operations;
mod prompts;
mod quick_pick;
mod render;
mod scope;
mod search;
mod session;
#[cfg(test)]
mod tests;
mod util;

use self::util::*;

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
