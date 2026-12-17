#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod channels;
mod dash_bridge;
mod mpv;
mod playlist;
mod security;
mod state;
mod vpn;
mod youtube;

use eframe::egui;

fn main() -> eframe::Result<()> {
    // Allow launching with local file paths or network URLs on the CLI:
    // e.g. `aeonflux-player [--portable] https://iptv-org.github.io/iptv/countries/jp.m3u`
    let initial_targets: Vec<String> = std::env::args()
        .skip(1)
        .filter(|arg| arg != "--portable" && !arg.starts_with("-psn_"))
        .collect();

    let native_options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("AeonFlux Player")
            .with_inner_size([1240.0, 760.0])
            .with_min_inner_size([720.0, 440.0])
            .with_drag_and_drop(true),
        renderer: eframe::Renderer::Glow,
        vsync: true,
        multisampling: 0,
        depth_buffer: 0,
        stencil_buffer: 0,
        ..Default::default()
    };

    eframe::run_native(
        "AeonFlux Player",
        native_options,
        Box::new(move |cc| match app::AeonFluxApp::new(cc, initial_targets) {
            Ok(app) => Ok(Box::new(app)),
            Err(err) => Err(err.into()),
        }),
    )
}
