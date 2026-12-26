//! Engawa — an Acme-inspired programmable file manager built on Canvat and a
//! shared Steel Scheme runtime.

pub mod app;
pub mod buffer;
pub mod commands;
pub mod fs_ops;
pub mod ipc;
pub mod layout;
pub mod panels;
pub mod scheme;
pub mod tasks;
pub mod terminal;
pub mod workspace;

pub use app::{CommandMode, EngawaApp};
