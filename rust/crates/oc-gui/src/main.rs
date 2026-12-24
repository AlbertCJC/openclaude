//! OpenClaude native desktop (egui) — chat app plus the P4b settings and
//! schedules/memory panels. Engine in `oc-core`, bridge in `engine.rs`,
//! state in `app.rs` and per chat in `session.rs`, look in `theme.rs`, screens in `views.rs`, `sidebar.rs`
//! and `composer.rs`, settings forms in
//! `settings.rs` (validated by the pure `forms.rs`), panels in `panels.rs`,
//! headless-tested rules in `logic.rs`, native shell (tray, single-instance,
//! autostart) in `shell.rs` (docs/rust-desktop-plan.md).

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod changes_panel;
mod composer;
mod diff_view;
mod engine;
#[cfg(test)]
mod engine_tests;
mod forms;
mod logic;
mod onboarding;
mod panels;
mod review;
mod session;
mod settings;
mod shell;
mod shortcuts;
mod sidebar;
mod theme;
mod transcript;
mod views;

use eframe::egui;
use eframe::egui_wgpu::{wgpu::PowerPreference, WgpuSetup};

fn main() -> eframe::Result {
    let _ = oc_core::config::migrate_legacy_if_default();
    // Second launch focuses the running window instead of opening a twin.
    // On failure we proceed unguarded (best-effort; one instance is still
    // what the user gets in practice).
    let instance = single_instance::SingleInstance::new("dev.openclaude.app").ok();
    if instance.as_ref().is_some_and(|i| !i.is_single()) {
        shell::focus_existing();
        return Ok(());
    }
    let _instance = instance; // hold the lock for the process lifetime

    let mut options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1180.0, 780.0])
            .with_min_inner_size([760.0, 520.0])
            .with_title("OpenClaude"),
        ..Default::default()
    };
    // Text needs no fast graphics chip, and on a laptop a game may be using it.
    // `WGPU_POWER_PREF` still decides when it is set.
    if let WgpuSetup::CreateNew(setup) = &mut options.wgpu_options.wgpu_setup {
        setup.power_preference = PowerPreference::from_env().unwrap_or(PowerPreference::LowPower);
    }
    let result = eframe::run_native(
        "OpenClaude",
        options,
        Box::new(|cc| {
            shell::spawn_tray(cc.egui_ctx.clone());
            Ok(Box::new(app::App::new(cc)))
        }),
    );
    shell::stop_tray();
    result
}
