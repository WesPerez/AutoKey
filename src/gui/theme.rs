//! Shared visual language for the main pages and their native egui controls.
use egui::{vec2, Color32, FontFamily, FontId, RichText, Stroke, Ui};
pub(crate) use lucide_icons::Icon;

pub(crate) const ACCENT_BLUE: Color32 = Color32::from_rgb(48, 83, 208);
pub(crate) const ACCENT_BLUE_DARK: Color32 = Color32::from_rgb(36, 63, 166);
pub(crate) const ACCENT_BLUE_SOFT: Color32 = Color32::from_rgb(231, 238, 255);
pub(crate) const APP_BG: Color32 = Color32::from_rgb(244, 246, 250);
pub(crate) const PANEL_BG: Color32 = Color32::from_rgb(247, 249, 252);
pub(crate) const CARD_BG: Color32 = Color32::WHITE;
pub(crate) const CONTROL_BG: Color32 = CARD_BG;
pub(crate) const HEADER_BG: Color32 = Color32::from_rgb(235, 239, 247);
pub(crate) const BORDER: Color32 = Color32::from_rgb(218, 225, 237);
pub(crate) const CONTROL_EDGE: Color32 = Color32::from_rgb(193, 204, 222);
pub(crate) const TEXT_PRIMARY: Color32 = Color32::from_rgb(26, 37, 61);
pub(crate) const TEXT_SECONDARY: Color32 = Color32::from_rgb(67, 83, 110);
pub(crate) const TEXT_MUTED: Color32 = Color32::from_rgb(93, 109, 134);
pub(crate) const MINT: Color32 = Color32::from_rgb(4, 119, 97);
pub(crate) const MINT_SOFT: Color32 = Color32::from_rgb(221, 247, 238);
pub(crate) const IRIS: Color32 = Color32::from_rgb(116, 75, 186);
pub(crate) const STOP_RED: Color32 = Color32::from_rgb(192, 45, 67);
pub(crate) const WARNING_ORANGE: Color32 = Color32::from_rgb(151, 78, 9);

pub(crate) fn icon_font(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("lucide".into()))
}
pub(super) fn add_icons(fonts: &mut egui::FontDefinitions) {
    fonts.font_data.insert(
        "lucide".into(),
        egui::FontData::from_static(lucide_icons::LUCIDE_FONT_BYTES),
    );
    fonts
        .families
        .insert(icon_font(16.).family, vec!["lucide".into()]);
}

pub(crate) fn paint_icon(
    painter: &egui::Painter,
    pos: egui::Pos2,
    icon: Icon,
    size: f32,
    ink: Color32,
) {
    painter.text(
        pos,
        egui::Align2::CENTER_CENTER,
        char::from(icon),
        icon_font(size),
        ink,
    );
}

pub(crate) fn glyph(ui: &mut Ui, icon: Icon, size: f32, ink: Color32) {
    let (rect, _) = ui.allocate_exact_size(vec2(size, size), egui::Sense::hover());
    paint_icon(ui.painter(), rect.center(), icon, size, ink);
}

pub(crate) fn heading(ui: &mut Ui, icon: Icon, text: &str) {
    glyph(ui, icon, 18., ACCENT_BLUE);
    ui.heading(RichText::new(text).size(16.).strong().color(TEXT_PRIMARY));
}

/// Keep a native button for focus, screen readers and keyboard activation.
/// Paint the glyph separately so it never enters the accessible label.
pub(super) fn tool_button(
    ui: &mut Ui,
    icon: Icon,
    label: &str,
    width: f32,
    color: Color32,
    fill: Color32,
) -> egui::Response {
    let height = ui.spacing().interact_size.y;
    let font = FontId::proportional(13.);
    let label_width = ui.fonts(|fonts| {
        fonts
            .layout_no_wrap(label.into(), font.clone(), color)
            .size()
            .x
    });
    // Reserve the glyph and gap inside the centered label group. Leading
    // space in a LayoutJob preserves the native accessible button name.
    let icon_size = 15.;
    let gap = 6.;
    let mut job = egui::text::LayoutJob::default();
    job.append(
        label,
        icon_size + gap,
        egui::TextFormat::simple(font, color),
    );
    let response = ui.add_sized(
        [width, height],
        egui::Button::new(job)
            .fill(fill)
            .rounding(6.)
            .stroke(Stroke::NONE),
    );
    let rect = response.rect;
    paint_icon(
        ui.painter(),
        rect.center() - vec2((label_width + gap) * 0.5, 0.),
        icon,
        icon_size,
        color,
    );
    if response.hovered() || response.has_focus() {
        ui.painter().rect_stroke(
            rect,
            6.,
            Stroke::new(
                1.5,
                if response.has_focus() {
                    MINT
                } else {
                    ACCENT_BLUE
                },
            ),
        );
    }
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

pub(crate) fn primary(text: &str) -> egui::Button<'_> {
    egui::Button::new(RichText::new(text).color(CARD_BG).strong())
        .fill(ACCENT_BLUE)
        .stroke(Stroke::new(1., ACCENT_BLUE_DARK))
}

pub(crate) fn icon_button(icon: Icon, ink: Color32, name: &'static str) -> impl egui::Widget {
    move |ui: &mut Ui| {
        let response = ui.add(
            egui::Button::new(
                RichText::new(char::from(icon).to_string())
                    .font(icon_font(15.))
                    .color(ink),
            )
            .min_size(vec2(24., 24.))
            .frame(false),
        );
        ui.ctx()
            .accesskit_node_builder(response.id, |node| node.set_name(name));
        response
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .on_hover_text(name)
    }
}

pub(crate) fn soft_button(text: &str) -> egui::Button<'_> {
    egui::Button::new(RichText::new(text).color(ACCENT_BLUE_DARK))
        .fill(ACCENT_BLUE_SOFT)
        .stroke(Stroke::NONE)
}

/// Reserve a common label column while keeping short labels flush left.
pub(crate) fn field_label(ui: &mut Ui, width: f32, text: &str) -> egui::Response {
    ui.allocate_ui_with_layout(
        vec2(width, ui.spacing().interact_size.y),
        egui::Layout::left_to_right(egui::Align::Center),
        |ui| {
            ui.set_min_width(width);
            ui.label(text)
        },
    )
    .inner
}

pub(crate) fn hint(ui: &mut Ui, text: &str) -> egui::Response {
    ui.label(RichText::new(text).size(12.).color(TEXT_SECONDARY))
}

pub(crate) fn image_preview(ui: &mut Ui, texture: &egui::TextureHandle) {
    let size = texture.size_vec2();
    let max = (ui.ctx().screen_rect().size() - vec2(110., 165.)).min(vec2(720., 570.));
    let scale = (max.x / size.x).min(max.y / size.y).min(4.);
    ui.vertical_centered(|ui| {
        ui.image((texture.id(), size * scale));
        hint(
            ui,
            &format!("{} × {} px   ·   {:.0}%", size.x, size.y, scale * 100.),
        );
    });
}

pub(crate) fn card() -> egui::Frame {
    egui::Frame::none()
        .fill(CARD_BG)
        .stroke(Stroke::new(1., BORDER))
        .rounding(8.)
        .inner_margin(12.)
}

pub(crate) fn status_chip(ui: &mut Ui, text: &str, ink: Color32, fill: Color32) {
    egui::Frame::none()
        .fill(fill)
        .rounding(5.)
        .inner_margin(egui::Margin::symmetric(7., 2.))
        .show(ui, |ui| {
            ui.label(RichText::new(text).size(12.).strong().color(ink));
        });
}
