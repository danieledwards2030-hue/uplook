//! Colours and the small pieces every page is made of.

use crate::feed::now_ms;
use eframe::egui::{self, Color32, RichText, Sense, Stroke};
use uplook_core::telemetry::TelemetrySample;

pub const SURFACE: Color32 = Color32::from_rgb(12, 12, 12);
pub const RAISED: Color32 = Color32::from_rgb(30, 30, 30);
pub const MUTED: Color32 = Color32::from_rgb(124, 124, 124);
pub const TEXT: Color32 = Color32::from_rgb(222, 222, 222);
pub const DOWN: Color32 = Color32::from_rgb(91, 155, 255);
pub const UP: Color32 = Color32::from_rgb(74, 222, 128);
pub const AMBER: Color32 = Color32::from_rgb(224, 164, 34);
pub const CRITICAL: Color32 = Color32::from_rgb(244, 63, 94);
pub const GOOD: Color32 = UP;

const SPARK_MS: f64 = 90_000.0;

/// The bundled fonts have no filled circle, so it is drawn.
pub fn dot(ui: &mut egui::Ui, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(8.0, 8.0), Sense::hover());
    ui.painter().circle_filled(rect.center(), 3.5, color);
}

pub fn card<R>(ui: &mut egui::Ui, title: &str, content: impl FnOnce(&mut egui::Ui) -> R) -> R {
    egui::Frame::new()
        .fill(SURFACE)
        .corner_radius(8)
        .inner_margin(14)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new(title).size(16.0).color(TEXT));
            ui.add_space(6.0);
            content(ui)
        })
        .inner
}

/// A label with its value at the far edge.
pub fn fact(ui: &mut egui::Ui, label: &str, value: &str, color: Color32) {
    ui.horizontal(|ui| {
        ui.label(RichText::new(label).color(MUTED));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.add(egui::Label::new(RichText::new(value).color(color)).truncate());
        });
    });
}

/// One reading of the dish, and how to show it.
#[derive(Clone, Copy)]
pub struct Metric {
    pub name: &'static str,
    pub unit: &'static str,
    pub digits: usize,
    pub color: Color32,
    pub of: fn(&TelemetrySample) -> Option<f64>,
}

pub fn tile(
    ui: &mut egui::Ui,
    metric: &Metric,
    value: Option<f64>,
    samples: &[TelemetrySample],
) -> egui::Response {
    let digits = metric.digits;
    let shown = egui::Frame::new()
        .fill(SURFACE)
        .corner_radius(8)
        .inner_margin(12)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new(metric.name).color(MUTED));
            ui.horizontal(|ui| {
                let text = value.map_or("—".into(), |value| format!("{value:.digits$}"));
                ui.label(
                    RichText::new(text)
                        .size(24.0)
                        .strong()
                        .color(Color32::WHITE),
                );
                ui.label(RichText::new(metric.unit).color(MUTED));
            });
            sparkline(ui, metric, samples);
        });
    let id = ui.scope_id().with(("tile", metric.name));
    let response = ui.interact(shown.response.rect, id, Sense::click());
    if response.hovered() {
        let edge = Stroke::new(1.0, metric.color.gamma_multiply(0.6));
        ui.painter()
            .rect_stroke(response.rect, 8, edge, egui::StrokeKind::Inside);
    }
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn sparkline(ui: &mut egui::Ui, metric: &Metric, samples: &[TelemetrySample]) {
    let size = egui::vec2(ui.available_width(), 22.0);
    let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
    let Some(newest) = samples.last().map(|s| s.timestamp_ms) else {
        return;
    };
    let from = newest - SPARK_MS;
    let shown = &samples[samples.partition_point(|s| s.timestamp_ms < from)..];
    let values = || shown.iter().filter_map(metric.of);
    let (low, high) = values().fold((f64::MAX, f64::MIN), |(low, high), value| {
        (low.min(value), high.max(value))
    });
    // A steady reading is drawn through the middle, not along an edge.
    let span = (high - low).max(1e-6);
    let place = |sample: &TelemetrySample| {
        let up = if high - low < 1e-6 {
            0.5
        } else {
            ((metric.of)(sample)? - low) / span
        };
        (metric.of)(sample)?;
        Some(egui::pos2(
            rect.left() + rect.width() * ((sample.timestamp_ms - from) / SPARK_MS) as f32,
            rect.bottom() - 1.0 - (rect.height() - 2.0) * up as f32,
        ))
    };
    let stroke = Stroke::new(1.2, metric.color);
    for pair in shown.windows(2) {
        if let (Some(a), Some(b)) = (place(&pair[0]), place(&pair[1])) {
            ui.painter().line_segment([a, b], stroke);
        }
    }
}

pub fn time_since(at_ms: f64) -> String {
    let seconds = ((now_ms() - at_ms) / 1000.0).max(0.0);
    match seconds {
        ..60.0 => "just now".into(),
        ..7200.0 => format!("{:.0} min ago", (seconds / 60.0).floor()),
        ..172_800.0 => format!("{:.0} h ago", (seconds / 3600.0).floor()),
        _ => format!("{:.0} days ago", (seconds / 86_400.0).floor()),
    }
}

/// The two largest units, as in "1d 0h", "11h 27m" or "4m 31s".
pub fn duration(seconds: f64) -> String {
    let whole = seconds.max(0.0) as u64;
    let (days, hours, minutes) = (whole / 86_400, whole / 3600 % 24, whole / 60 % 60);
    match (days, hours, minutes) {
        (0, 0, 0) if seconds < 10.0 => format!("{seconds:.1}s"),
        (0, 0, 0) => format!("{whole}s"),
        (0, 0, _) => format!("{minutes}m {}s", whole % 60),
        (0, _, _) => format!("{hours}h {minutes}m"),
        _ => format!("{days}d {hours}h"),
    }
}
