pub mod home;
pub mod viewer;

use eframe::egui::{self, Color32, CornerRadius, RichText, Stroke};

pub const ACCENT: Color32 = Color32::from_rgb(37, 99, 235);
pub const GOOD: Color32 = Color32::from_rgb(22, 163, 74);
pub const WARN: Color32 = Color32::from_rgb(217, 119, 6);
pub const BAD: Color32 = Color32::from_rgb(220, 38, 38);

pub fn apply_style(ctx: &egui::Context) {
    ctx.all_styles_mut(|style| {
        style.spacing.item_spacing = egui::vec2(8.0, 8.0);
        style.spacing.button_padding = egui::vec2(12.0, 6.0);
        style.spacing.interact_size.y = 28.0;
        for (kind, size) in [
            (egui::TextStyle::Body, 14.0),
            (egui::TextStyle::Button, 14.0),
            (egui::TextStyle::Small, 12.0),
            (egui::TextStyle::Heading, 20.0),
        ] {
            style.text_styles.insert(kind, egui::FontId::proportional(size));
        }
        let round = CornerRadius::same(6);
        let widgets = &mut style.visuals.widgets;
        for w in [&mut widgets.inactive, &mut widgets.hovered, &mut widgets.active, &mut widgets.open] {
            w.corner_radius = round;
        }
        style.visuals.selection.bg_fill = ACCENT;
        style.visuals.selection.stroke = Stroke::new(1.0, Color32::WHITE);
    });
}

pub fn primary_button(text: &str) -> egui::Button<'static> {
    egui::Button::new(RichText::new(text.to_string()).color(Color32::WHITE)).fill(ACCENT)
}

pub fn os_label(os: &str) -> &str {
    match os {
        "macos" => "macOS",
        "windows" => "Windows",
        "linux" => "Linux",
        _ => "Outro sistema",
    }
}

pub fn icon() -> egui::IconData {
    eframe::icon_data::from_png_bytes(include_bytes!("../../assets/icon-256.png")).unwrap_or_default()
}
