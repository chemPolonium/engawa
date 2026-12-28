#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use canvat::{Theme, WindowConfig, run_window_with};
use engawa::EngawaApp;

fn main() -> canvat::Result<()> {
    let theme = Theme::orange();
    let state_path = std::env::var_os("LOCALAPPDATA")
        .map(std::path::PathBuf::from)
        .map(|dir| dir.join("engawa").join("state.txt"))
        .unwrap_or_else(|| std::path::PathBuf::from("engawa.state"));
    let mut app = EngawaApp::new();
    app.set_state_path(state_path.clone());
    let cfg = WindowConfig::new("Engawa", 120, 36)
        .borderless(true)
        .min_size(60, 16)
        .tick_rate(std::time::Duration::from_millis(80))
        .state_path(state_path)
        .icon_resource(1)
        .background(theme.palette.background);
    run_window_with(app, cfg)
}
