#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod commands;
mod config;
mod hotkey;
mod icons;
mod indexer;
mod modules;
mod overlay;
mod settings;
mod surface;
mod win32;

use eframe::egui;

use crate::app::DarkcastApp;
use crate::config::Config;

fn main() -> eframe::Result<()> {
    let config = Config::load_or_create();

    // Reserve transparent canvas space for the 140px top drop path + 54px search pill
    // + dynamic results drawer + subtle horizontal spring overshoot margin.
    let canvas_width = config.general.window_width.max(680.0);
    let canvas_height = (config.general.window_height + 180.0).max(620.0);

    let mut viewport = egui::ViewportBuilder::default()
        .with_title("Darkcast")
        .with_inner_size([canvas_width, canvas_height])
        .with_decorations(false)
        .with_transparent(true)
        .with_has_shadow(false)
        .with_always_on_top()
        .with_resizable(false)
        .with_taskbar(false)
        .with_visible(false);

    if let Some(icon) = win32::load_app_viewport_icon() {
        viewport = viewport.with_icon(icon);
    }

    let options = eframe::NativeOptions {
        viewport,
        renderer: eframe::Renderer::Glow,
        ..Default::default()
    };

    eframe::run_native(
        "Darkcast",
        options,
        Box::new(move |cc| Ok(Box::new(DarkcastApp::new(cc, config)))),
    )
}
