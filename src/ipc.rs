//! Stable request/response boundary reserved for future IPC and plugin hosts.
//!
//! A transport (named pipe, local socket, test harness, ...) can translate its
//! messages into [`IpcRequest`] values and feed them to
//! `EngawaApp::handle_ipc_request`, or poll `EngawaApp::drain_ipc_events`.

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PanelInfo {
    pub id: u64,
    pub kind: String,
    pub title: String,
    pub path: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IpcRequest {
    /// List all open panels and their basic metadata.
    ListPanels,
    /// Create a panel. Supported kinds: directory, editor, repl, tasks,
    /// search, output. `path` is the directory/file/root path; `title` is used
    /// for output panels.
    CreatePanel {
        column: Option<u64>,
        kind: String,
        path: Option<String>,
        title: Option<String>,
    },
    ClosePanel {
        panel: u64,
    },
    ReadBuffer {
        panel: u64,
    },
    WriteBuffer {
        panel: u64,
        text: String,
    },
    /// Register an interactive character range; clicking it invokes a Scheme
    /// command with the panel's explicit context and records an IPC event.
    AddRegion {
        panel: u64,
        start: usize,
        end: usize,
        command: String,
    },
    InvokeCommand {
        panel: Option<u64>,
        name: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IpcValue {
    Void,
    Text(String),
    PanelIds(Vec<u64>),
    Panels(Vec<PanelInfo>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IpcResponse {
    Ok(IpcValue),
    Err(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IpcEvent {
    RegionActivated { panel: u64, command: String },
}
