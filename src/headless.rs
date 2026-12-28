//! Headless control and off-screen frame rendering.
//!
//! `HeadlessSession` drives the real [`EngawaApp`] event pipeline with a
//! synthetic [`HeadlessContext`] (no window, no OS input), renders the grid to
//! RGBA pixels through Canvat's off-screen renderer, and overlays a lightweight
//! input HUD (last key/mouse action, cursor ring and drag line) for demos and
//! AI/e2e scripting.

use std::collections::BTreeMap;
use std::path::Path;

use canvat::{
    App, Buffer, Event, Key, KeyEvent, Line, MouseButton, MouseEvent, MouseKind, PointerShape,
    Rect, RenderOptions, RepaintHandle, Style, Theme, View, render_buffer, text_width,
};

use crate::app::{AppContext, EngawaApp};

const HUD_BG: [u8; 4] = [252, 211, 164, 255];
const HUD_FG: [u8; 4] = [40, 32, 24, 255];
const POINTER: [u8; 4] = [255, 255, 255, 255];
const ACCENT: [u8; 4] = [245, 158, 11, 255];
const SHADOW: [u8; 4] = [24, 24, 24, 230];

/// A window-less [`AppContext`] for headless scripts and tests.
pub struct HeadlessContext {
    pub width: u16,
    pub height: u16,
    pub ticks: u64,
    pub running: bool,
    pub cursor: PointerShape,
    pub clipboard: Option<String>,
    pub state_values: BTreeMap<String, String>,
    close_cancelled: bool,
    repaint: RepaintHandle,
}

impl HeadlessContext {
    pub fn new(width: u16, height: u16) -> Self {
        Self {
            width: width.max(1),
            height: height.max(1),
            ticks: 0,
            running: true,
            cursor: PointerShape::Arrow,
            clipboard: None,
            state_values: BTreeMap::new(),
            close_cancelled: false,
            repaint: RepaintHandle::noop(),
        }
    }
}

impl AppContext for HeadlessContext {
    fn ticks(&self) -> u64 {
        self.ticks
    }

    fn width(&self) -> u16 {
        self.width
    }

    fn height(&self) -> u16 {
        self.height
    }

    fn controls_width(&self) -> u16 {
        0
    }

    fn set_state_value(&mut self, key: &str, value: String) -> Option<String> {
        if key.is_empty() {
            return None;
        }
        self.state_values.insert(key.to_string(), value)
    }

    fn state_value(&self, key: &str) -> Option<String> {
        self.state_values.get(key).cloned()
    }

    fn set_clipboard(&mut self, text: String) {
        self.clipboard = Some(text);
    }

    fn reset_cursor(&mut self) {
        self.cursor = PointerShape::Arrow;
    }

    fn set_cursor(&mut self, shape: PointerShape) {
        self.cursor = shape;
    }

    fn quit(&mut self) {
        self.running = false;
    }

    fn cancel_close(&mut self) {
        self.close_cancelled = true;
    }

    fn repaint_handle(&self) -> RepaintHandle {
        self.repaint.clone()
    }
}

pub struct HeadlessFrame {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

impl HeadlessFrame {
    pub fn write_ppm(&self, path: impl AsRef<Path>) -> std::io::Result<()> {
        use std::io::Write;
        let mut file = std::fs::File::create(path)?;
        writeln!(file, "P6\n{} {}\n255", self.width, self.height)?;
        for pixel in self.rgba.as_chunks::<4>().0 {
            file.write_all(&pixel[..3])?;
        }
        Ok(())
    }
}

pub struct HeadlessSession {
    app: EngawaApp,
    ctx: HeadlessContext,
    render_options: RenderOptions,
    pointer_cell: (u16, u16),
    buttons: u8,
    drag_origin: Option<(u16, u16)>,
    click_flash: u8,
    hud_label: String,
    show_pointer: bool,
}

impl HeadlessSession {
    pub fn new(width: u16, height: u16, start_dir: impl AsRef<Path>) -> Self {
        let width = width.max(4);
        let height = height.max(4);
        let mut app = EngawaApp::new_headless(start_dir);
        let mut ctx = HeadlessContext::new(width, height);
        app.handle_event(&mut ctx, Event::Tick);
        Self {
            app,
            ctx,
            render_options: RenderOptions::new().font_height(16).dpi(96),
            pointer_cell: (width / 2, height / 2),
            buttons: 0,
            drag_origin: None,
            click_flash: 0,
            hud_label: String::new(),
            show_pointer: true,
        }
    }

    /// Set the off-screen font height in pixels (16 by default). Increase it
    /// for high-resolution frames/screenshots while keeping the same grid.
    pub fn set_font_height(&mut self, font_height: i32) {
        self.render_options.font_height = font_height.max(8);
    }

    /// Toggle the synthetic pointer/drag-line overlay (useful for clean
    /// screenshots). The pointer overlay is enabled by default.
    pub fn set_pointer_overlay(&mut self, visible: bool) {
        self.show_pointer = visible;
    }

    pub fn app(&self) -> &EngawaApp {
        &self.app
    }

    pub fn app_mut(&mut self) -> &mut EngawaApp {
        &mut self.app
    }

    pub fn context(&self) -> &HeadlessContext {
        &self.ctx
    }

    pub fn width(&self) -> u16 {
        self.ctx.width
    }

    pub fn height(&self) -> u16 {
        self.ctx.height
    }

    pub fn snapshot_json(&self) -> String {
        self.app.snapshot_json()
    }

    pub fn status(&self) -> &str {
        self.app.status_text()
    }

    pub fn pointer_cell(&self) -> (u16, u16) {
        self.pointer_cell
    }

    pub fn set_hud(&mut self, label: impl Into<String>) {
        self.hud_label = label.into();
    }

    pub fn tick(&mut self, delta: u64) {
        self.ctx.ticks = self.ctx.ticks.saturating_add(delta);
        self.app.handle_event(&mut self.ctx, Event::Tick);
    }

    pub fn key(&mut self, key: KeyEvent) {
        self.hud_label = describe_key(&key);
        self.app.handle_event(&mut self.ctx, Event::Key(key));
    }

    pub fn key_simple(&mut self, key: Key, ctrl: bool, alt: bool, shift: bool) {
        self.key(KeyEvent {
            key,
            ctrl,
            alt,
            shift,
        });
    }

    pub fn type_text(&mut self, text: &str) {
        for ch in text.chars() {
            self.key_simple(Key::Char(ch), false, false, false);
        }
    }

    pub fn paste(&mut self, text: &str) {
        self.hud_label = format!("Paste {}", preview_text(text));
        self.app
            .handle_event(&mut self.ctx, Event::Paste(text.to_string()));
    }

    pub fn mouse_move(&mut self, x: u16, y: u16) {
        self.pointer_cell = (x, y);
        let kind = if self.buttons & 1 != 0 {
            MouseKind::Drag(MouseButton::Left)
        } else if self.buttons & 2 != 0 {
            MouseKind::Drag(MouseButton::Right)
        } else if self.buttons & 4 != 0 {
            MouseKind::Drag(MouseButton::Middle)
        } else {
            MouseKind::Move
        };
        if self.buttons != 0 {
            self.hud_label = format!("Drag {} ({x},{y})", button_name_from_bits(self.buttons));
        }
        let event = self.mouse_event(x, y, kind, 0);
        self.app.handle_event(&mut self.ctx, Event::Mouse(event));
    }

    pub fn mouse_down(&mut self, button: MouseButton, x: u16, y: u16) {
        let bit = button_bit(button);
        self.buttons |= bit;
        self.pointer_cell = (x, y);
        if self.drag_origin.is_none() {
            self.drag_origin = Some((x, y));
        }
        self.click_flash = 4;
        self.hud_label = format!("Mouse {} down ({x},{y})", button_name(button));
        let event = self.mouse_event(x, y, MouseKind::Down(button), 1);
        self.app.handle_event(&mut self.ctx, Event::Mouse(event));
    }

    pub fn mouse_up(&mut self, button: MouseButton, x: u16, y: u16) {
        self.buttons &= !button_bit(button);
        self.pointer_cell = (x, y);
        if self.buttons == 0 {
            self.drag_origin = None;
        }
        self.click_flash = 5;
        self.hud_label = format!("Mouse {} up ({x},{y})", button_name(button));
        let event = self.mouse_event(x, y, MouseKind::Up(button), 0);
        self.app.handle_event(&mut self.ctx, Event::Mouse(event));
    }

    pub fn click(&mut self, button: MouseButton, x: u16, y: u16) {
        self.mouse_move(x, y);
        self.mouse_down(button, x, y);
        self.mouse_up(button, x, y);
    }

    pub fn double_click(&mut self, button: MouseButton, x: u16, y: u16) {
        self.mouse_move(x, y);
        self.mouse_down(button, x, y);
        let mut down = self.mouse_event(x, y, MouseKind::Down(button), 2);
        down.clicks = 2;
        self.app.handle_event(&mut self.ctx, Event::Mouse(down));
        self.mouse_up(button, x, y);
    }

    pub fn scroll(&mut self, x: u16, y: u16, up: bool) {
        self.pointer_cell = (x, y);
        let kind = if up {
            MouseKind::ScrollUp
        } else {
            MouseKind::ScrollDown
        };
        self.hud_label = format!("Wheel {}", if up { "up" } else { "down" });
        let mut event = self.mouse_event(x, y, kind, 0);
        event.wheel_y = if up { 120 } else { -120 };
        self.app.handle_event(&mut self.ctx, Event::Mouse(event));
    }

    fn mouse_event(&self, x: u16, y: u16, kind: MouseKind, clicks: u8) -> MouseEvent {
        MouseEvent {
            x,
            y,
            x_frac: 0,
            y_frac: 0,
            kind,
            clicks,
            ctrl: false,
            alt: false,
            shift: false,
            wheel_x: 0,
            wheel_y: 0,
        }
    }

    pub fn render_frame(&mut self) -> Result<HeadlessFrame, String> {
        let mut screen = Buffer::new(self.ctx.width, self.ctx.height);
        {
            let mut view = screen.view();
            self.app.draw(&mut view);
            self.draw_hud(&mut view);
        }
        let image = render_buffer(&screen, &self.render_options).map_err(|err| err.to_string())?;
        let width = image.width();
        let height = image.height();
        let mut rgba = image.to_rgba();
        let cell_w = (width / u32::from(screen.width())).max(1);
        let cell_h = (height / u32::from(screen.height())).max(1);
        if self.show_pointer {
            self.draw_pointer(&mut rgba, width, height, cell_w, cell_h);
        }
        if self.click_flash > 0 {
            self.click_flash = self.click_flash.saturating_sub(1);
        }
        Ok(HeadlessFrame {
            width,
            height,
            rgba,
        })
    }

    fn draw_hud(&self, view: &mut View<'_>) {
        if self.hud_label.is_empty() || self.ctx.height < 3 {
            return;
        }
        let theme = Theme::orange();
        let p = theme.palette;
        let max_width = self.ctx.width.saturating_sub(2).max(1);
        let label = truncate_text(&self.hud_label, max_width.saturating_sub(2).max(1));
        let width = text_width(&label).saturating_add(2).min(self.ctx.width);
        if width < 3 {
            return;
        }
        let rect = Rect::new(1, self.ctx.height.saturating_sub(2), width, 1);
        let bg = canvat::Color::rgb(HUD_BG[0], HUD_BG[1], HUD_BG[2]);
        let fg = canvat::Color::rgb(HUD_FG[0], HUD_FG[1], HUD_FG[2]);
        view.fill_style(rect, Style::new().fg(fg).bg(bg));
        view.outline(rect, Line::thin(p.accent));
        view.print(
            rect.x.saturating_add(1),
            rect.y,
            &label,
            Style::new().fg(fg).bg(bg),
        );
    }

    fn draw_pointer(&self, rgba: &mut [u8], width: u32, height: u32, cell_w: u32, cell_h: u32) {
        let cell_to_pixel = |(x, y): (u16, u16)| -> (i32, i32) {
            let px = i32::from(x) * cell_w as i32 + cell_w as i32 / 2;
            let py = i32::from(y) * cell_h as i32 + cell_h as i32 / 2;
            (
                px.clamp(0, width.saturating_sub(1) as i32),
                py.clamp(0, height.saturating_sub(1) as i32),
            )
        };
        if let Some(origin) = self.drag_origin
            && self.buttons != 0
        {
            let (x0, y0) = cell_to_pixel(origin);
            let (x1, y1) = cell_to_pixel(self.pointer_cell);
            draw_line(rgba, width, height, x0, y0, x1, y1, 2, ACCENT);
        }
        let (x, y) = cell_to_pixel(self.pointer_cell);
        let pressed = self.buttons != 0;
        let outer = if pressed { 7 } else { 5 };
        draw_ring(rgba, width, height, x, y, outer, SHADOW);
        draw_ring(
            rgba,
            width,
            height,
            x,
            y,
            outer.saturating_sub(1),
            if pressed { ACCENT } else { POINTER },
        );
        draw_disc(
            rgba,
            width,
            height,
            x,
            y,
            if pressed { 4 } else { 2 },
            if pressed { ACCENT } else { POINTER },
        );
        if self.click_flash > 0 {
            let radius = 10 + i32::from(5 - self.click_flash) * 2;
            draw_ring(rgba, width, height, x, y, radius, ACCENT);
        }
    }
}

fn button_bit(button: MouseButton) -> u8 {
    match button {
        MouseButton::Left => 1,
        MouseButton::Right => 2,
        MouseButton::Middle => 4,
    }
}

fn button_name(button: MouseButton) -> &'static str {
    match button {
        MouseButton::Left => "Left",
        MouseButton::Right => "Right",
        MouseButton::Middle => "Middle",
    }
}

fn button_name_from_bits(bits: u8) -> &'static str {
    if bits & 1 != 0 && bits & 2 != 0 {
        "Left+Right"
    } else if bits & 1 != 0 {
        "Left"
    } else if bits & 2 != 0 {
        "Right"
    } else if bits & 4 != 0 {
        "Middle"
    } else {
        "Mouse"
    }
}

fn describe_key(key: &KeyEvent) -> String {
    let mut parts = Vec::new();
    if key.ctrl {
        parts.push("Ctrl".to_string());
    }
    if key.alt {
        parts.push("Alt".to_string());
    }
    if key.shift {
        parts.push("Shift".to_string());
    }
    let name = match key.key {
        Key::Char(' ') => "Space".to_string(),
        Key::Char(ch) => ch.to_uppercase().collect(),
        Key::Enter => "Enter".to_string(),
        Key::Esc => "Esc".to_string(),
        Key::Tab => "Tab".to_string(),
        Key::BackTab => "Shift+Tab".to_string(),
        Key::Backspace => "Backspace".to_string(),
        Key::Delete => "Delete".to_string(),
        Key::Insert => "Insert".to_string(),
        Key::Up => "Up".to_string(),
        Key::Down => "Down".to_string(),
        Key::Left => "Left".to_string(),
        Key::Right => "Right".to_string(),
        Key::Home => "Home".to_string(),
        Key::End => "End".to_string(),
        Key::PageUp => "PageUp".to_string(),
        Key::PageDown => "PageDown".to_string(),
        Key::F(number) => format!("F{number}"),
        Key::Unknown => "?".to_string(),
    };
    parts.push(name);
    format!("Key {}", parts.join("+"))
}

fn preview_text(text: &str) -> String {
    let mut result: String = text.chars().take(24).collect();
    if text.chars().count() > 24 {
        result.push('…');
    }
    result
}

fn truncate_text(text: &str, max_chars: u16) -> String {
    let max_chars = max_chars as usize;
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    if max_chars <= 1 {
        return "…".chars().take(max_chars).collect();
    }
    let mut result: String = text.chars().take(max_chars - 1).collect();
    result.push('…');
    result
}

fn put_pixel(rgba: &mut [u8], width: u32, height: u32, x: i32, y: i32, color: [u8; 4]) {
    if x < 0 || y < 0 || x >= width as i32 || y >= height as i32 {
        return;
    }
    let index = (y as usize * width as usize + x as usize) * 4;
    if index + 3 >= rgba.len() {
        return;
    }
    let alpha = f32::from(color[3]) / 255.0;
    if alpha >= 0.999 {
        rgba[index..index + 4].copy_from_slice(&color);
        return;
    }
    for channel in 0..3 {
        let dst = f32::from(rgba[index + channel]);
        let src = f32::from(color[channel]);
        rgba[index + channel] = ((src * alpha) + dst * (1.0 - alpha)).round() as u8;
    }
    rgba[index + 3] = 255;
}

fn draw_disc(
    rgba: &mut [u8],
    width: u32,
    height: u32,
    cx: i32,
    cy: i32,
    radius: i32,
    color: [u8; 4],
) {
    let r2 = radius * radius;
    for dy in -radius..=radius {
        for dx in -radius..=radius {
            if dx * dx + dy * dy <= r2 {
                put_pixel(rgba, width, height, cx + dx, cy + dy, color);
            }
        }
    }
}

fn draw_ring(
    rgba: &mut [u8],
    width: u32,
    height: u32,
    cx: i32,
    cy: i32,
    radius: i32,
    color: [u8; 4],
) {
    let outer2 = radius * radius;
    let inner = (radius - 1).max(0);
    let inner2 = inner * inner;
    for dy in -radius..=radius {
        for dx in -radius..=radius {
            let d2 = dx * dx + dy * dy;
            if d2 <= outer2 && d2 > inner2 {
                put_pixel(rgba, width, height, cx + dx, cy + dy, color);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_line(
    rgba: &mut [u8],
    width: u32,
    height: u32,
    mut x0: i32,
    mut y0: i32,
    x1: i32,
    y1: i32,
    thickness: i32,
    color: [u8; 4],
) {
    let dx = (x1 - x0).abs();
    let sx = if x0 < x1 { 1 } else { -1 };
    let dy = -(y1 - y0).abs();
    let sy = if y0 < y1 { 1 } else { -1 };
    let mut err = dx + dy;
    loop {
        draw_disc(rgba, width, height, x0, y0, thickness, color);
        if x0 == x1 && y0 == y1 {
            break;
        }
        let e2 = 2 * err;
        if e2 >= dy {
            err += dy;
            x0 += sx;
        }
        if e2 <= dx {
            err += dx;
            y0 += sy;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headless_session_renders_frame_and_snapshot() {
        let dir = std::env::temp_dir().join(format!(
            "engawa-headless-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("file.txt"), b"hello").unwrap();
        let mut session = HeadlessSession::new(90, 26, &dir);
        session.tick(1);
        session.key_simple(Key::F(5), false, false, false);
        session.click(MouseButton::Left, 4, 4);
        let frame = session.render_frame().expect("headless frame");
        assert!(frame.width > 0 && frame.height > 0);
        assert_eq!(
            frame.rgba.len(),
            frame.width as usize * frame.height as usize * 4
        );
        let snapshot = session.snapshot_json();
        assert!(snapshot.contains("\"panels\""));
        assert!(snapshot.contains("directory"));
        assert!(snapshot.contains("file.txt") || snapshot.contains("\"entries\":1"));
        let _ = std::fs::remove_dir_all(dir);
    }
}
