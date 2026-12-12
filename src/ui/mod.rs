//! egui front-end. Owned by Agent UI.
mod add_dialog;
#[cfg(debug_assertions)]
mod demo;
mod format;
pub mod icon;
mod settings_dialog;
mod shell;
mod sidebar;
mod table;
mod theme;

use crate::manager::Manager;
use crate::model::{Download, DownloadId, Status};
use add_dialog::AddDialog;
use eframe::egui::{self, Key, RichText};
use settings_dialog::{Outcome, SettingsDialog};
use sidebar::Filter;
use std::time::Duration;
use table::{Action, Selection, Sort};

pub struct App {
    pub mgr: Manager,
    filter: Filter,
    sort: Sort,
    sel: Selection,
    add: AddDialog,
    settings: SettingsDialog,
    /// Ids waiting for "remove and delete file" confirmation.
    confirm_delete: Option<Vec<DownloadId>>,
    /// Theme currently installed (None before the first frame).
    applied_dark: Option<bool>,
    /// Transient message shown in the status bar (e.g. failed to open a file).
    notice: Option<(String, f64)>,
    /// Demo mode (debug builds, `DM_DEMO=1`): the real download list, parked while the fake
    /// rows are shown. Swapped back around every Manager call that schedules or saves.
    real_downloads: Option<Vec<Download>>,
    last_frame: Option<f64>,
}

impl App {
    pub fn new(mgr: Manager) -> Self {
        #[allow(unused_mut)]
        let mut app = App {
            mgr,
            filter: Filter::All,
            sort: Sort::default(),
            sel: Selection::default(),
            add: AddDialog::default(),
            settings: SettingsDialog::default(),
            confirm_delete: None,
            applied_dark: None,
            notice: None,
            real_downloads: None,
            last_frame: None,
        };
        #[cfg(debug_assertions)]
        if demo::enabled() {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs() as i64);
            let fake = demo::fake_downloads(&app.mgr.settings.default_dir, now);
            app.real_downloads = Some(std::mem::replace(&mut app.mgr.downloads, fake));
            match demo::open_at_start().as_deref() {
                Some("add") => app.add.open_with("https://example.com/a.zip\nnot a url\nftp://x.org/f\n", &app.mgr),
                Some("settings") => app.settings.open(&app.mgr.settings),
                Some("delete") => app.confirm_delete = Some(app.mgr.downloads.iter().take(3).map(|d| d.id).collect()),
                _ => {}
            }
        }
        app
    }

    /// Runs `f` with the real download list in place (no-op swap outside demo mode).
    fn with_real<R>(&mut self, f: impl FnOnce(&mut Manager) -> R) -> R {
        match self.real_downloads.as_mut() {
            None => f(&mut self.mgr),
            Some(real) => {
                std::mem::swap(real, &mut self.mgr.downloads);
                let r = f(&mut self.mgr);
                if let Some(real) = self.real_downloads.as_mut() {
                    std::mem::swap(real, &mut self.mgr.downloads);
                }
                r
            }
        }
    }

    fn modal_open(&self) -> bool {
        self.add.open || self.settings.is_open() || self.confirm_delete.is_some()
    }

    fn find(&self, id: DownloadId) -> Option<&Download> {
        self.mgr.downloads.iter().find(|d| d.id == id)
    }

    fn notify(&mut self, ctx: &egui::Context, msg: String) {
        self.notice = Some((msg, ctx.input(|i| i.time) + 6.0));
    }

    fn apply_action(&mut self, ctx: &egui::Context, action: Action) {
        match action {
            Action::Open(id) => {
                if let Some(path) = self.find(id).map(Download::path) {
                    if let Err(e) = shell::open_path(&path) {
                        self.notify(ctx, format!("Cannot open {}: {e}", path.display()));
                    }
                }
            }
            Action::Reveal(id) => {
                if let Some(d) = self.find(id) {
                    let path = if d.status == Status::Completed { d.path() } else { d.part_path() };
                    if let Err(e) = shell::reveal(&path) {
                        self.notify(ctx, format!("Cannot open folder: {e}"));
                    }
                }
            }
            Action::Pause(ids) => ids.into_iter().for_each(|id| self.mgr.pause(id)),
            Action::Resume(ids) => ids.into_iter().for_each(|id| self.mgr.resume(id)),
            Action::CopyUrls(ids) => {
                let text = ids.iter().filter_map(|&id| self.find(id)).map(|d| d.url.as_str()).collect::<Vec<_>>().join("\n");
                if !text.is_empty() {
                    ctx.copy_text(text);
                }
            }
            Action::Remove(ids) => {
                for id in ids {
                    self.mgr.remove(id, false);
                }
            }
            Action::AskDeleteFiles(ids) => {
                if !ids.is_empty() {
                    self.confirm_delete = Some(ids);
                }
            }
        }
    }

    /// Pause what can be paused, resume what can be resumed.
    fn toggle(&mut self, ids: &[DownloadId]) {
        for &id in ids {
            let Some(status) = self.find(id).map(|d| d.status.clone()) else { continue };
            if theme::can_pause(&status) {
                self.mgr.pause(id);
            } else if theme::can_resume(&status) {
                self.mgr.resume(id);
            }
        }
    }

    fn keyboard(&mut self, ctx: &egui::Context, visible: &[DownloadId]) {
        if self.modal_open() || ctx.wants_keyboard_input() {
            return;
        }
        let events = ctx.input(|i| i.events.clone());
        for ev in events {
            match ev {
                // egui-winit turns Ctrl+V into a Paste event carrying the clipboard text.
                egui::Event::Paste(text) if add_dialog::has_url(&text) => {
                    self.add.open_with(&text, &self.mgr);
                    return;
                }
                egui::Event::Key { key, pressed: true, modifiers, repeat: false, .. } => {
                    let selected = self.sel.ordered(visible);
                    match key {
                        Key::Delete if !selected.is_empty() => {
                            for id in selected {
                                self.mgr.remove(id, false);
                            }
                        }
                        Key::A if modifiers.command => self.sel.select_all(visible),
                        Key::Space if !selected.is_empty() => self.toggle(&selected),
                        _ => {}
                    }
                }
                _ => {}
            }
        }
    }

    fn toolbar(&mut self, ui: &mut egui::Ui, selected: &[DownloadId]) {
        let any_sel = !selected.is_empty();
        let can = |f: fn(&Status) -> bool| selected.iter().filter_map(|&id| self.find(id)).any(|d| f(&d.status));
        let can_resume = can(theme::can_resume);
        let can_pause = can(theme::can_pause);
        let any_resumable = self.mgr.downloads.iter().any(|d| theme::can_resume(&d.status));
        let any_pausable = self.mgr.downloads.iter().any(|d| theme::can_pause(&d.status));

        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            if ui.add(theme::primary_button("➕ Add URL")).on_hover_text("Add downloads (Ctrl+V pastes a link)").clicked() {
                self.add.open_with("", &self.mgr);
            }
            ui.separator();
            if ui.add_enabled(can_resume, egui::Button::new("▶ Resume")).on_hover_text("Resume selected (Space)").clicked() {
                selected.iter().for_each(|&id| self.mgr.resume(id));
            }
            if ui.add_enabled(can_pause, egui::Button::new("⏸ Pause")).on_hover_text("Pause selected (Space)").clicked() {
                selected.iter().for_each(|&id| self.mgr.pause(id));
            }
            ui.separator();
            if ui.add_enabled(any_pausable, egui::Button::new("⏸ Pause All")).clicked() {
                self.mgr.pause_all();
            }
            if ui.add_enabled(any_resumable, egui::Button::new("▶ Resume All")).clicked() {
                self.mgr.resume_all();
            }
            ui.separator();
            if ui.add_enabled(any_sel, egui::Button::new("✖ Delete")).on_hover_text("Remove selected from the list (Del)").clicked() {
                for &id in selected {
                    self.mgr.remove(id, false);
                }
            }
            let any_completed = self.mgr.downloads.iter().any(|d| d.status == Status::Completed);
            if ui.add_enabled(any_completed, egui::Button::new("✔ Clear completed")).clicked() {
                self.mgr.clear_completed();
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("⚙ Settings").clicked() {
                    self.settings.open(&self.mgr.settings);
                }
            });
        });
    }

    fn status_bar(&self, ui: &mut egui::Ui) {
        let d = &self.mgr.downloads;
        let active = d.iter().filter(|x| theme::is_active(&x.status)).count();
        let queued = d.iter().filter(|x| x.status == Status::Queued).count();
        let paused = d.iter().filter(|x| x.status == Status::Paused).count();
        let failed = d.iter().filter(|x| matches!(x.status, Status::Failed(_))).count();
        let completed = d.iter().filter(|x| x.status == Status::Completed).count();
        let unfinished: Vec<&Download> = d.iter().filter(|x| x.status != Status::Completed).collect();
        let remaining: u64 = unfinished.iter().filter_map(|x| x.total.map(|t| t.saturating_sub(x.downloaded))).sum();
        let unknown = unfinished.iter().any(|x| x.total.is_none());

        ui.horizontal(|ui| {
            ui.label(RichText::new(format!("⬇ {}", format::human_speed(self.mgr.total_speed()))).strong().color(theme::ACCENT));
            ui.separator();
            ui.label(format!("Active: {active}/{}", self.mgr.settings.max_concurrent));
            ui.separator();
            ui.label(format!("Queued: {queued}"));
            ui.label(format!("Paused: {paused}"));
            if failed > 0 {
                ui.label(RichText::new(format!("Failed: {failed}")).color(theme::RED));
            }
            ui.label(format!("Completed: {completed}/{}", d.len()));
            ui.separator();
            let left = format::human_bytes(remaining);
            ui.label(format!("Remaining: {left}{}", if unknown { " +" } else { "" }));
            if self.mgr.settings.speed_limit_kbps > 0 {
                ui.separator();
                ui.label(
                    RichText::new(format!("Limit {}", format::human_speed(self.mgr.settings.speed_limit_kbps.saturating_mul(1024))))
                        .color(theme::AMBER),
                );
            }
            if let Some((msg, _)) = &self.notice {
                ui.separator();
                ui.label(RichText::new(msg).color(theme::RED));
            }
            if self.real_downloads.is_some() {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(RichText::new("DEMO DATA").small().color(theme::AMBER));
                });
            }
        });
    }

    fn confirm_window(&mut self, ctx: &egui::Context) {
        let Some(ids) = self.confirm_delete.clone() else { return };
        let names: Vec<String> = ids.iter().filter_map(|&id| self.find(id)).map(|d| d.file_name.clone()).collect();
        if names.is_empty() {
            self.confirm_delete = None;
            return;
        }
        let mut open = true;
        let mut decision: Option<bool> = None;
        egui::Window::new("Delete files?")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .pivot(egui::Align2::CENTER_CENTER)
            .default_pos(ctx.screen_rect().center())
            .show(ctx, |ui| {
                ui.label(if names.len() == 1 {
                    "This removes the download from the list and deletes its file from disk:".to_owned()
                } else {
                    format!("This removes {} downloads from the list and deletes their files from disk:", names.len())
                });
                ui.add_space(4.0);
                for n in names.iter().take(8) {
                    ui.label(RichText::new(format!("  • {n}")).strong());
                }
                if names.len() > 8 {
                    ui.label(format!("  … and {} more", names.len() - 8));
                }
                ui.add_space(4.0);
                ui.label(RichText::new("This cannot be undone.").color(theme::RED));
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    let del = egui::Button::new(RichText::new("Delete").strong().color(egui::Color32::WHITE)).fill(theme::RED);
                    if ui.add(del).clicked() {
                        decision = Some(true);
                    }
                    if ui.button("Cancel").clicked() {
                        decision = Some(false);
                    }
                });
            });
        if ui_key(ctx, Key::Escape) || !open {
            decision = Some(false);
        }
        match decision {
            Some(true) => {
                for id in ids {
                    self.mgr.remove(id, true);
                }
                self.confirm_delete = None;
            }
            Some(false) => self.confirm_delete = None,
            None => {}
        }
    }
}

fn ui_key(ctx: &egui::Context, key: Key) -> bool {
    ctx.input(|i| i.key_pressed(key))
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.with_real(Manager::poll);

        let now = ctx.input(|i| i.time);
        #[cfg(debug_assertions)]
        if self.real_downloads.is_some() {
            let dt = self.last_frame.map_or(0.0, |t| (now - t) as f32).min(1.0);
            demo::tick(&mut self.mgr.downloads, dt, self.mgr.settings.max_concurrent);
        }
        self.last_frame = Some(now);
        if self.notice.as_ref().is_some_and(|(_, until)| now > *until) {
            self.notice = None;
        }

        // Theme: the settings draft previews dark mode live; otherwise the saved setting.
        let dark = self.settings.preview_dark().unwrap_or(self.mgr.settings.dark_mode);
        if self.applied_dark != Some(dark) {
            theme::apply(ctx, dark);
            self.applied_dark = Some(dark);
        }

        // Clipboard watcher: only consume a URL when it can be shown.
        if !self.settings.is_open() && self.confirm_delete.is_none() {
            if let Some(url) = self.mgr.take_clipboard_url() {
                self.add.open_with(&url, &self.mgr);
            }
        }

        let rows = table::sorted_indices(&self.mgr.downloads, |d| self.filter.matches(d), self.sort);
        let visible: Vec<DownloadId> = rows.iter().map(|&i| self.mgr.downloads[i].id).collect();
        self.sel.retain_visible(&visible);
        self.keyboard(ctx, &visible);
        // Keyboard actions may have removed rows: recompute before drawing.
        let rows = table::sorted_indices(&self.mgr.downloads, |d| self.filter.matches(d), self.sort);
        let visible: Vec<DownloadId> = rows.iter().map(|&i| self.mgr.downloads[i].id).collect();
        self.sel.retain_visible(&visible);
        let selected = self.sel.ordered(&visible);

        egui::TopBottomPanel::top("toolbar")
            .frame(egui::Frame::side_top_panel(&ctx.style()).inner_margin(egui::Margin::symmetric(10, 8)))
            .show(ctx, |ui| self.toolbar(ui, &selected));

        egui::TopBottomPanel::bottom("status")
            .frame(egui::Frame::side_top_panel(&ctx.style()).inner_margin(egui::Margin::symmetric(10, 4)))
            .show(ctx, |ui| self.status_bar(ui));

        egui::SidePanel::left("sidebar")
            .resizable(false)
            .exact_width(200.0)
            .frame(egui::Frame::side_top_panel(&ctx.style()).inner_margin(egui::Margin::symmetric(6, 6)))
            .show(ctx, |ui| {
                let before = self.filter;
                sidebar::show(ui, &self.mgr.downloads, &mut self.filter);
                if before != self.filter {
                    self.sel.clear();
                }
            });

        let actions = egui::CentralPanel::default()
            .frame(egui::Frame::central_panel(&ctx.style()).inner_margin(egui::Margin::same(8)))
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.heading(self.filter.label());
                    ui.label(RichText::new(format!("{} items", rows.len())).weak());
                });
                ui.add_space(4.0);
                table::show(ui, &self.mgr.downloads, &rows, &mut self.sort, &mut self.sel)
            })
            .inner;
        for a in actions {
            self.apply_action(ctx, a);
        }

        // Escape closes the topmost dialog (the delete confirmation handles it itself).
        if self.confirm_delete.is_none() && ui_key(ctx, Key::Escape) {
            if self.settings.is_open() {
                self.settings.cancel();
            } else {
                self.add.open = false;
            }
        }
        self.add.show(ctx, &mut self.mgr);
        match self.settings.show(ctx) {
            Outcome::Apply(s) => self.with_real(|m| m.apply_settings(s)),
            Outcome::Cancel | Outcome::None => {}
        }
        self.confirm_window(ctx);

        let busy = self.mgr.downloads.iter().any(|d| theme::is_active(&d.status));
        ctx.request_repaint_after(if busy { Duration::from_millis(250) } else { Duration::from_secs(1) });
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        if let Some(real) = self.real_downloads.take() {
            self.mgr.downloads = real;
        }
        self.mgr.save_now();
    }
}
