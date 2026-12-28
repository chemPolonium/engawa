//! Headless demo video generator.
//!
//! Usage:
//!   cargo run --release --bin demo_video -- [--out demo/engawa-demo.mp4] [--fps 24]
//!       [--font-height 32] [--crf 13] [--screenshot demo/engawa-screenshot.png]
//!       [--webp demo/engawa-demo.webp]
//!
//! The demo drives the real `EngawaApp` event loop without a window, renders
//! each frame through Canvat's off-screen renderer, overlays a mouse/keyboard
//! HUD, and pipes raw RGBA frames to `ffmpeg`. It also saves a clean PNG
//! screenshot of the final three-column state and a web-friendly animated WebP
//! that GitHub renders inline as an image in README files.

use std::collections::BTreeSet;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use canvat::{Key, MouseButton, Rect, char_width};
use engawa::commands::parse_command_tokens;
use engawa::headless::{HeadlessFrame, HeadlessSession};
use engawa::layout::{ColumnId, PanelId};
use engawa::workspace::{CommandTarget, PanelContent};

fn main() -> Result<(), String> {
    let mut out = PathBuf::from("demo/engawa-demo.mp4");
    let mut webp = PathBuf::from("demo/engawa-demo.webp");
    let mut screenshot = PathBuf::from("demo/engawa-screenshot.png");
    let mut fps = 24u32;
    let mut font_height = 32i32;
    let mut crf = 13u32;
    let mut smoke = false;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--out" => {
                out = PathBuf::from(
                    args.next()
                        .ok_or_else(|| "--out requires a path".to_string())?,
                );
            }
            "--screenshot" => {
                screenshot = PathBuf::from(
                    args.next()
                        .ok_or_else(|| "--screenshot requires a path".to_string())?,
                );
            }
            "--webp" => {
                webp = PathBuf::from(
                    args.next()
                        .ok_or_else(|| "--webp requires a path".to_string())?,
                );
            }
            "--fps" => {
                fps = args
                    .next()
                    .ok_or_else(|| "--fps requires a number".to_string())?
                    .parse()
                    .map_err(|_| "invalid --fps".to_string())?;
            }
            "--font-height" => {
                font_height = args
                    .next()
                    .ok_or_else(|| "--font-height requires a number".to_string())?
                    .parse()
                    .map_err(|_| "invalid --font-height".to_string())?;
            }
            "--crf" => {
                crf = args
                    .next()
                    .ok_or_else(|| "--crf requires a number".to_string())?
                    .parse()
                    .map_err(|_| "invalid --crf".to_string())?;
            }
            "--smoke" => smoke = true,
            other => return Err(format!("unknown argument: {other}")),
        }
    }

    // Use a short work-relative demo directory so screenshots and frames never
    // show any user-specific filesystem paths.
    let base = PathBuf::from("target").join("engawa-demo");
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(base.join("docs")).unwrap();
    std::fs::write(
        base.join("notes.txt"),
        "Engawa headless demo\n\nThis file is opened with Space quick-look.\nAnd renamed inline with F2.\n",
    )
    .unwrap();
    std::fs::write(
        base.join("main.rs"),
        "fn main() {\n    println!(\"dragged into an editor!\");\n}\n",
    )
    .unwrap();
    std::fs::write(base.join(".gitignore"), "target/\n").unwrap();
    std::fs::write(base.join("docs").join("readme.md"), "# docs\n").unwrap();

    let width = 140;
    let height = 38;
    let mut session = HeadlessSession::new(width, height, &base);
    session.set_font_height(font_height);
    session.tick(1);

    if smoke {
        let frame = session.render_frame()?;
        let smoke_out = out.with_extension("ppm");
        if let Some(parent) = smoke_out.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        frame
            .write_ppm(&smoke_out)
            .map_err(|err| format!("write smoke frame: {err}"))?;
        println!(
            "smoke frame {}x{} saved to {} (status: {})",
            frame.width,
            frame.height,
            smoke_out.display(),
            session.status()
        );
        let _ = std::fs::remove_dir_all(&base);
        return Ok(());
    }

    if let Some(parent) = out.parent() {
        std::fs::create_dir_all(parent).map_err(|err| err.to_string())?;
    }

    // Render the first frame before spawning ffmpeg so the exact pixel size is
    // known for its rawvideo input.
    session.set_hud("Engawa · headless demo");
    let first = {
        session.tick(1);
        session.render_frame()?
    };
    let mut encoder = Command::new("ffmpeg")
        .args([
            "-y",
            "-loglevel",
            "error",
            "-f",
            "rawvideo",
            "-pix_fmt",
            "rgba",
            "-s",
            &format!("{}x{}", first.width, first.height),
            "-r",
            &fps.to_string(),
            "-i",
            "-",
            "-an",
            "-c:v",
            "libx264",
            "-preset",
            "veryfast",
            "-crf",
            &crf.to_string(),
            "-pix_fmt",
            "yuv420p",
            "-movflags",
            "+faststart",
        ])
        .arg(&out)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .spawn()
        .map_err(|err| format!("spawn ffmpeg: {err}"))?;
    let mut stdin = encoder
        .stdin
        .take()
        .ok_or_else(|| "ffmpeg stdin unavailable".to_string())?;
    write_frame(&mut stdin, &first)?;

    // Wait for the background directory load, then show the initial layout.
    let dir_panel = first_dir_panel(&session);
    render_until(
        &mut session,
        &mut stdin,
        120,
        |session| directory_has_entry(session, dir_panel, "notes.txt"),
        "initial directory did not load",
    )?;
    render_frames(&mut session, &mut stdin, 18)?;

    let layout = session
        .app()
        .workspace_ref()
        .layout(session.width(), session.height(), 0);
    let panel_geom = layout
        .panel(dir_panel)
        .ok_or_else(|| "demo dir panel geometry missing".to_string())?;
    let notes = entry_cell(&session, dir_panel, "notes.txt")?;
    let start = (panel_geom.content.x + 4, panel_geom.content.y + 5);
    animate_move(&mut session, &mut stdin, start, notes, 10)?;
    session.set_hud("Mouse hover: notes.txt");
    render_frames(&mut session, &mut stdin, 10)?;
    session.mouse_down(MouseButton::Left, notes.0, notes.1);
    render_frames(&mut session, &mut stdin, 3)?;
    session.mouse_up(MouseButton::Left, notes.0, notes.1);
    render_frames(&mut session, &mut stdin, 12)?;

    // Space quick preview opens an Output panel.
    session.key_simple(Key::Char(' '), false, false, false);
    render_frames(&mut session, &mut stdin, 26)?;
    session.set_hud("Ctrl+W closes preview");
    render_frames(&mut session, &mut stdin, 10)?;
    session.key_simple(Key::Char('w'), true, false, false);
    render_frames(&mut session, &mut stdin, 14)?;

    // Inline rename overlay via F2.
    session.set_hud("F2 inline rename");
    render_frames(&mut session, &mut stdin, 8)?;
    session.key_simple(Key::F(2), false, false, false);
    render_frames(&mut session, &mut stdin, 14)?;
    session.key_simple(Key::Char('a'), true, false, false);
    type_animated(&mut session, &mut stdin, "notes-demo.txt", 2)?;
    render_frames(&mut session, &mut stdin, 8)?;
    session.key_simple(Key::Enter, false, false, false);
    render_frames(&mut session, &mut stdin, 18)?;

    // Toggle the directory panel between compact columns and detailed list
    // while the column is still wide enough for full detail rows.
    let view_cell = panel_command_cell(&session, dir_panel, "view")?;
    let current = session.pointer_cell();
    animate_move(&mut session, &mut stdin, current, view_cell, 10)?;
    session.set_hud("Click `view`: switch to detailed list");
    render_frames(&mut session, &mut stdin, 8)?;
    click_at(&mut session, MouseButton::Left, view_cell, &mut stdin, 3)?;
    render_until(
        &mut session,
        &mut stdin,
        40,
        |session| snapshot_contains(session, "detailed list"),
        "view did not switch to detailed list",
    )?;
    session.set_hud("Detailed list view");
    render_frames(&mut session, &mut stdin, 22)?;
    click_at(&mut session, MouseButton::Left, view_cell, &mut stdin, 3)?;
    render_until(
        &mut session,
        &mut stdin,
        40,
        |session| snapshot_contains(session, "compact columns"),
        "view did not switch back to compact columns",
    )?;
    session.set_hud("Back to compact columns");
    render_frames(&mut session, &mut stdin, 18)?;

    // Click the global `col` command to add a column.
    let col_cell = global_command_cell(&session, "col")?;
    let current = session.pointer_cell();
    animate_move(&mut session, &mut stdin, current, col_cell, 10)?;
    session.set_hud("Click `col` to add a new column");
    render_frames(&mut session, &mut stdin, 8)?;
    click_at(&mut session, MouseButton::Left, col_cell, &mut stdin, 3)?;
    render_until(
        &mut session,
        &mut stdin,
        60,
        |session| session.app().workspace_ref().columns.len() >= 3,
        "new column did not appear",
    )?;
    session.set_hud("New column added");
    render_frames(&mut session, &mut stdin, 18)?;

    // Open a REPL panel in the new third column by clicking its `repl` token.
    let repl_col_index = 2usize;
    let repl_col = session.app().workspace_ref().columns[repl_col_index].id;
    let repl_cell = column_command_cell(&session, repl_col, "repl")?;
    let current = session.pointer_cell();
    animate_move(&mut session, &mut stdin, current, repl_cell, 10)?;
    session.set_hud("Click `repl` in the column menu");
    render_frames(&mut session, &mut stdin, 8)?;
    click_at(&mut session, MouseButton::Left, repl_cell, &mut stdin, 3)?;
    render_until(
        &mut session,
        &mut stdin,
        60,
        |session| find_repl_panel(session).is_some(),
        "REPL panel did not open",
    )?;
    session.set_hud("REPL panel opened");
    render_frames(&mut session, &mut stdin, 16)?;

    // Define a Scheme command in the REPL.
    let define_code = "(define (hello) (displayln \"hello engawa\"))";
    session.set_hud("Type a Scheme command in the REPL");
    render_frames(&mut session, &mut stdin, 8)?;
    type_animated(&mut session, &mut stdin, define_code, 1)?;
    session.set_hud("Enter: evaluate definition");
    session.key_simple(Key::Enter, false, false, false);
    render_until(
        &mut session,
        &mut stdin,
        120,
        |session| session.app().is_command_defined("hello"),
        "hello command was not defined",
    )?;
    session.set_hud("`hello` is now a Scheme command");
    render_frames(&mut session, &mut stdin, 18)?;

    // Edit the directory panel command bar in EDIT mode and append `hello`.
    session.key_simple(Key::Char('e'), true, false, false);
    render_frames(&mut session, &mut stdin, 8)?;
    let up_cell = panel_command_cell(&session, dir_panel, "up")?;
    let current = session.pointer_cell();
    animate_move(&mut session, &mut stdin, current, up_cell, 10)?;
    session.set_hud("Click a panel command bar in EDIT mode");
    render_frames(&mut session, &mut stdin, 8)?;
    click_at(&mut session, MouseButton::Left, up_cell, &mut stdin, 3)?;
    session.key_simple(Key::End, false, false, false);
    type_animated(&mut session, &mut stdin, " hello", 2)?;
    session.set_hud("Fuzzy completion suggests `hello`");
    render_frames(&mut session, &mut stdin, 12)?;

    // Switch back to USE mode by clicking the mode button, then click `hello`.
    let mode_button = session
        .app()
        .workspace_ref()
        .layout(session.width(), session.height(), 0)
        .mode_button;
    let mode_cell = (mode_button.x + 2, mode_button.y);
    let current = session.pointer_cell();
    animate_move(&mut session, &mut stdin, current, mode_cell, 8)?;
    session.set_hud("Click USE mode");
    render_frames(&mut session, &mut stdin, 6)?;
    click_at(&mut session, MouseButton::Left, mode_cell, &mut stdin, 3)?;
    render_until(
        &mut session,
        &mut stdin,
        40,
        |session| session.snapshot_json().contains("\"mode\":\"use\""),
        "mode button did not switch to USE",
    )?;
    render_frames(&mut session, &mut stdin, 10)?;

    let hello_cell = panel_command_cell(&session, dir_panel, "hello")?;
    let current = session.pointer_cell();
    animate_move(&mut session, &mut stdin, current, hello_cell, 10)?;
    session.set_hud("Click `hello` in the panel menu");
    render_frames(&mut session, &mut stdin, 8)?;
    click_at(&mut session, MouseButton::Left, hello_cell, &mut stdin, 3)?;
    render_until(
        &mut session,
        &mut stdin,
        60,
        |session| repl_output_has_line(session, "hello engawa"),
        "hello command did not print output",
    )?;
    session.set_hud("Scheme command output: hello engawa");
    render_frames(&mut session, &mut stdin, 24)?;

    // Drag the REPL panel by its grip from the third column to the middle column.
    let repl_panel = find_repl_panel(&session).ok_or_else(|| "REPL panel missing".to_string())?;
    let layout = session
        .app()
        .workspace_ref()
        .layout(session.width(), session.height(), 0);
    let repl_geom = layout
        .panel(repl_panel)
        .ok_or_else(|| "REPL geometry missing".to_string())?;
    let grip = (repl_geom.grip.x, repl_geom.grip.y);
    let current = session.pointer_cell();
    animate_move(&mut session, &mut stdin, current, grip, 12)?;
    session.set_hud("Drag the REPL panel grip to the middle column");
    render_frames(&mut session, &mut stdin, 8)?;
    session.mouse_down(MouseButton::Left, grip.0, grip.1);
    render_frames(&mut session, &mut stdin, 4)?;
    let middle = layout.columns[1].body;
    let target = (middle.x + middle.w / 2, middle.y + middle.h / 2);
    animate_drag(&mut session, &mut stdin, grip, target, 16)?;
    render_frames(&mut session, &mut stdin, 6)?;
    session.mouse_up(MouseButton::Left, target.0, target.1);
    render_until(
        &mut session,
        &mut stdin,
        60,
        |session| {
            session
                .app()
                .workspace_ref()
                .panel_location(repl_panel)
                .is_some_and(|(column, _)| column == 1)
        },
        "panel drag did not move the REPL to the middle column",
    )?;
    session.set_hud("Panel moved to another column");
    render_frames(&mut session, &mut stdin, 24)?;

    // Drag main.rs onto the now-empty third column: open an editor there.
    let main_cell = entry_cell(&session, dir_panel, "main.rs")?;
    let current = session.pointer_cell();
    animate_move(&mut session, &mut stdin, current, main_cell, 24)?;
    session.set_hud("Drag main.rs onto an empty column");
    render_frames(&mut session, &mut stdin, 8)?;
    let layout = session
        .app()
        .workspace_ref()
        .layout(session.width(), session.height(), 0);
    let right = layout.columns[2].body;
    let target = (right.x + right.w / 2, right.y + right.h / 2);
    session.mouse_down(MouseButton::Left, main_cell.0, main_cell.1);
    render_frames(&mut session, &mut stdin, 4)?;
    animate_drag(&mut session, &mut stdin, main_cell, target, 16)?;
    render_frames(&mut session, &mut stdin, 6)?;
    session.mouse_up(MouseButton::Left, target.0, target.1);
    render_until(
        &mut session,
        &mut stdin,
        60,
        |session| {
            session
                .app()
                .workspace_ref()
                .columns
                .iter()
                .flat_map(|column| column.panels.iter())
                .any(|panel| {
                    matches!(
                        &panel.content,
                        PanelContent::Editor(editor)
                            if editor.path.as_deref().and_then(|path| path.file_name()).is_some_and(|name| name == "main.rs")
                    )
                })
        },
        "file drag did not open main.rs in an editor",
    )?;
    session.set_hud("Dropped on an empty column: opened here");
    render_frames(&mut session, &mut stdin, 26)?;

    // Save a clean screenshot of the final three-column state (no HUD/pointer).
    session.set_pointer_overlay(false);
    session.set_hud("");
    session.tick(1);
    let screenshot_frame = session.render_frame()?;
    write_frame(&mut stdin, &screenshot_frame)?;
    write_png(&screenshot_frame, &screenshot)?;
    session.set_pointer_overlay(true);

    session.set_hud("Headless demo complete");
    render_frames(&mut session, &mut stdin, 30)?;

    drop(stdin);
    let status = encoder
        .wait()
        .map_err(|err| format!("wait ffmpeg: {err}"))?;
    if !status.success() {
        return Err(format!("ffmpeg exited with {status}"));
    }
    write_webp(&out, &webp)?;
    let _ = std::fs::remove_dir_all(&base);
    println!(
        "wrote {}, {}, and {}",
        out.display(),
        webp.display(),
        screenshot.display()
    );
    Ok(())
}

/// Encode a GitHub-friendly animated WebP from the MP4. GitHub renders WebP
/// images inline in READMEs, while a relative MP4 link cannot autoplay.
fn write_webp(source: &Path, path: &Path) -> Result<(), String> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent).map_err(|err| err.to_string())?;
    }
    let status = Command::new("ffmpeg")
        .args(["-y", "-loglevel", "error", "-i"])
        .arg(source)
        .args([
            "-vf",
            "fps=15,scale=1600:-1:flags=lanczos",
            "-c:v",
            "libwebp_anim",
            "-loop",
            "0",
            "-q:v",
            "80",
            "-preset",
            "picture",
        ])
        .arg(path)
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .status()
        .map_err(|err| format!("run ffmpeg for WebP: {err}"))?;
    if !status.success() {
        return Err(format!("ffmpeg WebP exited with {status}"));
    }
    Ok(())
}

fn write_png(frame: &HeadlessFrame, path: &Path) -> Result<(), String> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent).map_err(|err| err.to_string())?;
    }
    let mut encoder = Command::new("ffmpeg")
        .args([
            "-y",
            "-loglevel",
            "error",
            "-f",
            "rawvideo",
            "-pix_fmt",
            "rgba",
            "-s",
            &format!("{}x{}", frame.width, frame.height),
            "-i",
            "-",
            "-frames:v",
            "1",
            "-update",
            "1",
        ])
        .arg(path)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .spawn()
        .map_err(|err| format!("spawn ffmpeg for screenshot: {err}"))?;
    {
        let mut stdin = encoder
            .stdin
            .take()
            .ok_or_else(|| "ffmpeg screenshot stdin unavailable".to_string())?;
        write_frame(&mut stdin, frame)?;
    }
    let status = encoder
        .wait()
        .map_err(|err| format!("wait ffmpeg for screenshot: {err}"))?;
    if !status.success() {
        return Err(format!("ffmpeg screenshot exited with {status}"));
    }
    Ok(())
}

fn write_frame(writer: &mut dyn Write, frame: &HeadlessFrame) -> Result<(), String> {
    writer
        .write_all(&frame.rgba)
        .map_err(|err| format!("write frame: {err}"))
}

fn first_dir_panel(session: &HeadlessSession) -> PanelId {
    session
        .app()
        .workspace_ref()
        .columns
        .iter()
        .flat_map(|column| column.panels.iter())
        .find(|panel| matches!(panel.content, PanelContent::Directory(_)))
        .map(|panel| panel.id)
        .expect("demo workspace has a directory panel")
}

fn directory_has_entry(session: &HeadlessSession, panel_id: PanelId, name: &str) -> bool {
    session
        .app()
        .workspace_ref()
        .panel(panel_id)
        .is_some_and(|panel| match &panel.content {
            PanelContent::Directory(dir) => dir.entries.iter().any(|entry| entry.name == name),
            _ => false,
        })
}

fn entry_cell(
    session: &HeadlessSession,
    panel_id: PanelId,
    name: &str,
) -> Result<(u16, u16), String> {
    let app = session.app();
    let workspace = app.workspace_ref();
    let layout = workspace.layout(session.width(), session.height(), 0);
    let geom = layout
        .panel(panel_id)
        .ok_or_else(|| format!("panel {panel_id:?} geometry missing"))?;
    let panel = workspace
        .panel(panel_id)
        .ok_or_else(|| "demo dir panel missing".to_string())?;
    let PanelContent::Directory(dir) = &panel.content else {
        return Err("demo panel is not a directory".into());
    };
    let text_w = geom.content.w.saturating_sub(1).max(1) as usize;
    let path_chars = dir.path.display().to_string().chars().count();
    let path_rows = path_chars.div_ceil(text_w).max(1) as u16;
    for line_index in 1..dir.buffer.line_count() {
        let Some(grid_row) = dir.buffer.line(line_index) else {
            continue;
        };
        if let Some(column) = find_entry_column(grid_row, name) {
            let row_offset = (line_index - 1) as u16;
            return Ok((
                geom.content.x + column,
                geom.content.y + path_rows + row_offset,
            ));
        }
    }
    Err(format!("entry {name} not found in directory grid"))
}

fn find_entry_column(row: &str, name: &str) -> Option<u16> {
    let mut offset = 0usize;
    while let Some(found) = row[offset..].find(name) {
        let byte = offset + found;
        let end = byte + name.len();
        let before_ok = row[..byte]
            .chars()
            .next_back()
            .is_none_or(|ch| ch.is_whitespace());
        let after_ok = row[end..]
            .chars()
            .next()
            .is_none_or(|ch| ch.is_whitespace());
        if before_ok && after_ok {
            return Some(row[..byte].chars().count() as u16);
        }
        offset = end;
        if offset >= row.len() {
            break;
        }
    }
    None
}

fn render_frames(
    session: &mut HeadlessSession,
    stdin: &mut dyn Write,
    frames: usize,
) -> Result<(), String> {
    for _ in 0..frames {
        session.tick(1);
        let frame = session.render_frame()?;
        write_frame(stdin, &frame)?;
    }
    Ok(())
}

fn render_until<F>(
    session: &mut HeadlessSession,
    stdin: &mut dyn Write,
    max_frames: usize,
    predicate: F,
    message: &str,
) -> Result<(), String>
where
    F: Fn(&HeadlessSession) -> bool,
{
    for _ in 0..max_frames {
        session.tick(1);
        let frame = session.render_frame()?;
        write_frame(stdin, &frame)?;
        if predicate(session) {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(3));
    }
    Err(format!(
        "{message} (status: {}, snapshot: {})",
        session.status(),
        session.snapshot_json()
    ))
}

fn type_animated(
    session: &mut HeadlessSession,
    stdin: &mut dyn Write,
    text: &str,
    frames_per_char: usize,
) -> Result<(), String> {
    for ch in text.chars() {
        session.key_simple(Key::Char(ch), false, false, false);
        render_frames(session, stdin, frames_per_char.max(1))?;
    }
    Ok(())
}

fn click_at(
    session: &mut HeadlessSession,
    button: MouseButton,
    cell: (u16, u16),
    stdin: &mut dyn Write,
    hold_frames: usize,
) -> Result<(), String> {
    session.mouse_down(button, cell.0, cell.1);
    render_frames(session, stdin, hold_frames)?;
    session.mouse_up(button, cell.0, cell.1);
    render_frames(session, stdin, 2)?;
    Ok(())
}

fn global_command_cell(session: &HeadlessSession, name: &str) -> Result<(u16, u16), String> {
    command_cell(session, CommandTarget::Global, name)
}

fn column_command_cell(
    session: &HeadlessSession,
    column: ColumnId,
    name: &str,
) -> Result<(u16, u16), String> {
    command_cell(session, CommandTarget::Column(column), name)
}

fn panel_command_cell(
    session: &HeadlessSession,
    panel: PanelId,
    name: &str,
) -> Result<(u16, u16), String> {
    command_cell(session, CommandTarget::Panel(panel), name)
}

fn command_cell(
    session: &HeadlessSession,
    target: CommandTarget,
    name: &str,
) -> Result<(u16, u16), String> {
    let workspace = session.app().workspace_ref();
    let layout = workspace.layout(session.width(), session.height(), 0);
    let (buffer, prefix, rect): (&engawa::buffer::LogicalBuffer, String, Rect) = match target {
        CommandTarget::Global => (&workspace.global_command, String::new(), layout.global_bar),
        CommandTarget::Column(id) => {
            let column = workspace
                .column(id)
                .ok_or_else(|| format!("column {id:?} missing"))?;
            let geom = layout
                .column(id)
                .ok_or_else(|| format!("column {id:?} geometry missing"))?;
            (&column.command, String::new(), geom.command_bar)
        }
        CommandTarget::Panel(id) => {
            let panel = workspace
                .panel(id)
                .ok_or_else(|| format!("panel {id:?} missing"))?;
            let geom = layout
                .panel(id)
                .ok_or_else(|| format!("panel {id:?} geometry missing"))?;
            (&panel.command, panel.title(), geom.command_bar)
        }
    };
    let text = buffer.text();
    let empty = BTreeSet::new();
    let tokens = parse_command_tokens(text, &empty);
    let token = tokens
        .iter()
        .find(|token| token.name == name)
        .ok_or_else(|| format!("command `{name}` not found in command bar {text:?}"))?;
    let mut chars: Vec<char> = prefix.chars().collect();
    let prefix_len = chars.len();
    let mut command_offset = prefix_len;
    if prefix_len > 0 && !text.is_empty() && !prefix.ends_with(char::is_whitespace) {
        chars.push(' ');
        command_offset = chars.len();
    }
    chars.extend(text.chars());
    let rows = wrapped_rows(&chars, rect.w as usize);
    let target_char = command_offset + token.start;
    for (row, (start, end)) in rows.iter().enumerate() {
        if target_char >= *start && target_char < *end && (row as u16) < rect.h {
            let column = chars[*start..target_char]
                .iter()
                .map(|ch| char_width(*ch).max(1))
                .fold(0u16, u16::saturating_add);
            if column < rect.w {
                return Ok((rect.x + column, rect.y + row as u16));
            }
        }
    }
    Err(format!("command `{name}` is not visible in its bar"))
}

fn wrapped_rows(chars: &[char], width: usize) -> Vec<(usize, usize)> {
    if chars.is_empty() {
        return vec![(0, 0)];
    }
    let width = width.max(1);
    let mut rows = Vec::new();
    let mut start = 0usize;
    let mut column = 0usize;
    for (idx, ch) in chars.iter().enumerate() {
        if *ch == '\n' {
            rows.push((start, idx));
            start = idx + 1;
            column = 0;
            continue;
        }
        let w = char_width(*ch).max(1) as usize;
        if column > 0 && column + w > width {
            rows.push((start, idx));
            start = idx;
            column = 0;
        }
        column += w;
    }
    rows.push((start, chars.len()));
    rows
}

fn find_repl_panel(session: &HeadlessSession) -> Option<PanelId> {
    session
        .app()
        .workspace_ref()
        .columns
        .iter()
        .flat_map(|column| column.panels.iter())
        .find(|panel| matches!(panel.content, PanelContent::Repl(_)))
        .map(|panel| panel.id)
}

fn repl_output_has_line(session: &HeadlessSession, needle: &str) -> bool {
    session
        .app()
        .workspace_ref()
        .columns
        .iter()
        .flat_map(|column| column.panels.iter())
        .any(|panel| match &panel.content {
            PanelContent::Repl(repl) => {
                repl.output.text().lines().any(|line| line.contains(needle))
            }
            _ => false,
        })
}

fn snapshot_contains(session: &HeadlessSession, needle: &str) -> bool {
    session.snapshot_json().contains(needle)
}

fn animate_move(
    session: &mut HeadlessSession,
    stdin: &mut dyn Write,
    from: (u16, u16),
    to: (u16, u16),
    steps: usize,
) -> Result<(), String> {
    for step in 1..=steps {
        let t = step as f32 / steps as f32;
        let x = (f32::from(from.0) + (f32::from(to.0) - f32::from(from.0)) * t).round() as u16;
        let y = (f32::from(from.1) + (f32::from(to.1) - f32::from(from.1)) * t).round() as u16;
        session.mouse_move(x, y);
        session.tick(1);
        let frame = session.render_frame()?;
        write_frame(stdin, &frame)?;
    }
    Ok(())
}

fn animate_drag(
    session: &mut HeadlessSession,
    stdin: &mut dyn Write,
    from: (u16, u16),
    to: (u16, u16),
    steps: usize,
) -> Result<(), String> {
    for step in 1..=steps {
        let t = step as f32 / steps as f32;
        let x = (f32::from(from.0) + (f32::from(to.0) - f32::from(from.0)) * t).round() as u16;
        let y = (f32::from(from.1) + (f32::from(to.1) - f32::from(from.1)) * t).round() as u16;
        session.mouse_move(x, y);
        session.tick(1);
        let frame = session.render_frame()?;
        write_frame(stdin, &frame)?;
    }
    Ok(())
}
