//! Look and feel shared by every window: colours, fonts, the slim title bar, resize edges, tiles.

use std::sync::Arc;

use eframe::egui::{
    self, vec2, Align2, Color32, Context, CursorIcon, FontData, FontDefinitions, FontFamily, FontId,
    Pos2, Rect, ResizeDirection, Sense, Ui, ViewportCommand,
};

pub const BG: Color32 = Color32::from_rgb(0x14, 0x14, 0x14);
pub const SIDE: Color32 = Color32::from_rgb(0x1c, 0x1c, 0x1c);
pub const TILE: Color32 = Color32::from_rgb(0x2a, 0x2a, 0x2a);
pub const TILE_HOVER: Color32 = Color32::from_rgb(0x3a, 0x3a, 0x3a);
pub const BAR: Color32 = Color32::from_rgb(0x10, 0x10, 0x10);
pub const BAR_HOVER: Color32 = Color32::from_rgb(0x2d, 0x2d, 0x2d);
pub const ACCENT: Color32 = Color32::from_rgb(0xe8, 0x55, 0x3a);
pub const TEXT: Color32 = Color32::from_rgb(0xe8, 0xe8, 0xe8);
pub const DIM: Color32 = Color32::from_rgb(0x8a, 0x8a, 0x8a);
pub const GREEN: Color32 = Color32::from_rgb(0x3e, 0xcf, 0x6e);
pub const RED: Color32 = Color32::from_rgb(0xd6, 0x45, 0x45);
pub const AMBER: Color32 = Color32::from_rgb(0xe0, 0xa0, 0x30);
pub const OFF_ICON: Color32 = Color32::from_rgb(0x55, 0x55, 0x55);
pub const OFF_TEXT: Color32 = Color32::from_rgb(0x66, 0x66, 0x66);
pub const CLOSE_RED: Color32 = Color32::from_rgb(0xc4, 0x2b, 0x1c);
pub const LINE: Color32 = Color32::from_rgb(0x2a, 0x2a, 0x2a);

/// Sizes below are Windows point sizes (as in the old app); egui wants pixels at 96 dpi.
pub fn px(points: f32) -> f32 {
    points * 4.0 / 3.0
}

pub fn font(points: f32) -> FontId {
    FontId::proportional(px(points))
}

pub fn semibold(points: f32) -> FontId {
    FontId::new(px(points), FontFamily::Name("semibold".into()))
}

pub fn icons(points: f32) -> FontId {
    FontId::new(px(points), FontFamily::Name("icons".into()))
}

/// Segoe UI for text, Segoe Fluent Icons for the button pictures, Nirmala UI for Bengali names:
/// all read from Windows itself, so the app carries no font files.
pub fn setup(ctx: &Context) {
    let dir = std::path::PathBuf::from(std::env::var("WINDIR").unwrap_or_else(|_| "C:\\Windows".into()))
        .join("Fonts");
    let load = |names: &[&str]| names.iter().find_map(|n| std::fs::read(dir.join(n)).ok());
    let mut f = FontDefinitions::default();
    let defaults = f.families.get(&FontFamily::Proportional).cloned().unwrap_or_default();
    let mut prop = Vec::new();
    if let Some(b) = load(&["segoeui.ttf"]) {
        f.font_data.insert("segoe".into(), Arc::new(FontData::from_owned(b)));
        prop.push("segoe".to_string());
    }
    prop.extend(defaults);
    if let Some(b) = load(&["Nirmala.ttc", "Nirmala.ttf"]) {
        f.font_data.insert("nirmala".into(), Arc::new(FontData::from_owned(b)));
        prop.push("nirmala".to_string());
    }
    if let Some(b) = load(&["seguisym.ttf"]) {
        f.font_data.insert("symbols".into(), Arc::new(FontData::from_owned(b)));
        prop.push("symbols".to_string());
    }
    let mut semi = Vec::new();
    if let Some(b) = load(&["seguisb.ttf", "segoeuib.ttf"]) {
        f.font_data.insert("semibold".into(), Arc::new(FontData::from_owned(b)));
        semi.push("semibold".to_string());
    }
    semi.extend(prop.iter().cloned());
    let mut ic = Vec::new();
    if let Some(b) = load(&["SegoeIcons.ttf", "segmdl2.ttf"]) {
        f.font_data.insert("icons".into(), Arc::new(FontData::from_owned(b)));
        ic.push("icons".to_string());
    }
    ic.extend(prop.iter().cloned());
    f.families.insert(FontFamily::Proportional, prop);
    f.families.insert(FontFamily::Name("semibold".into()), semi);
    f.families.insert(FontFamily::Name("icons".into()), ic);
    ctx.set_fonts(f);

    ctx.all_styles_mut(|s| {
        s.visuals = egui::Visuals::dark();
        s.visuals.panel_fill = BG;
        s.visuals.window_fill = SIDE;
        s.visuals.extreme_bg_color = TILE;
        s.visuals.selection.bg_fill = Color32::from_rgb(0x3d, 0x2a, 0x24);
        s.visuals.selection.stroke.color = ACCENT;
        s.visuals.override_text_color = Some(TEXT);
        s.spacing.scroll = egui::style::ScrollStyle::thin();
        s.spacing.scroll.bar_width = 4.0;
        s.spacing.scroll.floating_allocated_width = 0.0;
        s.interaction.selectable_labels = false;
    });
}

// ---------------------------------------------------------------- frameless windows

#[derive(Default)]
pub struct WinState {
    pub maximized: bool,
    normal: Option<Rect>,
}

impl WinState {
    pub fn toggle_maximize(&mut self, ctx: &Context) {
        if self.maximized {
            if let Some(r) = self.normal {
                ctx.send_viewport_cmd(ViewportCommand::OuterPosition(r.min));
                ctx.send_viewport_cmd(ViewportCommand::InnerSize(r.size()));
            }
            self.maximized = false;
        } else {
            self.normal = ctx.input(|i| i.viewport().outer_rect);
            let ppp = ctx.pixels_per_point();
            let (l, t, r, b) = crate::win::work_area(); // the screen minus the taskbar
            ctx.send_viewport_cmd(ViewportCommand::OuterPosition(Pos2::new(l as f32 / ppp, t as f32 / ppp)));
            ctx.send_viewport_cmd(ViewportCommand::InnerSize(vec2((r - l) as f32 / ppp, (b - t) as f32 / ppp)));
            self.maximized = true;
        }
    }
}

pub enum TitleAction {
    None,
    Close,
}

/// Slim dark title bar: icon, title, minimise / maximise / close. Drag to move, double-click to maximise.
pub fn title_bar(ui: &mut Ui, ws: &mut WinState, glyph: &str, title: &str) -> TitleAction {
    let ctx = ui.ctx().clone();
    let full = ui.max_rect();
    let bar = Rect::from_min_size(full.min, vec2(full.width(), 30.0));
    ui.painter().rect_filled(bar, 0.0, BAR);
    let mut action = TitleAction::None;
    let bw = 46.0;
    let buttons = [("\u{E8BB}", CLOSE_RED), (if ws.maximized { "\u{E923}" } else { "\u{E922}" }, BAR_HOVER), ("\u{E921}", BAR_HOVER)];
    for (i, (g, hover)) in buttons.iter().enumerate() {
        let r = Rect::from_min_size(Pos2::new(bar.right() - bw * (i as f32 + 1.0), bar.top()), vec2(bw, 30.0));
        let resp = ui.interact(r, ui.id().with(("tb", i)), Sense::click());
        if resp.hovered() {
            ui.painter().rect_filled(r, 0.0, *hover);
        }
        ui.painter().text(r.center(), Align2::CENTER_CENTER, *g, icons(9.0), TEXT);
        if resp.clicked() {
            match i {
                0 => action = TitleAction::Close,
                1 => ws.toggle_maximize(&ctx),
                _ => ctx.send_viewport_cmd(ViewportCommand::Minimized(true)),
            }
        }
    }
    let drag = Rect::from_min_max(bar.min, Pos2::new(bar.right() - bw * 3.0, bar.bottom()));
    let resp = ui.interact(drag, ui.id().with("tb-drag"), Sense::click_and_drag());
    if resp.double_clicked() {
        ws.toggle_maximize(&ctx);
    } else if resp.drag_started() {
        if ws.maximized {
            ws.toggle_maximize(&ctx); // dragging a maximised window restores it
        }
        ctx.send_viewport_cmd(ViewportCommand::StartDrag);
    }
    ui.painter().text(Pos2::new(bar.left() + 18.0, bar.center().y), Align2::CENTER_CENTER, glyph, icons(11.0), ACCENT);
    ui.painter().text(Pos2::new(bar.left() + 36.0, bar.center().y), Align2::LEFT_CENTER, title, font(9.0), TEXT);
    action
}

/// Resizing from the window edges (the window has no system frame).
pub fn resize_edges(ctx: &Context, ws: &WinState) {
    if ws.maximized {
        return;
    }
    let r = ctx.screen_rect();
    let Some(p) = ctx.input(|i| i.pointer.hover_pos()) else { return };
    let g = 6.0;
    let (w, e, n, s) = (p.x < r.left() + g, p.x > r.right() - g, p.y < r.top() + 3.0, p.y > r.bottom() - g);
    let dir = match (w, e, n, s) {
        (true, _, true, _) => Some((ResizeDirection::NorthWest, CursorIcon::ResizeNorthWest)),
        (_, true, true, _) => Some((ResizeDirection::NorthEast, CursorIcon::ResizeNorthEast)),
        (true, _, _, true) => Some((ResizeDirection::SouthWest, CursorIcon::ResizeSouthWest)),
        (_, true, _, true) => Some((ResizeDirection::SouthEast, CursorIcon::ResizeSouthEast)),
        (true, ..) => Some((ResizeDirection::West, CursorIcon::ResizeWest)),
        (_, true, ..) => Some((ResizeDirection::East, CursorIcon::ResizeEast)),
        (_, _, true, _) => Some((ResizeDirection::North, CursorIcon::ResizeNorth)),
        (.., true) => Some((ResizeDirection::South, CursorIcon::ResizeSouth)),
        _ => None,
    };
    if let Some((d, c)) = dir {
        ctx.set_cursor_icon(c);
        if ctx.input(|i| i.pointer.primary_pressed()) {
            ctx.send_viewport_cmd(ViewportCommand::BeginResize(d));
        }
    }
}

// ---------------------------------------------------------------- widgets

/// A button square with an icon over a label. Fires on press (like the real remote).
pub fn tile(ui: &mut Ui, rect: Rect, glyph: &str, label: &str, icon_color: Color32, text_color: Color32) -> bool {
    let resp = ui.interact(rect, ui.id().with(("tile", rect.min.x as i32, rect.min.y as i32)), Sense::click());
    let down = resp.is_pointer_button_down_on();
    let fill = if down { ACCENT } else if resp.hovered() { TILE_HOVER } else { TILE };
    let p = ui.painter();
    p.rect_filled(rect, 0.0, fill);
    let (ic, tc) = if down { (Color32::WHITE, Color32::WHITE) } else { (icon_color, text_color) };
    if label.is_empty() {
        p.text(rect.center(), Align2::CENTER_CENTER, glyph, icons(12.0), ic);
    } else {
        p.text(Pos2::new(rect.center().x, rect.top() + 15.0), Align2::CENTER_CENTER, glyph, icons(13.0), ic);
        p.text(Pos2::new(rect.center().x, rect.top() + 35.0), Align2::CENTER_CENTER, label, font(8.0), tc);
    }
    if resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    resp.hovered() && ui.input(|i| i.pointer.primary_pressed())
}

/// Text that acts as a link / small button. Returns true when clicked.
pub fn link(ui: &mut Ui, pos: Pos2, anchor: Align2, text: &str, f: FontId, color: Color32, hover: Color32) -> bool {
    let galley = ui.painter().layout_no_wrap(text.to_string(), f.clone(), color);
    let rect = anchor.anchor_size(pos, galley.size());
    let resp = ui.interact(rect.expand(2.0), ui.id().with(("link", text, pos.x as i32, pos.y as i32)), Sense::click());
    let c = if resp.hovered() { hover } else { color };
    ui.painter().text(pos, anchor, text, f, c);
    if resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    resp.clicked()
}

pub fn text_width(ctx: &Context, text: &str, f: FontId) -> f32 {
    ctx.fonts(|fo| fo.layout_no_wrap(text.to_string(), f, TEXT).size().x)
}

pub fn shorten(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        s.chars().take(max.saturating_sub(1)).collect::<String>() + "…"
    }
}
