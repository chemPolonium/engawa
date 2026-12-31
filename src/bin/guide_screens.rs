//! Generate Chinese guide screenshots through the headless renderer.
//!
//! Usage:
//!   cargo run --release --bin guide_screens -- [--out-dir docs/images]
//!
//! Every screenshot drives the real `EngawaApp` through `HeadlessSession`
//! (no window), renders an off-screen frame, and writes it as PNG via ffmpeg.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use canvat::Key;
use engawa::fs_ops::{SearchHit, SearchOptions};
use engawa::headless::{HeadlessFrame, HeadlessSession};
use engawa::layout::PanelId;
use engawa::operation_plan::{
    ConfirmationPolicy, ConflictPolicy, FileOperationPlan, OperationKind,
};
use engawa::panels::{
    DirectoryView, FileSetPanel, OperationPlanPanel, SearchMode, SearchPanel, SearchView,
};
use engawa::workspace::PanelContent;

const FONT_HEIGHT: i32 = 24;

fn main() -> Result<(), String> {
    let mut out_dir = PathBuf::from("docs/images");
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--out-dir" => {
                out_dir = PathBuf::from(
                    args.next()
                        .ok_or_else(|| "--out-dir requires a path".to_string())?,
                );
            }
            other => return Err(format!("unknown argument: {other}")),
        }
    }
    std::fs::create_dir_all(&out_dir).map_err(|err| err.to_string())?;

    let main_base = setup_main();
    let compare_base = setup_compare();
    let tree_base = setup_tree();
    let plan_base = setup_plan();

    overview(&main_base, &out_dir.join("01-overview.png"))?;
    command_palette(&main_base, &out_dir.join("02-command-palette.png"))?;
    scheme_repl(&main_base, &out_dir.join("03-scheme-repl.png"))?;
    search_fileset(&main_base, &out_dir.join("04-search-fileset.png"))?;
    preview_properties(&main_base, &out_dir.join("05-preview-properties.png"))?;
    compare_text(&compare_base, &out_dir.join("06-compare.png"))?;
    compare_tree(&tree_base, &out_dir.join("07-compare-tree.png"))?;
    operation_plan(&plan_base, &out_dir.join("08-operation-plan.png"))?;

    let _ = std::fs::remove_dir_all(&main_base);
    let _ = std::fs::remove_dir_all(&compare_base);
    let _ = std::fs::remove_dir_all(&tree_base);
    let _ = std::fs::remove_dir_all(&plan_base);
    println!("screenshots written to {}", out_dir.display());
    Ok(())
}

fn fresh_dir(name: &str) -> PathBuf {
    let dir = PathBuf::from("target").join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn write(path: impl AsRef<Path>, text: &str) {
    let path = path.as_ref();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(path, text).unwrap();
}

fn setup_main() -> PathBuf {
    let base = fresh_dir("guide-main");
    write(
        base.join("notes.txt"),
        "Engawa Guide\n\nPress F3 to open the persistent Preview panel.\nSpace opens a quick preview of the cursor file.\n\nUse Ctrl+Shift+P for the command selector.\n",
    );
    write(
        base.join("todo.md"),
        "# TODO\n\n- try Compare\n- collect files into a File Set\n- define a Scheme command\n",
    );
    write(
        base.join("config.json"),
        "{\n  \"theme\": \"orange\",\n  \"preview\": \"follow\",\n  \"columns\": 3\n}\n",
    );
    write(
        base.join("README.md"),
        "# Project\n\nEngawa demo workspace for the Chinese usage guide.\n",
    );
    write(
        base.join("src").join("main.rs"),
        "fn main() {\n    println!(\"Engawa workspace\");\n}\n",
    );
    write(
        base.join("src").join("app.rs"),
        "// Engawa guide: a small source file for preview and compare demos.\npub fn status() -> &'static str {\n    \"ready\"\n}\n",
    );
    write(
        base.join("docs").join("readme.md"),
        "# Docs\n\nThe guide shows how to search, preview, compare, and collect files.\n",
    );
    write(
        base.join("archive").join("changelog.txt"),
        "v0.1 Compare panel\nv0.2 Properties panel\n",
    );
    base
}

fn setup_compare() -> PathBuf {
    let base = fresh_dir("guide-compare");
    write(
        base.join("before.txt"),
        "host = \"localhost\"\nport = 8080\nlevel = \"info\"\n",
    );
    write(
        base.join("after.txt"),
        "host = \"127.0.0.1\"\nport = 9090\nlevel = \"warn\"\n",
    );
    write(base.join("README.md"), "# Compare demo\n");
    write(base.join("settings.txt"), "mode = \"compare\"\n");
    base
}

fn setup_tree() -> PathBuf {
    let base = fresh_dir("guide-tree");
    write(base.join("v1").join("README.md"), "# Project v1\n");
    write(base.join("v2").join("LICENSE"), "MIT License\n");
    write(
        base.join("v1").join("src").join("app.rs"),
        "fn main() {\n    println!(\"v1\");\n}\n",
    );
    write(
        base.join("v2").join("src").join("app.rs"),
        "fn main() {\n    println!(\"version two\");\n}\n",
    );
    write(
        base.join("v1").join("src").join("util.rs"),
        "pub fn helper() -> bool {\n    true\n}\n",
    );
    write(
        base.join("v2").join("src").join("util.rs"),
        "pub fn helper() -> bool {\n    true\n}\n",
    );
    write(
        base.join("v1").join("src").join("old.rs"),
        "// old module\n",
    );
    write(base.join("v2").join("notes.md"), "# Notes\n");
    base
}

fn setup_plan() -> PathBuf {
    let base = fresh_dir("guide-plan");
    let draft = base.join("draft");
    let release = base.join("release");
    write(
        draft.join("app.rs"),
        "fn main() {\n    println!(\"new release\");\n}\n",
    );
    write(draft.join("notes.txt"), "Release notes\n- Compare panel\n");
    write(draft.join("todo.md"), "- polish\n- release\n");
    write(draft.join("icon.txt"), "icon bytes\n");
    write(
        release.join("app.rs"),
        "fn main() {\n    println!(\"old\");\n}\n",
    );
    write(release.join("notes.txt"), "Old notes\n");
    write(release.join("todo.md"), "- old task\n");
    for name in ["app.rs", "notes.txt", "todo.md"] {
        assert!(release.join(name).exists());
    }
    draft
}

fn new_session(width: u16, height: u16, base: &Path) -> HeadlessSession {
    let mut session = HeadlessSession::new(width, height, base);
    session.set_font_height(FONT_HEIGHT);
    session.set_pointer_overlay(false);
    session.set_hud("");
    session.tick(1);
    session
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
        .expect("workspace has a directory panel")
}

fn wait_until<F>(session: &mut HeadlessSession, predicate: F, message: &str) -> Result<(), String>
where
    F: Fn(&HeadlessSession) -> bool,
{
    for _ in 0..1200 {
        session.tick(1);
        if predicate(session) {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    Err(format!(
        "{message} (status: {}, snapshot: {})",
        session.status(),
        session.snapshot_json()
    ))
}

fn prepare_directory(
    session: &mut HeadlessSession,
    expected_entry: &str,
    detailed: bool,
) -> Result<PanelId, String> {
    let dir_panel = first_dir_panel(session);
    wait_until(
        session,
        |session| {
            session
                .app()
                .workspace_ref()
                .panel(dir_panel)
                .is_some_and(|panel| match &panel.content {
                    PanelContent::Directory(dir) => {
                        dir.entries.iter().any(|entry| entry.name == expected_entry)
                    }
                    _ => false,
                })
        },
        "directory did not load",
    )?;
    if detailed
        && let Some(PanelContent::Directory(dir)) = session
            .app_mut()
            .workspace_mut()
            .panel_mut(dir_panel)
            .map(|panel| &mut panel.content)
    {
        dir.set_view(DirectoryView::Detailed);
    }
    Ok(dir_panel)
}

fn select_entry(session: &mut HeadlessSession, dir_panel: PanelId, name: &str) {
    if let Some(PanelContent::Directory(dir)) = session
        .app_mut()
        .workspace_mut()
        .panel_mut(dir_panel)
        .map(|panel| &mut panel.content)
        && let Some(index) = dir.entries.iter().position(|entry| entry.name == name)
    {
        dir.click_row(index, false, false);
    }
}

fn wait_compare_loaded(session: &mut HeadlessSession, panel: PanelId) -> Result<(), String> {
    wait_until(
        session,
        |session| {
            session
                .app()
                .workspace_ref()
                .panel(panel)
                .is_some_and(|panel| match &panel.content {
                    PanelContent::Compare(compare) => !compare.loading,
                    _ => false,
                })
        },
        "compare panel did not finish",
    )
}

fn save_png(session: &mut HeadlessSession, path: &Path) -> Result<(), String> {
    session.set_pointer_overlay(false);
    session.set_hud("");
    session.tick(1);
    let frame = session.render_frame()?;
    write_png(&frame, path)
}

fn overview(base: &Path, path: &Path) -> Result<(), String> {
    let mut session = new_session(144, 36, base);
    let dir_panel = prepare_directory(&mut session, "notes.txt", true)?;
    select_entry(&mut session, dir_panel, "notes.txt");
    let right_col = session.app().workspace_ref().columns[1].id;
    {
        let workspace = session.app_mut().workspace_mut();
        workspace.columns[0].weight = 1.05;
        workspace.columns[1].weight = 1.0;
        workspace.add_preview_panel(Some(right_col), Some(dir_panel));
        workspace.focus_panel = Some(dir_panel);
        workspace.active_column = Some(workspace.columns[0].id);
        workspace.sync_preview_panels();
    }
    save_png(&mut session, path)
}

fn command_palette(base: &Path, path: &Path) -> Result<(), String> {
    let mut session = new_session(144, 36, base);
    let dir_panel = prepare_directory(&mut session, "notes.txt", true)?;
    select_entry(&mut session, dir_panel, "notes.txt");
    session.key_simple(Key::Char('p'), true, false, true);
    session.tick(1);
    save_png(&mut session, path)
}

fn scheme_repl(base: &Path, path: &Path) -> Result<(), String> {
    let mut session = new_session(144, 36, base);
    let dir_panel = prepare_directory(&mut session, "notes.txt", true)?;
    select_entry(&mut session, dir_panel, "notes.txt");
    let right_col = session.app().workspace_ref().columns[1].id;
    let repl_panel = {
        let workspace = session.app_mut().workspace_mut();
        workspace.columns[0].weight = 1.0;
        workspace.columns[1].weight = 1.05;
        let repl = workspace.add_repl_panel(Some(right_col));
        workspace.focus_panel = Some(repl);
        workspace.active_column = Some(right_col);
        workspace.focus_command = None;
        repl
    };
    session.tick(1);
    session.type_text("(displayln \"Engawa Scheme ready\")");
    session.key_simple(Key::Enter, false, false, false);
    wait_until(
        &mut session,
        |session| {
            session
                .app()
                .workspace_ref()
                .panel(repl_panel)
                .is_some_and(|panel| match &panel.content {
                    PanelContent::Repl(repl) => repl.output.text().contains("Engawa Scheme ready"),
                    _ => false,
                })
        },
        "REPL output did not arrive",
    )?;
    session.type_text("(displayln (map (lambda (x) (* x x)) '(1 2 3 4 5)))");
    session.key_simple(Key::Enter, false, false, false);
    wait_until(
        &mut session,
        |session| {
            session
                .app()
                .workspace_ref()
                .panel(repl_panel)
                .is_some_and(|panel| match &panel.content {
                    PanelContent::Repl(repl) => repl.output.text().contains("25"),
                    _ => false,
                })
        },
        "REPL result did not arrive",
    )?;
    session.type_text("(+ 10 20 30)");
    save_png(&mut session, path)
}

fn search_fileset(base: &Path, path: &Path) -> Result<(), String> {
    let mut session = new_session(164, 38, base);
    let dir_panel = prepare_directory(&mut session, "notes.txt", false)?;
    select_entry(&mut session, dir_panel, "notes.txt");
    let right_col = session.app().workspace_ref().columns[1].id;

    let note_path = base.join("notes.txt");
    let readme_path = base.join("docs").join("readme.md");
    let main_path = base.join("src").join("main.rs");
    let todo_path = base.join("todo.md");
    let hits = vec![
        SearchHit::content(note_path.clone(), 1, 1, "Engawa Guide".into(), Some(6)),
        SearchHit::content(
            note_path.clone(),
            3,
            1,
            "Engawa preview follows the cursor".into(),
            Some(6),
        ),
        SearchHit::content(
            readme_path.clone(),
            3,
            1,
            "Engawa guide searches file contents".into(),
            Some(6),
        ),
        SearchHit::content(
            main_path.clone(),
            2,
            15,
            "    println!(\"Engawa workspace\");".into(),
            Some(6),
        ),
        SearchHit::content(
            todo_path.clone(),
            2,
            1,
            "Engawa compare and File Set".into(),
            Some(6),
        ),
    ];
    let mut results = Vec::new();
    for hit in &hits {
        if !results.contains(&hit.path) {
            results.push(hit.path.clone());
        }
    }
    let mut search = SearchPanel::new(base.to_path_buf());
    search.mode = SearchMode::Content;
    search.options = SearchOptions::content_default();
    search.pattern = "Engawa".into();
    search.view = SearchView::Matches;
    search.done = true;
    search.scanned = 24;
    search.total = 24;
    search.results = results.clone();
    search.hits = hits;
    search.cursor = Some(note_path);
    search.cursor_hit = Some(0);
    search.rebuild();

    let mut file_set = FileSetPanel::new();
    file_set.paths = results;
    file_set.rebuild();
    file_set.set_cursor(1);

    let search_panel = {
        let workspace = session.app_mut().workspace_mut();
        workspace.columns[0].weight = 0.68;
        workspace.columns[1].weight = 1.7;
        let search_panel = workspace.add_panel(Some(right_col), PanelContent::Search(search));
        let file_set_panel = workspace.add_panel(Some(right_col), PanelContent::FileSet(file_set));
        workspace.set_column_panels_weights(right_col, &[26, 14]);
        workspace.focus_panel = Some(search_panel);
        workspace.active_column = Some(right_col);
        let _ = file_set_panel;
        search_panel
    };
    let _ = search_panel;
    save_png(&mut session, path)
}

fn preview_properties(base: &Path, path: &Path) -> Result<(), String> {
    let mut session = new_session(172, 38, base);
    let dir_panel = prepare_directory(&mut session, "notes.txt", false)?;
    select_entry(&mut session, dir_panel, "notes.txt");
    let right_col = session.app().workspace_ref().columns[1].id;
    let notes_path = base.join("notes.txt");
    {
        let workspace = session.app_mut().workspace_mut();
        let left_col = workspace.columns[0].id;
        workspace.columns[0].weight = 0.95;
        workspace.columns[1].weight = 1.0;
        workspace.add_preview_panel(Some(right_col), Some(dir_panel));
        let third_col = workspace.add_column();
        workspace.columns[2].weight = 0.95;
        let props = workspace.add_properties_panel(Some(third_col), vec![notes_path]);
        workspace.focus_panel = Some(props);
        workspace.active_column = Some(third_col);
        workspace.focus_command = None;
        workspace.sync_preview_panels();
        let _ = left_col;
    }
    save_png(&mut session, path)
}

fn compare_text(base: &Path, path: &Path) -> Result<(), String> {
    let mut session = new_session(150, 34, base);
    let dir_panel = prepare_directory(&mut session, "before.txt", false)?;
    select_entry(&mut session, dir_panel, "before.txt");
    let right_col = session.app().workspace_ref().columns[1].id;
    let before = base.join("before.txt");
    let after = base.join("after.txt");
    let compare_panel = {
        let workspace = session.app_mut().workspace_mut();
        workspace.columns[0].weight = 0.75;
        workspace.columns[1].weight = 1.45;
        let compare = workspace.add_compare_panel(Some(right_col), before, after);
        workspace.focus_panel = Some(compare);
        workspace.active_column = Some(right_col);
        workspace.focus_command = None;
        compare
    };
    wait_compare_loaded(&mut session, compare_panel)?;
    save_png(&mut session, path)
}

fn compare_tree(base: &Path, path: &Path) -> Result<(), String> {
    let mut session = new_session(150, 34, base);
    let _dir_panel = prepare_directory(&mut session, "v1", false)?;
    let right_col = session.app().workspace_ref().columns[1].id;
    let left = base.join("v1");
    let right = base.join("v2");
    let compare_panel = {
        let workspace = session.app_mut().workspace_mut();
        workspace.columns[0].weight = 0.65;
        workspace.columns[1].weight = 1.5;
        let compare = workspace.add_compare_panel(Some(right_col), left, right);
        workspace.focus_panel = Some(compare);
        workspace.active_column = Some(right_col);
        workspace.focus_command = None;
        compare
    };
    wait_compare_loaded(&mut session, compare_panel)?;
    if let Some(PanelContent::Compare(compare)) = session
        .app_mut()
        .workspace_mut()
        .panel_mut(compare_panel)
        .map(|panel| &mut panel.content)
        && let Some(index) = compare
            .entries
            .iter()
            .position(|entry| entry.relative.ends_with("app.rs"))
    {
        compare.set_cursor_entry(index);
    }
    save_png(&mut session, path)
}

fn operation_plan(draft_base: &Path, path: &Path) -> Result<(), String> {
    let mut session = new_session(168, 34, draft_base);
    let dir_panel = prepare_directory(&mut session, "app.rs", false)?;
    select_entry(&mut session, dir_panel, "app.rs");
    let release = draft_base
        .parent()
        .expect("draft has parent")
        .join("release");
    let sources = ["app.rs", "notes.txt", "todo.md", "icon.txt"]
        .iter()
        .map(|name| draft_base.join(name))
        .collect::<Vec<_>>();
    let plan = FileOperationPlan::transfer(
        OperationKind::Copy,
        sources,
        release,
        ConflictPolicy::Ask,
        ConfirmationPolicy::Never,
        "4 selected item(s)".into(),
        None,
    )
    .map_err(|err| err.to_string())?;
    let mut panel = OperationPlanPanel::new(plan);
    panel.set_cursor(0);
    panel.toggle_overwrite()?;
    panel.set_cursor(1);
    panel.toggle_skip()?;
    panel.set_cursor(2);
    let right_col = session.app().workspace_ref().columns[1].id;
    {
        let workspace = session.app_mut().workspace_mut();
        workspace.columns[0].weight = 0.62;
        workspace.columns[1].weight = 1.7;
        let id = workspace.add_panel(Some(right_col), PanelContent::OperationPlan(panel));
        workspace.focus_panel = Some(id);
        workspace.active_column = Some(right_col);
        workspace.focus_command = None;
    }
    save_png(&mut session, path)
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
        stdin
            .write_all(&frame.rgba)
            .map_err(|err| format!("write screenshot frame: {err}"))?;
    }
    let status = encoder
        .wait()
        .map_err(|err| format!("wait ffmpeg for screenshot: {err}"))?;
    if !status.success() {
        return Err(format!("ffmpeg screenshot exited with {status}"));
    }
    Ok(())
}
