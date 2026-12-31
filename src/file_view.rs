//! Lightweight contract shared by panels that present a browsable collection
//! of file paths (Directory, Search, and File Set).
//!
//! The trait deliberately stays small: panel-specific behavior (directory
//! history, search tasks, File Set algebra, rendering) remains in each panel.
//! Shared code that only needs paths, cursor, selection, filtering, refresh,
//! and activation can work through [`FileView`] instead of matching on every
//! panel variant.

use std::path::PathBuf;

use crate::panels::{DirectoryPanel, FileSetPanel, SearchPanel};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileViewKind {
    Directory,
    Search,
    FileSet,
}

impl FileViewKind {
    pub fn label(self) -> &'static str {
        match self {
            FileViewKind::Directory => "Directory",
            FileViewKind::Search => "Search",
            FileViewKind::FileSet => "File Set",
        }
    }
}

/// Unified selection view for a file panel.
///
/// `explicit` is true when the panel has a multi/selection state rather than
/// only the cursor item. `paths` contains the actionable paths for the current
/// view (visible paths only), while `hidden_selected` lists explicitly selected
/// paths hidden by the current Search filter.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FileViewSelection {
    pub explicit: bool,
    pub paths: Vec<PathBuf>,
    pub hidden_selected: Vec<PathBuf>,
}

/// What activating (Enter / click) the current cursor item should open.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileViewOpenTarget {
    pub path: PathBuf,
    pub line: Option<u64>,
    pub column: Option<u64>,
    pub match_len: Option<usize>,
}

impl FileViewOpenTarget {
    pub fn path(path: PathBuf) -> Self {
        Self {
            path,
            line: None,
            column: None,
            match_len: None,
        }
    }

    pub fn location(&self) -> Option<(u64, u64, Option<usize>)> {
        Some((self.line?, self.column?, self.match_len))
    }
}

pub trait FileView {
    fn kind(&self) -> FileViewKind;

    /// All paths represented by this view after its own hidden/filter rules.
    fn visible_paths(&self) -> Vec<PathBuf>;

    fn cursor_path(&self) -> Option<PathBuf>;

    fn selection(&self) -> FileViewSelection;

    /// Number of explicitly selected entries (footer/status display).
    fn selected_count(&self) -> usize;

    /// Current substring filter, or `None` when this panel kind has no filter.
    fn filter_text(&self) -> Option<&str>;

    /// Apply a substring filter, or report that this view does not support one.
    fn set_filter_text(&mut self, filter: &str) -> Result<(), String>;

    /// Refresh filesystem-derived state (directory reload, File Set existence,
    /// Search presentation) without changing panel-specific configuration.
    fn refresh(&mut self);

    fn move_cursor(&mut self, delta: i32);

    fn select_all(&mut self) -> usize;

    fn invert_selection(&mut self) -> usize;

    fn select_matching(&mut self, pattern: &str, regex: bool) -> Result<usize, String>;

    fn clear_selection(&mut self);

    /// Target to open when the cursor row is activated.
    fn open_target(&self) -> Option<FileViewOpenTarget>;
}

impl FileView for DirectoryPanel {
    fn kind(&self) -> FileViewKind {
        FileViewKind::Directory
    }

    fn visible_paths(&self) -> Vec<PathBuf> {
        self.entries
            .iter()
            .map(|entry| entry.path.clone())
            .collect()
    }

    fn cursor_path(&self) -> Option<PathBuf> {
        DirectoryPanel::cursor_path(self)
    }

    fn selection(&self) -> FileViewSelection {
        let explicit = !self.selected.is_empty();
        let paths = if explicit {
            self.selected_paths()
        } else {
            self.cursor_path().into_iter().collect()
        };
        FileViewSelection {
            explicit,
            paths,
            hidden_selected: Vec::new(),
        }
    }

    fn selected_count(&self) -> usize {
        self.selected.len()
    }

    fn filter_text(&self) -> Option<&str> {
        Some(self.filter.as_str())
    }

    fn set_filter_text(&mut self, filter: &str) -> Result<(), String> {
        self.set_filter(filter.to_string());
        Ok(())
    }

    fn refresh(&mut self) {
        DirectoryPanel::refresh(self);
    }

    fn move_cursor(&mut self, delta: i32) {
        DirectoryPanel::move_cursor(self, delta, false);
    }

    fn select_all(&mut self) -> usize {
        DirectoryPanel::select_all(self)
    }

    fn invert_selection(&mut self) -> usize {
        DirectoryPanel::invert_selection(self)
    }

    fn select_matching(&mut self, pattern: &str, regex: bool) -> Result<usize, String> {
        DirectoryPanel::select_matching(self, pattern, regex)
    }

    fn clear_selection(&mut self) {
        DirectoryPanel::clear_selection(self);
    }

    fn open_target(&self) -> Option<FileViewOpenTarget> {
        self.cursor_entry()
            .map(|entry| FileViewOpenTarget::path(entry.path.clone()))
    }
}

impl FileView for SearchPanel {
    fn kind(&self) -> FileViewKind {
        FileViewKind::Search
    }

    fn visible_paths(&self) -> Vec<PathBuf> {
        self.visible_result_paths()
    }

    fn cursor_path(&self) -> Option<PathBuf> {
        SearchPanel::cursor_path(self)
    }

    fn selection(&self) -> FileViewSelection {
        let explicit = !self.selected.is_empty();
        let hidden_selected = if explicit {
            self.hidden_selected_paths()
        } else {
            Vec::new()
        };
        let paths = if explicit {
            self.visible_selected_paths()
        } else {
            self.cursor_path().into_iter().collect()
        };
        FileViewSelection {
            explicit,
            paths,
            hidden_selected,
        }
    }

    fn selected_count(&self) -> usize {
        self.selected.len()
    }

    fn filter_text(&self) -> Option<&str> {
        Some(self.result_filter.as_str())
    }

    fn set_filter_text(&mut self, filter: &str) -> Result<(), String> {
        self.result_filter = filter.to_string();
        self.rebuild();
        Ok(())
    }

    fn refresh(&mut self) {
        self.rebuild();
    }

    fn move_cursor(&mut self, delta: i32) {
        SearchPanel::move_cursor(self, delta);
    }

    fn select_all(&mut self) -> usize {
        SearchPanel::select_all(self)
    }

    fn invert_selection(&mut self) -> usize {
        SearchPanel::invert_selection(self)
    }

    fn select_matching(&mut self, pattern: &str, regex: bool) -> Result<usize, String> {
        SearchPanel::select_matching(self, pattern, regex)
    }

    fn clear_selection(&mut self) {
        SearchPanel::clear_selection(self);
    }

    fn open_target(&self) -> Option<FileViewOpenTarget> {
        if let Some(hit) = self.cursor_match() {
            return Some(FileViewOpenTarget {
                path: hit.path.clone(),
                line: hit.line,
                column: hit.column,
                match_len: hit.match_len,
            });
        }
        self.cursor_path().map(FileViewOpenTarget::path)
    }
}

impl FileView for FileSetPanel {
    fn kind(&self) -> FileViewKind {
        FileViewKind::FileSet
    }

    fn visible_paths(&self) -> Vec<PathBuf> {
        self.paths.clone()
    }

    fn cursor_path(&self) -> Option<PathBuf> {
        self.selected_path().cloned()
    }

    fn selection(&self) -> FileViewSelection {
        let explicit = !self.selected.is_empty();
        let paths = if explicit {
            self.selected_paths()
        } else {
            self.selected_path().cloned().into_iter().collect()
        };
        FileViewSelection {
            explicit,
            paths,
            hidden_selected: Vec::new(),
        }
    }

    fn selected_count(&self) -> usize {
        self.selected.len()
    }

    fn filter_text(&self) -> Option<&str> {
        None
    }

    fn set_filter_text(&mut self, _filter: &str) -> Result<(), String> {
        Err("filter is not available in a File Set panel".into())
    }

    fn refresh(&mut self) {
        self.refresh_existence();
    }

    fn move_cursor(&mut self, delta: i32) {
        FileSetPanel::move_cursor(self, delta);
    }

    fn select_all(&mut self) -> usize {
        FileSetPanel::select_all(self)
    }

    fn invert_selection(&mut self) -> usize {
        FileSetPanel::invert_selection(self)
    }

    fn select_matching(&mut self, pattern: &str, regex: bool) -> Result<usize, String> {
        FileSetPanel::select_matching(self, pattern, regex)
    }

    fn clear_selection(&mut self) {
        FileSetPanel::clear_selection(self);
    }

    fn open_target(&self) -> Option<FileViewOpenTarget> {
        self.selected_path().cloned().map(FileViewOpenTarget::path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fs_ops::{SearchHit, SearchOptions};
    use crate::panels::{SearchMode, SearchView};

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "engawa-file-view-test-{name}-{}-{}",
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
    fn directory_search_and_fileset_share_the_file_view_contract() {
        let dir = temp_dir("contract");
        let alpha = dir.join("alpha.txt");
        let beta = dir.join("beta.txt");
        std::fs::write(&alpha, b"alpha needle").unwrap();
        std::fs::write(&beta, b"beta needle").unwrap();

        let mut directory = DirectoryPanel::open(&dir);
        assert_eq!(directory.kind(), FileViewKind::Directory);
        assert_eq!(directory.cursor_path(), Some(alpha.clone()));
        assert_eq!(directory.visible_paths().len(), 2);
        assert_eq!(directory.filter_text(), Some(""));
        directory.set_filter_text("beta").unwrap();
        assert_eq!(directory.visible_paths(), vec![beta.clone()]);
        let selection = directory.selection();
        assert!(!selection.explicit);
        assert_eq!(selection.paths, vec![beta.clone()]);
        assert_eq!(directory.select_all(), 1);
        assert_eq!(directory.selected_count(), 1);
        directory.clear_selection();
        directory.set_filter_text("").unwrap();

        let mut file_set = FileSetPanel::from_paths([alpha.clone(), beta.clone()]);
        assert_eq!(file_set.kind(), FileViewKind::FileSet);
        assert_eq!(file_set.visible_paths(), vec![alpha.clone(), beta.clone()]);
        assert_eq!(file_set.open_target().unwrap().path, alpha);
        assert!(!file_set.selection().explicit);
        assert_eq!(file_set.select_matching("*.txt", false).unwrap(), 2);
        assert!(file_set.selection().explicit);
        assert_eq!(file_set.selected_count(), 2);
        assert!(file_set.set_filter_text("x").is_err());
        assert_eq!(file_set.filter_text(), None);
        file_set.clear_selection();

        let mut search = SearchPanel::new(dir.clone());
        search.start(dir.clone(), "needle".into());
        search.done = true;
        search.hits = vec![
            SearchHit::content(alpha.clone(), 1, 7, "alpha needle".into(), Some(6)),
            SearchHit::content(beta.clone(), 1, 6, "beta needle".into(), Some(6)),
        ];
        search.results = vec![alpha.clone(), beta.clone()];
        search.view = SearchView::Matches;
        search.rebuild();
        assert_eq!(search.kind(), FileViewKind::Search);
        assert_eq!(search.visible_paths(), vec![alpha.clone(), beta.clone()]);
        let target = search.open_target().unwrap();
        assert_eq!(target.path, alpha);
        assert_eq!(target.line, Some(1));
        assert_eq!(target.column, Some(7));
        assert_eq!(target.match_len, Some(6));
        assert_eq!(target.location(), Some((1, 7, Some(6))));

        search.result_filter = "beta".into();
        search.rebuild();
        let visible_selection = search.selection();
        assert!(!visible_selection.explicit);
        assert_eq!(visible_selection.paths, vec![beta.clone()]);
        search.set_filter_text("alpha").unwrap();
        assert_eq!(search.visible_paths(), vec![alpha.clone()]);
        search.select_all();
        search.set_filter_text("beta").unwrap();
        let hidden = search.selection();
        assert!(hidden.explicit);
        assert!(hidden.paths.is_empty());
        assert_eq!(hidden.hidden_selected, vec![alpha]);
        assert_eq!(search.selected_count(), 1);
        search.clear_selection();

        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn file_view_refresh_and_selection_methods_delegate() {
        let dir = temp_dir("refresh");
        let path = dir.join("note.txt");
        std::fs::write(&path, b"hello").unwrap();
        let mut file_set = FileSetPanel::from_paths([path.clone()]);
        std::fs::remove_file(&path).unwrap();
        file_set.refresh();
        assert!(file_set.buffer.text().contains("note.txt"));
        // File set paths remain even while missing; refresh only updates display.
        assert_eq!(file_set.visible_paths(), vec![path.clone()]);

        let mut search = SearchPanel::new(dir.clone());
        search.pattern = "x".into();
        search.mode = SearchMode::Name;
        search.options = SearchOptions::name_default();
        search.done = true;
        search.refresh();
        assert!(search.buffer.text().contains("pattern: x"));

        std::fs::remove_dir_all(dir).unwrap();
    }
}
