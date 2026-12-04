//! Ferry: the window. All the server work happens in the `ferry` library.

#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod ui;

use eframe::egui;
use std::sync::Arc;

fn main() -> eframe::Result<()> {
    let icon = image::load_from_memory(include_bytes!("../assets/icon.png")).ok().map(|img| {
        let img = img.to_rgba8();
        let (width, height) = img.dimensions();
        Arc::new(egui::IconData { rgba: img.into_raw(), width, height })
    });

    let mut viewport = egui::ViewportBuilder::default()
        .with_title(format!("{} - FTP & SFTP server", ferry::APP_NAME))
        .with_app_id("ferry")
        .with_inner_size([1080.0, 720.0])
        .with_min_inner_size([860.0, 560.0]);
    if let Some(icon) = icon {
        viewport = viewport.with_icon(icon);
    }

    let options = eframe::NativeOptions { viewport, centered: true, ..Default::default() };
    eframe::run_native(ferry::APP_NAME, options, Box::new(|cc| Ok(Box::new(ui::FerryApp::new(cc)))))
}
