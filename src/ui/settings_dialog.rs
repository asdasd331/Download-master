//! Settings window. Edits a local copy; Apply hands it to `Manager::apply_settings`.
use super::theme;
use crate::model::Settings;
use eframe::egui::{self, RichText};
use std::path::PathBuf;

#[derive(Default)]
pub struct SettingsDialog {
    /// Some while the window is open.
    draft: Option<Draft>,
}

struct Draft {
    s: Settings,
    dir: String,
}

pub enum Outcome {
    None,
    Apply(Settings),
    Cancel,
}

impl SettingsDialog {
    pub fn is_open(&self) -> bool {
        self.draft.is_some()
    }

    pub fn open(&mut self, current: &Settings) {
        if self.draft.is_none() {
            self.draft = Some(Draft { s: current.clone(), dir: current.default_dir.display().to_string() });
        }
    }

    /// Discards the draft (the live dark-mode preview reverts on the next frame).
    pub fn cancel(&mut self) {
        self.draft = None;
    }

    /// Dark mode of the draft (previewed live while the window is open).
    pub fn preview_dark(&self) -> Option<bool> {
        self.draft.as_ref().map(|d| d.s.dark_mode)
    }

    pub fn show(&mut self, ctx: &egui::Context) -> Outcome {
        let Some(draft) = self.draft.as_mut() else { return Outcome::None };
        let mut open = true;
        let mut outcome = Outcome::None;
        egui::Window::new("Settings")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .default_width(460.0)
            .pivot(egui::Align2::CENTER_CENTER)
            .default_pos(ctx.screen_rect().center())
            .show(ctx, |ui| {
                let s = &mut draft.s;
                egui::Grid::new("settings_grid").num_columns(2).spacing([14.0, 10.0]).show(ui, |ui| {
                    ui.label("Default folder:");
                    ui.horizontal(|ui| {
                        ui.add(egui::TextEdit::singleline(&mut draft.dir).desired_width(250.0));
                        if ui.button("Browse…").clicked() {
                            let mut dlg = rfd::FileDialog::new();
                            let current = PathBuf::from(&draft.dir);
                            if current.is_dir() {
                                dlg = dlg.set_directory(&current);
                            }
                            if let Some(p) = dlg.pick_folder() {
                                draft.dir = p.display().to_string();
                            }
                        }
                    });
                    ui.end_row();

                    ui.label("Max concurrent downloads:");
                    ui.add(egui::Slider::new(&mut s.max_concurrent, 1..=10));
                    ui.end_row();

                    ui.label("Connections per download:");
                    ui.add(egui::Slider::new(&mut s.connections_per_download, 1..=16));
                    ui.end_row();

                    ui.label("Speed limit:");
                    ui.horizontal(|ui| {
                        ui.add(egui::DragValue::new(&mut s.speed_limit_kbps).range(0..=10_000_000).speed(16.0).suffix(" KiB/s"));
                        ui.label(RichText::new(if s.speed_limit_kbps == 0 { "unlimited" } else { "0 = unlimited" }).weak());
                    });
                    ui.end_row();

                    ui.label("Retries on error:");
                    ui.add(egui::DragValue::new(&mut s.retries).range(0..=50));
                    ui.end_row();

                    ui.label("");
                    ui.vertical(|ui| {
                        ui.checkbox(&mut s.auto_start, "Start downloads automatically");
                        ui.checkbox(&mut s.watch_clipboard, "Watch clipboard for links");
                        ui.checkbox(&mut s.dark_mode, "Dark mode");
                    });
                    ui.end_row();
                });

                ui.add_space(4.0);
                ui.label(RichText::new("Connection count applies to downloads added afterwards.").small().weak());
                ui.separator();
                ui.horizontal(|ui| {
                    if ui.add(theme::primary_button("Apply")).clicked() {
                        let mut s = s.clone();
                        s.default_dir = PathBuf::from(draft.dir.trim());
                        outcome = Outcome::Apply(s);
                    }
                    if ui.button("Cancel").clicked() {
                        outcome = Outcome::Cancel;
                    }
                });
            });
        if !open && matches!(outcome, Outcome::None) {
            outcome = Outcome::Cancel;
        }
        if !matches!(outcome, Outcome::None) {
            self.draft = None;
        }
        outcome
    }
}
