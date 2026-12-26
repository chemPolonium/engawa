#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use canvat::{Theme, WindowConfig, run_window_with};
use engawa::EngawaApp;

fn main() -> canvat::Result<()> {
    let theme = Theme::orange();
    let state_path = std::env::var_os("LOCALAPPDATA")
        .map(std::path::PathBuf::from)
        .map(|dir| dir.join("engawa").join("state.txt"))
        .unwrap_or_else(|| std::path::PathBuf::from("engawa.state"));
    let icon_path = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join("Engawa.ico")))
        .filter(|path| path.is_file())
        .unwrap_or_else(|| std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("Engawa.ico"));
    let cfg = WindowConfig::new("Engawa", 120, 36)
        .borderless(true)
        .min_size(60, 16)
        .tick_rate(std::time::Duration::from_millis(80))
        .state_path(state_path)
        .icon_path(icon_path)
        .background(theme.palette.background);
    run_window_with(EngawaApp::new(), cfg)
}
