//! Colors, visuals and small status/category presentation helpers.
use crate::model::{Category, Status};
use eframe::egui::{self, Color32, CornerRadius, FontId, Stroke, TextStyle, Theme, Visuals};

pub const ACCENT: Color32 = Color32::from_rgb(56, 132, 255);
pub const AMBER: Color32 = Color32::from_rgb(245, 158, 11);
pub const RED: Color32 = Color32::from_rgb(239, 68, 68);
pub const GREEN: Color32 = Color32::from_rgb(34, 197, 94);
pub const GRAY: Color32 = Color32::from_rgb(140, 146, 158);

/// Installs the app style for the given mode and switches egui to it.
pub fn apply(ctx: &egui::Context, dark: bool) {
    let theme = if dark { Theme::Dark } else { Theme::Light };
    let mut v = if dark { Visuals::dark() } else { Visuals::light() };

    let radius = CornerRadius::same(6);
    v.widgets.noninteractive.corner_radius = radius;
    v.widgets.inactive.corner_radius = radius;
    v.widgets.hovered.corner_radius = radius;
    v.widgets.active.corner_radius = radius;
    v.widgets.open.corner_radius = radius;
    v.window_corner_radius = CornerRadius::same(10);
    v.menu_corner_radius = CornerRadius::same(8);
    v.hyperlink_color = ACCENT;
    v.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, ACCENT);
    v.widgets.active.bg_stroke = Stroke::new(1.0_f32, ACCENT);
    v.selection.stroke = Stroke::new(1.0_f32, ACCENT);

    if dark {
        v.panel_fill = Color32::from_rgb(25, 27, 32);
        v.window_fill = Color32::from_rgb(33, 36, 43);
        v.extreme_bg_color = Color32::from_rgb(16, 17, 21);
        v.faint_bg_color = Color32::from_rgb(31, 33, 39);
        v.selection.bg_fill = Color32::from_rgb(38, 76, 140);
        v.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, Color32::from_rgb(52, 56, 66));
        v.widgets.inactive.weak_bg_fill = Color32::from_rgb(46, 50, 60);
        v.widgets.inactive.bg_fill = Color32::from_rgb(58, 63, 75);
    } else {
        v.panel_fill = Color32::from_rgb(246, 247, 250);
        v.window_fill = Color32::from_rgb(252, 252, 254);
        v.extreme_bg_color = Color32::WHITE;
        v.faint_bg_color = Color32::from_rgb(238, 240, 245);
        v.selection.bg_fill = Color32::from_rgb(196, 219, 255);
        v.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, Color32::from_rgb(212, 216, 224));
        v.widgets.inactive.weak_bg_fill = Color32::from_rgb(228, 231, 238);
        v.widgets.inactive.bg_fill = Color32::from_rgb(214, 218, 228);
    }

    ctx.set_theme(theme);
    ctx.set_visuals_of(theme, v);
    ctx.style_mut_of(theme, |s| {
        s.spacing.item_spacing = egui::vec2(8.0, 6.0);
        s.spacing.button_padding = egui::vec2(10.0, 5.0);
        s.spacing.interact_size.y = 26.0;
        s.spacing.menu_margin = egui::Margin::same(6);
        s.text_styles.insert(TextStyle::Body, FontId::proportional(14.0));
        s.text_styles.insert(TextStyle::Button, FontId::proportional(14.0));
        s.text_styles.insert(TextStyle::Small, FontId::proportional(11.5));
        s.text_styles.insert(TextStyle::Heading, FontId::proportional(19.0));
        s.text_styles.insert(TextStyle::Monospace, FontId::monospace(13.0));
    });
}

/// Accent-filled button for the main action of a dialog.
pub fn primary_button(text: impl Into<String>) -> egui::Button<'static> {
    egui::Button::new(egui::RichText::new(text).strong().color(Color32::WHITE)).fill(ACCENT)
}

pub fn status_color(status: &Status) -> Color32 {
    match status {
        Status::Queued => GRAY,
        Status::Connecting | Status::Downloading => ACCENT,
        Status::Paused => AMBER,
        Status::Completed => GREEN,
        Status::Failed(_) => RED,
    }
}

pub fn status_label(status: &Status) -> &'static str {
    match status {
        Status::Queued => "Queued",
        Status::Connecting => "Connecting",
        Status::Downloading => "Downloading",
        Status::Paused => "Paused",
        Status::Completed => "Completed",
        Status::Failed(_) => "Failed",
    }
}

/// Transfer in flight (drives fast repaint and the "active" counters).
pub fn is_active(status: &Status) -> bool {
    matches!(status, Status::Connecting | Status::Downloading)
}

pub fn can_pause(status: &Status) -> bool {
    matches!(status, Status::Queued | Status::Connecting | Status::Downloading)
}

pub fn can_resume(status: &Status) -> bool {
    matches!(status, Status::Paused | Status::Failed(_))
}

pub fn category_icon(cat: Category) -> &'static str {
    match cat {
        Category::General => "📄",
        Category::Compressed => "📦",
        Category::Documents => "📚",
        Category::Music => "🎵",
        Category::Video => "🎬",
        Category::Programs => "💻",
        Category::Images => "🖼",
    }
}

pub fn category_label(cat: Category) -> &'static str {
    match cat {
        Category::General => "General",
        Category::Compressed => "Compressed",
        Category::Documents => "Documents",
        Category::Music => "Music",
        Category::Video => "Video",
        Category::Programs => "Programs",
        Category::Images => "Images",
    }
}
