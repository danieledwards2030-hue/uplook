#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]
//! The desktop app: the dish's readings, its events and its owner's Starlink plan.

mod account;
mod app;
mod charts;
mod devices;
mod dish;
mod events;
mod feed;
mod history;
mod login;
mod look;
mod network;
mod overview;
mod plan;
mod selftest;
mod sky;
mod text;

use dishy_recorder::autostart;
use eframe::egui;
use std::process::ExitCode;

const USAGE: &str = "dishy-app [--dish] [--record] [--self-test <folder>]

  --dish                poll your dish; without it, samples show until you sign in
  --record              no window: keep history through your account, as the system
                        does in the background once you have signed in
  --self-test <folder>  check the riskiest parts, save a screenshot, exit";

fn main() -> Result<ExitCode, Box<dyn std::error::Error>> {
    let mut source = feed::Source::Demo;
    let mut test_folder = None;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--dish" => source = feed::Source::Dish,
            autostart::ARGUMENT => return Ok(dishy_recorder::run()?.into()),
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
        0 => Ok(ExitCode::SUCCESS),
        count => Err(format!("{count} self-test checks failed").into()),
    }
}
