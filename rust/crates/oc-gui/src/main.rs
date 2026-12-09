//! OpenClaude native desktop (egui) — P4a chat app. Engine in `oc-core`,
//! bridge in `engine.rs`, state in `app.rs`, rendering in `views.rs`,
//! headless-tested rules in `logic.rs` (docs/rust-desktop-plan.md).

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod engine;
mod logic;
mod views;

use eframe::egui;

fn main() -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1180.0, 780.0])
            .with_min_inner_size([760.0, 520.0])
            .with_title("OpenClaude"),
        ..Default::default()
    };
    eframe::run_native(
        "OpenClaude",
        options,
        Box::new(|cc| Ok(Box::new(app::App::new(cc)))),
    )
}
