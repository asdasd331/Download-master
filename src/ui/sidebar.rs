//! Left category sidebar: status filters, then file-type categories, each with a count.
use super::theme;
use crate::model::{Category, Download, Status};
use eframe::egui::{self, Align2, CornerRadius, FontId, RichText, Sense, Ui};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Filter {
    All,
    Downloading,
    Completed,
    /// Queued or paused.
    Waiting,
    Failed,
    Cat(Category),
}

impl Filter {
    const STATUS: [Filter; 5] = [Filter::All, Filter::Downloading, Filter::Completed, Filter::Waiting, Filter::Failed];

    pub fn matches(self, d: &Download) -> bool {
        match self {
            Filter::All => true,
            Filter::Downloading => theme::is_active(&d.status),
            Filter::Completed => d.status == Status::Completed,
            Filter::Waiting => matches!(d.status, Status::Queued | Status::Paused),
            Filter::Failed => matches!(d.status, Status::Failed(_)),
            Filter::Cat(c) => d.category == c,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Filter::All => "All downloads",
            Filter::Downloading => "Downloading",
            Filter::Completed => "Completed",
            Filter::Waiting => "Queued / Paused",
            Filter::Failed => "Failed",
            Filter::Cat(c) => theme::category_label(c),
        }
    }

    fn icon(self) -> &'static str {
        match self {
            Filter::All => "🗁",
            Filter::Downloading => "⬇",
            Filter::Completed => "✔",
            Filter::Waiting => "⏸",
            Filter::Failed => "⚠",
            Filter::Cat(c) => theme::category_icon(c),
        }
    }
}

pub fn show(ui: &mut Ui, downloads: &[Download], current: &mut Filter) {
    ui.spacing_mut().item_spacing.y = 2.0;
    ui.add_space(4.0);
    heading(ui, "STATUS");
    for f in Filter::STATUS {
        entry(ui, downloads, f, current);
    }
    ui.add_space(10.0);
    heading(ui, "CATEGORIES");
    for c in Category::ALL {
        entry(ui, downloads, Filter::Cat(c), current);
    }
}

fn heading(ui: &mut Ui, text: &str) {
    ui.horizontal(|ui| {
        ui.add_space(6.0);
        ui.label(RichText::new(text).small().weak());
    });
    ui.add_space(2.0);
}

fn entry(ui: &mut Ui, downloads: &[Download], filter: Filter, current: &mut Filter) {
    let count = downloads.iter().filter(|d| filter.matches(d)).count();
    let selected = *current == filter;
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 28.0), Sense::click());
    if resp.clicked() {
        *current = filter;
    }
    if !ui.is_rect_visible(rect) {
        return;
    }
    let visuals = ui.visuals();
    let radius = CornerRadius::same(6);
    if selected {
        ui.painter().rect_filled(rect, radius, visuals.selection.bg_fill);
    } else if resp.hovered() {
        ui.painter().rect_filled(rect, radius, visuals.widgets.inactive.weak_bg_fill);
    }
    let text_color = if selected { visuals.strong_text_color() } else { visuals.text_color() };
    let painter = ui.painter();
    painter.text(
        egui::pos2(rect.left() + 18.0, rect.center().y),
        Align2::CENTER_CENTER,
        filter.icon(),
        FontId::proportional(14.0),
        text_color,
    );
    painter.text(
        egui::pos2(rect.left() + 34.0, rect.center().y),
        Align2::LEFT_CENTER,
        filter.label(),
        FontId::proportional(14.0),
        text_color,
    );
    if count > 0 {
        painter.text(
            egui::pos2(rect.right() - 10.0, rect.center().y),
            Align2::RIGHT_CENTER,
            count.to_string(),
            FontId::proportional(12.5),
            if selected { text_color } else { visuals.weak_text_color() },
        );
    }
}
