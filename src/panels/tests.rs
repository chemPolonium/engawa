use super::directory::LoadEvent;
use super::*;
use crate::buffer::Decoration;
use crate::fs_ops::TaskControl;

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "engawa-panel-test-{name}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn directory_panel_lists_sorts_filters_and_multi_selects() {
    let dir = temp_dir("dir");
    std::fs::create_dir_all(dir.join("beta")).unwrap();
    std::fs::write(dir.join("alpha.txt"), b"hello").unwrap();
    std::fs::write(dir.join(".hidden"), b"x").unwrap();
    let mut panel = DirectoryPanel::open(&dir);
    let names: Vec<String> = panel.entries.iter().map(|e| e.name.clone()).collect();
    assert_eq!(names, vec!["beta", ".hidden", "alpha.txt"]);
    assert!(panel.buffer.text().contains("alpha.txt"));
    assert!(panel.buffer.text().contains(".hidden"));
    // Dotfiles are shown by default and can be hidden with the toggle.
    panel.toggle_hidden();
    assert!(!panel.entries.iter().any(|e| e.name == ".hidden"));
    panel.toggle_hidden();
    assert!(panel.entries.iter().any(|e| e.name == ".hidden"));
    // Multi selection with ctrl and range.
    panel.click_row(0, false, false);
    assert_eq!(panel.selected_paths(), vec![dir.join("beta")]);
    panel.click_row(1, true, false);
    assert_eq!(panel.selected.len(), 2);
    panel.click_row(0, false, true);
    assert_eq!(panel.selected.len(), 2);
    // Filter and sort.
    panel.set_filter("alpha".into());
    assert_eq!(panel.entries.len(), 1);
    assert_eq!(panel.entries[0].name, "alpha.txt");
    panel.clear_filter();
    panel.set_filter("zzz".into());
    assert!(panel.entries.is_empty());
    assert!(panel.buffer.text().contains("no matching entries"));
    panel.clear_filter();
    panel.set_sort(SortKey::Size);
    assert_eq!(panel.entries[2].name, "alpha.txt");
    // Buffer hotspot maps back to row 0.
    let mut screen = canvat::Buffer::new(200, 10);
    let mut view = screen.view();
    let theme = canvat::Theme::orange();
    panel.buffer.render(
        &mut view,
        canvat::Rect::new(0, 0, 200, 10),
        &theme.palette,
        theme.palette.panel,
        true,
        0,
    );
    // First buffer row shows the full path; entry rows start below it.
    assert_eq!(
        panel.buffer.line(0),
        Some(dir.display().to_string().as_str())
    );
    assert!(
        matches!(
            panel.buffer.hotspot_at(1, 0),
            Some(HotspotAction::DirectoryPath(_))
        ),
        "path row exposes clickable directory breadcrumbs"
    );
    assert_eq!(
        panel.buffer.hotspot_at(1, 1),
        Some(HotspotAction::DirectoryRow(0))
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn directory_path_breadcrumbs_cover_ancestors_and_hover() {
    let dir = temp_dir("crumbs");
    let nested = dir.join("alpha").join("beta");
    std::fs::create_dir_all(&nested).unwrap();
    let mut panel = DirectoryPanel::open(&nested);
    let display = nested.display().to_string();
    assert_eq!(panel.buffer.line(0), Some(display.as_str()));
    let total = display.chars().count();
    let segments = panel.path_segments.clone();
    assert!(segments.len() >= 3);
    assert_eq!(segments.first().unwrap().start, 0);
    assert_eq!(segments.last().unwrap().end, total);
    assert_eq!(segments.last().unwrap().path, nested);
    assert!(segments.iter().any(|s| s.path == dir));
    assert!(segments.iter().any(|s| s.path == nested.parent().unwrap()));
    for pair in segments.windows(2) {
        assert_eq!(pair[0].end, pair[1].start);
    }
    let theme = canvat::Theme::orange();
    let p = theme.palette;
    let width = (total as u16).saturating_add(8);
    let mut screen = canvat::Buffer::new(width, 10);
    let mut view = screen.view();
    panel.buffer.render(
        &mut view,
        canvat::Rect::new(0, 0, width, 10),
        &p,
        p.panel,
        true,
        0,
    );
    for segment in &segments {
        assert_eq!(
            panel.buffer.hotspot_at(segment.start as u16, 0),
            Some(HotspotAction::DirectoryPath(segment.path.clone()))
        );
    }
    let hovered = segments[1].clone();
    panel.set_hovered_path(Some(hovered.path.clone()));
    let style = panel
        .buffer
        .spans()
        .iter()
        .find(|s| s.start == hovered.start && s.end == hovered.end)
        .unwrap()
        .style;
    assert_eq!(style.bg, p.accent_bg);
    assert_eq!(style.fg, p.strong);
    panel.set_hovered_path(None);
    let plain = panel
        .buffer
        .spans()
        .iter()
        .find(|s| s.start == hovered.start && s.end == hovered.end)
        .unwrap()
        .style;
    assert_ne!(plain.bg, p.accent_bg);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn directory_compact_view_uses_columns_and_toggles_to_details() {
    let dir = temp_dir("compact");
    std::fs::create_dir_all(dir.join("sub")).unwrap();
    for name in ["a.txt", "b.txt", "c.txt", "d.txt"] {
        std::fs::write(dir.join(name), b"x").unwrap();
    }
    let mut panel = DirectoryPanel::open(&dir);
    assert_eq!(panel.view, DirectoryView::Compact);
    panel.set_view_width(20);
    // max name width 5 + 2 gap => 3 columns at width 20.
    assert_eq!(panel.grid_cols, 3);
    let line1 = panel.buffer.line(1).unwrap().to_string();
    let line2 = panel.buffer.line(2).unwrap().to_string();
    assert!(line1.contains("sub"), "{line1:?}");
    assert!(line1.contains("a.txt"), "{line1:?}");
    assert!(line1.contains("b.txt"), "{line1:?}");
    assert!(line2.contains("c.txt"), "{line2:?}");
    assert!(line2.contains("d.txt"), "{line2:?}");
    assert!(!panel.buffer.text().contains("<DIR>"));
    // Compact cells map each grid column to its own directory row.
    let theme = canvat::Theme::orange();
    let path_rows = (dir.display().to_string().chars().count() as u16).div_ceil(20);
    let entry_y = path_rows;
    let mut screen = canvat::Buffer::new(20, entry_y + 2);
    let mut view = screen.view();
    panel.buffer.render(
        &mut view,
        canvat::Rect::new(0, 0, 20, entry_y + 2),
        &theme.palette,
        theme.palette.panel,
        true,
        0,
    );
    let grid_row = panel.buffer.line(1).unwrap().to_string();
    assert!(grid_row.starts_with("sub"), "{grid_row:?}");
    assert_eq!(
        panel.buffer.hotspot_at(0, entry_y),
        Some(HotspotAction::DirectoryRow(0))
    );
    let second_col = grid_row.find("a.txt").unwrap() as u16;
    assert_eq!(
        panel.buffer.hotspot_at(second_col, entry_y),
        Some(HotspotAction::DirectoryRow(1))
    );
    // Hover highlights an entry cell without selecting it.
    panel.set_hovered_entry(Some(1));
    assert!(
        panel
            .buffer
            .spans()
            .iter()
            .any(|span| span.style.bg == theme.palette.accent_bg)
    );
    panel.set_hovered_entry(None);
    assert!(
        !panel
            .buffer
            .spans()
            .iter()
            .any(|span| span.style.bg == theme.palette.accent_bg)
    );
    // Shift-click selects a range across compact cells.
    panel.click_row(0, false, false);
    panel.click_row(2, false, true);
    assert_eq!(panel.selection_or_cursor(), vec![0, 1, 2]);
    panel.clear_selection();
    // Toggle to detailed rows and back.
    assert_eq!(panel.toggle_view(), "detailed list");
    assert!(panel.buffer.text().contains("<DIR>"));
    assert!(panel.buffer.line(1).unwrap().contains("sub"));
    assert_eq!(panel.toggle_view(), "compact columns");
    assert!(!panel.buffer.text().contains("<DIR>"));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn directory_type_ahead_jumps_to_matches() {
    let dir = temp_dir("typeahead");
    for name in ["apple.txt", "apricot.txt", "banana.txt"] {
        std::fs::write(dir.join(name), b"x").unwrap();
    }
    let mut panel = DirectoryPanel::open(&dir);
    assert!(panel.type_ahead('a', 0));
    assert_eq!(panel.cursor_entry().unwrap().name, "apple.txt");
    assert!(panel.type_ahead('p', 1));
    assert_eq!(panel.cursor_entry().unwrap().name, "apricot.txt");
    // Timeout starts a new search prefix.
    assert!(panel.type_ahead('b', 500));
    assert_eq!(panel.cursor_entry().unwrap().name, "banana.txt");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn directory_type_ahead_matches_prefix_and_substring() {
    let dir = temp_dir("typeahead-substring");
    for name in ["alpha.txt", "superman.txt", "zebra.txt"] {
        std::fs::write(dir.join(name), b"x").unwrap();
    }
    let mut panel = DirectoryPanel::open(&dir);
    assert!(panel.type_ahead('s', 0));
    assert_eq!(panel.cursor_entry().unwrap().name, "superman.txt");
    assert!(panel.type_ahead('m', 10));
    assert!(panel.type_ahead('a', 20));
    assert!(panel.type_ahead('n', 30));
    assert_eq!(panel.cursor_entry().unwrap().name, "superman.txt");
    assert_eq!(panel.type_ahead_query(), "sman");
    // A new burst can match a substring that does not start the name.
    assert!(panel.type_ahead('m', 500));
    assert!(panel.type_ahead('a', 510));
    assert_eq!(panel.cursor_entry().unwrap().name, "superman.txt");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn directory_async_load_polls_result() {
    let dir = temp_dir("async");
    std::fs::write(dir.join("later.txt"), b"x").unwrap();
    let mut panel = DirectoryPanel::open_deferred(&dir);
    assert!(panel.is_loading());
    assert!(panel.entries.is_empty());
    assert!(panel.buffer.text().contains("(loading...)"));
    panel.ensure_load_started(None);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let mut changed = false;
    while std::time::Instant::now() < deadline {
        if panel.poll_load() {
            changed = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(changed, "background loader should finish");
    assert!(!panel.is_loading());
    assert_eq!(panel.entries.len(), 1);
    assert_eq!(panel.entries[0].name, "later.txt");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn directory_history_supports_back_forward_and_persistence() {
    let dir = temp_dir("history");
    let first = dir.join("first");
    let second = dir.join("second");
    std::fs::create_dir_all(&first).unwrap();
    std::fs::create_dir_all(&second).unwrap();
    let mut panel = DirectoryPanel::open(&dir);
    panel.set_path(&first);
    panel.set_path(&second);
    assert!(panel.can_go_back());
    assert!(panel.go_back());
    assert_eq!(panel.path, first);
    assert!(panel.can_go_forward());
    assert!(panel.go_forward());
    assert_eq!(panel.path, second);
    let state = panel.persistence_state();
    let mut restored = DirectoryPanel::open(&second);
    restored.apply_persistence_state(&state);
    assert!(restored.go_back());
    assert_eq!(restored.path, first);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn directory_history_restores_selection_and_scroll_per_panel() {
    let dir = temp_dir("history-position");
    let child = dir.join("child");
    std::fs::create_dir_all(&child).unwrap();
    for index in 0..40 {
        std::fs::write(dir.join(format!("file-{index:02}.txt")), b"x").unwrap();
    }
    for name in ["child-a.txt", "child-b.txt", "child-c.txt"] {
        std::fs::write(child.join(name), b"x").unwrap();
    }
    let mut panel = DirectoryPanel::open(&dir);
    panel.set_view(DirectoryView::Detailed);
    let target = panel
        .entries
        .iter()
        .position(|entry| entry.name == "file-20.txt")
        .unwrap();
    panel.click_row(target, false, false);
    panel.buffer.set_view_row(9);
    let parent_cursor = panel.cursor_path().unwrap();
    let parent_selected = panel.selected_paths();
    assert_eq!(panel.buffer.view_row(), 9);

    panel.set_path(&child);
    let child_target = panel
        .entries
        .iter()
        .position(|entry| entry.name == "child-b.txt")
        .unwrap();
    panel.click_row(child_target, false, false);
    panel.buffer.set_view_row(1);
    let child_cursor = panel.cursor_path().unwrap();
    let child_selected = panel.selected_paths();

    assert!(panel.go_back());
    assert_eq!(panel.path, dir);
    assert_eq!(panel.cursor_path(), Some(parent_cursor.clone()));
    assert_eq!(panel.selected_paths(), parent_selected);
    assert_eq!(panel.buffer.view_row(), 9);

    assert!(panel.go_forward());
    assert_eq!(panel.path, child);
    assert_eq!(panel.cursor_path(), Some(child_cursor));
    assert_eq!(panel.selected_paths(), child_selected);
    assert_eq!(panel.buffer.view_row(), 1);

    assert!(panel.go_parent());
    assert_eq!(panel.path, dir);
    assert_eq!(panel.cursor_path(), Some(parent_cursor));
    assert_eq!(panel.selected_paths(), parent_selected);
    assert_eq!(panel.buffer.view_row(), 9);

    // Each panel owns an independent history.
    let other = DirectoryPanel::open(&dir);
    assert!(!other.can_go_back());
    assert!(!other.can_go_forward());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn directory_history_positions_persist_roundtrip() {
    let dir = temp_dir("history-persist-pos");
    let child = dir.join("child");
    std::fs::create_dir_all(&child).unwrap();
    for index in 0..10 {
        std::fs::write(dir.join(format!("file-{index}.txt")), b"x").unwrap();
    }
    let mut panel = DirectoryPanel::open(&dir);
    panel.set_view(DirectoryView::Detailed);
    let target = panel
        .entries
        .iter()
        .position(|entry| entry.name == "file-5.txt")
        .unwrap();
    panel.click_row(target, false, false);
    panel.buffer.set_view_row(3);
    let selected = panel.selected_paths();
    panel.set_path(&child);
    let state = panel.persistence_state();

    let mut restored = DirectoryPanel::open(&child);
    restored.apply_persistence_state(&state);
    assert!(restored.go_back());
    assert_eq!(restored.path, dir);
    assert_eq!(restored.selected_paths(), selected);
    assert_eq!(restored.buffer.view_row(), 3);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn directory_refresh_and_sort_preserve_selection_by_path() {
    let dir = temp_dir("refresh-selection");
    for name in ["alpha.txt", "beta.txt", "gamma.txt"] {
        std::fs::write(dir.join(name), b"x").unwrap();
    }
    let mut panel = DirectoryPanel::open(&dir);
    panel.set_view(DirectoryView::Detailed);
    let beta = panel
        .entries
        .iter()
        .position(|entry| entry.name == "beta.txt")
        .unwrap();
    panel.click_row(beta, false, false);
    let beta_path = dir.join("beta.txt");
    assert_eq!(panel.selected_paths(), vec![beta_path.clone()]);

    std::fs::write(dir.join("delta.txt"), b"x").unwrap();
    panel.refresh();
    assert!(panel.entries.iter().any(|entry| entry.name == "delta.txt"));
    assert_eq!(panel.cursor_path(), Some(beta_path.clone()));
    assert_eq!(panel.selected_paths(), vec![beta_path.clone()]);

    panel.set_sort(SortKey::Size);
    assert_eq!(panel.cursor_path(), Some(beta_path.clone()));
    assert_eq!(panel.selected_paths(), vec![beta_path]);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn directory_natural_extension_and_dirs_first_sorting() {
    let dir = temp_dir("sort-options");
    std::fs::create_dir_all(dir.join("b_dir")).unwrap();
    std::fs::create_dir_all(dir.join("a_dir")).unwrap();
    for name in ["file10.txt", "file2.txt", "file1.txt", "z.md", "a.rs"] {
        std::fs::write(dir.join(name), b"x").unwrap();
    }
    let mut panel = DirectoryPanel::open(&dir);
    panel.set_sort(SortKey::Natural);
    let names: Vec<String> = panel.entries.iter().map(|e| e.name.clone()).collect();
    assert_eq!(&names[..2], ["a_dir", "b_dir"]);
    let pos = |needle: &str| names.iter().position(|name| name == needle).unwrap();
    assert!(pos("file1.txt") < pos("file2.txt"));
    assert!(pos("file2.txt") < pos("file10.txt"));

    panel.set_sort(SortKey::Extension);
    let names: Vec<String> = panel.entries.iter().map(|e| e.name.clone()).collect();
    assert_eq!(&names[..2], ["a_dir", "b_dir"]);
    assert_eq!(
        &names[2..],
        ["z.md", "a.rs", "file1.txt", "file2.txt", "file10.txt"]
    );

    panel.set_sort(SortKey::Name);
    assert!(panel.dirs_first);
    panel.toggle_dirs_first();
    assert!(!panel.dirs_first);
    let names: Vec<String> = panel.entries.iter().map(|e| e.name.clone()).collect();
    assert_eq!(names[0], "a.rs");
    assert!(names.iter().position(|n| n == "a_dir").unwrap() > 0);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn directory_streaming_chunks_update_entries_before_completion() {
    let dir = temp_dir("streaming");
    std::fs::write(dir.join("one.txt"), b"1").unwrap();
    let mut panel = DirectoryPanel::open(&dir);
    panel.entries.clear();
    panel.loading = true;
    let (tx, rx) = std::sync::mpsc::channel();
    panel.pending_load = Some(rx);
    let make_entry = |name: &str| crate::fs_ops::DirEntry {
        name: name.into(),
        path: dir.join(name),
        is_dir: false,
        is_symlink: false,
        size: 1,
        modified: 0,
    };
    tx.send(LoadEvent::Chunk(vec![make_entry("one.txt")]))
        .unwrap();
    assert!(panel.poll_load());
    assert!(panel.is_loading());
    assert_eq!(panel.entries.len(), 1);
    assert_eq!(panel.entries[0].name, "one.txt");
    tx.send(LoadEvent::Chunk(vec![make_entry("two.txt")]))
        .unwrap();
    tx.send(LoadEvent::Done(Ok(None))).unwrap();
    assert!(panel.poll_load());
    assert!(!panel.is_loading());
    assert_eq!(panel.entries.len(), 2);
    assert_eq!(panel.entries[0].name, "one.txt");
    assert_eq!(panel.entries[1].name, "two.txt");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn places_panel_lists_favorites_drives_and_recent_hotspots() {
    let dir = temp_dir("places");
    let favorite = dir.join("favorite");
    let recent = dir.join("recent");
    std::fs::create_dir_all(&favorite).unwrap();
    std::fs::create_dir_all(&recent).unwrap();
    let mut panel = PlacesPanel::new(
        std::slice::from_ref(&favorite),
        std::slice::from_ref(&recent),
    );
    let text = panel.buffer.text().to_string();
    assert!(text.contains("Favorites"), "{text}");
    assert!(text.contains("Drives"), "{text}");
    assert!(text.contains("Recent"), "{text}");
    assert!(text.contains(&favorite.display().to_string()), "{text}");
    assert!(text.contains(&recent.display().to_string()), "{text}");
    let mut screen = canvat::Buffer::new(120, 20);
    let mut view = screen.view();
    let theme = palette();
    panel.buffer.render(
        &mut view,
        canvat::Rect::new(0, 0, 120, 20),
        &theme.palette,
        theme.palette.panel,
        false,
        0,
    );
    assert!(
        panel
            .buffer
            .hotspots()
            .iter()
            .any(|hotspot| { hotspot.action == HotspotAction::DirectoryPath(favorite.clone()) })
    );
    assert!(
        panel
            .buffer
            .hotspots()
            .iter()
            .any(|hotspot| { hotspot.action == HotspotAction::DirectoryPath(recent.clone()) })
    );
    let empty = PlacesPanel::new(&[], &[]);
    assert!(empty.buffer.text().contains("no favorites"));
    assert!(empty.buffer.text().contains("no recent"));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn directory_unified_selection_supports_all_invert_glob_and_regex() {
    let dir = temp_dir("dir-select");
    let a = dir.join("a.rs");
    let b = dir.join("b.rs");
    let c = dir.join("c.txt");
    std::fs::write(&a, b"a").unwrap();
    std::fs::write(&b, b"b").unwrap();
    std::fs::write(&c, b"c").unwrap();
    let mut panel = DirectoryPanel::open(&dir);
    assert_eq!(panel.select_all(), 3);
    assert_eq!(panel.selected.len(), 3);
    assert_eq!(panel.invert_selection(), 0);
    assert_eq!(panel.selected.len(), 0);
    assert_eq!(panel.invert_selection(), 3);
    panel.clear_selection();

    assert_eq!(panel.select_matching("*.rs", false).unwrap(), 2);
    assert_eq!(panel.selected_paths(), vec![a.clone(), b.clone()]);
    assert_eq!(panel.select_matching(r"^c\.txt$", true).unwrap(), 1);
    assert_eq!(panel.selected_paths(), vec![c]);
    assert!(panel.select_matching(r"[", true).is_err());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn file_set_selection_and_algebra_commands() {
    let dir = temp_dir("fileset-select");
    let a = dir.join("a.rs");
    let b = dir.join("b.rs");
    let c = dir.join("c.txt");
    let d = dir.join("d.md");
    for path in [&a, &b, &c, &d] {
        std::fs::write(path, b"x").unwrap();
    }
    let mut set = FileSetPanel::from_paths([a.clone(), b.clone(), c.clone()]);
    assert_eq!(set.select_all(), 3);
    assert_eq!(set.invert_selection(), 0);
    assert_eq!(set.invert_selection(), 3);
    set.clear_selection();
    assert_eq!(set.select_matching("*.rs", false).unwrap(), 2);
    assert_eq!(set.selected_count(), 2);
    assert_eq!(set.selected_paths(), vec![a.clone(), b.clone()]);
    assert_eq!(set.select_matching(r"^c\.txt$", true).unwrap(), 1);
    assert_eq!(set.selected_paths(), vec![c.clone()]);

    let mut union = FileSetPanel::from_paths([a.clone(), b.clone()]);
    assert_eq!(union.union_paths(&[b.clone(), c.clone(), d.clone()]), 2);
    assert_eq!(union.paths, vec![a.clone(), b.clone(), c.clone(), d]);
    assert_eq!(union.intersect_paths(std::slice::from_ref(&c)), 3);
    assert_eq!(union.paths, vec![c.clone()]);
    assert_eq!(union.exclude_paths(std::slice::from_ref(&c)), 1);
    assert!(union.is_empty());

    // Multi-selection removal removes all selected entries from the set.
    let mut remove = FileSetPanel::from_paths([a.clone(), b.clone(), c.clone()]);
    remove.click_row(0, false, false);
    remove.click_row(1, true, false);
    let removed = remove.remove_selected_entries();
    assert_eq!(removed.len(), 2);
    assert_eq!(remove.paths, vec![c]);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn search_panel_unified_selection_and_collect_paths() {
    let dir = temp_dir("search-select");
    let a = dir.join("a.rs");
    let b = dir.join("b.rs");
    let c = dir.join("c.txt");
    std::fs::write(&a, b"a").unwrap();
    std::fs::write(&b, b"b").unwrap();
    std::fs::write(&c, b"c").unwrap();
    let mut search = SearchPanel::new(dir.clone());
    search.results = vec![a.clone(), b.clone(), c.clone()];
    search.done = true;
    search.rebuild();
    // With no explicit selection, the cursor item is the scope; never all
    // visible results implicitly.
    assert_eq!(search.cursor_path(), Some(a.clone()));
    assert_eq!(search.selected_paths(), vec![a.clone()]);
    search.set_cursor_path(Some(b.clone()));
    assert_eq!(search.selected_paths(), vec![b.clone()]);
    search.set_cursor_path(Some(a.clone()));
    search.click_path(&b, false, false);
    assert_eq!(search.selected_paths(), vec![b.clone()]);
    search.click_path(&a, true, false);
    assert_eq!(search.selected_paths(), vec![a.clone(), b.clone()]);
    search.clear_selection();
    assert_eq!(search.selected_paths(), vec![a.clone()]);
    assert_eq!(search.select_matching("*.rs", false).unwrap(), 2);
    assert_eq!(search.selected_paths(), vec![a.clone(), b.clone()]);
    assert_eq!(search.invert_selection(), 1);
    assert_eq!(search.selected_paths(), vec![c]);
    assert_eq!(search.select_all(), 3);
    assert_eq!(search.selected_paths().len(), 3);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn search_panel_matches_view_tracks_hits_snippets_and_selection() {
    let dir = temp_dir("search-matches");
    let a = dir.join("a.txt");
    let b = dir.join("b.txt");
    std::fs::write(&a, b"alpha needle\nneedle again\n").unwrap();
    std::fs::write(&b, b"x needle y\n").unwrap();
    let mut panel = SearchPanel::new(dir.clone());
    panel.start(dir.clone(), "needle".into());
    panel.mode = SearchMode::Content;
    panel.options = SearchOptions::content_default();
    panel.hits = vec![
        SearchHit::content(a.clone(), 1, 7, "alpha needle".into(), Some(6)),
        SearchHit::content(a.clone(), 2, 1, "needle again".into(), Some(6)),
        SearchHit::content(b.clone(), 1, 3, "x needle y".into(), Some(6)),
    ];
    panel.results = vec![a.clone(), b.clone()];
    panel.done = true;
    panel.view = SearchView::Matches;
    panel.rebuild();
    assert_eq!(panel.visible_result_count(), 3);
    assert_eq!(panel.cursor_match().unwrap().line, Some(1));
    panel.move_cursor(1);
    assert_eq!(panel.cursor_match().unwrap().line, Some(2));
    assert_eq!(panel.cursor_path(), Some(a.clone()));
    assert_eq!(panel.selected_paths(), vec![a.clone()]);
    panel.move_cursor(1);
    assert_eq!(panel.cursor_match().unwrap().path, b);
    assert_eq!(panel.cursor_path(), Some(b.clone()));

    // Files view collapses hits to unique paths; toggling back restores
    // the hit under the cursor path.
    assert_eq!(panel.toggle_view(), "Files");
    assert_eq!(panel.visible_result_count(), 2);
    assert_eq!(panel.cursor_path(), Some(b.clone()));
    assert_eq!(panel.toggle_view(), "Matches");
    assert_eq!(panel.visible_result_count(), 3);
    assert_eq!(panel.cursor_match().unwrap().path, b);

    // Filtering matches snippet text, not only path text.
    panel.result_filter = "again".into();
    panel.rebuild();
    assert_eq!(panel.visible_result_count(), 1);
    assert_eq!(panel.cursor_match().unwrap().line, Some(2));
    panel.selected.clear();
    panel.selected.insert(b.clone());
    assert!(panel.visible_selected_paths().is_empty());
    assert_eq!(panel.hidden_selected_paths(), vec![b.clone()]);
    panel.result_filter.clear();
    panel.selected.clear();
    panel.rebuild();

    // Matches rows carry SearchMatch hotspots and render line/column text.
    let mut screen = canvat::Buffer::new(120, 10);
    let mut view = screen.view();
    let theme = palette();
    panel.buffer.render(
        &mut view,
        canvat::Rect::new(0, 0, 120, 10),
        &theme.palette,
        theme.palette.panel,
        false,
        0,
    );
    let body = panel.buffer.text().to_string();
    assert!(body.contains(&format!("{}:1:7", a.display())), "{body}");
    assert!(body.contains("alpha needle"), "{body}");
    assert_eq!(
        panel.buffer.hotspot_at(2, 3),
        Some(HotspotAction::SearchMatch { index: 0 })
    );
    panel.click_hit(2, false, false);
    assert_eq!(panel.cursor_path(), Some(b.clone()));
    assert_eq!(panel.cursor_hit, Some(2));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn preview_panel_renders_text_directory_and_binary_hex() {
    let dir = temp_dir("preview-content");
    let text = dir.join("note.txt");
    std::fs::write(&text, b"hello preview\nsecond line").unwrap();
    let preview = PreviewPanel::with_state(PreviewMode::Follow, Some(text.clone()), None);
    let body = preview.buffer.text().to_string();
    assert!(body.contains("mode: Follow"), "{body}");
    assert!(body.contains(&text.display().to_string()), "{body}");
    assert!(body.contains("type: file"), "{body}");
    assert!(body.contains("hello preview"), "{body}");
    assert!(body.contains("second line"), "{body}");

    let dir_preview = PreviewPanel::with_state(PreviewMode::Pin, Some(dir.clone()), None);
    let body = dir_preview.buffer.text().to_string();
    assert!(body.contains("type: directory"), "{body}");
    assert!(body.contains("note.txt"), "{body}");
    assert!(body.contains("entries:"), "{body}");

    let binary = dir.join("data.bin");
    std::fs::write(&binary, [0u8, 1, 2, 0xff, b'A', b'B']).unwrap();
    let bin_preview = PreviewPanel::with_state(PreviewMode::Manual, Some(binary), None);
    let body = bin_preview.buffer.text().to_string();
    assert!(body.contains("hex dump"), "{body}");
    assert!(body.contains("00000000"), "{body}");
    assert!(body.contains("00 01 02 ff 41 42"), "{body}");

    // JSON is pretty-printed when valid.
    let json = dir.join("data.json");
    std::fs::write(&json, br#"{"a":1,"b":[true,"x"]}"#).unwrap();
    let json_preview = PreviewPanel::with_state(PreviewMode::Manual, Some(json), None);
    let body = json_preview.buffer.text().to_string();
    assert!(body.contains("--- json ---"), "{body}");
    assert!(body.contains("\"a\": 1"), "{body}");
    assert!(body.contains("\"b\": ["), "{body}");
    assert!(body.contains("true"), "{body}");

    // CSV becomes an aligned table with quoted cells handled.
    let csv = dir.join("table.csv");
    std::fs::write(
        &csv,
        "name,note\n\"alpha, one\",\"say \"\"hi\"\"\"\nbeta,plain\n",
    )
    .unwrap();
    let csv_preview = PreviewPanel::with_state(PreviewMode::Manual, Some(csv), None);
    let body = csv_preview.buffer.text().to_string();
    assert!(body.contains("--- table ---"), "{body}");
    assert!(body.contains("name"), "{body}");
    assert!(body.contains("│"), "{body}");
    assert!(body.contains("alpha, one"), "{body}");
    assert!(body.contains("say \"hi\""), "{body}");

    // Image metadata for PNG.
    let png = dir.join("pixel.png");
    let mut png_bytes = vec![137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13];
    png_bytes.extend_from_slice(b"IHDR");
    png_bytes.extend_from_slice(&320u32.to_be_bytes());
    png_bytes.extend_from_slice(&200u32.to_be_bytes());
    std::fs::write(&png, png_bytes).unwrap();
    let png_preview = PreviewPanel::with_state(PreviewMode::Manual, Some(png), None);
    let body = png_preview.buffer.text().to_string();
    assert!(body.contains("--- image ---"), "{body}");
    assert!(body.contains("format: PNG"), "{body}");
    assert!(body.contains("dimensions: 320 x 200"), "{body}");

    // ZIP central directory listing without extracting files.
    let zip = dir.join("archive.zip");
    let name = b"folder/example.txt";
    let mut zip_bytes = Vec::new();
    zip_bytes.extend_from_slice(&[0x50, 0x4b, 0x01, 0x02]);
    zip_bytes.extend_from_slice(&20u16.to_le_bytes()); // made by
    zip_bytes.extend_from_slice(&20u16.to_le_bytes()); // needed
    zip_bytes.extend_from_slice(&0u16.to_le_bytes()); // flags
    zip_bytes.extend_from_slice(&0u16.to_le_bytes()); // method
    zip_bytes.extend_from_slice(&[0u8; 12]); // time/date/crc/comp size
    zip_bytes.extend_from_slice(&123u32.to_le_bytes()); // uncompressed size
    zip_bytes.extend_from_slice(&(name.len() as u16).to_le_bytes());
    zip_bytes.extend_from_slice(&0u16.to_le_bytes()); // extra
    zip_bytes.extend_from_slice(&0u16.to_le_bytes()); // comment
    zip_bytes.extend_from_slice(&0u16.to_le_bytes()); // disk
    zip_bytes.extend_from_slice(&0u16.to_le_bytes()); // internal
    zip_bytes.extend_from_slice(&0u32.to_le_bytes()); // external
    zip_bytes.extend_from_slice(&0u32.to_le_bytes()); // offset
    zip_bytes.extend_from_slice(name);
    let central_size = zip_bytes.len() as u32;
    zip_bytes.extend_from_slice(&[0x50, 0x4b, 0x05, 0x06]);
    zip_bytes.extend_from_slice(&[0u8; 4]); // disks
    zip_bytes.extend_from_slice(&1u16.to_le_bytes());
    zip_bytes.extend_from_slice(&1u16.to_le_bytes());
    zip_bytes.extend_from_slice(&central_size.to_le_bytes());
    zip_bytes.extend_from_slice(&0u32.to_le_bytes()); // central offset
    zip_bytes.extend_from_slice(&0u16.to_le_bytes()); // comment len
    std::fs::write(&zip, zip_bytes).unwrap();
    let zip_preview = PreviewPanel::with_state(PreviewMode::Manual, Some(zip), None);
    let body = zip_preview.buffer.text().to_string();
    assert!(body.contains("--- zip archive ---"), "{body}");
    assert!(body.contains("folder/example.txt"), "{body}");
    assert!(body.contains("123 B"), "{body}");

    // Updating a followed file's metadata refreshes the preview content.
    let watched = dir.join("watched.txt");
    std::fs::write(&watched, b"short").unwrap();
    let mut follow = PreviewPanel::with_state(PreviewMode::Follow, Some(watched.clone()), None);
    assert!(follow.buffer.text().contains("short"));
    std::fs::write(&watched, b"much longer content").unwrap();
    assert!(follow.refresh_if_changed());
    assert!(follow.buffer.text().contains("much longer content"));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn directory_watch_detects_existing_file_metadata_changes() {
    let dir = temp_dir("watch-entry");
    let file = dir.join("data.txt");
    std::fs::write(&file, b"a").unwrap();
    let mut panel = DirectoryPanel::open(&dir);
    assert!(!panel.refresh_if_changed());
    // Modifying an existing file's contents/length may not change the
    // directory timestamp on every platform, so entry metadata is watched.
    std::fs::write(&file, b"much longer contents").unwrap();
    assert!(panel.refresh_if_changed());
    assert_eq!(panel.entries[0].size, 20);
    assert!(!panel.refresh_if_changed());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn file_set_watch_detects_external_existence_changes() {
    let dir = temp_dir("watch-fileset");
    let a = dir.join("a.txt");
    let b = dir.join("b.txt");
    std::fs::write(&a, b"a").unwrap();
    std::fs::write(&b, b"b").unwrap();
    let mut set = FileSetPanel::from_paths([a.clone(), b.clone()]);
    assert!(!set.refresh_existence());
    std::fs::remove_file(&b).unwrap();
    assert!(set.refresh_existence());
    assert!(!set.refresh_existence());
    std::fs::write(&b, b"back").unwrap();
    assert!(set.refresh_existence());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn directory_view_state_roundtrips() {
    let dir = temp_dir("viewstate");
    std::fs::write(dir.join("visible.txt"), b"x").unwrap();
    std::fs::write(dir.join(".dot"), b"x").unwrap();
    let mut panel = DirectoryPanel::open(&dir);
    panel.set_sort(SortKey::Size);
    panel.set_view(DirectoryView::Detailed);
    panel.toggle_hidden();
    let state = panel.persistence_state();
    let mut restored = DirectoryPanel::open(&dir);
    restored.apply_persistence_state(&state);
    assert_eq!(restored.view, DirectoryView::Detailed);
    assert_eq!(restored.sort, SortKey::Size);
    assert!(!restored.show_hidden);
    assert!(!restored.entries.iter().any(|e| e.name == ".dot"));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn compact_view_keeps_columns_with_one_long_name() {
    let dir = temp_dir("compact-long");
    for name in [
        "a.txt",
        "b.txt",
        "c.txt",
        "d.txt",
        "e.txt",
        "this-is-a-very-long-filename.txt",
    ] {
        std::fs::write(dir.join(name), b"x").unwrap();
    }
    let mut panel = DirectoryPanel::open(&dir);
    panel.set_view_width(40);
    assert!(
        panel.grid_cols >= 2,
        "one long name should only widen its own column, got {} columns",
        panel.grid_cols
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn directory_panel_wraps_long_paths_and_names() {
    let dir = temp_dir("wrap");
    let long_name = "a-very-long-file-name-that-needs-wrapping.txt";
    std::fs::write(dir.join(long_name), b"x").unwrap();
    let mut panel = DirectoryPanel::open(&dir);
    let width = 24u16;
    assert!(
        panel.buffer.wrapped_line_count(width) > panel.buffer.line_count(),
        "long path/name should occupy additional visual rows"
    );
    let theme = canvat::Theme::orange();
    let mut screen = canvat::Buffer::new(width, 20);
    let mut view = screen.view();
    panel.buffer.render(
        &mut view,
        canvat::Rect::new(0, 0, width, 20),
        &theme.palette,
        theme.palette.panel,
        true,
        0,
    );
    let rendered: String = (0..20)
        .map(|y| (0..width).map(|x| screen.cell(x, y).ch).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(rendered.contains("a-very-long-file"), "{rendered}");
    assert!(rendered.contains("needs-wrapping"), "{rendered}");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn untitled_editor_saves_as_and_tracks_dirty_state() {
    let dir = temp_dir("untitled");
    let target = dir.join("untitled-note.txt");
    let mut editor = EditorPanel::new_untitled();
    assert!(editor.path.is_none());
    assert_eq!(editor.file_name(), "untitled");
    assert!(!editor.is_dirty());
    assert!(editor.save().is_err());
    editor.buffer.insert_text("hello");
    assert!(editor.is_dirty());
    editor.save_as(&target).unwrap();
    assert_eq!(editor.path.as_deref(), Some(target.as_path()));
    assert_eq!(editor.file_name(), "untitled-note.txt");
    assert!(!editor.is_dirty());
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "hello");
    editor.buffer.insert_text("!");
    editor.save().unwrap();
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "hello!");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn editor_panel_roundtrips_text_and_tracks_dirty_state() {
    let dir = temp_dir("editor");
    let path = dir.join("note.txt");
    std::fs::write(&path, b"line one\nline two").unwrap();
    let mut editor = EditorPanel::open(&path).unwrap();
    assert!(!editor.is_dirty());
    assert_eq!(editor.buffer.text(), "line one\nline two");
    editor.buffer.set_cursor(0);
    editor.buffer.insert_text("// ");
    assert!(editor.is_dirty());
    editor.save().unwrap();
    assert!(!editor.is_dirty());
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "// line one\nline two"
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn repl_history_and_output_follow_tail() {
    let mut repl = ReplPanel::new();
    repl.input.set_text("(+ 1 2)");
    let code = repl.take_input().unwrap();
    assert_eq!(code, "(+ 1 2)");
    assert!(repl.history_prev());
    assert_eq!(repl.input.text(), "(+ 1 2)");
    repl.push_line("3");
    assert!(repl.output.text().contains("3"));
    assert_eq!(
        repl.output.line_count(),
        repl.output.text().split('\n').count()
    );
    // Both REPL output and input wrap long lines in narrow panels.
    repl.output.set_text("x".repeat(40));
    repl.input.set_text("y".repeat(30));
    assert!(repl.output.wrapped_line_count(10) > 1);
    assert!(repl.input.wrapped_line_count(10) > 1);
}

#[test]
fn properties_panel_reports_metadata_encoding_hash_and_multi_summary() {
    let dir = temp_dir("properties");
    let file = dir.join("note.txt");
    let bom = dir.join("bom.txt");
    let binary = dir.join("data.bin");
    let missing = dir.join("missing.txt");
    std::fs::write(&file, b"hello").unwrap();
    std::fs::write(&bom, [0xEF, 0xBB, 0xBF, b'h', b'i']).unwrap();
    std::fs::write(&binary, [0u8, 1, 2, 0xff]).unwrap();

    let single = PropertiesPanel::new(vec![file.clone()]);
    let text = single.buffer.text().to_string();
    assert!(
        text.contains(&format!("path: {}", file.display())),
        "{text}"
    );
    assert!(text.contains("type: file"), "{text}");
    assert!(text.contains("size: 5 (5 B)"), "{text}");
    assert!(text.contains("created:"), "{text}");
    assert!(text.contains("modified:"), "{text}");
    assert!(text.contains("permissions:"), "{text}");
    assert!(text.contains("encoding: utf-8"), "{text}");
    assert!(text.contains("hash: fnv1a64:"), "{text}");
    assert!(text.contains("repository:"), "{text}");

    let bom_panel = PropertiesPanel::new(vec![bom]);
    assert!(bom_panel.buffer.text().contains("encoding: utf-8 (BOM)"));
    let binary_panel = PropertiesPanel::new(vec![binary]);
    let binary_text = binary_panel.buffer.text();
    assert!(binary_text.contains("encoding: binary"), "{binary_text}");
    assert!(binary_text.contains("hash: fnv1a64:"), "{binary_text}");

    let dir_panel = PropertiesPanel::new(vec![dir.clone()]);
    let dir_text = dir_panel.buffer.text();
    assert!(dir_text.contains("type: directory"), "{dir_text}");
    assert!(
        dir_text.contains("recursive size not computed"),
        "{dir_text}"
    );
    assert!(dir_text.contains("encoding: n/a (directory)"), "{dir_text}");
    assert!(dir_text.contains("hash: n/a (directory)"), "{dir_text}");

    let missing_panel = PropertiesPanel::new(vec![missing.clone()]);
    assert!(
        missing_panel
            .buffer
            .text()
            .contains("status: missing or unreadable")
    );

    let multi = PropertiesPanel::new(vec![file.clone(), dir.clone(), missing.clone()]);
    let multi_text = multi.buffer.text();
    assert!(
        multi_text.contains("items: 3 · files: 1 · directories: 1 · symlinks: 0 · missing: 1"),
        "{multi_text}"
    );
    assert!(
        multi_text.contains("total size: 5 B (5 file byte(s), non-recursive)"),
        "{multi_text}"
    );
    assert!(
        multi_text.contains(&missing.display().to_string()),
        "{multi_text}"
    );
    assert!(
        multi_text.contains("status: missing or unreadable"),
        "{multi_text}"
    );

    let empty = PropertiesPanel::new(Vec::new());
    assert!(empty.buffer.text().contains("(no items selected)"));
    std::fs::remove_dir_all(dir).unwrap();
}

fn wait_compare_panel(panel: &mut ComparePanel) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while panel.loading {
        panel.poll_background();
        if !panel.loading {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "compare worker timed out"
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

#[test]
fn compare_panel_compares_filters_modes_restarts_and_persists() {
    let dir = temp_dir("compare-panel");
    let left = dir.join("left.txt");
    let right = dir.join("right.txt");
    std::fs::write(&left, b"alpha\nbeta\n").unwrap();
    std::fs::write(&right, b"alpha\nBETA\n").unwrap();
    let mut panel = ComparePanel::new(left.clone(), right.clone());
    assert!(panel.loading);
    wait_compare_panel(&mut panel);
    assert_eq!(panel.mode, CompareMode::Content);
    assert_eq!(panel.entries.len(), 1);
    assert_eq!(panel.entries[0].status, CompareStatus::Modified);
    let text = panel.buffer.text();
    assert!(text.contains("[Modified"), "{text}");
    assert!(text.contains("differs at byte offset"), "{text}");
    assert!(text.contains("- beta"), "{text}");
    assert!(text.contains("+ BETA"), "{text}");
    assert!(text.contains("1 difference(s)"), "{text}");

    let previous_view_row = panel.buffer.view_row();
    assert!(panel.toggle_only_differences());
    assert!(panel.buffer.text().contains("differences only"));
    assert_eq!(panel.visible_indices().len(), 1);
    assert!(!panel.toggle_only_differences());
    assert_eq!(panel.buffer.view_row(), previous_view_row);

    // Size mode treats same-size files as equal; differences-only then
    // shows the empty state.
    assert_eq!(panel.cycle_mode(), CompareMode::Size);
    wait_compare_panel(&mut panel);
    assert_eq!(panel.entries[0].status, CompareStatus::Equal);
    panel.toggle_only_differences();
    assert!(panel.visible_indices().is_empty());
    assert!(panel.buffer.text().contains("(no differences)"));

    // Time is the third mode in the cycle.
    assert_eq!(panel.cycle_mode(), CompareMode::Time);
    wait_compare_panel(&mut panel);
    assert!(
        panel.buffer.text().contains("mode: time"),
        "{}",
        panel.buffer.text()
    );

    // Cursor follows the same relative entry across a background restart.
    panel.toggle_only_differences();
    panel.restart();
    wait_compare_panel(&mut panel);
    assert_eq!(panel.cursor, 0);

    // Persistence round-trips paths, mode, and filter state.
    let state = panel.persistence_state();
    assert!(state.starts_with("time;0;"), "{state}");
    let restored = ComparePanel::from_persistence(&state).unwrap();
    assert_eq!(restored.left, left);
    assert_eq!(restored.right, right);
    assert_eq!(restored.mode, CompareMode::Time);
    assert!(!restored.only_differences);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn operation_plan_panel_bulk_selection_actions_and_persistence() {
    let dir = temp_dir("plan-panel");
    let dst = dir.join("dst");
    std::fs::create_dir_all(&dst).unwrap();
    let one = dir.join("one.txt");
    let two = dir.join("two.txt");
    let three = dir.join("three.txt");
    std::fs::write(&one, b"one").unwrap();
    std::fs::write(&two, b"two").unwrap();
    std::fs::write(&three, b"three").unwrap();
    std::fs::write(dst.join("one.txt"), b"old-one").unwrap();
    std::fs::write(dst.join("two.txt"), b"old-two").unwrap();
    let plan = FileOperationPlan::transfer(
        OperationKind::Copy,
        vec![one, two, three],
        dst,
        crate::operation_plan::ConflictPolicy::Ask,
        crate::operation_plan::ConfirmationPolicy::Never,
        "3 selected item(s)".into(),
        None,
    )
    .unwrap();
    let mut panel = OperationPlanPanel::new(plan);
    assert_eq!(panel.len(), 3);
    assert_eq!(panel.selected_count(), 0);
    let body = panel.buffer.text().to_string();
    assert!(body.contains("conflict(s): 2"), "{body}");
    assert!(body.contains("selected: 0"), "{body}");

    // Click selects; Ctrl-click toggles; bulk skip applies to selection.
    panel.click_row(0, false, false);
    assert_eq!(panel.selected_count(), 1);
    panel.click_row(2, true, false);
    assert_eq!(panel.selected_count(), 2);
    let message = panel.toggle_skip().unwrap();
    assert!(message.contains("skipped 2"), "{message}");
    assert_eq!(panel.plan.entries[0].state, PlanEntryState::Skip);
    assert_eq!(panel.plan.entries[1].state, PlanEntryState::Pending);
    assert_eq!(panel.plan.entries[2].state, PlanEntryState::Skip);
    assert!(panel.buffer.text().contains("skipped: 2"));
    let message = panel.toggle_skip().unwrap();
    assert!(message.contains("included 2"), "{message}");
    assert!(
        panel
            .plan
            .entries
            .iter()
            .all(|entry| entry.state == PlanEntryState::Pending)
    );

    // Bulk overwrite requires all selected entries to have existing targets.
    panel.click_row(0, false, false);
    panel.click_row(1, true, false);
    let message = panel.toggle_overwrite().unwrap();
    assert!(message.contains("marked 2"), "{message}");
    assert_eq!(panel.plan.entries[0].state, PlanEntryState::Overwrite);
    assert_eq!(panel.plan.entries[1].state, PlanEntryState::Overwrite);
    let message = panel.toggle_overwrite().unwrap();
    assert!(message.contains("cleared"), "{message}");
    panel.click_row(2, false, false);
    let err = panel.toggle_overwrite().unwrap_err();
    assert!(err.contains("no existing target"), "{err}");

    // Shift-click range selection and Space toggle helpers.
    panel.click_row(0, false, false);
    panel.click_row(1, true, true);
    assert_eq!(panel.selected_count(), 2);
    panel.toggle_cursor_selection();
    assert_eq!(panel.selected_count(), 1);
    panel.clear_selection();
    assert_eq!(panel.selected_count(), 0);

    // Persistence roundtrip keeps plan entries, cursor, and selection.
    panel.click_row(1, false, false);
    panel.click_row(2, true, false);
    let _ = panel.toggle_skip();
    let state = panel.persistence_state();
    let restored = OperationPlanPanel::from_persistence(&state).unwrap();
    assert_eq!(restored.plan.kind, OperationKind::Copy);
    assert_eq!(restored.plan.entries.len(), 3);
    assert_eq!(restored.cursor, 2);
    assert_eq!(restored.selected, panel.selected);
    assert_eq!(restored.plan.entries[1].state, PlanEntryState::Skip);
    assert_eq!(restored.plan.entries[2].state, PlanEntryState::Skip);
    assert!(restored.buffer.text().contains("skipped: 2"));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn tasks_panel_builds_cancel_hotspot_and_progress_decoration() {
    let mut panel = TasksPanel::new();
    assert!(panel.buffer.text().contains("no background tasks"));
    let control = TaskControl::new();
    let task = TaskRecord {
        id: 7,
        kind: crate::tasks::TaskKind::Copy,
        label: "copy big.bin -> dst.bin".into(),
        status: TaskStatus::Running,
        done: 50,
        total: 100,
        unit: TaskUnit::Bytes,
        message: None,
        control,
        undo: None,
    };
    panel.update(&[task]);
    let text = panel.buffer.text().to_string();
    assert!(text.contains("#7"), "{text}");
    assert!(text.contains("[running"), "{text}");
    assert!(text.contains("[cancel]"), "{text}");
    assert!(text.contains("[pause]"), "{text}");
    assert!(
        panel
            .buffer
            .spans()
            .iter()
            .any(|s| s.style.fg == palette().palette.info)
    );
    // Progress decoration exists on row 0.
    let mut screen = canvat::Buffer::new(100, 5);
    let mut view = screen.view();
    let theme = palette();
    panel.buffer.render(
        &mut view,
        canvat::Rect::new(0, 0, 100, 5),
        &theme.palette,
        theme.palette.panel,
        false,
        0,
    );
    let _ = Decoration::Divider { row: 0 };
    let cancel_pos = text.find("[cancel]").unwrap();
    let before = text[..cancel_pos].chars().count();
    let hot = panel.buffer.hotspot_at(before as u16, 0);
    assert_eq!(
        hot,
        Some(HotspotAction::TaskAction {
            id: 7,
            action: TaskHotspot::Cancel
        })
    );
}

#[test]
fn help_panel_filters_by_context_and_query() {
    let mut help = HelpPanel::new(
        CommandContext::Directory,
        InvocationContext::Panel {
            column: 1,
            panel: 2,
            kind: "directory".into(),
            path: None,
        },
        vec!["my-script".into()],
    );
    let text = help.buffer.text().to_string();
    assert!(text.contains("bren"), "{text}");
    assert!(text.contains("wdir"), "{text}");
    assert!(text.contains("my-script"), "{text}");
    assert!(!text.contains("pause"), "{text}");
    for ch in "bren".chars() {
        help.push_filter_char(ch);
    }
    assert_eq!(help.selected_name().as_deref(), Some("bren"));
    assert!(
        help.buffer.text().contains("Batch rename"),
        "{}",
        help.buffer.text()
    );
    help.pop_filter();
    assert!(help.selected_name().is_some());
    help.clear_filter();
    assert!(help.entries.len() >= 5);
}

#[test]
fn tasks_panel_selection_tracks_ids_across_updates() {
    let control = TaskControl::new();
    let make = |id: u64| TaskRecord {
        id,
        kind: TaskKind::Copy,
        label: format!("task {id}"),
        status: TaskStatus::Running,
        done: 0,
        total: 10,
        unit: TaskUnit::Items,
        message: None,
        control: control.clone(),
        undo: None,
    };
    let mut panel = TasksPanel::new();
    panel.update(&[make(1), make(2)]);
    assert_eq!(panel.selected_task_id(), Some(1));
    panel.move_selection(1);
    assert_eq!(panel.selected_task_id(), Some(2));
    panel.update(&[make(2), make(1)]);
    assert_eq!(panel.selected_task_id(), Some(2));
    assert_eq!(panel.selected, 0);
    panel.set_selection(1);
    assert_eq!(panel.selected_task_id(), Some(1));
}

#[test]
fn output_panel_strips_terminal_escape_sequences() {
    let panel = OutputPanel::new("out".into(), "\x1b[31;1merror\x1b[0m ok\r\nline 2\n".into());
    assert_eq!(panel.buffer.text(), "error ok\nline 2");
}

#[test]
fn search_panel_builds_clickable_result_hotspots() {
    let dir = temp_dir("searchpanel");
    let file = dir.join("find-me.txt");
    std::fs::write(&file, b"x").unwrap();
    let mut panel = SearchPanel::new(dir.clone());
    panel.start(dir.clone(), "find-me".into());
    panel.results = vec![file.clone()];
    panel.done = true;
    panel.rebuild();
    let text = panel.buffer.text().to_string();
    assert!(text.contains("find-me.txt"));
    let mut screen = canvat::Buffer::new(120, 10);
    let mut view = screen.view();
    let theme = palette();
    panel.buffer.render(
        &mut view,
        canvat::Rect::new(0, 0, 120, 10),
        &theme.palette,
        theme.palette.panel,
        false,
        0,
    );
    assert_eq!(
        panel.buffer.hotspot_at(2, 3),
        Some(HotspotAction::SearchResult(file.display().to_string()))
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn file_set_panel_dedupes_paths_remaps_and_exposes_hotspots() {
    let dir = temp_dir("fileset");
    let a = dir.join("alpha.txt");
    let b = dir.join("beta.txt");
    std::fs::write(&a, b"a").unwrap();
    std::fs::write(&b, b"b").unwrap();
    let mut panel = FileSetPanel::new();
    assert!(panel.is_empty());
    assert!(panel.buffer.text().contains("0 files"));
    assert_eq!(panel.add_paths(vec![a.clone(), a.clone()]), 1);
    assert_eq!(panel.add_paths(vec![b.clone()]), 1);
    assert_eq!(panel.len(), 2);
    let text = panel.buffer.text().to_string();
    assert!(text.contains(&a.display().to_string()), "{text}");
    assert!(text.contains(&b.display().to_string()), "{text}");
    assert!(text.contains("2 files"), "{text}");

    let mut screen = canvat::Buffer::new(120, 8);
    let mut view = screen.view();
    let theme = palette();
    panel.buffer.render(
        &mut view,
        canvat::Rect::new(0, 0, 120, 8),
        &theme.palette,
        theme.palette.panel,
        false,
        0,
    );
    assert_eq!(
        panel.buffer.hotspot_at(1, 0),
        Some(HotspotAction::FileSetEntry(0))
    );

    let renamed = dir.join("renamed.txt");
    panel.remap_paths(&[(a.clone(), renamed.clone())]);
    assert_eq!(panel.paths[0], renamed);
    panel.move_cursor(1);
    assert_eq!(panel.selected_path(), Some(&b));
    panel.clear();
    assert!(panel.is_empty());
    assert!(panel.buffer.text().contains("0 files"));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn exact_rename_plan_and_wdir_edit_validate_before_touching_disk() {
    let dir = temp_dir("wdir-plan");
    let a = dir.join("a_one.txt");
    let b = dir.join("b_two.txt");
    let c = dir.join("c_existing.txt");
    std::fs::write(&a, b"a").unwrap();
    std::fs::write(&b, b"b").unwrap();
    std::fs::write(&c, b"c").unwrap();

    // Swapping two names is allowed because both sources are moved.
    let swap = build_exact_rename_plan(
        &[a.clone(), b.clone()],
        &["b_two.txt".into(), "a_one.txt".into()],
    )
    .unwrap();
    assert_eq!(
        swap,
        vec![
            (a.clone(), dir.join("b_two.txt")),
            (b.clone(), dir.join("a_one.txt"))
        ]
    );
    // Renaming onto an unrelated existing file is rejected.
    assert!(
        build_exact_rename_plan(
            &[a.clone(), b.clone()],
            &["a_one.txt".into(), "c_existing.txt".into()]
        )
        .is_err()
    );
    // Duplicate targets, path separators, invalid names, and count changes fail.
    assert!(
        build_exact_rename_plan(
            &[a.clone(), b.clone()],
            &["same.txt".into(), "same.txt".into()]
        )
        .is_err()
    );
    assert!(build_exact_rename_plan(std::slice::from_ref(&a), &["sub/a.txt".into()]).is_err());
    assert!(build_exact_rename_plan(std::slice::from_ref(&a), &["..".into()]).is_err());
    assert!(build_exact_rename_plan(std::slice::from_ref(&a), &[]).is_err());

    let mut panel = DirectoryPanel::open(dir.clone());
    panel.begin_wdir_edit().unwrap();
    assert!(panel.is_editing());
    assert_eq!(
        panel.edit.as_ref().unwrap().originals,
        vec![a.clone(), b.clone(), c.clone()]
    );
    // Edit the buffer only: disk files stay untouched until commit.
    panel
        .edit
        .as_mut()
        .unwrap()
        .buffer
        .set_text("a_renamed.txt\nb_two.txt\nc_existing.txt");
    assert!(a.exists());
    let plan = panel.wdir_rename_plan().unwrap();
    assert_eq!(plan, vec![(a.clone(), dir.join("a_renamed.txt"))]);
    panel
        .edit
        .as_mut()
        .unwrap()
        .buffer
        .set_text("b_two.txt\nb_two.txt\nc_existing.txt");
    assert!(panel.wdir_rename_plan().is_err());
    panel.cancel_wdir_edit();
    assert!(!panel.is_editing());
    assert!(a.exists() && b.exists() && c.exists());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn directory_panel_detects_external_changes_for_auto_refresh() {
    let dir = temp_dir("watch");
    std::fs::write(dir.join("first.txt"), b"1").unwrap();
    let mut panel = DirectoryPanel::open(&dir);
    assert!(!panel.refresh_if_changed());
    std::thread::sleep(std::time::Duration::from_millis(30));
    std::fs::write(dir.join("second.txt"), b"2").unwrap();
    assert!(panel.refresh_if_changed());
    assert!(!panel.refresh_if_changed());
    assert!(panel.entries.iter().any(|entry| entry.name == "second.txt"));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn batch_rename_handles_placeholders_conflicts_and_swaps() {
    let dir = temp_dir("batch");
    let a = dir.join("alpha.txt");
    let b = dir.join("beta.txt");
    std::fs::write(&a, b"a").unwrap();
    std::fs::write(&b, b"b").unwrap();
    let pairs = build_batch_rename_pairs(&[a.clone(), b.clone()], "{name}_{n}{ext}").unwrap();
    assert_eq!(pairs[0].1, dir.join("alpha_1.txt"));
    assert_eq!(pairs[1].1, dir.join("beta_2.txt"));
    // Conflict with an existing unrelated target.
    std::fs::write(dir.join("alpha_1.txt"), b"existing").unwrap();
    assert!(build_batch_rename_pairs(&[a.clone(), b.clone()], "{name}_{n}{ext}").is_err());
    std::fs::remove_file(dir.join("alpha_1.txt")).unwrap();
    // Swap two names safely.
    let pairs = build_batch_rename_pairs(&[a.clone(), b.clone()], "{n}.txt").unwrap();
    assert_eq!(pairs[0].1, dir.join("1.txt"));
    apply_batch_rename(&pairs).unwrap();
    assert!(dir.join("1.txt").exists());
    assert!(dir.join("2.txt").exists());
    // Chain rename: chain.txt -> chain.txt.bak while
    // chain.txt.bak -> chain.txt.bak.bak (target is another source).
    let c1 = dir.join("chain.txt");
    let c2 = dir.join("chain.txt.bak");
    std::fs::write(&c1, b"one").unwrap();
    std::fs::write(&c2, b"two").unwrap();
    let chained = build_batch_rename_pairs(&[c1, c2], "{old}.bak").unwrap();
    assert_eq!(chained[0].1, dir.join("chain.txt.bak"));
    apply_batch_rename(&chained).unwrap();
    assert_eq!(std::fs::read(dir.join("chain.txt.bak")).unwrap(), b"one");
    assert_eq!(
        std::fs::read(dir.join("chain.txt.bak.bak")).unwrap(),
        b"two"
    );
    // A pattern that keeps files unchanged and collides fails.
    assert!(
        build_batch_rename_pairs(
            &[dir.join("chain.txt.bak"), dir.join("chain.txt.bak.bak")],
            "{old}"
        )
        .is_err()
    );
    // Placeholder validation.
    assert!(build_batch_rename_pairs(&[a], "bad/name").is_err());
    std::fs::remove_dir_all(dir).unwrap();
}
