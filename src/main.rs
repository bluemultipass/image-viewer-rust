mod app;
mod decode;
mod helper;
mod mp4;
mod scan;
mod thumbs;
mod video;
mod viewer;

use eframe::egui;

const HELP: &str = "\
Usage: image-viewer-rust [--cache] [FOLDER]

  --cache     Save thumbnails in ~/.cache/image-viewer-rust (up to 1 GB)
  --version   Show the version
  --help      Show this help";

fn main() -> eframe::Result {
    let (mut folder, mut cache) = (None, false);
    for arg in std::env::args_os().skip(1) {
        match arg.to_str() {
            Some("--cache") => cache = true,
            Some(helper::FLAG) => {
                let _ = helper::run();
                return Ok(());
            }
            Some("--version") => {
                println!("image-viewer-rust {}", env!("CARGO_PKG_VERSION"));
                return Ok(());
            }
            Some("--help" | "-h") => {
                println!("{HELP}");
                return Ok(());
            }
            Some(a) if a.starts_with('-') => {
                eprintln!("Unknown option: {a}\n\n{HELP}");
                std::process::exit(2);
            }
            _ => folder = Some(arg.into()),
        }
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
        Box::new(move |cc| Ok(Box::new(app::App::new(cc, folder, cache)))),
    )
}
