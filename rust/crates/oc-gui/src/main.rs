//! P0 smoke test: the egui window compiles and opens. The real GUI is P4
//! (docs/rust-desktop-plan.md).

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use eframe::egui;

struct OpenClaudeApp;

impl eframe::App for OpenClaudeApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        egui::CentralPanel::default().show(ui, |ui| {
            ui.heading("OpenClaude");
            ui.label("Rust desktop smoke test — the real GUI lands in P4.");
        });
    }
}

fn main() -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([480.0, 320.0])
            .with_title("OpenClaude"),
        ..Default::default()
    };
    eframe::run_native(
        "OpenClaude",
        options,
        Box::new(|_cc| Ok(Box::new(OpenClaudeApp))),
    )
}
