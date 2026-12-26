#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use canvat::{Theme, WindowConfig, run_window_with};
use engawa::EngawaApp;

fn main() -> canvat::Result<()> {
    let theme = Theme::orange();
    let cfg = WindowConfig::new("Engawa", 120, 36)
        .borderless(true)
        .min_size(60, 16)
        .tick_rate(std::time::Duration::from_millis(80))
        .background(theme.palette.background);
    run_window_with(EngawaApp::new(), cfg)
}
