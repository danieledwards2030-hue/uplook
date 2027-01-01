#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]
//! The desktop app: the dish's readings, its events and its owner's Starlink plan.

mod account;
mod activity;
mod alerts;
mod app;
mod charts;
mod debug_data;
mod demo;
mod device_prefs;
mod devices;
mod dish;
mod dish_settings_ui;
mod events;
mod export;
mod feed;
mod globe_map;
mod import_ui;
mod insights;
mod location;
mod login;
mod look;
mod macos_signin;
mod network;
mod overview;
mod plan;
mod router_settings_ui;
mod rules_ui;
mod satellite_icon;
mod satellites;
mod selftest;
mod settings;
mod setup_helper;
mod sky;
mod speedtest;
mod text;

use eframe::egui;
use std::process::ExitCode;
#[cfg(not(feature = "app-store"))]
use uplook_recorder::autostart;

#[cfg(not(feature = "app-store"))]
const USAGE: &str = "uplook [--dish] [--record] [--self-test <folder>] [--fake-starlink <port>]

  --dish                   poll your dish; without it, samples show until you sign in
  --record                 no window: keep history through your account, as the system
                           does in the background once you have signed in
  --self-test <folder>     check the riskiest parts, save a screenshot, exit
  --fake-starlink <port>   connect only to a local fake Starlink on 127.0.0.1:<port>";

#[cfg(all(feature = "app-store", not(target_os = "macos")))]
compile_error!("The `app-store` feature is supported on macOS only.");

#[cfg(feature = "app-store")]
const USAGE: &str = "uplook (no command-line options are accepted in the App Store build)";

fn main() -> Result<ExitCode, Box<dyn std::error::Error>> {
    #[allow(unused_mut)]
    let mut source = feed::Source::Demo;
    #[allow(unused_mut)]
    let mut test_folder = None;
    #[allow(unused_mut)]
    let mut fake_port: Option<u16> = None;
    #[cfg(not(feature = "app-store"))]
    {
        let mut args = std::env::args().skip(1);
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "--dish" => source = feed::Source::Dish,
                autostart::ARGUMENT => return Ok(uplook_recorder::run()?.into()),
                "--self-test" => test_folder = Some(args.next().ok_or(USAGE)?.into()),
                "--fake-starlink" => {
                    let raw = args.next().ok_or(USAGE)?;
                    let port: u16 = raw
                        .parse()
                        .map_err(|_| "--fake-starlink expects a numeric localhost port")?;
                    fake_port = Some(port);
                }
                _ => return Err(USAGE.into()),
            }
        }
        if test_folder.is_none() && fake_port.is_none() {
            uplook_recorder::carry_over()?;
        }
    }
    #[cfg(feature = "app-store")]
    {
        if std::env::args().nth(1).is_some() {
            return Err(USAGE.into());
        }
    }
    let icon = eframe::icon_data::from_png_bytes(include_bytes!("../../../assets/icon.png"))?;
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Uplook")
            .with_app_id("uplook")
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
        "uplook",
        options,
        Box::new(move |cc| {
            Ok(Box::new(app::App::new(
                cc,
                source,
                test_folder,
                fake_port,
                seen,
            )?))
        }),
    )?;
    match failures.count() {
        0 => Ok(ExitCode::SUCCESS),
        count => Err(format!("{count} self-test checks failed").into()),
    }
}
