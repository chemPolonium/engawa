use super::*;

pub(super) fn fit_line(text: &str, width: usize) -> String {
    if width == 0 {
        return String::new();
    }
    if text.chars().count() <= width {
        return text.to_string();
    }
    if width == 1 {
        return "…".into();
    }
    let mut fitted: String = text.chars().take(width - 1).collect();
    fitted.push('…');
    fitted
}

pub(super) fn modal_geometry(width: u16, height: u16) -> (Rect, Rect) {
    let w = width.saturating_sub(8).clamp(24.min(width), 78).min(width);
    let h = 9u16.min(height);
    let x = width.saturating_sub(w) / 2;
    let y = height.saturating_sub(h) / 2;
    let rect = Rect::new(x, y, w, h);
    (rect, rect)
}

pub(super) fn modal_confirm_rects(width: u16, height: u16) -> (Rect, Rect, Rect) {
    let (base, _) = modal_geometry(width, height);
    let mrect = Rect::new(
        base.x,
        base.y,
        base.w,
        9u16.min(height.saturating_sub(base.y)).max(1),
    );
    let (yes, _, no) = confirm_button_rects(mrect, false);
    (mrect, yes, no)
}

pub(super) fn confirm_button_rects(mrect: Rect, allow_skip: bool) -> (Rect, Option<Rect>, Rect) {
    let y = mrect
        .y
        .saturating_add(6)
        .min(mrect.bottom().saturating_sub(1));
    let x = mrect.x.saturating_add(3);
    let available = mrect.w.saturating_sub(6);
    let yes_w = if allow_skip { 11 } else { 7 }.min(available);
    let yes = Rect::new(x, y, yes_w, 1);
    if allow_skip {
        let skip_x = yes.right().saturating_add(2);
        let skip_w = 6.min(available.saturating_sub(yes_w.saturating_add(2)));
        let skip = Rect::new(skip_x, y, skip_w, 1);
        let no_x = skip.right().saturating_add(2);
        let no_w = 8.min(
            available.saturating_sub(
                yes_w
                    .saturating_add(2)
                    .saturating_add(skip_w)
                    .saturating_add(2),
            ),
        );
        let no = Rect::new(no_x, y, no_w, 1);
        (yes, Some(skip), no)
    } else {
        let no_x = yes.right().saturating_add(2);
        let no_w = 10.min(available.saturating_sub(yes_w.saturating_add(2)));
        let no = Rect::new(no_x, y, no_w, 1);
        (yes, None, no)
    }
}

pub(super) fn is_scheme_symbol_char(ch: char) -> bool {
    ch.is_alphanumeric() || "!$%&*+-./:<=>?@^_~".contains(ch)
}

pub(super) fn repl_input_height(input: &LogicalBuffer, content: Rect) -> u16 {
    if content.h == 0 {
        return 0;
    }
    let needed = input.wrapped_line_count(content.w).max(1) as u16;
    // Keep at least one output row when the panel has room for it.
    let max_h = if content.h > 1 {
        content.h.saturating_sub(1).max(1)
    } else {
        content.h
    };
    needed.min(max_h).min(content.h)
}

pub(super) fn repl_completion_layout(
    content: Rect,
    item_count: usize,
    selected: usize,
) -> Option<(Rect, usize, usize)> {
    if item_count == 0 || content.h < 4 || content.w < 8 {
        return None;
    }
    let max_rows = usize::from(content.h.saturating_sub(3)).min(8);
    if max_rows == 0 {
        return None;
    }
    let rows = item_count.min(max_rows);
    let height = rows as u16 + 2;
    let width = content.w.saturating_sub(2).min(52);
    if width < 4 {
        return None;
    }
    let input_y = content.bottom().saturating_sub(1);
    let y = input_y.saturating_sub(height);
    let rect = Rect::new(content.x.saturating_add(2), y, width, height);
    let max_start = item_count.saturating_sub(rows);
    let start = selected.saturating_sub(rows / 2).min(max_start);
    Some((rect, rows, start))
}

pub(super) fn command_completion_layout(
    bar: Rect,
    width: u16,
    height: u16,
    item_count: usize,
    selected: usize,
) -> Option<(Rect, usize, usize)> {
    if item_count == 0 || bar.is_empty() || width < 8 || height < 4 {
        return None;
    }
    let rows = item_count.min(8);
    let popup_h = rows as u16 + 2;
    let max_w = width.saturating_sub(2).max(8);
    let desired = bar.w.saturating_sub(2).clamp(12, 52);
    let popup_w = desired.min(max_w).max(8);
    let max_x = width.saturating_sub(popup_w);
    let x = bar.x.saturating_add(1).min(max_x);
    let below = bar.bottom();
    let y = if below.saturating_add(popup_h) <= height {
        below
    } else if bar.y >= popup_h {
        bar.y - popup_h
    } else {
        height.saturating_sub(popup_h)
    };
    let max_start = item_count.saturating_sub(rows);
    let start = selected.saturating_sub(rows / 2).min(max_start);
    Some((Rect::new(x, y, popup_w, popup_h), rows, start))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn draw_completion_items(
    view: &mut View<'_>,
    rect: Rect,
    rows: usize,
    start: usize,
    items: &[String],
    selected_item: usize,
    prefix: &str,
    p: &canvat::ThemePalette,
) {
    let mut pop = view.region(rect);
    let area = Rect::new(0, 0, rect.w, rect.h);
    pop.fill_style(area, Style::new().fg(p.text).bg(p.popup));
    pop.outline(area, Line::thin(p.border));
    for row in 0..rows {
        let index = start + row;
        let Some(item) = items.get(index) else {
            break;
        };
        let selected = index == selected_item;
        let row_area = Rect::new(1, (row + 1) as u16, rect.w.saturating_sub(2), 1);
        let mut row_view = pop.region(row_area);
        if selected {
            row_view.fill_style(
                Rect::new(0, 0, row_area.w, 1),
                Style::new().fg(p.background).bg(p.primary),
            );
            row_view.print(
                1,
                0,
                item,
                Style::new().fg(p.background).bg(p.primary).bold(),
            );
        } else {
            let matched = fuzzy_match_indices(item, prefix)
                .map(|(_, indices)| indices)
                .unwrap_or_default();
            let mut used = 0u16;
            for (index, ch) in item.chars().enumerate() {
                let style = if matched.contains(&index) {
                    Style::new().fg(p.accent).bg(p.popup).bold()
                } else {
                    Style::new().fg(p.text).bg(p.popup)
                };
                let mut buf = [0u8; 4];
                let text = ch.encode_utf8(&mut buf);
                used =
                    used.saturating_add(row_view.print(1u16.saturating_add(used), 0, text, style));
            }
        }
    }
}

pub(super) fn draw_command_completion_popup(
    view: &mut View<'_>,
    bar: Rect,
    width: u16,
    height: u16,
    comp: &CommandCompletion,
    p: &canvat::ThemePalette,
) {
    let Some((rect, rows, start)) =
        command_completion_layout(bar, width, height, comp.items.len(), comp.selected)
    else {
        return;
    };
    draw_completion_items(
        view,
        rect,
        rows,
        start,
        &comp.items,
        comp.selected,
        &comp.prefix,
        p,
    );
}

pub(super) fn draw_repl_completion_popup(
    view: &mut View<'_>,
    content: Rect,
    comp: &ReplCompletion,
    p: &canvat::ThemePalette,
) {
    let Some((rect, rows, start)) =
        repl_completion_layout(content, comp.items.len(), comp.selected)
    else {
        return;
    };
    draw_completion_items(
        view,
        rect,
        rows,
        start,
        &comp.items,
        comp.selected,
        &comp.prefix,
        p,
    );
}

pub(super) fn is_interactive_shell_command(line: &str) -> bool {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return false;
    }
    let first = if let Some(rest) = trimmed.strip_prefix('"') {
        rest.split('"').next().unwrap_or(rest)
    } else {
        trimmed.split_whitespace().next().unwrap_or(trimmed)
    };
    let stem = Path::new(first)
        .file_stem()
        .and_then(|name| name.to_str())
        .unwrap_or(first)
        .to_ascii_lowercase();
    if !matches!(
        stem.as_str(),
        "pwsh" | "powershell" | "cmd" | "bash" | "sh" | "zsh" | "fish" | "wsl"
    ) {
        return false;
    }
    let lower = format!(" {} ", trimmed.to_ascii_lowercase());
    let non_interactive = [
        " -command ",
        " -c ",
        " -file ",
        " /c ",
        " /k ",
        " -encodedcommand ",
    ];
    !non_interactive.iter().any(|flag| lower.contains(flag))
}

pub(super) fn expand_path_with(input: &str, lookup: &impl Fn(&str) -> Option<String>) -> String {
    let chars: Vec<char> = input.chars().collect();
    let mut out = String::with_capacity(input.len());
    let mut index = 0usize;
    while index < chars.len() {
        let ch = chars[index];
        if ch == '%' {
            if let Some(end) = (index + 1..chars.len()).find(|&i| chars[i] == '%')
                && end > index + 1
            {
                let name: String = chars[index + 1..end].iter().collect();
                if let Some(value) = lookup(&name) {
                    out.push_str(&value);
                    index = end + 1;
                    continue;
                }
            }
            out.push(ch);
            index += 1;
        } else if ch == '$' {
            if index + 1 < chars.len() && chars[index + 1] == '{' {
                if let Some(close) = (index + 2..chars.len()).find(|&i| chars[i] == '}') {
                    let name: String = chars[index + 2..close].iter().collect();
                    if let Some(value) = lookup(&name) {
                        out.push_str(&value);
                        index = close + 1;
                        continue;
                    }
                }
            } else {
                let mut end = index + 1;
                while end < chars.len() && (chars[end].is_ascii_alphanumeric() || chars[end] == '_')
                {
                    end += 1;
                }
                if end > index + 1 {
                    let name: String = chars[index + 1..end].iter().collect();
                    if let Some(value) = lookup(&name) {
                        out.push_str(&value);
                        index = end;
                        continue;
                    }
                }
            }
            out.push(ch);
            index += 1;
        } else {
            out.push(ch);
            index += 1;
        }
    }
    let home = || lookup("HOME").or_else(|| lookup("USERPROFILE"));
    if out == "~" {
        if let Some(home) = home() {
            return home;
        }
    } else if let Some(rest) = out.strip_prefix("~/").or_else(|| out.strip_prefix("~\\"))
        && let Some(mut home) = home()
    {
        if !home.ends_with('/') && !home.ends_with('\\') {
            home.push(std::path::MAIN_SEPARATOR);
        }
        home.push_str(rest);
        return home;
    }
    out
}

pub(super) fn expand_path(input: &str) -> String {
    expand_path_with(input, &|name| std::env::var(name).ok())
}

pub(super) fn resolve_path(input: &str, base: Option<&Path>) -> PathBuf {
    let cleaned = input.trim().trim_matches('"');
    let path = PathBuf::from(expand_path(cleaned));
    if path.is_absolute() {
        path
    } else if let Some(base) = base {
        base.join(path)
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(path)
    }
}

pub(super) fn path_is_absolute_like(path: &str) -> bool {
    if Path::new(path).is_absolute() {
        return true;
    }
    let bytes = path.as_bytes();
    cfg!(windows) && bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

pub(super) fn complete_path_candidates(input: &str, base: &Path) -> Vec<String> {
    let expanded = expand_path(input.trim());
    let trailing_sep = expanded.ends_with('/') || expanded.ends_with('\\');
    let sep_index = expanded.rfind(['/', '\\']);
    let (display_parent, leaf) = if trailing_sep {
        (expanded.clone(), String::new())
    } else if let Some(index) = sep_index {
        (
            expanded[..=index].to_string(),
            expanded[index + 1..].to_string(),
        )
    } else {
        (String::new(), expanded.clone())
    };
    let lookup_dir = if path_is_absolute_like(&expanded) {
        if trailing_sep {
            PathBuf::from(&expanded)
        } else if let Some(index) = sep_index {
            PathBuf::from(&expanded[..=index])
        } else {
            PathBuf::from(&expanded)
        }
    } else if display_parent.is_empty() {
        base.to_path_buf()
    } else {
        base.join(&display_parent)
    };
    let Ok(entries) = std::fs::read_dir(&lookup_dir) else {
        return Vec::new();
    };
    let needle = leaf.to_lowercase();
    let sep = if display_parent.contains('/') && !display_parent.contains('\\') {
        '/'
    } else {
        std::path::MAIN_SEPARATOR
    };
    let mut candidates = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if !name.to_lowercase().starts_with(&needle) {
            continue;
        }
        let mut candidate = format!("{display_parent}{name}");
        let is_dir = entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false);
        if is_dir {
            candidate.push(sep);
        }
        candidates.push(candidate);
    }
    candidates.sort_by(|a, b| natural_path_cmp(a, b));
    candidates
}

pub(super) fn natural_path_cmp(left: &str, right: &str) -> Ordering {
    let mut left_chars = left.chars().peekable();
    let mut right_chars = right.chars().peekable();
    loop {
        match (left_chars.peek().copied(), right_chars.peek().copied()) {
            (Some(a), Some(b)) if a.is_ascii_digit() && b.is_ascii_digit() => {
                let mut a_digits = String::new();
                while let Some(&ch) = left_chars.peek() {
                    if !ch.is_ascii_digit() {
                        break;
                    }
                    a_digits.push(ch);
                    left_chars.next();
                }
                let mut b_digits = String::new();
                while let Some(&ch) = right_chars.peek() {
                    if !ch.is_ascii_digit() {
                        break;
                    }
                    b_digits.push(ch);
                    right_chars.next();
                }
                let a_trim = a_digits.trim_start_matches('0');
                let b_trim = b_digits.trim_start_matches('0');
                let ordering = a_trim
                    .len()
                    .cmp(&b_trim.len())
                    .then_with(|| a_trim.cmp(b_trim));
                if ordering != Ordering::Equal {
                    return ordering;
                }
            }
            (Some(a), Some(b)) => {
                let af = a.to_lowercase().next().unwrap_or(a);
                let bf = b.to_lowercase().next().unwrap_or(b);
                let ordering = af.cmp(&bf);
                if ordering != Ordering::Equal {
                    return ordering;
                }
                left_chars.next();
                right_chars.next();
            }
            (Some(_), None) => return Ordering::Greater,
            (None, Some(_)) => return Ordering::Less,
            (None, None) => return Ordering::Equal,
        }
    }
}

pub(super) fn longest_common_prefix(candidates: &[String]) -> String {
    let Some(first) = candidates.first() else {
        return String::new();
    };
    let mut prefix: Vec<char> = first.chars().collect();
    for candidate in &candidates[1..] {
        let chars: Vec<char> = candidate.chars().collect();
        let mut len = 0usize;
        while len < prefix.len() && len < chars.len() && prefix[len] == chars[len] {
            len += 1;
        }
        prefix.truncate(len);
        if prefix.is_empty() {
            break;
        }
    }
    prefix.into_iter().collect()
}

pub(super) fn prompt_completion_context(
    purpose: &PromptPurpose,
    workspace: &Workspace,
) -> Option<(PathBuf, bool)> {
    match purpose {
        PromptPurpose::CopyTo { base_dir, .. } => Some((base_dir.clone(), false)),
        PromptPurpose::Rename { path } => {
            Some((path.parent().unwrap_or(Path::new(".")).to_path_buf(), false))
        }
        PromptPurpose::RenamePlanTarget { panel, index } => {
            let target = workspace
                .panel(*panel)
                .and_then(|panel| match &panel.content {
                    PanelContent::OperationPlan(plan) => plan
                        .plan
                        .entries
                        .get(*index)
                        .and_then(|entry| entry.target.clone()),
                    _ => None,
                })?;
            Some((
                target.parent().unwrap_or(Path::new(".")).to_path_buf(),
                false,
            ))
        }
        PromptPurpose::Mkdir { dir, .. } | PromptPurpose::NewFile { dir, .. } => {
            Some((dir.clone(), false))
        }
        PromptPurpose::SaveEditorAs { base_dir, .. } => Some((base_dir.clone(), false)),
        PromptPurpose::NavigatePath { panel } => {
            let base = workspace
                .panel(*panel)
                .and_then(|panel| match &panel.content {
                    PanelContent::Directory(dir) => Some(dir.path.clone()),
                    _ => None,
                })
                .or_else(|| std::env::current_dir().ok())
                .unwrap_or_else(|| PathBuf::from("."));
            Some((base, false))
        }
        PromptPurpose::AddToFileSet { base_dir, .. }
        | PromptPurpose::FileSetCombine { base_dir, .. } => Some((base_dir.clone(), true)),
        PromptPurpose::ExportFileSet { base_dir, .. } => Some((base_dir.clone(), false)),
        _ => None,
    }
}

pub(super) fn json_escape(text: &str) -> String {
    let mut out = String::new();
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            ch if ch.is_control() => out.push_str(&format!("\\u{:04x}", ch as u32)),
            ch => out.push(ch),
        }
    }
    out
}
