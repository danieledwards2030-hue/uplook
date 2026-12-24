use crate::feed::{self, Shared, Source};
use crate::selftest::{Failures, SelfTest};
use crate::sky::Sky;
use crate::tray::{self, Command, Tray};
use dishy_cloud::{
    Session,
    signin::{self, Outcome},
};
use dishy_core::telemetry::TelemetrySample;
use eframe::egui::{self, Color32, RichText, ViewportCommand};
use egui_plot::{Line, Plot, PlotPoints};
use serde_json::Value;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Receiver;

const SURFACE: Color32 = Color32::from_rgb(12, 12, 12);
const RAISED: Color32 = Color32::from_rgb(30, 30, 30);
const MUTED: Color32 = Color32::from_rgb(124, 124, 124);
const DOWN: Color32 = Color32::from_rgb(91, 155, 255);
const UP: Color32 = Color32::from_rgb(74, 222, 128);
const AMBER: Color32 = Color32::from_rgb(224, 164, 34);
const CRITICAL: Color32 = Color32::from_rgb(244, 63, 94);
const CHART_MINUTES: f64 = 15.0;

#[derive(Default)]
pub struct Widget {
    pub open: bool,
    own_window: Arc<AtomicBool>,
}

impl Widget {
    pub fn has_own_window(&self) -> bool {
        self.own_window.load(Ordering::Relaxed)
    }

    /// The Windows throughput pill: frameless, always on top, draggable.
    fn show(&self, ctx: &egui::Context, shared: &Shared) {
        let (shared, own_window) = (shared.clone(), self.own_window.clone());
        let builder = egui::ViewportBuilder::default()
            .with_title("Dishylink widget")
            .with_inner_size([190.0, 30.0])
            .with_decorations(false)
            .with_resizable(false)
            .with_transparent(true)
            .with_taskbar(false)
            .with_has_shadow(false)
            .with_active(false)
            .with_always_on_top();
        let id = egui::ViewportId::from_hash_of("widget");
        ctx.show_viewport_deferred(id, builder, move |ui, class| {
            own_window.store(class == egui::ViewportClass::Deferred, Ordering::Relaxed);
            let newest = shared.read().samples.last().cloned();
            let pill = Color32::from_rgba_unmultiplied(20, 22, 26, 224);
            egui::Frame::new()
                .fill(pill)
                .corner_radius(6)
                .inner_margin(6)
                .show(ui, |ui| {
                    ui.horizontal_centered(|ui| {
                        rate(ui, 1.0, DOWN, newest.as_ref().map(|s| s.downlink_bps));
                        rate(ui, -1.0, UP, newest.as_ref().map(|s| s.uplink_bps));
                        ui.allocate_space(ui.available_size());
                    });
                });
            let whole = ui.interact(
                ui.max_rect(),
                ui.scope_id().with("drag"),
                egui::Sense::drag(),
            );
            if whole.drag_started() {
                ui.ctx().send_viewport_cmd(ViewportCommand::StartDrag);
            }
            ui.ctx().request_repaint_after_secs(1.0);
        });
    }
}

pub struct App {
    pub shared: Shared,
    pub tray: Tray,
    pub widget: Widget,
    pub hidden: bool,
    /// Frames drawn, so the self-test can tell hidden from merely unseen.
    pub painted: usize,
    sky: Result<Sky, String>,
    signing_in: Option<Receiver<Outcome>>,
    account: Option<Result<Session, String>>,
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
            widget: Widget::default(),
            hidden: false,
            painted: 0,
            sky: Sky::new(gl),
            signing_in: None,
            account: None,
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

    fn header(&mut self, ui: &mut egui::Ui, error: Option<&str>) {
        ui.horizontal(|ui| {
            ui.heading("Dishylink");
            match error {
                Some(error) => ui.label(RichText::new(error).color(CRITICAL)),
                None => {
                    dot(ui, UP);
                    ui.label(RichText::new("Recording").color(UP))
                }
            };
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.toggle_value(&mut self.widget.open, "Floating widget");
                if self.signing_in.is_some() {
                    ui.spinner();
                } else if ui.button("Sign in to Starlink").clicked() {
                    let ctx = ui.ctx().clone();
                    self.signing_in = Some(signin::start(move || ctx.request_repaint()));
                }
                match &self.account {
                    Some(Ok(session)) => {
                        let count = session.cookie_count();
                        ui.label(format!("Session received ({count} cookies)"));
                    }
                    Some(Err(error)) => {
                        ui.label(RichText::new(error).color(CRITICAL));
                    }
                    None => {}
                }
            });
        });
    }
}

/// The bundled fonts have no filled circle or arrows, so both are drawn.
fn dot(ui: &mut egui::Ui, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(8.0, 8.0), egui::Sense::hover());
    ui.painter().circle_filled(rect.center(), 3.5, color);
}

/// A rate behind an arrow, which points down for 1 and up for -1.
fn rate(ui: &mut egui::Ui, direction: f32, color: Color32, bps: Option<f64>) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(8.0, 12.0), egui::Sense::hover());
    let along = egui::vec2(0.0, 9.0 * direction);
    ui.painter().arrow(
        rect.center() - along / 2.0,
        along,
        egui::Stroke::new(1.5, color),
    );
    let text = bps.map_or("—".into(), |bps| format!("{:.1} Mbps", bps / 1e6));
    ui.label(
        RichText::new(text)
            .color(Color32::WHITE)
            .strong()
            .size(11.0),
    );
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
                Command::ToggleWidget => self.widget.open = !self.widget.open,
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
            if let Some(result) = outcome.transpose() {
                self.account = Some(result);
            }
        }
        if let Some(mut test) = self.test.take() {
            test.advance(self, ctx);
            self.test = Some(test);
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _: &mut eframe::Frame) {
        let shared = self.shared.clone();
        if self.widget.open {
            self.widget.show(ui.ctx(), &shared);
        }
        // Some systems keep asking for frames from a hidden window.
        if self.hidden {
            return;
        }
        self.painted += 1;
        let (samples, status, map, error) = {
            let live = shared.read();
            // A chart's worth, so a six-hour buffer is not copied every frame.
            let from = live
                .samples
                .len()
                .saturating_sub((CHART_MINUTES * 60.0) as usize + 1);
            let samples = live.samples[from..].to_vec();
            (
                samples,
                live.status.clone(),
                live.obstruction.clone(),
                live.error.clone(),
            )
        };
        egui::CentralPanel::default().show(ui, |ui| {
            self.header(ui, error.as_deref());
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

    /// Transparent, for the widget. The main window paints its own background.
    fn clear_color(&self, _: &egui::Visuals) -> [f32; 4] {
        [0.0; 4]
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
