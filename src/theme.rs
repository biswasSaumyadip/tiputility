use std::sync::Arc;

use eframe::egui::{
    self, Button, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Frame,
    Layout, Margin, Rect, RichText, Sense, Stroke, TextStyle, Theme, Ui, UiBuilder, Visuals,
};

#[derive(Clone, Copy)]
pub struct Palette {
    pub bg: Color32,
    pub card: Color32,
    pub hover: Color32,
    pub line: Color32,
    pub track: Color32,
    pub text: Color32,
    pub muted: Color32,
    pub accent: Color32,
    pub on_accent: Color32,
    pub danger: Color32,
    pub warn: Color32,
}

const LIGHT: Palette = Palette {
    bg: Color32::from_rgb(243, 243, 243),
    card: Color32::from_rgb(255, 255, 255),
    hover: Color32::from_rgb(235, 235, 235),
    line: Color32::from_rgb(224, 224, 224),
    track: Color32::from_rgb(225, 225, 225),
    text: Color32::from_rgb(27, 27, 27),
    muted: Color32::from_rgb(93, 93, 93),
    accent: Color32::from_rgb(0, 95, 184),
    on_accent: Color32::WHITE,
    danger: Color32::from_rgb(196, 43, 28),
    warn: Color32::from_rgb(145, 86, 0),
};

const DARK: Palette = Palette {
    bg: Color32::from_rgb(32, 32, 32),
    card: Color32::from_rgb(43, 43, 43),
    hover: Color32::from_rgb(54, 54, 54),
    line: Color32::from_rgb(60, 60, 60),
    track: Color32::from_rgb(68, 68, 68),
    text: Color32::from_rgb(243, 243, 243),
    muted: Color32::from_rgb(173, 173, 173),
    accent: Color32::from_rgb(96, 205, 255),
    on_accent: Color32::from_rgb(0, 30, 45),
    danger: Color32::from_rgb(255, 153, 164),
    warn: Color32::from_rgb(252, 210, 90),
};

pub fn palette(ui: &Ui) -> Palette {
    if ui.visuals().dark_mode {
        DARK
    } else {
        LIGHT
    }
}

fn semibold() -> FontFamily {
    FontFamily::Name("semibold".into())
}

fn icons() -> FontFamily {
    FontFamily::Name("icons".into())
}

fn load_font(fonts: &mut FontDefinitions, name: &str, file: &str) -> bool {
    let Ok(bytes) = std::fs::read(crate::winutil::windows_dir().join("Fonts").join(file)) else {
        return false;
    };
    fonts.font_data.insert(name.into(), Arc::new(FontData::from_owned(bytes)));
    true
}

pub fn install(ctx: &egui::Context) {
    // Windows' own fonts, with symbol and icon fonts plus egui's built-in ones as fallback.
    let mut fonts = FontDefinitions::default();
    let fallback = fonts.families[&FontFamily::Proportional].clone();
    let mut strong = fallback.clone();
    if load_font(&mut fonts, "segoe", "segoeui.ttf") {
        if let Some(list) = fonts.families.get_mut(&FontFamily::Proportional) {
            list.insert(0, "segoe".into());
        }
        strong.insert(0, "segoe".into());
    }
    if load_font(&mut fonts, "segoe-semibold", "seguisb.ttf") {
        strong.insert(0, "segoe-semibold".into());
    }
    // Segoe UI has no triangles or arrows, so those glyphs must come from a symbol font.
    if load_font(&mut fonts, "segoe-symbol", "seguisym.ttf") {
        if let Some(list) = fonts.families.get_mut(&FontFamily::Proportional) {
            list.insert(1.min(list.len()), "segoe-symbol".into());
        }
        strong.insert(1.min(strong.len()), "segoe-symbol".into());
    }
    if load_font(&mut fonts, "segoe-icons", "SegoeIcons.ttf") {
        fonts.families.insert(icons(), vec!["segoe-icons".into()]);
        if let Some(list) = fonts.families.get_mut(&FontFamily::Proportional) {
            list.push("segoe-icons".into());
        }
        strong.push("segoe-icons".into());
    }
    fonts.families.insert(semibold(), strong);
    ctx.set_fonts(fonts);

    for (theme, p) in [(Theme::Light, LIGHT), (Theme::Dark, DARK)] {
        ctx.style_mut_of(theme, |style| {
            style.text_styles = [
                (TextStyle::Small, FontId::proportional(12.0)),
                (TextStyle::Body, FontId::proportional(14.0)),
                (TextStyle::Button, FontId::proportional(14.0)),
                (TextStyle::Heading, FontId::new(26.0, semibold())),
                (TextStyle::Monospace, FontId::monospace(13.0)),
            ]
            .into();
            style.spacing.item_spacing = egui::vec2(8.0, 8.0);
            style.spacing.button_padding = egui::vec2(12.0, 5.0);
            style.spacing.interact_size.y = 30.0;
            style.spacing.icon_width = 18.0;
            style.interaction.selectable_labels = false;

            let mut v = if theme == Theme::Dark { Visuals::dark() } else { Visuals::light() };
            v.panel_fill = p.bg;
            v.window_fill = p.card;
            v.window_stroke = Stroke::new(1.0_f32, p.line);
            v.window_corner_radius = CornerRadius::same(8);
            v.menu_corner_radius = CornerRadius::same(8);
            v.extreme_bg_color = p.card;
            v.faint_bg_color = p.hover;
            v.hyperlink_color = p.accent;
            v.selection.bg_fill = p.accent.gamma_multiply(0.35);
            v.selection.stroke = Stroke::new(1.0_f32, p.text);
            let w = &mut v.widgets;
            for (state, fill, border) in [
                (&mut w.noninteractive, p.card, p.line),
                (&mut w.inactive, p.card, p.line),
                (&mut w.hovered, p.hover, p.muted),
                (&mut w.active, p.track, p.muted),
                (&mut w.open, p.hover, p.line),
            ] {
                state.bg_fill = fill;
                state.weak_bg_fill = fill;
                state.bg_stroke = Stroke::new(1.0_f32, border);
                state.fg_stroke = Stroke::new(1.0_f32, p.text);
                state.corner_radius = CornerRadius::same(5);
                state.expansion = 0.0;
            }
            w.active.fg_stroke = Stroke::new(1.5_f32, p.text);
            style.visuals = v;
        });
    }
}

pub fn strong(text: impl Into<String>, size: f32) -> RichText {
    RichText::new(text).font(FontId::new(size, semibold()))
}

pub fn icon(code: char, size: f32) -> RichText {
    RichText::new(code.to_string()).font(FontId::new(size, icons()))
}

pub fn chevron(ui: &mut Ui, rect: Rect, open: bool, color: Color32) {
    let c = rect.center();
    let points = if open {
        vec![
            egui::pos2(c.x - 4.0, c.y - 2.0),
            egui::pos2(c.x + 4.0, c.y - 2.0),
            egui::pos2(c.x, c.y + 3.0),
        ]
    } else {
        vec![
            egui::pos2(c.x - 2.0, c.y - 4.0),
            egui::pos2(c.x - 2.0, c.y + 4.0),
            egui::pos2(c.x + 3.0, c.y),
        ]
    };
    ui.painter().add(egui::Shape::convex_polygon(points, color, Stroke::NONE));
}

pub fn card<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    let p = palette(ui);
    Frame::new()
        .fill(p.card)
        .stroke(Stroke::new(1.0_f32, p.line))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::same(16))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add(ui)
        })
        .inner
}

pub fn primary(ui: &mut Ui, enabled: bool, text: &str) -> egui::Response {
    let p = palette(ui);
    filled(ui, enabled, text, p.accent, p.on_accent)
}

pub fn danger(ui: &mut Ui, enabled: bool, text: &str) -> egui::Response {
    let p = palette(ui);
    filled(ui, enabled, text, p.danger, p.card)
}

fn filled(ui: &mut Ui, enabled: bool, text: &str, fill: Color32, ink: Color32) -> egui::Response {
    ui.add_enabled(enabled, Button::new(strong(text, 14.0).color(ink)).fill(fill).stroke(Stroke::NONE))
}

pub fn bar(ui: &mut Ui, width: f32, height: f32, fraction: f32, color: Color32) {
    let p = palette(ui);
    let (rect, _) = ui.allocate_exact_size(egui::vec2(width, height), Sense::hover());
    let radius = CornerRadius::same((height / 2.0) as u8);
    ui.painter().rect_filled(rect, radius, p.track);
    if fraction > 0.0 {
        let mut fill = rect;
        fill.set_width((width * fraction.clamp(0.0, 1.0)).max(height.min(width)));
        ui.painter().rect_filled(fill, radius, color);
    }
}

/// Draw into a fixed column of a row.
pub fn cell(ui: &mut Ui, rect: Rect, layout: Layout, add: impl FnOnce(&mut Ui)) {
    let mut child = ui.new_child(UiBuilder::new().max_rect(rect).layout(layout));
    child.set_clip_rect(rect.expand(2.0).intersect(ui.clip_rect()));
    add(&mut child);
}
