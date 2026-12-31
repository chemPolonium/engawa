//! Unified command dispatch types.
//!
//! Command bars, shortcuts, mouse gestures, Scheme, IPC and headless tests all
//! describe work as an [`ActionRequest`] with an explicit [`InvocationContext`]
//! and [`ActionSource`]. The application owns execution; this module owns the
//! stable request/availability vocabulary so every input path can share the
//! same preconditions and diagnostics.

use crate::commands::{COMMAND_CATALOG, CommandMeta, InvocationContext, is_command_name};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActionSource {
    CommandBar,
    Shortcut,
    Mouse,
    Scheme,
    Ipc,
    Headless,
    Picker,
    Internal,
}

impl ActionSource {
    pub fn label(self) -> &'static str {
        match self {
            ActionSource::CommandBar => "command bar",
            ActionSource::Shortcut => "shortcut",
            ActionSource::Mouse => "mouse",
            ActionSource::Scheme => "Scheme",
            ActionSource::Ipc => "IPC",
            ActionSource::Headless => "headless",
            ActionSource::Picker => "quick picker",
            ActionSource::Internal => "internal",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActionRequest {
    pub name: String,
    pub context: InvocationContext,
    pub source: ActionSource,
}

impl ActionRequest {
    pub fn new(name: impl Into<String>, context: InvocationContext, source: ActionSource) -> Self {
        Self {
            name: name.into(),
            context,
            source,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CommandAvailability {
    Available,
    Unavailable(String),
}

impl CommandAvailability {
    pub fn is_available(&self) -> bool {
        matches!(self, CommandAvailability::Available)
    }

    pub fn reason(&self) -> Option<&str> {
        match self {
            CommandAvailability::Available => None,
            CommandAvailability::Unavailable(reason) => Some(reason),
        }
    }
}

pub fn metadata_for(name: &str) -> Option<&'static CommandMeta> {
    COMMAND_CATALOG
        .iter()
        .find(|meta| meta.name.eq_ignore_ascii_case(name))
}

/// Static context check derived from command metadata. User-defined Scheme
/// commands have no metadata and are left to the runtime.
pub fn check_context_availability(name: &str, context: &InvocationContext) -> CommandAvailability {
    if !is_command_name(name) {
        return CommandAvailability::Unavailable(format!("invalid command name: {name}"));
    }
    let Some(meta) = metadata_for(name) else {
        return CommandAvailability::Available;
    };
    let command_context = context.command_context();
    // The global command bar resolves its target from the focused panel (and
    // falls back to the first directory), so panel-specific built-ins remain
    // reachable there even when metadata lists only panel contexts.
    if matches!(context, InvocationContext::Global) {
        return CommandAvailability::Available;
    }
    if !meta.applies_to(command_context) {
        return CommandAvailability::Unavailable(format!(
            "not available in {}",
            command_context.label()
        ));
    }
    CommandAvailability::Available
}

pub fn command_summary(name: &str) -> Option<&'static str> {
    metadata_for(name).map(|meta| meta.summary)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::CommandContext;

    #[test]
    fn metadata_availability_reports_context_mismatch() {
        let dir = InvocationContext::Panel {
            column: 1,
            panel: 2,
            kind: "directory".into(),
            path: None,
        };
        let search = InvocationContext::Panel {
            column: 1,
            panel: 3,
            kind: "search".into(),
            path: None,
        };
        assert_eq!(
            check_context_availability("ls", &dir),
            CommandAvailability::Available
        );
        let unavailable = check_context_availability("ls", &search);
        assert!(!unavailable.is_available());
        assert!(
            unavailable
                .reason()
                .is_some_and(|reason| reason.contains("Search")),
            "{unavailable:?}"
        );
        // Commands with Search in their metadata apply there.
        assert_eq!(
            check_context_availability("collect", &search),
            CommandAvailability::Available
        );
        assert!(metadata_for("cp").is_some_and(|meta| {
            meta.applies_to(CommandContext::Search)
                && meta.applies_to(CommandContext::Directory)
                && meta.applies_to(CommandContext::FileSet)
        }));
    }
}
