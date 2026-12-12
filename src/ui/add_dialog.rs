//! "Add downloads" window: many URLs (one per line), save folder, optional file name.
use super::theme;
use crate::manager::Manager;
use eframe::egui::{self, RichText};
use std::path::PathBuf;

#[derive(Default)]
pub struct AddDialog {
    pub open: bool,
    urls: String,
    dir: String,
    name: String,
    /// Errors from the last Add press (lines the Manager rejected).
    rejected: Vec<String>,
    focus_urls: bool,
}

/// One non-blank line of the URL box, validated.
#[derive(Debug, PartialEq)]
pub struct Line {
    pub number: usize,
    pub text: String,
    pub error: Option<&'static str>,
}

/// Splits the box into trimmed non-blank lines and validates each as an http(s) URL.
pub fn parse_lines(text: &str) -> Vec<Line> {
    text.lines()
        .enumerate()
        .filter_map(|(i, raw)| {
            let t = raw.trim();
            if t.is_empty() {
                return None;
            }
            Some(Line { number: i + 1, text: t.to_owned(), error: validate(t).err() })
        })
        .collect()
}

fn validate(s: &str) -> Result<(), &'static str> {
    if s.chars().any(char::is_whitespace) {
        return Err("contains spaces");
    }
    let url = url::Url::parse(s).map_err(|_| "not a valid URL")?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err("only http:// and https:// are supported");
    }
    if url.host_str().is_none_or(str::is_empty) {
        return Err("missing host");
    }
    Ok(())
}

/// True when the text contains at least one valid URL line (used for Ctrl+V).
pub fn has_url(text: &str) -> bool {
    parse_lines(text).iter().any(|l| l.error.is_none())
}

impl AddDialog {
    pub fn open_with(&mut self, text: &str, mgr: &Manager) {
        if !self.open {
            self.urls.clear();
            self.name.clear();
            self.rejected.clear();
            self.dir = mgr.settings.default_dir.display().to_string();
        }
        self.append(text);
        self.open = true;
        self.focus_urls = true;
    }

    /// Adds URL lines not already present in the box.
    pub fn append(&mut self, text: &str) {
        for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
            if !self.urls.lines().any(|l| l.trim() == line) {
                if !self.urls.is_empty() && !self.urls.ends_with('\n') {
                    self.urls.push('\n');
                }
                self.urls.push_str(line);
                self.urls.push('\n');
            }
        }
    }

    pub fn show(&mut self, ctx: &egui::Context, mgr: &mut Manager) {
        if !self.open {
            return;
        }
        let mut open = true;
        let mut close = false;
        egui::Window::new("Add downloads")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .pivot(egui::Align2::CENTER_CENTER)
            .default_pos(ctx.screen_rect().center())
            .show(ctx, |ui| {
                ui.set_width((ctx.screen_rect().width() - 80.0).clamp(320.0, 560.0));
                let lines = parse_lines(&self.urls);
                let valid = lines.iter().filter(|l| l.error.is_none()).count();
                let invalid: Vec<&Line> = lines.iter().filter(|l| l.error.is_some()).collect();

                ui.label("URLs (one per line):");
                let resp = egui::ScrollArea::vertical()
                    .max_height(180.0)
                    .show(ui, |ui| {
                        ui.add(
                            egui::TextEdit::multiline(&mut self.urls)
                                .desired_rows(6)
                                .desired_width(f32::INFINITY)
                                .hint_text("https://example.com/file.zip"),
                        )
                    })
                    .inner;
                if self.focus_urls {
                    resp.request_focus();
                    self.focus_urls = false;
                }

                if !invalid.is_empty() {
                    ui.add_space(2.0);
                    for l in invalid.iter().take(6) {
                        ui.label(
                            RichText::new(format!("⚠ Line {}: {} — {}", l.number, ellipsize(&l.text, 60), l.error.unwrap_or("")))
                                .color(theme::RED)
                                .small(),
                        );
                    }
                    if invalid.len() > 6 {
                        ui.label(RichText::new(format!("… and {} more invalid lines", invalid.len() - 6)).color(theme::RED).small());
                    }
                }
                for e in &self.rejected {
                    ui.label(RichText::new(format!("⚠ {e}")).color(theme::RED).small());
                }

                ui.add_space(6.0);
                egui::Grid::new("add_grid").num_columns(2).spacing([10.0, 8.0]).show(ui, |ui| {
                    ui.label("Save to:");
                    ui.horizontal(|ui| {
                        let w = ui.available_width() - 90.0;
                        ui.add(egui::TextEdit::singleline(&mut self.dir).desired_width(w.max(120.0)));
                        if ui.button("Browse…").clicked() {
                            let mut dlg = rfd::FileDialog::new();
                            let current = PathBuf::from(&self.dir);
                            if current.is_dir() {
                                dlg = dlg.set_directory(&current);
                            }
                            if let Some(p) = dlg.pick_folder() {
                                self.dir = p.display().to_string();
                            }
                        }
                    });
                    ui.end_row();

                    let single = lines.len() == 1;
                    ui.label("File name:");
                    ui.add_enabled(
                        single,
                        egui::TextEdit::singleline(&mut self.name)
                            .desired_width(f32::INFINITY)
                            .hint_text(if single { "automatic (optional)" } else { "only for a single URL" }),
                    );
                    ui.end_row();
                });

                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    let label = match valid {
                        0 => "Add".to_owned(),
                        1 => "Add 1 download".to_owned(),
                        n => format!("Add {n} downloads"),
                    };
                    let add = ui.add_enabled(valid > 0, theme::primary_button(label));
                    if add.clicked() && self.submit(&lines, mgr) {
                        close = true;
                    }
                    if ui.button("Cancel").clicked() {
                        close = true;
                    }
                    if !mgr.settings.auto_start {
                        ui.label(RichText::new("Auto start is off: downloads are added paused.").small().weak());
                    }
                });
            });
        if !open || close {
            self.open = false;
        }
    }

    /// Adds every valid line. Returns true when nothing is left to fix.
    fn submit(&mut self, lines: &[Line], mgr: &mut Manager) -> bool {
        let dir = Some(self.dir.trim()).filter(|d| !d.is_empty()).map(PathBuf::from);
        let name = Some(self.name.trim()).filter(|n| lines.len() == 1 && !n.is_empty()).map(str::to_owned);
        let mut left = String::new();
        self.rejected.clear();
        for l in lines {
            if l.error.is_some() {
                left.push_str(&l.text);
                left.push('\n');
            } else if mgr.add(&l.text, dir.clone(), name.clone()).is_none() {
                self.rejected.push(format!("{} — rejected by the download manager", ellipsize(&l.text, 60)));
                left.push_str(&l.text);
                left.push('\n');
            }
        }
        self.urls = left;
        self.name.clear();
        self.urls.is_empty()
    }
}

fn ellipsize(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_owned()
    } else {
        let mut t: String = s.chars().take(max - 1).collect();
        t.push('…');
        t
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_lines_skipping_blanks() {
        let lines = parse_lines("  https://a.com/x.zip \n\n\nftp://b.com/y\nnot a url\nhttp://c.org/\n   \n");
        assert_eq!(lines.len(), 4);
        assert_eq!(lines[0].text, "https://a.com/x.zip");
        assert_eq!(lines[0].number, 1);
        assert!(lines[0].error.is_none());
        assert_eq!(lines[1].number, 4);
        assert!(lines[1].error.is_some());
        assert!(lines[2].error.is_some());
        assert!(lines[3].error.is_none());
    }

    #[test]
    fn has_url_detects_any_valid_line() {
        assert!(has_url("hello\nhttps://example.com/a"));
        assert!(!has_url("hello world"));
        assert!(!has_url("mailto:me@example.com"));
        assert!(!has_url("http://"));
    }

    #[test]
    fn ellipsize_counts_chars() {
        assert_eq!(ellipsize("abc", 5), "abc");
        assert_eq!(ellipsize("abcdef", 4), "abc…");
        assert_eq!(ellipsize("ääääää", 3), "ää…");
    }
}
