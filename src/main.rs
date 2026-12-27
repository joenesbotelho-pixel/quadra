#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
use eframe::egui;
use quadra::session::{Session, default_data_dir};
use quadra::ui::{App, style};

fn main() -> eframe::Result {
    let session = match Session::open(default_data_dir(), None) {
        Ok(s) => s,
        Err(e) => {
            rfd::MessageDialog::new().set_level(rfd::MessageLevel::Error).set_title("Quadra").set_description(format!("{e:#}")).show();
            return Ok(());
        }
    };
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Quadra")
            .with_inner_size([1240.0, 820.0])
            .with_min_inner_size([980.0, 660.0])
            .with_icon(style::window_icon()),
        ..Default::default()
    };
    eframe::run_native(
        "Quadra",
        options,
        Box::new(|cc| {
            style::install(&cc.egui_ctx);
            let mut app = App::new(session);
            // Permite abrir com um .torrent ou magnet como argumento.
            if let Some(a) = std::env::args().nth(1) {
                app.open_input(&a);
            }
            Ok(Box::new(app))
        }),
    )
}
