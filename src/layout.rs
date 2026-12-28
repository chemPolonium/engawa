//! Pure Acme-style column/panel geometry.
//!
//! The workspace is a horizontal strip of columns. Every column has its own
//! one-row command bar and a vertical stack of panels. Panels have a one-row
//! header (title + panel command bar + drag square) followed by their content.
//! Dividers are drawn on cell boundaries by the renderer and never consume a
//! character cell; this module only computes their boundary coordinates and
//! mouse hit zones.

use canvat::Rect;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ColumnId(pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PanelId(pub u64);

/// Minimum useful column width in cells.
pub const MIN_COLUMN_WIDTH: u16 = 12;
/// Minimum panel height (header + content).
pub const MIN_PANEL_HEIGHT: u16 = 3;
/// Width of the global edit/use toggle button.
pub const MODE_BUTTON_WIDTH: u16 = 6;

#[derive(Clone, Debug)]
pub struct LayoutPanel {
    pub id: PanelId,
    pub weight: u16,
    /// Full display width of the title text, flowed into the tag line.
    pub title_text_width: u16,
    /// Display width of the panel command text, flowed after the title.
    pub command_width: u16,
}

fn wrapped_line_count(text_width: u16, available: u16) -> u16 {
    if text_width == 0 || available == 0 {
        1
    } else {
        text_width.div_ceil(available).max(1)
    }
}

#[derive(Clone, Debug)]
pub struct LayoutColumn {
    pub id: ColumnId,
    pub weight: f32,
    /// Display width of the column command text, used to wrap its menu bar.
    pub command_width: u16,
    pub panels: Vec<LayoutPanel>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PanelGeometry {
    pub id: PanelId,
    pub column_index: usize,
    pub index_in_column: usize,
    pub rect: Rect,
    pub header: Rect,
    pub command_bar: Rect,
    pub grip: Rect,
    pub content: Rect,
}

#[derive(Clone, Debug)]
pub struct ColumnGeometry {
    pub id: ColumnId,
    pub index: usize,
    pub rect: Rect,
    pub command_bar: Rect,
    /// Top-right resize square of the column header.
    pub grip: Rect,
    pub body: Rect,
    pub panels: Vec<PanelGeometry>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DividerGeometry {
    /// Boundary between column `index` and `index + 1`.
    pub index: usize,
    /// Cell boundary x coordinate (`0..=width`).
    pub boundary_x: u16,
    /// Hit zone around the divider (does not occupy any cells for drawing).
    pub hit: Rect,
}

#[derive(Clone, Debug)]
pub struct WorkspaceLayout {
    pub global_bar: Rect,
    pub mode_button: Rect,
    /// Empty area on row 0 registered as a native window drag region.
    pub drag_rect: Rect,
    pub workspace: Rect,
    pub footer: Rect,
    pub columns: Vec<ColumnGeometry>,
    pub dividers: Vec<DividerGeometry>,
}

impl WorkspaceLayout {
    pub fn column(&self, id: ColumnId) -> Option<&ColumnGeometry> {
        self.columns.iter().find(|c| c.id == id)
    }

    pub fn panel(&self, id: PanelId) -> Option<PanelGeometry> {
        self.columns
            .iter()
            .flat_map(|c| c.panels.iter())
            .find(|p| p.id == id)
            .copied()
    }

    pub fn panel_in_column(&self, id: PanelId) -> Option<(usize, PanelGeometry)> {
        for (ci, col) in self.columns.iter().enumerate() {
            if let Some(p) = col.panels.iter().find(|p| p.id == id) {
                return Some((ci, *p));
            }
        }
        None
    }

    pub fn column_at_x(&self, x: u16) -> Option<&ColumnGeometry> {
        self.columns
            .iter()
            .find(|c| x >= c.rect.x && x < c.rect.right())
    }

    pub fn panel_at(&self, x: u16, y: u16) -> Option<PanelGeometry> {
        self.columns
            .iter()
            .flat_map(|c| c.panels.iter())
            .find(|p| !p.rect.is_empty() && p.rect.contains(x, y))
            .copied()
    }

    pub fn divider_at(&self, x: u16, y: u16) -> Option<DividerGeometry> {
        self.dividers.iter().copied().find(|d| d.hit.contains(x, y))
    }

    /// Column whose top-right resize square contains `(x, y)`.
    pub fn column_grip_at(&self, x: u16, y: u16) -> Option<&ColumnGeometry> {
        self.columns
            .iter()
            .find(|column| !column.grip.is_empty() && column.grip.contains(x, y))
    }

    /// Panel whose top-right drag square contains `(x, y)`.
    pub fn grip_at(&self, x: u16, y: u16) -> Option<PanelGeometry> {
        self.columns
            .iter()
            .flat_map(|c| c.panels.iter())
            .find(|p| !p.grip.is_empty() && p.grip.contains(x, y))
            .copied()
    }

    /// Return the command bar rectangle and which panel (if any) owns it.
    pub fn command_bar_at(&self, x: u16, y: u16) -> Option<(CommandBarHit, Rect)> {
        if self.global_bar.contains(x, y) {
            return Some((CommandBarHit::Global, self.global_bar));
        }
        for col in &self.columns {
            if col.command_bar.contains(x, y) {
                return Some((CommandBarHit::Column(col.id), col.command_bar));
            }
            for panel in &col.panels {
                if panel.command_bar.contains(x, y) {
                    return Some((CommandBarHit::Panel(panel.id), panel.command_bar));
                }
            }
        }
        None
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommandBarHit {
    Global,
    Column(ColumnId),
    Panel(PanelId),
}

/// Split `total` cells proportionally to `weights` (largest remainder),
/// optionally reserving `min_each` cells for every non-empty entry when the
/// space allows it.
fn split_weighted(weights: &[u32], total: u16, min_each: u16) -> Vec<u16> {
    let n = weights.len();
    if n == 0 {
        return Vec::new();
    }
    let total = total as u32;
    if total == 0 {
        return vec![0; n];
    }
    let min_total = min_each as u32 * n as u32;
    let mut out = vec![0u32; n];
    let mut remaining = total;
    if min_each > 0 && total >= min_total {
        out.fill(min_each as u32);
        remaining = total - min_total;
    }
    if remaining == 0 {
        return out.into_iter().map(|v| v as u16).collect();
    }
    let sum: u64 = weights.iter().map(|w| u64::from((*w).max(1))).sum();
    if sum == 0 {
        return out.into_iter().map(|v| v as u16).collect();
    }
    let mut used = 0u32;
    let mut remainders: Vec<(usize, u64)> = Vec::with_capacity(n);
    for (i, weight) in weights.iter().enumerate() {
        let weight = u64::from((*weight).max(1));
        let numerator = u64::from(remaining) * weight;
        let value = (numerator / sum) as u32;
        out[i] += value;
        used += value;
        remainders.push((i, numerator % sum));
    }
    let mut leftover = remaining - used;
    remainders.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    for (i, _) in remainders {
        if leftover == 0 {
            break;
        }
        out[i] += 1;
        leftover -= 1;
    }
    // If we had no room for min_each, ensure every column gets at least 1 when
    // possible by stealing from wider columns.
    if min_each > 0 && total >= n as u32 {
        for i in 0..n {
            if out[i] == 0
                && let Some((j, _)) = out
                    .iter()
                    .enumerate()
                    .filter(|(_, v)| **v > 1)
                    .max_by_key(|(_, v)| **v)
            {
                out[j] -= 1;
                out[i] += 1;
            }
        }
    }
    out.into_iter().map(|v| v as u16).collect()
}

pub fn compute_layout(
    width: u16,
    height: u16,
    controls_width: u16,
    global_command_width: u16,
    columns: &[LayoutColumn],
) -> WorkspaceLayout {
    let controls_w = controls_width.min(width);
    let usable_right = width.saturating_sub(controls_w);

    // Row 0: global command bar | drag/status strip | mode button | [controls].
    let mode_w = MODE_BUTTON_WIDTH.min(usable_right);
    let mode_x = usable_right.saturating_sub(mode_w);
    let mode_button = Rect::new(mode_x, 0, mode_w, u16::from(height > 0));
    let strip_w = mode_x;
    // The global command bar grows and shrinks with its text content so most
    // of the title bar remains an empty, draggable caption/status strip.
    let min_drag = if strip_w >= 10 { 4.min(strip_w / 2) } else { 0 };
    let max_global_w = strip_w.saturating_sub(min_drag);
    let min_global_w = if max_global_w > 0 {
        8.min(max_global_w)
    } else {
        0
    };
    let desired_global_w = global_command_width.saturating_add(2).max(min_global_w);
    let global_w = if strip_w > min_drag && max_global_w > 0 {
        desired_global_w.clamp(min_global_w, max_global_w)
    } else {
        strip_w
    };
    let global_bar = Rect::new(0, 0, global_w, u16::from(height > 0));
    let drag_rect = Rect::new(
        global_w,
        0,
        strip_w.saturating_sub(global_w),
        u16::from(height > 0 && strip_w > global_w),
    );

    let has_footer = height >= 2;
    let footer = if has_footer {
        Rect::new(0, height - 1, width, 1)
    } else {
        Rect::default()
    };
    let workspace = if height >= 2 {
        Rect::new(0, 1, width, height.saturating_sub(2))
    } else {
        Rect::new(0, 0, width, 0)
    };

    let mut out = WorkspaceLayout {
        global_bar,
        mode_button,
        drag_rect,
        workspace,
        footer,
        columns: Vec::new(),
        dividers: Vec::new(),
    };

    if columns.is_empty() || workspace.is_empty() {
        return out;
    }

    // Convert floating weights into integer proportions.
    let raw_weights: Vec<u32> = columns
        .iter()
        .map(|c| ((c.weight.max(0.05)) * 1000.0).round().max(1.0) as u32)
        .collect();
    let widths = split_weighted(&raw_weights, workspace.w, 1);
    let mut x = workspace.x;
    let mut column_rects = Vec::with_capacity(columns.len());
    for (index, _column) in columns.iter().enumerate() {
        let w = widths.get(index).copied().unwrap_or(0);
        let rect = Rect::new(x, workspace.y, w, workspace.h);
        x = x.saturating_add(w);
        column_rects.push(rect);
        if index + 1 < columns.len() {
            let boundary = x;
            let hit_y = workspace.y;
            let hit_h = workspace.h;
            let (hit_x, hit_w) = if boundary > 0 {
                (
                    boundary.saturating_sub(1),
                    2.min(width.saturating_sub(boundary.saturating_sub(1))),
                )
            } else {
                (0, 1.min(width))
            };
            out.dividers.push(DividerGeometry {
                index,
                boundary_x: boundary,
                hit: Rect::new(hit_x, hit_y, hit_w, hit_h),
            });
        }
    }

    for (index, (column, rect)) in columns.iter().zip(column_rects.iter().copied()).enumerate() {
        let has_cmd = rect.h > 0 && rect.w > 0;
        // Reserve the rightmost cell of the first row for the grip; the column
        // command menu wraps across as many rows as its text needs.
        let cmd_w = if has_cmd { rect.w.saturating_sub(1) } else { 0 };
        let needed_cmd_h = wrapped_line_count(column.command_width, cmd_w).max(1);
        let max_cmd_h = if rect.h > 0 {
            rect.h.saturating_sub(1).max(1)
        } else {
            0
        };
        let cmd_h = if has_cmd {
            needed_cmd_h.min(max_cmd_h)
        } else {
            0
        };
        let command_bar = Rect::new(rect.x, rect.y, cmd_w, cmd_h);
        let grip = if has_cmd {
            Rect::new(rect.right().saturating_sub(1), rect.y, 1, 1)
        } else {
            Rect::default()
        };
        let body = Rect::new(
            rect.x,
            rect.y.saturating_add(cmd_h),
            rect.w,
            rect.h.saturating_sub(cmd_h),
        );
        let panel_weights: Vec<u32> = column
            .panels
            .iter()
            .map(|p| u32::from(p.weight.max(1)))
            .collect();
        let heights = split_weighted(&panel_weights, body.h, MIN_PANEL_HEIGHT);
        let mut y = body.y;
        let mut panels = Vec::with_capacity(column.panels.len());
        for (pi, panel) in column.panels.iter().enumerate() {
            let h = heights.get(pi).copied().unwrap_or(0);
            let prect = Rect::new(body.x, y, body.w, h);
            y = y.saturating_add(h);
            // Like Acme/Anvil tag lines, the title and menu commands flow
            // together across the full header width, wrapping to new rows at
            // the left edge. Only the rightmost cell on the first row is
            // reserved for the drag square.
            let has_grip = prect.w > 0 && prect.h > 0;
            let tag_w = if prect.w > 0 {
                prect.w.saturating_sub(1)
            } else {
                0
            };
            let gap = u16::from(panel.title_text_width > 0 && panel.command_width > 0);
            let flow_width = panel
                .title_text_width
                .saturating_add(gap)
                .saturating_add(panel.command_width);
            let needed = wrapped_line_count(flow_width, tag_w).max(1);
            // Keep at least one content row when the panel itself is short.
            let max_header_h = if prect.h > 0 {
                prect.h.saturating_sub(1).max(1)
            } else {
                0
            };
            let header_h = if prect.h > 0 {
                needed.min(max_header_h)
            } else {
                0
            };
            let header = Rect::new(prect.x, prect.y, prect.w, header_h);
            let grip = if has_grip && header_h > 0 {
                Rect::new(header.right().saturating_sub(1), header.y, 1, 1)
            } else {
                Rect::default()
            };
            let command_bar = Rect::new(header.x, header.y, tag_w, header_h);
            let content = Rect::new(
                prect.x,
                prect.y.saturating_add(header_h),
                prect.w,
                prect.h.saturating_sub(header_h),
            );
            panels.push(PanelGeometry {
                id: panel.id,
                column_index: index,
                index_in_column: pi,
                rect: prect,
                header,
                command_bar,
                grip,
                content,
            });
        }
        out.columns.push(ColumnGeometry {
            id: column.id,
            index,
            rect,
            command_bar,
            grip,
            body,
            panels,
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn col(id: u64, weight: f32, panels: &[(u64, u16)]) -> LayoutColumn {
        LayoutColumn {
            id: ColumnId(id),
            weight,
            command_width: 0,
            panels: panels
                .iter()
                .map(|(pid, w)| LayoutPanel {
                    id: PanelId(*pid),
                    weight: *w,
                    title_text_width: 0,
                    command_width: 0,
                })
                .collect(),
        }
    }

    #[test]
    fn two_columns_fill_workspace_with_boundary_divider() {
        let columns = vec![col(1, 1.0, &[(10, 10)]), col(2, 1.0, &[])];
        let layout = compute_layout(100, 30, 9, 28, &columns);
        assert_eq!(layout.columns.len(), 2);
        // usable width = 100 - 9 controls; 6-cell mode button. The global bar
        // is content width (28) + 2 padding; the rest is a draggable strip.
        assert_eq!(layout.global_bar, Rect::new(0, 0, 30, 1));
        assert_eq!(layout.drag_rect, Rect::new(30, 0, 55, 1));
        assert_eq!(layout.workspace, Rect::new(0, 1, 100, 28));
        assert_eq!(layout.footer, Rect::new(0, 29, 100, 1));
        let left = &layout.columns[0];
        let right = &layout.columns[1];
        assert_eq!(left.rect.x, 0);
        assert_eq!(left.rect.w + right.rect.w, 100);
        assert_eq!(left.rect.right(), right.rect.x);
        assert_eq!(layout.dividers.len(), 1);
        assert_eq!(layout.dividers[0].boundary_x, right.rect.x);
        assert!(layout.divider_at(right.rect.x, 5).is_some());
        assert!(layout.divider_at(right.rect.x - 1, 5).is_some());
        // Column command bars, resize grips and panel header layout.
        assert_eq!(
            left.command_bar,
            Rect::new(0, 1, left.rect.w.saturating_sub(1), 1)
        );
        assert_eq!(left.grip, Rect::new(left.rect.right() - 1, 1, 1, 1));
        assert!(layout.column_grip_at(left.rect.right() - 1, 1).is_some());
        assert!(layout.column_grip_at(right.rect.right() - 1, 1).is_some());
        let panel = layout.columns[0].panels[0];
        assert_eq!(panel.rect.x, left.rect.x);
        assert_eq!(panel.rect.y, left.rect.y + 1);
        assert_eq!(panel.header.y, panel.rect.y);
        assert_eq!(
            panel.grip,
            Rect::new(panel.rect.right() - 1, panel.rect.y, 1, 1)
        );
        assert_eq!(panel.command_bar.x, panel.rect.x);
        assert_eq!(panel.command_bar.w, panel.rect.w - 1);
        assert!(panel.content.h >= 1);
        assert!(right.panels.is_empty());
    }

    #[test]
    fn panels_split_column_height_and_respect_minimum_height() {
        let columns = vec![col(1, 1.0, &[(1, 10), (2, 20), (3, 10)])];
        let layout = compute_layout(80, 40, 9, 0, &columns);
        let panels = &layout.columns[0].panels;
        assert_eq!(panels.len(), 3);
        let body_h = layout.columns[0].body.h;
        assert_eq!(panels.iter().map(|p| p.rect.h).sum::<u16>(), body_h);
        for p in panels {
            assert!(p.rect.h >= MIN_PANEL_HEIGHT);
            assert_eq!(p.rect.h, p.header.h + p.content.h);
        }
        // Weight 20 gets more height than weight 10.
        assert!(panels[1].rect.h > panels[0].rect.h);
    }

    #[test]
    fn narrow_column_command_bar_wraps_and_pushes_panels_down() {
        let columns = vec![LayoutColumn {
            id: ColumnId(1),
            weight: 1.0,
            command_width: 60,
            panels: vec![LayoutPanel {
                id: PanelId(1),
                weight: 10,
                title_text_width: 0,
                command_width: 0,
            }],
        }];
        let layout = compute_layout(30, 20, 0, 0, &columns);
        let column = &layout.columns[0];
        assert!(column.command_bar.h > 1);
        assert_eq!(column.command_bar.w, column.rect.w - 1);
        assert_eq!(column.rect.h, column.command_bar.h + column.body.h);
        assert_eq!(column.panels[0].rect.y, column.body.y);
        assert_eq!(column.grip, Rect::new(column.rect.right() - 1, 1, 1, 1));
    }

    #[test]
    fn narrow_panel_header_wraps_title_and_commands() {
        let columns = vec![LayoutColumn {
            id: ColumnId(1),
            weight: 1.0,
            command_width: 0,
            panels: vec![LayoutPanel {
                id: PanelId(1),
                weight: 10,
                title_text_width: 20,
                command_width: 60,
            }],
        }];
        let layout = compute_layout(30, 20, 0, 0, &columns);
        let panel = &layout.columns[0].panels[0];
        assert!(panel.header.h > 1);
        assert_eq!(panel.rect.h, panel.header.h + panel.content.h);
        assert_eq!(panel.command_bar.x, panel.rect.x);
        assert_eq!(panel.command_bar.w, panel.rect.w - 1);
        assert_eq!(panel.command_bar.h, panel.header.h);
        assert_eq!(
            panel.grip,
            Rect::new(panel.rect.right() - 1, panel.rect.y, 1, 1)
        );
        assert!(panel.content.h >= 1);
    }

    #[test]
    fn weighted_columns_share_width_and_hit_testing_maps_columns() {
        let columns = vec![
            col(1, 1.0, &[(1, 10)]),
            col(2, 2.0, &[(2, 10)]),
            col(3, 1.0, &[(3, 10)]),
        ];
        let layout = compute_layout(120, 30, 9, 0, &columns);
        assert_eq!(layout.columns.len(), 3);
        assert_eq!(layout.dividers.len(), 2);
        let widths: Vec<u16> = layout.columns.iter().map(|c| c.rect.w).collect();
        assert_eq!(widths.iter().sum::<u16>(), 120);
        assert!(widths[1] > widths[0] && widths[1] > widths[2]);
        assert_eq!(layout.columns[1].rect.x, widths[0]);
        assert_eq!(layout.columns[2].rect.x, widths[0] + widths[1]);
        assert_eq!(layout.column_at_x(widths[0] + 1).unwrap().id, ColumnId(2));
        assert_eq!(layout.column_at_x(0).unwrap().id, ColumnId(1));
    }

    #[test]
    fn command_bar_hit_testing_covers_global_column_and_panel_levels() {
        let columns = vec![col(1, 1.0, &[(11, 10)])];
        let layout = compute_layout(100, 30, 0, 0, &columns);
        let (hit, _) = layout.command_bar_at(2, 0).unwrap();
        assert_eq!(hit, CommandBarHit::Global);
        let col_rect = layout.columns[0].command_bar;
        let (hit, _) = layout.command_bar_at(col_rect.x + 1, col_rect.y).unwrap();
        assert_eq!(hit, CommandBarHit::Column(ColumnId(1)));
        let panel_cmd = layout.columns[0].panels[0].command_bar;
        let (hit, _) = layout.command_bar_at(panel_cmd.x + 1, panel_cmd.y).unwrap();
        assert_eq!(hit, CommandBarHit::Panel(PanelId(11)));
        assert_eq!(
            layout
                .grip_at(
                    layout.columns[0].panels[0].grip.x,
                    layout.columns[0].panels[0].grip.y
                )
                .unwrap()
                .id,
            PanelId(11)
        );
    }

    #[test]
    fn global_command_bar_width_follows_content_and_leaves_drag_strip() {
        let columns = vec![col(1, 1.0, &[(1, 10)])];
        // Short content: bar hugs command text and drag strip fills the rest.
        let short = compute_layout(120, 30, 9, 10, &columns);
        // usable = 111, mode = 6 => strip = 105; command = 10 + 2 = 12.
        assert_eq!(short.global_bar.w, 12);
        assert_eq!(short.drag_rect.x, 12);
        assert_eq!(short.drag_rect.right(), short.mode_button.x);
        assert!(short.drag_rect.w > 80);
        // Very long content: bar stops before eating the whole caption strip.
        let long = compute_layout(120, 30, 9, 200, &columns);
        assert_eq!(long.global_bar.right(), long.drag_rect.x);
        assert!(long.drag_rect.w >= 4, "drag strip: {:?}", long.drag_rect);
        assert_eq!(long.drag_rect.right(), long.mode_button.x);
        // No content: minimum editable width, still plenty of drag area.
        let empty = compute_layout(120, 30, 9, 0, &columns);
        assert_eq!(empty.global_bar.w, 8);
        assert_eq!(empty.drag_rect.x, 8);
    }

    #[test]
    fn narrow_wrapped_command_menu_and_panel_header_keep_content_below_and_hittable() {
        let columns = vec![LayoutColumn {
            id: ColumnId(7),
            weight: 1.0,
            command_width: 200,
            panels: vec![LayoutPanel {
                id: PanelId(70),
                weight: 10,
                title_text_width: 60,
                command_width: 200,
            }],
        }];
        let layout = compute_layout(24, 20, 0, 0, &columns);
        let column = &layout.columns[0];
        assert_eq!(column.rect.w, 24);
        assert_eq!(column.command_bar.w, 23);
        assert!(
            column.command_bar.h > 1,
            "narrow column menu must wrap: {:?}",
            column.command_bar
        );
        assert_eq!(column.body.y, column.command_bar.bottom());
        assert_eq!(
            column.command_bar.h + column.body.h,
            column.rect.h,
            "wrapped column menu pushes body down"
        );
        // Every wrapped row of the menu remains a column-command hit target.
        for offset in 0..column.command_bar.h {
            let (hit, _) = layout
                .command_bar_at(column.command_bar.x + 1, column.command_bar.y + offset)
                .expect("wrapped column menu hit");
            assert_eq!(hit, CommandBarHit::Column(ColumnId(7)));
        }
        assert!(
            layout
                .column_grip_at(column.grip.x, column.grip.y)
                .is_some()
        );
        let panel = &column.panels[0];
        assert_eq!(panel.rect.x, column.rect.x);
        assert_eq!(panel.rect.y, column.body.y);
        assert_eq!(panel.command_bar.w, 23);
        assert!(
            panel.header.h > 1,
            "narrow panel title+commands must wrap: {:?}",
            panel.header
        );
        assert_eq!(panel.rect.y, column.body.y);
        assert_eq!(panel.content.y, panel.header.bottom());
        assert_eq!(panel.header.h + panel.content.h, panel.rect.h);
        assert!(panel.content.h >= 1, "content keeps at least one row");
        for offset in 0..panel.header.h {
            let (hit, _) = layout
                .command_bar_at(panel.command_bar.x + 1, panel.command_bar.y + offset)
                .expect("wrapped panel menu hit");
            assert_eq!(hit, CommandBarHit::Panel(PanelId(70)));
        }
        assert_eq!(
            layout.grip_at(panel.grip.x, panel.grip.y).unwrap().id,
            PanelId(70)
        );
        assert_eq!(panel.grip.x, panel.rect.right() - 1);
        assert_eq!(panel.grip.y, panel.rect.y);
    }

    #[test]
    fn tiny_frames_clamp_wrapped_columns_panels_and_command_bars_inside_frame() {
        let columns = vec![
            LayoutColumn {
                id: ColumnId(1),
                weight: 1.0,
                command_width: 80,
                panels: vec![
                    LayoutPanel {
                        id: PanelId(11),
                        weight: 5,
                        title_text_width: 40,
                        command_width: 80,
                    },
                    LayoutPanel {
                        id: PanelId(12),
                        weight: 5,
                        title_text_width: 40,
                        command_width: 80,
                    },
                ],
            },
            LayoutColumn {
                id: ColumnId(2),
                weight: 1.0,
                command_width: 80,
                panels: vec![LayoutPanel {
                    id: PanelId(21),
                    weight: 10,
                    title_text_width: 40,
                    command_width: 80,
                }],
            },
        ];
        for width in 1u16..=28 {
            for height in 1u16..=10 {
                let layout = compute_layout(width, height, 0, 80, &columns);
                assert!(layout.global_bar.right() <= width);
                assert!(layout.drag_rect.right() <= width);
                assert!(layout.mode_button.right() <= width);
                assert!(layout.footer.bottom() <= height);
                assert!(layout.workspace.bottom() <= height);
                for column in &layout.columns {
                    assert!(column.rect.right() <= width, "{width}x{height}");
                    assert!(column.rect.bottom() <= height, "{width}x{height}");
                    if column.rect.w > 0 {
                        assert_eq!(column.command_bar.w, column.rect.w.saturating_sub(1));
                        assert_eq!(
                            column.command_bar.right(),
                            column.rect.right().saturating_sub(1)
                        );
                    } else {
                        assert_eq!(column.command_bar.w, 0);
                    }
                    assert!(column.body.y >= column.command_bar.bottom());
                    for panel in &column.panels {
                        assert!(panel.rect.right() <= width);
                        assert!(panel.rect.bottom() <= height);
                        assert!(panel.header.bottom() <= panel.rect.bottom());
                        assert_eq!(panel.content.x, panel.rect.x);
                        assert_eq!(panel.content.y, panel.header.bottom());
                        assert!(panel.content.bottom() <= panel.rect.bottom());
                        if !panel.grip.is_empty() {
                            assert_eq!(panel.grip.y, panel.rect.y);
                            assert_eq!(panel.grip.x, panel.rect.right() - 1);
                        }
                    }
                }
                for divider in &layout.dividers {
                    assert!(divider.boundary_x <= width);
                    assert!(divider.hit.right() <= width);
                }
            }
        }
    }
}
