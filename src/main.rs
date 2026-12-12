#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
mod engine;
mod manager;
mod model;
mod store;
mod icon_art;
mod ui;

use std::sync::Arc;

fn main() -> eframe::Result {
    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().expect("tokio runtime");
    let handle = rt.handle().clone();
    let opts = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_inner_size([1100.0, 680.0])
            .with_min_inner_size([760.0, 420.0])
            .with_title("Download Master")
            .with_icon(ui::icon::app_icon()),
        ..Default::default()
    };
    let result = eframe::run_native(
        "Download Master",
        opts,
        Box::new(move |cc| {
            let ctx = cc.egui_ctx.clone();
            let repaint: Arc<dyn Fn() + Send + Sync> = Arc::new(move || ctx.request_repaint());
            let mgr = manager::Manager::new(handle.clone(), repaint);
            Ok(Box::new(ui::App::new(mgr)))
        }),
    );
    // The runtime must outlive the GUI (the Manager's engine tasks run on it); it is
    // dropped only after `run_native` has returned and `on_exit` has saved state.
    rt.shutdown_timeout(std::time::Duration::from_secs(2));
    result
}
