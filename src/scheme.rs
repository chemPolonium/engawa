//! Shared Scheme runtime hosted on a dedicated worker thread.
//!
//! All panels share one Steel (`steel-core`) Scheme engine. Scheme evaluation
//! never runs on the UI thread: the worker sends `SchemeEvent`s and host
//! requests over channels, and the UI replies to host requests while it keeps
//! processing input. Builtin procedures exposed to Scheme use the same host
//! request bridge as the command bars, so user-defined commands and builtins
//! share one public API.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use canvat::RepaintHandle;
use steel::rvals::SteelVal;
use steel::steel_vm::ThreadStateController;
use steel::steel_vm::engine::Engine;
use steel::steel_vm::register_fn::RegisterFn;

use crate::commands::InvocationContext;
use crate::terminal::default_shell_command;

#[derive(Default)]
pub struct Notifier {
    handle: Mutex<Option<RepaintHandle>>,
}

impl Notifier {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            handle: Mutex::new(None),
        })
    }

    pub fn set_handle(&self, handle: RepaintHandle) {
        if let Ok(mut guard) = self.handle.lock() {
            *guard = Some(handle);
        }
    }

    pub fn wake(&self) {
        if let Ok(guard) = self.handle.lock()
            && let Some(handle) = guard.as_ref()
        {
            handle.request_repaint();
        }
    }
}

#[derive(Clone, Debug)]
pub enum HostPayload {
    Action {
        name: String,
        context: InvocationContext,
    },
    BindKey {
        scope: String,
        chord: String,
        command: String,
    },
    Term {
        command: String,
        title: Option<String>,
        cwd: Option<String>,
        context: InvocationContext,
    },
    OpenPath {
        path: String,
        context: InvocationContext,
    },
    Notify {
        message: String,
    },
    FsCopy {
        src: String,
        dst: String,
        overwrite: bool,
    },
    FsMove {
        src: String,
        dst: String,
        overwrite: bool,
    },
    FsDelete {
        path: String,
    },
    TaskCancel {
        id: u64,
    },
    TaskStatus {
        id: u64,
    },
    SelectedPaths {
        context: InvocationContext,
    },
    HashPath {
        path: String,
    },
    ComparePaths {
        left: String,
        right: String,
    },
    RunCommand {
        command: String,
        context: InvocationContext,
    },
    ListFiles {
        root: String,
    },
    OpenFileSet {
        paths: Vec<String>,
        context: InvocationContext,
    },
    AddToFileSet {
        paths: Vec<String>,
        context: InvocationContext,
    },
}

pub struct HostRequest {
    pub payload: HostPayload,
    pub reply: Sender<HostReply>,
}

#[derive(Clone, Debug)]
pub enum HostReply {
    Void,
    String(String),
    Int(i64),
    Bool(bool),
    List(Vec<String>),
    Err(String),
}

#[derive(Clone, Debug)]
pub enum SchemeEvent {
    Output {
        text: String,
    },
    EvalDone {
        context: InvocationContext,
        result: Result<String, String>,
    },
    InvokeDone {
        name: String,
        context: InvocationContext,
        result: Result<String, String>,
    },
    Defined(Vec<String>),
    /// Identifiers available for REPL completion: builtins, environment
    /// bindings (including variables) and macros.
    Completions(Vec<String>),
}

enum SchemeRequest {
    Eval {
        code: String,
        context: InvocationContext,
    },
    Invoke {
        name: String,
        context: InvocationContext,
    },
    Shutdown,
}

pub struct SchemeRuntime {
    tx: Sender<SchemeRequest>,
    pub events: Receiver<SchemeEvent>,
    host_rx: Receiver<HostRequest>,
    controller: Arc<Mutex<Option<ThreadStateController>>>,
    notifier: Arc<Notifier>,
}

impl SchemeRuntime {
    pub fn start() -> Self {
        let (request_tx, request_rx) = mpsc::channel::<SchemeRequest>();
        let (event_tx, event_rx) = mpsc::channel::<SchemeEvent>();
        let (host_tx, host_rx) = mpsc::channel::<HostRequest>();
        let notifier = Notifier::new();
        let controller_slot: Arc<Mutex<Option<ThreadStateController>>> = Arc::new(Mutex::new(None));

        let worker_notifier = Arc::clone(&notifier);
        let worker_controller = Arc::clone(&controller_slot);
        let worker_events = event_tx.clone();
        std::thread::Builder::new()
            .name("engawa-scheme".into())
            .spawn(move || {
                scheme_worker(
                    request_rx,
                    host_tx,
                    worker_events,
                    worker_notifier,
                    worker_controller,
                );
            })
            .expect("spawn scheme worker");

        Self {
            tx: request_tx,
            events: event_rx,
            host_rx,
            controller: controller_slot,
            notifier,
        }
    }

    pub fn notifier(&self) -> Arc<Notifier> {
        Arc::clone(&self.notifier)
    }

    pub fn set_repaint_handle(&self, handle: RepaintHandle) {
        self.notifier.set_handle(handle);
    }

    pub fn eval(&self, code: impl Into<String>, context: InvocationContext) -> bool {
        self.tx
            .send(SchemeRequest::Eval {
                code: code.into(),
                context,
            })
            .is_ok()
    }

    pub fn invoke(&self, name: impl Into<String>, context: InvocationContext) -> bool {
        self.tx
            .send(SchemeRequest::Invoke {
                name: name.into(),
                context,
            })
            .is_ok()
    }

    pub fn interrupt(&self) -> bool {
        if let Ok(guard) = self.controller.lock()
            && let Some(controller) = guard.as_ref()
        {
            controller.interrupt();
            return true;
        }
        false
    }

    pub fn drain_host_requests(&self) -> Vec<HostRequest> {
        let mut out = Vec::new();
        while let Ok(req) = self.host_rx.try_recv() {
            out.push(req);
        }
        out
    }

    pub fn drain_events(&self) -> Vec<SchemeEvent> {
        let mut out = Vec::new();
        while let Ok(event) = self.events.try_recv() {
            out.push(event);
        }
        out
    }
}

impl Drop for SchemeRuntime {
    fn drop(&mut self) {
        let _ = self.tx.send(SchemeRequest::Shutdown);
    }
}

struct Bridge {
    host_tx: Sender<HostRequest>,
    notifier: Arc<Notifier>,
    context: Arc<Mutex<InvocationContext>>,
    events: Sender<SchemeEvent>,
}

impl Bridge {
    fn request(&self, payload: HostPayload) -> Result<HostReply, String> {
        let (reply_tx, reply_rx) = mpsc::channel();
        self.host_tx
            .send(HostRequest {
                payload,
                reply: reply_tx,
            })
            .map_err(|_| "UI host is not available".to_string())?;
        self.notifier.wake();
        match reply_rx.recv_timeout(Duration::from_secs(30)) {
            Ok(HostReply::Err(message)) => Err(message),
            Ok(reply) => Ok(reply),
            Err(_) => Err("host request timed out".to_string()),
        }
    }

    fn action(&self, name: &str) -> Result<(), String> {
        let context = self.current_context();
        self.request(HostPayload::Action {
            name: name.to_string(),
            context,
        })
        .map(|_| ())
    }

    fn current_context(&self) -> InvocationContext {
        self.context
            .lock()
            .map(|c| c.clone())
            .unwrap_or(InvocationContext::Global)
    }

    fn emit(&self, text: String) {
        if !text.is_empty() {
            let _ = self.events.send(SchemeEvent::Output { text });
            self.notifier.wake();
        }
    }
}

fn parse_int_reply(reply: HostReply) -> Result<i64, String> {
    match reply {
        HostReply::Int(v) => Ok(v),
        HostReply::Err(e) => Err(e),
        other => Err(format!("unexpected host reply: {other:?}")),
    }
}

fn parse_bool_reply(reply: HostReply) -> Result<bool, String> {
    match reply {
        HostReply::Bool(v) => Ok(v),
        HostReply::Err(e) => Err(e),
        other => Err(format!("unexpected host reply: {other:?}")),
    }
}

fn parse_string_reply(reply: HostReply) -> Result<String, String> {
    match reply {
        HostReply::String(v) => Ok(v),
        HostReply::Err(e) => Err(e),
        HostReply::Void => Ok(String::new()),
        other => Err(format!("unexpected host reply: {other:?}")),
    }
}

fn sync_term_command(engine: &Engine, slot: &Arc<Mutex<Result<String, String>>>) {
    let next = match engine.extract_value("term-command") {
        Ok(SteelVal::StringV(value)) => {
            let command = value.to_string();
            if command.trim().is_empty() {
                Err("term-command is empty".to_string())
            } else {
                Ok(command)
            }
        }
        Ok(other) => Err(format!("term-command must be a string, got {other}")),
        Err(_) => Err("term-command is not defined".to_string()),
    };
    if let Ok(mut guard) = slot.lock() {
        *guard = next;
    }
}

fn sync_term_title(engine: &Engine, slot: &Arc<Mutex<Result<Option<String>, String>>>) {
    let next = match engine.extract_value("term-title") {
        Ok(SteelVal::StringV(value)) => {
            let title = value.to_string();
            if title.trim().is_empty() {
                Ok(None)
            } else {
                Ok(Some(title))
            }
        }
        Ok(other) => Err(format!("term-title must be a string, got {other}")),
        Err(_) => Ok(None),
    };
    if let Ok(mut guard) = slot.lock() {
        *guard = next;
    }
}

fn scheme_file_size(path: &str) -> Result<i64, String> {
    let meta = std::fs::metadata(path).map_err(|err| format!("{path}: {err}"))?;
    Ok(meta.len() as i64)
}

fn scheme_file_mtime(path: &str) -> Result<i64, String> {
    let meta = std::fs::metadata(path).map_err(|err| format!("{path}: {err}"))?;
    let modified = meta.modified().map_err(|err| format!("{path}: {err}"))?;
    Ok(modified
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0))
}

fn scheme_file_extension(path: &str) -> String {
    Path::new(path)
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
}

fn scheme_file_name(path: &str) -> String {
    Path::new(path)
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_default()
}

fn scheme_file_exists(path: &str) -> bool {
    Path::new(path).exists()
}

fn scheme_file_contains(path: &str, needle: &str) -> Result<bool, String> {
    let bytes = std::fs::read(path).map_err(|err| format!("{path}: {err}"))?;
    let text = String::from_utf8_lossy(&bytes);
    Ok(text.contains(needle))
}

fn scheme_file_matches(path: &str, pattern: &str) -> Result<bool, String> {
    let regex = crate::pattern::Regex::new(pattern)?;
    let bytes = std::fs::read(path).map_err(|err| format!("{path}: {err}"))?;
    let text = String::from_utf8_lossy(&bytes);
    Ok(regex.is_match(&text))
}

fn register_builtins(
    engine: &mut Engine,
    bridge: Arc<Bridge>,
    term_config: Arc<Mutex<Result<String, String>>>,
    term_title: Arc<Mutex<Result<Option<String>, String>>>,
) {
    macro_rules! action {
        ($name:literal) => {{
            let bridge = Arc::clone(&bridge);
            engine.register_fn($name, move || -> Result<(), String> {
                bridge.action($name)
            });
        }};
    }

    // Context-aware UI actions (zero arguments, act on the explicit context).
    action!("ls");
    action!("up");
    action!("open");
    action!("cp");
    action!("mv");
    action!("rm");
    action!("ren");
    action!("wdir");
    action!("mkdir");
    action!("touch");
    action!("save");
    action!("close");
    action!("collapse");
    action!("maximize");
    action!("col");
    action!("dir");
    action!("edit");
    action!("repl");
    action!("tasks");
    action!("find");
    action!("grep");
    action!("fset");
    action!("collect");
    action!("all");
    action!("invert");
    action!("select");
    action!("select-regex");
    action!("union");
    action!("intersect");
    action!("exclude");
    action!("add");
    action!("remove");
    action!("export");
    action!("undo");
    action!("log");
    action!("help");
    action!("more");
    action!("locate");
    action!("props");
    action!("preview");
    action!("pin");
    action!("follow");
    action!("apply");
    action!("skip");
    action!("overwrite");
    action!("rename");
    action!("pause");
    action!("cancel");
    action!("hidden");
    action!("sort");
    action!("dirfirst");
    action!("view");
    action!("case");
    action!("regex");
    action!("places");
    action!("fav");
    action!("sysopen");
    action!("reveal");
    action!("copypath");
    // `filter` is a standard Scheme list procedure; the UI command is
    // dispatched directly by the host in `handle_invoke` so it does not
    // shadow Scheme's own `(filter pred list)`.
    action!("clear");
    action!("stop");
    action!("bren");
    action!("hash");
    action!("cmp");
    action!("next");
    action!("prev");
    action!("mode");
    action!("diff");
    action!("left");
    action!("right");
    action!("sync");
    action!("paste");
    action!("run");
    action!("colleft");
    action!("colright");

    {
        let bridge = Arc::clone(&bridge);
        let term_config = Arc::clone(&term_config);
        let term_title = Arc::clone(&term_title);
        engine.register_fn("term", move || -> Result<(), String> {
            let command = term_config
                .lock()
                .map_err(|_| "term config lock poisoned".to_string())?
                .clone()?;
            let title = term_title
                .lock()
                .map_err(|_| "term title lock poisoned".to_string())?
                .clone()?;
            let context = bridge.current_context();
            bridge
                .request(HostPayload::Term {
                    command,
                    title,
                    cwd: None,
                    context,
                })
                .map(|_| ())
        });
    }
    {
        let bridge = Arc::clone(&bridge);
        engine.register_fn(
            "term-run",
            move |command: String, title: String| -> Result<(), String> {
                let command = command.trim().to_string();
                if command.is_empty() {
                    return Err("terminal command is empty".into());
                }
                let title = {
                    let trimmed = title.trim();
                    if trimmed.is_empty() {
                        None
                    } else {
                        Some(trimmed.to_string())
                    }
                };
                let context = bridge.current_context();
                bridge
                    .request(HostPayload::Term {
                        command,
                        title,
                        cwd: None,
                        context,
                    })
                    .map(|_| ())
            },
        );
    }
    {
        let bridge = Arc::clone(&bridge);
        engine.register_fn(
            "term-run-in",
            move |command: String, title: String, cwd: String| -> Result<(), String> {
                let command = command.trim().to_string();
                if command.is_empty() {
                    return Err("terminal command is empty".into());
                }
                let title = {
                    let trimmed = title.trim();
                    if trimmed.is_empty() {
                        None
                    } else {
                        Some(trimmed.to_string())
                    }
                };
                let cwd = {
                    let trimmed = cwd.trim();
                    if trimmed.is_empty() {
                        None
                    } else {
                        Some(trimmed.to_string())
                    }
                };
                let context = bridge.current_context();
                bridge
                    .request(HostPayload::Term {
                        command,
                        title,
                        cwd,
                        context,
                    })
                    .map(|_| ())
            },
        );
    }
    engine.register_fn("%term-default", default_shell_command);

    {
        let bridge = Arc::clone(&bridge);
        engine.register_fn("context", move || -> String {
            bridge.current_context().describe()
        });
    }
    {
        let bridge = Arc::clone(&bridge);
        engine.register_fn("notify", move |message: String| -> Result<(), String> {
            bridge.request(HostPayload::Notify { message })?;
            Ok(())
        });
    }
    {
        let bridge = Arc::clone(&bridge);
        engine.register_fn("open-path", move |path: String| -> Result<(), String> {
            let context = bridge.current_context();
            bridge.request(HostPayload::OpenPath { path, context })?;
            Ok(())
        });
    }
    {
        let bridge = Arc::clone(&bridge);
        engine.register_fn(
            "fs-copy",
            move |src: String, dst: String| -> Result<i64, String> {
                parse_int_reply(bridge.request(HostPayload::FsCopy {
                    src,
                    dst,
                    overwrite: false,
                })?)
            },
        );
    }
    {
        let bridge = Arc::clone(&bridge);
        engine.register_fn(
            "fs-copy-overwrite",
            move |src: String, dst: String| -> Result<i64, String> {
                parse_int_reply(bridge.request(HostPayload::FsCopy {
                    src,
                    dst,
                    overwrite: true,
                })?)
            },
        );
    }
    {
        let bridge = Arc::clone(&bridge);
        engine.register_fn(
            "fs-move",
            move |src: String, dst: String| -> Result<i64, String> {
                parse_int_reply(bridge.request(HostPayload::FsMove {
                    src,
                    dst,
                    overwrite: false,
                })?)
            },
        );
    }
    {
        let bridge = Arc::clone(&bridge);
        engine.register_fn(
            "fs-move-overwrite",
            move |src: String, dst: String| -> Result<i64, String> {
                parse_int_reply(bridge.request(HostPayload::FsMove {
                    src,
                    dst,
                    overwrite: true,
                })?)
            },
        );
    }
    {
        let bridge = Arc::clone(&bridge);
        engine.register_fn("fs-delete", move |path: String| -> Result<i64, String> {
            parse_int_reply(bridge.request(HostPayload::FsDelete { path })?)
        });
    }
    {
        let bridge = Arc::clone(&bridge);
        engine.register_fn("task-cancel", move |id: i64| -> Result<bool, String> {
            parse_bool_reply(bridge.request(HostPayload::TaskCancel {
                id: id.max(0) as u64,
            })?)
        });
    }
    {
        let bridge = Arc::clone(&bridge);
        engine.register_fn("task-status", move |id: i64| -> Result<String, String> {
            parse_string_reply(bridge.request(HostPayload::TaskStatus {
                id: id.max(0) as u64,
            })?)
        });
    }
    {
        let bridge = Arc::clone(&bridge);
        engine.register_fn(
            "bind-key",
            move |scope: String, chord: String, command: String| -> Result<String, String> {
                match bridge.request(HostPayload::BindKey {
                    scope,
                    chord,
                    command,
                })? {
                    HostReply::Void => Ok(String::new()),
                    HostReply::Err(err) => Err(err),
                    other => Err(format!("unexpected host reply: {other:?}")),
                }
            },
        );
    }
    {
        let bridge = Arc::clone(&bridge);
        engine.register_fn("selected-paths", move || -> Result<Vec<String>, String> {
            let context = bridge.current_context();
            match bridge.request(HostPayload::SelectedPaths { context })? {
                HostReply::List(items) => Ok(items),
                HostReply::Err(e) => Err(e),
                other => Err(format!("unexpected host reply: {other:?}")),
            }
        });
    }
    {
        let bridge = Arc::clone(&bridge);
        engine.register_fn("selected-path", move || -> Result<String, String> {
            let context = bridge.current_context();
            match bridge.request(HostPayload::SelectedPaths { context })? {
                HostReply::List(items) => Ok(items.into_iter().next().unwrap_or_default()),
                HostReply::Err(e) => Err(e),
                other => Err(format!("unexpected host reply: {other:?}")),
            }
        });
    }
    {
        let bridge = Arc::clone(&bridge);
        engine.register_fn("fs-hash", move |path: String| -> Result<i64, String> {
            parse_int_reply(bridge.request(HostPayload::HashPath { path })?)
        });
    }
    {
        let bridge = Arc::clone(&bridge);
        engine.register_fn(
            "fs-compare",
            move |left: String, right: String| -> Result<i64, String> {
                parse_int_reply(bridge.request(HostPayload::ComparePaths { left, right })?)
            },
        );
    }
    {
        let bridge = Arc::clone(&bridge);
        engine.register_fn(
            "run-command",
            move |command: String| -> Result<i64, String> {
                let context = bridge.current_context();
                parse_int_reply(bridge.request(HostPayload::RunCommand { command, context })?)
            },
        );
    }
    {
        let bridge = Arc::clone(&bridge);
        engine.register_fn(
            "list-files",
            move |root: String| -> Result<Vec<String>, String> {
                match bridge.request(HostPayload::ListFiles { root })? {
                    HostReply::List(items) => Ok(items),
                    HostReply::Err(err) => Err(err),
                    other => Err(format!("unexpected host reply: {other:?}")),
                }
            },
        );
    }
    {
        let bridge = Arc::clone(&bridge);
        engine.register_fn(
            "file-set",
            move |paths: Vec<String>| -> Result<i64, String> {
                let context = bridge.current_context();
                parse_int_reply(bridge.request(HostPayload::OpenFileSet { paths, context })?)
            },
        );
    }
    {
        let bridge = Arc::clone(&bridge);
        engine.register_fn(
            "file-set-add",
            move |paths: Vec<String>| -> Result<i64, String> {
                let context = bridge.current_context();
                parse_int_reply(bridge.request(HostPayload::AddToFileSet { paths, context })?)
            },
        );
    }
    engine.register_fn("file-size", |path: String| scheme_file_size(&path));
    engine.register_fn("file-mtime", |path: String| scheme_file_mtime(&path));
    engine.register_fn("file-modified", |path: String| scheme_file_mtime(&path));
    engine.register_fn("file-extension", |path: String| {
        scheme_file_extension(&path)
    });
    engine.register_fn("file-name", |path: String| scheme_file_name(&path));
    engine.register_fn("file-exists?", |path: String| scheme_file_exists(&path));
    engine.register_fn("file-contains?", |path: String, needle: String| {
        scheme_file_contains(&path, &needle)
    });
    engine.register_fn("file-matches?", |path: String, pattern: String| {
        scheme_file_matches(&path, &pattern)
    });

    // Route REPL output into the UI instead of the process console.
    let format_value = |value: &SteelVal| -> String {
        match value {
            SteelVal::StringV(s) => s.to_string(),
            other => other.to_string(),
        }
    };
    {
        let bridge = Arc::clone(&bridge);
        engine.register_fn("display", move |value: SteelVal| -> Result<(), String> {
            bridge.emit(format_value(&value));
            Ok(())
        });
    }
    {
        let bridge = Arc::clone(&bridge);
        engine.register_fn("displayln", move |value: SteelVal| -> Result<(), String> {
            let mut text = format_value(&value);
            text.push('\n');
            bridge.emit(text);
            Ok(())
        });
    }
    {
        let bridge = Arc::clone(&bridge);
        engine.register_fn("newline", move || -> Result<(), String> {
            bridge.emit("\n".to_string());
            Ok(())
        });
    }
    {
        let bridge = Arc::clone(&bridge);
        engine.register_fn("write-line", move |value: SteelVal| -> Result<(), String> {
            let mut text = value.to_string();
            text.push('\n');
            bridge.emit(text);
            Ok(())
        });
    }
    {
        let bridge = Arc::clone(&bridge);
        engine.register_fn("write", move |value: SteelVal| -> Result<(), String> {
            bridge.emit(value.to_string());
            Ok(())
        });
    }
    {
        let bridge = Arc::clone(&bridge);
        engine.register_fn("print", move |value: SteelVal| -> Result<(), String> {
            bridge.emit(format_value(&value));
            Ok(())
        });
    }
    {
        let bridge = Arc::clone(&bridge);
        engine.register_fn("println", move |value: SteelVal| -> Result<(), String> {
            let mut text = format_value(&value);
            text.push('\n');
            bridge.emit(text);
            Ok(())
        });
    }
}

fn is_callable(value: &SteelVal) -> bool {
    matches!(
        value,
        SteelVal::Closure(_)
            | SteelVal::FuncV(_)
            | SteelVal::BoxedFunction(_)
            | SteelVal::MutFunc(_)
            | SteelVal::BuiltIn(_)
            | SteelVal::ContinuationFunction(_)
            | SteelVal::FutureFunc(_)
    )
}

fn collect_completion_candidates(engine: &Engine, builtin_names: &[&str]) -> Vec<String> {
    let mut names: std::collections::BTreeSet<String> = builtin_names
        .iter()
        .map(|name| (*name).to_string())
        .collect();
    let usable = |name: &str| {
        !name.is_empty()
            && !name.starts_with('#')
            && !name.starts_with('%')
            && !name.starts_with("mangler")
            && !name.starts_with("__module")
            && !name.ends_with("__doc__")
    };
    for ident in engine.readable_globals(0) {
        let name = ident.resolve().to_string();
        if usable(&name) && engine.extract_value(&name).is_ok() {
            names.insert(name);
        }
    }
    {
        let macros = engine.in_scope_macros();
        for ident in macros.keys() {
            let name = ident.resolve().to_string();
            if usable(&name) {
                names.insert(name);
            }
        }
    }
    names.into_iter().collect()
}

fn collect_defined(engine: &Engine, builtin_names: &[&str]) -> Vec<String> {
    let mut names = std::collections::BTreeSet::new();
    for name in builtin_names {
        names.insert((*name).to_string());
    }
    let globals: Vec<String> = engine
        .readable_globals(0)
        .into_iter()
        .map(|n| n.resolve().to_string())
        .collect();
    for name in globals {
        if name.is_empty()
            || name.starts_with('#')
            || name.starts_with('%')
            || name.starts_with("mangler")
        {
            continue;
        }
        if let Ok(value) = engine.extract_value(&name)
            && is_callable(&value)
        {
            names.insert(name);
        }
    }
    names.into_iter().collect()
}

fn format_values(values: &[SteelVal]) -> String {
    values
        .iter()
        .filter(|v| !matches!(v, SteelVal::Void))
        .map(|v| v.to_string())
        .collect::<Vec<_>>()
        .join(" ")
}

const BUILTIN_NAMES: &[&str] = &[
    "ls",
    "up",
    "open",
    "cp",
    "mv",
    "rm",
    "ren",
    "wdir",
    "mkdir",
    "touch",
    "save",
    "close",
    "collapse",
    "maximize",
    "col",
    "dir",
    "edit",
    "repl",
    "tasks",
    "find",
    "grep",
    "fset",
    "collect",
    "all",
    "invert",
    "select",
    "select-regex",
    "union",
    "intersect",
    "exclude",
    "add",
    "remove",
    "export",
    "undo",
    "log",
    "help",
    "more",
    "locate",
    "props",
    "apply",
    "skip",
    "overwrite",
    "rename",
    "preview",
    "pin",
    "follow",
    "pause",
    "cancel",
    "hidden",
    "sort",
    "view",
    "case",
    "regex",
    "filter",
    "clear",
    "stop",
    "bren",
    "hash",
    "cmp",
    "next",
    "prev",
    "mode",
    "diff",
    "left",
    "right",
    "sync",
    "paste",
    "run",
    "term",
    "term-run",
    "term-run-in",
    "colleft",
    "colright",
    "context",
    "notify",
    "open-path",
    "fs-copy",
    "fs-copy-overwrite",
    "fs-move",
    "fs-move-overwrite",
    "fs-delete",
    "fs-hash",
    "fs-compare",
    "run-command",
    "list-files",
    "file-set",
    "file-set-add",
    "file-size",
    "file-mtime",
    "file-modified",
    "file-extension",
    "file-name",
    "file-exists?",
    "file-contains?",
    "file-matches?",
    "task-cancel",
    "task-status",
    "bind-key",
    "selected-paths",
    "selected-path",
    "display",
    "displayln",
    "newline",
    "write-line",
    "write",
    "print",
    "println",
];

fn scheme_worker(
    request_rx: Receiver<SchemeRequest>,
    host_tx: Sender<HostRequest>,
    events: Sender<SchemeEvent>,
    notifier: Arc<Notifier>,
    controller_slot: Arc<Mutex<Option<ThreadStateController>>>,
) {
    let mut engine = Engine::new();
    let controller = engine.get_thread_state_controller();
    if let Ok(mut guard) = controller_slot.lock() {
        *guard = Some(controller.clone());
    }
    let context = Arc::new(Mutex::new(InvocationContext::Global));
    let bridge = Arc::new(Bridge {
        host_tx,
        notifier: Arc::clone(&notifier),
        context,
        events: Sender::clone(&events),
    });
    let term_config: Arc<Mutex<Result<String, String>>> =
        Arc::new(Mutex::new(Ok(default_shell_command())));
    let term_title: Arc<Mutex<Result<Option<String>, String>>> = Arc::new(Mutex::new(Ok(None)));
    register_builtins(
        &mut engine,
        Arc::clone(&bridge),
        Arc::clone(&term_config),
        Arc::clone(&term_title),
    );

    // `term` reads the Scheme variables `term-command` and `term-title`
    // through synchronized host slots, so redefining them in init.scm or at
    // the REPL immediately changes subsequent `term` invocations.
    let _ = engine.run("(define term-command (%term-default))\n(define term-title \"\")\n");
    sync_term_command(&engine, &term_config);
    sync_term_title(&engine, &term_title);

    // Optional user configuration file, evaluated once in the shared runtime.
    if let Some(home) = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")) {
        let init = PathBuf::from(home).join(".engawa").join("init.scm");
        if init.is_file()
            && let Ok(source) = std::fs::read_to_string(init)
        {
            let _ = engine.run(source);
            sync_term_command(&engine, &term_config);
            sync_term_title(&engine, &term_title);
        }
    }

    let initial_defined = collect_defined(&engine, BUILTIN_NAMES);
    let _ = events.send(SchemeEvent::Defined(initial_defined));
    let initial_completions = collect_completion_candidates(&engine, BUILTIN_NAMES);
    let _ = events.send(SchemeEvent::Completions(initial_completions));
    notifier.wake();

    while let Ok(request) = request_rx.recv() {
        match request {
            SchemeRequest::Shutdown => break,
            SchemeRequest::Eval { code, context } => {
                if let Ok(mut current) = bridge.context.lock() {
                    *current = context.clone();
                }
                controller.resume();
                let result = match engine.run(code) {
                    Ok(values) => Ok(format_values(&values)),
                    Err(err) => Err(err.to_string()),
                };
                sync_term_command(&engine, &term_config);
                sync_term_title(&engine, &term_title);
                let defined = collect_defined(&engine, BUILTIN_NAMES);
                let completions = collect_completion_candidates(&engine, BUILTIN_NAMES);
                let _ = events.send(SchemeEvent::EvalDone { context, result });
                let _ = events.send(SchemeEvent::Defined(defined));
                let _ = events.send(SchemeEvent::Completions(completions));
                notifier.wake();
                controller.resume();
            }
            SchemeRequest::Invoke { name, context } => {
                if let Ok(mut current) = bridge.context.lock() {
                    *current = context.clone();
                }
                controller.resume();
                let result = match engine.extract_value(&name) {
                    Ok(value) if is_callable(&value) => {
                        match engine.call_function_by_name_with_args(&name, Vec::new()) {
                            Ok(value) => Ok(format_values(&[value])),
                            Err(err) => Err(err.to_string()),
                        }
                    }
                    Ok(_) => Err(format!("{name} is not a procedure")),
                    Err(_) => Err(format!("undefined command: {name}")),
                };
                sync_term_command(&engine, &term_config);
                sync_term_title(&engine, &term_title);
                let defined = collect_defined(&engine, BUILTIN_NAMES);
                let completions = collect_completion_candidates(&engine, BUILTIN_NAMES);
                let _ = events.send(SchemeEvent::InvokeDone {
                    name,
                    context,
                    result,
                });
                let _ = events.send(SchemeEvent::Defined(defined));
                let _ = events.send(SchemeEvent::Completions(completions));
                notifier.wake();
                controller.resume();
            }
        }
    }
}

/// Builtin command names for UI pre-population before the runtime reports.
pub fn builtin_names() -> Vec<String> {
    BUILTIN_NAMES.iter().map(|s| (*s).to_string()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;
    use std::time::Instant;

    fn wait_for_defined<F: Fn(&BTreeSet<String>) -> bool>(
        runtime: &SchemeRuntime,
        timeout: Duration,
        predicate: F,
    ) -> BTreeSet<String> {
        let mut defined = BTreeSet::new();
        let start = Instant::now();
        while start.elapsed() < timeout {
            for event in runtime.drain_events() {
                match event {
                    SchemeEvent::Defined(names) => {
                        defined = names.into_iter().collect();
                    }
                    SchemeEvent::EvalDone { result, .. } => {
                        // surface evaluation failures in the test output
                        assert!(result.is_ok(), "eval error: {result:?}");
                    }
                    _ => {}
                }
            }
            if predicate(&defined) {
                return defined;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        defined
    }

    #[test]
    fn shared_runtime_keeps_definitions_across_evaluations_and_invokes() {
        let runtime = SchemeRuntime::start();
        let defined = wait_for_defined(&runtime, Duration::from_secs(30), |d| {
            d.contains("displayln")
        });
        assert!(
            defined.contains("context"),
            "builtins reported: {defined:?}"
        );
        assert!(runtime.eval(
            "(define (greet) (displayln \"hello from scheme\") 42)",
            InvocationContext::Global
        ));
        let defined = wait_for_defined(&runtime, Duration::from_secs(10), |d| d.contains("greet"));
        assert!(defined.contains("greet"), "{defined:?}");
        assert!(runtime.invoke("greet", InvocationContext::Global));
        let mut output = String::new();
        let mut result = None;
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(10) {
            for event in runtime.drain_events() {
                match event {
                    SchemeEvent::Output { text } => output.push_str(&text),
                    SchemeEvent::InvokeDone { result: r, .. } => result = Some(r),
                    _ => {}
                }
            }
            if result.is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(output, "hello from scheme\n");
        assert_eq!(result.unwrap().unwrap(), "42");
    }

    #[test]
    fn completion_candidates_include_environment_variables() {
        let runtime = SchemeRuntime::start();
        let _ = wait_for_defined(&runtime, Duration::from_secs(30), |d| {
            d.contains("displayln") && d.contains("context")
        });
        assert!(runtime.eval("(define repl-answer 42)", InvocationContext::Global));
        let start = Instant::now();
        let mut found_variable = false;
        let mut saw_builtin = false;
        while start.elapsed() < Duration::from_secs(10) {
            for event in runtime.drain_events() {
                if let SchemeEvent::Completions(items) = event {
                    if items.iter().any(|name| name == "context") {
                        saw_builtin = true;
                    }
                    if items.iter().any(|name| name == "repl-answer") {
                        found_variable = true;
                    }
                }
            }
            if found_variable && saw_builtin {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(saw_builtin, "builtins should be completion candidates");
        assert!(
            found_variable,
            "environment variables should be completion candidates"
        );
    }

    #[test]
    fn term_command_variable_can_be_redefined_and_reused() {
        fn wait_eval(runtime: &SchemeRuntime) -> Result<String, String> {
            let deadline = Instant::now() + Duration::from_secs(10);
            while Instant::now() < deadline {
                for event in runtime.drain_events() {
                    if let SchemeEvent::EvalDone { result, .. } = event {
                        return result;
                    }
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err("timed out waiting for eval".into())
        }
        fn invoke_term(runtime: &SchemeRuntime) -> (String, Option<String>, Option<String>) {
            assert!(runtime.invoke("term", InvocationContext::Global));
            let deadline = Instant::now() + Duration::from_secs(10);
            let mut captured = None;
            while Instant::now() < deadline {
                for request in runtime.drain_host_requests() {
                    if let HostPayload::Term {
                        command: requested,
                        title: requested_title,
                        cwd: requested_cwd,
                        ..
                    } = &request.payload
                    {
                        captured = Some((
                            requested.clone(),
                            requested_title.clone(),
                            requested_cwd.clone(),
                        ));
                    }
                    let _ = request.reply.send(HostReply::Void);
                }
                if captured.is_some() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            // Wait for the invoke completion so the worker is ready for the
            // next eval/invoke cycle.
            let done_deadline = Instant::now() + Duration::from_secs(5);
            while Instant::now() < done_deadline {
                let done = runtime
                    .drain_events()
                    .into_iter()
                    .any(|event| matches!(event, SchemeEvent::InvokeDone { .. }));
                if done {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            captured.expect("term should request host terminal launch")
        }
        fn eval_term_run(
            runtime: &SchemeRuntime,
            code: &str,
        ) -> (String, Option<String>, Option<String>) {
            assert!(runtime.eval(code, InvocationContext::Global));
            let deadline = Instant::now() + Duration::from_secs(10);
            let mut captured = None;
            let mut done = false;
            while Instant::now() < deadline && !(captured.is_some() && done) {
                for request in runtime.drain_host_requests() {
                    if let HostPayload::Term {
                        command,
                        title,
                        cwd,
                        ..
                    } = &request.payload
                    {
                        captured = Some((command.clone(), title.clone(), cwd.clone()));
                    }
                    let _ = request.reply.send(HostReply::Void);
                }
                for event in runtime.drain_events() {
                    if let SchemeEvent::EvalDone { result, .. } = event {
                        result.expect("term eval should succeed");
                        done = true;
                    }
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            assert!(done, "eval did not finish");
            captured.expect("term-run should request host terminal launch")
        }

        let runtime = SchemeRuntime::start();
        let _ = wait_for_defined(&runtime, Duration::from_secs(30), |d| d.contains("term"));
        assert!(runtime.eval(
            "(define term-command \"pwsh-test-one\")\n(define term-title \"PowerShell\")",
            InvocationContext::Global
        ));
        wait_eval(&runtime).expect("define term-command");
        assert_eq!(
            invoke_term(&runtime),
            (
                "pwsh-test-one".to_string(),
                Some("PowerShell".to_string()),
                None
            )
        );
        assert!(runtime.eval(
            "(set! term-command \"wsl-test-two\")\n(set! term-title \"WSL\")",
            InvocationContext::Global
        ));
        wait_eval(&runtime).expect("set! term-command");
        assert_eq!(
            invoke_term(&runtime),
            ("wsl-test-two".to_string(), Some("WSL".to_string()), None)
        );
        // Arbitrary CLI tools can be launched with an explicit window title.
        assert_eq!(
            eval_term_run(&runtime, "(term-run \"lazygit\" \"Lazygit\")"),
            ("lazygit".to_string(), Some("Lazygit".to_string()), None)
        );
        assert_eq!(
            eval_term_run(&runtime, "(term-run-in \"cargo\" \"Cargo\" \"C:/work\")",),
            (
                "cargo".to_string(),
                Some("Cargo".to_string()),
                Some("C:/work".to_string())
            )
        );
    }

    #[test]
    fn undefined_command_reports_error() {
        let runtime = SchemeRuntime::start();
        let _ = wait_for_defined(&runtime, Duration::from_secs(30), |d| !d.is_empty());
        runtime.invoke("no-such-command", InvocationContext::Global);
        let start = Instant::now();
        let mut got = None;
        while start.elapsed() < Duration::from_secs(5) {
            for event in runtime.drain_events() {
                if let SchemeEvent::InvokeDone { result, .. } = event {
                    got = Some(result);
                }
            }
            if got.is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(got.unwrap().unwrap_err().contains("undefined"));
    }

    #[test]
    fn evaluation_can_be_interrupted() {
        let runtime = SchemeRuntime::start();
        let _ = wait_for_defined(&runtime, Duration::from_secs(30), |d| !d.is_empty());
        runtime.eval("(define (spin) (spin))", InvocationContext::Global);
        // Wait for the definition before starting the infinite loop.
        let defined = wait_for_defined(&runtime, Duration::from_secs(5), |d| d.contains("spin"));
        assert!(defined.contains("spin"));
        runtime.eval("(spin)", InvocationContext::Global);
        std::thread::sleep(Duration::from_millis(80));
        assert!(runtime.interrupt());
        let start = Instant::now();
        let mut saw_error = false;
        while start.elapsed() < Duration::from_secs(5) {
            for event in runtime.drain_events() {
                if let SchemeEvent::EvalDone { result, .. } = event
                    && result.is_err()
                {
                    saw_error = true;
                }
            }
            if saw_error {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(saw_error, "interrupted evaluation must return an error");
    }
}
