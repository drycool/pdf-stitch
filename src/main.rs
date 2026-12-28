#![cfg_attr(windows, windows_subsystem = "windows")]

mod app;

use std::path::PathBuf;

use eframe::egui;

fn main() -> eframe::Result {
    // Файлы и папки можно передать аргументами: это удобно для «Открыть с
    // помощью…» из файлового менеджера и для скриншотов.
    let initial_paths: Vec<PathBuf> = std::env::args_os().skip(1).map(PathBuf::from).collect();
    let viewport = egui::ViewportBuilder::default()
        .with_inner_size([1200.0, 800.0])
        .with_min_inner_size([720.0, 480.0])
        .with_title("PDF Stitch");
    // В удалённых/сервисных сеансах Windows системный заголовок может
    // рисоваться пустой цветной полосой. Поэтому на Windows окно работает без
    // системной рамки, а заголовок и кнопки рисует само приложение.
    #[cfg(windows)]
    let viewport = viewport.with_decorations(false).with_visible(false);
    let options = eframe::NativeOptions {
        viewport,
        // На Windows рисование идёт через wgpu/DirectX: OpenGL 2.0+ есть не
        // на каждой машине (в частности, в удалённых и сервисных сессиях).
        #[cfg(windows)]
        renderer: eframe::Renderer::Wgpu,
        ..Default::default()
    };

    eframe::run_native(
        "PDF Stitch",
        options,
        Box::new(move |cc| Ok(Box::new(app::App::new(cc, initial_paths)))),
    )
}
