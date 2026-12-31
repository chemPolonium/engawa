use super::*;

/// Shortcuts for common locations: favorites, filesystem roots/drives and
/// recently visited directories. Entries are clickable directory-path
/// hotspots that the app can turn into a normal directory panel.
pub struct PlacesPanel {
    pub buffer: LogicalBuffer,
    pub entries: Vec<PathBuf>,
    favorites: Vec<PathBuf>,
    recent: Vec<PathBuf>,
    hovered: Option<PathBuf>,
}

pub fn system_roots() -> Vec<PathBuf> {
    #[cfg(windows)]
    {
        let mut roots = Vec::new();
        for letter in b'A'..=b'Z' {
            let root = PathBuf::from(format!("{}:\\", letter as char));
            if root.exists() {
                roots.push(root);
            }
        }
        roots
    }
    #[cfg(not(windows))]
    {
        let mut roots = vec![PathBuf::from("/")];
        if let Some(home) = std::env::var_os("HOME").map(PathBuf::from)
            && home.is_dir()
            && home != Path::new("/")
        {
            roots.push(home);
        }
        roots
    }
}

#[allow(clippy::too_many_arguments)]
fn append_place_section(
    text: &mut String,
    spans: &mut Vec<BufferSpan>,
    hotspots: &mut Vec<BufferHotspot>,
    entries: &mut Vec<PathBuf>,
    p: &ThemePalette,
    title: &str,
    items: &[PathBuf],
    empty_message: &str,
    hovered: Option<&Path>,
) {
    let start = text.chars().count();
    text.push_str(title);
    let end = text.chars().count();
    spans.push(BufferSpan::new(
        start,
        end,
        Style::new().fg(p.accent).bold(),
    ));
    text.push('\n');
    if items.is_empty() {
        text.push_str("  ");
        text.push_str(empty_message);
        text.push('\n');
        return;
    }
    for item in items {
        text.push_str("  ");
        let line_start = text.chars().count();
        let display = item.display().to_string();
        text.push_str(&display);
        let line_end = text.chars().count();
        text.push('\n');
        let style = if hovered == Some(item.as_path()) {
            Style::new().fg(p.strong).bg(p.accent_bg).bold()
        } else {
            Style::new().fg(p.text).underline()
        };
        spans.push(BufferSpan::new(line_start, line_end, style));
        hotspots.push(BufferHotspot::new(
            line_start,
            line_end,
            HotspotAction::DirectoryPath(item.clone()),
        ));
        entries.push(item.clone());
    }
}

impl PlacesPanel {
    pub fn new(favorites: &[PathBuf], recent: &[PathBuf]) -> Self {
        let mut buffer = LogicalBuffer::readonly();
        buffer.set_wrap(true);
        buffer.set_show_scrollbar(true);
        let mut panel = Self {
            buffer,
            entries: Vec::new(),
            favorites: favorites.to_vec(),
            recent: recent.to_vec(),
            hovered: None,
        };
        panel.rebuild(favorites, recent);
        panel
    }

    pub fn set_hovered_path(&mut self, path: Option<PathBuf>) {
        if self.hovered != path {
            self.hovered = path;
            let favorites = self.favorites.clone();
            let recent = self.recent.clone();
            self.rebuild(&favorites, &recent);
        }
    }

    pub fn rebuild(&mut self, favorites: &[PathBuf], recent: &[PathBuf]) {
        self.favorites = favorites.to_vec();
        self.recent = recent.to_vec();
        let theme = palette();
        let p = theme.palette;
        let mut text = String::new();
        let mut spans = Vec::new();
        let mut hotspots = Vec::new();
        let mut entries = Vec::new();
        let hovered = self.hovered.as_deref();
        append_place_section(
            &mut text,
            &mut spans,
            &mut hotspots,
            &mut entries,
            &p,
            "Favorites",
            favorites,
            "(no favorites — run `fav` in a directory panel)",
            hovered,
        );
        let drives = system_roots();
        append_place_section(
            &mut text,
            &mut spans,
            &mut hotspots,
            &mut entries,
            &p,
            "Drives",
            &drives,
            "(no drives found)",
            hovered,
        );
        append_place_section(
            &mut text,
            &mut spans,
            &mut hotspots,
            &mut entries,
            &p,
            "Recent",
            recent,
            "(no recent directories yet)",
            hovered,
        );
        let view_row = self.buffer.view_row();
        self.buffer.set_text(&text);
        self.buffer.set_spans(spans);
        self.buffer.set_hotspots(hotspots);
        self.buffer.set_view_row(view_row);
        self.entries = entries;
    }
}
