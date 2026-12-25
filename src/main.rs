#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod commands;
mod config;
mod hotkey;
mod icons;
mod indexer;
mod modules;
mod settings;
mod surface;
mod win32;

use eframe::egui;

use crate::app::TinycastApp;
use crate::config::Config;

fn main() -> eframe::Result<()> {
    let config = Config::load_or_create();

    // Reserve transparent canvas space for the 140px top drop path + 54px search pill
    // + dynamic results drawer + subtle horizontal spring overshoot margin.
    let canvas_width = config.general.window_width.max(680.0);
    let canvas_height = (config.general.window_height + 180.0).max(620.0);

    let viewport = egui::ViewportBuilder::default()
        .with_title("tinycast-win")
        .with_inner_size([canvas_width, canvas_height])
        .with_decorations(false)
        .with_transparent(true)
        .with_has_shadow(false)
        .with_always_on_top()
        .with_resizable(false)
        .with_taskbar(false)
        .with_visible(false);

    let options = eframe::NativeOptions {
        viewport,
        renderer: eframe::Renderer::Glow,
        ..Default::default()
    };

    eframe::run_native(
        "tinycast-win",
        options,
        Box::new(move |cc| Ok(Box::new(TinycastApp::new(cc, config)))),
    )
}
