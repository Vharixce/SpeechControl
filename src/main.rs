// Geen consolevenster in de release-versie
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod agent;
mod api;
mod chat;
mod audio;
mod branding;
mod commands;
mod config;
mod detect;
mod direct;
mod engine;
mod history;
mod input;
mod ocr;
mod overlay;
mod panel;
mod plan;
mod realtime;
mod speech;
mod talk;
mod uia;
mod update;
mod ui;
mod vision;
mod wake;
mod win;

use std::sync::Arc;

fn main() -> eframe::Result {
    update::cleanup_from_args();
    if let Some(code) = update::apply_from_args() {
        std::process::exit(code);
    }
    win::set_dpi_aware();
    win::start_focus_tracker();
    overlay::start();
    history::load_saved();

    let shared = Arc::new(engine::Shared::default());
    let cfg = config::Config::load();
    let (history, warning) = chat::History::load();
    *shared.chat.lock().unwrap() = history;
    if let Some(warning) = warning {
        shared.log(warning);
    }
    *shared.cfg.write().unwrap() = cfg;
    let tx = engine::start(shared.clone());
    wake::start(shared.clone(), tx.clone());
    panel::start(shared.clone(), tx.clone());

    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_title(win::TITLE)
            // Leeg = niet het standaardplaatje van egui; ui.rs zet het icoon uit het .exe-bestand
            .with_icon(eframe::egui::IconData::default())
            .with_inner_size([780.0, 740.0])
            .with_min_inner_size([560.0, 400.0]),
        ..Default::default()
    };
    // eframe uses app_name for storage; the visible window title is set independently above.
    eframe::run_native(
        branding::STORAGE_APP_ID,
        options,
        Box::new(move |cc| Ok(Box::new(ui::App::new(cc, shared, tx)))),
    )
}
