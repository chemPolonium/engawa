//! Panel-specific state: directory listing, text editor, Scheme REPL and
//! background task view. Each panel exposes its state through one or more
//! [`LogicalBuffer`]s.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::{Arc, Mutex};

use canvat::{RepaintHandle, Style, Theme, ThemePalette, text_width};

use crate::buffer::{
    BufferHotspot, BufferSpan, Decoration, HotspotAction, LogicalBuffer, TaskHotspot,
};
use crate::commands::{COMMAND_CATALOG, CommandContext, InvocationContext};
use crate::compare::{CompareEntry, CompareMode, CompareResult, CompareStatus, spawn_compare};
use crate::fs_ops::{self, DirEntry, SearchHit, SearchOptions, format_size};
use crate::operation_plan::{FileOperationPlan, OperationKind, PlanEntry, PlanEntryState};
use crate::tasks::{TaskKind, TaskRecord, TaskStatus, TaskUnit};

fn palette() -> Theme {
    Theme::orange()
}

fn format_unix_time(secs: u64) -> String {
    if secs == 0 {
        return "-".into();
    }
    // Civil date from Unix epoch days (Howard Hinnant's algorithm).
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    let hh = rem / 3600;
    let mm = (rem % 3600) / 60;
    format!("{year:04}-{m:02}-{d:02} {hh:02}:{mm:02}")
}

// Focused panel-family modules; public names are re-exported here so the
// crate sees the same `crate::panels::*` API as before.
mod compare;
mod directory;
mod editor;
mod fileset;
mod help;
mod operation_plan;
mod output;
mod places;
mod preview;
mod properties;
mod repl;
mod search;
mod tasks;

pub use self::compare::ComparePanel;
pub use self::directory::{
    DirectoryEdit, DirectoryPanel, DirectoryView, PathSegment, SortKey, path_segments,
};
pub use self::editor::EditorPanel;
pub use self::fileset::{
    FileSetPanel, apply_batch_rename, build_batch_rename_pairs, build_exact_rename_plan,
    normalize_file_set_path,
};
pub use self::help::{HelpItem, HelpPanel};
pub use self::operation_plan::OperationPlanPanel;
pub use self::output::OutputPanel;
pub use self::places::{PlacesPanel, system_roots};
pub use self::preview::{PreviewMode, PreviewPanel};
pub use self::properties::PropertiesPanel;
pub use self::repl::ReplPanel;
pub use self::search::{SearchMode, SearchPanel, SearchView};
pub use self::tasks::TasksPanel;

#[cfg(test)]
mod tests;
