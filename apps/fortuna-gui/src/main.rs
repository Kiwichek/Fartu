mod app;

use app::FortunaApp;
use fortuna_core::load_settings;

fn main() -> eframe::Result<()> {
    let _ = fortuna_log::init(&fortuna_log::default_log_dir());
    let settings = load_settings().unwrap_or_default();

    let icon = eframe::icon_data::from_png_bytes(include_bytes!("../assets/fortuna.png"))
        .expect("embedded Fortuna icon must be a valid PNG");

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([980.0, 700.0])
            .with_min_inner_size([760.0, 540.0])
            .with_title("Fortuna")
            .with_icon(icon),
        ..Default::default()
    };

    eframe::run_native(
        "Fortuna",
        options,
        Box::new(move |ctx| Ok(Box::new(FortunaApp::new(settings, ctx.egui_ctx.clone())))),
    )
}
