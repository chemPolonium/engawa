//! Engawa — an Acme-inspired programmable file manager built on Canvat and a
//! shared Steel Scheme runtime.

pub mod app;
pub mod buffer;
pub mod commands;
pub mod compare;
pub mod dispatch;
pub mod file_view;
pub mod fs_ops;
pub mod headless;
pub mod ipc;
pub mod keymap;
pub mod layout;
pub mod operation_journal;
pub mod operation_plan;
pub mod panels;
pub mod pattern;
pub mod quick_pick;
pub mod scheme;
pub mod tasks;
pub mod terminal;
pub mod workspace;

pub use app::{AppContext, CommandMode, EngawaApp};
