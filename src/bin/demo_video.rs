//! Headless demo video generator.
//!
//! Usage:
//!   cargo run --release --bin demo_video -- [--out demo/engawa-demo.mp4] [--fps 24]
//!
//! The demo drives the real `EngawaApp` event loop without a window, renders
//! each frame through Canvat's off-screen renderer, overlays a mouse/keyboard
//! HUD, and pipes raw RGBA frames to `ffmpeg`.

use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use canvat::{Key, MouseButton};
use engawa::headless::{HeadlessFrame, HeadlessSession};
use engawa::layout::PanelId;
use engawa::workspace::PanelContent;

fn main() -> Result<(), String> {
    let mut out = PathBuf::from("demo/engawa-demo.mp4");
    let mut fps = 24u32;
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
            "--fps" => {
                fps = args
                    .next()
                    .ok_or_else(|| "--fps requires a number".to_string())?
                    .parse()
                    .map_err(|_| "invalid --fps".to_string())?;
            }
            "--smoke" => smoke = true,
            other => return Err(format!("unknown argument: {other}")),
        }
    }

    let base = std::env::temp_dir().join("engawa-demo");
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
            "22",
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

    let emit = |session: &mut HeadlessSession,
                stdin: &mut dyn Write,
                frames: usize|
     -> Result<(), String> {
        for _ in 0..frames {
            session.tick(1);
            let frame = session.render_frame()?;
            write_frame(stdin, &frame)?;
        }
        Ok(())
    };

    // Intro on the initial directory panel.
    emit(&mut session, &mut stdin, 18)?;

    let dir_panel = first_dir_panel(&session);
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
    emit(&mut session, &mut stdin, 10)?;
    session.mouse_down(MouseButton::Left, notes.0, notes.1);
    emit(&mut session, &mut stdin, 3)?;
    session.mouse_up(MouseButton::Left, notes.0, notes.1);
    emit(&mut session, &mut stdin, 12)?;

    // Space quick preview opens an Output panel.
    session.key_simple(Key::Char(' '), false, false, false);
    emit(&mut session, &mut stdin, 26)?;
    session.set_hud("Ctrl+W closes preview");
    emit(&mut session, &mut stdin, 10)?;
    session.key_simple(Key::Char('w'), true, false, false);
    emit(&mut session, &mut stdin, 14)?;

    // Inline rename overlay via F2.
    session.set_hud("F2 inline rename");
    emit(&mut session, &mut stdin, 8)?;
    session.key_simple(Key::F(2), false, false, false);
    emit(&mut session, &mut stdin, 14)?;
    session.key_simple(Key::Char('a'), true, false, false);
    for ch in "notes-demo.txt".chars() {
        session.key_simple(Key::Char(ch), false, false, false);
        emit(&mut session, &mut stdin, 2)?;
    }
    emit(&mut session, &mut stdin, 8)?;
    session.key_simple(Key::Enter, false, false, false);
    emit(&mut session, &mut stdin, 18)?;

    // Drag main.rs onto the empty right column: open an editor there.
    let main_cell = entry_cell(&session, dir_panel, "main.rs")?;
    let current = (panel_geom.content.x + 8, panel_geom.content.y + 8);
    animate_move(&mut session, &mut stdin, current, main_cell, 8)?;
    emit(&mut session, &mut stdin, 8)?;
    let right = layout.columns[1].body;
    let target = (right.x + right.w / 2, right.y + right.h / 2);
    session.mouse_down(MouseButton::Left, main_cell.0, main_cell.1);
    emit(&mut session, &mut stdin, 4)?;
    animate_drag(&mut session, &mut stdin, main_cell, target, 16)?;
    emit(&mut session, &mut stdin, 6)?;
    session.mouse_up(MouseButton::Left, target.0, target.1);
    emit(&mut session, &mut stdin, 30)?;
    session.set_hud("Drag into an empty column = open there");
    emit(&mut session, &mut stdin, 20)?;
    session.set_hud("Headless demo complete");
    emit(&mut session, &mut stdin, 24)?;

    drop(stdin);
    let status = encoder
        .wait()
        .map_err(|err| format!("wait ffmpeg: {err}"))?;
    if !status.success() {
        return Err(format!("ffmpeg exited with {status}"));
    }
    let _ = std::fs::remove_dir_all(&base);
    println!("wrote {}", out.display());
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
    let grid_row = dir
        .buffer
        .line(1)
        .ok_or_else(|| "directory grid row missing".to_string())?;
    let column = grid_row
        .find(name)
        .ok_or_else(|| format!("entry {name} not found in grid row: {grid_row:?}"))?
        as u16;
    Ok((geom.content.x + column, geom.content.y + path_rows))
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
