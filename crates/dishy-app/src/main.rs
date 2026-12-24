#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]
//! Phase 0 prototype: closing to the tray while recording goes on, the 3D view, the
//! floating widget and the sign-in hand-over.

mod app;
mod feed;
mod selftest;
mod signin;
mod sky;
mod tray;

use eframe::egui;

const USAGE: &str = "dishy-app [--dish] [--self-test <folder>]

  --dish                poll your dish; without it, bundled samples are replayed
  --self-test <folder>  check the prototype's risky parts, save screenshots, exit";

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut source = feed::Source::Demo;
    let mut test_folder = None;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--dish" => source = feed::Source::Dish,
            "--self-test" => test_folder = Some(args.next().ok_or(USAGE)?.into()),
            _ => return Err(USAGE.into()),
        }
    }

    let icon = eframe::icon_data::from_png_bytes(include_bytes!("../../../assets/icon.png"))?;
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Dishylink")
            .with_app_id("dishylink-rs")
            .with_icon(icon)
            .with_inner_size([1080.0, 760.0])
            .with_min_inner_size([720.0, 520.0]),
        renderer: eframe::Renderer::Glow,
        depth_buffer: 24,
        ..Default::default()
    };
    let failures = selftest::Failures::default();
    let seen = failures.clone();
    eframe::run_native(
        "dishylink-rs",
        options,
        Box::new(move |cc| Ok(Box::new(app::App::new(cc, source, test_folder, seen)?))),
    )?;
    match failures.count() {
        0 => Ok(()),
        count => Err(format!("{count} self-test checks failed").into()),
    }
}
