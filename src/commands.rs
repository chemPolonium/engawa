//! Command-bar parsing and invocation context.
//!
//! First phase command bars contain whitespace-separated Scheme procedure
//! names only. Names are kept verbatim in the editable buffer; analysis marks
//! tokens that are defined/callable or unknown so the renderer can style them
//! without rewriting the user's text.

use std::collections::BTreeSet;

/// Which level of the workspace a command bar belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommandLevel {
    Global,
    Column,
    Panel,
}

/// Contexts used by the command metadata and the shared Help panel.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CommandContext {
    Global,
    Column,
    Directory,
    Editor,
    Repl,
    Tasks,
    Search,
    FileSet,
    Output,
    Preview,
    Properties,
    Compare,
    OperationPlan,
    Terminal,
    Help,
}

impl CommandContext {
    pub fn label(self) -> &'static str {
        match self {
            CommandContext::Global => "Global",
            CommandContext::Column => "Column",
            CommandContext::Directory => "Directory",
            CommandContext::Editor => "Editor",
            CommandContext::Repl => "REPL",
            CommandContext::Tasks => "Tasks",
            CommandContext::Search => "Search",
            CommandContext::FileSet => "File Set",
            CommandContext::Output => "Output",
            CommandContext::Preview => "Preview",
            CommandContext::Properties => "Properties",
            CommandContext::Compare => "Compare",
            CommandContext::OperationPlan => "Operation Plan",
            CommandContext::Terminal => "Terminal",
            CommandContext::Help => "Help",
        }
    }

    pub fn from_panel_kind(kind: &str) -> Self {
        match kind {
            "global" => CommandContext::Global,
            "column" => CommandContext::Column,
            "directory" => CommandContext::Directory,
            "editor" => CommandContext::Editor,
            "repl" => CommandContext::Repl,
            "tasks" => CommandContext::Tasks,
            "search" => CommandContext::Search,
            "fileset" => CommandContext::FileSet,
            "output" => CommandContext::Output,
            "preview" => CommandContext::Preview,
            "properties" => CommandContext::Properties,
            "compare" => CommandContext::Compare,
            "operation-plan" => CommandContext::OperationPlan,
            "terminal" => CommandContext::Terminal,
            "help" => CommandContext::Help,
            _ => CommandContext::Output,
        }
    }
}

/// Optional metadata for a built-in command. It drives the Help panel and can
/// later annotate completion/unavailable-command states without forcing user
/// defined Scheme procedures to register anything.
#[derive(Clone, Copy, Debug)]
pub struct CommandMeta {
    pub name: &'static str,
    pub summary: &'static str,
    pub contexts: &'static [CommandContext],
    pub needs_selection: bool,
    pub destructive: bool,
    pub asynchronous: bool,
}

impl CommandMeta {
    pub fn applies_to(&self, context: CommandContext) -> bool {
        self.contexts.contains(&context)
    }
}

const COLUMN: &[CommandContext] = &[CommandContext::Column];
const DIRECTORY: &[CommandContext] = &[CommandContext::Directory];
const TASKS: &[CommandContext] = &[CommandContext::Tasks];
const OPERATION_PLAN: &[CommandContext] = &[CommandContext::OperationPlan];
const FILESET: &[CommandContext] = &[CommandContext::FileSet];
const FILESET_OR_COMPARE: &[CommandContext] = &[CommandContext::FileSet, CommandContext::Compare];
const COMPARE: &[CommandContext] = &[CommandContext::Compare];
const PANEL_KINDS: &[CommandContext] = &[
    CommandContext::Directory,
    CommandContext::Editor,
    CommandContext::Repl,
    CommandContext::Tasks,
    CommandContext::Search,
    CommandContext::FileSet,
    CommandContext::Output,
    CommandContext::Preview,
    CommandContext::Properties,
    CommandContext::Compare,
    CommandContext::OperationPlan,
    CommandContext::Terminal,
    CommandContext::Help,
];
const ANY_PANEL: &[CommandContext] = &[
    CommandContext::Column,
    CommandContext::Directory,
    CommandContext::Editor,
    CommandContext::Repl,
    CommandContext::Tasks,
    CommandContext::Search,
    CommandContext::FileSet,
    CommandContext::Output,
    CommandContext::Preview,
    CommandContext::Properties,
    CommandContext::Compare,
    CommandContext::OperationPlan,
    CommandContext::Terminal,
    CommandContext::Help,
];
const ALL: &[CommandContext] = &[
    CommandContext::Global,
    CommandContext::Column,
    CommandContext::Directory,
    CommandContext::Editor,
    CommandContext::Repl,
    CommandContext::Tasks,
    CommandContext::Search,
    CommandContext::FileSet,
    CommandContext::Output,
    CommandContext::Preview,
    CommandContext::Properties,
    CommandContext::Compare,
    CommandContext::OperationPlan,
    CommandContext::Terminal,
    CommandContext::Help,
];
const DIR_SEARCH_SET: &[CommandContext] = &[
    CommandContext::Directory,
    CommandContext::Search,
    CommandContext::FileSet,
];
const SELECTION: &[CommandContext] = &[
    CommandContext::Directory,
    CommandContext::FileSet,
    CommandContext::Search,
    CommandContext::Global,
];
const COLUMN_OR_GLOBAL: &[CommandContext] = &[CommandContext::Column, CommandContext::Global];

/// Built-in contextual commands displayed by the shared Help panel. Low-level
/// Scheme APIs remain available through fuzzy completion and are intentionally
/// omitted here.
pub const COMMAND_CATALOG: &[CommandMeta] = &[
    CommandMeta {
        name: "col",
        summary: "Create a new column",
        contexts: COLUMN_OR_GLOBAL,
        needs_selection: false,
        destructive: false,
        asynchronous: false,
    },
    CommandMeta {
        name: "tasks",
        summary: "Open the global task panel",
        contexts: &[CommandContext::Global, CommandContext::Column],
        needs_selection: false,
        destructive: false,
        asynchronous: false,
    },
    CommandMeta {
        name: "help",
        summary: "List commands for the current context",
        contexts: ALL,
        needs_selection: false,
        destructive: false,
        asynchronous: false,
    },
    CommandMeta {
        name: "more",
        summary: "Open the quick command selector",
        contexts: ALL,
        needs_selection: false,
        destructive: false,
        asynchronous: false,
    },
    CommandMeta {
        name: "locate",
        summary: "Quickly locate and open a file or directory",
        contexts: ALL,
        needs_selection: false,
        destructive: false,
        asynchronous: true,
    },
    CommandMeta {
        name: "props",
        summary: "Open metadata Properties for selected/cursor items (or refresh)",
        contexts: ALL,
        needs_selection: false,
        destructive: false,
        asynchronous: false,
    },
    CommandMeta {
        name: "preview",
        summary: "Open or focus the persistent Preview panel",
        contexts: ALL,
        needs_selection: false,
        destructive: false,
        asynchronous: false,
    },
    CommandMeta {
        name: "pin",
        summary: "Pin the Preview panel to its current file or resume following",
        contexts: &[CommandContext::Preview],
        needs_selection: false,
        destructive: false,
        asynchronous: false,
    },
    CommandMeta {
        name: "follow",
        summary: "Make the Preview panel follow the cursor",
        contexts: ALL,
        needs_selection: false,
        destructive: false,
        asynchronous: false,
    },
    CommandMeta {
        name: "log",
        summary: "Open the session operation log",
        contexts: ALL,
        needs_selection: false,
        destructive: false,
        asynchronous: false,
    },
    CommandMeta {
        name: "undo",
        summary: "Safely undo the latest reversible rename",
        contexts: ALL,
        needs_selection: false,
        destructive: false,
        asynchronous: false,
    },
    CommandMeta {
        name: "dir",
        summary: "Open a directory panel",
        contexts: COLUMN_OR_GLOBAL,
        needs_selection: false,
        destructive: false,
        asynchronous: false,
    },
    CommandMeta {
        name: "edit",
        summary: "Open an untitled text buffer",
        contexts: COLUMN_OR_GLOBAL,
        needs_selection: false,
        destructive: false,
        asynchronous: false,
    },
    CommandMeta {
        name: "term",
        summary: "Open a terminal panel",
        contexts: COLUMN_OR_GLOBAL,
        needs_selection: false,
        destructive: false,
        asynchronous: true,
    },
    CommandMeta {
        name: "repl",
        summary: "Open a Scheme REPL panel",
        contexts: COLUMN_OR_GLOBAL,
        needs_selection: false,
        destructive: false,
        asynchronous: false,
    },
    CommandMeta {
        name: "close",
        summary: "Close this panel or column",
        contexts: ANY_PANEL,
        needs_selection: false,
        destructive: false,
        asynchronous: false,
    },
    CommandMeta {
        name: "view",
        summary: "Toggle Directory compact/detailed or Search Files/Matches view",
        contexts: &[CommandContext::Directory, CommandContext::Search],
        needs_selection: false,
        destructive: false,
        asynchronous: false,
    },
    CommandMeta {
        name: "case",
        summary: "Toggle case-sensitive search and rerun the active search",
        contexts: &[CommandContext::Search],
        needs_selection: false,
        destructive: false,
        asynchronous: false,
    },
    CommandMeta {
        name: "regex",
        summary: "Toggle regex vs literal search and rerun the active search",
        contexts: &[CommandContext::Search],
        needs_selection: false,
        destructive: false,
        asynchronous: false,
    },
    CommandMeta {
        name: "find",
        summary: "Find in this directory, search panel, or editor",
        contexts: &[
            CommandContext::Directory,
            CommandContext::Search,
            CommandContext::Editor,
        ],
        needs_selection: false,
        destructive: false,
        asynchronous: false,
    },
    CommandMeta {
        name: "grep",
        summary: "Search file contents with ripgrep",
        contexts: &[
            CommandContext::Directory,
            CommandContext::Search,
            CommandContext::Global,
        ],
        needs_selection: false,
        destructive: false,
        asynchronous: true,
    },
    CommandMeta {
        name: "mkdir",
        summary: "Create a directory",
        contexts: DIRECTORY,
        needs_selection: false,
        destructive: false,
        asynchronous: false,
    },
    CommandMeta {
        name: "cp",
        summary: "Copy selected or cursor item(s) to a destination",
        contexts: DIR_SEARCH_SET,
        needs_selection: true,
        destructive: false,
        asynchronous: true,
    },
    CommandMeta {
        name: "mv",
        summary: "Move selected or cursor item(s) after confirmation",
        contexts: DIR_SEARCH_SET,
        needs_selection: true,
        destructive: false,
        asynchronous: true,
    },
    CommandMeta {
        name: "ren",
        summary: "Rename one item, or batch-rename multiple selected items",
        contexts: DIR_SEARCH_SET,
        needs_selection: true,
        destructive: false,
        asynchronous: false,
    },
    CommandMeta {
        name: "rm",
        summary: "Delete selected/cursor items to Recycle Bin after confirmation",
        contexts: DIR_SEARCH_SET,
        needs_selection: true,
        destructive: true,
        asynchronous: true,
    },
    CommandMeta {
        name: "bren",
        summary: "Batch rename selected/cursor item(s) with a template and preview",
        contexts: DIR_SEARCH_SET,
        needs_selection: true,
        destructive: false,
        asynchronous: false,
    },
    CommandMeta {
        name: "wdir",
        summary: "Edit the directory listing as a rename buffer",
        contexts: DIRECTORY,
        needs_selection: false,
        destructive: false,
        asynchronous: false,
    },
    CommandMeta {
        name: "open",
        summary: "Open selected or cursor item(s)",
        contexts: DIR_SEARCH_SET,
        needs_selection: true,
        destructive: false,
        asynchronous: false,
    },
    CommandMeta {
        name: "ls",
        summary: "Refresh this directory listing",
        contexts: DIRECTORY,
        needs_selection: false,
        destructive: false,
        asynchronous: true,
    },
    CommandMeta {
        name: "touch",
        summary: "Create an empty file and open an editor",
        contexts: DIRECTORY,
        needs_selection: false,
        destructive: false,
        asynchronous: false,
    },
    CommandMeta {
        name: "paste",
        summary: "Paste the internal file clipboard here",
        contexts: DIRECTORY,
        needs_selection: false,
        destructive: false,
        asynchronous: true,
    },
    CommandMeta {
        name: "hash",
        summary: "Hash selected or cursor item(s) in the background",
        contexts: DIR_SEARCH_SET,
        needs_selection: true,
        destructive: false,
        asynchronous: true,
    },
    CommandMeta {
        name: "cmp",
        summary: "Open a Compare panel for exactly two selected items",
        contexts: DIR_SEARCH_SET,
        needs_selection: true,
        destructive: false,
        asynchronous: true,
    },
    CommandMeta {
        name: "hidden",
        summary: "Toggle hidden dotfiles",
        contexts: DIRECTORY,
        needs_selection: false,
        destructive: false,
        asynchronous: true,
    },
    CommandMeta {
        name: "sort",
        summary: "Cycle sort order (name / natural / extension / size / time)",
        contexts: DIRECTORY,
        needs_selection: false,
        destructive: false,
        asynchronous: true,
    },
    CommandMeta {
        name: "dirfirst",
        summary: "Toggle directories-first sorting",
        contexts: DIRECTORY,
        needs_selection: false,
        destructive: false,
        asynchronous: true,
    },
    CommandMeta {
        name: "places",
        summary: "Open favorite, drive and recent-directory places",
        contexts: ALL,
        needs_selection: false,
        destructive: false,
        asynchronous: false,
    },
    CommandMeta {
        name: "fav",
        summary: "Toggle the current directory as a favorite",
        contexts: &[CommandContext::Directory, CommandContext::Global],
        needs_selection: false,
        destructive: false,
        asynchronous: false,
    },
    CommandMeta {
        name: "sysopen",
        summary: "Open selected/cursor item(s) with the OS-associated application",
        contexts: DIR_SEARCH_SET,
        needs_selection: true,
        destructive: false,
        asynchronous: false,
    },
    CommandMeta {
        name: "reveal",
        summary: "Reveal the single selected/cursor item in the file manager",
        contexts: DIR_SEARCH_SET,
        needs_selection: true,
        destructive: false,
        asynchronous: false,
    },
    CommandMeta {
        name: "copypath",
        summary: "Copy selected/cursor path(s) to the system clipboard",
        contexts: DIR_SEARCH_SET,
        needs_selection: true,
        destructive: false,
        asynchronous: false,
    },
    CommandMeta {
        name: "run",
        summary: "Run a shell command in the background",
        contexts: &[
            CommandContext::Directory,
            CommandContext::Column,
            CommandContext::Global,
        ],
        needs_selection: false,
        destructive: false,
        asynchronous: true,
    },
    CommandMeta {
        name: "colleft",
        summary: "Move this column left",
        contexts: COLUMN,
        needs_selection: false,
        destructive: false,
        asynchronous: false,
    },
    CommandMeta {
        name: "colright",
        summary: "Move this column right",
        contexts: COLUMN,
        needs_selection: false,
        destructive: false,
        asynchronous: false,
    },
    CommandMeta {
        name: "fset",
        summary: "Create a File Set from selected or cursor item(s)",
        contexts: DIR_SEARCH_SET,
        needs_selection: false,
        destructive: false,
        asynchronous: false,
    },
    CommandMeta {
        name: "add",
        summary: "Add paths or a .fset file to this File Set",
        contexts: FILESET,
        needs_selection: false,
        destructive: false,
        asynchronous: false,
    },
    CommandMeta {
        name: "remove",
        summary: "Remove the selected entry from this File Set only",
        contexts: FILESET,
        needs_selection: true,
        destructive: false,
        asynchronous: false,
    },
    CommandMeta {
        name: "export",
        summary: "Export a File Set to .fset, or Compare differences to a new File Set",
        contexts: FILESET_OR_COMPARE,
        needs_selection: false,
        destructive: false,
        asynchronous: false,
    },
    CommandMeta {
        name: "save",
        summary: "Save editor, commit WDired, or export File Set",
        contexts: &[
            CommandContext::Editor,
            CommandContext::Directory,
            CommandContext::FileSet,
        ],
        needs_selection: false,
        destructive: false,
        asynchronous: false,
    },
    CommandMeta {
        name: "filter",
        summary: "Filter directory entries, search results, or help",
        contexts: &[
            CommandContext::Directory,
            CommandContext::Search,
            CommandContext::Help,
        ],
        needs_selection: false,
        destructive: false,
        asynchronous: false,
    },
    CommandMeta {
        name: "clear",
        summary: "Clear filter, output, tasks, search results, or entire File Set",
        contexts: ALL,
        needs_selection: false,
        destructive: false,
        asynchronous: false,
    },
    CommandMeta {
        name: "all",
        summary: "Select all entries in this directory, file set, or search",
        contexts: SELECTION,
        needs_selection: false,
        destructive: false,
        asynchronous: false,
    },
    CommandMeta {
        name: "invert",
        summary: "Invert the current selection",
        contexts: SELECTION,
        needs_selection: false,
        destructive: false,
        asynchronous: false,
    },
    CommandMeta {
        name: "select",
        summary: "Select files matching a wildcard pattern",
        contexts: SELECTION,
        needs_selection: false,
        destructive: false,
        asynchronous: false,
    },
    CommandMeta {
        name: "select-regex",
        summary: "Select files matching a regular expression",
        contexts: SELECTION,
        needs_selection: false,
        destructive: false,
        asynchronous: false,
    },
    CommandMeta {
        name: "collect",
        summary: "Collect selected or cursor item(s) into a File Set",
        contexts: SELECTION,
        needs_selection: false,
        destructive: false,
        asynchronous: false,
    },
    CommandMeta {
        name: "union",
        summary: "Union this File Set with another File Set or .fset paths",
        contexts: FILESET,
        needs_selection: false,
        destructive: false,
        asynchronous: false,
    },
    CommandMeta {
        name: "intersect",
        summary: "Keep only paths shared with another File Set",
        contexts: FILESET,
        needs_selection: false,
        destructive: true,
        asynchronous: false,
    },
    CommandMeta {
        name: "exclude",
        summary: "Remove another File Set's paths from this File Set",
        contexts: FILESET,
        needs_selection: false,
        destructive: true,
        asynchronous: false,
    },
    CommandMeta {
        name: "stop",
        summary: "Interrupt a running Scheme evaluation",
        contexts: &[CommandContext::Repl, CommandContext::Global],
        needs_selection: false,
        destructive: false,
        asynchronous: true,
    },
    CommandMeta {
        name: "pause",
        summary: "Pause or resume the selected task",
        contexts: TASKS,
        needs_selection: true,
        destructive: false,
        asynchronous: true,
    },
    CommandMeta {
        name: "apply",
        summary: "Apply the reviewed Operation Plan",
        contexts: OPERATION_PLAN,
        needs_selection: false,
        destructive: false,
        asynchronous: true,
    },
    CommandMeta {
        name: "skip",
        summary: "Toggle skipping the cursor entry in the Operation Plan",
        contexts: OPERATION_PLAN,
        needs_selection: false,
        destructive: false,
        asynchronous: false,
    },
    CommandMeta {
        name: "overwrite",
        summary: "Mark or clear overwrite for a conflicting Operation Plan target",
        contexts: OPERATION_PLAN,
        needs_selection: false,
        destructive: true,
        asynchronous: false,
    },
    CommandMeta {
        name: "rename",
        summary: "Edit the target path of the cursor Operation Plan entry",
        contexts: OPERATION_PLAN,
        needs_selection: false,
        destructive: false,
        asynchronous: false,
    },
    CommandMeta {
        name: "cancel",
        summary: "Cancel the selected task or discard the Operation Plan",
        contexts: &[CommandContext::Tasks, CommandContext::OperationPlan],
        needs_selection: true,
        destructive: true,
        asynchronous: true,
    },
    CommandMeta {
        name: "collapse",
        summary: "Toggle Collapsed (title bar only) for the focused panel",
        contexts: PANEL_KINDS,
        needs_selection: false,
        destructive: false,
        asynchronous: false,
    },
    CommandMeta {
        name: "maximize",
        summary: "Toggle Maximized (column, or whole window when alone) for the focused panel",
        contexts: PANEL_KINDS,
        needs_selection: false,
        destructive: false,
        asynchronous: false,
    },
    CommandMeta {
        name: "next",
        summary: "Jump the Compare cursor to the next difference",
        contexts: COMPARE,
        needs_selection: false,
        destructive: false,
        asynchronous: false,
    },
    CommandMeta {
        name: "prev",
        summary: "Jump the Compare cursor to the previous difference",
        contexts: COMPARE,
        needs_selection: false,
        destructive: false,
        asynchronous: false,
    },
    CommandMeta {
        name: "mode",
        summary: "Cycle Compare mode (content / size / time)",
        contexts: COMPARE,
        needs_selection: false,
        destructive: false,
        asynchronous: true,
    },
    CommandMeta {
        name: "diff",
        summary: "Toggle showing differences only in the Compare panel",
        contexts: COMPARE,
        needs_selection: false,
        destructive: false,
        asynchronous: false,
    },
    CommandMeta {
        name: "left",
        summary: "Sync the cursor Compare entry to the left side",
        contexts: COMPARE,
        needs_selection: false,
        destructive: true,
        asynchronous: true,
    },
    CommandMeta {
        name: "right",
        summary: "Sync the cursor Compare entry to the right side",
        contexts: COMPARE,
        needs_selection: false,
        destructive: true,
        asynchronous: true,
    },
    CommandMeta {
        name: "sync",
        summary: "Sync the cursor Compare entry to whichever side is missing it",
        contexts: COMPARE,
        needs_selection: false,
        destructive: false,
        asynchronous: true,
    },
];

/// Explicit execution context passed to every command invocation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InvocationContext {
    Global,
    Column {
        column: u64,
    },
    Panel {
        column: u64,
        panel: u64,
        kind: String,
        path: Option<String>,
    },
    Repl {
        column: u64,
        panel: u64,
    },
}

impl InvocationContext {
    pub fn level(&self) -> CommandLevel {
        match self {
            InvocationContext::Global => CommandLevel::Global,
            InvocationContext::Column { .. } => CommandLevel::Column,
            InvocationContext::Panel { .. } | InvocationContext::Repl { .. } => CommandLevel::Panel,
        }
    }

    pub fn column(&self) -> Option<u64> {
        match self {
            InvocationContext::Global => None,
            InvocationContext::Column { column }
            | InvocationContext::Panel { column, .. }
            | InvocationContext::Repl { column, .. } => Some(*column),
        }
    }

    pub fn panel(&self) -> Option<u64> {
        match self {
            InvocationContext::Panel { panel, .. } | InvocationContext::Repl { panel, .. } => {
                Some(*panel)
            }
            _ => None,
        }
    }

    pub fn kind(&self) -> Option<&str> {
        match self {
            InvocationContext::Panel { kind, .. } => Some(kind),
            InvocationContext::Repl { .. } => Some("repl"),
            _ => None,
        }
    }

    pub fn path(&self) -> Option<&str> {
        match self {
            InvocationContext::Panel { path, .. } => path.as_deref(),
            _ => None,
        }
    }

    pub fn command_context(&self) -> CommandContext {
        match self {
            InvocationContext::Global => CommandContext::Global,
            InvocationContext::Column { .. } => CommandContext::Column,
            InvocationContext::Repl { .. } => CommandContext::Repl,
            InvocationContext::Panel { kind, .. } => CommandContext::from_panel_kind(kind),
        }
    }

    /// Stable textual representation exposed to Scheme through `(context)`.
    pub fn describe(&self) -> String {
        match self {
            InvocationContext::Global => "global".to_string(),
            InvocationContext::Column { column } => format!("column:{column}"),
            InvocationContext::Panel {
                column,
                panel,
                kind,
                path,
            } => {
                let path = path.clone().unwrap_or_default();
                format!("panel:{column}:{panel}:{kind}:{path}")
            }
            InvocationContext::Repl { column, panel } => {
                format!("panel:{column}:{panel}:repl:")
            }
        }
    }
}

/// One whitespace-delimited command name with character offsets.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandToken {
    pub name: String,
    /// Character offset of the first character.
    pub start: usize,
    /// Character offset one past the last character.
    pub end: usize,
    /// Whether the token is a syntactically valid procedure name.
    pub valid: bool,
    /// Whether the name currently resolves to a defined procedure.
    pub defined: bool,
}

impl CommandToken {
    pub fn executable(&self) -> bool {
        self.valid && self.defined
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CommandBarAnalysis {
    pub tokens: Vec<CommandToken>,
    /// Character offsets of layout-only `|` separators.
    pub separators: Vec<usize>,
}

impl CommandBarAnalysis {
    pub fn token_at_char(&self, char_index: usize) -> Option<&CommandToken> {
        self.tokens
            .iter()
            .find(|t| char_index >= t.start && char_index < t.end)
    }

    pub fn token_by_name<'a>(&'a self, name: &str) -> Option<&'a CommandToken> {
        self.tokens.iter().find(|t| t.name == name)
    }
}

/// Scheme identifiers may contain letters, digits and common symbol chars.
pub fn is_command_name(name: &str) -> bool {
    if name.is_empty() {
        return false;
    }
    let mut chars = name.chars();
    let first = chars.next().unwrap();
    if first.is_ascii_digit() {
        return false;
    }
    name.chars().all(|c| {
        c.is_alphanumeric()
            || matches!(
                c,
                '!' | '$'
                    | '%'
                    | '&'
                    | '*'
                    | '+'
                    | '-'
                    | '.'
                    | '/'
                    | ':'
                    | '<'
                    | '='
                    | '>'
                    | '?'
                    | '@'
                    | '^'
                    | '_'
                    | '~'
            )
    })
}

/// Parse whitespace-separated names from command-bar text.
pub fn parse_command_tokens(text: &str, defined: &BTreeSet<String>) -> Vec<CommandToken> {
    let mut tokens = Vec::new();
    let mut start: Option<usize> = None;
    let mut buf = String::new();
    let mut count = 0usize;
    for ch in text.chars() {
        if ch.is_whitespace() || ch == '|' {
            if let Some(s) = start.take() {
                let valid = is_command_name(&buf);
                tokens.push(CommandToken {
                    defined: valid && defined.contains(&buf),
                    name: std::mem::take(&mut buf),
                    start: s,
                    end: count,
                    valid,
                });
            }
        } else {
            if start.is_none() {
                start = Some(count);
            }
            buf.push(ch);
        }
        count += 1;
    }
    if let Some(s) = start {
        let valid = is_command_name(&buf);
        tokens.push(CommandToken {
            defined: valid && defined.contains(&buf),
            name: buf,
            start: s,
            end: count,
            valid,
        });
    }
    tokens
}

pub fn analyze_command_bar(text: &str, defined: &BTreeSet<String>) -> CommandBarAnalysis {
    CommandBarAnalysis {
        tokens: parse_command_tokens(text, defined),
        separators: text
            .chars()
            .enumerate()
            .filter(|(_, ch)| *ch == '|')
            .map(|(index, _)| index)
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(items: &[&str]) -> BTreeSet<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn parses_whitespace_separated_names_with_offsets() {
        let defined = names(&["copy", "refresh"]);
        let bar = "  copy   refresh\tunknown  ";
        let tokens = parse_command_tokens(bar, &defined);
        assert_eq!(tokens.len(), 3);
        assert_eq!(tokens[0].name, "copy");
        assert_eq!((tokens[0].start, tokens[0].end), (2, 6));
        assert!(tokens[0].executable());
        assert_eq!(tokens[1].name, "refresh");
        assert_eq!((tokens[1].start, tokens[1].end), (9, 16));
        assert!(tokens[1].executable());
        assert_eq!(tokens[2].name, "unknown");
        assert!(tokens[2].valid);
        assert!(!tokens[2].defined);
        assert!(!tokens[2].executable());
        let slice: String = bar
            .chars()
            .skip(tokens[1].start)
            .take(tokens[1].end - tokens[1].start)
            .collect();
        assert_eq!(slice, "refresh");
    }

    #[test]
    fn marks_invalid_expression_tokens_as_not_executable() {
        let defined = names(&["copy", "(copy)"]);
        let tokens = parse_command_tokens("copy (copy)", &defined);
        assert!(tokens[0].executable());
        assert!(!tokens[1].valid);
        assert!(!tokens[1].executable());
        // Text is preserved verbatim.
        assert!(tokens.iter().any(|t| t.name == "(copy)"));
    }

    #[test]
    fn vertical_bar_is_a_layout_separator_not_a_command() {
        let defined = names(&["copy", "refresh", "rm"]);
        let bar = "copy | rm|refresh";
        let tokens = parse_command_tokens(bar, &defined);
        assert_eq!(
            tokens.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(),
            vec!["copy", "rm", "refresh"]
        );
        assert!(tokens.iter().all(CommandToken::executable));
        let analysis = analyze_command_bar(bar, &defined);
        assert_eq!(analysis.separators, vec![5, 9]);
        assert!(analysis.token_at_char(5).is_none());
        assert!(analysis.token_at_char(9).is_none());
        assert_eq!(analysis.token_at_char(8).unwrap().name, "rm");
    }

    #[test]
    fn token_hit_testing_uses_character_ranges() {
        let defined = names(&["copy"]);
        let analysis = analyze_command_bar("复制 copy", &defined);
        assert_eq!(analysis.tokens.len(), 2);
        assert_eq!(analysis.token_at_char(0).unwrap().name, "复制");
        assert_eq!(analysis.token_at_char(3).unwrap().name, "copy");
        assert!(analysis.token_at_char(2).is_none());
    }

    #[test]
    fn command_metadata_is_unique_and_contextual() {
        let mut names = BTreeSet::new();
        for meta in COMMAND_CATALOG {
            assert!(names.insert(meta.name), "duplicate metadata: {}", meta.name);
            assert!(is_command_name(meta.name));
            assert!(!meta.summary.is_empty());
            assert!(!meta.contexts.is_empty());
        }
        let bren = COMMAND_CATALOG
            .iter()
            .find(|meta| meta.name == "bren")
            .unwrap();
        assert!(bren.applies_to(CommandContext::Directory));
        assert!(bren.applies_to(CommandContext::FileSet));
        assert!(bren.applies_to(CommandContext::Search));
        let wdir = COMMAND_CATALOG
            .iter()
            .find(|meta| meta.name == "wdir")
            .unwrap();
        assert!(wdir.applies_to(CommandContext::Directory));
        assert!(!wdir.applies_to(CommandContext::Search));
        let pause = COMMAND_CATALOG
            .iter()
            .find(|meta| meta.name == "pause")
            .unwrap();
        assert!(pause.applies_to(CommandContext::Tasks));
        assert!(pause.needs_selection);
        let remove = COMMAND_CATALOG
            .iter()
            .find(|meta| meta.name == "remove")
            .unwrap();
        assert!(remove.applies_to(CommandContext::FileSet));
        assert!(!remove.destructive);
    }

    #[test]
    fn context_description_is_explicit_per_level() {
        assert_eq!(InvocationContext::Global.describe(), "global");
        let column = InvocationContext::Column { column: 7 };
        assert_eq!(column.describe(), "column:7");
        assert_eq!(column.level(), CommandLevel::Column);
        let panel = InvocationContext::Panel {
            column: 1,
            panel: 9,
            kind: "directory".into(),
            path: Some("C:/work".into()),
        };
        assert_eq!(panel.describe(), "panel:1:9:directory:C:/work");
        assert_eq!(panel.level(), CommandLevel::Panel);
        assert_eq!(panel.column(), Some(1));
        assert_eq!(panel.panel(), Some(9));
    }
}
