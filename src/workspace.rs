//! Workspace model: columns, panels, focus and layout operations.
//!
//! The layout is deliberately flat: columns in a row, panels stacked inside a
//! column, with no arbitrary recursive splits. All columns and panels are
//! equal citizens; copying/moving operations belong to a command invocation,
//! not to a permanent source/target panel pair.

use std::path::{Path, PathBuf};

use canvat::{Rect, RepaintHandle, text_width};

use crate::buffer::LogicalBuffer;
use crate::commands::InvocationContext;
use crate::file_view::FileView;
use crate::layout::{
    ColumnId, CommandBarHit, LayoutColumn, LayoutPanel, MIN_COLUMN_WIDTH, MIN_PANEL_HEIGHT,
    PanelId, WorkspaceLayout, compute_layout, split_weighted,
};
pub use crate::layout::{MaximizeScope, PanelState};
use crate::panels::{
    ComparePanel, DirectoryPanel, EditorPanel, FileSetPanel, HelpPanel, OperationPlanPanel,
    OutputPanel, PlacesPanel, PreviewMode, PreviewPanel, PropertiesPanel, ReplPanel, SearchPanel,
    TasksPanel,
};
use crate::terminal::TerminalPanel;

#[allow(clippy::large_enum_variant)]
pub enum PanelContent {
    Directory(DirectoryPanel),
    Editor(EditorPanel),
    Repl(ReplPanel),
    Tasks(TasksPanel),
    Search(SearchPanel),
    FileSet(FileSetPanel),
    Help(HelpPanel),
    Output(OutputPanel),
    Preview(PreviewPanel),
    Properties(PropertiesPanel),
    Compare(ComparePanel),
    OperationPlan(OperationPlanPanel),
    Terminal(TerminalPanel),
    Places(PlacesPanel),
}

impl PanelContent {
    pub fn kind_name(&self) -> &'static str {
        match self {
            PanelContent::Directory(_) => "directory",
            PanelContent::Editor(_) => "editor",
            PanelContent::Repl(_) => "repl",
            PanelContent::Tasks(_) => "tasks",
            PanelContent::Search(_) => "search",
            PanelContent::FileSet(_) => "fileset",
            PanelContent::Help(_) => "help",
            PanelContent::Output(_) => "output",
            PanelContent::Preview(_) => "preview",
            PanelContent::Properties(_) => "properties",
            PanelContent::Compare(_) => "compare",
            PanelContent::OperationPlan(_) => "operation-plan",
            PanelContent::Terminal(_) => "terminal",
            PanelContent::Places(_) => "places",
        }
    }

    pub fn is_editor(&self) -> bool {
        matches!(self, PanelContent::Editor(_))
    }

    /// Borrow this panel as a file-collection view when it is a Directory,
    /// Search, or File Set panel.
    pub fn file_view(&self) -> Option<&dyn FileView> {
        match self {
            PanelContent::Directory(dir) => Some(dir),
            PanelContent::Search(search) => Some(search),
            PanelContent::FileSet(file_set) => Some(file_set),
            _ => None,
        }
    }

    pub fn file_view_mut(&mut self) -> Option<&mut dyn FileView> {
        match self {
            PanelContent::Directory(dir) => Some(dir),
            PanelContent::Search(search) => Some(search),
            PanelContent::FileSet(file_set) => Some(file_set),
            _ => None,
        }
    }

    pub fn is_file_view(&self) -> bool {
        self.file_view().is_some()
    }
}

pub struct Panel {
    pub id: PanelId,
    pub weight: u16,
    /// Current display state: Normal, Collapsed (title bar only), or Maximized.
    pub state: PanelState,
    /// State restored when leaving Collapsed or Maximized.
    pub restore_state: PanelState,
    /// Whether a Maximized panel fills its column or the whole workspace.
    pub maximize_scope: MaximizeScope,
    pub command: LogicalBuffer,
    pub content: PanelContent,
}

impl Panel {
    pub fn kind_name(&self) -> &'static str {
        self.content.kind_name()
    }

    pub fn title(&self) -> String {
        match &self.content {
            PanelContent::Directory(_) => "Dir".into(),
            PanelContent::Editor(ed) => {
                let dirty = if ed.is_dirty() { "*" } else { "" };
                format!("Edit {dirty}{}", ed.file_name())
            }
            PanelContent::Repl(_) => "Scheme REPL".into(),
            PanelContent::Tasks(_) => "Tasks".into(),
            PanelContent::Search(s) => format!("Search {}", s.root.display()),
            PanelContent::FileSet(_) => "+Files".into(),
            PanelContent::Help(help) => format!("Commands / {}", help.scope.label()),
            PanelContent::Output(output) => format!("Out {}", output.title),
            PanelContent::Preview(preview) => format!("Preview [{}]", preview.mode.label()),
            PanelContent::Properties(properties) => {
                format!("Properties ({})", properties.paths.len())
            }
            PanelContent::Compare(compare) => {
                let left = compare
                    .left
                    .file_name()
                    .map(|name| name.to_string_lossy().to_string())
                    .unwrap_or_else(|| compare.left.display().to_string());
                let right = compare
                    .right
                    .file_name()
                    .map(|name| name.to_string_lossy().to_string())
                    .unwrap_or_else(|| compare.right.display().to_string());
                format!("Compare {left} ↔ {right}")
            }
            PanelContent::OperationPlan(plan) => {
                format!("Plan {} ({})", plan.plan.kind.verb(), plan.len())
            }
            PanelContent::Terminal(terminal) => format!("Term {}", terminal.title()),
            PanelContent::Places(_) => "Places".into(),
        }
    }

    pub fn path_for_context(&self) -> Option<String> {
        match &self.content {
            PanelContent::Directory(dir) => Some(dir.path.display().to_string()),
            PanelContent::Editor(ed) => ed.path.as_ref().map(|p| p.display().to_string()),
            PanelContent::Search(s) => Some(s.root.display().to_string()),
            PanelContent::Preview(preview) => {
                preview.path.as_ref().map(|path| path.display().to_string())
            }
            PanelContent::Properties(properties) if properties.paths.len() == 1 => {
                Some(properties.paths[0].display().to_string())
            }
            PanelContent::Terminal(t) => Some(t.cwd().display().to_string()),
            _ => None,
        }
    }

    fn default_command_text(kind: &str) -> &'static str {
        match kind {
            "directory" => "view find mkdir cp mv ren rm close",
            "editor" => "save find close",
            "repl" => "stop clear close",
            "tasks" => "pause cancel clear close",
            "search" => "find view filter collect close",
            "fileset" => "add remove cp mv ren close",
            "help" => "filter clear close",
            "output" => "close",
            "preview" => "pin follow close",
            "properties" => "props close",
            "compare" => "next prev left right sync",
            "operation-plan" => "apply skip overwrite rename cancel",
            "terminal" => "clear close",
            "places" => "close",
            _ => "close",
        }
    }
}

pub struct Column {
    pub id: ColumnId,
    pub weight: f32,
    pub command: LogicalBuffer,
    pub panels: Vec<Panel>,
}

impl Column {
    fn new(id: ColumnId) -> Self {
        let mut command = LogicalBuffer::editable(true);
        command.set_show_scrollbar(false);
        command.set_wrap(true);
        command.set_text("dir edit term repl close");
        Self {
            id,
            weight: 1.0,
            command,
            panels: Vec::new(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommandTarget {
    Global,
    Column(ColumnId),
    Panel(PanelId),
}

pub struct Workspace {
    pub global_command: LogicalBuffer,
    pub columns: Vec<Column>,
    next_column_id: u64,
    next_panel_id: u64,
    pub focus_panel: Option<PanelId>,
    pub focus_command: Option<CommandTarget>,
    pub active_column: Option<ColumnId>,
    pub favorites: Vec<PathBuf>,
    pub recent_dirs: Vec<PathBuf>,
    repaint: Option<RepaintHandle>,
}

#[derive(Clone)]
pub struct WorkspaceSnapshot {
    pub column_weights: Vec<f32>,
    /// Per-column ordered panel ids with their weights.
    pub panels: Vec<(ColumnId, Vec<(PanelId, u16)>)>,
}

impl Workspace {
    pub fn snapshot_layout(&self) -> WorkspaceSnapshot {
        WorkspaceSnapshot {
            column_weights: self.columns.iter().map(|c| c.weight).collect(),
            panels: self
                .columns
                .iter()
                .map(|c| (c.id, c.panels.iter().map(|p| (p.id, p.weight)).collect()))
                .collect(),
        }
    }

    pub fn restore_layout(&mut self, snapshot: &WorkspaceSnapshot) -> bool {
        for (col, weight) in self.columns.iter_mut().zip(snapshot.column_weights.iter()) {
            col.weight = *weight;
        }
        let mut pool: std::collections::HashMap<PanelId, Panel> = std::collections::HashMap::new();
        for col in &mut self.columns {
            for panel in col.panels.drain(..) {
                pool.insert(panel.id, panel);
            }
        }
        let mut ok = true;
        for (col_id, entries) in &snapshot.panels {
            let Some(col) = self.columns.iter_mut().find(|c| c.id == *col_id) else {
                ok = false;
                continue;
            };
            col.panels.clear();
            for (id, weight) in entries {
                if let Some(mut panel) = pool.remove(id) {
                    panel.weight = *weight;
                    col.panels.push(panel);
                } else {
                    ok = false;
                }
            }
        }
        // Any leftover panels (should not happen) are reattached to avoid loss.
        if !pool.is_empty() {
            if let Some(col) = self.columns.first_mut() {
                for (_, panel) in pool.drain() {
                    col.panels.push(panel);
                }
            }
            ok = false;
        }
        ok
    }
}

impl Workspace {
    pub fn new(start_dir: impl AsRef<Path>) -> Self {
        Self::build(start_dir.as_ref().to_path_buf(), false)
    }

    /// Build the initial workspace with directory panels deferred until a
    /// repaint handle is attached and a background directory read can start.
    pub fn new_deferred(start_dir: impl AsRef<Path>) -> Self {
        Self::build(start_dir.as_ref().to_path_buf(), true)
    }

    fn build(start_dir: PathBuf, deferred: bool) -> Self {
        let mut global_command = LogicalBuffer::editable(true);
        global_command.set_show_scrollbar(false);
        global_command.set_text("col tasks help");
        let initial_recent = if start_dir.is_dir() {
            vec![start_dir.clone()]
        } else {
            Vec::new()
        };
        let mut workspace = Self {
            global_command,
            columns: Vec::new(),
            next_column_id: 1,
            next_panel_id: 1,
            focus_panel: None,
            focus_command: None,
            active_column: None,
            favorites: Vec::new(),
            recent_dirs: initial_recent,
            repaint: None,
        };
        // Acme-style initial layout: left column opens the current directory,
        // right column is empty and waits for the user to open content.
        let left = workspace.make_column();
        let dir = if deferred {
            DirectoryPanel::open_deferred(start_dir)
        } else {
            DirectoryPanel::open(start_dir)
        };
        let panel_id = workspace.push_panel_into(left, PanelContent::Directory(dir), 20);
        let right = workspace.make_column();
        workspace.global_command.set_cursor(0);
        workspace.focus_panel = Some(panel_id);
        workspace.active_column = Some(left);
        let _ = right;
        workspace
    }

    pub fn set_repaint_handle(&mut self, handle: RepaintHandle) {
        self.repaint = Some(handle.clone());
        for column in &mut self.columns {
            for panel in &mut column.panels {
                if let PanelContent::Directory(dir) = &mut panel.content {
                    dir.ensure_load_started(Some(handle.clone()));
                }
            }
        }
    }

    /// Poll background directory reads; returns true when any panel changed.
    pub fn poll_directory_loads(&mut self) -> bool {
        let mut changed = false;
        for column in &mut self.columns {
            for panel in &mut column.panels {
                if let PanelContent::Directory(dir) = &mut panel.content {
                    changed |= dir.poll_load();
                }
            }
        }
        changed
    }

    fn make_column(&mut self) -> ColumnId {
        let id = ColumnId(self.next_column_id);
        self.next_column_id = self.next_column_id.saturating_add(1);
        self.columns.push(Column::new(id));
        id
    }

    fn make_panel(&mut self, content: PanelContent, weight: u16) -> Panel {
        let id = PanelId(self.next_panel_id);
        self.next_panel_id = self.next_panel_id.saturating_add(1);
        let mut command = LogicalBuffer::editable(true);
        command.set_show_scrollbar(false);
        command.set_wrap(true);
        command.set_text(Panel::default_command_text(content.kind_name()));
        Panel {
            id,
            weight: weight.max(4),
            state: PanelState::Normal,
            restore_state: PanelState::Normal,
            maximize_scope: MaximizeScope::Column,
            command,
            content,
        }
    }

    fn push_panel_into(&mut self, column: ColumnId, content: PanelContent, weight: u16) -> PanelId {
        let panel = self.make_panel(content, weight);
        let id = panel.id;
        if let Some(target_ci) = self.columns.iter().position(|c| c.id == column) {
            // A newly added panel must be visible: lift any window overlay and
            // any column overlay in the destination column before inserting.
            for (ci, col) in self.columns.iter_mut().enumerate() {
                for panel in &mut col.panels {
                    if panel.state == PanelState::Maximized
                        && (panel.maximize_scope == MaximizeScope::Window || ci == target_ci)
                    {
                        Self::restore_temporary_panel_state(panel);
                    }
                }
            }
            self.columns[target_ci].panels.push(panel);
            self.focus_panel = Some(id);
            self.focus_command = None;
            self.active_column = Some(column);
        }
        id
    }

    pub fn add_column(&mut self) -> ColumnId {
        // New columns are visible immediately; drop any window-wide maximize.
        for column in &mut self.columns {
            for panel in &mut column.panels {
                if panel.state == PanelState::Maximized
                    && panel.maximize_scope == MaximizeScope::Window
                {
                    Self::restore_temporary_panel_state(panel);
                }
            }
        }
        let id = self.make_column();
        // Rebalance horizontal space equally across all columns.
        for c in &mut self.columns {
            c.weight = 1.0;
        }
        self.active_column = Some(id);
        id
    }

    pub fn remove_column(&mut self, id: ColumnId) -> bool {
        if self.columns.len() <= 1 {
            return false;
        }
        let Some(pos) = self.columns.iter().position(|c| c.id == id) else {
            return false;
        };
        let removed = self.columns.remove(pos);
        let removed_ids: Vec<PanelId> = removed.panels.iter().map(|p| p.id).collect();
        if self.focus_panel.is_some_and(|f| removed_ids.contains(&f)) {
            self.focus_panel = self
                .columns
                .iter()
                .flat_map(|c| c.panels.iter().map(|p| p.id))
                .next();
        }
        if let Some(CommandTarget::Column(cid)) = self.focus_command
            && !self.columns.iter().any(|c| c.id == cid)
        {
            self.focus_command = None;
        } else if let Some(CommandTarget::Panel(pid)) = self.focus_command
            && removed_ids.contains(&pid)
        {
            self.focus_command = None;
        }
        if self.active_column == Some(id) {
            self.active_column = self
                .columns
                .get(pos.min(self.columns.len() - 1))
                .map(|c| c.id);
        }
        if self
            .focus_panel
            .is_none_or(|id| !self.visible_panel_ids().contains(&id))
        {
            self.focus_panel = self.visible_panel_ids().first().copied();
        }
        true
    }

    pub fn column(&self, id: ColumnId) -> Option<&Column> {
        self.columns.iter().find(|c| c.id == id)
    }

    pub fn column_mut(&mut self, id: ColumnId) -> Option<&mut Column> {
        self.columns.iter_mut().find(|c| c.id == id)
    }

    pub fn column_index(&self, id: ColumnId) -> Option<usize> {
        self.columns.iter().position(|c| c.id == id)
    }

    pub fn panel(&self, id: PanelId) -> Option<&Panel> {
        self.columns
            .iter()
            .flat_map(|c| c.panels.iter())
            .find(|p| p.id == id)
    }

    pub fn panel_mut(&mut self, id: PanelId) -> Option<&mut Panel> {
        self.columns
            .iter_mut()
            .flat_map(|c| c.panels.iter_mut())
            .find(|p| p.id == id)
    }

    /// Restore a temporary Collapsed/Maximized state to whatever was active
    /// before it. Returns the new state.
    fn restore_temporary_panel_state(panel: &mut Panel) -> PanelState {
        let mut target = panel.restore_state;
        if target == panel.state {
            target = PanelState::Normal;
        }
        panel.state = target;
        panel.restore_state = PanelState::Normal;
        if target != PanelState::Maximized {
            panel.maximize_scope = MaximizeScope::Column;
        }
        target
    }

    /// Toggle Collapsed (title bar only) for a panel, preserving the previous
    /// Normal/Maximized state for the next toggle.
    pub fn toggle_panel_collapsed(&mut self, id: PanelId) -> Option<PanelState> {
        let panel = self.panel_mut(id)?;
        if panel.state == PanelState::Collapsed {
            Some(Self::restore_temporary_panel_state(panel))
        } else {
            let previous = panel.state;
            panel.restore_state = previous;
            panel.state = PanelState::Collapsed;
            Some(PanelState::Collapsed)
        }
    }

    /// Toggle Maximized for a panel. A panel in a stacked column fills that
    /// column; a panel alone in its column expands across the whole workspace.
    /// Only one panel is maximized at a time.
    pub fn toggle_panel_maximized(&mut self, id: PanelId) -> Option<PanelState> {
        let (ci, pi) = self.panel_location(id)?;
        if self.columns[ci].panels[pi].state == PanelState::Maximized {
            let panel = &mut self.columns[ci].panels[pi];
            return Some(Self::restore_temporary_panel_state(panel));
        }
        let scope = if self.columns[ci].panels.len() > 1 {
            MaximizeScope::Column
        } else {
            MaximizeScope::Window
        };
        for column in &mut self.columns {
            for panel in &mut column.panels {
                if panel.id != id && panel.state == PanelState::Maximized {
                    Self::restore_temporary_panel_state(panel);
                }
            }
        }
        let panel = &mut self.columns[ci].panels[pi];
        let previous = panel.state;
        panel.restore_state = previous;
        panel.state = PanelState::Maximized;
        panel.maximize_scope = scope;
        Some(PanelState::Maximized)
    }

    /// Restore a panel to Normal regardless of its previous temporary state.
    pub fn set_panel_normal(&mut self, id: PanelId) -> bool {
        let Some(panel) = self.panel_mut(id) else {
            return false;
        };
        let changed = panel.state != PanelState::Normal
            || panel.restore_state != PanelState::Normal
            || panel.maximize_scope != MaximizeScope::Column;
        panel.state = PanelState::Normal;
        panel.restore_state = PanelState::Normal;
        panel.maximize_scope = MaximizeScope::Column;
        changed
    }

    pub fn panel_state(&self, id: PanelId) -> Option<PanelState> {
        self.panel(id).map(|panel| panel.state)
    }

    pub fn panel_maximize_scope(&self, id: PanelId) -> Option<MaximizeScope> {
        self.panel(id).map(|panel| panel.maximize_scope)
    }

    /// Panels currently reachable in the layout, respecting Maximized overlays.
    pub fn visible_panel_ids(&self) -> Vec<PanelId> {
        if let Some(panel) = self
            .columns
            .iter()
            .flat_map(|c| c.panels.iter())
            .find(|panel| {
                panel.state == PanelState::Maximized
                    && panel.maximize_scope == MaximizeScope::Window
            })
        {
            return vec![panel.id];
        }
        let mut ids = Vec::new();
        for column in &self.columns {
            if let Some(panel) = column
                .panels
                .iter()
                .find(|panel| panel.state == PanelState::Maximized)
            {
                ids.push(panel.id);
            } else {
                ids.extend(column.panels.iter().map(|panel| panel.id));
            }
        }
        ids
    }

    pub fn panel_location(&self, id: PanelId) -> Option<(usize, usize)> {
        for (ci, col) in self.columns.iter().enumerate() {
            if let Some(pi) = col.panels.iter().position(|p| p.id == id) {
                return Some((ci, pi));
            }
        }
        None
    }

    pub fn panel_column(&self, id: PanelId) -> Option<ColumnId> {
        self.panel_location(id)
            .and_then(|(ci, _)| self.columns.get(ci).map(|c| c.id))
    }

    pub fn default_target_column(&self, preferred: Option<ColumnId>) -> Option<ColumnId> {
        preferred
            .filter(|id| self.columns.iter().any(|c| c.id == *id))
            .or(self.active_column)
            .filter(|id| self.columns.iter().any(|c| c.id == *id))
            .or_else(|| self.focus_panel.and_then(|p| self.panel_column(p)))
            .or_else(|| self.columns.first().map(|c| c.id))
    }

    pub fn add_panel(&mut self, column: Option<ColumnId>, content: PanelContent) -> PanelId {
        let target = self
            .default_target_column(column)
            .unwrap_or_else(|| self.add_column());
        self.push_panel_into(target, content, 20)
    }

    pub fn add_directory_panel(&mut self, column: Option<ColumnId>, path: PathBuf) -> PanelId {
        let visited = path.clone();
        let id = self.add_panel(
            column,
            PanelContent::Directory(DirectoryPanel::open_with_repaint(
                path,
                self.repaint.clone(),
            )),
        );
        self.note_directory_visit(&visited);
        id
    }

    pub fn add_places_panel(&mut self, column: Option<ColumnId>) -> PanelId {
        let panel = PlacesPanel::new(&self.favorites, &self.recent_dirs);
        self.add_panel(column, PanelContent::Places(panel))
    }

    pub fn add_preview_panel(
        &mut self,
        column: Option<ColumnId>,
        follow_source: Option<PanelId>,
    ) -> PanelId {
        let source_path = follow_source.and_then(|pid| self.cursor_path_for_panel(pid));
        let preview = PreviewPanel::with_state(PreviewMode::Follow, source_path, follow_source);
        let id = self.add_panel(column, PanelContent::Preview(preview));
        self.sync_preview_panels();
        id
    }

    pub fn preview_panel(&self) -> Option<PanelId> {
        self.columns
            .iter()
            .flat_map(|column| column.panels.iter())
            .find(|panel| matches!(panel.content, PanelContent::Preview(_)))
            .map(|panel| panel.id)
    }

    pub fn cursor_path_for_panel(&self, panel: PanelId) -> Option<PathBuf> {
        self.panel(panel)?.content.file_view()?.cursor_path()
    }

    fn is_file_cursor_panel(&self, panel: PanelId) -> bool {
        self.panel(panel)
            .is_some_and(|panel| panel.content.is_file_view())
    }

    /// Refresh Follow/Pin/Manual preview panels without changing focus.
    /// Returns true when any preview content changed.
    pub fn sync_preview_panels(&mut self) -> bool {
        let focused_source = self.focus_panel.filter(|id| self.is_file_cursor_panel(*id));
        let fallback_source = focused_source.or_else(|| {
            self.columns
                .iter()
                .flat_map(|column| column.panels.iter())
                .find(|panel| panel.content.is_file_view())
                .map(|panel| panel.id)
        });
        let ids: Vec<PanelId> = self
            .columns
            .iter()
            .flat_map(|column| column.panels.iter())
            .filter(|panel| matches!(panel.content, PanelContent::Preview(_)))
            .map(|panel| panel.id)
            .collect();
        let mut changed = false;
        for id in ids {
            let state = self.panel(id).and_then(|panel| match &panel.content {
                PanelContent::Preview(preview) => Some((preview.mode, preview.follow_source)),
                _ => None,
            });
            let Some((mode, current_source)) = state else {
                continue;
            };
            let source = if matches!(mode, PreviewMode::Follow) {
                current_source
                    .filter(|source| self.is_file_cursor_panel(*source))
                    .or(fallback_source)
            } else {
                current_source.filter(|source| self.panel(*source).is_some())
            };
            let path = if matches!(mode, PreviewMode::Follow) {
                source.and_then(|source| self.cursor_path_for_panel(source))
            } else {
                None
            };
            let Some(panel) = self.panel_mut(id) else {
                continue;
            };
            let PanelContent::Preview(preview) = &mut panel.content else {
                continue;
            };
            if matches!(mode, PreviewMode::Follow) {
                if preview.follow_source != source {
                    preview.follow_source = source;
                    changed = true;
                }
                if preview.update_path(path) {
                    changed = true;
                }
            }
            if preview.refresh_if_changed() {
                changed = true;
            }
        }
        changed
    }

    pub fn note_directory_visit(&mut self, path: &Path) {
        if !path.is_dir() {
            return;
        }
        let path = path.to_path_buf();
        self.recent_dirs.retain(|known| known != &path);
        self.recent_dirs.insert(0, path);
        self.recent_dirs.truncate(20);
        self.refresh_places_panels();
    }

    pub fn toggle_favorite_dir(&mut self, path: &Path) -> bool {
        let added = if let Some(index) = self.favorites.iter().position(|known| known == path) {
            self.favorites.remove(index);
            false
        } else {
            self.favorites.push(path.to_path_buf());
            self.favorites.sort();
            true
        };
        self.refresh_places_panels();
        added
    }

    pub fn is_favorite_dir(&self, path: &Path) -> bool {
        self.favorites.iter().any(|known| known == path)
    }

    pub fn refresh_places_panels(&mut self) {
        let favorites = self.favorites.clone();
        let recent = self.recent_dirs.clone();
        for panel in self.columns.iter_mut().flat_map(|c| c.panels.iter_mut()) {
            if let PanelContent::Places(places) = &mut panel.content {
                places.rebuild(&favorites, &recent);
            }
        }
    }

    /// Clicking a place in a Places panel turns that panel into a normal
    /// directory panel rooted at the selected path.
    pub fn replace_places_with_directory(&mut self, id: PanelId, path: PathBuf) -> bool {
        if !path.is_dir() {
            return false;
        }
        let repaint = self.repaint.clone();
        let Some(panel) = self.panel_mut(id) else {
            return false;
        };
        if !matches!(panel.content, PanelContent::Places(_)) {
            return false;
        }
        panel.content = PanelContent::Directory(DirectoryPanel::open_with_repaint(path, repaint));
        self.focus_panel = Some(id);
        self.focus_command = None;
        true
    }

    pub fn add_editor_panel(
        &mut self,
        column: Option<ColumnId>,
        path: PathBuf,
    ) -> Result<PanelId, String> {
        let editor = EditorPanel::open(path)?;
        Ok(self.add_panel(column, PanelContent::Editor(editor)))
    }

    pub fn add_untitled_editor_panel(&mut self, column: Option<ColumnId>) -> PanelId {
        self.add_panel(column, PanelContent::Editor(EditorPanel::new_untitled()))
    }

    pub fn add_repl_panel(&mut self, column: Option<ColumnId>) -> PanelId {
        self.add_panel(column, PanelContent::Repl(ReplPanel::new()))
    }

    pub fn add_tasks_panel(&mut self, column: Option<ColumnId>) -> PanelId {
        self.add_panel(column, PanelContent::Tasks(TasksPanel::new()))
    }

    pub fn add_search_panel(&mut self, column: Option<ColumnId>, root: PathBuf) -> PanelId {
        self.add_panel(column, PanelContent::Search(SearchPanel::new(root)))
    }

    pub fn add_file_set_panel(
        &mut self,
        column: Option<ColumnId>,
        paths: impl IntoIterator<Item = PathBuf>,
    ) -> PanelId {
        self.add_panel(
            column,
            PanelContent::FileSet(FileSetPanel::from_paths(paths)),
        )
    }

    pub fn add_help_panel(&mut self, column: Option<ColumnId>, panel: HelpPanel) -> PanelId {
        self.add_panel(column, PanelContent::Help(panel))
    }

    pub fn remap_file_set_paths(&mut self, pairs: &[(PathBuf, PathBuf)]) {
        if pairs.is_empty() {
            return;
        }
        for panel in self
            .columns
            .iter_mut()
            .flat_map(|column| column.panels.iter_mut())
        {
            if let PanelContent::FileSet(file_set) = &mut panel.content {
                file_set.remap_paths(pairs);
            }
        }
    }

    pub fn add_output_panel(
        &mut self,
        column: Option<ColumnId>,
        title: String,
        text: String,
    ) -> PanelId {
        self.add_panel(column, PanelContent::Output(OutputPanel::new(title, text)))
    }

    pub fn add_operation_plan_panel(
        &mut self,
        column: Option<ColumnId>,
        plan: crate::operation_plan::FileOperationPlan,
    ) -> PanelId {
        self.add_panel(
            column,
            PanelContent::OperationPlan(OperationPlanPanel::new(plan)),
        )
    }

    pub fn add_properties_panel(
        &mut self,
        column: Option<ColumnId>,
        paths: Vec<PathBuf>,
    ) -> PanelId {
        self.add_panel(
            column,
            PanelContent::Properties(PropertiesPanel::new(paths)),
        )
    }

    pub fn add_compare_panel(
        &mut self,
        column: Option<ColumnId>,
        left: PathBuf,
        right: PathBuf,
    ) -> PanelId {
        self.add_panel(
            column,
            PanelContent::Compare(ComparePanel::new(left, right)),
        )
    }

    pub fn add_terminal_panel(
        &mut self,
        column: Option<ColumnId>,
        command_line: Option<String>,
        cwd: Option<PathBuf>,
        repaint: Option<RepaintHandle>,
    ) -> Result<PanelId, String> {
        self.add_terminal_panel_titled(column, command_line, None, cwd, repaint)
    }

    pub fn add_terminal_panel_titled(
        &mut self,
        column: Option<ColumnId>,
        command_line: Option<String>,
        title: Option<String>,
        cwd: Option<PathBuf>,
        repaint: Option<RepaintHandle>,
    ) -> Result<PanelId, String> {
        let mut terminal = TerminalPanel::spawn(command_line, cwd, 80, 24, repaint)?;
        terminal.set_title_override(title);
        Ok(self.add_panel(column, PanelContent::Terminal(terminal)))
    }

    pub fn remove_panel(&mut self, id: PanelId) -> Option<Panel> {
        let (ci, pi) = self.panel_location(id)?;
        let column_id = self.columns[ci].id;
        let removed = self.columns[ci].panels.remove(pi);
        if self.focus_panel == Some(id) {
            self.focus_panel = self
                .columns
                .get(ci)
                .and_then(|c| {
                    c.panels
                        .get(pi)
                        .or_else(|| c.panels.get(pi.saturating_sub(1)))
                })
                .map(|p| p.id)
                .or_else(|| {
                    self.columns
                        .iter()
                        .flat_map(|c| c.panels.iter())
                        .map(|p| p.id)
                        .next()
                });
        }
        if self.focus_command == Some(CommandTarget::Panel(id)) {
            self.focus_command = None;
        }
        if self.active_column == Some(column_id)
            && !self
                .columns
                .iter()
                .any(|c| c.id == column_id && !c.panels.is_empty())
        {
            // Keep active column; empty columns are valid.
        }
        if self
            .focus_panel
            .is_none_or(|id| !self.visible_panel_ids().contains(&id))
        {
            self.focus_panel = self.visible_panel_ids().first().copied();
        }
        Some(removed)
    }

    pub fn move_panel(
        &mut self,
        id: PanelId,
        target_column: ColumnId,
        target_index: usize,
    ) -> bool {
        let Some((source_ci, source_pi)) = self.panel_location(id) else {
            return false;
        };
        let Some(target_ci) = self.column_index(target_column) else {
            return false;
        };
        // Moving panels is a layout-topology change; lift Maximized overlays in
        // the affected columns (and any window overlay) so the moved panel and
        // its new neighbors remain reachable.
        for (ci, col) in self.columns.iter_mut().enumerate() {
            for panel in &mut col.panels {
                if panel.state == PanelState::Maximized
                    && (panel.maximize_scope == MaximizeScope::Window
                        || ci == source_ci
                        || ci == target_ci)
                {
                    Self::restore_temporary_panel_state(panel);
                }
            }
        }
        let mut index = target_index.min(self.columns[target_ci].panels.len());
        if source_ci == target_ci {
            if source_pi < index {
                index = index.saturating_sub(1);
            }
            index = index.min(self.columns[target_ci].panels.len().saturating_sub(1));
            if source_pi == index {
                return false;
            }
            let panel = self.columns[source_ci].panels.remove(source_pi);
            self.columns[target_ci].panels.insert(index, panel);
        } else {
            let panel = self.columns[source_ci].panels.remove(source_pi);
            self.columns[target_ci].panels.insert(index, panel);
        }
        self.focus_panel = Some(id);
        self.active_column = Some(target_column);
        self.focus_command = None;
        true
    }

    pub fn set_column_panels_weights(&mut self, column: ColumnId, weights: &[u16]) {
        if let Some(col) = self.column_mut(column) {
            for (panel, weight) in col.panels.iter_mut().zip(weights.iter().copied()) {
                panel.weight = weight.max(1);
            }
        }
    }

    pub fn column_panel_weights(&self, column: ColumnId) -> Vec<u16> {
        self.column(column)
            .map(|c| c.panels.iter().map(|p| p.weight).collect())
            .unwrap_or_default()
    }

    /// Resize the boundary between panel `boundary - 1` and `boundary` in a
    /// column by `delta_cells` character rows. Positive delta grows the upper
    /// panel. `available_height` is the column body height (the region split
    /// between panels), so weight changes are converted to screen cells rather
    /// than applying the drag delta 1:1 to arbitrary layout weights.
    pub fn resize_panel_boundary(
        &mut self,
        column: ColumnId,
        boundary: usize,
        delta_cells: i32,
        available_height: u16,
    ) -> bool {
        let Some(col) = self.column_mut(column) else {
            return false;
        };
        if boundary == 0 || boundary >= col.panels.len() {
            return false;
        }
        if col.panels[boundary - 1].state == PanelState::Collapsed
            || col.panels[boundary].state == PanelState::Collapsed
        {
            return false;
        }
        let normal_indices: Vec<usize> = col
            .panels
            .iter()
            .enumerate()
            .filter(|(_, panel)| panel.state != PanelState::Collapsed)
            .map(|(index, _)| index)
            .collect();
        if normal_indices.len() < 2 {
            return false;
        }
        let Some(upper_pos) = normal_indices
            .iter()
            .position(|index| *index == boundary - 1)
        else {
            return false;
        };
        let Some(lower_pos) = normal_indices.iter().position(|index| *index == boundary) else {
            return false;
        };
        let collapsed_count = col.panels.len() - normal_indices.len();
        let remaining_height = available_height.saturating_sub(collapsed_count as u16);
        let current_weights: Vec<u32> = normal_indices
            .iter()
            .map(|index| u32::from(col.panels[*index].weight.max(1)))
            .collect();
        // Reconstruct the exact row heights the layout engine currently gives
        // these panels; this accounts for collapsed rows, minimum heights, and
        // largest-remainder rounding.
        let heights = split_weighted(&current_weights, remaining_height, MIN_PANEL_HEIGHT);
        let Some(&upper_height) = heights.get(upper_pos) else {
            return false;
        };
        let Some(&lower_height) = heights.get(lower_pos) else {
            return false;
        };
        let pair_height = u32::from(upper_height) + u32::from(lower_height);
        let min_height =
            if remaining_height >= MIN_PANEL_HEIGHT.saturating_mul(normal_indices.len() as u16) {
                u32::from(MIN_PANEL_HEIGHT)
            } else if remaining_height >= normal_indices.len() as u16 {
                1
            } else {
                0
            };
        if pair_height < min_height.saturating_mul(2) {
            return false;
        }
        let target_upper = (i32::from(upper_height) + delta_cells)
            .clamp(min_height as i32, (pair_height - min_height) as i32)
            as u32;
        if target_upper == u32::from(upper_height) {
            return false;
        }
        let target_lower = pair_height - target_upper;
        let mut desired = heights.clone();
        desired[upper_pos] = target_upper as u16;
        desired[lower_pos] = target_lower as u16;

        // Convert desired row heights back into fine-grained integer weights:
        // split_weighted distributes the surplus above MIN_PANEL_HEIGHT
        // proportionally to weights.
        let base =
            if remaining_height >= MIN_PANEL_HEIGHT.saturating_mul(normal_indices.len() as u16) {
                u32::from(MIN_PANEL_HEIGHT)
            } else {
                0
            };
        let surpluses: Vec<u32> = desired
            .iter()
            .map(|height| u32::from(*height).saturating_sub(base))
            .collect();
        let max_surplus = surpluses.iter().copied().max().unwrap_or(0);
        if max_surplus == 0 {
            return false;
        }
        let scale = (65_000 / max_surplus).max(1);
        let new_weights: Vec<u16> = surpluses
            .iter()
            .map(|surplus| {
                if *surplus == 0 {
                    1
                } else {
                    surplus.saturating_mul(scale).min(65_535) as u16
                }
            })
            .collect();
        let mut changed = false;
        for (position, panel_index) in normal_indices.iter().copied().enumerate() {
            let weight = new_weights.get(position).copied().unwrap_or(1);
            if col.panels[panel_index].weight != weight {
                col.panels[panel_index].weight = weight;
                changed = true;
            }
        }
        changed
    }

    pub fn swap_panels_in_column(&mut self, column: ColumnId, a: usize, b: usize) -> bool {
        let Some(col) = self.column_mut(column) else {
            return false;
        };
        if a >= col.panels.len() || b >= col.panels.len() || a == b {
            return false;
        }
        col.panels.swap(a, b);
        true
    }

    pub fn column_order(&self) -> Vec<ColumnId> {
        self.columns.iter().map(|column| column.id).collect()
    }

    pub fn restore_column_order(&mut self, order: &[ColumnId]) -> bool {
        if order.len() != self.columns.len() {
            return false;
        }
        let mut restored = Vec::with_capacity(self.columns.len());
        for id in order {
            let Some(index) = self.columns.iter().position(|column| column.id == *id) else {
                return false;
            };
            restored.push(self.columns.remove(index));
        }
        restored.append(&mut self.columns);
        self.columns = restored;
        true
    }

    pub fn restore_column_weights(&mut self, weights: &[f32]) {
        for (column, weight) in self.columns.iter_mut().zip(weights.iter().copied()) {
            column.weight = weight.max(0.05);
        }
    }

    pub fn move_column(&mut self, id: ColumnId, target_index: usize) -> bool {
        let Some(from) = self.column_index(id) else {
            return false;
        };
        let to = target_index.min(self.columns.len().saturating_sub(1));
        if from == to {
            return false;
        }
        let column = self.columns.remove(from);
        self.columns.insert(to, column);
        true
    }

    pub fn swap_panels(&mut self, a: PanelId, b: PanelId) -> bool {
        if a == b {
            return false;
        }
        let Some((ca, pa)) = self.panel_location(a) else {
            return false;
        };
        let Some((cb, pb)) = self.panel_location(b) else {
            return false;
        };
        if ca == cb {
            self.columns[ca].panels.swap(pa, pb);
            return true;
        }
        let panel_a = self.columns[ca].panels.remove(pa);
        let panel_b = self.columns[cb].panels.remove(pb);
        let insert_b = pa.min(self.columns[cb].panels.len());
        self.columns[cb].panels.insert(insert_b, panel_a);
        let insert_a = pb.min(self.columns[ca].panels.len());
        self.columns[ca].panels.insert(insert_a, panel_b);
        true
    }

    pub fn equalize_columns(&mut self) {
        for column in &mut self.columns {
            column.weight = 1.0;
        }
    }

    pub fn equalize_panels(&mut self, column: ColumnId) {
        if let Some(column) = self.column_mut(column) {
            for panel in &mut column.panels {
                panel.weight = 1;
            }
        }
    }

    /// Resize the divider between column `index` and `index + 1` by
    /// `delta_cells` (positive moves the divider right). Restores `start_weights`
    /// first so callers can apply an absolute drag delta from drag start.
    pub fn resize_column_divider(
        &mut self,
        index: usize,
        start_weights: &[f32],
        delta_cells: i32,
        workspace_width: u16,
    ) -> bool {
        if index + 1 >= self.columns.len() || workspace_width == 0 {
            return false;
        }
        if start_weights.len() == self.columns.len() {
            for (col, w) in self.columns.iter_mut().zip(start_weights.iter()) {
                col.weight = w.max(0.01);
            }
        }
        let total_weight: f32 = self.columns.iter().map(|c| c.weight.max(0.01)).sum();
        if total_weight <= 0.0 {
            return false;
        }
        let per_cell = total_weight / workspace_width as f32;
        let min_cells = MIN_COLUMN_WIDTH.min(workspace_width / 2).max(1) as f32;
        let min_weight = per_cell * min_cells;
        let left = self.columns[index].weight;
        let right = self.columns[index + 1].weight;
        let pair = left + right;
        let target_left = (left + delta_cells as f32 * per_cell)
            .clamp(min_weight, (pair - min_weight).max(min_weight));
        if (target_left - left).abs() < f32::EPSILON {
            return false;
        }
        self.columns[index].weight = target_left;
        self.columns[index + 1].weight = (pair - target_left).max(0.01);
        true
    }

    pub fn column_weights(&self) -> Vec<f32> {
        self.columns.iter().map(|c| c.weight).collect()
    }

    pub fn layout_inputs(&self) -> Vec<LayoutColumn> {
        self.columns
            .iter()
            .map(|col| LayoutColumn {
                id: col.id,
                weight: col.weight,
                command_width: text_width(col.command.text()),
                panels: col
                    .panels
                    .iter()
                    .map(|p| LayoutPanel {
                        id: p.id,
                        weight: p.weight,
                        title_text_width: text_width(&p.title()),
                        command_width: text_width(p.command.text()),
                        state: p.state,
                        maximize_scope: p.maximize_scope,
                    })
                    .collect(),
            })
            .collect()
    }

    pub fn layout(&self, width: u16, height: u16, controls_width: u16) -> WorkspaceLayout {
        let global_width = text_width(self.global_command.text());
        compute_layout(
            width,
            height,
            controls_width,
            global_width,
            &self.layout_inputs(),
        )
    }

    pub fn command_buffer(&self, target: CommandTarget) -> Option<&LogicalBuffer> {
        match target {
            CommandTarget::Global => Some(&self.global_command),
            CommandTarget::Column(id) => self.column(id).map(|c| &c.command),
            CommandTarget::Panel(id) => self.panel(id).map(|p| &p.command),
        }
    }

    pub fn command_buffer_mut(&mut self, target: CommandTarget) -> Option<&mut LogicalBuffer> {
        match target {
            CommandTarget::Global => Some(&mut self.global_command),
            CommandTarget::Column(id) => self.column_mut(id).map(|c| &mut c.command),
            CommandTarget::Panel(id) => self.panel_mut(id).map(|p| &mut p.command),
        }
    }

    pub fn command_target_from_hit(hit: CommandBarHit) -> CommandTarget {
        match hit {
            CommandBarHit::Global => CommandTarget::Global,
            CommandBarHit::Column(id) => CommandTarget::Column(id),
            CommandBarHit::Panel(id) => CommandTarget::Panel(id),
        }
    }

    pub fn context_for_target(&self, target: CommandTarget) -> Option<InvocationContext> {
        match target {
            CommandTarget::Global => Some(InvocationContext::Global),
            CommandTarget::Column(id) => self
                .column(id)
                .map(|c| InvocationContext::Column { column: c.id.0 }),
            CommandTarget::Panel(id) => {
                let (ci, _) = self.panel_location(id)?;
                let column = self.columns.get(ci)?.id.0;
                let panel = self.panel(id)?;
                if matches!(panel.content, PanelContent::Repl(_)) {
                    Some(InvocationContext::Repl {
                        column,
                        panel: id.0,
                    })
                } else {
                    Some(InvocationContext::Panel {
                        column,
                        panel: id.0,
                        kind: panel.kind_name().to_string(),
                        path: panel.path_for_context(),
                    })
                }
            }
        }
    }

    pub fn context_for_panel(&self, id: PanelId) -> Option<InvocationContext> {
        self.context_for_target(CommandTarget::Panel(id))
    }

    pub fn refresh_directories(&mut self) {
        for panel in self.columns.iter_mut().flat_map(|c| c.panels.iter_mut()) {
            if let Some(view) = panel.content.file_view_mut() {
                view.refresh();
            }
        }
    }

    /// Poll directory and File Set panels for external filesystem changes.
    pub fn poll_directory_watches(&mut self) -> bool {
        let mut changed = false;
        for panel in self.columns.iter_mut().flat_map(|c| c.panels.iter_mut()) {
            match &mut panel.content {
                PanelContent::Directory(dir) => changed |= dir.refresh_if_changed(),
                PanelContent::FileSet(file_set) => changed |= file_set.refresh_existence(),
                PanelContent::Preview(preview) => changed |= preview.refresh_if_changed(),
                _ => {}
            }
        }
        changed
    }

    /// Poll compare workers and rebuild panels when results arrive.
    pub fn poll_compare_panels(&mut self) -> bool {
        let mut changed = false;
        for panel in self.columns.iter_mut().flat_map(|c| c.panels.iter_mut()) {
            if let PanelContent::Compare(compare) = &mut panel.content {
                changed |= compare.poll_background();
            }
        }
        changed
    }

    /// Restart every Compare panel after file operations changed the trees.
    pub fn refresh_compare_panels(&mut self) {
        for panel in self.columns.iter_mut().flat_map(|c| c.panels.iter_mut()) {
            if let PanelContent::Compare(compare) = &mut panel.content {
                compare.restart();
            }
        }
    }

    pub fn update_task_panels(&mut self, tasks: &[crate::tasks::TaskRecord]) {
        for panel in self.columns.iter_mut().flat_map(|c| c.panels.iter_mut()) {
            if let PanelContent::Tasks(tasks_panel) = &mut panel.content {
                tasks_panel.update(tasks);
            }
        }
    }

    pub fn update_search_panels(&mut self, tasks: &[crate::tasks::TaskRecord]) {
        for panel in self.columns.iter_mut().flat_map(|c| c.panels.iter_mut()) {
            if let PanelContent::Search(search) = &mut panel.content
                && let Some(task_id) = search.task_id
                && let Some(record) = tasks.iter().find(|task| task.id == task_id)
            {
                search.sync_from_task(record);
            }
        }
    }

    pub fn serialize_persistence(&self) -> String {
        let mut lines = vec!["engawa-layout-v1".to_string()];
        lines.push(format!(
            "global\t{}",
            hex_encode(self.global_command.text())
        ));
        let encode_paths = |paths: &[PathBuf]| {
            paths
                .iter()
                .map(|path| hex_encode(&path.display().to_string()))
                .collect::<Vec<_>>()
                .join(",")
        };
        lines.push(format!(
            "places\t{}\t{}",
            encode_paths(&self.favorites),
            encode_paths(&self.recent_dirs)
        ));
        for column in &self.columns {
            lines.push(format!(
                "column\t{}\t{}",
                hex_encode(&column.weight.to_string()),
                hex_encode(column.command.text())
            ));
            for panel in &column.panels {
                let (first, second, third) = match &panel.content {
                    PanelContent::Directory(dir) => (
                        dir.path.display().to_string(),
                        String::new(),
                        dir.persistence_state(),
                    ),
                    PanelContent::Editor(ed) => match &ed.path {
                        Some(path) => (path.display().to_string(), String::new(), String::new()),
                        None => (String::new(), ed.buffer.text().to_string(), String::new()),
                    },
                    PanelContent::Search(search) => (
                        search.root.display().to_string(),
                        search.pattern.clone(),
                        format!(
                            "mode={};case={};regex={};view={}",
                            search.mode.label(),
                            u8::from(search.options.case_sensitive),
                            u8::from(search.options.use_regex),
                            search.view.label().to_lowercase(),
                        ),
                    ),
                    PanelContent::FileSet(file_set) => (
                        String::new(),
                        file_set
                            .paths
                            .iter()
                            .map(|path| path.display().to_string())
                            .collect::<Vec<_>>()
                            .join("\n"),
                        String::new(),
                    ),
                    PanelContent::Output(output) => (
                        output.buffer.text().to_string(),
                        output.title.clone(),
                        String::new(),
                    ),
                    PanelContent::Preview(preview) => (
                        preview
                            .path
                            .as_ref()
                            .map(|path| path.display().to_string())
                            .unwrap_or_default(),
                        preview.mode.as_str().to_string(),
                        preview
                            .follow_source
                            .map(|id| id.0.to_string())
                            .unwrap_or_default(),
                    ),
                    PanelContent::Properties(properties) => (
                        String::new(),
                        properties
                            .paths
                            .iter()
                            .map(|path| path.display().to_string())
                            .collect::<Vec<_>>()
                            .join("\n"),
                        String::new(),
                    ),
                    PanelContent::Compare(compare) => {
                        (String::new(), String::new(), compare.persistence_state())
                    }
                    PanelContent::OperationPlan(plan) => {
                        (String::new(), String::new(), plan.persistence_state())
                    }
                    PanelContent::Terminal(terminal) => (
                        terminal.cwd().display().to_string(),
                        terminal.command_line().to_string(),
                        terminal.title_override().unwrap_or("").to_string(),
                    ),
                    _ => (String::new(), String::new(), String::new()),
                };
                lines.push(format!(
                    "panel\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
                    panel.content.kind_name(),
                    panel.weight,
                    hex_encode(panel.command.text()),
                    hex_encode(&first),
                    hex_encode(&second),
                    hex_encode(&third),
                    panel.state.code(),
                    panel.restore_state.code(),
                    panel.maximize_scope.code()
                ));
            }
        }
        lines.join("\n")
    }

    pub fn restore_persistence(&mut self, data: &str) -> bool {
        self.restore_persistence_with(data, None)
    }

    pub fn restore_persistence_with(&mut self, data: &str, repaint: Option<RepaintHandle>) -> bool {
        let mut lines = data.lines();
        if lines.next() != Some("engawa-layout-v1") {
            return false;
        }
        let mut global_text: Option<String> = None;
        let mut columns: Vec<Column> = Vec::new();
        let mut next_column_id = 1u64;
        let mut next_panel_id = 1u64;
        let mut current_column: Option<Column> = None;
        let mut restored_favorites = self.favorites.clone();
        let mut restored_recent = self.recent_dirs.clone();
        let decode_paths = |value: Option<&&str>| -> Option<Vec<PathBuf>> {
            value.map(|value| {
                value
                    .split(',')
                    .filter(|entry| !entry.is_empty())
                    .filter_map(hex_decode)
                    .map(PathBuf::from)
                    .collect()
            })
        };
        for line in lines {
            let fields: Vec<&str> = line.split('\t').collect();
            match fields.first().copied() {
                Some("global") => {
                    if let Some(Some(text)) = fields.get(1).map(|s| hex_decode(s)) {
                        global_text = Some(text);
                    }
                }
                Some("places") => {
                    if let Some(favorites) = decode_paths(fields.get(1)) {
                        restored_favorites = favorites;
                    }
                    if let Some(recent) = decode_paths(fields.get(2)) {
                        restored_recent = recent;
                    }
                }
                Some("column") => {
                    if let Some(previous) = current_column.take() {
                        columns.push(previous);
                    }
                    let weight = fields
                        .get(1)
                        .and_then(|s| hex_decode(s))
                        .and_then(|s| s.parse::<f32>().ok())
                        .unwrap_or(1.0)
                        .max(0.05);
                    let command_text = fields
                        .get(2)
                        .and_then(|s| hex_decode(s))
                        .unwrap_or_default();
                    let command_text = if matches!(
                        command_text.as_str(),
                        "dir edit repl tasks find term colleft colright close"
                            | "dir fset edit repl tasks find term colleft colright close"
                    ) {
                        "dir edit term repl close".to_string()
                    } else {
                        command_text
                    };
                    let mut command = LogicalBuffer::editable(true);
                    command.set_show_scrollbar(false);
                    command.set_wrap(true);
                    command.set_text(command_text);
                    current_column = Some(Column {
                        id: ColumnId(next_column_id),
                        weight,
                        command,
                        panels: Vec::new(),
                    });
                    next_column_id += 1;
                }
                Some("panel") => {
                    let Some(column) = current_column.as_mut() else {
                        continue;
                    };
                    let kind = fields.get(1).copied().unwrap_or("");
                    let weight = fields
                        .get(2)
                        .and_then(|s| s.parse::<u16>().ok())
                        .unwrap_or(20)
                        .max(4);
                    let mut command_text = fields
                        .get(3)
                        .and_then(|s| hex_decode(s))
                        .unwrap_or_default();
                    let old_default = match kind {
                        "directory" => matches!(
                            command_text.as_str(),
                            "up cp mv rm ren bren mkdir touch ls paste"
                                | "up cp mv rm ren bren mkdir touch ls paste view"
                                | "up cp mv rm ren bren mkdir touch ls paste view close"
                                | "up cp mv rm ren bren mkdir touch ls paste view fset close"
                                | "up cp mv rm ren bren wdir mkdir touch ls paste view fset close"
                        ),
                        "editor" => command_text == "save close",
                        "tasks" => command_text == "clear close",
                        "search" => matches!(
                            command_text.as_str(),
                            "find close"
                                | "find fset clear close"
                                | "find grep fset clear close"
                                | "find filter collect close"
                        ),
                        "fileset" => command_text == "add cp mv rm ren export hash clear close",
                        _ => false,
                    };
                    if old_default {
                        command_text = Panel::default_command_text(kind).to_string();
                    }
                    let first = fields
                        .get(4)
                        .and_then(|s| hex_decode(s))
                        .unwrap_or_default();
                    let second = fields
                        .get(5)
                        .and_then(|s| hex_decode(s))
                        .unwrap_or_default();
                    let third = fields
                        .get(6)
                        .and_then(|s| hex_decode(s))
                        .unwrap_or_default();
                    let content = match kind {
                        "directory" => {
                            let mut dir =
                                DirectoryPanel::open_with_repaint(&first, repaint.clone());
                            dir.apply_persistence_state(&third);
                            PanelContent::Directory(dir)
                        }
                        "editor" => {
                            if first.is_empty() {
                                let mut editor = EditorPanel::new_untitled();
                                editor.buffer.set_text(&second);
                                PanelContent::Editor(editor)
                            } else {
                                match EditorPanel::open(&first) {
                                    Ok(editor) => PanelContent::Editor(editor),
                                    Err(_) => continue,
                                }
                            }
                        }
                        "repl" => PanelContent::Repl(ReplPanel::new()),
                        "tasks" => PanelContent::Tasks(TasksPanel::new()),
                        "search" => {
                            let mut search = SearchPanel::new(PathBuf::from(&first));
                            search.pattern = second;
                            for part in third.split(';') {
                                let Some((key, value)) = part.split_once('=') else {
                                    continue;
                                };
                                match key {
                                    "mode" if value == "content" => {
                                        search.mode = crate::panels::SearchMode::Content;
                                    }
                                    "mode" if value == "name" => {
                                        search.mode = crate::panels::SearchMode::Name;
                                    }
                                    "case" => {
                                        search.options.case_sensitive = value == "1";
                                    }
                                    "regex" => {
                                        search.options.use_regex = value == "1";
                                    }
                                    "view" if value == "matches" => {
                                        search.view = crate::panels::SearchView::Matches;
                                    }
                                    "view" if value == "files" => {
                                        search.view = crate::panels::SearchView::Files;
                                    }
                                    _ => {}
                                }
                            }
                            search.done = true;
                            search.rebuild();
                            PanelContent::Search(search)
                        }
                        "fileset" => {
                            let paths = second
                                .lines()
                                .map(str::trim)
                                .filter(|line| !line.is_empty())
                                .map(PathBuf::from);
                            PanelContent::FileSet(FileSetPanel::from_paths(paths))
                        }
                        "output" => PanelContent::Output(OutputPanel::new(second, first)),
                        "preview" => {
                            let path = if first.trim().is_empty() {
                                None
                            } else {
                                Some(PathBuf::from(first))
                            };
                            let follow_source = third.parse::<u64>().ok().map(PanelId);
                            PanelContent::Preview(PreviewPanel::with_state(
                                PreviewMode::parse(&second),
                                path,
                                follow_source,
                            ))
                        }
                        "places" => PanelContent::Places(PlacesPanel::new(
                            &restored_favorites,
                            &restored_recent,
                        )),
                        "operation-plan" => match OperationPlanPanel::from_persistence(&third) {
                            Some(plan) => PanelContent::OperationPlan(plan),
                            None => continue,
                        },
                        "compare" => match ComparePanel::from_persistence(&third) {
                            Some(compare) => PanelContent::Compare(compare),
                            None => continue,
                        },
                        "properties" => {
                            let paths = second
                                .lines()
                                .map(str::trim)
                                .filter(|line| !line.is_empty())
                                .map(PathBuf::from)
                                .collect();
                            PanelContent::Properties(PropertiesPanel::new(paths))
                        }
                        "terminal" => {
                            let command = if second.trim().is_empty() {
                                None
                            } else {
                                Some(second)
                            };
                            let cwd = if first.trim().is_empty() {
                                None
                            } else {
                                Some(PathBuf::from(first))
                            };
                            match TerminalPanel::spawn(command, cwd, 80, 24, repaint.clone()) {
                                Ok(mut terminal) => {
                                    terminal
                                        .set_title_override(Some(third).filter(|t| !t.is_empty()));
                                    PanelContent::Terminal(terminal)
                                }
                                Err(_) => continue,
                            }
                        }
                        _ => continue,
                    };
                    let mut command = LogicalBuffer::editable(true);
                    command.set_show_scrollbar(false);
                    command.set_wrap(true);
                    command.set_text(command_text);
                    let state = fields
                        .get(7)
                        .and_then(|code| PanelState::from_code(code))
                        .unwrap_or(PanelState::Normal);
                    let mut restore_state = fields
                        .get(8)
                        .and_then(|code| PanelState::from_code(code))
                        .unwrap_or(PanelState::Normal);
                    if restore_state == state && restore_state != PanelState::Normal {
                        restore_state = PanelState::Normal;
                    }
                    if state == PanelState::Normal {
                        restore_state = PanelState::Normal;
                    }
                    let maximize_scope = fields
                        .get(9)
                        .and_then(|code| MaximizeScope::from_code(code))
                        .unwrap_or(MaximizeScope::Column);
                    column.panels.push(Panel {
                        id: PanelId(next_panel_id),
                        weight,
                        state,
                        restore_state,
                        maximize_scope,
                        command,
                        content,
                    });
                    next_panel_id += 1;
                }
                _ => {}
            }
        }
        if let Some(previous) = current_column.take() {
            columns.push(previous);
        }
        if columns.is_empty() {
            return false;
        }
        if let Some(text) = global_text {
            let text = if matches!(
                text.as_str(),
                "col run hash cmp" | "col run hash cmp undo log"
            ) {
                "col tasks help".to_string()
            } else {
                text
            };
            self.global_command.set_text(text);
        }
        self.columns = columns;
        self.next_column_id = next_column_id;
        self.next_panel_id = next_panel_id;
        self.favorites = restored_favorites;
        self.recent_dirs = restored_recent;
        self.active_column = self.columns.first().map(|c| c.id);
        self.focus_panel = self
            .visible_panel_ids()
            .first()
            .copied()
            .or_else(|| self.panel_ids().first().copied());
        self.focus_command = None;
        true
    }

    pub fn panel_ids(&self) -> Vec<PanelId> {
        self.columns
            .iter()
            .flat_map(|c| c.panels.iter().map(|p| p.id))
            .collect()
    }

    /// Path of a directory panel other than `except`, if one exists.
    pub fn other_directory_path(&self, except: PanelId) -> Option<PathBuf> {
        for col in &self.columns {
            for panel in &col.panels {
                if panel.id == except {
                    continue;
                }
                if let PanelContent::Directory(dir) = &panel.content {
                    return Some(dir.path.clone());
                }
            }
        }
        None
    }

    pub fn first_directory_path(&self) -> Option<PathBuf> {
        self.columns.iter().find_map(|column| {
            column.panels.iter().find_map(|panel| match &panel.content {
                PanelContent::Directory(dir) => Some(dir.path.clone()),
                _ => None,
            })
        })
    }

    pub fn clear_compositions(&mut self) {
        self.global_command.clear_composition();
        for column in &mut self.columns {
            column.command.clear_composition();
            for panel in &mut column.panels {
                panel.command.clear_composition();
                match &mut panel.content {
                    PanelContent::Directory(dir) => {
                        if let Some(edit) = &mut dir.edit {
                            edit.buffer.clear_composition();
                        }
                    }
                    PanelContent::Editor(ed) => ed.buffer.clear_composition(),
                    PanelContent::Repl(repl) => repl.input.clear_composition(),
                    _ => {}
                }
            }
        }
    }

    pub fn focus_panel_mut(&mut self) -> Option<&mut Panel> {
        self.focus_panel.and_then(|id| self.panel_mut(id))
    }
}

/// Convenience helper used by tests and click routing.
pub fn panel_at(layout: &WorkspaceLayout, x: u16, y: u16) -> Option<PanelId> {
    layout.panel_at(x, y).map(|p| p.id)
}

pub fn rect_contains(rect: Rect, x: u16, y: u16) -> bool {
    rect.contains(x, y)
}

pub(crate) fn hex_encode(text: &str) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(text.len() * 2);
    for byte in text.bytes() {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

pub(crate) fn hex_decode(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    if !bytes.len().is_multiple_of(2) {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.chunks(2) {
        let hi = (pair[0] as char).to_digit(16)?;
        let lo = (pair[1] as char).to_digit(16)?;
        out.push((hi * 16 + lo) as u8);
    }
    String::from_utf8(out).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::InvocationContext;
    use crate::layout::CommandBarHit;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "engawa-ws-test-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn default_workspace_is_dual_column_with_directory_left_and_empty_right() {
        let dir = temp_dir("default");
        let workspace = Workspace::new(&dir);
        assert_eq!(workspace.columns.len(), 2);
        assert_eq!(workspace.columns[0].panels.len(), 1);
        assert!(matches!(
            workspace.columns[0].panels[0].content,
            PanelContent::Directory(_)
        ));
        assert!(workspace.columns[1].panels.is_empty());
        assert_eq!(workspace.columns[0].panels[0].title(), "Dir");
        let layout = workspace.layout(120, 36, 9);
        assert_eq!(layout.columns.len(), 2);
        assert_eq!(layout.columns[0].rect.w + layout.columns[1].rect.w, 120);
        let grip = layout.columns[0].panels[0].grip;
        assert_eq!(grip.x, layout.columns[0].panels[0].rect.right() - 3);
        assert_eq!(grip.w, 3);
        assert!(layout.dividers[0].boundary_x > 0);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn columns_and_panels_can_be_added_moved_and_closed() {
        let dir = temp_dir("ops");
        let mut workspace = Workspace::new(&dir);
        let right = workspace.columns[1].id;
        let third = workspace.add_column();
        assert_eq!(workspace.columns.len(), 3);
        let repl = workspace.add_repl_panel(Some(third));
        let tasks = workspace.add_tasks_panel(Some(third));
        let editor_path = dir.join("note.txt");
        std::fs::write(&editor_path, b"hello").unwrap();
        let editor = workspace
            .add_editor_panel(Some(right), editor_path)
            .unwrap();
        assert_eq!(workspace.columns[2].panels.len(), 2);
        assert!(workspace.move_panel(repl, right, 0));
        assert_eq!(workspace.panel_location(repl).unwrap().0, 1);
        assert_eq!(workspace.panel_location(editor).unwrap(), (1, 1));
        // Reorder within the same column.
        assert!(workspace.move_panel(tasks, right, 0));
        let right_ids: Vec<PanelId> = workspace.columns[1].panels.iter().map(|p| p.id).collect();
        let left_ids: Vec<PanelId> = workspace.columns[0].panels.iter().map(|p| p.id).collect();
        assert_eq!(left_ids.len(), 1);
        assert!(right_ids.contains(&tasks));
        assert!(right_ids.contains(&repl));
        assert!(right_ids.contains(&editor));
        // Removing a panel and a column.
        workspace.remove_panel(repl);
        assert!(workspace.panel(repl).is_none());
        assert!(workspace.remove_column(third));
        assert_eq!(workspace.columns.len(), 2);
        assert!(!workspace.remove_column(third));
        // Cannot close the last remaining column down to zero.
        let left_id = workspace.columns[0].id;
        assert!(workspace.remove_column(left_id));
        assert!(!workspace.remove_column(workspace.columns[0].id));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn columns_reorder_and_layout_persists_roundtrip() {
        let dir = temp_dir("persist");
        let other = temp_dir("persist-other");
        let mut workspace = Workspace::new(&dir);
        let left = workspace.columns[0].id;
        assert!(workspace.move_column(left, 1));
        assert_eq!(workspace.columns.len(), 2);
        assert!(workspace.columns[0].panels.is_empty());
        assert!(matches!(
            workspace.columns[1].panels[0].content,
            PanelContent::Directory(_)
        ));
        workspace.add_output_panel(Some(left), "note".into(), "hello\nworld".into());
        let search = workspace.add_search_panel(Some(left), dir.clone());
        if let Some(panel) = workspace.panel_mut(search)
            && let PanelContent::Search(search) = &mut panel.content
        {
            search.pattern = "Needle".into();
            search.mode = crate::panels::SearchMode::Content;
            search.options = crate::fs_ops::SearchOptions {
                case_sensitive: true,
                use_regex: true,
            };
            search.view = crate::panels::SearchView::Matches;
            search.done = true;
            search.rebuild();
        }
        let untitled = workspace.add_untitled_editor_panel(Some(left));
        if let Some(panel) = workspace.panel_mut(untitled)
            && let PanelContent::Editor(editor) = &mut panel.content
        {
            editor.buffer.insert_text("draft text");
        }
        let dir_panel = workspace.columns[1].panels[0].id;
        if let Some(panel) = workspace.panel_mut(dir_panel)
            && let PanelContent::Directory(dir) = &mut panel.content
        {
            dir.apply_persistence_state("detailed:size:0");
        }
        let serialized = workspace.serialize_persistence();
        let encoded = hex_encode(&serialized);
        let decoded = hex_decode(&encoded).unwrap();
        assert_eq!(decoded, serialized);

        let mut restored = Workspace::new(&other);
        assert!(restored.restore_persistence(&decoded));
        assert_eq!(restored.columns.len(), 2);
        assert!(restored.columns[0].panels.is_empty());
        assert_eq!(restored.columns[1].panels.len(), 4);
        assert!(matches!(
            restored.columns[1].panels[0].content,
            PanelContent::Directory(_)
        ));
        if let PanelContent::Directory(dir) = &restored.columns[1].panels[0].content {
            assert_eq!(dir.persistence_state(), "detailed:size:0::");
        }
        match &restored.columns[1].panels[1].content {
            PanelContent::Output(out) => {
                assert_eq!(out.title, "note");
                assert_eq!(out.buffer.text(), "hello\nworld");
            }
            _ => panic!("expected output panel"),
        }
        match &restored.columns[1].panels[2].content {
            PanelContent::Search(search) => {
                assert_eq!(search.root, dir);
                assert_eq!(search.pattern, "Needle");
                assert_eq!(search.mode, crate::panels::SearchMode::Content);
                assert!(search.options.case_sensitive);
                assert!(search.options.use_regex);
                assert_eq!(search.view, crate::panels::SearchView::Matches);
                assert!(search.done);
            }
            _ => panic!("expected search panel"),
        }
        match &restored.columns[1].panels[3].content {
            PanelContent::Editor(editor) => {
                assert!(editor.path.is_none());
                assert_eq!(editor.buffer.text(), "draft text");
                assert!(editor.is_dirty());
            }
            _ => panic!("expected untitled editor panel"),
        }
        std::fs::remove_dir_all(dir).unwrap();
        std::fs::remove_dir_all(other).unwrap();
    }

    #[test]
    fn workspace_places_favorites_recent_and_panel_persistence() {
        let dir = temp_dir("places-ws");
        let child = dir.join("child");
        std::fs::create_dir_all(&child).unwrap();
        let other = temp_dir("places-ws-other");
        let mut workspace = Workspace::new(&dir);
        assert!(workspace.recent_dirs.contains(&dir));
        workspace.note_directory_visit(&child);
        assert_eq!(workspace.recent_dirs.first(), Some(&child));
        assert!(workspace.recent_dirs.contains(&dir));
        workspace.note_directory_visit(&child);
        assert_eq!(
            workspace
                .recent_dirs
                .iter()
                .filter(|path| *path == &child)
                .count(),
            1
        );
        assert!(workspace.toggle_favorite_dir(&child));
        assert!(workspace.is_favorite_dir(&child));
        let right = workspace.columns[1].id;
        let places_panel = workspace.add_places_panel(Some(right));
        let text = match &workspace.panel(places_panel).unwrap().content {
            PanelContent::Places(places) => places.buffer.text().to_string(),
            _ => panic!("expected places panel"),
        };
        assert!(text.contains(&child.display().to_string()), "{text}");
        let serialized = workspace.serialize_persistence();
        let mut restored = Workspace::new(&other);
        assert!(restored.restore_persistence(&serialized));
        assert!(restored.is_favorite_dir(&child));
        assert!(restored.recent_dirs.contains(&child));
        let restored_places = restored
            .columns
            .iter()
            .flat_map(|column| column.panels.iter())
            .find(|panel| matches!(panel.content, PanelContent::Places(_)))
            .expect("places panel restored");
        match &restored_places.content {
            PanelContent::Places(places) => {
                assert!(places.buffer.text().contains(&child.display().to_string()));
            }
            _ => unreachable!(),
        }
        assert!(workspace.replace_places_with_directory(places_panel, child.clone()));
        assert!(matches!(
            workspace.panel(places_panel).map(|panel| &panel.content),
            Some(PanelContent::Directory(dir)) if dir.path == child
        ));
        assert!(!workspace.toggle_favorite_dir(&child));
        assert!(!workspace.is_favorite_dir(&child));
        std::fs::remove_dir_all(dir).unwrap();
        std::fs::remove_dir_all(other).unwrap();
    }

    #[test]
    fn file_set_panel_persists_and_remaps_paths() {
        let dir = temp_dir("fileset-persist");
        let other = temp_dir("fileset-persist-other");
        let first = dir.join("one.txt");
        let second = other.join("two.txt");
        std::fs::write(&first, b"1").unwrap();
        std::fs::write(&second, b"2").unwrap();
        let mut workspace = Workspace::new(&dir);
        let right = workspace.columns[1].id;
        let panel_id =
            workspace.add_file_set_panel(Some(right), vec![first.clone(), second.clone()]);
        let panel = workspace.panel(panel_id).unwrap();
        assert_eq!(panel.title(), "+Files");
        assert_eq!(panel.kind_name(), "fileset");
        assert_eq!(panel.command.text(), "add remove cp mv ren close");
        let serialized = workspace.serialize_persistence();
        let mut restored = Workspace::new(&other);
        assert!(restored.restore_persistence(&serialized));
        let restored_id = restored.columns[1].panels[0].id;
        match &restored.panel(restored_id).unwrap().content {
            PanelContent::FileSet(file_set) => {
                assert_eq!(file_set.paths, vec![first.clone(), second.clone()]);
                assert!(file_set.buffer.text().contains("2 files"));
            }
            _ => panic!("expected file set panel"),
        }
        let renamed = dir.join("renamed.txt");
        workspace.remap_file_set_paths(&[(first.clone(), renamed.clone())]);
        match &workspace.panel(panel_id).unwrap().content {
            PanelContent::FileSet(file_set) => {
                assert_eq!(file_set.paths[0], renamed);
                assert_eq!(file_set.paths[1], second);
            }
            _ => panic!("expected file set panel"),
        }
        std::fs::remove_dir_all(dir).unwrap();
        std::fs::remove_dir_all(other).unwrap();
    }

    #[test]
    fn swap_panels_and_equalize_columns_support_chord_drags() {
        let dir = temp_dir("chords");
        let mut workspace = Workspace::new(&dir);
        let left_col = workspace.columns[0].id;
        let right_col = workspace.columns[1].id;
        let first = workspace.columns[0].panels[0].id;
        let second = workspace.add_repl_panel(Some(right_col));
        assert!(workspace.swap_panels(first, second));
        assert_eq!(workspace.columns[0].panels[0].id, second);
        assert_eq!(workspace.columns[1].panels[0].id, first);
        workspace.columns[0].weight = 2.0;
        workspace.columns[1].weight = 0.5;
        workspace.equalize_columns();
        assert!(
            workspace
                .columns
                .iter()
                .all(|c| (c.weight - 1.0).abs() < 1e-6)
        );
        let third = workspace.add_repl_panel(Some(left_col));
        if let Some(panel) = workspace.panel_mut(third) {
            panel.weight = 1;
        }
        if let Some(panel) = workspace.panel_mut(second) {
            panel.weight = 4;
        }
        workspace.equalize_panels(left_col);
        let weights = workspace.column_panel_weights(left_col);
        assert!(weights.len() >= 2);
        assert!(weights.iter().all(|&w| w == 1));
        assert_eq!(workspace.column(left_col).map(|c| c.id), Some(left_col));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn snapshot_restores_layout_after_preview() {
        let dir = temp_dir("snapshot");
        let mut workspace = Workspace::new(&dir);
        let right = workspace.columns[1].id;
        let repl = workspace.add_repl_panel(Some(right));
        let first = workspace.columns[0].panels[0].id;
        let snapshot = workspace.snapshot_layout();
        assert!(workspace.move_panel(first, right, 0));
        assert_eq!(workspace.panel_location(first).unwrap().0, 1);
        assert!(workspace.restore_layout(&snapshot));
        assert_eq!(workspace.panel_location(first).unwrap(), (0, 0));
        assert_eq!(workspace.panel_location(repl).unwrap(), (1, 0));
        assert_eq!(workspace.columns[0].panels.len(), 1);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn divider_drag_resizes_columns_and_panel_grip_resizes_stack() {
        let dir = temp_dir("resize");
        let mut workspace = Workspace::new(&dir);
        let left = workspace.columns[0].id;
        let right = workspace.columns[1].id;
        let second = workspace.add_repl_panel(Some(left));
        let weights = workspace.column_weights();
        let before = workspace.layout(120, 36, 0);
        let left_w = before.columns[0].rect.w;
        assert!(workspace.resize_column_divider(0, &weights, 20, 120));
        let after = workspace.layout(120, 36, 0);
        assert!(after.columns[0].rect.w > left_w);
        assert!(after.columns[0].rect.w > 0 && after.columns[1].rect.w > 0);
        let ws_weights = workspace.column_panel_weights(left);
        assert_eq!(ws_weights.len(), 2);
        let before_panel_layout = workspace.layout(120, 36, 0);
        let boundary_before = before_panel_layout.columns[0].panels[1].rect.y;
        let body_h = before_panel_layout.columns[0].body.h;
        assert!(workspace.resize_panel_boundary(left, 1, 4, body_h));
        let after_panel_layout = workspace.layout(120, 36, 0);
        assert_eq!(
            i32::from(after_panel_layout.columns[0].panels[1].rect.y) - i32::from(boundary_before),
            4
        );
        let first = workspace.columns[0].panels[0].id;
        assert_eq!(workspace.panel_location(first), Some((0, 0)));
        assert_eq!(workspace.panel_location(second), Some((0, 1)));
        assert_eq!(workspace.column(right).unwrap().panels.len(), 0);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn properties_panel_persists_paths_with_workspace() {
        let dir = temp_dir("props-persist");
        let file = dir.join("note.txt");
        std::fs::write(&file, b"hello").unwrap();
        let mut workspace = Workspace::new(&dir);
        workspace.add_properties_panel(None, vec![file.clone()]);
        let serialized = workspace.serialize_persistence();
        let mut restored = Workspace::new(&dir);
        assert!(restored.restore_persistence(&serialized));
        let panel = restored
            .columns
            .iter()
            .flat_map(|column| column.panels.iter())
            .find(|panel| matches!(panel.content, PanelContent::Properties(_)))
            .expect("restored properties panel");
        assert_eq!(panel.kind_name(), "properties");
        assert_eq!(panel.title(), "Properties (1)");
        match &panel.content {
            PanelContent::Properties(properties) => {
                assert_eq!(properties.paths, vec![file]);
                assert!(properties.buffer.text().contains("type: file"));
            }
            _ => panic!("expected properties panel"),
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn compare_panel_persists_paths_mode_and_filter_with_workspace() {
        let dir = temp_dir("compare-persist");
        let left = dir.join("left.txt");
        let right = dir.join("right.txt");
        std::fs::write(&left, b"left").unwrap();
        std::fs::write(&right, b"right").unwrap();
        let mut workspace = Workspace::new(&dir);
        workspace.add_compare_panel(None, left.clone(), right.clone());
        let panel_id = workspace
            .columns
            .iter()
            .flat_map(|column| column.panels.iter())
            .find(|panel| matches!(panel.content, PanelContent::Compare(_)))
            .map(|panel| panel.id)
            .expect("compare panel");
        assert_eq!(
            workspace.panel(panel_id).unwrap().title(),
            "Compare left.txt ↔ right.txt"
        );
        assert_eq!(
            workspace.panel(panel_id).unwrap().command.text(),
            "next prev left right sync"
        );
        if let Some(PanelContent::Compare(compare)) = workspace
            .panel_mut(panel_id)
            .map(|panel| &mut panel.content)
        {
            compare.cycle_mode();
            compare.toggle_only_differences();
        }
        let serialized = workspace.serialize_persistence();
        let mut restored = Workspace::new(&dir);
        assert!(restored.restore_persistence(&serialized));
        let panel = restored
            .columns
            .iter()
            .flat_map(|column| column.panels.iter())
            .find(|panel| matches!(panel.content, PanelContent::Compare(_)))
            .expect("restored compare panel");
        assert_eq!(panel.kind_name(), "compare");
        assert_eq!(panel.title(), "Compare left.txt ↔ right.txt");
        assert_eq!(panel.command.text(), "next prev left right sync");
        match &panel.content {
            PanelContent::Compare(compare) => {
                assert_eq!(compare.left, left);
                assert_eq!(compare.right, right);
                assert_eq!(compare.mode, crate::compare::CompareMode::Size);
                assert!(compare.only_differences);
            }
            _ => panic!("expected compare panel"),
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn operation_plan_panel_persists_review_state_with_workspace() {
        let dir = temp_dir("plan-persist");
        let dst = dir.join("dst");
        std::fs::create_dir_all(&dst).unwrap();
        let one = dir.join("one.txt");
        let two = dir.join("two.txt");
        std::fs::write(&one, b"one").unwrap();
        std::fs::write(&two, b"two").unwrap();
        std::fs::write(dst.join("two.txt"), b"old-two").unwrap();
        let plan = crate::operation_plan::FileOperationPlan::transfer(
            crate::operation_plan::OperationKind::Copy,
            vec![one, two],
            dst,
            crate::operation_plan::ConflictPolicy::Ask,
            crate::operation_plan::ConfirmationPolicy::Never,
            "2 selected item(s)".into(),
            None,
        )
        .unwrap();
        let mut workspace = Workspace::new(&dir);
        let panel_id = workspace.add_operation_plan_panel(None, plan);
        if let Some(panel) = workspace.panel_mut(panel_id)
            && let PanelContent::OperationPlan(plan_panel) = &mut panel.content
        {
            plan_panel.click_row(0, false, false);
            plan_panel.click_row(1, true, false);
            plan_panel.toggle_skip().unwrap();
            plan_panel.toggle_skip().unwrap();
            plan_panel.click_row(1, false, false);
            plan_panel.toggle_skip().unwrap();
        }
        let serialized = workspace.serialize_persistence();
        let mut restored = Workspace::new(&dir);
        assert!(restored.restore_persistence(&serialized));
        let plan_panel = restored
            .columns
            .iter()
            .flat_map(|column| column.panels.iter())
            .find(|panel| matches!(panel.content, PanelContent::OperationPlan(_)))
            .expect("restored operation plan panel");
        assert_eq!(plan_panel.kind_name(), "operation-plan");
        assert_eq!(plan_panel.title(), "Plan Copy (2)");
        match &plan_panel.content {
            PanelContent::OperationPlan(plan) => {
                assert_eq!(plan.plan.kind, crate::operation_plan::OperationKind::Copy);
                assert_eq!(plan.plan.entries.len(), 2);
                assert_eq!(plan.cursor, 1);
                assert_eq!(
                    plan.plan.entries[0].state,
                    crate::operation_plan::PlanEntryState::Pending
                );
                assert_eq!(
                    plan.plan.entries[1].state,
                    crate::operation_plan::PlanEntryState::Skip
                );
                assert!(plan.buffer.text().contains("skipped: 1"));
            }
            _ => panic!("expected operation plan panel"),
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn command_bars_resolve_explicit_context_per_level() {
        let dir = temp_dir("context");
        let mut workspace = Workspace::new(&dir);
        let left = workspace.columns[0].id;
        let dir_panel = workspace.columns[0].panels[0].id;
        let repl = workspace.add_repl_panel(Some(left));
        assert_eq!(
            workspace.context_for_target(CommandTarget::Global),
            Some(InvocationContext::Global)
        );
        let col_ctx = workspace
            .context_for_target(CommandTarget::Column(left))
            .unwrap();
        assert_eq!(col_ctx.describe(), format!("column:{}", left.0));
        let panel_ctx = workspace
            .context_for_target(CommandTarget::Panel(dir_panel))
            .unwrap();
        match panel_ctx {
            InvocationContext::Panel {
                column,
                panel,
                kind,
                path,
            } => {
                assert_eq!(column, left.0);
                assert_eq!(panel, dir_panel.0);
                assert_eq!(kind, "directory");
                assert_eq!(path, Some(dir.display().to_string()));
            }
            other => panic!("unexpected panel context: {other:?}"),
        }
        let repl_ctx = workspace
            .context_for_target(CommandTarget::Panel(repl))
            .unwrap();
        assert_eq!(
            repl_ctx,
            InvocationContext::Repl {
                column: left.0,
                panel: repl.0
            }
        );
        let hit = CommandBarHit::Panel(dir_panel);
        assert_eq!(
            Workspace::command_target_from_hit(hit),
            CommandTarget::Panel(dir_panel)
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn panel_states_toggle_collapse_maximize_and_persist() {
        let dir = temp_dir("panel-states");
        let mut workspace = Workspace::new(&dir);
        let left = workspace.columns[0].id;
        let dir_panel = workspace.columns[0].panels[0].id;
        let second = workspace.add_repl_panel(Some(left));
        assert_eq!(workspace.panel_state(dir_panel), Some(PanelState::Normal));

        // Collapsed keeps only one title row; content disappears.
        assert_eq!(
            workspace.toggle_panel_collapsed(dir_panel),
            Some(PanelState::Collapsed)
        );
        let layout = workspace.layout(120, 36, 0);
        let collapsed = layout.panel(dir_panel).expect("collapsed geometry");
        assert_eq!(collapsed.rect.h, 1);
        assert_eq!(collapsed.header.h, 1);
        assert_eq!(collapsed.content.h, 0);
        assert_eq!(
            workspace.toggle_panel_collapsed(dir_panel),
            Some(PanelState::Normal)
        );
        assert_eq!(workspace.panel_state(dir_panel), Some(PanelState::Normal));

        // A stacked panel maximizes within its column and hides siblings.
        assert_eq!(
            workspace.toggle_panel_maximized(dir_panel),
            Some(PanelState::Maximized)
        );
        assert_eq!(
            workspace.panel_maximize_scope(dir_panel),
            Some(MaximizeScope::Column)
        );
        let layout = workspace.layout(120, 36, 0);
        assert_eq!(layout.columns.len(), 2);
        assert_eq!(layout.columns[0].panels.len(), 1);
        let maxed = layout.columns[0].panels[0];
        assert_eq!(maxed.id, dir_panel);
        assert_eq!(maxed.rect, layout.columns[0].body);
        assert!(layout.panel(second).is_none());

        // Maximizing another panel restores the previous maximized one.
        assert_eq!(
            workspace.toggle_panel_maximized(second),
            Some(PanelState::Maximized)
        );
        assert_eq!(workspace.panel_state(dir_panel), Some(PanelState::Normal));
        assert_eq!(workspace.panel_state(second), Some(PanelState::Maximized));

        // Collapsing a maximized panel keeps Maximized as its restore state.
        assert_eq!(
            workspace.toggle_panel_collapsed(second),
            Some(PanelState::Collapsed)
        );
        assert_eq!(
            workspace.toggle_panel_collapsed(second),
            Some(PanelState::Maximized)
        );
        assert_eq!(workspace.panel_state(second), Some(PanelState::Maximized));
        assert_eq!(
            workspace.toggle_panel_maximized(second),
            Some(PanelState::Normal)
        );

        // A panel alone in its column maximizes over the whole workspace.
        let right = workspace.columns[1].id;
        let right_panel = workspace.add_repl_panel(Some(right));
        assert_eq!(
            workspace.toggle_panel_maximized(right_panel),
            Some(PanelState::Maximized)
        );
        assert_eq!(
            workspace.panel_maximize_scope(right_panel),
            Some(MaximizeScope::Window)
        );
        assert_eq!(workspace.visible_panel_ids(), vec![right_panel]);
        let layout = workspace.layout(120, 36, 0);
        assert_eq!(layout.columns.len(), 1);
        assert!(layout.dividers.is_empty());
        assert_eq!(layout.columns[0].panels.len(), 1);
        assert_eq!(layout.columns[0].panels[0].id, right_panel);
        assert_eq!(layout.columns[0].panels[0].rect, layout.workspace);

        // Adding a panel lifts the window overlay so the new panel is visible.
        let third = workspace.add_repl_panel(Some(left));
        assert_eq!(workspace.panel_state(right_panel), Some(PanelState::Normal));
        assert_eq!(workspace.focus_panel, Some(third));
        assert!(workspace.visible_panel_ids().contains(&third));

        // Persist Collapsed and Maximized(Window) panel states.
        workspace.set_panel_normal(third);
        workspace.set_panel_normal(right_panel);
        workspace.toggle_panel_collapsed(dir_panel);
        workspace.toggle_panel_maximized(right_panel);
        let serialized = workspace.serialize_persistence();
        let mut restored = Workspace::new(&dir);
        assert!(restored.restore_persistence(&serialized));
        assert_eq!(restored.panel_state(dir_panel), Some(PanelState::Collapsed));
        let restored_right = restored.columns[1].panels[0].id;
        assert_eq!(
            restored.panel_state(restored_right),
            Some(PanelState::Maximized)
        );
        assert_eq!(
            restored.panel_maximize_scope(restored_right),
            Some(MaximizeScope::Window)
        );
        assert_eq!(restored.focus_panel, Some(restored_right));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
