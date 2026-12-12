//! Central downloads table: sortable header, painted rows, multi-select, context menu.
use super::{format, theme};
use crate::model::{Download, DownloadId, Status};
use eframe::egui::{
    self, text::LayoutJob, Align2, Color32, CornerRadius, FontId, Rect, Sense, Stroke, StrokeKind, TextFormat, Ui,
};
use std::cmp::Ordering;
use std::collections::HashSet;

const ROW_H: f32 = 30.0;
const HEADER_H: f32 = 28.0;
const PAD: f32 = 8.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Col {
    Name,
    Size,
    Progress,
    Speed,
    Eta,
    Status,
    Added,
}

impl Col {
    const ALL: [Col; 7] = [Col::Name, Col::Size, Col::Progress, Col::Speed, Col::Eta, Col::Status, Col::Added];

    fn title(self) -> &'static str {
        match self {
            Col::Name => "Name",
            Col::Size => "Size",
            Col::Progress => "Progress",
            Col::Speed => "Speed",
            Col::Eta => "ETA",
            Col::Status => "Status",
            Col::Added => "Added",
        }
    }

    /// Fixed width; `Name` takes whatever is left.
    fn width(self) -> f32 {
        match self {
            Col::Name => 0.0,
            Col::Size => 86.0,
            Col::Progress => 144.0,
            Col::Speed => 92.0,
            Col::Eta => 72.0,
            Col::Status => 124.0,
            Col::Added => 126.0,
        }
    }

    fn right_aligned(self) -> bool {
        matches!(self, Col::Size | Col::Speed | Col::Eta)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Sort {
    pub col: Col,
    pub ascending: bool,
}

impl Default for Sort {
    fn default() -> Self {
        Sort { col: Col::Added, ascending: true }
    }
}

fn status_rank(s: &Status) -> u8 {
    match s {
        Status::Downloading => 0,
        Status::Connecting => 1,
        Status::Queued => 2,
        Status::Paused => 3,
        Status::Failed(_) => 4,
        Status::Completed => 5,
    }
}

fn compare(a: &Download, b: &Download, col: Col) -> Ordering {
    match col {
        Col::Name => a.file_name.to_lowercase().cmp(&b.file_name.to_lowercase()),
        Col::Size => a.total.cmp(&b.total),
        Col::Progress => a.fraction().total_cmp(&b.fraction()),
        Col::Speed => a.speed_bps.cmp(&b.speed_bps),
        Col::Eta => {
            let key = |d: &Download| format::eta_secs(d.total, d.downloaded, d.speed_bps).unwrap_or(u64::MAX);
            key(a).cmp(&key(b))
        }
        Col::Status => status_rank(&a.status).cmp(&status_rank(&b.status)),
        Col::Added => a.added_at.cmp(&b.added_at),
    }
}

/// Indices into `downloads` of the visible rows, in display order. Ties keep list order.
pub fn sorted_indices(downloads: &[Download], keep: impl Fn(&Download) -> bool, sort: Sort) -> Vec<usize> {
    let mut idx: Vec<usize> = (0..downloads.len()).filter(|&i| keep(&downloads[i])).collect();
    idx.sort_by(|&a, &b| {
        let o = compare(&downloads[a], &downloads[b], sort.col).then(a.cmp(&b));
        if sort.ascending {
            o
        } else {
            o.reverse()
        }
    });
    idx
}

/// Something the user asked for from the table; applied by the App after drawing.
#[derive(Clone, Debug)]
pub enum Action {
    Open(DownloadId),
    Reveal(DownloadId),
    Pause(Vec<DownloadId>),
    Resume(Vec<DownloadId>),
    CopyUrls(Vec<DownloadId>),
    Remove(Vec<DownloadId>),
    AskDeleteFiles(Vec<DownloadId>),
}

#[derive(Default)]
pub struct Selection {
    pub ids: HashSet<DownloadId>,
    anchor: Option<DownloadId>,
}

impl Selection {
    pub fn clear(&mut self) {
        self.ids.clear();
        self.anchor = None;
    }

    /// Drops ids that are no longer visible, so actions never touch hidden rows.
    pub fn retain_visible(&mut self, visible: &[DownloadId]) {
        let set: HashSet<_> = visible.iter().copied().collect();
        self.ids.retain(|id| set.contains(id));
        if self.anchor.is_some_and(|a| !set.contains(&a)) {
            self.anchor = None;
        }
    }

    pub fn select_all(&mut self, visible: &[DownloadId]) {
        self.ids = visible.iter().copied().collect();
    }

    /// Selected ids in display order.
    pub fn ordered(&self, visible: &[DownloadId]) -> Vec<DownloadId> {
        visible.iter().copied().filter(|id| self.ids.contains(id)).collect()
    }

    fn click(&mut self, id: DownloadId, visible: &[DownloadId], ctrl: bool, shift: bool) {
        let anchor_pos = self.anchor.and_then(|a| visible.iter().position(|&v| v == a));
        match (shift, anchor_pos) {
            (true, Some(a)) => {
                let b = visible.iter().position(|&v| v == id).unwrap_or(a);
                let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
                if !ctrl {
                    self.ids.clear();
                }
                self.ids.extend(visible[lo..=hi].iter().copied());
            }
            _ if ctrl => {
                if !self.ids.remove(&id) {
                    self.ids.insert(id);
                }
                self.anchor = Some(id);
            }
            _ => {
                self.ids.clear();
                self.ids.insert(id);
                self.anchor = Some(id);
            }
        }
    }
}

struct Layout {
    cols: Vec<(Col, f32, f32)>, // (col, x offset, width)
}

impl Layout {
    fn new(width: f32) -> Self {
        let fixed: f32 = Col::ALL.iter().map(|c| c.width()).sum();
        let name_w = (width - fixed).max(180.0);
        let mut x = 0.0;
        let cols = Col::ALL
            .iter()
            .map(|&c| {
                let w = if c == Col::Name { name_w } else { c.width() };
                let entry = (c, x, w);
                x += w;
                entry
            })
            .collect();
        Layout { cols }
    }

    fn cell(&self, row: Rect, i: usize) -> Rect {
        let (_, x, w) = self.cols[i];
        Rect::from_min_size(egui::pos2(row.left() + x, row.top()), egui::vec2(w, row.height()))
    }
}

/// Draws the table and returns the actions requested this frame.
pub fn show(ui: &mut Ui, downloads: &[Download], rows: &[usize], sort: &mut Sort, sel: &mut Selection) -> Vec<Action> {
    let mut actions = Vec::new();
    let visible: Vec<DownloadId> = rows.iter().map(|&i| downloads[i].id).collect();
    let layout = Layout::new(ui.available_width());
    let date_offset = format::local_offset_secs();

    header(ui, &layout, sort);

    if rows.is_empty() {
        ui.add_space(40.0);
        ui.vertical_centered(|ui| {
            ui.label(egui::RichText::new("No downloads here").size(16.0).weak());
            ui.label(egui::RichText::new("Use “Add URL” or press Ctrl+V with a link in the clipboard.").weak());
        });
        return actions;
    }

    egui::ScrollArea::vertical().auto_shrink([false, false]).show_rows(ui, ROW_H, rows.len(), |ui, range| {
        ui.spacing_mut().item_spacing.y = 0.0;
        for r in range {
            let d = &downloads[rows[r]];
            row(ui, &layout, d, r, &visible, sel, date_offset, &mut actions);
        }
        // Clicking the empty area below the rows clears the selection.
        let rest = ui.available_size_before_wrap();
        if rest.y > 0.0 {
            let (_, resp) = ui.allocate_exact_size(rest, Sense::click());
            if resp.clicked() {
                sel.clear();
            }
        }
    });
    actions
}

fn header(ui: &mut Ui, layout: &Layout, sort: &mut Sort) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), HEADER_H), Sense::hover());
    let visuals = ui.visuals().clone();
    ui.painter().rect_filled(rect, CornerRadius::same(6), visuals.faint_bg_color);
    for (i, &(col, _, _)) in layout.cols.iter().enumerate() {
        let cell = layout.cell(rect, i);
        let resp = ui.interact(cell, ui.id().with(("hdr", i)), Sense::click());
        if resp.clicked() {
            if sort.col == col {
                sort.ascending = !sort.ascending;
            } else {
                *sort = Sort { col, ascending: true };
            }
        }
        let active = sort.col == col;
        let color = if active || resp.hovered() { visuals.strong_text_color() } else { visuals.text_color() };
        let mut title = col.title().to_owned();
        if active {
            title.push_str(if sort.ascending { " ⬆" } else { " ⬇" });
        }
        let font = FontId::proportional(13.0);
        let painter = ui.painter_at(cell);
        if col.right_aligned() {
            painter.text(egui::pos2(cell.right() - PAD, cell.center().y), Align2::RIGHT_CENTER, title, font, color);
        } else {
            painter.text(egui::pos2(cell.left() + PAD, cell.center().y), Align2::LEFT_CENTER, title, font, color);
        }
        if i > 0 {
            let x = cell.left();
            ui.painter().vline(x, cell.y_range().shrink(7.0), Stroke::new(1.0_f32, visuals.widgets.noninteractive.bg_stroke.color));
        }
    }
    ui.add_space(2.0);
}

#[allow(clippy::too_many_arguments)]
fn row(
    ui: &mut Ui,
    layout: &Layout,
    d: &Download,
    index: usize,
    visible: &[DownloadId],
    sel: &mut Selection,
    date_offset: i64,
    actions: &mut Vec<Action>,
) {
    let (rect, mut resp) = ui.allocate_exact_size(egui::vec2(ui.available_width(), ROW_H), Sense::click());
    let visuals = ui.visuals().clone();

    if resp.clicked() {
        let m = ui.input(|i| i.modifiers);
        sel.click(d.id, visible, m.command, m.shift);
    }
    if resp.secondary_clicked() && !sel.ids.contains(&d.id) {
        sel.click(d.id, visible, false, false);
    }
    if resp.double_clicked() && d.status == Status::Completed {
        actions.push(Action::Open(d.id));
    }

    let selected = sel.ids.contains(&d.id);
    if ui.is_rect_visible(rect) {
        let bg = if selected {
            Some(visuals.selection.bg_fill)
        } else if resp.hovered() {
            Some(visuals.widgets.hovered.weak_bg_fill.gamma_multiply(0.6))
        } else if index % 2 == 1 {
            Some(visuals.faint_bg_color)
        } else {
            None
        };
        if let Some(bg) = bg {
            ui.painter().rect_filled(rect.shrink2(egui::vec2(0.0, 1.0)), CornerRadius::same(5), bg);
        }
        let text = if selected { visuals.strong_text_color() } else { visuals.text_color() };
        let weak = if selected { text } else { visuals.weak_text_color() };
        for (i, &(col, _, _)) in layout.cols.iter().enumerate() {
            let cell = layout.cell(rect, i);
            match col {
                Col::Name => {
                    let painter = ui.painter_at(cell);
                    painter.text(
                        egui::pos2(cell.left() + PAD + 9.0, cell.center().y),
                        Align2::CENTER_CENTER,
                        theme::category_icon(d.category),
                        FontId::proportional(14.0),
                        text,
                    );
                    let name_cell = Rect::from_min_max(egui::pos2(cell.left() + 22.0, cell.top()), cell.max);
                    cell_text(ui, name_cell, &d.file_name, text, false);
                }
                Col::Size => cell_text(ui, cell, &format::human_size(d.total), weak, true),
                Col::Progress => progress_bar(ui, cell.shrink2(egui::vec2(PAD, 7.0)), d),
                Col::Speed => {
                    let s = if theme::is_active(&d.status) { format::human_speed(d.speed_bps) } else { String::new() };
                    cell_text(ui, cell, &s, text, true);
                }
                Col::Eta => {
                    let s = if theme::is_active(&d.status) {
                        format::human_eta(d.total, d.downloaded, d.speed_bps)
                    } else {
                        String::new()
                    };
                    cell_text(ui, cell, &s, weak, true);
                }
                Col::Status => {
                    let painter = ui.painter_at(cell);
                    let color = theme::status_color(&d.status);
                    painter.circle_filled(egui::pos2(cell.left() + PAD + 3.0, cell.center().y), 3.5, color);
                    let label_cell = Rect::from_min_max(egui::pos2(cell.left() + 12.0, cell.top()), cell.max);
                    cell_text(ui, label_cell, theme::status_label(&d.status), text, false);
                }
                Col::Added => cell_text(ui, cell, &format::format_date(d.added_at, date_offset), weak, false),
            }
        }
    }

    if let Status::Failed(reason) = &d.status {
        resp = resp.on_hover_text(format!("Failed: {reason}"));
    } else if d.file_name.len() > 40 {
        resp = resp.on_hover_text(&d.file_name);
    }

    resp.context_menu(|ui| {
        let ids = sel.ordered(visible);
        let ids = if ids.is_empty() { vec![d.id] } else { ids };
        let many = ids.len() > 1;
        ui.set_min_width(190.0);
        if ui.add_enabled(d.status == Status::Completed, egui::Button::new("📂  Open")).clicked() {
            actions.push(Action::Open(d.id));
            ui.close_menu();
        }
        if ui.button("🗀  Open folder").clicked() {
            actions.push(Action::Reveal(d.id));
            ui.close_menu();
        }
        ui.separator();
        if theme::can_pause(&d.status) {
            if ui.button(if many { "⏸  Pause selected" } else { "⏸  Pause" }).clicked() {
                actions.push(Action::Pause(ids.clone()));
                ui.close_menu();
            }
        } else if ui
            .add_enabled(theme::can_resume(&d.status), egui::Button::new(if many { "▶  Resume selected" } else { "▶  Resume" }))
            .clicked()
        {
            actions.push(Action::Resume(ids.clone()));
            ui.close_menu();
        }
        if ui.button(if many { "🗐  Copy URLs" } else { "🗐  Copy URL" }).clicked() {
            actions.push(Action::CopyUrls(ids.clone()));
            ui.close_menu();
        }
        ui.separator();
        if ui.button("✖  Remove from list").clicked() {
            actions.push(Action::Remove(ids.clone()));
            ui.close_menu();
        }
        if ui.button(egui::RichText::new("🗑  Remove and delete file…").color(theme::RED)).clicked() {
            actions.push(Action::AskDeleteFiles(ids));
            ui.close_menu();
        }
    });
}

/// Single-line text truncated with an ellipsis to fit the cell.
fn cell_text(ui: &Ui, cell: Rect, text: &str, color: Color32, right: bool) {
    if text.is_empty() {
        return;
    }
    let max_w = (cell.width() - 2.0 * PAD).max(8.0);
    let mut job = LayoutJob::single_section(text.to_owned(), TextFormat::simple(FontId::proportional(13.5), color));
    job.wrap = egui::text::TextWrapping::truncate_at_width(max_w);
    let galley = ui.painter().layout_job(job);
    let y = cell.center().y - galley.size().y / 2.0;
    let x = if right { cell.right() - PAD - galley.size().x } else { cell.left() + PAD };
    ui.painter_at(cell).galley(egui::pos2(x, y), galley, color);
}

fn progress_bar(ui: &Ui, rect: Rect, d: &Download) {
    let visuals = ui.visuals();
    let painter = ui.painter_at(rect.expand(1.0));
    let radius = CornerRadius::same(4);
    painter.rect_filled(rect, radius, visuals.extreme_bg_color);
    painter.rect_stroke(rect, radius, Stroke::new(1.0_f32, visuals.widgets.noninteractive.bg_stroke.color), StrokeKind::Inside);

    let known = d.total.is_some_and(|t| t > 0);
    let frac = if d.status == Status::Completed { 1.0 } else { d.fraction() };
    let color = theme::status_color(&d.status);
    if frac > 0.0 {
        let mut fill = rect;
        fill.set_width((rect.width() * frac).max(4.0));
        painter.rect_filled(fill, radius, color.gamma_multiply(0.85));
    } else if !known && theme::is_active(&d.status) {
        // Unknown size: a sliding stripe shows that something is happening.
        let t = ui.input(|i| i.time) as f32;
        let w = rect.width() * 0.25;
        let x = rect.left() + (t * 0.6).fract() * (rect.width() + w) - w;
        let stripe = Rect::from_min_max(egui::pos2(x.max(rect.left()), rect.top()), egui::pos2((x + w).min(rect.right()), rect.bottom()));
        painter.rect_filled(stripe, radius, color.gamma_multiply(0.6));
    }

    let label = if d.status == Status::Completed || known {
        format!("{:.1}%", frac * 100.0)
    } else if d.downloaded > 0 {
        format::human_bytes(d.downloaded)
    } else {
        "—".to_owned()
    };
    let text_color = if frac > 0.5 { Color32::WHITE } else { visuals.text_color() };
    painter.text(rect.center(), Align2::CENTER_CENTER, label, FontId::proportional(12.0), text_color);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Category;
    use std::path::PathBuf;

    fn dl(id: u64, name: &str, total: Option<u64>, downloaded: u64, status: Status, added: i64) -> Download {
        Download {
            id,
            url: format!("https://x/{name}"),
            file_name: name.into(),
            save_dir: PathBuf::from("."),
            total,
            downloaded,
            status,
            category: Category::General,
            connections: 1,
            resumable: true,
            segments: vec![],
            added_at: added,
            speed_bps: 0,
        }
    }

    fn sample() -> Vec<Download> {
        vec![
            dl(1, "b.zip", Some(100), 50, Status::Paused, 30),
            dl(2, "A.iso", None, 0, Status::Downloading, 10),
            dl(3, "c.mp3", Some(10), 10, Status::Completed, 20),
        ]
    }

    #[test]
    fn sort_by_name_case_insensitive() {
        let d = sample();
        let idx = sorted_indices(&d, |_| true, Sort { col: Col::Name, ascending: true });
        assert_eq!(idx, vec![1, 0, 2]);
        let idx = sorted_indices(&d, |_| true, Sort { col: Col::Name, ascending: false });
        assert_eq!(idx, vec![2, 0, 1]);
    }

    #[test]
    fn sort_by_size_unknown_first_and_filter() {
        let d = sample();
        let idx = sorted_indices(&d, |_| true, Sort { col: Col::Size, ascending: true });
        assert_eq!(idx, vec![1, 2, 0]);
        let idx = sorted_indices(&d, |x| x.status != Status::Completed, Sort { col: Col::Added, ascending: true });
        assert_eq!(idx, vec![1, 0]);
    }

    #[test]
    fn selection_click_ctrl_shift() {
        let visible = [10, 20, 30, 40];
        let mut s = Selection::default();
        s.click(20, &visible, false, false);
        assert_eq!(s.ordered(&visible), vec![20]);
        s.click(40, &visible, false, true);
        assert_eq!(s.ordered(&visible), vec![20, 30, 40]);
        s.click(30, &visible, true, false);
        assert_eq!(s.ordered(&visible), vec![20, 40]);
        s.click(10, &visible, false, false);
        assert_eq!(s.ordered(&visible), vec![10]);
        s.select_all(&visible);
        assert_eq!(s.ordered(&visible).len(), 4);
        s.retain_visible(&[10, 30]);
        assert_eq!(s.ordered(&visible), vec![10, 30]);
    }
}
