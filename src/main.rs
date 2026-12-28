mod app;
mod decode;
mod scan;
mod thumbs;
mod video;
mod viewer;

use eframe::egui;

fn main() -> eframe::Result {
    let arg = std::env::args_os().nth(1);
    if arg.as_ref().is_some_and(|a| a == "--version") {
        println!("image-viewer-rust {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    let icon = eframe::icon_data::from_png_bytes(include_bytes!("../assets/icon.png"));
    let options = eframe::NativeOptions {
        renderer: eframe::Renderer::Glow,
        viewport: egui::ViewportBuilder::default()
            .with_app_id("image-viewer-rust")
            .with_inner_size([1200.0, 800.0])
            .with_maximized(true)
            .with_icon(icon.unwrap_or_default()),
        ..Default::default()
    };
    eframe::run_native(
        "Local Image Viewer",
        options,
        Box::new(move |cc| Ok(Box::new(app::App::new(cc, arg.map(Into::into))))),
    )
}
