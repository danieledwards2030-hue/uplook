use crate::account::AccountFeed;
use crate::feed::{self, Shared, Source, now_ms};
use crate::selftest::{Failures, SelfTest};
use crate::sky::Sky;
use crate::tray::{self, Command, Tray};
use dishy_cloud::signin::{self, Outcome};
use dishy_core::telemetry::TelemetrySample;
use eframe::egui::{self, Color32, RichText, ViewportCommand};
use egui_plot::{Line, Plot, PlotPoints};
use serde_json::Value;
use std::path::PathBuf;
use std::sync::mpsc::Receiver;

const SURFACE: Color32 = Color32::from_rgb(12, 12, 12);
const RAISED: Color32 = Color32::from_rgb(30, 30, 30);
const MUTED: Color32 = Color32::from_rgb(124, 124, 124);
const DOWN: Color32 = Color32::from_rgb(91, 155, 255);
const UP: Color32 = Color32::from_rgb(74, 222, 128);
const AMBER: Color32 = Color32::from_rgb(224, 164, 34);
const CRITICAL: Color32 = Color32::from_rgb(244, 63, 94);
const CHART_MINUTES: f64 = 15.0;

pub struct App {
    pub shared: Shared,
    pub tray: Tray,
    pub hidden: bool,
    /// Frames drawn, so the self-test can tell hidden from merely unseen.
    pub painted: usize,
    sky: Result<Sky, String>,
    signing_in: Option<Receiver<Outcome>>,
    account: Option<AccountFeed>,
    account_error: Option<String>,
    source: Source,
    quitting: bool,
    test: Option<SelfTest>,
}

impl App {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        source: Source,
        test_folder: Option<PathBuf>,
        failures: Failures,
    ) -> Result<Self, String> {
        cc.egui_ctx.set_theme(egui::Theme::Dark);
        cc.egui_ctx.global_style_mut(|style| {
            style.visuals.panel_fill = Color32::BLACK;
            style.visuals.extreme_bg_color = SURFACE;
            style.visuals.widgets.noninteractive.bg_stroke.color = RAISED;
        });
        let ctx = cc.egui_ctx.clone();
        let wake = move || ctx.request_repaint();
        let gl = cc.gl.as_ref().ok_or("OpenGL is not available")?;
        Ok(Self {
            shared: feed::start(source, wake.clone()),
            tray: tray::start(wake),
            hidden: false,
            painted: 0,
            sky: Sky::new(gl),
            signing_in: None,
            account: None,
            account_error: None,
            source,
            quitting: false,
            test: test_folder.map(|folder| SelfTest::new(folder, failures)),
        })
    }

    pub fn sky_ready(&self) -> bool {
        self.sky.as_ref().is_ok_and(Sky::has_points)
    }

    pub fn open(&mut self, ctx: &egui::Context) {
        self.hidden = false;
        ctx.send_viewport_cmd_to(egui::ViewportId::ROOT, ViewportCommand::Visible(true));
        ctx.send_viewport_cmd_to(egui::ViewportId::ROOT, ViewportCommand::Focus);
    }

    pub fn quit(&mut self, ctx: &egui::Context) {
        self.quitting = true;
        ctx.send_viewport_cmd_to(egui::ViewportId::ROOT, ViewportCommand::Close);
    }

    /// The account's readings stand in for the samples, and for a dish that cannot be
    /// reached from here. Otherwise the dish's own are better.
    fn account_shown(&self) -> Option<&AccountFeed> {
        self.account
            .as_ref()
            .filter(|_| self.source == Source::Demo || self.shared.is_silent())
    }

    fn header(&mut self, ui: &mut egui::Ui) {
        let error = self.shared.read().error.clone();
        let through_starlink = self.account_shown().is_some();
        ui.horizontal(|ui| {
            ui.heading("Dishylink");
            let (color, text) = match self.source {
                _ if through_starlink => (UP, "Your dish, through Starlink"),
                Source::Demo => (AMBER, "Sample data. Sign in to see your own dish"),
                Source::Dish if error.is_none() => (UP, "Recording"),
                Source::Dish if self.account.is_some() => {
                    (AMBER, "Your dish stopped answering on this network")
                }
                Source::Dish => (
                    CRITICAL,
                    "Your dish can't be reached on this network. Sign in to see it anyway",
                ),
            };
            dot(ui, color);
            let label = ui.label(RichText::new(text).color(color));
            if let Some(error) = error {
                label.on_hover_text(error);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if self.signing_in.is_some() {
                    ui.spinner();
                } else if self.account.is_some() {
                    if ui.button("Sign out").clicked() {
                        self.account = None;
                    }
                } else if ui.button("Sign in to Starlink").clicked() {
                    self.account_error = None;
                    let ctx = ui.ctx().clone();
                    self.signing_in = Some(signin::start(move || ctx.request_repaint()));
                }
            });
        });
        if let Some(error) = &self.account_error {
            ui.label(RichText::new(error).color(CRITICAL));
        }
    }
}

fn time_since(at_ms: f64) -> String {
    let seconds = ((now_ms() - at_ms) / 1000.0).max(0.0);
    match seconds {
        ..60.0 => "just now".into(),
        ..7200.0 => format!("{:.0} min ago", (seconds / 60.0).floor()),
        ..172_800.0 => format!("{:.0} h ago", (seconds / 3600.0).floor()),
        _ => format!("{:.0} days ago", (seconds / 86_400.0).floor()),
    }
}

/// What the account adds to the dashboard, and when it was read.
fn account_bar(ui: &mut egui::Ui, account: &AccountFeed) {
    let overview = account.overview();
    let mut load = None;
    ui.horizontal_wrapped(|ui| {
        let chosen = overview.chosen;
        let name = |at: usize| {
            let reported = overview.reported_ms[at];
            let when = if reported > 0.0 {
                format!("reported {}", time_since(reported))
            } else {
                "has not reported".into()
            };
            format!("Dish {}, {when}", at + 1)
        };
        match overview.reported_ms.len() {
            0 => {}
            1 => {
                ui.label(name(0));
            }
            count => {
                ui.add_enabled_ui(!overview.loading, |ui| {
                    egui::ComboBox::from_id_salt("dish")
                        .width(210.0)
                        .selected_text(name(chosen))
                        .show_ui(ui, |ui| {
                            for at in 0..count {
                                if ui.selectable_label(at == chosen, name(at)).clicked() {
                                    load = Some(at);
                                }
                            }
                        });
                });
            }
        }
        let mut fact = |label: &str, value: Option<String>| {
            if let Some(value) = value {
                ui.label(RichText::new(label).color(MUTED));
                ui.label(value);
            }
        };
        fact(
            "Up",
            overview.uptime_s.map(|s| format!("{:.1} h", s / 3600.0)),
        );
        fact(
            "Signal quality",
            overview.signal_quality.map(|q| format!("{q:.2}")),
        );
        fact(
            "Data this cycle",
            overview.used_gb.map(|gb| format!("{gb:.1} GB")),
        );
        fact("Loaded", overview.loaded_ms.map(time_since));
        if overview.loading {
            ui.spinner();
            ui.label(RichText::new("Loading from Starlink").color(MUTED));
        } else if ui.button("Refresh").clicked() {
            load = Some(chosen);
        }
    });
    if let Some(error) = &overview.error {
        ui.label(RichText::new(error).color(CRITICAL));
    }
    drop(overview);
    if let Some(dish) = load {
        account.load(dish);
    }
    // Keeps the ages above true while nothing else is drawing.
    ui.ctx().request_repaint_after_secs(20.0);
}

/// The bundled fonts have no filled circle, so it is drawn.
fn dot(ui: &mut egui::Ui, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(8.0, 8.0), egui::Sense::hover());
    ui.painter().circle_filled(rect.center(), 3.5, color);
}

fn tile(ui: &mut egui::Ui, label: &str, value: Option<f64>, digits: usize, unit: &str) {
    egui::Frame::new()
        .fill(SURFACE)
        .corner_radius(8)
        .inner_margin(12)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new(label).color(MUTED));
            let text = value.map_or("—".into(), |value| format!("{value:.digits$}"));
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(text)
                        .size(26.0)
                        .strong()
                        .color(Color32::WHITE),
                );
                ui.label(RichText::new(unit).color(MUTED));
            });
        });
}

type Series<'a> = (&'a str, Color32, fn(&TelemetrySample) -> Option<f64>);

fn chart(
    ui: &mut egui::Ui,
    title: &str,
    height: f32,
    samples: &[TelemetrySample],
    lines: &[Series],
) {
    let now = samples.last().map_or(0.0, |s| s.timestamp_ms);
    let from = now - CHART_MINUTES * 60_000.0;
    let shown = &samples[samples.partition_point(|s| s.timestamp_ms < from)..];
    ui.horizontal(|ui| {
        ui.label(RichText::new(title).color(MUTED));
        for (name, color, _) in lines {
            dot(ui, *color);
            ui.label(RichText::new(*name).color(*color).small());
        }
    });
    Plot::new(title.to_owned())
        .height(height)
        .allow_drag(false)
        .allow_zoom(false)
        .allow_scroll(false)
        .allow_boxed_zoom(false)
        .include_x(-CHART_MINUTES)
        .include_x(0.0)
        .include_y(0.0)
        .show_background(false)
        .x_axis_formatter(|mark, _| match mark.value {
            v if v > -0.01 => "now".into(),
            v => format!("{:.0} min", v),
        })
        .show(ui, |plot| {
            for (name, color, value) in lines {
                let points: PlotPoints = shown
                    .iter()
                    // A reading that is missing breaks the line rather than reading zero.
                    .map(|s| {
                        [
                            (s.timestamp_ms - now) / 60_000.0,
                            value(s).unwrap_or(f64::NAN),
                        ]
                    })
                    .collect();
                plot.line(Line::new(*name, points).color(*color).width(1.4));
            }
        });
}

impl eframe::App for App {
    fn logic(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        while let Ok(command) = self.tray.commands.try_recv() {
            match command {
                Command::Open => self.open(ctx),
                Command::Quit => self.quit(ctx),
            }
        }
        // Without a tray icon there would be no way back, so closing quits.
        let closing = ctx.input(|input| input.viewport().close_requested());
        if closing && !self.quitting && self.tray.present && !self.hidden {
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
            ctx.send_viewport_cmd(ViewportCommand::Visible(false));
            self.hidden = true;
        }
        if let Some(outcome) = self.signing_in.as_ref().and_then(|o| o.try_recv().ok()) {
            self.signing_in = None;
            match outcome {
                Ok(Some(session)) => {
                    let ctx = ctx.clone();
                    self.account = Some(AccountFeed::start(session, move || ctx.request_repaint()));
                }
                // The window was closed.
                Ok(None) => {}
                Err(error) => self.account_error = Some(error),
            }
        }
        if self
            .account
            .as_ref()
            .is_some_and(|account| account.overview().signed_out)
        {
            self.account = None;
            self.account_error = Some("Starlink did not accept the login. Sign in again.".into());
        }
        let minimized = ctx.input(|input| input.viewport().minimized == Some(true));
        if !self.hidden
            && !minimized
            && let Some(account) = self.account_shown()
        {
            ctx.request_repaint_after(account.keep_fresh());
        }
        if let Some(mut test) = self.test.take() {
            test.advance(self, ctx);
            self.test = Some(test);
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _: &mut eframe::Frame) {
        let shared = self
            .account_shown()
            .map_or(&self.shared, |account| &account.live)
            .clone();
        // Some systems keep asking for frames from a hidden window.
        if self.hidden {
            return;
        }
        self.painted += 1;
        let (samples, status, map) = {
            let live = shared.read();
            // A chart's worth, so a six-hour buffer is not copied every frame.
            let from = live
                .samples
                .len()
                .saturating_sub((CHART_MINUTES * 60.0) as usize + 1);
            let samples = live.samples[from..].to_vec();
            (samples, live.status.clone(), live.obstruction.clone())
        };
        egui::CentralPanel::default().show(ui, |ui| {
            self.header(ui);
            if let Some(account) = &self.account {
                account_bar(ui, account);
            }
            ui.add_space(8.0);
            let newest = samples.last();
            ui.columns(5, |columns| {
                let mbps = |bps: f64| bps / 1e6;
                tile(
                    &mut columns[0],
                    "Download",
                    newest.map(|s| mbps(s.downlink_bps)),
                    1,
                    "Mbps",
                );
                tile(
                    &mut columns[1],
                    "Upload",
                    newest.map(|s| mbps(s.uplink_bps)),
                    1,
                    "Mbps",
                );
                tile(
                    &mut columns[2],
                    "Latency",
                    newest.and_then(|s| s.latency_ms),
                    0,
                    "ms",
                );
                tile(&mut columns[3], "Power", newest.map(|s| s.power_w), 0, "W");
                tile(
                    &mut columns[4],
                    "Obstructed",
                    obstructed_percent(&status),
                    2,
                    "%",
                );
            });
            ui.add_space(8.0);
            ui.columns(2, |columns| {
                let ui = &mut columns[0];
                let height = ((ui.available_height() - 90.0) / 3.0).max(80.0);
                chart(
                    ui,
                    "Throughput, Mbps",
                    height,
                    &samples,
                    &[
                        ("Down", DOWN, |s| Some(s.downlink_bps / 1e6)),
                        ("Up", UP, |s| Some(s.uplink_bps / 1e6)),
                    ],
                );
                chart(
                    ui,
                    "Latency, ms",
                    height,
                    &samples,
                    &[("Dish", DOWN, |s| s.latency_ms)],
                );
                chart(
                    ui,
                    "Power, W",
                    height,
                    &samples,
                    &[("Draw", AMBER, |s| Some(s.power_w))],
                );
                let ui = &mut columns[1];
                ui.label(RichText::new("Sky view. Drag to turn, scroll to zoom").color(MUTED));
                match &mut self.sky {
                    Ok(sky) => sky.show(ui, map.as_ref(), &status),
                    Err(error) => {
                        ui.label(RichText::new(error.as_str()).color(CRITICAL));
                    }
                }
            });
        });
    }

    fn on_exit(&mut self, gl: Option<&eframe::glow::Context>) {
        if let (Some(gl), Ok(sky)) = (gl, &self.sky) {
            sky.destroy(gl);
        }
    }
}

/// proto3 omits a zero, so a status without the field means a clear sky.
fn obstructed_percent(status: &Value) -> Option<f64> {
    status.is_object().then(|| {
        status["obstructionStats"]["fractionObstructed"]
            .as_f64()
            .unwrap_or(0.0)
            * 100.0
    })
}
