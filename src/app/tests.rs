use super::*;
use canvat::Buffer;

#[test]
fn initial_workspace_layout_has_two_columns_and_directory_only_on_left() {
    let app = EngawaApp::new();
    assert_eq!(app.workspace.columns.len(), 2);
    assert!(!app.workspace.columns[0].panels.is_empty());
    assert!(matches!(
        app.workspace.columns[0].panels[0].content,
        PanelContent::Directory(_)
    ));
    assert!(app.workspace.columns[1].panels.is_empty());
}

#[test]
fn modal_covers_underlying_column_divider_rules() {
    let mut app = EngawaApp::new();
    app.open_prompt(
        "Test prompt",
        "",
        PromptPurpose::SetFilter { panel: PanelId(1) },
    );
    let layout = app.workspace.layout(100, 30, 0);
    assert_eq!(layout.dividers.len(), 1);
    let boundary = layout.dividers[0].boundary_x;
    let (mrect, _) = modal_geometry(100, 30);
    assert!(boundary > mrect.x && boundary < mrect.right());
    let check_y = mrect.y + 4;
    assert!(check_y > mrect.y && check_y < mrect.bottom());
    let mut screen = Buffer::new(100, 30);
    let mut view = screen.view();
    app.draw(&mut view);
    assert!(
        screen.vertical_rule(boundary, check_y).is_none(),
        "divider rule must not show through the modal"
    );
}

#[test]
fn modal_rects_are_inside_the_frame() {
    for (w, h) in [(80u16, 24u16), (120, 40), (40, 12)] {
        let (rect, _) = modal_geometry(w, h);
        assert!(rect.x + rect.w <= w);
        assert!(rect.y + rect.h <= h);
        let (_, yes, no) = modal_confirm_rects(w, h);
        assert!(yes.right() <= w);
        assert!(no.right() <= w || w < 24, "no rect {no:?} frame {w}x{h}");
    }
}

#[test]
fn command_mode_toggles_between_use_and_edit() {
    let mut mode = CommandMode::Use;
    mode.toggle();
    assert_eq!(mode, CommandMode::Edit);
    mode.toggle();
    assert_eq!(mode, CommandMode::Use);
}

#[test]
fn draw_smoke_does_not_panic_and_shows_command_bars() {
    let mut app = EngawaApp::new();
    app.refresh_command_annotations();
    let mut screen = Buffer::new(100, 30);
    let mut view = screen.view();
    app.draw(&mut view);
    let row0: String = (0..40).map(|x| screen.cell(x, 0).ch).collect();
    assert!(
        row0.contains("col tasks help"),
        "global command bar: {row0:?}"
    );
    let grip_count = app
        .workspace
        .layout(100, 30, 9)
        .columns
        .iter()
        .flat_map(|c| c.panels.iter())
        .count();
    assert!(grip_count >= 1);
    // Window drag rect was registered.
    assert!(!screen.window_drag_rects().is_empty());
}

#[test]
fn default_command_bars_contain_only_defined_short_names() {
    let mut app = EngawaApp::new();
    let mut bars: Vec<String> = vec![app.workspace.global_command.text().to_string()];
    for col in &mut app.workspace.columns {
        bars.push(col.command.text().to_string());
        for panel in &mut col.panels {
            bars.push(panel.command.text().to_string());
        }
    }
    // Also check every panel kind default bar text.
    for kind in [
        "directory",
        "editor",
        "repl",
        "tasks",
        "search",
        "fileset",
        "help",
        "output",
        "preview",
        "properties",
        "compare",
        "operation-plan",
        "terminal",
    ] {
        let mut buf = LogicalBuffer::editable(true);
        let default = match kind {
            "directory" => "view find mkdir cp mv ren rm close",
            "editor" => "save find close",
            "repl" => "stop clear close",
            "tasks" => "pause cancel clear close",
            "search" => "find view filter collect close",
            "fileset" => "add remove cp mv ren close",
            "help" => "filter clear close",
            "preview" => "pin follow close",
            "properties" => "props close",
            "compare" => "next prev left right sync",
            "operation-plan" => "apply skip overwrite rename cancel",
            "terminal" => "clear close",
            _ => "close",
        };
        buf.set_text(default);
        bars.push(buf.text().to_string());
    }
    let mut seen = 0;
    for text in bars {
        for token in analyze_command_bar(&text, &app.defined).tokens {
            assert!(
                token.executable(),
                "command `{}` should be defined",
                token.name
            );
            assert!(
                token.name.chars().count() <= 10,
                "command name too long: {}",
                token.name
            );
            seen += 1;
        }
    }
    assert!(seen >= 10);
}

#[test]
fn command_bar_marks_unknown_tokens_and_hotspots_only_in_use_mode() {
    let mut app = EngawaApp::new();
    let p = app.palette().palette;
    app.workspace.global_command.set_text("ls not-a-command");
    app.mode = CommandMode::Use;
    app.refresh_command_annotations();
    let spans = app.workspace.global_command.spans().to_vec();
    // Executable command names render as plain text; only unknown tokens
    // keep a quiet error color.
    assert_eq!(spans.len(), 1);
    assert_eq!(spans[0].style.fg, p.error);
    assert_eq!(app.workspace.global_command.hotspots().len(), 2);
    // Hotspot click on the known token yields its command name.
    let mut screen = Buffer::new(80, 5);
    let mut view = screen.view();
    {
        let buf = &mut app.workspace.global_command;
        buf.render(&mut view, Rect::new(0, 0, 60, 1), &p, p.input, false, 0);
    }
    assert_eq!(
        app.workspace.global_command.hotspot_at(1, 0),
        Some(HotspotAction::Command { name: "ls".into() })
    );
    // Edit mode removes clickable hotspots but keeps error marks.
    app.mode = CommandMode::Edit;
    app.refresh_command_annotations();
    assert!(app.workspace.global_command.hotspots().is_empty());
    assert_eq!(app.workspace.global_command.spans().len(), 1);
}

#[test]
fn panel_drag_preview_moves_panel_across_columns() {
    let mut app = EngawaApp::new();
    let left_panel = app.workspace.columns[0].panels[0].id;
    let right = app.workspace.columns[1].id;
    let right_panel = app.workspace.add_repl_panel(Some(right));
    let layout = app.workspace.layout(120, 34, 0);
    let snapshot = app.workspace.snapshot_layout();
    // Pointer lands in the right column near its bottom to append.
    let target = layout.column(right).unwrap();
    let px = target.rect.x + 2;
    let py = target.rect.bottom().saturating_sub(2);
    app.preview_panel_drag(
        left_panel,
        app.workspace.columns[0].id,
        0,
        (0, 0),
        &snapshot,
        &layout,
        (px, py),
    );
    assert_eq!(app.workspace.panel_location(left_panel).unwrap().0, 1);
    assert_eq!(app.workspace.columns[0].panels.len(), 0);
    assert!(app.workspace.panel(right_panel).is_some());
}

#[test]
fn file_drag_gestures_map_to_move_copy_link_and_open() {
    assert_eq!(DragGesture::Left.verb(), "move");
    assert_eq!(DragGesture::Right.verb(), "copy");
    assert_eq!(DragGesture::Both.verb(), "link");
    assert_eq!(DragGesture::Middle.verb(), "open");
}

#[test]
fn breadcrumb_segment_is_a_drop_target_inside_the_source_panel() {
    let mut app = EngawaApp::new();
    let panel_id = app.workspace.columns[0].panels[0].id;
    let mut screen = Buffer::new(120, 30);
    let mut view = screen.view();
    app.draw(&mut view);
    let layout = app.workspace.layout(120, 30, 0);
    let geom = layout.panel(panel_id).unwrap();
    let (start, expected) = match &app.workspace.panel(panel_id).unwrap().content {
        PanelContent::Directory(dir) => {
            let segment = dir.path_segments.first().unwrap();
            (segment.start, segment.path.clone())
        }
        _ => panic!("expected directory panel"),
    };
    let m = MouseEvent {
        x: geom.content.x + start as u16,
        y: geom.content.y,
        x_frac: 0,
        y_frac: 0,
        kind: MouseKind::Move,
        clicks: 0,
        ctrl: false,
        alt: false,
        shift: false,
        wheel_x: 0,
        wheel_y: 0,
    };
    app.file_drag = Some(FileDragState {
        source_panel: panel_id,
        sources: vec![expected.clone()],
        hover_drop: None,
        gesture: DragGesture::Left,
    });
    assert_eq!(
        app.file_drop_target(&layout, m, DragGesture::Left, Some(panel_id)),
        Some(FileDropTarget::Transfer {
            panel: panel_id,
            path: expected
        })
    );
}

#[test]
fn panel_drag_preview_resizes_stack_within_same_slot() {
    let mut app = EngawaApp::new();
    let left = app.workspace.columns[0].id;
    let second = app.workspace.add_repl_panel(Some(left));
    // Equalized weights are tiny (1:1); the drag delta must still map to the
    // same number of screen rows instead of racing ahead of the mouse.
    app.workspace.equalize_panels(left);
    let snapshot = app.workspace.snapshot_layout();
    for delta in [1i32, 4, 7, -3] {
        app.workspace.restore_layout(&snapshot);
        let layout = app.workspace.layout(120, 34, 0);
        let geom = layout.panel(second).unwrap();
        let start_y = geom.grip.y;
        app.preview_panel_drag(
            second,
            left,
            1,
            (geom.grip.x, start_y),
            &snapshot,
            &layout,
            (geom.grip.x, (start_y as i32 + delta) as u16),
        );
        let after_y = app
            .workspace
            .layout(120, 34, 0)
            .panel(second)
            .unwrap()
            .rect
            .y;
        assert_eq!(
            i32::from(after_y) - i32::from(start_y),
            delta,
            "boundary must track the pointer exactly (delta {delta})"
        );
    }
    assert_eq!(app.workspace.panel_location(second), Some((0, 1)));
}

#[test]
fn compact_grid_enter_opens_selected_directory() {
    let base = temp_base("compact-enter");
    let inner = base.join("inner");
    std::fs::create_dir_all(&inner).unwrap();
    std::fs::write(base.join("file.txt"), b"x").unwrap();
    let mut app = EngawaApp::new();
    app.workspace = Workspace::new(&base);
    let pid = app.workspace.columns[0].panels[0].id;
    if let Some(panel) = app.workspace.panel_mut(pid)
        && let PanelContent::Directory(dir) = &mut panel.content
    {
        dir.click_row(0, false, false);
        assert_eq!(dir.cursor_entry().unwrap().name, "inner");
    }
    app.open_directory_cursor(pid).unwrap();
    if let Some(panel) = app.workspace.panel(pid)
        && let PanelContent::Directory(dir) = &panel.content
    {
        assert_eq!(dir.path, inner);
    }
    let _ = std::fs::remove_dir_all(base);
}

#[test]
fn drag_drop_classifies_transfer_open_column_and_global_targets() {
    let base = temp_base("drop-targets");
    let inner = base.join("inner");
    std::fs::create_dir_all(&inner).unwrap();
    std::fs::write(base.join("note.txt"), b"hello").unwrap();
    let mut app = EngawaApp::new();
    app.workspace = Workspace::new(&base);
    let layout = app.workspace.layout(120, 30, 0);
    let dir_panel = app.workspace.columns[0].panels[0].id;
    let geom = layout.panel(dir_panel).unwrap();
    let mouse = |x, y, kind| MouseEvent {
        x,
        y,
        x_frac: 0,
        y_frac: 0,
        kind,
        clicks: 0,
        ctrl: false,
        alt: false,
        shift: false,
        wheel_x: 0,
        wheel_y: 0,
    };
    // Directory body transfers; header opens in place.
    let body = mouse(geom.content.x + 1, geom.content.y + 2, MouseKind::Move);
    assert!(matches!(
        app.file_drop_target(&layout, body, DragGesture::Left, Some(PanelId(999))),
        Some(FileDropTarget::Transfer { .. })
    ));
    let header = mouse(geom.rect.x + 1, geom.header.y, MouseKind::Move);
    assert_eq!(
        app.file_drop_target(&layout, header, DragGesture::Left, Some(dir_panel)),
        Some(FileDropTarget::OpenPanel { panel: dir_panel })
    );
    // Middle-dragging anywhere on a panel opens there.
    assert_eq!(
        app.file_drop_target(&layout, body, DragGesture::Middle, Some(dir_panel)),
        Some(FileDropTarget::OpenPanel { panel: dir_panel })
    );
    // Empty column opens in that column; global bar opens in active column.
    let right = layout.columns[1].rect;
    let empty_col = mouse(right.x + 2, right.y + 2, MouseKind::Move);
    let right_id = app.workspace.columns[1].id;
    assert_eq!(
        app.file_drop_target(&layout, empty_col, DragGesture::Left, Some(dir_panel)),
        Some(FileDropTarget::OpenColumn { column: right_id })
    );
    let global = mouse(1, 0, MouseKind::Move);
    assert_eq!(
        app.file_drop_target(&layout, global, DragGesture::Left, Some(dir_panel)),
        Some(FileDropTarget::OpenActiveColumn)
    );
    // Drop on the panel header opens the file as an editor in that column.
    let source = base.join("note.txt");
    app.file_drag = Some(FileDragState {
        source_panel: dir_panel,
        sources: vec![source.clone()],
        hover_drop: None,
        gesture: DragGesture::Left,
    });
    let panels_before = app.workspace.columns[0].panels.len();
    app.finish_file_drag(&layout, header);
    assert_eq!(app.workspace.columns[0].panels.len(), panels_before + 1);
    assert!(app.workspace.columns[0].panels.iter().any(|panel| {
            matches!(&panel.content, PanelContent::Editor(editor) if editor.path.as_deref() == Some(source.as_path()))
        }));
    let _ = std::fs::remove_dir_all(base);
}

#[test]
fn command_bar_edit_mode_has_fuzzy_completion() {
    let mut app = EngawaApp::new();
    app.mode = CommandMode::Edit;
    app.workspace.focus_command = Some(CommandTarget::Global);
    app.workspace.global_command.set_text("col r");
    let len = app.workspace.global_command.text().chars().count();
    app.workspace.global_command.set_cursor(len);
    app.refresh_command_completion(false);
    let comp = app
        .command_completion
        .as_ref()
        .expect("command completion popup");
    assert!(
        comp.items.iter().any(|item| item == "run"),
        "{:?}",
        comp.items
    );
    let run_index = comp.items.iter().position(|item| item == "run").unwrap();
    app.command_completion.as_mut().unwrap().selected = run_index;
    app.accept_command_completion();
    assert_eq!(app.workspace.global_command.text(), "col run");
}

#[test]
fn keyboard_inline_rename_preview_panel_cycle_and_autosave() {
    let base = temp_base("ux");
    let note = base.join("old.txt");
    std::fs::write(&note, b"preview body").unwrap();
    let mut app = EngawaApp::new();
    app.workspace = Workspace::new(&base);
    let pid = app.workspace.columns[0].panels[0].id;
    // Inline rename.
    app.begin_inline_rename(pid);
    if let Some(rename) = app.inline_rename.as_mut() {
        rename.input.set_text("new.txt");
    }
    app.commit_inline_rename();
    assert!(base.join("new.txt").is_file());
    // Quick preview opens an output panel.
    app.preview_cursor_entry(pid);
    assert!(app.workspace.columns.iter().flat_map(|c| c.panels.iter()).any(|panel| {
            matches!(&panel.content, PanelContent::Output(out) if out.title.contains("Preview") && out.buffer.text().contains("preview body"))
        }));
    // Tab cycling between panels.
    let ids: Vec<PanelId> = app
        .workspace
        .columns
        .iter()
        .flat_map(|c| c.panels.iter().map(|p| p.id))
        .collect();
    app.workspace.focus_panel = Some(ids[0]);
    app.cycle_focus_panel(false);
    assert_eq!(app.workspace.focus_panel, Some(ids[1 % ids.len()]));
    app.cycle_focus_panel(true);
    assert_eq!(app.workspace.focus_panel, Some(ids[0]));
    // Debounced autosave writes the layout key immediately on force.
    let state = base.join("state.txt");
    app.set_state_path(state.clone());
    app.last_saved_layout = Some("engawa-layout-v1".into());
    app.pending_autosave = true;
    app.flush_autosave(true);
    let loaded = canvat::PersistedState::load(&state);
    assert!(loaded.value("layout").is_some());
    let _ = std::fs::remove_dir_all(base);
}

#[test]
fn transfer_between_two_directory_panels_runs_in_background() {
    let base = std::env::temp_dir().join(format!(
        "engawa-app-test-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let dir_a = base.join("a");
    let dir_b = base.join("b");
    std::fs::create_dir_all(&dir_a).unwrap();
    std::fs::create_dir_all(&dir_b).unwrap();
    std::fs::write(dir_a.join("source.txt"), b"payload").unwrap();
    let mut app = EngawaApp::new();
    app.workspace = Workspace::new(&dir_a);
    let right = app.workspace.columns[1].id;
    app.workspace
        .add_directory_panel(Some(right), dir_b.clone());
    // Simulate the copy prompt finishing with destination = second panel.
    app.finish_copy_prompt(vec![dir_a.join("source.txt")], dir_b.clone(), false);
    let tasks = app.tasks.snapshot();
    assert_eq!(tasks.len(), 1, "copy task should be created");
    let rec = app
        .tasks
        .wait_for(tasks[0].id, std::time::Duration::from_secs(5))
        .unwrap();
    assert_eq!(rec.status, TaskStatus::Done);
    assert_eq!(std::fs::read(dir_b.join("source.txt")).unwrap(), b"payload");
    // Conflict opens an overwrite confirmation instead of overwriting.
    std::fs::write(dir_a.join("source.txt"), b"newpayload").unwrap();
    app.finish_copy_prompt(vec![dir_a.join("source.txt")], dir_b.clone(), false);
    assert!(matches!(app.modal, Some(Modal::Confirm { .. })));
    assert_eq!(std::fs::read(dir_b.join("source.txt")).unwrap(), b"payload");
    let _ = std::fs::remove_dir_all(base);
}

fn temp_base(label: &str) -> PathBuf {
    let base = std::env::temp_dir().join(format!(
        "engawa-app-{label}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&base).unwrap();
    base
}

#[test]
fn file_set_collects_drops_search_results_and_directory_selection() {
    let base = temp_base("fileset-drop");
    let dir_a = base.join("a");
    let dir_b = base.join("b");
    std::fs::create_dir_all(&dir_a).unwrap();
    std::fs::create_dir_all(&dir_b).unwrap();
    let file_a = dir_a.join("alpha.txt");
    let file_b = dir_b.join("beta.txt");
    std::fs::write(&file_a, b"a").unwrap();
    std::fs::write(&file_b, b"b").unwrap();

    let mut app = EngawaApp::new();
    app.workspace = Workspace::new(&dir_a);
    let dir_panel = app.workspace.columns[0].panels[0].id;
    let right = app.workspace.columns[1].id;
    let file_set = app.workspace.add_file_set_panel(Some(right), Vec::new());
    let layout = app.workspace.layout(120, 34, 0);
    let geom = layout.panel(file_set).unwrap();
    let drop = MouseEvent {
        x: geom.content.x + 1,
        y: geom.content.y + 1,
        x_frac: 0,
        y_frac: 0,
        kind: MouseKind::Up(MouseButton::Left),
        clicks: 0,
        ctrl: false,
        alt: false,
        shift: false,
        wheel_x: 0,
        wheel_y: 0,
    };
    assert_eq!(
        app.file_drop_target(&layout, drop, DragGesture::Left, Some(dir_panel)),
        Some(FileDropTarget::AddToFileSet { panel: file_set })
    );
    app.file_drag = Some(FileDragState {
        source_panel: dir_panel,
        sources: vec![file_a.clone()],
        hover_drop: None,
        gesture: DragGesture::Left,
    });
    app.finish_file_drag(&layout, drop);
    // Dropping from a second directory appends to the same set.
    app.file_drag = Some(FileDragState {
        source_panel: PanelId(999),
        sources: vec![file_b.clone()],
        hover_drop: None,
        gesture: DragGesture::Right,
    });
    app.finish_file_drag(&layout, drop);
    // Duplicate drops are ignored.
    app.file_drag = Some(FileDragState {
        source_panel: PanelId(999),
        sources: vec![file_a.clone()],
        hover_drop: None,
        gesture: DragGesture::Left,
    });
    app.finish_file_drag(&layout, drop);
    match &app.workspace.panel(file_set).unwrap().content {
        PanelContent::FileSet(set) => {
            assert_eq!(set.paths, vec![file_a.clone(), file_b.clone()]);
        }
        _ => panic!("expected file set panel"),
    }

    // Search results convert into a new file set: without an explicit
    // selection only the cursor result is used; `all` widens the scope.
    let search = app.workspace.add_search_panel(Some(right), base.clone());
    if let Some(panel) = app.workspace.panel_mut(search)
        && let PanelContent::Search(search) = &mut panel.content
    {
        search.results = vec![file_a.clone(), file_b.clone()];
        search.done = true;
        search.rebuild();
    }
    let search_ctx = app.workspace.context_for_panel(search).unwrap();
    app.execute_action("fset", &search_ctx).unwrap();
    let from_search = app.workspace.focus_panel.unwrap();
    match &app.workspace.panel(from_search).unwrap().content {
        PanelContent::FileSet(set) => {
            assert_eq!(set.paths, vec![file_a.clone()]);
        }
        _ => panic!("expected file set from search cursor"),
    }
    app.execute_action("all", &search_ctx).unwrap();
    app.execute_action("fset", &search_ctx).unwrap();
    let from_search = app.workspace.focus_panel.unwrap();
    match &app.workspace.panel(from_search).unwrap().content {
        PanelContent::FileSet(set) => {
            assert_eq!(set.paths, vec![file_a.clone(), file_b.clone()]);
        }
        _ => panic!("expected file set from selected search results"),
    }

    // The directory panel's current selection also converts to a set.
    let dir_ctx = app.workspace.context_for_panel(dir_panel).unwrap();
    app.execute_action("fset", &dir_ctx).unwrap();
    let from_dir = app.workspace.focus_panel.unwrap();
    match &app.workspace.panel(from_dir).unwrap().content {
        PanelContent::FileSet(set) => {
            assert!(set.paths.contains(&file_a));
        }
        _ => panic!("expected file set from directory selection"),
    }
    std::fs::remove_dir_all(base).unwrap();
}

#[test]
fn file_set_add_export_import_and_batch_rename_roundtrip() {
    let base = temp_base("fileset-ops");
    let alpha = base.join("alpha.txt");
    let beta = base.join("beta.txt");
    std::fs::write(&alpha, b"a").unwrap();
    std::fs::write(&beta, b"b").unwrap();
    let mut app = EngawaApp::new();
    app.workspace = Workspace::new(&base);
    let file_set = app.workspace.add_file_set_panel(None, vec![alpha.clone()]);
    app.workspace.focus_panel = Some(file_set);
    let context = app.workspace.context_for_panel(file_set).unwrap();
    let mut ctx = crate::headless::HeadlessContext::new(120, 34);

    app.execute_action("add", &context).unwrap();
    if let Some(Modal::Prompt { input, .. }) = app.modal.as_mut() {
        input.set_text(format!("{};{}", beta.display(), alpha.display()));
    }
    app.submit_prompt(&mut ctx);
    match &app.workspace.panel(file_set).unwrap().content {
        PanelContent::FileSet(set) => {
            assert_eq!(set.paths, vec![alpha.clone(), beta.clone()]);
        }
        _ => panic!("expected file set"),
    }

    let export_path = base.join("exported.fset");
    app.execute_action("export", &context).unwrap();
    if let Some(Modal::Prompt { input, .. }) = app.modal.as_mut() {
        input.set_text(export_path.display().to_string());
    }
    app.submit_prompt(&mut ctx);
    let exported = std::fs::read_to_string(&export_path).unwrap();
    assert!(exported.contains(&alpha.display().to_string()));
    assert!(exported.contains(&beta.display().to_string()));

    // Importing the exported .fset file through `add` restores the paths.
    let imported = app.workspace.add_file_set_panel(None, Vec::new());
    app.workspace.focus_panel = Some(imported);
    let imported_ctx = app.workspace.context_for_panel(imported).unwrap();
    app.execute_action("add", &imported_ctx).unwrap();
    if let Some(Modal::Prompt { input, .. }) = app.modal.as_mut() {
        input.set_text(export_path.display().to_string());
    }
    app.submit_prompt(&mut ctx);
    match &app.workspace.panel(imported).unwrap().content {
        PanelContent::FileSet(set) => {
            assert_eq!(set.paths, vec![alpha.clone(), beta.clone()]);
        }
        _ => panic!("expected imported file set"),
    }

    // Explicitly selecting the whole set makes `ren` batch-rename every
    // member and remap the set paths.
    app.execute_action("all", &context).unwrap();
    app.execute_action("ren", &context).unwrap();
    if let Some(Modal::Prompt { input, .. }) = app.modal.as_mut() {
        input.set_text("{name}_{n}{ext}");
    }
    app.submit_prompt(&mut ctx);
    assert!(matches!(app.modal, Some(Modal::Confirm { .. })));
    app.submit_confirm(&mut ctx, false);
    let alpha_renamed = base.join("alpha_1.txt");
    let beta_renamed = base.join("beta_2.txt");
    assert!(alpha_renamed.exists());
    assert!(beta_renamed.exists());
    match &app.workspace.panel(file_set).unwrap().content {
        PanelContent::FileSet(set) => {
            assert_eq!(set.paths, vec![alpha_renamed, beta_renamed]);
        }
        _ => panic!("expected file set"),
    }
    std::fs::remove_dir_all(base).unwrap();
}

#[test]
fn file_operations_follow_unified_selection_and_cursor_scope() {
    let base = temp_base("fileset-commands");
    let alpha = base.join("alpha.txt");
    let beta = base.join("beta.txt");
    std::fs::write(&alpha, b"a").unwrap();
    std::fs::write(&beta, b"b").unwrap();
    let mut app = EngawaApp::new();
    app.workspace = Workspace::new(&base);
    let file_set = app
        .workspace
        .add_file_set_panel(None, vec![alpha.clone(), beta.clone()]);
    app.workspace.focus_panel = Some(file_set);
    let context = app.workspace.context_for_panel(file_set).unwrap();

    // No explicit selection: the File Set cursor is the only target.
    app.execute_action("cp", &context).unwrap();
    match app.modal.take() {
        Some(Modal::Prompt {
            title,
            purpose:
                PromptPurpose::CopyTo {
                    sources,
                    move_op,
                    scope_label,
                    ..
                },
            ..
        }) => {
            assert_eq!(sources, vec![alpha.clone()]);
            assert!(!move_op);
            assert!(scope_label.contains("1 cursor item in File Set"));
            assert!(title.contains("1 cursor item in File Set"), "{title}");
        }
        _ => panic!("copy prompt missing"),
    }

    app.execute_action("mv", &context).unwrap();
    match app.modal.take() {
        Some(Modal::Prompt {
            title,
            purpose:
                PromptPurpose::CopyTo {
                    sources,
                    move_op,
                    scope_label,
                    ..
                },
            ..
        }) => {
            assert_eq!(sources, vec![alpha.clone()]);
            assert!(move_op);
            assert!(scope_label.contains("1 cursor item in File Set"));
            assert!(title.contains("1 cursor item in File Set"), "{title}");
        }
        _ => panic!("move prompt missing"),
    }

    app.execute_action("rm", &context).unwrap();
    match app.modal.take() {
        Some(Modal::Confirm {
            title,
            message,
            purpose: ConfirmPurpose::Operation { plan },
            ..
        }) => {
            assert_eq!(plan.kind, OperationKind::Delete);
            assert_eq!(plan.source_paths(), vec![alpha.clone()]);
            assert!(title.contains("1 item(s)"), "{title}");
            assert!(message.contains("1 cursor item in File Set"), "{message}");
            assert!(message.contains(&alpha.display().to_string()));
            assert!(!message.contains(&beta.display().to_string()));
        }
        _ => panic!("delete confirmation missing"),
    }

    app.execute_action("hash", &context).unwrap();
    assert_eq!(app.tasks.snapshot().len(), 1);

    // An explicit selection widens the scope to the selected items only.
    app.execute_action("all", &context).unwrap();
    app.execute_action("cp", &context).unwrap();
    match app.modal.take() {
        Some(Modal::Prompt {
            title,
            purpose:
                PromptPurpose::CopyTo {
                    sources,
                    scope_label,
                    ..
                },
            ..
        }) => {
            assert_eq!(sources, vec![alpha.clone(), beta.clone()]);
            assert!(scope_label.contains("2 selected item(s) in File Set"));
            assert!(title.contains("2 selected item(s) in File Set"));
        }
        _ => panic!("copy prompt missing"),
    }
    app.execute_action("mv", &context).unwrap();
    match app.modal.take() {
        Some(Modal::Prompt {
            purpose: PromptPurpose::CopyTo {
                sources, move_op, ..
            },
            ..
        }) => {
            assert_eq!(sources, vec![alpha.clone(), beta.clone()]);
            assert!(move_op);
        }
        _ => panic!("move prompt missing"),
    }
    app.execute_action("rm", &context).unwrap();
    let plan_panel = app.workspace.focus_panel.expect("plan panel focused");
    match &app.workspace.panel(plan_panel).unwrap().content {
        PanelContent::OperationPlan(panel) => {
            assert_eq!(panel.plan.kind, OperationKind::Delete);
            assert_eq!(panel.plan.source_paths(), vec![alpha.clone(), beta.clone()]);
            let text = panel.buffer.text();
            assert!(text.contains("2 item(s)"), "{text}");
            assert!(text.contains("2 selected item(s) in File Set"), "{text}");
            assert!(text.contains(&alpha.display().to_string()), "{text}");
            assert!(text.contains(&beta.display().to_string()), "{text}");
            assert!(text.contains("irreversible"), "{text}");
        }
        _ => panic!("expected operation plan panel"),
    }
    let plan_context = app.workspace.context_for_panel(plan_panel).unwrap();
    app.execute_action("cancel", &plan_context).unwrap();
    assert!(app.workspace.panel(plan_panel).is_none());
    app.execute_action("hash", &context).unwrap();
    assert_eq!(app.tasks.snapshot().len(), 3);
    app.execute_action("clear", &context).unwrap();
    assert!(app.status.contains("Cleared entire File Set (2 file(s))"));
    match &app.workspace.panel(file_set).unwrap().content {
        PanelContent::FileSet(set) => assert!(set.is_empty()),
        _ => panic!("expected file set"),
    }
    std::fs::remove_dir_all(base).unwrap();
}

#[test]
fn wdir_edit_commits_through_confirmation_and_esc_cancels() {
    let base = temp_base("wdir");
    let a = base.join("a.txt");
    let b = base.join("b.txt");
    std::fs::write(&a, b"a").unwrap();
    std::fs::write(&b, b"b").unwrap();
    let mut app = EngawaApp::new();
    app.workspace = Workspace::new(&base);
    let pid = app.workspace.columns[0].panels[0].id;
    app.workspace.focus_panel = Some(pid);
    let context = app.workspace.context_for_panel(pid).unwrap();
    let mut ctx = crate::headless::HeadlessContext::new(120, 34);

    app.execute_action("wdir", &context).unwrap();
    {
        let Some(crate::workspace::Panel {
            content: PanelContent::Directory(dir),
            ..
        }) = app.workspace.panel_mut(pid)
        else {
            panic!("directory panel missing");
        };
        assert!(dir.is_editing());
        let edit = dir.edit.as_mut().unwrap();
        assert_eq!(edit.buffer.text(), "a.txt\nb.txt");
        edit.buffer.set_text("photo_1.txt\nphoto_2.txt");
    }
    // No filesystem change while editing.
    assert!(a.exists() && b.exists());
    let mut screen = Buffer::new(120, 34);
    let mut view = screen.view();
    app.draw(&mut view);
    let rendered: String = (0..34)
        .map(|y| (0..120).map(|x| screen.cell(x, y).ch).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(rendered.contains("WDired"), "{rendered}");
    assert!(rendered.contains("photo_1.txt"), "{rendered}");
    app.execute_action("save", &context).unwrap();
    assert!(matches!(
        app.modal,
        Some(Modal::Confirm {
            purpose: ConfirmPurpose::BatchRename { .. },
            ..
        })
    ));
    app.submit_confirm(&mut ctx, false);
    assert!(base.join("photo_1.txt").exists());
    assert!(base.join("photo_2.txt").exists());
    assert!(!a.exists() && !b.exists());
    match &app.workspace.panel(pid).unwrap().content {
        PanelContent::Directory(dir) => assert!(!dir.is_editing()),
        _ => panic!("directory panel missing"),
    }

    // Esc cancels edits without touching the filesystem.
    let context = app.workspace.context_for_panel(pid).unwrap();
    app.execute_action("wdir", &context).unwrap();
    {
        let Some(crate::workspace::Panel {
            content: PanelContent::Directory(dir),
            ..
        }) = app.workspace.panel_mut(pid)
        else {
            panic!("directory panel missing");
        };
        dir.edit
            .as_mut()
            .unwrap()
            .buffer
            .set_text("cancelled_1.txt\ncancelled_2.txt");
    }
    app.handle_key(
        &mut ctx,
        KeyEvent {
            key: Key::Esc,
            ctrl: false,
            alt: false,
            shift: false,
        },
    );
    match &app.workspace.panel(pid).unwrap().content {
        PanelContent::Directory(dir) => assert!(!dir.is_editing()),
        _ => panic!("directory panel missing"),
    }
    assert!(base.join("photo_1.txt").exists());
    assert!(base.join("photo_2.txt").exists());
    assert!(!base.join("cancelled_1.txt").exists());

    // Conflicting names stay in edit mode and report an error.
    app.execute_action("wdir", &context).unwrap();
    {
        let Some(crate::workspace::Panel {
            content: PanelContent::Directory(dir),
            ..
        }) = app.workspace.panel_mut(pid)
        else {
            panic!("directory panel missing");
        };
        dir.edit
            .as_mut()
            .unwrap()
            .buffer
            .set_text("same.txt\nsame.txt");
    }
    let err = app.execute_action("save", &context).unwrap_err();
    assert!(err.contains("duplicate"), "{err}");
    assert!(matches!(
        &app.workspace.panel(pid).unwrap().content,
        PanelContent::Directory(dir) if dir.is_editing()
    ));
    std::fs::remove_dir_all(base).unwrap();
}

#[test]
fn operation_log_records_renames_and_undo_reverses_them_safely() {
    let base = temp_base("undo");
    let original = base.join("a.txt");
    let renamed = base.join("renamed.txt");
    std::fs::write(&original, b"a").unwrap();
    std::fs::write(base.join("b.txt"), b"b").unwrap();
    let mut app = EngawaApp::new();
    app.workspace = Workspace::new(&base);
    let pid = app.workspace.columns[0].panels[0].id;
    app.workspace.focus_panel = Some(pid);
    let context = app.workspace.context_for_panel(pid).unwrap();
    let mut ctx = crate::headless::HeadlessContext::new(120, 34);

    app.execute_action("ren", &context).unwrap();
    if let Some(Modal::Prompt { input, .. }) = app.modal.as_mut() {
        input.set_text("renamed.txt");
    }
    app.submit_prompt(&mut ctx);
    assert!(renamed.exists());
    assert!(!original.exists());

    app.execute_action("undo", &context).unwrap();
    assert!(original.exists());
    assert!(!renamed.exists());
    assert!(app.status.contains("Undid"), "{}", app.status);
    let err = app.execute_action("undo", &context).unwrap_err();
    assert!(err.contains("nothing to undo"), "{err}");

    app.execute_action("log", &InvocationContext::Global)
        .unwrap();
    let panel = app.workspace.focus_panel.expect("log panel focused");
    match &app.workspace.panel(panel).unwrap().content {
        PanelContent::Output(output) => {
            assert!(output.title.contains("Operation log"));
            let text = output.buffer.text();
            assert!(text.contains("rename a.txt -> renamed.txt"), "{text}");
            assert!(text.contains("[undone]"), "{text}");
        }
        _ => panic!("expected operation log output panel"),
    }
    std::fs::remove_dir_all(base).unwrap();
}

#[test]
fn safe_undo_reverses_copy_and_move_only_when_destinations_are_unchanged() {
    let base = temp_base("conditional-undo");
    let source_dir = base.join("src");
    let dest_dir = base.join("dst");
    std::fs::create_dir_all(&source_dir).unwrap();
    std::fs::create_dir_all(&dest_dir).unwrap();
    let source = source_dir.join("source.txt");
    let copy_dest = dest_dir.join("source.txt");
    std::fs::write(&source, b"payload").unwrap();
    let mut app = EngawaApp::new();
    app.workspace = Workspace::new(&source_dir);
    let pid = app.workspace.columns[0].panels[0].id;
    app.workspace.focus_panel = Some(pid);
    let context = app.workspace.context_for_panel(pid).unwrap();
    let mut ctx = crate::headless::HeadlessContext::new(120, 34);
    let wait_all = |app: &EngawaApp| {
        for task in app.tasks.snapshot() {
            if !task.status.finished() {
                let rec = app
                    .tasks
                    .wait_for(task.id, std::time::Duration::from_secs(10))
                    .unwrap();
                assert_eq!(rec.status, TaskStatus::Done, "{:?}", rec.message);
            }
        }
    };

    // Copy -> task completes -> undo deletes only the untouched copy.
    app.finish_copy_prompt(vec![source.clone()], dest_dir.clone(), false);
    wait_all(&app);
    app.handle_event(&mut ctx, Event::Tick);
    assert!(
        app.operations
            .last()
            .is_some_and(|record| matches!(record.undo, Some(UndoAction::Copy { .. }))),
        "{:?}",
        app.operations
    );
    app.execute_action("undo", &context).unwrap();
    assert!(!copy_dest.exists());
    assert!(source.exists());
    assert!(app.status.contains("Undid"), "{}", app.status);
    let err = app.execute_action("undo", &context).unwrap_err();
    assert!(err.contains("nothing to undo"), "{err}");

    // A changed copy is refused instead of deleting user-modified data.
    app.finish_copy_prompt(vec![source.clone()], dest_dir.clone(), false);
    wait_all(&app);
    app.handle_event(&mut ctx, Event::Tick);
    std::fs::write(&copy_dest, b"PAYLOAD").unwrap();
    let err = app.execute_action("undo", &context).unwrap_err();
    assert!(err.contains("changed since it was copied"), "{err}");
    assert!(copy_dest.exists());

    // Move -> undo moves the unchanged destination back to its source.
    let move_source = source_dir.join("move.txt");
    let move_dest = dest_dir.join("move.txt");
    std::fs::write(&move_source, b"move payload").unwrap();
    app.finish_copy_prompt(vec![move_source.clone()], dest_dir.clone(), true);
    app.submit_confirm(&mut ctx, false);
    wait_all(&app);
    app.handle_event(&mut ctx, Event::Tick);
    assert!(move_dest.exists() && !move_source.exists());
    app.execute_action("undo", &context).unwrap();
    assert!(move_source.exists() && !move_dest.exists());
    assert_eq!(std::fs::read(&move_source).unwrap(), b"move payload");

    // A changed moved destination is refused and left in place.
    app.finish_copy_prompt(vec![move_source.clone()], dest_dir.clone(), true);
    app.submit_confirm(&mut ctx, false);
    wait_all(&app);
    app.handle_event(&mut ctx, Event::Tick);
    std::fs::write(&move_dest, b"changed destination").unwrap();
    let err = app.execute_action("undo", &context).unwrap_err();
    assert!(err.contains("changed since it was moved"), "{err}");
    assert!(move_dest.exists() && !move_source.exists());

    std::fs::remove_dir_all(base).unwrap();
}

#[test]
fn operation_journal_persists_and_safe_undo_works_after_reload() {
    let base = temp_base("journal-persist");
    let source_dir = base.join("src");
    let dest_dir = base.join("dst");
    std::fs::create_dir_all(&source_dir).unwrap();
    std::fs::create_dir_all(&dest_dir).unwrap();
    let source = source_dir.join("copy.txt");
    let copy_dest = dest_dir.join("copy.txt");
    std::fs::write(&source, b"persisted payload").unwrap();
    let mut app = EngawaApp::new();
    app.workspace = Workspace::new(&source_dir);
    let mut ctx = crate::headless::HeadlessContext::new(120, 34);
    app.finish_copy_prompt(vec![source.clone()], dest_dir.clone(), false);
    for task in app.tasks.snapshot() {
        let rec = app
            .tasks
            .wait_for(task.id, std::time::Duration::from_secs(10))
            .unwrap();
        assert_eq!(rec.status, TaskStatus::Done);
    }
    app.handle_event(&mut ctx, Event::Tick);
    let encoded = ctx
        .state_values
        .get("operations")
        .cloned()
        .expect("operation journal persisted to context state");
    assert!(copy_dest.exists());

    let mut reloaded = EngawaApp::new_headless(&base);
    let mut reload_ctx = crate::headless::HeadlessContext::new(120, 34);
    reload_ctx
        .state_values
        .insert("operations".to_string(), encoded);
    reloaded.handle_event(&mut reload_ctx, Event::Tick);
    assert!(
        reloaded
            .operations
            .iter()
            .any(|record| matches!(record.undo, Some(UndoAction::Copy { .. }))),
        "{:?}",
        reloaded.operations
    );
    reloaded
        .execute_action("undo", &InvocationContext::Global)
        .unwrap();
    assert!(!copy_dest.exists());
    assert!(source.exists());
    std::fs::remove_dir_all(base).unwrap();
}

#[test]
fn help_panel_lists_context_commands_filters_and_executes() {
    let base = temp_base("help");
    let mut app = EngawaApp::new();
    app.workspace = Workspace::new(&base);
    let dir_panel = app.workspace.columns[0].panels[0].id;
    let dir_context = app.workspace.context_for_panel(dir_panel).unwrap();
    app.execute_action("help", &dir_context).unwrap();
    let help_panel = app.workspace.focus_panel.expect("help panel focused");
    match &app.workspace.panel(help_panel).unwrap().content {
        PanelContent::Help(help) => {
            assert_eq!(help.scope, crate::commands::CommandContext::Directory);
            let text = help.buffer.text();
            assert!(text.contains("bren"), "{text}");
            assert!(text.contains("wdir"), "{text}");
            assert!(!text.contains("pause"), "{text}");
            // Keymap shortcuts are shown inline in Help entries.
            assert!(text.contains("Ctrl+F (Directory)"), "{text}");
            assert!(text.contains("F5"), "{text}");
        }
        _ => panic!("expected help panel"),
    }
    let help_context = app
        .workspace
        .context_for_panel(help_panel)
        .expect("help context");
    let mut ctx = crate::headless::HeadlessContext::new(120, 34);
    app.execute_action("filter", &help_context).unwrap();
    if let Some(Modal::Prompt { input, .. }) = app.modal.as_mut() {
        input.set_text("mkdir");
    }
    app.submit_prompt(&mut ctx);
    match &app.workspace.panel(help_panel).unwrap().content {
        PanelContent::Help(help) => {
            assert_eq!(help.entries.len(), 1);
            assert_eq!(help.selected_name().as_deref(), Some("mkdir"));
        }
        _ => panic!("expected help panel"),
    }
    // Enter executes the selected command in the original Dir context.
    app.handle_key(
        &mut ctx,
        KeyEvent {
            key: Key::Enter,
            ctrl: false,
            alt: false,
            shift: false,
        },
    );
    assert!(matches!(
        app.modal,
        Some(Modal::Prompt {
            purpose: PromptPurpose::Mkdir { dir, .. },
            ..
        }) if dir == base
    ));
    std::fs::remove_dir_all(base).unwrap();
}

#[test]
fn editor_find_selects_match_and_reports_missing_text() {
    let base = temp_base("editor-find");
    let path = base.join("doc.txt");
    std::fs::write(&path, "alpha beta alpha").unwrap();
    let mut app = EngawaApp::new();
    app.workspace = Workspace::new(&base);
    let editor = app.workspace.add_editor_panel(None, path).unwrap();
    let context = app.workspace.context_for_panel(editor).unwrap();
    let mut ctx = crate::headless::HeadlessContext::new(120, 34);
    app.execute_action("find", &context).unwrap();
    assert!(matches!(
        app.modal,
        Some(Modal::Prompt {
            purpose: PromptPurpose::EditorFind { panel },
            ..
        }) if panel == editor
    ));
    if let Some(Modal::Prompt { input, .. }) = app.modal.as_mut() {
        input.set_text("beta");
    }
    app.submit_prompt(&mut ctx);
    match &app.workspace.panel(editor).unwrap().content {
        PanelContent::Editor(editor) => {
            assert_eq!(editor.buffer.selection(), Some((6, 10)));
        }
        _ => panic!("expected editor"),
    }
    app.execute_action("find", &context).unwrap();
    if let Some(Modal::Prompt { input, .. }) = app.modal.as_mut() {
        input.set_text("missing");
    }
    app.submit_prompt(&mut ctx);
    assert!(app.status.contains("not found"), "{}", app.status);
    assert!(matches!(
        app.modal,
        Some(Modal::Prompt {
            purpose: PromptPurpose::EditorFind { .. },
            error: Some(_),
            ..
        })
    ));
    std::fs::remove_dir_all(base).unwrap();
}

#[test]
fn search_filter_limits_visible_results_and_collect_creates_file_set() {
    let base = temp_base("collect");
    let keep = base.join("keep-me.txt");
    let drop = base.join("drop-me.txt");
    std::fs::write(&keep, b"k").unwrap();
    std::fs::write(&drop, b"d").unwrap();
    let mut app = EngawaApp::new();
    app.workspace = Workspace::new(&base);
    let search = app.workspace.add_search_panel(None, base.clone());
    if let Some(panel) = app.workspace.panel_mut(search)
        && let PanelContent::Search(search) = &mut panel.content
    {
        search.results = vec![keep.clone(), drop.clone()];
        search.done = true;
        search.rebuild();
    }
    let context = app.workspace.context_for_panel(search).unwrap();
    let mut ctx = crate::headless::HeadlessContext::new(120, 34);
    app.execute_action("filter", &context).unwrap();
    assert!(matches!(
        app.modal,
        Some(Modal::Prompt {
            purpose: PromptPurpose::SearchFilter { .. },
            ..
        })
    ));
    if let Some(Modal::Prompt { input, .. }) = app.modal.as_mut() {
        input.set_text("keep");
    }
    app.submit_prompt(&mut ctx);
    match &app.workspace.panel(search).unwrap().content {
        PanelContent::Search(search) => {
            assert_eq!(search.result_filter, "keep");
            assert_eq!(search.visible_results(), vec![keep.clone()]);
        }
        _ => panic!("expected search panel"),
    }
    app.execute_action("collect", &context).unwrap();
    let file_set = app.workspace.focus_panel.expect("file set focused");
    match &app.workspace.panel(file_set).unwrap().content {
        PanelContent::FileSet(file_set) => {
            assert_eq!(file_set.paths, vec![keep.clone()]);
        }
        _ => panic!("expected file set"),
    }
    std::fs::remove_dir_all(base).unwrap();
}

#[test]
fn search_matches_enter_opens_editor_at_match_location() {
    let base = temp_base("search-open-match");
    let file = base.join("doc.txt");
    std::fs::write(&file, "zero\nalpha needle omega\nlast\n").unwrap();
    let mut app = EngawaApp::new();
    app.workspace = Workspace::new(&base);
    let search = app.workspace.add_search_panel(None, base.clone());
    if let Some(panel) = app.workspace.panel_mut(search)
        && let PanelContent::Search(search) = &mut panel.content
    {
        search.pattern = "needle".into();
        search.mode = SearchMode::Content;
        search.options = SearchOptions::content_default();
        search.view = crate::panels::SearchView::Matches;
        search.hits = vec![crate::fs_ops::SearchHit::content(
            file.clone(),
            2,
            7,
            "alpha needle omega".into(),
            Some(6),
        )];
        search.results = vec![file.clone()];
        search.done = true;
        search.rebuild();
    }
    app.workspace.focus_panel = Some(search);
    app.workspace.focus_command = None;
    let mut ctx = crate::headless::HeadlessContext::new(120, 34);
    app.handle_key(&mut ctx, test_key(Key::Enter));
    let editor = app.workspace.focus_panel.expect("editor focused");
    assert_ne!(editor, search);
    match &app.workspace.panel(editor).unwrap().content {
        PanelContent::Editor(editor) => {
            // "zero\n" = 5 chars, "alpha " = 6 chars -> match at 11..17.
            assert_eq!(editor.buffer.selection(), Some((11, 17)));
        }
        _ => panic!("expected editor panel"),
    }
    assert!(app.status.contains("doc.txt:2:7"), "{}", app.status);
    // Enter in Files view only opens the file without a location jump.
    let search = app.workspace.add_search_panel(None, base.clone());
    if let Some(panel) = app.workspace.panel_mut(search)
        && let PanelContent::Search(search) = &mut panel.content
    {
        search.pattern = "doc".into();
        search.mode = SearchMode::Name;
        search.results = vec![file.clone()];
        search.done = true;
        search.rebuild();
    }
    app.workspace.focus_panel = Some(search);
    app.handle_key(&mut ctx, test_key(Key::Enter));
    let editor = app.workspace.focus_panel.expect("editor focused");
    match &app.workspace.panel(editor).unwrap().content {
        PanelContent::Editor(editor) => {
            assert!(editor.buffer.selection().is_none());
            assert_eq!(editor.buffer.cursor(), 0);
        }
        _ => panic!("expected editor panel"),
    }
    std::fs::remove_dir_all(base).unwrap();
}

#[test]
fn search_view_and_case_regex_actions_rerun_search() {
    let base = temp_base("search-options");
    let lower = base.join("findme.txt");
    let upper = base.join("FindMe-2.txt");
    std::fs::write(&lower, b"findme").unwrap();
    std::fs::write(&upper, b"findme").unwrap();
    let mut app = EngawaApp::new();
    app.workspace = Workspace::new(&base);
    let search = app.workspace.add_search_panel(None, base.clone());
    app.workspace.focus_panel = Some(search);
    app.workspace.focus_command = None;
    app.start_search_with_options(search, "findme".into(), SearchOptions::name_default())
        .unwrap();
    let wait = |app: &mut EngawaApp, search: PanelId| {
        let task_id = match &app.workspace.panel(search).unwrap().content {
            PanelContent::Search(search) => search.task_id.unwrap(),
            _ => panic!("expected search"),
        };
        let record = app
            .tasks
            .wait_for(task_id, std::time::Duration::from_secs(15))
            .unwrap();
        assert_eq!(record.status, TaskStatus::Done, "{:?}", record.message);
        app.workspace.update_search_panels(&app.tasks.snapshot());
    };
    wait(&mut app, search);
    let search_state = |app: &EngawaApp| match &app.workspace.panel(search).unwrap().content {
        PanelContent::Search(search) => (
            search.options,
            search.view,
            search.results.clone(),
            search
                .hits
                .iter()
                .map(|hit| (hit.line, hit.column, hit.text.clone()))
                .collect::<Vec<_>>(),
        ),
        _ => panic!("expected search"),
    };
    let (options, view, results, _) = search_state(&app);
    assert_eq!(options, SearchOptions::name_default());
    assert_eq!(view, crate::panels::SearchView::Files);
    assert_eq!(results.len(), 2);

    let context = app.workspace.context_for_panel(search).unwrap();
    app.execute_action("view", &context).unwrap();
    assert_eq!(search_state(&app).1, crate::panels::SearchView::Matches);
    assert!(
        app.status.contains("Search view: Matches"),
        "{}",
        app.status
    );
    app.execute_action("view", &context).unwrap();
    assert_eq!(search_state(&app).1, crate::panels::SearchView::Files);

    app.execute_action("case", &context).unwrap();
    wait(&mut app, search);
    let (options, _, results, _) = search_state(&app);
    assert!(options.case_sensitive);
    assert_eq!(results, vec![lower.clone()], "{results:?}");

    app.execute_action("case", &context).unwrap();
    wait(&mut app, search);
    assert!(!search_state(&app).0.case_sensitive);
    assert_eq!(search_state(&app).2.len(), 2);

    app.execute_action("regex", &context).unwrap();
    wait(&mut app, search);
    let (options, _, results, _) = search_state(&app);
    assert!(options.use_regex);
    assert_eq!(results.len(), 2, "{results:?}");
    assert!(
        app.status.contains("case-insensitive regex"),
        "{}",
        app.status
    );
    std::fs::remove_dir_all(base).unwrap();
}

#[test]
fn unified_selection_commands_collect_from_directory_and_fileset() {
    let base = temp_base("unified-select");
    let a = base.join("a.rs");
    let b = base.join("b.rs");
    let c = base.join("c.txt");
    for path in [&a, &b, &c] {
        std::fs::write(path, b"x").unwrap();
    }
    let mut app = EngawaApp::new();
    app.workspace = Workspace::new(&base);
    let pid = app.workspace.columns[0].panels[0].id;
    let dir_ctx = app.workspace.context_for_panel(pid).unwrap();
    let mut ctx = crate::headless::HeadlessContext::new(120, 34);

    app.execute_action("all", &dir_ctx).unwrap();
    let selected_count =
        |app: &EngawaApp, panel: PanelId| match &app.workspace.panel(panel).unwrap().content {
            PanelContent::Directory(dir) => dir.selected.len(),
            PanelContent::FileSet(set) => set.selected_count(),
            _ => 0,
        };
    assert_eq!(selected_count(&app, pid), 3);
    app.execute_action("invert", &dir_ctx).unwrap();
    assert_eq!(selected_count(&app, pid), 0);
    app.execute_action("invert", &dir_ctx).unwrap();
    assert_eq!(selected_count(&app, pid), 3);

    app.execute_action("select", &dir_ctx).unwrap();
    assert!(matches!(
        app.modal,
        Some(Modal::Prompt {
            purpose: PromptPurpose::SelectPattern { panel, regex: false },
            ..
        }) if panel == pid
    ));
    if let Some(Modal::Prompt { input, .. }) = app.modal.as_mut() {
        input.set_text("*.rs");
    }
    app.submit_prompt(&mut ctx);
    match &app.workspace.panel(pid).unwrap().content {
        PanelContent::Directory(dir) => {
            assert_eq!(dir.selected_paths(), vec![a.clone(), b.clone()]);
        }
        _ => panic!("expected directory"),
    }

    app.execute_action("collect", &dir_ctx).unwrap();
    let file_set = app.workspace.focus_panel.expect("file set focused");
    match &app.workspace.panel(file_set).unwrap().content {
        PanelContent::FileSet(set) => {
            assert_eq!(set.paths, vec![a.clone(), b.clone()]);
        }
        _ => panic!("expected file set"),
    }
    let set_ctx = app.workspace.context_for_panel(file_set).unwrap();
    app.execute_action("select-regex", &set_ctx).unwrap();
    assert!(matches!(
        app.modal,
        Some(Modal::Prompt {
            purpose: PromptPurpose::SelectPattern { regex: true, .. },
            ..
        })
    ));
    if let Some(Modal::Prompt { input, .. }) = app.modal.as_mut() {
        input.set_text(r"b\.rs$");
    }
    app.submit_prompt(&mut ctx);
    match &app.workspace.panel(file_set).unwrap().content {
        PanelContent::FileSet(set) => {
            assert_eq!(set.selected_paths(), vec![b.clone()]);
        }
        _ => panic!("expected file set"),
    }
    app.execute_action("collect", &set_ctx).unwrap();
    let subset = app.workspace.focus_panel.unwrap();
    match &app.workspace.panel(subset).unwrap().content {
        PanelContent::FileSet(set) => assert_eq!(set.paths, vec![b]),
        _ => panic!("expected subset file set"),
    }
    std::fs::remove_dir_all(base).unwrap();
}

#[test]
fn fileset_union_intersect_exclude_direct_and_prompt_fallback() {
    let base = temp_base("fileset-algebra");
    let a = base.join("a.rs");
    let b = base.join("b.rs");
    let c = base.join("c.txt");
    let d = base.join("d.md");
    for path in [&a, &b, &c, &d] {
        std::fs::write(path, b"x").unwrap();
    }
    let mut app = EngawaApp::new();
    app.workspace = Workspace::new(&base);
    let right = app.workspace.columns[1].id;
    let fs1 = app
        .workspace
        .add_file_set_panel(Some(right), vec![a.clone(), b.clone()]);
    let fs2 = app
        .workspace
        .add_file_set_panel(Some(right), vec![b.clone(), c.clone(), d.clone()]);
    let ctx1 = app.workspace.context_for_panel(fs1).unwrap();
    let mut ctx = crate::headless::HeadlessContext::new(120, 34);

    app.execute_action("union", &ctx1).unwrap();
    match &app.workspace.panel(fs1).unwrap().content {
        PanelContent::FileSet(set) => {
            assert_eq!(set.paths, vec![a.clone(), b.clone(), c.clone(), d.clone()]);
        }
        _ => panic!("expected file set"),
    }
    app.execute_action("intersect", &ctx1).unwrap();
    match &app.workspace.panel(fs1).unwrap().content {
        PanelContent::FileSet(set) => {
            assert_eq!(set.paths, vec![b.clone(), c.clone(), d.clone()]);
        }
        _ => panic!("expected file set"),
    }
    app.execute_action("exclude", &ctx1).unwrap();
    match &app.workspace.panel(fs1).unwrap().content {
        PanelContent::FileSet(set) => assert!(set.is_empty()),
        _ => panic!("expected file set"),
    }

    // With only one File Set left, the commands prompt for paths or a
    // .fset file as the operand.
    app.workspace.remove_panel(fs2);
    if let Some(panel) = app.workspace.panel_mut(fs1) {
        panel.content = PanelContent::FileSet(crate::panels::FileSetPanel::from_paths(vec![
            a.clone(),
            b.clone(),
        ]));
    }
    let operand_file = base.join("operand.fset");
    std::fs::write(&operand_file, format!("{}\n{}\n", c.display(), d.display())).unwrap();
    app.execute_action("union", &ctx1).unwrap();
    assert!(matches!(
        app.modal,
        Some(Modal::Prompt {
            purpose: PromptPurpose::FileSetCombine {
                op: FileSetOp::Union,
                ..
            },
            ..
        })
    ));
    if let Some(Modal::Prompt { input, .. }) = app.modal.as_mut() {
        input.set_text(operand_file.display().to_string());
    }
    app.submit_prompt(&mut ctx);
    match &app.workspace.panel(fs1).unwrap().content {
        PanelContent::FileSet(set) => {
            assert_eq!(set.paths, vec![a.clone(), b.clone(), c.clone(), d.clone()]);
        }
        _ => panic!("expected file set"),
    }
    app.execute_action("exclude", &ctx1).unwrap();
    if let Some(Modal::Prompt { input, .. }) = app.modal.as_mut() {
        input.set_text(d.display().to_string());
    }
    app.submit_prompt(&mut ctx);
    match &app.workspace.panel(fs1).unwrap().content {
        PanelContent::FileSet(set) => {
            assert_eq!(set.paths, vec![a, b, c]);
        }
        _ => panic!("expected file set"),
    }
    std::fs::remove_dir_all(base).unwrap();
}

#[test]
fn scheme_file_predicates_generate_filtered_file_sets() {
    let base = temp_base("scheme-file-predicates");
    let small = base.join("small.txt");
    let matching = base.join("big.rs");
    let other = base.join("other.rs");
    std::fs::write(&small, b"hello").unwrap();
    std::fs::write(&matching, b"TODO fix bug in code").unwrap();
    std::fs::write(&other, b"nothing to see").unwrap();
    let mut app = EngawaApp::new_headless(&base);
    let mut ctx = crate::headless::HeadlessContext::new(120, 34);
    app.handle_event(&mut ctx, Event::Tick);
    let root = base
        .display()
        .to_string()
        .replace('\\', "/")
        .replace('"', "\\\"");
    let code = format!(
        r#"(file-set (filter (lambda (p) (and (string=? (file-extension p) "rs") (file-contains? p "TODO") (> (file-size p) 5) (> (file-mtime p) 0) (file-matches? p "TODO.*bug") (string=? (file-name p) "big.rs") (file-exists? p))) (list-files "{root}")))"#
    );
    assert!(app.scheme.eval(code, InvocationContext::Global));
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    let mut found = false;
    while std::time::Instant::now() < deadline {
        app.handle_event(&mut ctx, Event::Tick);
        found = app
            .workspace
            .columns
            .iter()
            .flat_map(|column| column.panels.iter())
            .any(|panel| match &panel.content {
                PanelContent::FileSet(set) => {
                    set.paths == vec![crate::panels::normalize_file_set_path(&matching)]
                }
                _ => false,
            });
        if found {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(found, "scheme file predicate set failed: {}", app.status);
    std::fs::remove_dir_all(base).unwrap();
}

#[test]
fn file_set_remove_removes_only_from_collection() {
    let base = temp_base("fileset-remove");
    let file = base.join("keep-on-disk.txt");
    std::fs::write(&file, b"x").unwrap();
    let mut app = EngawaApp::new();
    app.workspace = Workspace::new(&base);
    let file_set = app.workspace.add_file_set_panel(None, vec![file.clone()]);
    app.workspace.focus_panel = Some(file_set);
    let context = app.workspace.context_for_panel(file_set).unwrap();
    app.execute_action("remove", &context).unwrap();
    assert!(file.exists());
    match &app.workspace.panel(file_set).unwrap().content {
        PanelContent::FileSet(file_set) => assert!(file_set.is_empty()),
        _ => panic!("expected file set"),
    }
    assert!(app.execute_action("remove", &context).is_err());
    std::fs::remove_dir_all(base).unwrap();
}

#[cfg(windows)]
#[test]
fn tasks_pause_and_cancel_commands_act_on_selected_task() {
    let mut app = EngawaApp::new();
    let tasks_panel = app.workspace.add_tasks_panel(None);
    app.workspace.focus_panel = Some(tasks_panel);
    let task_id = app
        .tasks
        .spawn_process("ping -n 8 127.0.0.1 > nul".into(), None)
        .unwrap();
    app.workspace.update_task_panels(&app.tasks.snapshot());
    let context = app.workspace.context_for_panel(tasks_panel).unwrap();
    // Ensure the task is running before pausing.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while std::time::Instant::now() < deadline
        && app.tasks.get(task_id).map(|t| t.status) != Some(TaskStatus::Running)
    {
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    app.execute_action("pause", &context).unwrap();
    assert_eq!(app.tasks.get(task_id).unwrap().status, TaskStatus::Paused);
    app.execute_action("pause", &context).unwrap();
    assert_eq!(app.tasks.get(task_id).unwrap().status, TaskStatus::Running);
    app.execute_action("cancel", &context).unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        if app
            .tasks
            .get(task_id)
            .is_some_and(|task| task.status.finished())
        {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(app.tasks.get(task_id).unwrap().status.finished());
}

#[test]
fn file_set_can_be_generated_from_scheme() {
    let base = temp_base("fileset-scheme");
    std::fs::write(base.join("one.txt"), b"1").unwrap();
    std::fs::create_dir_all(base.join("nested")).unwrap();
    std::fs::write(base.join("nested").join("two.txt"), b"2").unwrap();
    let mut app = EngawaApp::new_headless(&base);
    let mut ctx = crate::headless::HeadlessContext::new(120, 34);
    app.handle_event(&mut ctx, Event::Tick);
    let root = base
        .display()
        .to_string()
        .replace('\\', "/")
        .replace('"', "\\\"");
    let code = format!("(file-set (filter (lambda (p) #t) (list-files \"{root}\")))");
    assert!(app.scheme.eval(code, InvocationContext::Global));
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    let mut found = false;
    while std::time::Instant::now() < deadline {
        app.handle_event(&mut ctx, Event::Tick);
        found = app
            .workspace
            .columns
            .iter()
            .flat_map(|column| column.panels.iter())
            .any(|panel| match &panel.content {
                PanelContent::FileSet(set) => set.len() == 2,
                _ => false,
            });
        if found {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(found, "scheme file-set failed: {}", app.status);
    std::fs::remove_dir_all(base).unwrap();
}

#[test]
fn filter_command_opens_prompt_without_shadowing_scheme_filter() {
    let mut app = EngawaApp::new();
    let pid = app.workspace.columns[0].panels[0].id;
    app.handle_invoke(CommandTarget::Panel(pid), "filter");
    assert!(matches!(
        app.modal,
        Some(Modal::Prompt {
            purpose: PromptPurpose::SetFilter { panel },
            ..
        }) if panel == pid
    ));
}

#[test]
fn ipc_requests_list_create_read_write_region_and_invoke() {
    let mut app = EngawaApp::new();
    let initial = app.handle_ipc_request(IpcRequest::ListPanels);
    assert!(matches!(initial, IpcResponse::Ok(IpcValue::Panels(ref p)) if !p.is_empty()));
    let created = app.handle_ipc_request(IpcRequest::CreatePanel {
        column: None,
        kind: "output".into(),
        path: Some("click me".into()),
        title: Some("plugin".into()),
    });
    let IpcResponse::Ok(IpcValue::PanelIds(ids)) = created else {
        panic!("create panel failed: {created:?}");
    };
    let panel = ids[0];
    let response = app.handle_ipc_request(IpcRequest::WriteBuffer {
        panel,
        text: "click me".into(),
    });
    assert_eq!(response, IpcResponse::Ok(IpcValue::Void));
    assert_eq!(
        app.handle_ipc_request(IpcRequest::ReadBuffer { panel }),
        IpcResponse::Ok(IpcValue::Text("click me".into()))
    );
    let response = app.handle_ipc_request(IpcRequest::AddRegion {
        panel,
        start: 0,
        end: 5,
        command: "ls".into(),
    });
    assert_eq!(response, IpcResponse::Ok(IpcValue::Void));
    {
        let Some(crate::workspace::Panel {
            content: PanelContent::Output(out),
            ..
        }) = app.workspace.panel_mut(PanelId(panel))
        else {
            panic!("output panel missing");
        };
        let mut screen = Buffer::new(30, 5);
        let mut view = screen.view();
        let theme = Theme::orange();
        out.buffer.render(
            &mut view,
            Rect::new(0, 0, 30, 5),
            &theme.palette,
            theme.palette.panel,
            true,
            0,
        );
        assert_eq!(
            out.buffer.hotspot_at(1, 0),
            Some(HotspotAction::IpcRegion {
                command: "ls".into()
            })
        );
    }
    let columns_before = app.workspace.columns.len();
    let response = app.handle_ipc_request(IpcRequest::InvokeCommand {
        panel: None,
        name: "col".into(),
    });
    assert_eq!(response, IpcResponse::Ok(IpcValue::Void));
    assert_eq!(app.workspace.columns.len(), columns_before + 1);
    assert!(matches!(
        app.handle_ipc_request(IpcRequest::ClosePanel { panel }),
        IpcResponse::Ok(IpcValue::Void)
    ));
    assert!(app.workspace.panel(PanelId(panel)).is_none());
    assert!(app.drain_ipc_events().is_empty());
}

#[test]
fn file_clipboard_paste_and_skip_existing_policy() {
    let base = temp_base("clipboard");
    let dir_a = base.join("a");
    let dir_b = base.join("b");
    std::fs::create_dir_all(&dir_a).unwrap();
    std::fs::create_dir_all(&dir_b).unwrap();
    std::fs::write(dir_a.join("x.txt"), b"x").unwrap();
    let mut app = EngawaApp::new();
    app.workspace = Workspace::new(&dir_a);
    let right = app.workspace.columns[1].id;
    let target_panel = app
        .workspace
        .add_directory_panel(Some(right), dir_b.clone());
    app.file_clipboard = Some(FileClipboard {
        paths: vec![dir_a.join("x.txt")],
        cut: false,
    });
    app.paste_file_clipboard(target_panel).unwrap();
    let tasks = app.tasks.snapshot();
    assert_eq!(tasks.len(), 1);
    let rec = app
        .tasks
        .wait_for(tasks[0].id, std::time::Duration::from_secs(5))
        .unwrap();
    assert_eq!(rec.status, TaskStatus::Done);
    assert_eq!(std::fs::read(dir_b.join("x.txt")).unwrap(), b"x");

    // Skip policy keeps the existing destination and copies non-conflicts.
    std::fs::write(dir_a.join("conflict.txt"), b"new").unwrap();
    std::fs::write(dir_b.join("conflict.txt"), b"old").unwrap();
    std::fs::write(dir_a.join("fresh.txt"), b"fresh").unwrap();
    app.start_transfer(
        vec![dir_a.join("conflict.txt"), dir_a.join("fresh.txt")],
        dir_b.clone(),
        false,
        false,
        true,
    );
    let tasks = app.tasks.snapshot();
    for task in &tasks {
        let rec = app
            .tasks
            .wait_for(task.id, std::time::Duration::from_secs(5))
            .unwrap();
        assert_eq!(rec.status, TaskStatus::Done);
    }
    assert_eq!(std::fs::read(dir_b.join("conflict.txt")).unwrap(), b"old");
    assert_eq!(std::fs::read(dir_b.join("fresh.txt")).unwrap(), b"fresh");
    let _ = std::fs::remove_dir_all(base);
}

#[test]
fn per_file_conflict_resolution_overwrites_or_skips_each_file() {
    let base = temp_base("conflicts");
    let source = base.join("src");
    let target = base.join("dst");
    std::fs::create_dir_all(&source).unwrap();
    std::fs::create_dir_all(&target).unwrap();
    let first = source.join("first.txt");
    let second = source.join("second.txt");
    let fresh = source.join("fresh.txt");
    std::fs::write(&first, b"new-first").unwrap();
    std::fs::write(&second, b"new-second").unwrap();
    std::fs::write(&fresh, b"fresh").unwrap();
    std::fs::write(target.join("first.txt"), b"old-first").unwrap();
    std::fs::write(target.join("second.txt"), b"old-second").unwrap();
    let mut app = EngawaApp::new();
    app.workspace = Workspace::new(&source);
    let mut ctx = crate::headless::HeadlessContext::new(120, 34);
    app.request_transfer(vec![first, second, fresh], target.clone(), false);
    let plan_panel = app.workspace.focus_panel.expect("operation plan panel");
    let plan_context = app.workspace.context_for_panel(plan_panel).unwrap();
    app.execute_action("apply", &plan_context).unwrap();
    match &app.modal {
        Some(Modal::Confirm { title, purpose, .. }) => {
            assert!(title.contains("File conflict 1/2"), "{title}");
            assert!(matches!(purpose, ConfirmPurpose::ResolveConflict { .. }));
        }
        _ => panic!("expected first conflict modal"),
    }
    // Skip the first conflict, overwrite the second.
    app.submit_confirm(&mut ctx, true);
    match &app.modal {
        Some(Modal::Confirm { title, purpose, .. }) => {
            assert!(title.contains("File conflict 2/2"), "{title}");
            assert!(matches!(purpose, ConfirmPurpose::ResolveConflict { .. }));
        }
        _ => panic!("expected second conflict modal"),
    }
    app.submit_confirm(&mut ctx, false);
    let tasks = app.tasks.snapshot();
    assert_eq!(tasks.len(), 2, "fresh copy + overwrite for second");
    for task in tasks {
        let rec = app
            .tasks
            .wait_for(task.id, std::time::Duration::from_secs(5))
            .unwrap();
        assert_eq!(rec.status, TaskStatus::Done, "{:?}", rec.message);
    }
    assert_eq!(
        std::fs::read(target.join("first.txt")).unwrap(),
        b"old-first"
    );
    assert_eq!(
        std::fs::read(target.join("second.txt")).unwrap(),
        b"new-second"
    );
    assert_eq!(std::fs::read(target.join("fresh.txt")).unwrap(), b"fresh");
    std::fs::remove_dir_all(base).unwrap();
}

#[test]
fn edit_action_opens_untitled_editor_without_prompt() {
    let mut app = EngawaApp::new();
    let before = app
        .workspace
        .columns
        .iter()
        .flat_map(|column| column.panels.iter())
        .filter(|panel| matches!(panel.content, PanelContent::Editor(_)))
        .count();
    app.execute_action("edit", &InvocationContext::Global)
        .unwrap();
    assert!(app.modal.is_none(), "edit must not open a path prompt");
    let editors: Vec<_> = app
        .workspace
        .columns
        .iter()
        .flat_map(|column| column.panels.iter())
        .filter_map(|panel| match &panel.content {
            PanelContent::Editor(editor) => Some(editor),
            _ => None,
        })
        .collect();
    assert_eq!(editors.len(), before + 1);
    assert!(editors.last().unwrap().path.is_none());
    let focused = app.workspace.focus_panel.unwrap();
    assert!(matches!(
        app.workspace.panel(focused).map(|p| &p.content),
        Some(PanelContent::Editor(_))
    ));
    app.save_editor_panel(focused).unwrap();
    assert!(matches!(
        app.modal,
        Some(Modal::Prompt {
            purpose: PromptPurpose::SaveEditorAs { .. },
            ..
        })
    ));
}

#[test]
fn repl_completion_filters_navigates_accepts_and_renders() {
    let mut app = EngawaApp::new();
    app.repl_env = vec![
        "columnwidth".into(),
        "define".into(),
        "display".into(),
        "displayln".into(),
        "my-variable".into(),
        "repl-answer".into(),
    ];
    let repl = app.workspace.add_repl_panel(None);
    app.workspace.focus_panel = Some(repl);
    if let Some(panel) = app.workspace.panel_mut(repl)
        && let PanelContent::Repl(state) = &mut panel.content
    {
        state.input.set_text("my-");
        state.input.set_cursor(3);
    }
    app.refresh_repl_completion(repl, false);
    let comp = app.repl_completion.as_ref().expect("completion popup");
    assert_eq!(comp.items, vec!["my-variable".to_string()]);
    app.accept_repl_completion();
    let text = match app.workspace.panel(repl).map(|p| &p.content) {
        Some(PanelContent::Repl(state)) => state.input.text().to_string(),
        _ => panic!("repl missing"),
    };
    assert_eq!(text, "my-variable");

    // Explicit completion shows the full environment and Tab accepts it.
    if let Some(panel) = app.workspace.panel_mut(repl)
        && let PanelContent::Repl(state) = &mut panel.content
    {
        state.input.set_text("re");
        state.input.set_cursor(2);
    }
    app.refresh_repl_completion(repl, false);
    let comp = app.repl_completion.as_ref().unwrap();
    assert_eq!(comp.items.first().map(String::as_str), Some("repl-answer"));
    assert!(comp.items.contains(&"my-variable".to_string()));
    let tab = KeyEvent {
        key: Key::Tab,
        ctrl: false,
        alt: false,
        shift: false,
    };
    assert!(app.handle_repl_completion_key(tab));
    let text = match app.workspace.panel(repl).map(|p| &p.content) {
        Some(PanelContent::Repl(state)) => state.input.text().to_string(),
        _ => panic!("repl missing"),
    };
    assert_eq!(text, "repl-answer");

    if let Some(panel) = app.workspace.panel_mut(repl)
        && let PanelContent::Repl(state) = &mut panel.content
    {
        state.input.set_text("");
    }
    app.refresh_repl_completion(repl, true);
    let comp = app.repl_completion.as_ref().unwrap();
    assert_eq!(comp.items.len(), 6);

    // Fuzzy subsequence completion: "clwd" matches "columnwidth".
    if let Some(panel) = app.workspace.panel_mut(repl)
        && let PanelContent::Repl(state) = &mut panel.content
    {
        state.input.set_text("clwd");
        state.input.set_cursor(4);
    }
    app.refresh_repl_completion(repl, false);
    let comp = app.repl_completion.as_ref().unwrap();
    assert_eq!(comp.items.first().map(String::as_str), Some("columnwidth"));
    // roxy-can script-editor fuzzy rules: prefix < contiguous substring <
    // ordered subsequence; a single char only matches the first char.
    let score = |candidate: &str, needle: &str| {
        fuzzy_match_indices(candidate, needle).map(|(score, _)| score)
    };
    assert!(score("fread", "fre") < score("fread_s", "fre"));
    assert!(score("fread_s", "fre") < score("frame", "fre"));
    assert!(score("EngineStatus", "engs").is_some());
    assert!(score("_Field_range_", "fre").is_some());
    assert!(score("ferror", "fre").is_none());
    assert!(score("cos", "o").is_none());
    assert!(score("now", "o").is_none());
    assert!(score("on", "o").is_some());
    assert!(score("column-width", "clwd").is_some());
    assert!(score("columnwidth", "cwdt").is_some());
    assert!(score("columnwidth", "dc").is_none());
    // Filter-style candidate cap (roxy-can picker limits to 64).
    app.repl_env = (0..80).map(|index| format!("value-{index:02}")).collect();
    if let Some(panel) = app.workspace.panel_mut(repl)
        && let PanelContent::Repl(state) = &mut panel.content
    {
        state.input.set_text("value");
        state.input.set_cursor(5);
    }
    app.refresh_repl_completion(repl, false);
    assert_eq!(app.repl_completion.as_ref().unwrap().items.len(), 64);
    app.repl_env = vec![
        "columnwidth".into(),
        "define".into(),
        "display".into(),
        "displayln".into(),
        "my-variable".into(),
        "repl-answer".into(),
    ];

    if let Some(panel) = app.workspace.panel_mut(repl)
        && let PanelContent::Repl(state) = &mut panel.content
    {
        state.input.set_text("");
    }
    app.refresh_repl_completion(repl, true);
    let comp = app.repl_completion.as_ref().unwrap();

    // Popup renders and fits above the input row.
    let content = Rect::new(0, 0, 50, 12);
    let mut screen = Buffer::new(50, 12);
    let mut view = screen.view();
    let p = app.palette().palette;
    draw_repl_completion_popup(&mut view, content, comp, &p);
    let rendered: String = (0..12)
        .map(|y| (0..50).map(|x| screen.cell(x, y).ch).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(rendered.contains("define"), "{rendered}");
    assert!(rendered.contains("repl-answer"), "{rendered}");
    let (rect, rows, _) = repl_completion_layout(content, comp.items.len(), 0).unwrap();
    assert_eq!(rows, 6);
    assert_eq!(rect.bottom(), content.bottom() - 1);
}

#[test]
fn run_prompt_detects_interactive_shells() {
    assert!(is_interactive_shell_command("pwsh"));
    assert!(is_interactive_shell_command("powershell -NoLogo"));
    assert!(is_interactive_shell_command("cmd"));
    assert!(!is_interactive_shell_command("pwsh -Command echo hi"));
    assert!(!is_interactive_shell_command("cmd /C dir"));
    assert!(!is_interactive_shell_command("python --version"));
}

#[cfg(windows)]
#[test]
fn term_action_opens_terminal_panel() {
    let mut app = EngawaApp::new();
    app.execute_action("term", &InvocationContext::Global)
        .unwrap();
    let focused = app.workspace.focus_panel.expect("terminal focused");
    assert!(matches!(
        app.workspace.panel(focused).map(|panel| &panel.content),
        Some(PanelContent::Terminal(_))
    ));
    let text = app.handle_ipc_request(IpcRequest::ReadBuffer { panel: focused.0 });
    assert!(matches!(text, IpcResponse::Ok(IpcValue::Text(_))));
}

#[cfg(windows)]
#[test]
fn scroll_panel_wheel_scrolls_terminal_history() {
    use canvat::MouseEvent;
    let mut app = EngawaApp::new();
    let pid = app
        .workspace
        .add_terminal_panel(
            None,
            Some("cmd.exe /C \"for /L %i in (1,1,80) do @echo line-%i\"".into()),
            None,
            None,
        )
        .unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while std::time::Instant::now() < deadline {
        let ready = app
            .workspace
            .panel(pid)
            .is_some_and(|panel| match &panel.content {
                PanelContent::Terminal(terminal) => terminal.scrollback_len() >= 3,
                _ => false,
            });
        if ready {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    let layout = app.workspace.layout(120, 36, 0);
    let geom = layout.panel(pid).expect("terminal panel geometry");
    let m = MouseEvent {
        x: geom.content.x + 2,
        y: geom.content.y + 2,
        x_frac: 0,
        y_frac: 0,
        kind: MouseKind::ScrollUp,
        clicks: 0,
        ctrl: false,
        alt: false,
        shift: false,
        wheel_x: 0,
        wheel_y: 120,
    };
    app.scroll_panel(pid, geom, m, -3);
    let offset = app
        .workspace
        .panel(pid)
        .and_then(|panel| match &panel.content {
            PanelContent::Terminal(terminal) => Some(terminal.history_offset()),
            _ => None,
        })
        .unwrap_or(0);
    assert_eq!(offset, 3);
}

#[test]
fn scrollbar_drag_works_for_output_and_follow_tail_repl() {
    use crate::headless::HeadlessContext;
    let mut app = EngawaApp::new();
    let right = app.workspace.columns[1].id;
    let output_text = (0..120)
        .map(|index| format!("line {index:02}"))
        .collect::<Vec<_>>()
        .join("\n");
    let output_panel =
        app.workspace
            .add_output_panel(Some(right), "Long output".into(), output_text);
    let repl_panel = app.workspace.add_repl_panel(Some(right));
    if let Some(panel) = app.workspace.panel_mut(repl_panel)
        && let PanelContent::Repl(repl) = &mut panel.content
    {
        for index in 0..120 {
            repl.push_line(&format!("repl line {index:02}"));
        }
    }
    let mut ctx = HeadlessContext::new(120, 30);
    let mut screen = Buffer::new(120, 30);
    let mut view = screen.view();
    app.draw(&mut view);
    let layout = app.workspace.layout(120, 30, 0);
    let geom = layout.panel(output_panel).expect("output geometry");
    let mouse = |x, y, kind| MouseEvent {
        x,
        y,
        x_frac: 0,
        y_frac: 0,
        kind,
        clicks: 0,
        ctrl: false,
        alt: false,
        shift: false,
        wheel_x: 0,
        wheel_y: 0,
    };
    let output_view_row =
        |app: &EngawaApp| match &app.workspace.panel(output_panel).unwrap().content {
            PanelContent::Output(output) => output.buffer.view_row(),
            _ => panic!("expected output panel"),
        };
    let sx = geom.content.right().saturating_sub(1);
    let top_y = geom.content.y;
    let bottom_y = geom.content.bottom().saturating_sub(1);
    app.handle_mouse(
        &mut ctx,
        mouse(sx, bottom_y, MouseKind::Down(MouseButton::Left)),
    );
    let bottom_row = output_view_row(&app);
    let expected_max = 120usize.saturating_sub(geom.content.h as usize);
    assert_eq!(
        bottom_row, expected_max,
        "clicking track bottom reaches end"
    );
    app.handle_mouse(
        &mut ctx,
        mouse(sx, top_y, MouseKind::Drag(MouseButton::Left)),
    );
    assert_eq!(output_view_row(&app), 0, "dragging to top reaches start");
    app.handle_mouse(
        &mut ctx,
        mouse(sx, bottom_y, MouseKind::Drag(MouseButton::Left)),
    );
    assert_eq!(
        output_view_row(&app),
        expected_max,
        "dragging to bottom reaches end"
    );
    app.handle_mouse(
        &mut ctx,
        mouse(sx, bottom_y, MouseKind::Up(MouseButton::Left)),
    );
    assert!(app.scroll_drag.is_none());
    app.handle_mouse(&mut ctx, mouse(sx, top_y, MouseKind::Move));
    assert_eq!(ctx.cursor, PointerShape::ResizeVertical);

    // REPL output follows its tail once, but dragging the scrollbar must
    // not be snapped back on the next frame, and new output should not
    // pull the view down while the user is reading history.
    let mut screen = Buffer::new(120, 30);
    let mut view = screen.view();
    app.draw(&mut view);
    let layout = app.workspace.layout(120, 30, 0);
    let geom = layout.panel(repl_panel).expect("repl geometry");
    let repl_view_row = |app: &EngawaApp| match &app.workspace.panel(repl_panel).unwrap().content {
        PanelContent::Repl(repl) => repl.output.view_row(),
        _ => panic!("expected repl panel"),
    };
    let sx = geom.content.right().saturating_sub(1);
    app.handle_mouse(
        &mut ctx,
        mouse(sx, geom.content.y, MouseKind::Down(MouseButton::Left)),
    );
    assert_eq!(repl_view_row(&app), 0);
    app.handle_mouse(
        &mut ctx,
        mouse(sx, geom.content.y, MouseKind::Up(MouseButton::Left)),
    );
    let mut screen = Buffer::new(120, 30);
    let mut view = screen.view();
    app.draw(&mut view);
    assert_eq!(repl_view_row(&app), 0, "scroll position survives redraw");
    if let Some(panel) = app.workspace.panel_mut(repl_panel)
        && let PanelContent::Repl(repl) = &mut panel.content
    {
        repl.push_line("new output while reading history");
    }
    let mut screen = Buffer::new(120, 30);
    let mut view = screen.view();
    app.draw(&mut view);
    assert_eq!(repl_view_row(&app), 0, "tail does not yank while scrolled");
}

#[test]
fn path_expansion_handles_env_vars_and_tilde() {
    let lookup = |name: &str| match name {
        "FOO" => Some("C:/tmp/foo".to_string()),
        "HOME" => Some("/home/me".to_string()),
        _ => None,
    };
    assert_eq!(expand_path_with("%FOO%/sub", &lookup), "C:/tmp/foo/sub");
    assert_eq!(expand_path_with("$FOO\\sub", &lookup), "C:/tmp/foo\\sub");
    assert_eq!(expand_path_with("${FOO}/sub", &lookup), "C:/tmp/foo/sub");
    assert_eq!(
        expand_path_with("~/docs", &lookup),
        format!("/home/me{}docs", std::path::MAIN_SEPARATOR)
    );
    assert_eq!(expand_path_with("%UNKNOWN%/x", &lookup), "%UNKNOWN%/x");
}

#[test]
fn path_completion_suggests_matches_common_prefix_and_directories() {
    let base = temp_base("path-complete");
    std::fs::write(base.join("alpha.txt"), b"1").unwrap();
    std::fs::write(base.join("alps.txt"), b"2").unwrap();
    std::fs::create_dir_all(base.join("gamma")).unwrap();
    let candidates = complete_path_candidates("al", &base);
    assert_eq!(candidates, vec!["alpha.txt", "alps.txt"]);
    assert_eq!(longest_common_prefix(&candidates), "alp");
    assert_eq!(complete_path_candidates("alph", &base), vec!["alpha.txt"]);
    let dir_candidates = complete_path_candidates("gam", &base);
    assert_eq!(dir_candidates.len(), 1);
    assert!(dir_candidates[0].starts_with("gamma"));
    assert!(dir_candidates[0].ends_with(std::path::MAIN_SEPARATOR));
    let absolute_prefix = base.join("alph").display().to_string();
    let absolute_candidates = complete_path_candidates(&absolute_prefix, &base);
    assert_eq!(absolute_candidates.len(), 1);
    assert!(Path::new(&absolute_candidates[0]).ends_with("alpha.txt"));

    let mut app = EngawaApp::new();
    app.workspace = Workspace::new(&base);
    let pid = app.workspace.columns[0].panels[0].id;
    app.open_path_prompt(pid);
    if let Some(Modal::Prompt { input, .. }) = app.modal.as_mut() {
        input.set_text("al");
        input.set_cursor(2);
    }
    let mut ctx = crate::headless::HeadlessContext::new(120, 30);
    let tab = KeyEvent {
        key: Key::Tab,
        ctrl: false,
        alt: false,
        shift: false,
    };
    app.modal_key_action(&mut ctx, tab);
    if let Some(Modal::Prompt { input, error, .. }) = app.modal.as_ref() {
        assert_eq!(input.text(), "alp");
        assert!(error.is_none());
    }
    app.modal_key_action(&mut ctx, tab);
    if let Some(Modal::Prompt { error, input, .. }) = app.modal.as_ref() {
        assert_eq!(input.text(), "alp");
        assert!(
            error
                .as_deref()
                .is_some_and(|error| error.contains("2 matches")),
            "{error:?}"
        );
    }
    if let Some(Modal::Prompt { input, .. }) = app.modal.as_mut() {
        input.set_text("alph");
        input.set_cursor(4);
    }
    app.modal_key_action(&mut ctx, tab);
    if let Some(Modal::Prompt { input, error, .. }) = app.modal.as_ref() {
        assert!(input.text().ends_with("alpha.txt"), "{:?}", input.text());
        assert!(error.is_none());
    }
    let _ = std::fs::remove_dir_all(base);
}

#[test]
fn places_favorite_dirfirst_and_copypath_actions_work() {
    let base = temp_base("places-actions");
    let child = base.join("child");
    std::fs::create_dir_all(&child).unwrap();
    std::fs::write(child.join("note.txt"), b"x").unwrap();
    let mut app = EngawaApp::new();
    app.workspace = Workspace::new(&base);
    let pid = app.workspace.columns[0].panels[0].id;
    let context = app.workspace.context_for_panel(pid).unwrap();

    app.execute_action("fav", &context).unwrap();
    assert!(app.workspace.is_favorite_dir(&base));
    app.execute_action("dirfirst", &context).unwrap();
    if let Some(PanelContent::Directory(dir)) = app.workspace.panel(pid).map(|panel| &panel.content)
    {
        assert!(!dir.dirs_first);
    }
    app.execute_action("dirfirst", &context).unwrap();

    app.execute_action("places", &context).unwrap();
    let places_panel = app.workspace.focus_panel.unwrap();
    let places_text = match &app.workspace.panel(places_panel).unwrap().content {
        PanelContent::Places(places) => places.buffer.text().to_string(),
        other => panic!("expected places panel, got {}", other.kind_name()),
    };
    assert!(places_text.contains(&base.display().to_string()));
    assert!(
        app.workspace
            .replace_places_with_directory(places_panel, base.clone())
    );
    assert!(matches!(
        app.workspace.panel(places_panel).map(|panel| &panel.content),
        Some(PanelContent::Directory(dir)) if dir.path == base
    ));

    if let Some(PanelContent::Directory(dir)) =
        app.workspace.panel_mut(pid).map(|panel| &mut panel.content)
    {
        dir.set_path(&child);
        dir.click_row(0, false, false);
    }
    let child_context = app.workspace.context_for_panel(pid).unwrap();
    app.execute_action("copypath", &child_context).unwrap();
    let mut ctx = crate::headless::HeadlessContext::new(120, 30);
    app.flush_pending_clipboards(&mut ctx);
    let expected_path = child.join("note.txt").display().to_string();
    assert_eq!(ctx.clipboard.as_deref(), Some(expected_path.as_str()));
    // Missing paths fail cleanly instead of launching a shell/application.
    assert!(crate::fs_ops::open_with_system(&base.join("missing")).is_err());
    assert!(crate::fs_ops::reveal_in_file_manager(&base.join("missing")).is_err());
    let _ = std::fs::remove_dir_all(base);
}

#[test]
fn hidden_selected_search_results_are_never_operated_on() {
    let base = temp_base("hidden-selection");
    let visible = base.join("alpha.txt");
    let hidden_one = base.join("beta.txt");
    let hidden_two = base.join("gamma.txt");
    for path in [&visible, &hidden_one, &hidden_two] {
        std::fs::write(path, b"x").unwrap();
    }
    let mut app = EngawaApp::new();
    app.workspace = Workspace::new(&base);
    let search = app.workspace.add_search_panel(None, base.clone());
    if let Some(PanelContent::Search(search)) = app
        .workspace
        .panel_mut(search)
        .map(|panel| &mut panel.content)
    {
        search.results = vec![visible.clone(), hidden_one.clone(), hidden_two.clone()];
        search.done = true;
        search.rebuild();
    }
    app.workspace.focus_panel = Some(search);
    let context = app.workspace.context_for_panel(search).unwrap();
    app.execute_action("all", &context).unwrap();
    if let Some(PanelContent::Search(search)) = app
        .workspace
        .panel_mut(search)
        .map(|panel| &mut panel.content)
    {
        search.result_filter = "alpha".into();
        search.rebuild();
        assert_eq!(search.visible_selected_paths(), vec![visible.clone()]);
        assert_eq!(
            search.hidden_selected_paths(),
            vec![hidden_one.clone(), hidden_two.clone()]
        );
    }

    // The visible selected item is operated on; hidden selected items are
    // reported and ignored rather than silently included.
    app.execute_action("rm", &context).unwrap();
    match app.modal.take() {
        Some(Modal::Confirm {
            message,
            purpose: ConfirmPurpose::Operation { plan },
            ..
        }) => {
            assert_eq!(plan.source_paths(), vec![visible.clone()]);
            assert!(
                message.contains("2 selected item(s) are hidden by the current filter (ignored)"),
                "{message}"
            );
            assert!(message.contains("alpha.txt"), "{message}");
            assert!(!message.contains("beta.txt"), "{message}");
            assert!(!message.contains("gamma.txt"), "{message}");
        }
        _ => panic!("expected delete confirmation for visible selection"),
    }

    // If every selected item is hidden, refuse instead of targeting
    // something else or silently operating on invisible files.
    if let Some(PanelContent::Search(search)) = app
        .workspace
        .panel_mut(search)
        .map(|panel| &mut panel.content)
    {
        search.selected.clear();
        search.selected.insert(hidden_one.clone());
        search.selected.insert(hidden_two.clone());
        search.rebuild();
    }
    let err = app.execute_action("rm", &context).unwrap_err();
    assert!(err.contains("hidden by the current filter"), "{err}");
    assert!(app.modal.is_none());
    let _ = std::fs::remove_dir_all(base);
}

#[test]
fn drag_move_builds_confirmed_operation_plan() {
    let base = temp_base("drag-plan");
    let source_dir = base.join("src");
    let dest_dir = base.join("dst");
    std::fs::create_dir_all(&source_dir).unwrap();
    std::fs::create_dir_all(&dest_dir).unwrap();
    let source = source_dir.join("payload.txt");
    std::fs::write(&source, b"payload").unwrap();
    let mut app = EngawaApp::new();
    app.workspace = Workspace::new(&source_dir);
    let source_panel = app.workspace.columns[0].panels[0].id;
    let right = app.workspace.columns[1].id;
    let dest_panel = app
        .workspace
        .add_directory_panel(Some(right), dest_dir.clone());
    let mut ctx = crate::headless::HeadlessContext::new(120, 34);
    let mut screen = Buffer::new(120, 34);
    let mut view = screen.view();
    app.draw(&mut view);
    let layout = app.workspace.layout(120, 34, 0);
    let dest_geom = layout.panel(dest_panel).unwrap();
    let drop = test_mouse(
        dest_geom.content.x + 2,
        dest_geom.content.y + 2,
        MouseKind::Up(MouseButton::Left),
    );
    app.file_drag = Some(FileDragState {
        source_panel,
        sources: vec![source.clone()],
        hover_drop: None,
        gesture: DragGesture::Left,
    });
    app.finish_file_drag(&layout, drop);
    match app.modal.as_ref() {
        Some(Modal::Confirm {
            title,
            message,
            purpose: ConfirmPurpose::Operation { plan },
            allow_skip,
        }) => {
            assert!(!allow_skip);
            assert_eq!(plan.kind, OperationKind::Move);
            assert_eq!(plan.confirmation, ConfirmationPolicy::Danger);
            assert_eq!(plan.source_paths(), vec![source.clone()]);
            assert_eq!(plan.target.as_deref(), Some(dest_dir.as_path()));
            assert_eq!(plan.entries.len(), 1);
            assert_eq!(plan.entries[0].source_len, 7);
            assert!(!plan.entries[0].source_is_dir);
            assert!(title.contains("Confirm move"), "{title}");
            assert!(message.contains("1 dragged item(s)"), "{message}");
            assert!(message.contains(&source.display().to_string()));
        }
        _ => panic!("expected drag move confirmation"),
    }
    assert!(source.exists());
    assert!(!dest_dir.join("payload.txt").exists());
    app.submit_confirm(&mut ctx, false);
    let tasks = app.tasks.snapshot();
    assert_eq!(tasks.len(), 1);
    let rec = app
        .tasks
        .wait_for(tasks[0].id, std::time::Duration::from_secs(5))
        .unwrap();
    assert_eq!(rec.status, TaskStatus::Done);
    assert!(!source.exists());
    assert_eq!(
        std::fs::read(dest_dir.join("payload.txt")).unwrap(),
        b"payload"
    );
    let _ = std::fs::remove_dir_all(base);
}

#[test]
fn keymap_routes_shortcuts_and_custom_bindings_through_dispatcher() {
    let base = temp_base("keymap-dispatch");
    std::fs::write(base.join("alpha.txt"), b"a").unwrap();
    let mut app = EngawaApp::new();
    app.workspace = Workspace::new(&base);
    let pid = app.workspace.columns[0].panels[0].id;
    app.workspace.focus_panel = Some(pid);
    app.workspace.focus_command = None;
    let mut ctx = crate::headless::HeadlessContext::new(100, 30);

    // Default global binding F1 -> help.
    app.handle_key(&mut ctx, test_key(Key::F(1)));
    let action = app.last_action.as_ref().expect("dispatched help");
    assert_eq!(action.name, "help");
    assert_eq!(action.source, ActionSource::Shortcut);
    assert!(
        app.workspace
            .columns
            .iter()
            .flat_map(|c| c.panels.iter())
            .any(|panel| matches!(panel.content, PanelContent::Help(_)))
    );

    // Default Directory binding F5 -> ls.
    app.workspace.focus_panel = Some(pid);
    app.workspace.focus_command = None;
    app.handle_key(&mut ctx, test_key(Key::F(5)));
    let action = app.last_action.as_ref().expect("dispatched ls");
    assert_eq!(action.name, "ls");
    assert_eq!(action.source, ActionSource::Shortcut);
    assert_eq!(app.status, "Directory refreshed");

    // Runtime-configurable binding via bind-key.
    app.bind_key(KeyScope::Directory, "F6", "hash").unwrap();
    assert_eq!(
        app.keymap().resolve(
            &[KeyScope::Directory, KeyScope::Global],
            KeyChord::parse("F6").unwrap()
        ),
        Some("hash")
    );
    app.handle_key(&mut ctx, test_key(Key::F(6)));
    let action = app.last_action.as_ref().expect("dispatched hash");
    assert_eq!(action.name, "hash");
    assert_eq!(action.source, ActionSource::Shortcut);
    assert_eq!(app.tasks.snapshot().len(), 1);

    // Direct non-shortcut entry points also pass through the dispatcher
    // with their source recorded.
    let context = app.workspace.context_for_panel(pid).unwrap();
    let reply = app.handle_host_payload(HostPayload::Action {
        name: "ls".into(),
        context: context.clone(),
    });
    assert!(matches!(reply, HostReply::Void));
    assert_eq!(
        app.last_action.as_ref().map(|action| action.source),
        Some(ActionSource::Scheme)
    );
    let response = app.handle_ipc_request(crate::ipc::IpcRequest::InvokeCommand {
        panel: Some(pid.0),
        name: "ls".into(),
    });
    assert!(matches!(response, crate::ipc::IpcResponse::Ok(_)));
    assert_eq!(
        app.last_action.as_ref().map(|action| action.source),
        Some(ActionSource::Ipc)
    );
    let _ = std::fs::remove_dir_all(base);
}

#[test]
fn bind_key_host_message_installs_custom_shortcut() {
    let base = temp_base("scheme-bind-key");
    std::fs::write(base.join("alpha.txt"), b"a").unwrap();
    let mut app = EngawaApp::new_headless(&base);
    let mut ctx = crate::headless::HeadlessContext::new(100, 30);
    app.handle_event(&mut ctx, Event::Tick);
    assert!(
        crate::scheme::builtin_names()
            .iter()
            .any(|name| name == "bind-key"),
        "Scheme bind-key builtin must be registered"
    );
    let reply = app.handle_host_payload(HostPayload::BindKey {
        scope: "Directory".into(),
        chord: "F6".into(),
        command: "ls".into(),
    });
    assert!(matches!(reply, HostReply::Void));
    let chord = KeyChord::parse("F6").unwrap();
    assert_eq!(
        app.keymap().resolve(&[KeyScope::Directory], chord),
        Some("ls")
    );
    let pid = app.workspace.columns[0].panels[0].id;
    app.workspace.focus_panel = Some(pid);
    app.workspace.focus_command = None;
    app.handle_key(&mut ctx, test_key(Key::F(6)));
    assert_eq!(
        app.last_action.as_ref().map(|action| action.name.as_str()),
        Some("ls")
    );
    assert_eq!(
        app.last_action.as_ref().map(|action| action.source),
        Some(ActionSource::Shortcut)
    );
    let bad_scope = app.handle_host_payload(HostPayload::BindKey {
        scope: "no-such-scope".into(),
        chord: "F6".into(),
        command: "ls".into(),
    });
    assert!(matches!(bad_scope, HostReply::Err(_)));
    let _ = std::fs::remove_dir_all(base);
}

#[test]
fn command_availability_and_hover_hint_explain_unavailable_actions() {
    let base = temp_base("command-hints");
    std::fs::write(base.join("alpha.txt"), b"a").unwrap();
    let mut app = EngawaApp::new();
    app.workspace = Workspace::new(&base);
    let pid = app.workspace.columns[0].panels[0].id;
    app.workspace.focus_panel = Some(pid);
    app.workspace.focus_command = None;
    let context = app.workspace.context_for_panel(pid).unwrap();

    let cmp = app.command_hint("cmp", &context);
    assert!(
        cmp.contains("Open a Compare panel for exactly two selected items"),
        "{cmp}"
    );
    assert!(cmp.contains("unavailable"), "{cmp}");
    assert!(cmp.contains("requires exactly 2"), "{cmp}");
    let paste = app.command_hint("paste", &context);
    assert!(paste.contains("unavailable"), "{paste}");
    assert!(paste.contains("file clipboard is empty"), "{paste}");
    let help = app.command_hint("help", &context);
    assert!(
        help.contains("List commands for the current context"),
        "{help}"
    );
    assert!(!help.contains("unavailable"), "{help}");

    // Hovering a command bar token shows its summary in the drag strip.
    app.workspace.global_command.set_text("help");
    app.refresh_command_annotations();
    let mut screen = Buffer::new(100, 30);
    let mut view = screen.view();
    app.draw(&mut view);
    let mut ctx = crate::headless::HeadlessContext::new(100, 30);
    app.handle_mouse(&mut ctx, test_mouse(1, 0, MouseKind::Move));
    let hint = app.hover_hint.clone().expect("command hover hint");
    assert!(hint.contains("help — List commands"), "{hint}");
    let _ = std::fs::remove_dir_all(base);
}

#[test]
fn conflict_modal_supports_overwrite_all_and_skip_all() {
    let base = temp_base("conflict-all");
    let src = base.join("src");
    let dst = base.join("dst");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::create_dir_all(&dst).unwrap();
    let first = src.join("first.txt");
    let second = src.join("second.txt");
    let fresh = src.join("fresh.txt");
    std::fs::write(&first, b"new-first").unwrap();
    std::fs::write(&second, b"new-second").unwrap();
    std::fs::write(&fresh, b"fresh").unwrap();
    std::fs::write(dst.join("first.txt"), b"old-first").unwrap();
    std::fs::write(dst.join("second.txt"), b"old-second").unwrap();
    let mut app = EngawaApp::new();
    app.workspace = Workspace::new(&src);
    let mut ctx = crate::headless::HeadlessContext::new(120, 34);
    let sources = vec![first.clone(), second.clone(), fresh.clone()];

    // K skips every conflicting file while still copying non-conflicting
    // files from the same plan.
    app.request_transfer(sources.clone(), dst.clone(), false);
    let plan_panel = app.workspace.focus_panel.expect("operation plan panel");
    let plan_context = app.workspace.context_for_panel(plan_panel).unwrap();
    app.execute_action("apply", &plan_context).unwrap();
    assert!(matches!(
        app.modal,
        Some(Modal::Confirm {
            purpose: ConfirmPurpose::ResolveConflict { .. },
            ..
        })
    ));
    app.handle_key(&mut ctx, test_key(Key::Char('k')));
    assert!(app.modal.is_none());
    let tasks = app.tasks.snapshot();
    assert_eq!(tasks.len(), 1, "only the fresh file should be copied");
    let rec = app
        .tasks
        .wait_for(tasks[0].id, std::time::Duration::from_secs(5))
        .unwrap();
    assert_eq!(rec.status, TaskStatus::Done, "{:?}", rec.message);
    assert_eq!(std::fs::read(dst.join("first.txt")).unwrap(), b"old-first");
    assert_eq!(
        std::fs::read(dst.join("second.txt")).unwrap(),
        b"old-second"
    );
    assert_eq!(std::fs::read(dst.join("fresh.txt")).unwrap(), b"fresh");

    // O overwrites all conflicts and copies the non-conflicting file.
    app.tasks.clear_finished();
    app.request_transfer(sources, dst.clone(), false);
    let plan_panel = app.workspace.focus_panel.expect("operation plan panel");
    let plan_context = app.workspace.context_for_panel(plan_panel).unwrap();
    app.execute_action("apply", &plan_context).unwrap();
    app.handle_key(&mut ctx, test_key(Key::Char('o')));
    let tasks = app.tasks.snapshot();
    assert_eq!(tasks.len(), 3);
    for task in tasks {
        let rec = app
            .tasks
            .wait_for(task.id, std::time::Duration::from_secs(5))
            .unwrap();
        assert_eq!(rec.status, TaskStatus::Done, "{:?}", rec.message);
    }
    assert_eq!(std::fs::read(dst.join("first.txt")).unwrap(), b"new-first");
    assert_eq!(
        std::fs::read(dst.join("second.txt")).unwrap(),
        b"new-second"
    );
    assert_eq!(std::fs::read(dst.join("fresh.txt")).unwrap(), b"fresh");
    let _ = std::fs::remove_dir_all(base);
}

#[test]
fn preview_panel_follows_cursor_pins_and_accepts_manual_drop() {
    let base = temp_base("preview-modes");
    let alpha = base.join("alpha.txt");
    let beta = base.join("beta.txt");
    let manual = base.join("manual.txt");
    std::fs::write(&alpha, "alpha-content").unwrap();
    std::fs::write(&beta, "beta-content").unwrap();
    std::fs::write(&manual, "manual-content").unwrap();
    let mut app = EngawaApp::new();
    app.workspace = Workspace::new(&base);
    let dir_panel = app.workspace.columns[0].panels[0].id;
    app.workspace.focus_panel = Some(dir_panel);
    app.workspace.focus_command = None;
    let dir_ctx = app.workspace.context_for_panel(dir_panel).unwrap();

    app.execute_action("preview", &dir_ctx).unwrap();
    let preview_panel = app.workspace.preview_panel().expect("preview panel");
    let preview_state = |app: &EngawaApp| match &app.workspace.panel(preview_panel).unwrap().content
    {
        PanelContent::Preview(preview) => (
            preview.mode,
            preview.path.clone(),
            preview.buffer.text().to_string(),
        ),
        _ => panic!("expected preview panel"),
    };
    let (mode, path, text) = preview_state(&app);
    assert_eq!(mode, crate::panels::PreviewMode::Follow);
    assert_eq!(path.as_deref(), Some(alpha.as_path()));
    assert!(text.contains("alpha-content"), "{text}");
    assert!(
        app.workspace
            .panel(preview_panel)
            .unwrap()
            .title()
            .contains("Follow"),
        "{}",
        app.workspace.panel(preview_panel).unwrap().title()
    );

    // Moving the directory cursor updates Follow preview without stealing focus.
    app.workspace.focus_panel = Some(dir_panel);
    if let Some(PanelContent::Directory(dir)) = app
        .workspace
        .panel_mut(dir_panel)
        .map(|panel| &mut panel.content)
    {
        dir.move_cursor(1, false);
    }
    app.workspace.sync_preview_panels();
    assert_eq!(app.workspace.focus_panel, Some(dir_panel));
    let (mode, path, text) = preview_state(&app);
    assert_eq!(mode, crate::panels::PreviewMode::Follow);
    assert_eq!(path.as_deref(), Some(beta.as_path()));
    assert!(text.contains("beta-content"), "{text}");

    // Pin freezes the preview; moving the cursor no longer changes it.
    let preview_ctx = app.workspace.context_for_panel(preview_panel).unwrap();
    app.execute_action("pin", &preview_ctx).unwrap();
    assert_eq!(preview_state(&app).0, crate::panels::PreviewMode::Pin);
    if let Some(PanelContent::Directory(dir)) = app
        .workspace
        .panel_mut(dir_panel)
        .map(|panel| &mut panel.content)
    {
        dir.move_cursor(-1, false);
    }
    app.workspace.sync_preview_panels();
    let (mode, path, text) = preview_state(&app);
    assert_eq!(mode, crate::panels::PreviewMode::Pin);
    assert_eq!(path.as_deref(), Some(beta.as_path()));
    assert!(text.contains("beta-content"), "{text}");

    // Toggling pin resumes Follow and immediately follows the current cursor.
    app.execute_action("pin", &preview_ctx).unwrap();
    app.workspace.sync_preview_panels();
    let (mode, path, text) = preview_state(&app);
    assert_eq!(mode, crate::panels::PreviewMode::Follow);
    assert_eq!(path.as_deref(), Some(alpha.as_path()));
    assert!(text.contains("alpha-content"), "{text}");

    // Dropping/opening a file onto a Preview panel pins it as Manual.
    app.open_paths_at_panel(preview_panel, vec![manual.clone()]);
    let (mode, path, text) = preview_state(&app);
    assert_eq!(mode, crate::panels::PreviewMode::Manual);
    assert_eq!(path.as_deref(), Some(manual.as_path()));
    assert!(text.contains("manual-content"), "{text}");
    if let Some(PanelContent::Directory(dir)) = app
        .workspace
        .panel_mut(dir_panel)
        .map(|panel| &mut panel.content)
    {
        dir.move_cursor(1, false);
    }
    app.workspace.sync_preview_panels();
    let (mode, path, _) = preview_state(&app);
    assert_eq!(mode, crate::panels::PreviewMode::Manual);
    assert_eq!(path.as_deref(), Some(manual.as_path()));

    // Preview mode/path/follow source persist with the workspace layout.
    let persisted = app.workspace.serialize_persistence();
    let mut restored = Workspace::new(&base);
    assert!(restored.restore_persistence(&persisted));
    let restored_preview = restored.preview_panel().expect("restored preview");
    match &restored.panel(restored_preview).unwrap().content {
        PanelContent::Preview(preview) => {
            assert_eq!(preview.mode, crate::panels::PreviewMode::Manual);
            assert_eq!(preview.path.as_deref(), Some(manual.as_path()));
        }
        _ => panic!("expected restored preview"),
    }
    let _ = std::fs::remove_dir_all(base);
}

#[test]
fn f3_opens_persistent_preview_through_keymap() {
    let base = temp_base("preview-f3");
    std::fs::write(base.join("note.txt"), b"hello preview").unwrap();
    let mut app = EngawaApp::new();
    app.workspace = Workspace::new(&base);
    let dir_panel = app.workspace.columns[0].panels[0].id;
    app.workspace.focus_panel = Some(dir_panel);
    app.workspace.focus_command = None;
    let mut ctx = crate::headless::HeadlessContext::new(100, 30);
    app.handle_key(&mut ctx, test_key(Key::F(3)));
    assert_eq!(
        app.last_action.as_ref().map(|action| action.name.as_str()),
        Some("preview")
    );
    assert_eq!(
        app.last_action.as_ref().map(|action| action.source),
        Some(ActionSource::Shortcut)
    );
    let preview_panel = app.workspace.preview_panel().expect("preview panel");
    match &app.workspace.panel(preview_panel).unwrap().content {
        PanelContent::Preview(preview) => {
            assert_eq!(preview.mode, crate::panels::PreviewMode::Follow);
            assert!(preview.buffer.text().contains("hello preview"));
        }
        _ => panic!("expected preview panel"),
    }
    let _ = std::fs::remove_dir_all(base);
}

#[test]
fn quick_command_selector_filters_shows_shortcuts_and_dispatches() {
    let base = temp_base("quick-command");
    let mut app = EngawaApp::new();
    app.workspace = Workspace::new(&base);
    let dir_panel = app.workspace.columns[0].panels[0].id;
    app.workspace.focus_panel = Some(dir_panel);
    app.workspace.focus_command = None;
    let mut ctx = crate::headless::HeadlessContext::new(120, 34);

    app.handle_key(
        &mut ctx,
        KeyEvent {
            key: Key::Char('P'),
            ctrl: true,
            alt: false,
            shift: true,
        },
    );
    assert_eq!(
        app.last_action.as_ref().map(|action| action.name.as_str()),
        Some("more")
    );
    assert_eq!(
        app.last_action.as_ref().map(|action| action.source),
        Some(ActionSource::Shortcut)
    );
    match &app.modal {
        Some(Modal::QuickPick(state)) => {
            assert_eq!(state.kind, QuickPickKind::Command);
            let find = state
                .items
                .iter()
                .find(|item| item.label == "find")
                .expect("find command item");
            assert!(
                find.detail.contains("Find in this directory"),
                "{}",
                find.detail
            );
            assert!(
                find.detail.contains("Ctrl+F (Directory)"),
                "{}",
                find.detail
            );
            assert!(state.items.iter().any(|item| item.label == "more"));
            assert!(state.items.iter().any(|item| item.label == "locate"));
        }
        _ => panic!("expected quick command picker"),
    }
    for ch in "mkd".chars() {
        app.handle_key(&mut ctx, test_key(Key::Char(ch)));
    }
    {
        let Some(Modal::QuickPick(state)) = app.modal.as_ref() else {
            panic!("expected quick command picker");
        };
        assert_eq!(state.input.text(), "mkd");
        assert_eq!(
            state.selected_item().map(|item| item.label.as_str()),
            Some("mkdir")
        );
    }
    let mut screen = Buffer::new(120, 34);
    let mut view = screen.view();
    app.draw(&mut view);
    let rendered: String = (0..34)
        .map(|y| (0..120).map(|x| screen.cell(x, y).ch).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(rendered.contains("Commands"), "{rendered}");
    assert!(rendered.contains("mkdir"), "{rendered}");
    assert!(rendered.contains("Create a directory"), "{rendered}");

    app.handle_key(&mut ctx, test_key(Key::Enter));
    assert_eq!(
        app.last_action.as_ref().map(|action| action.name.as_str()),
        Some("mkdir")
    );
    assert_eq!(
        app.last_action.as_ref().map(|action| action.source),
        Some(ActionSource::Picker)
    );
    assert!(matches!(
        app.modal,
        Some(Modal::Prompt {
            purpose: PromptPurpose::Mkdir { .. },
            ..
        })
    ));

    // Commands unavailable in the invocation context stay visible but are
    // refused when submitted, with the reason shown in the picker.
    app.modal = None;
    let search = app.workspace.add_search_panel(None, base.clone());
    let search_ctx = app.workspace.context_for_panel(search).unwrap();
    app.execute_action("more", &search_ctx).unwrap();
    {
        let Some(Modal::QuickPick(state)) = app.modal.as_mut() else {
            panic!("expected quick command picker");
        };
        state.input.set_text("wdir");
        state.refresh_filtered(true);
        let item = state.selected_item().expect("wdir item");
        assert_eq!(item.label, "wdir");
        assert!(item.unavailable.is_some());
    }
    app.handle_key(&mut ctx, test_key(Key::Enter));
    match &app.modal {
        Some(Modal::QuickPick(state)) => {
            assert!(
                state
                    .error
                    .as_deref()
                    .is_some_and(|error| error.contains("wdir")),
                "{:?}",
                state.error
            );
        }
        _ => panic!("picker should stay open for unavailable command"),
    }
    app.handle_key(&mut ctx, test_key(Key::Esc));
    assert!(app.modal.is_none());
    std::fs::remove_dir_all(base).unwrap();
}

#[test]
fn quick_file_locate_scans_filters_and_opens_file_and_directory() {
    let base = temp_base("quick-locate");
    std::fs::create_dir_all(base.join("src")).unwrap();
    std::fs::write(base.join("alpha.txt"), b"a").unwrap();
    let main = base.join("src").join("main.rs");
    std::fs::write(&main, b"fn main() {}\n").unwrap();
    let mut app = EngawaApp::new();
    app.workspace = Workspace::new(&base);
    let dir_panel = app.workspace.columns[0].panels[0].id;
    app.workspace.focus_panel = Some(dir_panel);
    app.workspace.focus_command = None;
    let mut ctx = crate::headless::HeadlessContext::new(120, 34);
    let wait_scan = |app: &mut EngawaApp, ctx: &mut crate::headless::HeadlessContext| {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            app.process_background(ctx);
            let done = matches!(
                &app.modal,
                Some(Modal::QuickPick(state))
                    if state.kind == QuickPickKind::Locate && !state.loading
            );
            if done {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "locate scan did not finish"
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    };

    app.handle_key(
        &mut ctx,
        KeyEvent {
            key: Key::Char('p'),
            ctrl: true,
            alt: false,
            shift: false,
        },
    );
    assert_eq!(
        app.last_action.as_ref().map(|action| action.name.as_str()),
        Some("locate")
    );
    match &app.modal {
        Some(Modal::QuickPick(state)) => {
            assert_eq!(state.kind, QuickPickKind::Locate);
            assert_eq!(state.root.as_deref(), Some(base.as_path()));
        }
        _ => panic!("expected locate picker"),
    }
    wait_scan(&mut app, &mut ctx);
    {
        let Some(Modal::QuickPick(state)) = app.modal.as_mut() else {
            panic!("expected locate picker");
        };
        let labels: Vec<&str> = state.items.iter().map(|item| item.label.as_str()).collect();
        assert!(labels.contains(&"alpha.txt"), "{labels:?}");
        assert!(
            labels.iter().any(|label| label.ends_with("main.rs")),
            "{labels:?}"
        );
        state.input.set_text("main");
        state.refresh_filtered(true);
        assert!(
            state
                .selected_item()
                .is_some_and(|item| item.label.ends_with("main.rs")),
            "{:?}",
            state.selected_item().map(|item| &item.label)
        );
    }
    let mut screen = Buffer::new(120, 34);
    let mut view = screen.view();
    app.draw(&mut view);
    let rendered: String = (0..34)
        .map(|y| (0..120).map(|x| screen.cell(x, y).ch).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(rendered.contains("Locate in"), "{rendered}");
    assert!(rendered.contains("main.rs"), "{rendered}");
    app.handle_key(&mut ctx, test_key(Key::Enter));
    let editor = app.workspace.focus_panel.expect("editor focused");
    match &app.workspace.panel(editor).unwrap().content {
        PanelContent::Editor(editor) => {
            assert_eq!(editor.path.as_deref(), Some(main.as_path()))
        }
        _ => panic!("expected editor panel"),
    }

    // Locating a directory from a Directory context navigates it in place.
    let dir_ctx = app.workspace.context_for_panel(dir_panel).unwrap();
    app.execute_action("locate", &dir_ctx).unwrap();
    wait_scan(&mut app, &mut ctx);
    {
        let Some(Modal::QuickPick(state)) = app.modal.as_mut() else {
            panic!("expected locate picker");
        };
        state.input.set_text("src");
        state.refresh_filtered(true);
        assert!(
            state
                .selected_item()
                .is_some_and(|item| item.label == "src/"),
            "{:?}",
            state.selected_item().map(|item| &item.label)
        );
    }
    app.handle_key(&mut ctx, test_key(Key::Enter));
    assert_eq!(app.workspace.focus_panel, Some(dir_panel));
    match &app.workspace.panel(dir_panel).unwrap().content {
        PanelContent::Directory(dir) => assert_eq!(dir.path, base.join("src")),
        _ => panic!("expected directory panel"),
    }
    std::fs::remove_dir_all(base).unwrap();
}

#[test]
fn colleft_and_colright_reorder_columns() {
    let mut app = EngawaApp::new();
    let first = app.workspace.columns[0].id;
    let second = app.workspace.columns[1].id;
    app.execute_action("colright", &InvocationContext::Column { column: first.0 })
        .unwrap();
    assert_eq!(app.workspace.columns[0].id, second);
    assert_eq!(app.workspace.columns[1].id, first);
    app.execute_action("colleft", &InvocationContext::Column { column: first.0 })
        .unwrap();
    assert_eq!(app.workspace.columns[0].id, first);
}

#[test]
fn properties_command_opens_refreshes_and_supports_selection_summary() {
    let base = temp_base("properties-command");
    let file = base.join("note.txt");
    let sub = base.join("sub");
    std::fs::create_dir_all(&sub).unwrap();
    std::fs::write(&file, b"hello").unwrap();
    let mut app = EngawaApp::new();
    app.workspace = Workspace::new(&base);
    let dir_panel = app.workspace.columns[0].panels[0].id;
    if let Some(PanelContent::Directory(dir)) = app
        .workspace
        .panel_mut(dir_panel)
        .map(|panel| &mut panel.content)
    {
        let index = dir
            .entries
            .iter()
            .position(|entry| entry.name == "note.txt")
            .unwrap();
        dir.click_row(index, false, false);
    }
    app.workspace.focus_panel = Some(dir_panel);
    let dir_ctx = app.workspace.context_for_panel(dir_panel).unwrap();
    app.execute_action("props", &dir_ctx).unwrap();
    let props_panel = app.workspace.focus_panel.expect("properties panel");
    assert_eq!(
        app.workspace.panel(props_panel).unwrap().title(),
        "Properties (1)"
    );
    match &app.workspace.panel(props_panel).unwrap().content {
        PanelContent::Properties(properties) => {
            assert_eq!(properties.paths, vec![file.clone()]);
            let text = properties.buffer.text();
            assert!(text.contains(&file.display().to_string()), "{text}");
            assert!(text.contains("type: file"), "{text}");
            assert!(text.contains("size: 5 (5 B)"), "{text}");
            assert!(text.contains("encoding: utf-8"), "{text}");
            assert!(text.contains("hash: fnv1a64:"), "{text}");
        }
        _ => panic!("expected properties panel"),
    }
    // Re-running `props` in a Properties panel refreshes metadata in place.
    std::fs::write(&file, b"hello world").unwrap();
    let props_ctx = app.workspace.context_for_panel(props_panel).unwrap();
    app.execute_action("props", &props_ctx).unwrap();
    match &app.workspace.panel(props_panel).unwrap().content {
        PanelContent::Properties(properties) => {
            assert!(properties.buffer.text().contains("size: 11 (11 B)"));
        }
        _ => panic!("expected properties panel"),
    }
    assert!(
        app.status.contains("Properties refreshed"),
        "{}",
        app.status
    );

    // Explicit selection opens a multi-item summary in a new panel.
    app.workspace.focus_panel = Some(dir_panel);
    app.execute_action("all", &dir_ctx).unwrap();
    app.execute_action("props", &dir_ctx).unwrap();
    let multi_panel = app.workspace.focus_panel.expect("properties panel");
    assert_ne!(multi_panel, props_panel);
    assert_eq!(
        app.workspace.panel(multi_panel).unwrap().title(),
        "Properties (2)"
    );
    match &app.workspace.panel(multi_panel).unwrap().content {
        PanelContent::Properties(properties) => {
            assert_eq!(properties.paths.len(), 2);
            let text = properties.buffer.text();
            assert!(text.contains("items: 2"), "{text}");
            assert!(text.contains("files: 1"), "{text}");
            assert!(text.contains("directories: 1"), "{text}");
            assert!(text.contains("recursive"), "{text}");
        }
        _ => panic!("expected properties panel"),
    }
    std::fs::remove_dir_all(base).unwrap();
}

fn wait_for_compare_loaded(app: &mut EngawaApp, panel: PanelId) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let loading = match app.workspace.panel(panel).map(|panel| &panel.content) {
            Some(PanelContent::Compare(compare)) => compare.loading,
            _ => panic!("expected compare panel"),
        };
        if !loading {
            return;
        }
        app.workspace.poll_compare_panels();
        assert!(
            std::time::Instant::now() < deadline,
            "compare panel timed out"
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

fn select_compare_entry(app: &mut EngawaApp, panel: PanelId, relative: &str) {
    let Some(PanelContent::Compare(compare)) = app
        .workspace
        .panel_mut(panel)
        .map(|panel| &mut panel.content)
    else {
        panic!("expected compare panel");
    };
    let index = compare
        .entries
        .iter()
        .position(|entry| entry.relative == Path::new(relative))
        .unwrap_or_else(|| panic!("missing compare entry {relative}"));
    compare.set_cursor_entry(index);
}

#[test]
fn cmp_action_opens_compare_panel_for_two_selected_items() {
    let base = temp_base("cmp-open");
    let alpha = base.join("alpha.txt");
    let beta = base.join("beta.txt");
    std::fs::write(&alpha, b"alpha").unwrap();
    std::fs::write(&beta, b"beta!").unwrap();
    let mut app = EngawaApp::new();
    app.workspace = Workspace::new(&base);
    let dir_panel = app.workspace.columns[0].panels[0].id;
    if let Some(PanelContent::Directory(dir)) = app
        .workspace
        .panel_mut(dir_panel)
        .map(|panel| &mut panel.content)
    {
        let first = dir
            .entries
            .iter()
            .position(|entry| entry.name == "alpha.txt")
            .unwrap();
        let second = dir
            .entries
            .iter()
            .position(|entry| entry.name == "beta.txt")
            .unwrap();
        dir.click_row(first, false, false);
        dir.click_row(second, true, false);
    }
    app.workspace.focus_panel = Some(dir_panel);
    let dir_ctx = app.workspace.context_for_panel(dir_panel).unwrap();
    app.execute_action("cmp", &dir_ctx).unwrap();
    let compare_panel = app.workspace.focus_panel.expect("compare panel");
    assert_eq!(
        app.workspace.panel(compare_panel).unwrap().kind_name(),
        "compare"
    );
    assert_eq!(
        app.workspace.panel(compare_panel).unwrap().title(),
        "Compare alpha.txt ↔ beta.txt"
    );
    assert_eq!(
        app.workspace.panel(compare_panel).unwrap().command.text(),
        "next prev left right sync"
    );
    wait_for_compare_loaded(&mut app, compare_panel);
    match &app.workspace.panel(compare_panel).unwrap().content {
        PanelContent::Compare(compare) => {
            assert_eq!(compare.left, alpha);
            assert_eq!(compare.right, beta);
            assert_eq!(compare.entries.len(), 1);
            assert_eq!(
                compare.entries[0].status,
                crate::compare::CompareStatus::Modified
            );
            let text = compare.buffer.text();
            assert!(text.contains("[Modified"), "{text}");
            assert!(text.contains("differs at byte offset"), "{text}");
        }
        _ => panic!("expected compare panel"),
    }
    let compare_ctx = app.workspace.context_for_panel(compare_panel).unwrap();
    assert!(matches!(
        compare_ctx,
        InvocationContext::Panel { ref kind, .. } if kind == "compare"
    ));
    std::fs::remove_dir_all(base).unwrap();
}

#[test]
fn compare_panel_navigates_modes_syncs_selectively_and_exports_differences() {
    let base = temp_base("compare-actions");
    let left = base.join("left");
    let right = base.join("right");
    std::fs::create_dir_all(left.join("nested")).unwrap();
    std::fs::create_dir_all(&right).unwrap();
    std::fs::write(left.join("a.txt"), b"same").unwrap();
    std::fs::write(right.join("a.txt"), b"same").unwrap();
    std::fs::write(left.join("changed.txt"), b"left-new").unwrap();
    std::fs::write(right.join("changed.txt"), b"right-old").unwrap();
    std::fs::write(left.join("pull.txt"), b"left-side").unwrap();
    std::fs::write(right.join("pull.txt"), b"right-source").unwrap();
    std::fs::write(left.join("both.txt"), b"left-both").unwrap();
    std::fs::write(right.join("both.txt"), b"right-both").unwrap();
    std::fs::write(left.join("only-left.txt"), b"added").unwrap();
    std::fs::write(right.join("only-right.txt"), b"extra").unwrap();
    std::fs::write(left.join("nested").join("deep.txt"), b"deep").unwrap();
    let mut app = EngawaApp::new();
    app.workspace = Workspace::new(&left);
    let compare_panel = app
        .workspace
        .add_compare_panel(None, left.clone(), right.clone());
    app.workspace.focus_panel = Some(compare_panel);
    let mut ctx = crate::headless::HeadlessContext::new(140, 42);
    wait_for_compare_loaded(&mut app, compare_panel);
    let compare_ctx = app.workspace.context_for_panel(compare_panel).unwrap();
    let (difference_count, total_entries) =
        match &app.workspace.panel(compare_panel).unwrap().content {
            PanelContent::Compare(compare) => (
                compare
                    .entries
                    .iter()
                    .filter(|entry| !entry.status.equal())
                    .count(),
                compare.entries.len(),
            ),
            _ => panic!("expected compare panel"),
        };
    assert!(difference_count >= 7, "{difference_count}");
    assert!(total_entries > difference_count);

    // `next` / `prev` jump between differences and wrap around.
    app.execute_action("next", &compare_ctx).unwrap();
    assert!(
        app.status.contains("Compare difference 1 of"),
        "{}",
        app.status
    );
    let first_diff_cursor = match &app.workspace.panel(compare_panel).unwrap().content {
        PanelContent::Compare(compare) => compare.cursor,
        _ => 0,
    };
    assert_eq!(first_diff_cursor, 1, "cursor 0 is the equal a.txt entry");
    app.execute_action("prev", &compare_ctx).unwrap();
    assert!(
        app.status.contains(&format!("of {difference_count}")),
        "{}",
        app.status
    );
    let wrapped_cursor = match &app.workspace.panel(compare_panel).unwrap().content {
        PanelContent::Compare(compare) => compare.cursor,
        _ => 0,
    };
    assert_ne!(wrapped_cursor, first_diff_cursor);

    // Differences-only filtering hides equal entries and restores on toggle.
    app.execute_action("diff", &compare_ctx).unwrap();
    match &app.workspace.panel(compare_panel).unwrap().content {
        PanelContent::Compare(compare) => {
            assert!(compare.only_differences);
            assert_eq!(compare.visible_indices().len(), difference_count);
            assert!(compare.buffer.text().contains("differences only"));
        }
        _ => panic!("expected compare panel"),
    }
    app.execute_action("diff", &compare_ctx).unwrap();

    // Mode cycling runs the worker and reaches size/time modes.
    app.execute_action("mode", &compare_ctx).unwrap();
    assert!(app.status.contains("size"), "{}", app.status);
    wait_for_compare_loaded(&mut app, compare_panel);
    assert!(matches!(
        &app.workspace.panel(compare_panel).unwrap().content,
        PanelContent::Compare(compare) if compare.mode == crate::compare::CompareMode::Size
    ));
    app.execute_action("mode", &compare_ctx).unwrap();
    wait_for_compare_loaded(&mut app, compare_panel);
    assert!(matches!(
        &app.workspace.panel(compare_panel).unwrap().content,
        PanelContent::Compare(compare) if compare.mode == crate::compare::CompareMode::Time
    ));
    app.execute_action("mode", &compare_ctx).unwrap();
    wait_for_compare_loaded(&mut app, compare_panel);
    assert!(matches!(
        &app.workspace.panel(compare_panel).unwrap().content,
        PanelContent::Compare(compare) if compare.mode == crate::compare::CompareMode::Content
    ));

    // `sync` copies an entry that exists on only one side and refreshes.
    select_compare_entry(&mut app, compare_panel, "only-left.txt");
    app.execute_action("sync", &compare_ctx).unwrap();
    let tasks = app.tasks.snapshot();
    assert_eq!(tasks.len(), 1);
    let rec = app
        .tasks
        .wait_for(tasks[0].id, std::time::Duration::from_secs(5))
        .unwrap();
    assert_eq!(rec.status, TaskStatus::Done, "{:?}", rec.message);
    app.process_background(&mut ctx);
    wait_for_compare_loaded(&mut app, compare_panel);
    assert_eq!(
        std::fs::read(right.join("only-left.txt")).unwrap(),
        b"added"
    );
    match &app.workspace.panel(compare_panel).unwrap().content {
        PanelContent::Compare(compare) => {
            let entry = compare
                .entries
                .iter()
                .find(|entry| entry.relative == Path::new("only-left.txt"))
                .unwrap();
            assert_eq!(entry.status, crate::compare::CompareStatus::Equal);
        }
        _ => panic!("expected compare panel"),
    }

    select_compare_entry(&mut app, compare_panel, "only-right.txt");
    app.execute_action("sync", &compare_ctx).unwrap();
    let tasks = app.tasks.snapshot();
    for task in tasks {
        let rec = app
            .tasks
            .wait_for(task.id, std::time::Duration::from_secs(5))
            .unwrap();
        assert_eq!(rec.status, TaskStatus::Done, "{:?}", rec.message);
    }
    app.process_background(&mut ctx);
    wait_for_compare_loaded(&mut app, compare_panel);
    assert_eq!(
        std::fs::read(left.join("only-right.txt")).unwrap(),
        b"extra"
    );

    // `sync` refuses an entry present on both sides; `left`/`right` pick a
    // destination and go through the conflict confirmation for overwrites.
    select_compare_entry(&mut app, compare_panel, "both.txt");
    let err = app.execute_action("sync", &compare_ctx).unwrap_err();
    assert!(err.contains("exists on both sides"), "{err}");

    select_compare_entry(&mut app, compare_panel, "changed.txt");
    app.execute_action("right", &compare_ctx).unwrap();
    assert!(matches!(
        app.modal,
        Some(Modal::Confirm {
            purpose: ConfirmPurpose::ResolveConflict { .. },
            ..
        })
    ));
    app.submit_confirm(&mut ctx, false);
    let tasks = app.tasks.snapshot();
    for task in tasks {
        let rec = app
            .tasks
            .wait_for(task.id, std::time::Duration::from_secs(5))
            .unwrap();
        assert_eq!(rec.status, TaskStatus::Done, "{:?}", rec.message);
    }
    app.process_background(&mut ctx);
    wait_for_compare_loaded(&mut app, compare_panel);
    assert_eq!(
        std::fs::read(right.join("changed.txt")).unwrap(),
        b"left-new"
    );

    select_compare_entry(&mut app, compare_panel, "pull.txt");
    app.execute_action("left", &compare_ctx).unwrap();
    assert!(matches!(
        app.modal,
        Some(Modal::Confirm {
            purpose: ConfirmPurpose::ResolveConflict { .. },
            ..
        })
    ));
    app.submit_confirm(&mut ctx, false);
    let tasks = app.tasks.snapshot();
    for task in tasks {
        let rec = app
            .tasks
            .wait_for(task.id, std::time::Duration::from_secs(5))
            .unwrap();
        assert_eq!(rec.status, TaskStatus::Done, "{:?}", rec.message);
    }
    app.process_background(&mut ctx);
    wait_for_compare_loaded(&mut app, compare_panel);
    assert_eq!(
        std::fs::read(left.join("pull.txt")).unwrap(),
        b"right-source"
    );

    // Export remaining differences to a new File Set panel.
    let mut expected = match &app.workspace.panel(compare_panel).unwrap().content {
        PanelContent::Compare(compare) => compare.difference_paths(),
        _ => panic!("expected compare panel"),
    };
    expected.sort();
    assert!(!expected.is_empty());
    app.execute_action("export", &compare_ctx).unwrap();
    let file_set_panel = app.workspace.focus_panel.expect("exported file set");
    assert_ne!(file_set_panel, compare_panel);
    assert_eq!(
        app.workspace.panel(file_set_panel).unwrap().kind_name(),
        "fileset"
    );
    match &app.workspace.panel(file_set_panel).unwrap().content {
        PanelContent::FileSet(set) => {
            let mut paths = set.paths.clone();
            paths.sort();
            assert_eq!(paths, expected);
        }
        _ => panic!("expected file set panel"),
    }
    assert!(app.status.contains("Exported"), "{}", app.status);
    std::fs::remove_dir_all(base).unwrap();
}

#[test]
fn operation_plan_panel_reviews_skips_overwrites_renames_and_applies() {
    let base = temp_base("plan-panel");
    let src = base.join("src");
    let dst = base.join("dst");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::create_dir_all(&dst).unwrap();
    let first = src.join("a.txt");
    let second = src.join("b.txt");
    let renamed = dst.join("renamed.txt");
    std::fs::write(&first, b"new-a").unwrap();
    std::fs::write(&second, b"new-b").unwrap();
    std::fs::write(dst.join("b.txt"), b"old-b").unwrap();
    let mut app = EngawaApp::new();
    app.workspace = Workspace::new(&src);
    let mut ctx = crate::headless::HeadlessContext::new(120, 34);

    app.request_transfer(vec![first.clone(), second.clone()], dst.clone(), false);
    let panel = app.workspace.focus_panel.expect("operation plan panel");
    match &app.workspace.panel(panel).unwrap().content {
        PanelContent::OperationPlan(plan) => {
            assert_eq!(plan.plan.kind, OperationKind::Copy);
            assert_eq!(plan.len(), 2);
            let text = plan.buffer.text();
            assert!(text.contains("plan: Copy 2 item(s)"), "{text}");
            assert!(text.contains("conflict(s): 1"), "{text}");
            assert!(text.contains("[Conflict]"), "{text}");
            assert!(text.contains(&first.display().to_string()), "{text}");
            assert!(text.contains(&second.display().to_string()), "{text}");
        }
        _ => panic!("expected operation plan panel"),
    }
    let plan_ctx = app.workspace.context_for_panel(panel).unwrap();
    assert!(matches!(
        plan_ctx,
        InvocationContext::Panel { ref kind, .. } if kind == "operation-plan"
    ));
    assert_eq!(app.workspace.panel(panel).unwrap().title(), "Plan Copy (2)");

    // Navigate to the conflicting entry and exercise skip/overwrite toggles.
    app.handle_key(&mut ctx, test_key(Key::Down));
    match &app.workspace.panel(panel).unwrap().content {
        PanelContent::OperationPlan(plan) => assert_eq!(plan.cursor, 1),
        _ => panic!("expected operation plan panel"),
    }
    app.execute_action("skip", &plan_ctx).unwrap();
    match &app.workspace.panel(panel).unwrap().content {
        PanelContent::OperationPlan(plan) => {
            assert_eq!(plan.plan.entries[1].state, PlanEntryState::Skip);
            assert!(plan.buffer.text().contains("[Skip"));
        }
        _ => panic!("expected operation plan panel"),
    }
    app.execute_action("skip", &plan_ctx).unwrap();
    app.execute_action("overwrite", &plan_ctx).unwrap();
    match &app.workspace.panel(panel).unwrap().content {
        PanelContent::OperationPlan(plan) => {
            assert_eq!(plan.plan.entries[1].state, PlanEntryState::Overwrite);
            assert!(plan.buffer.text().contains("[Overwrite]"));
        }
        _ => panic!("expected operation plan panel"),
    }

    // Rename the target path through the prompt; state resets to Pending.
    app.execute_action("rename", &plan_ctx).unwrap();
    assert!(matches!(
        app.modal,
        Some(Modal::Prompt {
            purpose: PromptPurpose::RenamePlanTarget { panel: p, index: 1 },
            ..
        }) if p == panel
    ));
    if let Some(Modal::Prompt { input, .. }) = app.modal.as_mut() {
        input.set_text(renamed.display().to_string());
    }
    app.submit_prompt(&mut ctx);
    match &app.workspace.panel(panel).unwrap().content {
        PanelContent::OperationPlan(plan) => {
            assert_eq!(
                plan.plan.entries[1].target.as_deref(),
                Some(renamed.as_path())
            );
            assert_eq!(plan.plan.entries[1].state, PlanEntryState::Pending);
            assert!(plan.buffer.text().contains("renamed.txt"));
        }
        _ => panic!("expected operation plan panel"),
    }
    let err = app.execute_action("overwrite", &plan_ctx).unwrap_err();
    assert!(err.contains("no existing target"), "{err}");

    // Skip the first entry, then apply: only the renamed second entry runs.
    app.handle_key(&mut ctx, test_key(Key::Home));
    app.execute_action("skip", &plan_ctx).unwrap();
    app.execute_action("apply", &plan_ctx).unwrap();
    assert!(app.workspace.panel(panel).is_none());
    let tasks = app.tasks.snapshot();
    assert_eq!(tasks.len(), 1, "skipped entry must not spawn a task");
    for task in tasks {
        let rec = app
            .tasks
            .wait_for(task.id, std::time::Duration::from_secs(10))
            .unwrap();
        assert_eq!(rec.status, TaskStatus::Done, "{:?}", rec.message);
    }
    assert!(!dst.join("a.txt").exists());
    assert_eq!(std::fs::read(&renamed).unwrap(), b"new-b");
    assert_eq!(std::fs::read(dst.join("b.txt")).unwrap(), b"old-b");
    std::fs::remove_dir_all(base).unwrap();
}

#[test]
fn move_confirmation_lists_scope_count_sources_and_destination() {
    let base = temp_base("move-confirm");
    let source_dir = base.join("src");
    let dest_dir = base.join("dst");
    std::fs::create_dir_all(&source_dir).unwrap();
    std::fs::create_dir_all(&dest_dir).unwrap();
    let first = source_dir.join("one.txt");
    let second = source_dir.join("two.txt");
    std::fs::write(&first, b"one").unwrap();
    std::fs::write(&second, b"two").unwrap();
    let mut app = EngawaApp::new();
    app.workspace = Workspace::new(&source_dir);
    let source_panel = app.workspace.columns[0].panels[0].id;
    let right = app.workspace.columns[1].id;
    app.workspace
        .add_directory_panel(Some(right), dest_dir.clone());
    app.workspace.focus_panel = Some(source_panel);
    if let Some(PanelContent::Directory(dir)) = app
        .workspace
        .panel_mut(source_panel)
        .map(|panel| &mut panel.content)
    {
        let one = dir
            .entries
            .iter()
            .position(|e| e.name == "one.txt")
            .unwrap();
        let two = dir
            .entries
            .iter()
            .position(|e| e.name == "two.txt")
            .unwrap();
        dir.click_row(one, false, false);
        dir.click_row(two, true, false);
    }
    let context = app.workspace.context_for_panel(source_panel).unwrap();
    let mut ctx = crate::headless::HeadlessContext::new(120, 34);

    app.execute_action("mv", &context).unwrap();
    match app.modal.as_ref() {
        Some(Modal::Prompt {
            title,
            purpose:
                PromptPurpose::CopyTo {
                    sources,
                    move_op,
                    scope_label,
                    ..
                },
            ..
        }) => {
            assert!(move_op);
            assert_eq!(sources.len(), 2);
            assert_eq!(scope_label, "2 selected item(s) in Directory");
            assert!(
                title.contains("Move 2 selected item(s) in Directory"),
                "{title}"
            );
        }
        _ => panic!("move prompt missing"),
    }
    if let Some(Modal::Prompt { input, .. }) = app.modal.as_mut() {
        input.set_text(dest_dir.display().to_string());
    }
    app.submit_prompt(&mut ctx);
    let plan_panel = app.workspace.focus_panel.expect("plan panel focused");
    match &app.workspace.panel(plan_panel).unwrap().content {
        PanelContent::OperationPlan(panel) => {
            assert_eq!(panel.plan.kind, OperationKind::Move);
            let sources = panel.plan.source_paths();
            assert_eq!(sources.len(), 2);
            assert!(sources.contains(&first) && sources.contains(&second));
            assert_eq!(panel.plan.target.as_deref(), Some(dest_dir.as_path()));
            let text = panel.buffer.text();
            assert!(text.contains("Move 2 item(s)"), "{text}");
            assert!(text.contains("2 selected item(s) in Directory"), "{text}");
            assert!(text.contains(&dest_dir.display().to_string()), "{text}");
            assert!(text.contains(&first.display().to_string()), "{text}");
            assert!(text.contains(&second.display().to_string()), "{text}");
            assert!(text.contains("irreversible"), "{text}");
        }
        _ => panic!("expected operation plan panel"),
    }
    // Cancelling the plan moves nothing.
    let plan_context = app.workspace.context_for_panel(plan_panel).unwrap();
    app.execute_action("cancel", &plan_context).unwrap();
    assert!(app.workspace.panel(plan_panel).is_none());
    assert!(first.exists() && second.exists());

    // Applying performs the move for exactly the listed files.
    app.execute_action("mv", &context).unwrap();
    if let Some(Modal::Prompt { input, .. }) = app.modal.as_mut() {
        input.set_text(dest_dir.display().to_string());
    }
    app.submit_prompt(&mut ctx);
    let plan_panel = app.workspace.focus_panel.expect("plan panel focused");
    let mut screen = Buffer::new(100, 30);
    let mut view = screen.view();
    app.draw(&mut view);
    let rendered: String = (0..30)
        .map(|y| (0..100).map(|x| screen.cell(x, y).ch).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(rendered.contains("Plan Move (2)"), "{rendered}");
    assert!(rendered.contains("irreversible"), "{rendered}");
    let plan_context = app.workspace.context_for_panel(plan_panel).unwrap();
    app.execute_action("apply", &plan_context).unwrap();
    let tasks = app.tasks.snapshot();
    assert_eq!(tasks.len(), 2, "one move task per source file");
    for task in &tasks {
        let rec = app
            .tasks
            .wait_for(task.id, std::time::Duration::from_secs(5))
            .unwrap();
        assert_eq!(rec.status, TaskStatus::Done);
    }
    assert!(!first.exists() && !second.exists());
    assert_eq!(std::fs::read(dest_dir.join("one.txt")).unwrap(), b"one");
    assert_eq!(std::fs::read(dest_dir.join("two.txt")).unwrap(), b"two");
    let _ = std::fs::remove_dir_all(base);
}

#[test]
fn search_file_scope_uses_cursor_then_explicit_selection() {
    let base = temp_base("search-scope");
    let first = base.join("first.txt");
    let second = base.join("second.txt");
    std::fs::write(&first, b"1").unwrap();
    std::fs::write(&second, b"2").unwrap();
    let mut app = EngawaApp::new();
    app.workspace = Workspace::new(&base);
    let search = app.workspace.add_search_panel(None, base.clone());
    if let Some(PanelContent::Search(search)) = app
        .workspace
        .panel_mut(search)
        .map(|panel| &mut panel.content)
    {
        search.results = vec![first.clone(), second.clone()];
        search.done = true;
        search.rebuild();
        assert_eq!(search.cursor_path(), Some(first.clone()));
        assert_eq!(search.selected_paths(), vec![first.clone()]);
    }
    app.workspace.focus_panel = Some(search);
    let context = app.workspace.context_for_panel(search).unwrap();

    // No selection: `rm` targets only the cursor result, never all results.
    app.execute_action("rm", &context).unwrap();
    match app.modal.take() {
        Some(Modal::Confirm {
            title,
            message,
            purpose: ConfirmPurpose::Operation { plan },
            ..
        }) => {
            assert_eq!(plan.kind, OperationKind::Delete);
            assert_eq!(plan.source_paths(), vec![first.clone()]);
            assert!(title.contains("1 item(s)"), "{title}");
            assert!(message.contains("1 cursor item in Search"), "{message}");
            assert!(message.contains(&first.display().to_string()));
            assert!(!message.contains("second.txt"), "{message}");
        }
        _ => panic!("expected search cursor delete confirmation"),
    }

    // `collect` also uses the cursor result when nothing is selected.
    app.execute_action("collect", &context).unwrap();
    let collected = app.workspace.focus_panel.unwrap();
    match &app.workspace.panel(collected).unwrap().content {
        PanelContent::FileSet(set) => assert_eq!(set.paths, vec![first.clone()]),
        _ => panic!("expected file set"),
    }

    // Explicitly selecting all results widens operations to that selection.
    app.execute_action("all", &context).unwrap();
    app.execute_action("rm", &context).unwrap();
    let plan_panel = app.workspace.focus_panel.expect("plan panel focused");
    match &app.workspace.panel(plan_panel).unwrap().content {
        PanelContent::OperationPlan(panel) => {
            assert_eq!(panel.plan.kind, OperationKind::Delete);
            assert_eq!(
                panel.plan.source_paths(),
                vec![first.clone(), second.clone()]
            );
            let text = panel.buffer.text();
            assert!(text.contains("2 selected item(s) in Search"), "{text}");
            assert!(text.contains(&first.display().to_string()), "{text}");
            assert!(text.contains(&second.display().to_string()), "{text}");
        }
        _ => panic!("expected operation plan panel"),
    }
    let plan_context = app.workspace.context_for_panel(plan_panel).unwrap();
    app.execute_action("cancel", &plan_context).unwrap();
    app.execute_action("fset", &context).unwrap();
    let from_selection = app.workspace.focus_panel.unwrap();
    match &app.workspace.panel(from_selection).unwrap().content {
        PanelContent::FileSet(set) => {
            assert_eq!(set.paths, vec![first.clone(), second.clone()]);
        }
        _ => panic!("expected file set from search selection"),
    }
    let _ = std::fs::remove_dir_all(base);
}

#[test]
fn fileset_rename_follows_cursor_selection_and_batch_scope() {
    let base = temp_base("fileset-rename-scope");
    let alpha = base.join("alpha.txt");
    let beta = base.join("beta.txt");
    std::fs::write(&alpha, b"a").unwrap();
    std::fs::write(&beta, b"b").unwrap();
    let mut app = EngawaApp::new();
    app.workspace = Workspace::new(&base);
    let file_set = app
        .workspace
        .add_file_set_panel(None, vec![alpha.clone(), beta.clone()]);
    app.workspace.focus_panel = Some(file_set);
    let context = app.workspace.context_for_panel(file_set).unwrap();

    app.execute_action("ren", &context).unwrap();
    match app.modal.take() {
        Some(Modal::Prompt {
            title,
            purpose: PromptPurpose::Rename { path },
            ..
        }) => {
            assert_eq!(path, alpha);
            assert!(title.contains("1 cursor item in File Set"), "{title}");
        }
        _ => panic!("expected cursor rename prompt"),
    }

    if let Some(PanelContent::FileSet(set)) = app
        .workspace
        .panel_mut(file_set)
        .map(|panel| &mut panel.content)
    {
        set.set_cursor(1);
    }
    app.execute_action("ren", &context).unwrap();
    match app.modal.take() {
        Some(Modal::Prompt {
            purpose: PromptPurpose::Rename { path },
            ..
        }) => assert_eq!(path, beta),
        _ => panic!("expected second cursor rename prompt"),
    }

    app.execute_action("all", &context).unwrap();
    app.execute_action("ren", &context).unwrap();
    match app.modal.take() {
        Some(Modal::Prompt {
            title,
            purpose: PromptPurpose::BatchRename { paths },
            ..
        }) => {
            assert_eq!(paths, vec![alpha, beta]);
            assert!(title.contains("2 selected item(s) in File Set"), "{title}");
        }
        _ => panic!("expected batch rename prompt for explicit selection"),
    }
    let _ = std::fs::remove_dir_all(base);
}

#[test]
fn whole_fileset_operations_report_scope_and_count() {
    let base = temp_base("fileset-whole-scope");
    let alpha = base.join("alpha.txt");
    let beta = base.join("beta.txt");
    std::fs::write(&alpha, b"a").unwrap();
    std::fs::write(&beta, b"b").unwrap();
    let mut app = EngawaApp::new();
    app.workspace = Workspace::new(&base);
    let file_set = app.workspace.add_file_set_panel(None, vec![alpha, beta]);
    app.workspace.focus_panel = Some(file_set);
    let context = app.workspace.context_for_panel(file_set).unwrap();

    app.execute_action("export", &context).unwrap();
    match app.modal.take() {
        Some(Modal::Prompt {
            title,
            purpose: PromptPurpose::ExportFileSet { .. },
            ..
        }) => assert!(
            title.contains("entire File Set (2 file(s))"),
            "export title: {title}"
        ),
        _ => panic!("expected export prompt"),
    }
    for op in ["union", "intersect", "exclude"] {
        app.execute_action(op, &context).unwrap();
        match app.modal.take() {
            Some(Modal::Prompt {
                title,
                purpose: PromptPurpose::FileSetCombine { .. },
                ..
            }) => assert!(
                title.contains("entire File Set (2 file(s))"),
                "{op} title: {title}"
            ),
            _ => panic!("expected {op} prompt"),
        }
    }
    app.execute_action("clear", &context).unwrap();
    assert!(
        app.status.contains("Cleared entire File Set (2 file(s))"),
        "{}",
        app.status
    );
    let _ = std::fs::remove_dir_all(base);
}

#[test]
fn confirmation_target_lists_keep_scope_count_and_remainder() {
    let paths: Vec<PathBuf> = (0..5)
        .map(|index| PathBuf::from(format!("item-{index}.txt")))
        .collect();
    let delete = crate::operation_plan::confirm_target_message(
        &["Delete 5 item(s) (entire File Set (5 file(s)))".into()],
        &paths,
    );
    let lines: Vec<&str> = delete.lines().collect();
    assert_eq!(lines.len(), 4);
    assert!(lines[0].contains("entire File Set (5 file(s))"));
    assert_eq!(lines[1], "item-0.txt");
    assert_eq!(lines[2], "item-1.txt");
    assert_eq!(lines[3], "… and 3 more");

    let move_message = crate::operation_plan::confirm_target_message(
        &[
            "Move 4 item(s) (4 selected item(s) in Directory)".into(),
            "To: C:\\dest".into(),
        ],
        &paths[..4],
    );
    let lines: Vec<&str> = move_message.lines().collect();
    assert_eq!(lines.len(), 4);
    assert!(lines[0].contains("4 selected item(s) in Directory"));
    assert_eq!(lines[1], "To: C:\\dest");
    assert_eq!(lines[2], "item-0.txt");
    assert_eq!(lines[3], "… and 3 more");
}

#[test]
fn selected_paths_helper_matches_unified_scope() {
    let base = temp_base("selected-paths-scope");
    let alpha = base.join("alpha.txt");
    let beta = base.join("beta.txt");
    std::fs::write(&alpha, b"a").unwrap();
    std::fs::write(&beta, b"b").unwrap();
    let mut app = EngawaApp::new();
    app.workspace = Workspace::new(&base);
    let file_set = app
        .workspace
        .add_file_set_panel(None, vec![alpha.clone(), beta.clone()]);
    app.workspace.focus_panel = Some(file_set);
    let set_ctx = app.workspace.context_for_panel(file_set).unwrap();
    assert_eq!(
        app.paths_for_selection_context(&set_ctx).unwrap(),
        vec![alpha.clone()]
    );
    app.execute_action("all", &set_ctx).unwrap();
    assert_eq!(
        app.paths_for_selection_context(&set_ctx).unwrap(),
        vec![alpha.clone(), beta.clone()]
    );

    let search = app.workspace.add_search_panel(None, base.clone());
    if let Some(PanelContent::Search(search)) = app
        .workspace
        .panel_mut(search)
        .map(|panel| &mut panel.content)
    {
        search.results = vec![alpha.clone(), beta.clone()];
        search.done = true;
        search.rebuild();
    }
    let search_ctx = app.workspace.context_for_panel(search).unwrap();
    assert_eq!(
        app.paths_for_selection_context(&search_ctx).unwrap(),
        vec![alpha.clone()]
    );
    app.execute_action("all", &search_ctx).unwrap();
    assert_eq!(
        app.paths_for_selection_context(&search_ctx).unwrap(),
        vec![alpha, beta]
    );
    let _ = std::fs::remove_dir_all(base);
}

fn test_mouse(x: u16, y: u16, kind: MouseKind) -> MouseEvent {
    MouseEvent {
        x,
        y,
        x_frac: 0,
        y_frac: 0,
        kind,
        clicks: 0,
        ctrl: false,
        alt: false,
        shift: false,
        wheel_x: 0,
        wheel_y: 0,
    }
}

fn test_key(key: Key) -> KeyEvent {
    KeyEvent {
        key,
        ctrl: false,
        alt: false,
        shift: false,
    }
}

fn test_mouse_frac(x: u16, y: u16, y_frac: u8, kind: MouseKind) -> MouseEvent {
    let mut event = test_mouse(x, y, kind);
    event.y_frac = y_frac;
    event
}

#[test]
fn file_drag_feedback_uses_semantic_tone_operation_and_target() {
    let base = temp_base("drag-feedback");
    let source_dir = base.join("source");
    let dest_dir = base.join("dest");
    std::fs::create_dir_all(&source_dir).unwrap();
    std::fs::create_dir_all(&dest_dir).unwrap();
    let source_file = source_dir.join("alpha.txt");
    std::fs::write(&source_file, b"alpha").unwrap();

    let mut app = EngawaApp::new();
    app.workspace = Workspace::new(&source_dir);
    let source_panel = app.workspace.columns[0].panels[0].id;
    let right = app.workspace.columns[1].id;
    let dest_panel = app
        .workspace
        .add_directory_panel(Some(right), dest_dir.clone());
    let file_set = app.workspace.add_file_set_panel(Some(right), Vec::new());
    let layout = app.workspace.layout(120, 40, 0);
    let dest_geom = layout.panel(dest_panel).unwrap();
    let body = test_mouse(
        dest_geom.content.x + 1,
        dest_geom.content.y + 1,
        MouseKind::Move,
    );
    app.file_drag = Some(FileDragState {
        source_panel,
        sources: vec![source_file],
        hover_drop: None,
        gesture: DragGesture::Left,
    });

    app.update_file_drag(&layout, body);
    let feedback = app.drag_feedback.as_ref().unwrap();
    assert_eq!(feedback.tone, DragTone::Danger);
    assert_eq!(feedback.anchor, DragAnchor::Panel(dest_panel));
    assert!(
        feedback.message.contains("MOVE")
            && feedback.message.contains("deletes source")
            && feedback.message.contains("item(s)"),
        "{}",
        feedback.message
    );
    assert_eq!(
        app.file_drag.as_ref().unwrap().hover_drop,
        Some(FileDropHover::Panel(dest_panel))
    );

    app.file_drag.as_mut().unwrap().gesture = DragGesture::Right;
    app.update_file_drag(&layout, body);
    let feedback = app.drag_feedback.as_ref().unwrap();
    assert_eq!(feedback.tone, DragTone::Focus);
    assert!(feedback.message.starts_with("COPY"), "{}", feedback.message);

    app.file_drag.as_mut().unwrap().gesture = DragGesture::Both;
    app.update_file_drag(&layout, body);
    let feedback = app.drag_feedback.as_ref().unwrap();
    assert_eq!(feedback.tone, DragTone::Success);
    assert!(feedback.message.starts_with("LINK"), "{}", feedback.message);

    app.file_drag.as_mut().unwrap().gesture = DragGesture::Middle;
    app.update_file_drag(&layout, body);
    let feedback = app.drag_feedback.as_ref().unwrap();
    assert_eq!(feedback.tone, DragTone::Info);
    assert!(feedback.message.starts_with("OPEN"), "{}", feedback.message);
    assert_eq!(feedback.anchor, DragAnchor::Panel(dest_panel));

    let set_geom = layout.panel(file_set).unwrap();
    let set_body = test_mouse(
        set_geom.content.x + 1,
        set_geom.content.y + 1,
        MouseKind::Move,
    );
    app.file_drag.as_mut().unwrap().gesture = DragGesture::Left;
    app.update_file_drag(&layout, set_body);
    let feedback = app.drag_feedback.as_ref().unwrap();
    assert_eq!(feedback.tone, DragTone::Focus);
    assert_eq!(feedback.anchor, DragAnchor::Panel(file_set));
    assert!(feedback.message.starts_with("ADD"), "{}", feedback.message);
    let _ = std::fs::remove_dir_all(base);
}

#[test]
fn esc_cancels_column_drags_and_restores_sizes_and_order() {
    let mut app = EngawaApp::new();
    let mut ctx = crate::headless::HeadlessContext::new(120, 34);
    let layout = app.workspace.layout(120, 34, 0);
    let weights_before = app.workspace.column_weights();

    // Left-drag resizes a divider; Esc restores the starting weights.
    let grip = layout.columns[0].grip;
    app.handle_mouse(
        &mut ctx,
        test_mouse(grip.x, grip.y, MouseKind::Down(MouseButton::Left)),
    );
    assert!(matches!(app.drag, Some(DragState::ColumnResize { .. })));
    assert!(
        app.drag_feedback
            .as_ref()
            .is_some_and(|feedback| feedback.message.contains("RESIZE COLUMN"))
    );
    let drag_x = grip.x.saturating_add(20);
    app.handle_mouse(
        &mut ctx,
        test_mouse(drag_x, grip.y, MouseKind::Drag(MouseButton::Left)),
    );
    assert_ne!(app.workspace.column_weights(), weights_before);
    app.handle_key(&mut ctx, test_key(Key::Esc));
    assert!(app.drag.is_none());
    assert_eq!(app.workspace.column_weights(), weights_before);
    assert!(app.drag_feedback.is_none());
    assert_eq!(app.status, "Drag cancelled");
    app.handle_mouse(
        &mut ctx,
        test_mouse(drag_x, grip.y, MouseKind::Up(MouseButton::Left)),
    );

    // Right-drag reorders columns; Esc restores the original order.
    let layout = app.workspace.layout(120, 34, 0);
    let order_before = app.workspace.column_order();
    let grip = layout.columns[1].grip;
    app.handle_mouse(
        &mut ctx,
        test_mouse(grip.x, grip.y, MouseKind::Down(MouseButton::Right)),
    );
    assert!(matches!(app.drag, Some(DragState::ColumnMove { .. })));
    assert!(
        app.drag_feedback
            .as_ref()
            .is_some_and(|feedback| feedback.message.contains("REORDER COLUMN"))
    );
    app.handle_mouse(
        &mut ctx,
        test_mouse(3, grip.y, MouseKind::Drag(MouseButton::Right)),
    );
    assert_ne!(app.workspace.column_order(), order_before);
    app.handle_key(&mut ctx, test_key(Key::Esc));
    assert!(app.drag.is_none());
    assert_eq!(app.workspace.column_order(), order_before);
    assert_eq!(app.status, "Drag cancelled");
    app.handle_mouse(
        &mut ctx,
        test_mouse(3, grip.y, MouseKind::Up(MouseButton::Right)),
    );
}

#[test]
fn esc_cancels_panel_move_and_swap_restoring_layout() {
    let mut app = EngawaApp::new();
    let mut ctx = crate::headless::HeadlessContext::new(120, 34);
    let left = app.workspace.columns[0].id;
    let right = app.workspace.columns[1].id;
    let repl = app.workspace.add_repl_panel(Some(right));

    // Left-drag moves a panel across columns; Esc restores the snapshot.
    let layout = app.workspace.layout(120, 34, 0);
    let panel = layout.columns[0].panels[0].id;
    let grip = layout.panel(panel).unwrap().grip;
    app.handle_mouse(
        &mut ctx,
        test_mouse(grip.x, grip.y, MouseKind::Down(MouseButton::Left)),
    );
    assert!(matches!(app.drag, Some(DragState::PanelDrag { .. })));
    let target = layout.column(right).unwrap().rect;
    let px = target.x.saturating_add(2);
    let py = target.y.saturating_add(4);
    app.handle_mouse(
        &mut ctx,
        test_mouse(px, py, MouseKind::Drag(MouseButton::Left)),
    );
    assert_eq!(app.workspace.panel_location(panel).unwrap().0, 1);
    assert!(
        app.drag_feedback
            .as_ref()
            .is_some_and(|feedback| feedback.message.contains("MOVE PANEL"))
    );
    app.handle_key(&mut ctx, test_key(Key::Esc));
    assert!(app.drag.is_none());
    assert_eq!(app.workspace.panel_location(panel), Some((0, 0)));
    assert_eq!(app.workspace.panel_location(repl), Some((1, 0)));
    assert_eq!(app.status, "Drag cancelled");
    app.handle_mouse(
        &mut ctx,
        test_mouse(px, py, MouseKind::Up(MouseButton::Left)),
    );

    // Right-drag swaps two panels; Esc restores the snapshot again.
    let layout = app.workspace.layout(120, 34, 0);
    let repl_geom = layout.panel(repl).unwrap();
    let swap_x = repl_geom.rect.x + repl_geom.rect.w / 2;
    let swap_y = repl_geom.rect.y + repl_geom.rect.h / 2;
    let grip = layout.panel(panel).unwrap().grip;
    app.handle_mouse(
        &mut ctx,
        test_mouse(grip.x, grip.y, MouseKind::Down(MouseButton::Right)),
    );
    assert!(matches!(app.drag, Some(DragState::PanelSwap { .. })));
    app.handle_mouse(
        &mut ctx,
        test_mouse(swap_x, swap_y, MouseKind::Drag(MouseButton::Right)),
    );
    assert_ne!(app.workspace.panel_location(panel), Some((0, 0)));
    assert!(
        app.drag_feedback
            .as_ref()
            .is_some_and(|feedback| feedback.message.contains("SWAP PANEL"))
    );
    app.handle_key(&mut ctx, test_key(Key::Esc));
    assert!(app.drag.is_none());
    assert_eq!(app.workspace.panel_location(panel), Some((0, 0)));
    assert_eq!(app.workspace.panel_location(repl), Some((1, 0)));
    app.handle_mouse(
        &mut ctx,
        test_mouse(swap_x, swap_y, MouseKind::Up(MouseButton::Right)),
    );
    let _ = left;
}

#[test]
fn esc_cancels_file_and_pending_drags_without_transfer() {
    let mut app = EngawaApp::new();
    let mut ctx = crate::headless::HeadlessContext::new(120, 34);
    app.file_drag = Some(FileDragState {
        source_panel: PanelId(1),
        sources: vec![PathBuf::from("alpha.txt")],
        hover_drop: Some(FileDropHover::Panel(PanelId(2))),
        gesture: DragGesture::Left,
    });
    app.drag_feedback = Some(DragFeedback {
        message: "MOVE alpha".into(),
        anchor: DragAnchor::Panel(PanelId(2)),
        tone: DragTone::Danger,
    });
    app.handle_key(&mut ctx, test_key(Key::Esc));
    assert!(app.file_drag.is_none());
    assert!(app.drag_feedback.is_none());
    assert_eq!(app.status, "File drag cancelled");

    app.pending_file_drag = Some(PendingFileDrag {
        panel: PanelId(1),
        start: (4, 4),
        sources: vec![PathBuf::from("beta.txt")],
        gesture: DragGesture::Left,
    });
    app.handle_key(&mut ctx, test_key(Key::Esc));
    assert!(app.pending_file_drag.is_none());
    assert_eq!(app.status, "File drag cancelled");
}

#[test]
fn esc_cancels_scrollbar_drag_and_restores_view_row() {
    let mut app = EngawaApp::new();
    let right = app.workspace.columns[1].id;
    let output_text = (0..120)
        .map(|index| format!("line {index:02}"))
        .collect::<Vec<_>>()
        .join("\n");
    let pid = app
        .workspace
        .add_output_panel(Some(right), "History".into(), output_text);
    let mut ctx = crate::headless::HeadlessContext::new(120, 30);
    let mut screen = Buffer::new(120, 30);
    let mut view = screen.view();
    app.draw(&mut view);
    let layout = app.workspace.layout(120, 30, 0);
    let geom = layout.panel(pid).unwrap();
    if let Some(panel) = app.workspace.panel_mut(pid)
        && let PanelContent::Output(output) = &mut panel.content
    {
        output.buffer.set_view_row(0);
    }
    let view_row = |app: &EngawaApp| match &app.workspace.panel(pid).unwrap().content {
        PanelContent::Output(output) => output.buffer.view_row(),
        _ => panic!("expected output panel"),
    };
    let sx = geom.content.right().saturating_sub(1);
    let bottom_y = geom.content.bottom().saturating_sub(1);
    app.handle_mouse(
        &mut ctx,
        test_mouse(sx, bottom_y, MouseKind::Down(MouseButton::Left)),
    );
    assert!(app.scroll_drag.is_some());
    assert!(view_row(&app) > 0);
    assert!(
        app.drag_feedback
            .as_ref()
            .is_some_and(|feedback| feedback.message.contains("SCROLLBAR DRAG"))
    );
    app.handle_key(&mut ctx, test_key(Key::Esc));
    assert!(app.scroll_drag.is_none());
    assert!(app.drag_feedback.is_none());
    assert_eq!(view_row(&app), 0);
    assert_eq!(app.status, "Scrollbar drag cancelled");
    app.handle_mouse(
        &mut ctx,
        test_mouse(sx, bottom_y, MouseKind::Up(MouseButton::Left)),
    );
}

#[test]
fn scrollbar_drag_uses_fractional_pointer_position() {
    let mut app = EngawaApp::new();
    let right = app.workspace.columns[1].id;
    let output_text = (0..600)
        .map(|index| format!("line {index:03}"))
        .collect::<Vec<_>>()
        .join("\n");
    let pid = app
        .workspace
        .add_output_panel(Some(right), "Long text".into(), output_text);
    let mut ctx = crate::headless::HeadlessContext::new(100, 30);
    let mut screen = Buffer::new(100, 30);
    let mut view = screen.view();
    app.draw(&mut view);
    let layout = app.workspace.layout(100, 30, 0);
    let geom = layout.panel(pid).unwrap();
    let view_row = |app: &EngawaApp| match &app.workspace.panel(pid).unwrap().content {
        PanelContent::Output(output) => output.buffer.view_row(),
        _ => panic!("expected output panel"),
    };
    if let Some(panel) = app.workspace.panel_mut(pid)
        && let PanelContent::Output(output) = &mut panel.content
    {
        output.buffer.set_view_row(0);
    }
    let sx = geom.content.right().saturating_sub(1);
    let top_y = geom.content.y;
    app.handle_mouse(
        &mut ctx,
        test_mouse(sx, top_y, MouseKind::Down(MouseButton::Left)),
    );
    let drag_y = top_y + 5;
    app.handle_mouse(
        &mut ctx,
        test_mouse_frac(sx, drag_y, 0, MouseKind::Drag(MouseButton::Left)),
    );
    let low = view_row(&app);
    app.handle_mouse(
        &mut ctx,
        test_mouse_frac(sx, drag_y, 128, MouseKind::Drag(MouseButton::Left)),
    );
    let mid = view_row(&app);
    app.handle_mouse(
        &mut ctx,
        test_mouse_frac(sx, drag_y, 255, MouseKind::Drag(MouseButton::Left)),
    );
    let high = view_row(&app);
    assert!(low < mid && mid < high, "{low} {mid} {high}");
    assert!(
        mid - low < 120,
        "half-cell pointer motion must not jump the whole document: {low} -> {mid}"
    );
    app.handle_mouse(
        &mut ctx,
        test_mouse_frac(sx, drag_y, 255, MouseKind::Up(MouseButton::Left)),
    );
    assert!(app.scroll_drag.is_none());
}

#[test]
fn scrollbar_hover_and_drag_use_canvat_highlight_state() {
    let mut app = EngawaApp::new();
    let right = app.workspace.columns[1].id;
    let output_text = (0..120)
        .map(|index| format!("line {index:02}"))
        .collect::<Vec<_>>()
        .join("\n");
    let pid = app
        .workspace
        .add_output_panel(Some(right), "Long output".into(), output_text);
    let mut ctx = crate::headless::HeadlessContext::new(120, 30);
    let mut screen = Buffer::new(120, 30);
    let mut view = screen.view();
    app.draw(&mut view);
    let layout = app.workspace.layout(120, 30, 0);
    let geom = layout.panel(pid).unwrap();
    let sx = geom.content.right().saturating_sub(1);
    let sy = geom.content.y.saturating_add(2);
    let hovered = |app: &EngawaApp| match &app.workspace.panel(pid).unwrap().content {
        PanelContent::Output(output) => output.buffer.scrollbar_hovered(),
        _ => panic!("expected output panel"),
    };

    app.handle_mouse(&mut ctx, test_mouse(sx, sy, MouseKind::Move));
    assert!(hovered(&app));
    assert_eq!(ctx.cursor, PointerShape::ResizeVertical);
    assert!(
        app.hover_hint
            .as_deref()
            .is_some_and(|hint| hint.contains("Scrollbar")),
        "{:?}",
        app.hover_hint
    );

    app.handle_mouse(
        &mut ctx,
        test_mouse(geom.content.x + 1, sy, MouseKind::Move),
    );
    assert!(!hovered(&app));

    app.handle_mouse(
        &mut ctx,
        test_mouse(sx, sy, MouseKind::Down(MouseButton::Left)),
    );
    assert!(app.scroll_drag.is_some());
    assert!(hovered(&app));
    // Leaving the lane while dragging keeps the highlight until release.
    app.handle_mouse(
        &mut ctx,
        test_mouse(geom.content.x + 1, sy, MouseKind::Drag(MouseButton::Left)),
    );
    assert!(hovered(&app));
    app.handle_mouse(
        &mut ctx,
        test_mouse(geom.content.x + 1, sy, MouseKind::Up(MouseButton::Left)),
    );
    assert!(app.scroll_drag.is_none());
    assert!(!hovered(&app));
}

#[test]
fn scrollbar_drag_waits_for_both_buttons_before_release() {
    let mut app = EngawaApp::new();
    let right = app.workspace.columns[1].id;
    let output_text = (0..80)
        .map(|index| format!("line {index:02}"))
        .collect::<Vec<_>>()
        .join("\n");
    let pid = app
        .workspace
        .add_output_panel(Some(right), "History".into(), output_text);
    let mut ctx = crate::headless::HeadlessContext::new(100, 26);
    let mut screen = Buffer::new(100, 26);
    let mut view = screen.view();
    app.draw(&mut view);
    let layout = app.workspace.layout(100, 26, 0);
    let geom = layout.panel(pid).unwrap();
    let sx = geom.content.right().saturating_sub(1);
    let top_y = geom.content.y;
    let bottom_y = geom.content.bottom().saturating_sub(1);
    app.handle_mouse(
        &mut ctx,
        test_mouse(sx, bottom_y, MouseKind::Down(MouseButton::Left)),
    );
    app.handle_mouse(
        &mut ctx,
        test_mouse(sx, top_y, MouseKind::Drag(MouseButton::Left)),
    );
    app.handle_mouse(
        &mut ctx,
        test_mouse(sx, top_y, MouseKind::Down(MouseButton::Right)),
    );
    // Releasing only the left button does not finish the drag while the
    // right button is still held.
    app.handle_mouse(
        &mut ctx,
        test_mouse(sx, top_y, MouseKind::Up(MouseButton::Left)),
    );
    assert!(app.scroll_drag.is_some());
    assert!(app.drag_feedback.is_some());
    app.handle_mouse(
        &mut ctx,
        test_mouse(sx, top_y, MouseKind::Up(MouseButton::Right)),
    );
    assert!(app.scroll_drag.is_none());
    assert!(app.drag_feedback.is_none());
}

#[test]
fn esc_cancels_text_selection_drag_and_restores_caret() {
    let base = temp_base("text-drag");
    let path = base.join("doc.txt");
    std::fs::write(&path, "hello world").unwrap();
    let mut app = EngawaApp::new();
    app.workspace = Workspace::new(&base);
    let editor = app.workspace.add_editor_panel(None, path).unwrap();
    app.workspace.focus_panel = Some(editor);
    app.workspace.focus_command = None;
    let mut ctx = crate::headless::HeadlessContext::new(100, 30);
    let mut screen = Buffer::new(100, 30);
    let mut view = screen.view();
    app.draw(&mut view);
    let layout = app.workspace.layout(100, 30, 0);
    let geom = layout.panel(editor).unwrap();
    let x0 = geom.content.x.saturating_add(1);
    let y = geom.content.y;
    app.handle_mouse(
        &mut ctx,
        test_mouse(x0, y, MouseKind::Down(MouseButton::Left)),
    );
    app.handle_mouse(
        &mut ctx,
        test_mouse(x0.saturating_add(5), y, MouseKind::Drag(MouseButton::Left)),
    );
    match &app.workspace.panel(editor).unwrap().content {
        PanelContent::Editor(editor) => {
            assert!(editor.buffer.selection().is_some());
            assert!(editor.buffer.is_text_dragging());
        }
        _ => panic!("expected editor"),
    }
    assert!(
        app.drag_feedback
            .as_ref()
            .is_some_and(|feedback| feedback.message.starts_with("SELECTION"))
    );
    app.handle_key(&mut ctx, test_key(Key::Esc));
    match &app.workspace.panel(editor).unwrap().content {
        PanelContent::Editor(editor) => {
            assert!(editor.buffer.selection().is_none());
            assert_eq!(editor.buffer.cursor(), 0);
            assert!(!editor.buffer.is_text_dragging());
        }
        _ => panic!("expected editor"),
    }
    assert!(app.drag_feedback.is_none());
    assert_eq!(app.status, "Selection drag cancelled");
    app.handle_mouse(
        &mut ctx,
        test_mouse(x0.saturating_add(5), y, MouseKind::Up(MouseButton::Left)),
    );
    let _ = std::fs::remove_dir_all(base);
}

#[test]
fn chord_grip_drags_wait_for_full_release_and_recover_originals() {
    let mut app = EngawaApp::new();
    let mut ctx = crate::headless::HeadlessContext::new(120, 34);
    let left = app.workspace.columns[0].id;
    let _second = app.workspace.add_repl_panel(Some(left));
    app.workspace.columns[0].panels[0].weight = 1;
    app.workspace.columns[0].panels[1].weight = 3;
    let layout = app.workspace.layout(120, 34, 0);
    let first = layout.columns[0].panels[0].id;
    let grip = layout.columns[0].panels[0].grip;
    let target = layout.columns[1].rect;
    let px = target.x.saturating_add(2);
    let py = target.y.saturating_add(4);

    // Pressing left starts a panel move; adding right converts it to a
    // balance chord, restoring the pre-move snapshot instead of committing
    // the move on either single-button release.
    app.handle_mouse(
        &mut ctx,
        test_mouse(grip.x, grip.y, MouseKind::Down(MouseButton::Left)),
    );
    assert!(matches!(app.drag, Some(DragState::PanelDrag { .. })));
    app.handle_mouse(
        &mut ctx,
        test_mouse(px, py, MouseKind::Drag(MouseButton::Left)),
    );
    assert_eq!(app.workspace.panel_location(first).unwrap().0, 1);
    app.handle_mouse(
        &mut ctx,
        test_mouse(px, py, MouseKind::Down(MouseButton::Right)),
    );
    assert!(matches!(app.drag, Some(DragState::PanelBalance { .. })));
    assert_eq!(app.workspace.panel_location(first), Some((0, 0)));
    assert_eq!(app.workspace.column_panel_weights(left), vec![1, 3]);
    assert!(
        app.drag_feedback
            .as_ref()
            .is_some_and(|feedback| feedback.message.contains("BALANCE PANEL HEIGHTS"))
    );
    app.handle_mouse(
        &mut ctx,
        test_mouse(px, py, MouseKind::Up(MouseButton::Right)),
    );
    assert!(matches!(app.drag, Some(DragState::PanelBalance { .. })));
    assert_eq!(app.workspace.column_panel_weights(left), vec![1, 3]);
    app.handle_mouse(
        &mut ctx,
        test_mouse(px, py, MouseKind::Up(MouseButton::Left)),
    );
    assert!(app.drag.is_none());
    assert_eq!(app.workspace.column_panel_weights(left), vec![1, 1]);
    assert_eq!(app.status, "Balanced panel heights");

    // Right-button first starts a swap; adding left must restore the swap
    // preview and keep the balance result until both buttons are released.
    let mut app = EngawaApp::new();
    let right = app.workspace.columns[1].id;
    let repl = app.workspace.add_repl_panel(Some(right));
    let layout = app.workspace.layout(120, 34, 0);
    let first = layout.columns[0].panels[0].id;
    let grip = layout.columns[0].panels[0].grip;
    let repl_geom = layout.panel(repl).unwrap();
    let cx = repl_geom.rect.x + repl_geom.rect.w / 2;
    let cy = repl_geom.rect.y + repl_geom.rect.h / 2;
    app.handle_mouse(
        &mut ctx,
        test_mouse(grip.x, grip.y, MouseKind::Down(MouseButton::Right)),
    );
    assert!(matches!(app.drag, Some(DragState::PanelSwap { .. })));
    app.handle_mouse(
        &mut ctx,
        test_mouse(cx, cy, MouseKind::Drag(MouseButton::Right)),
    );
    assert_ne!(app.workspace.panel_location(first), Some((0, 0)));
    app.handle_mouse(
        &mut ctx,
        test_mouse(cx, cy, MouseKind::Down(MouseButton::Left)),
    );
    assert!(matches!(app.drag, Some(DragState::PanelBalance { .. })));
    assert_eq!(app.workspace.panel_location(first), Some((0, 0)));
    assert_eq!(app.workspace.panel_location(repl), Some((1, 0)));
    app.handle_mouse(
        &mut ctx,
        test_mouse(cx, cy, MouseKind::Up(MouseButton::Left)),
    );
    assert!(matches!(app.drag, Some(DragState::PanelBalance { .. })));
    app.handle_mouse(
        &mut ctx,
        test_mouse(cx, cy, MouseKind::Up(MouseButton::Right)),
    );
    assert!(app.drag.is_none());
}

#[test]
fn chord_column_grips_wait_for_full_release_and_equalize() {
    let mut app = EngawaApp::new();
    let mut ctx = crate::headless::HeadlessContext::new(120, 34);
    app.workspace.columns[0].weight = 1.0;
    app.workspace.columns[1].weight = 3.0;
    let layout = app.workspace.layout(120, 34, 0);
    let grip = layout.columns[0].grip;
    app.handle_mouse(
        &mut ctx,
        test_mouse(grip.x, grip.y, MouseKind::Down(MouseButton::Left)),
    );
    assert!(matches!(app.drag, Some(DragState::ColumnResize { .. })));
    app.handle_mouse(
        &mut ctx,
        test_mouse(
            grip.x.saturating_add(20),
            grip.y,
            MouseKind::Drag(MouseButton::Left),
        ),
    );
    assert_ne!(app.workspace.column_weights(), vec![1.0, 3.0]);
    app.handle_mouse(
        &mut ctx,
        test_mouse(
            grip.x.saturating_add(20),
            grip.y,
            MouseKind::Down(MouseButton::Right),
        ),
    );
    assert!(matches!(app.drag, Some(DragState::ColumnBalance)));
    assert_eq!(app.workspace.column_weights(), vec![1.0, 3.0]);
    assert!(
        app.drag_feedback
            .as_ref()
            .is_some_and(|feedback| feedback.message.contains("BALANCE COLUMN WIDTHS"))
    );
    app.handle_mouse(
        &mut ctx,
        test_mouse(
            grip.x.saturating_add(20),
            grip.y,
            MouseKind::Up(MouseButton::Right),
        ),
    );
    assert!(matches!(app.drag, Some(DragState::ColumnBalance)));
    app.handle_mouse(
        &mut ctx,
        test_mouse(
            grip.x.saturating_add(20),
            grip.y,
            MouseKind::Up(MouseButton::Left),
        ),
    );
    assert!(app.drag.is_none());
    assert_eq!(app.workspace.column_weights(), vec![1.0, 1.0]);
    assert_eq!(app.status, "Balanced column widths");

    // Right-first reorder chord restores column order before balancing.
    app.workspace.columns[0].weight = 1.0;
    app.workspace.columns[1].weight = 3.0;
    let layout = app.workspace.layout(120, 34, 0);
    let order_before = app.workspace.column_order();
    let grip = layout.columns[1].grip;
    app.handle_mouse(
        &mut ctx,
        test_mouse(grip.x, grip.y, MouseKind::Down(MouseButton::Right)),
    );
    assert!(matches!(app.drag, Some(DragState::ColumnMove { .. })));
    app.handle_mouse(
        &mut ctx,
        test_mouse(2, grip.y, MouseKind::Drag(MouseButton::Right)),
    );
    assert_ne!(app.workspace.column_order(), order_before);
    app.handle_mouse(
        &mut ctx,
        test_mouse(2, grip.y, MouseKind::Down(MouseButton::Left)),
    );
    assert!(matches!(app.drag, Some(DragState::ColumnBalance)));
    assert_eq!(app.workspace.column_order(), order_before);
    app.handle_mouse(
        &mut ctx,
        test_mouse(2, grip.y, MouseKind::Up(MouseButton::Left)),
    );
    assert!(matches!(app.drag, Some(DragState::ColumnBalance)));
    app.handle_mouse(
        &mut ctx,
        test_mouse(2, grip.y, MouseKind::Up(MouseButton::Right)),
    );
    assert!(app.drag.is_none());
    assert_eq!(app.workspace.column_weights(), vec![1.0, 1.0]);
}

#[test]
fn file_drag_chord_links_only_after_both_buttons_release() {
    let base = temp_base("file-chord");
    let source_dir = base.join("source");
    let dest_dir = base.join("dest");
    std::fs::create_dir_all(&source_dir).unwrap();
    std::fs::create_dir_all(&dest_dir).unwrap();
    let source_file = source_dir.join("alpha.txt");
    std::fs::write(&source_file, b"alpha").unwrap();
    let mut app = EngawaApp::new();
    app.workspace = Workspace::new(&source_dir);
    let source_panel = app.workspace.columns[0].panels[0].id;
    let right = app.workspace.columns[1].id;
    let dest_panel = app
        .workspace
        .add_directory_panel(Some(right), dest_dir.clone());
    let mut ctx = crate::headless::HeadlessContext::new(120, 34);
    let mut screen = Buffer::new(120, 34);
    let mut view = screen.view();
    app.draw(&mut view);
    let layout = app.workspace.layout(120, 34, 0);
    let src_geom = layout.panel(source_panel).unwrap();
    let row = match &app.workspace.panel(source_panel).unwrap().content {
        PanelContent::Directory(dir) => dir
            .entries
            .iter()
            .position(|entry| entry.name == "alpha.txt")
            .expect("alpha entry"),
        _ => panic!("expected directory panel"),
    };
    let mut hit = None;
    'scan: for y in src_geom.content.y..src_geom.content.bottom() {
        for x in src_geom.content.x..src_geom.content.right() {
            let matches_row = match &app.workspace.panel(source_panel).unwrap().content {
                PanelContent::Directory(dir) => {
                    matches!(
                        dir.buffer.hotspot_at(x, y),
                        Some(HotspotAction::DirectoryRow(found)) if found == row
                    )
                }
                _ => false,
            };
            if matches_row {
                hit = Some((x, y));
                break 'scan;
            }
        }
    }
    let (hx, hy) = hit.expect("directory row hotspot");
    let dest_geom = layout.panel(dest_panel).unwrap();
    let drop_x = dest_geom.content.x + 2;
    let drop_y = dest_geom.content.y + 2;

    app.handle_mouse(
        &mut ctx,
        test_mouse(hx, hy, MouseKind::Down(MouseButton::Left)),
    );
    assert!(
        app.pending_file_drag
            .as_ref()
            .is_some_and(|pending| pending.gesture == DragGesture::Left)
    );
    app.handle_mouse(
        &mut ctx,
        test_mouse(hx, hy, MouseKind::Down(MouseButton::Right)),
    );
    assert_eq!(
        app.pending_file_drag
            .as_ref()
            .map(|pending| pending.gesture),
        Some(DragGesture::Both)
    );
    assert!(app.file_drag.is_none());
    app.handle_mouse(
        &mut ctx,
        test_mouse(drop_x, drop_y, MouseKind::Drag(MouseButton::Left)),
    );
    assert_eq!(
        app.file_drag.as_ref().map(|drag| drag.gesture),
        Some(DragGesture::Both)
    );
    let feedback = app.drag_feedback.as_ref().expect("chord feedback");
    assert_eq!(feedback.tone, DragTone::Success);
    assert!(feedback.message.starts_with("LINK"), "{}", feedback.message);
    assert_eq!(feedback.anchor, DragAnchor::Panel(dest_panel));
    assert!(!dest_dir.join("alpha.txt").exists());
    // Releasing one chord button must not apply the link yet.
    app.handle_mouse(
        &mut ctx,
        test_mouse(drop_x, drop_y, MouseKind::Up(MouseButton::Left)),
    );
    assert!(app.file_drag.is_some());
    assert!(!dest_dir.join("alpha.txt").exists());
    // Releasing the second button applies the chord's link operation.
    app.handle_mouse(
        &mut ctx,
        test_mouse(drop_x, drop_y, MouseKind::Up(MouseButton::Right)),
    );
    assert!(app.file_drag.is_none());
    assert!(dest_dir.join("alpha.txt").exists());
    assert_eq!(std::fs::read(dest_dir.join("alpha.txt")).unwrap(), b"alpha");
    let _ = std::fs::remove_dir_all(base);
}

#[test]
fn grips_use_canvat_default_three_cell_strip_and_state_colors() {
    let mut app = EngawaApp::new();
    let pid = app.workspace.columns[0].panels[0].id;
    let mut ctx = crate::headless::HeadlessContext::new(120, 30);
    let layout = app.workspace.layout(120, 30, 0);
    let col_grip = layout.columns[0].grip;
    let panel_grip = layout.panel(pid).unwrap().grip;
    let mut screen = Buffer::new(120, 30);
    let mut view = screen.view();
    app.draw(&mut view);
    for grip in [col_grip, panel_grip] {
        assert_eq!(grip.w, 3);
        assert_eq!(screen.cell(grip.x, grip.y).ch, ' ');
        assert_eq!(screen.cell(grip.x + 1, grip.y).ch, '■');
        assert_eq!(screen.cell(grip.x + 2, grip.y).ch, ' ');
        let backing = screen.cell(grip.x, grip.y).style.bg;
        assert_eq!(screen.cell(grip.x + 1, grip.y).style.bg, backing);
        assert_eq!(screen.cell(grip.x + 2, grip.y).style.bg, backing);
        let center = screen.cell(grip.x + 1, grip.y);
        assert_eq!(center.style.fg, ResizeGripState::Normal.fg_on(backing));
        assert!(!center.style.mods.contains(canvat::Mods::BOLD));
    }

    // Hovering either spacer or the center cell switches the default grip to
    // its Hovered state (different center foreground + bold).
    app.handle_mouse(
        &mut ctx,
        test_mouse(col_grip.x + 1, col_grip.y, MouseKind::Move),
    );
    let mut screen = Buffer::new(120, 30);
    let mut view = screen.view();
    app.draw(&mut view);
    let center = screen.cell(col_grip.x + 1, col_grip.y);
    let backing = screen.cell(col_grip.x, col_grip.y).style.bg;
    assert_eq!(center.ch, '■');
    assert_eq!(center.style.fg, ResizeGripState::Hovered.fg_on(backing));
    assert!(center.style.mods.contains(canvat::Mods::BOLD));

    // An active panel drag switches its grip to Dragging.
    let mut down = test_mouse(
        panel_grip.x + 1,
        panel_grip.y,
        MouseKind::Down(MouseButton::Left),
    );
    down.clicks = 1;
    app.handle_mouse(&mut ctx, down);
    let mut screen = Buffer::new(120, 30);
    let mut view = screen.view();
    app.draw(&mut view);
    let center = screen.cell(panel_grip.x + 1, panel_grip.y);
    let backing = screen.cell(panel_grip.x, panel_grip.y).style.bg;
    assert_eq!(center.ch, '■');
    assert_eq!(center.style.fg, ResizeGripState::Dragging.fg_on(backing));
    assert!(center.style.mods.contains(canvat::Mods::BOLD));
    let _ = app.cancel_active_drag(&mut ctx);
}

#[test]
fn grip_hover_hints_describe_drag_actions_without_overwriting_status() {
    let mut app = EngawaApp::new();
    app.set_status("Persistent status");
    let mut ctx = crate::headless::HeadlessContext::new(120, 30);
    let mut screen = Buffer::new(120, 30);
    let layout = app.workspace.layout(120, 30, 0);
    let col_grip = layout.columns[0].grip;
    app.handle_mouse(
        &mut ctx,
        test_mouse(col_grip.x, col_grip.y, MouseKind::Move),
    );
    let hint = app.hover_hint.clone().expect("column grip hint");
    assert!(hint.contains("Column ■"), "{hint}");
    assert!(
        hint.contains("left-drag: resize")
            && hint.contains("right-drag: reorder")
            && hint.contains("both: equalize")
            && hint.contains("Esc cancels"),
        "{hint}"
    );
    assert_eq!(col_grip.w, 3);
    assert!(layout.column_grip_at(col_grip.x + 1, col_grip.y).is_some());
    assert!(layout.column_grip_at(col_grip.x + 2, col_grip.y).is_some());
    let mut view = screen.view();
    app.draw(&mut view);
    let strip: String = (layout.drag_rect.x..layout.drag_rect.right())
        .map(|x| screen.cell(x, 0).ch)
        .collect();
    assert!(strip.contains("Column ■"), "{strip:?}");
    let footer: String = (0..120).map(|x| screen.cell(x, 29).ch).collect();
    assert!(footer.contains("Persistent status"), "{footer:?}");

    let panel_grip = layout.columns[0].panels[0].grip;
    app.handle_mouse(
        &mut ctx,
        test_mouse(panel_grip.x, panel_grip.y, MouseKind::Move),
    );
    let hint = app.hover_hint.clone().expect("panel grip hint");
    assert!(hint.contains("Panel ■"), "{hint}");
    assert!(
        hint.contains("left-drag: move/resize")
            && hint.contains("right-drag: swap")
            && hint.contains("both: equalize")
            && hint.contains("Esc cancels"),
        "{hint}"
    );
    assert_eq!(panel_grip.w, 3);
    assert!(layout.grip_at(panel_grip.x + 1, panel_grip.y).is_some());
    assert!(layout.grip_at(panel_grip.x + 2, panel_grip.y).is_some());
    let mut screen = Buffer::new(120, 30);
    let mut view = screen.view();
    app.draw(&mut view);
    let strip: String = (layout.drag_rect.x..layout.drag_rect.right())
        .map(|x| screen.cell(x, 0).ch)
        .collect();
    assert!(strip.contains("Panel ■"), "{strip:?}");
    let footer: String = (0..120).map(|x| screen.cell(x, 29).ch).collect();
    assert!(footer.contains("Persistent status"), "{footer:?}");

    let drag_x = layout.drag_rect.x + layout.drag_rect.w / 2;
    app.handle_mouse(&mut ctx, test_mouse(drag_x, 0, MouseKind::Move));
    let hint = app.hover_hint.clone().expect("window drag hint");
    assert!(hint.contains("Window drag strip"), "{hint}");
    assert!(hint.contains("drag to move"), "{hint}");
    let mut screen = Buffer::new(120, 30);
    let mut view = screen.view();
    app.draw(&mut view);
    let strip: String = (layout.drag_rect.x..layout.drag_rect.right())
        .map(|x| screen.cell(x, 0).ch)
        .collect();
    assert!(strip.contains("Window drag strip"), "{strip:?}");
    let footer: String = (0..120).map(|x| screen.cell(x, 29).ch).collect();
    assert!(footer.contains("Persistent status"), "{footer:?}");
}

#[test]
fn focus_hover_selection_and_drop_states_have_distinct_styles() {
    let base = temp_base("visual-states");
    for name in ["one.txt", "two.txt", "three.txt"] {
        std::fs::write(base.join(name), b"x").unwrap();
    }
    let dest = base.join("dest");
    std::fs::create_dir_all(&dest).unwrap();
    let mut app = EngawaApp::new();
    app.workspace = Workspace::new(&base);
    let dir_id = app.workspace.columns[0].panels[0].id;
    let right = app.workspace.columns[1].id;
    let dest_id = app.workspace.add_directory_panel(Some(right), dest);
    app.workspace.focus_panel = Some(dir_id);
    app.workspace.focus_command = None;
    app.set_status("Ready");
    let mut ctx = crate::headless::HeadlessContext::new(140, 34);
    let mut screen = Buffer::new(140, 34);
    let mut view = screen.view();
    app.draw(&mut view);
    let p = app.palette().palette;
    let layout = app.workspace.layout(140, 34, 0);
    let dir_geom = layout.panel(dir_id).unwrap();
    let dest_geom = layout.panel(dest_id).unwrap();

    // Focused panel: accent title on header background; unfocused panel:
    // normal text on panel_alt background.
    let focused_title = screen.cell(dir_geom.header.x, dir_geom.header.y);
    assert_eq!(focused_title.style.fg, p.accent);
    assert_eq!(focused_title.style.bg, p.header);
    let unfocused_title = screen.cell(dest_geom.header.x, dest_geom.header.y);
    assert_eq!(unfocused_title.style.fg, p.text);
    assert_eq!(unfocused_title.style.bg, p.panel_alt);

    // Hovering a non-focused panel distinguishes it from both focus and
    // inactivity: strong title on header bg, with a subtle boundary rule.
    app.handle_mouse(
        &mut ctx,
        test_mouse(dest_geom.header.x + 1, dest_geom.header.y, MouseKind::Move),
    );
    let mut screen = Buffer::new(140, 34);
    let mut view = screen.view();
    app.draw(&mut view);
    let hovered_title = screen.cell(dest_geom.header.x, dest_geom.header.y);
    assert_eq!(hovered_title.style.fg, p.strong);
    assert_eq!(hovered_title.style.bg, p.header);
    let focused_rule = screen
        .horizontal_rule(dir_geom.header.x + 2, dir_geom.header.bottom())
        .expect("focused panel rule");
    let hovered_rule = screen
        .horizontal_rule(dest_geom.header.x + 2, dest_geom.header.bottom())
        .expect("hovered panel rule");
    assert_eq!(focused_rule.color, p.accent);
    assert_eq!(hovered_rule.color, p.border);

    // Multi-selection uses the selection row fill and reports its count,
    // while row hover uses the separate hover fill.
    if let Some(PanelContent::Directory(dir)) = app
        .workspace
        .panel_mut(dir_id)
        .map(|panel| &mut panel.content)
    {
        dir.click_row(0, false, false);
        dir.click_row(1, true, false);
        dir.click_row(2, true, false);
        dir.click_row(0, false, false);
        dir.click_row(1, true, false);
    }
    let mut screen = Buffer::new(140, 34);
    let mut view = screen.view();
    app.draw(&mut view);
    let footer: String = (0..140).map(|x| screen.cell(x, 33).ch).collect();
    assert!(footer.contains("2 selected"), "{footer:?}");
    let selected_cells = (dir_geom.content.y..dir_geom.content.bottom())
        .flat_map(|y| (dir_geom.content.x..dir_geom.content.right()).map(move |x| (x, y)))
        .filter(|(x, y)| screen.cell(*x, *y).style.bg == p.selection_row)
        .count();
    assert!(selected_cells > 0);

    // Find a hover hotspot on a non-selected row and verify the hover fill.
    let hover_hit = match &app.workspace.panel(dir_id).unwrap().content {
        PanelContent::Directory(dir) => {
            let selected = &dir.selected;
            let mut found = None;
            'rows: for y in dir_geom.content.y..dir_geom.content.bottom() {
                for x in dir_geom.content.x..dir_geom.content.right() {
                    if let Some(HotspotAction::DirectoryRow(row)) = dir.buffer.hotspot_at(x, y)
                        && !selected.contains(&row)
                    {
                        found = Some((x, y));
                        break 'rows;
                    }
                }
            }
            found
        }
        _ => None,
    };
    if let Some((hx, hy)) = hover_hit {
        app.handle_mouse(&mut ctx, test_mouse(hx, hy, MouseKind::Move));
        let mut screen = Buffer::new(140, 34);
        let mut view = screen.view();
        app.draw(&mut view);
        let hover_cells = (dir_geom.content.y..dir_geom.content.bottom())
            .flat_map(|y| (dir_geom.content.x..dir_geom.content.right()).map(move |x| (x, y)))
            .filter(|(x, y)| screen.cell(*x, *y).style.bg == p.accent_bg)
            .count();
        assert!(
            hover_cells > 0,
            "hovered directory row should use accent_bg"
        );
    }

    // Drop target feedback uses the move=danger tone and paints a bright
    // banner on the target panel.
    app.file_drag = Some(FileDragState {
        source_panel: dir_id,
        sources: vec![base.join("one.txt")],
        hover_drop: None,
        gesture: DragGesture::Left,
    });
    app.update_file_drag(
        &layout,
        test_mouse(
            dest_geom.content.x + 2,
            dest_geom.content.y + 1,
            MouseKind::Move,
        ),
    );
    let feedback = app.drag_feedback.as_ref().unwrap();
    assert_eq!(feedback.tone, DragTone::Danger);
    let mut screen = Buffer::new(140, 34);
    let mut view = screen.view();
    app.draw(&mut view);
    let banner_y = dest_geom.rect.bottom() - 1;
    let banner = screen.cell(dest_geom.rect.x + 1, banner_y);
    assert_eq!(banner.style.bg, p.error);
    assert_eq!(banner.style.fg, p.background);
    assert_eq!(banner.ch, 'M');
    let _ = std::fs::remove_dir_all(base);
}

#[test]
fn narrow_frame_clips_footer_banner_and_danger_modal() {
    let mut app = EngawaApp::new();
    let pid = app.workspace.columns[0].panels[0].id;
    app.set_status("a very long status message that cannot possibly fit in a narrow footer");
    app.drag_feedback = Some(DragFeedback {
            message: "MOVE — deletes source after transfer → a very long destination path · drop to apply · Esc cancels".into(),
            anchor: DragAnchor::Panel(pid),
            tone: DragTone::Danger,
        });
    let (w, h) = (32u16, 12u16);
    let mut screen = Buffer::new(w, h);
    let mut view = screen.view();
    app.draw(&mut view);
    let layout = app.workspace.layout(w, h, 0);
    let p = app.palette().palette;
    let footer: String = (0..w).map(|x| screen.cell(x, h - 1).ch).collect();
    assert_eq!(footer.chars().count(), w as usize);
    assert!(
        footer.contains('…'),
        "footer should be ellipsized: {footer:?}"
    );
    assert!(
        !footer.contains("Ctrl+E"),
        "hint must hide on narrow footer"
    );
    let geom = layout.panel(pid).unwrap();
    assert!(geom.rect.right() <= w && geom.rect.bottom() <= h);
    assert!(geom.content.y >= geom.header.bottom());
    let banner_y = geom.rect.bottom() - 1;
    let banner: String = (geom.rect.x..geom.rect.right())
        .map(|x| screen.cell(x, banner_y).ch)
        .collect();
    assert!(
        banner.contains('…'),
        "banner should be ellipsized: {banner:?}"
    );
    assert!(
        banner.contains('M'),
        "banner should keep the operation prefix: {banner:?}"
    );
    let first = screen.cell(geom.rect.x + 1, banner_y);
    assert_eq!(first.style.bg, p.error);
    assert_eq!(first.style.fg, p.background);

    // Dangerous confirmations use the error-toned border/title/button.
    let mut app = EngawaApp::new();
    let plan = FileOperationPlan::delete(
        vec![PathBuf::from("item.txt")],
        "1 selected item(s) in Directory".into(),
        None,
    )
    .unwrap();
    app.modal = Some(Modal::Confirm {
        title: "Delete 1 item".into(),
        message: "Move 1 item to the Recycle Bin?".into(),
        purpose: ConfirmPurpose::Operation { plan },
        allow_skip: false,
    });
    let mut screen = Buffer::new(80, 24);
    let mut view = screen.view();
    app.draw(&mut view);
    let p = app.palette().palette;
    let (mrect, _, _) = modal_confirm_rects(80, 24);
    let title: String = (mrect.x..mrect.right())
        .map(|x| screen.cell(x, mrect.y + 1).ch)
        .collect();
    assert!(title.contains("DANGER"), "{title:?}");
    let (yes, _, _) = confirm_button_rects(mrect, false);
    let yes_cell = screen.cell(yes.x + 1, yes.y);
    assert_eq!(yes_cell.style.bg, p.error);
    assert_eq!(yes_cell.style.fg, p.background);
}

#[test]
fn panel_states_collapse_maximize_via_commands_keyboard_and_mouse() {
    let base = temp_base("panel-states-ui");
    let mut app = EngawaApp::new();
    app.workspace = Workspace::new(&base);
    let mut ctx = crate::headless::HeadlessContext::new(140, 36);
    let left_col = app.workspace.columns[0].id;
    let dir_panel = app.workspace.columns[0].panels[0].id;
    let repl_panel = app.workspace.add_repl_panel(Some(left_col));
    app.workspace.focus_panel = Some(dir_panel);
    let dir_ctx = app.workspace.context_for_panel(dir_panel).unwrap();

    // collapse -> Collapsed (one title row), again -> Normal.
    app.execute_action("collapse", &dir_ctx).unwrap();
    assert_eq!(
        app.workspace.panel_state(dir_panel),
        Some(PanelState::Collapsed)
    );
    assert!(
        app.status.contains("Collapsed (title bar only)"),
        "{}",
        app.status
    );
    let layout = app.workspace.layout(140, 36, 0);
    let collapsed = layout.panel(dir_panel).unwrap();
    assert_eq!(collapsed.rect.h, 1);
    assert_eq!(collapsed.header.h, 1);
    assert_eq!(collapsed.content.h, 0);
    assert!(layout.panel(repl_panel).is_some());
    let mut screen = Buffer::new(140, 36);
    let mut view = screen.view();
    app.draw(&mut view);
    app.execute_action("collapse", &dir_ctx).unwrap();
    assert_eq!(
        app.workspace.panel_state(dir_panel),
        Some(PanelState::Normal)
    );

    // maximize in a stacked column fills the column and hides siblings.
    app.execute_action("maximize", &dir_ctx).unwrap();
    assert_eq!(
        app.workspace.panel_state(dir_panel),
        Some(PanelState::Maximized)
    );
    assert_eq!(
        app.workspace.panel_maximize_scope(dir_panel),
        Some(MaximizeScope::Column)
    );
    assert!(app.status.contains("Maximized (column)"), "{}", app.status);
    let layout = app.workspace.layout(140, 36, 0);
    assert_eq!(layout.columns[0].panels.len(), 1);
    assert_eq!(layout.columns[0].panels[0].id, dir_panel);
    assert!(layout.panel(repl_panel).is_none());
    // Tab must not focus a sibling hidden by the maximized panel.
    app.workspace.focus_panel = Some(dir_panel);
    app.handle_key(&mut ctx, test_key(Key::Tab));
    assert_eq!(app.workspace.focus_panel, Some(dir_panel));
    app.execute_action("maximize", &dir_ctx).unwrap();
    assert_eq!(
        app.workspace.panel_state(dir_panel),
        Some(PanelState::Normal)
    );

    // A panel alone in its column maximizes over the whole workspace.
    let right_col = app.workspace.columns[1].id;
    let right_panel = app.workspace.add_repl_panel(Some(right_col));
    let right_ctx = app.workspace.context_for_panel(right_panel).unwrap();
    app.execute_action("maximize", &right_ctx).unwrap();
    assert_eq!(
        app.workspace.panel_state(right_panel),
        Some(PanelState::Maximized)
    );
    assert_eq!(
        app.workspace.panel_maximize_scope(right_panel),
        Some(MaximizeScope::Window)
    );
    assert!(app.status.contains("Maximized (window)"), "{}", app.status);
    let layout = app.workspace.layout(140, 36, 0);
    assert_eq!(layout.columns.len(), 1);
    assert_eq!(layout.columns[0].panels.len(), 1);
    assert_eq!(layout.columns[0].panels[0].id, right_panel);
    assert_eq!(layout.columns[0].panels[0].rect, layout.workspace);
    let mut screen = Buffer::new(140, 36);
    let mut view = screen.view();
    app.draw(&mut view);

    // Ctrl+M is bound to maximize and restores the focused panel.
    app.handle_key(
        &mut ctx,
        KeyEvent {
            key: Key::Char('m'),
            ctrl: true,
            alt: false,
            shift: false,
        },
    );
    assert_eq!(
        app.workspace.panel_state(right_panel),
        Some(PanelState::Normal)
    );
    assert_eq!(app.workspace.layout(140, 36, 0).columns.len(), 2);

    // Middle-click the panel grip toggles Collapsed.
    let layout = app.workspace.layout(140, 36, 0);
    let grip = layout.panel(dir_panel).unwrap().grip;
    app.handle_mouse(
        &mut ctx,
        test_mouse(grip.x, grip.y, MouseKind::Down(MouseButton::Middle)),
    );
    assert_eq!(
        app.workspace.panel_state(dir_panel),
        Some(PanelState::Collapsed)
    );
    app.handle_mouse(
        &mut ctx,
        test_mouse(grip.x, grip.y, MouseKind::Up(MouseButton::Middle)),
    );
    app.handle_mouse(
        &mut ctx,
        test_mouse(grip.x, grip.y, MouseKind::Down(MouseButton::Middle)),
    );
    assert_eq!(
        app.workspace.panel_state(dir_panel),
        Some(PanelState::Normal)
    );
    app.handle_mouse(
        &mut ctx,
        test_mouse(grip.x, grip.y, MouseKind::Up(MouseButton::Middle)),
    );

    // Double-click the grip maximizes; another double-click restores Normal.
    let mut double_down = test_mouse(grip.x, grip.y, MouseKind::Down(MouseButton::Left));
    double_down.clicks = 2;
    app.handle_mouse(&mut ctx, double_down);
    assert_eq!(
        app.workspace.panel_state(dir_panel),
        Some(PanelState::Maximized)
    );
    app.handle_mouse(
        &mut ctx,
        test_mouse(grip.x, grip.y, MouseKind::Up(MouseButton::Left)),
    );
    let layout = app.workspace.layout(140, 36, 0);
    let maxed_grip = layout.panel(dir_panel).unwrap().grip;
    let mut double_down = test_mouse(
        maxed_grip.x,
        maxed_grip.y,
        MouseKind::Down(MouseButton::Left),
    );
    double_down.clicks = 2;
    app.handle_mouse(&mut ctx, double_down);
    assert_eq!(
        app.workspace.panel_state(dir_panel),
        Some(PanelState::Normal)
    );
    app.handle_mouse(
        &mut ctx,
        test_mouse(maxed_grip.x, maxed_grip.y, MouseKind::Up(MouseButton::Left)),
    );
    let _ = std::fs::remove_dir_all(base);
}
