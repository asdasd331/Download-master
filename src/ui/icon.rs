//! Window / taskbar icon. The artwork lives in `crate::icon_art` (shared with build.rs, which
//! embeds the same drawing as the exe's .ico).
use eframe::egui::IconData;

pub fn app_icon() -> IconData {
    const N: u32 = 256;
    IconData { rgba: crate::icon_art::render(N), width: N, height: N }
}
