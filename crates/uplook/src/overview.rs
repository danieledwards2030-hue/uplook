//! The dashboard: what the dish is doing now and over the last few hours.

use crate::app::Shown;
use crate::charts::{Chart, GAP_MS, Range, Reduce};
use crate::events::local;
use crate::look::{AMBER, CRITICAL, DOWN, GOOD, MUTED, Metric, UP, tile};
use crate::sky::Sky;
use eframe::egui::{self, RichText};
use serde_json::Value;
use std::sync::Arc;
use uplook_core::telemetry::TelemetrySample;
use uplook_recorder::SkySnapshot;

pub const DOWNLOAD: Metric = Metric {
    name: "Download",
    unit: "Mbps",
    digits: 1,
    color: DOWN,
    of: |s| Some(s.downlink_bps / 1e6),
};
pub const UPLOAD: Metric = Metric {
    name: "Upload",
    unit: "Mbps",
    digits: 1,
    color: UP,
    of: |s| Some(s.uplink_bps / 1e6),
};
const LATENCY: Metric = Metric {
    name: "Latency",
    unit: "ms",
    digits: 0,
    color: DOWN,
    of: |s| s.latency_ms,
};
const POWER: Metric = Metric {
    name: "Power",
    unit: "W",
    digits: 0,
    color: AMBER,
    of: |s| Some(s.power_w),
};
const PINGS: Metric = Metric {
    name: "Ping success",
    unit: "%",
    digits: 1,
    color: GOOD,
    of: |s| Some((1.0 - s.drop_rate) * 100.0).filter(|percent| percent.is_finite()),
};
/// The dish gives one figure for this, not a history.
const OBSTRUCTED: Metric = Metric {
    name: "Obstructed",
    unit: "%",
    digits: 2,
    color: MUTED,
    of: |_| None,
};
const PING_WINDOW_MS: f64 = 60_000.0;

pub struct Overview {
    range: Range,
    detail: Option<Metric>,
    /// Hours back in the time-lapse, and the map drawn for them. None is live.
    past_sky: Option<(f64, Arc<Value>)>,
}

impl Default for Overview {
    fn default() -> Self {
        Self {
            range: Range::Quarter,
            detail: None,
            past_sky: None,
        }
    }
}

impl Overview {
    pub fn show(&mut self, ui: &mut egui::Ui, shown: &Shown, sky: &mut Result<Sky, String>) {
        let samples = &shown.samples[..];
        let newest = samples.last();
        ui.columns(6, |columns| {
            let tiles = [
                (DOWNLOAD, newest.and_then(DOWNLOAD.of)),
                (UPLOAD, newest.and_then(UPLOAD.of)),
                (LATENCY, newest.and_then(LATENCY.of)),
                (POWER, newest.and_then(POWER.of)),
                (PINGS, ping_success(samples)),
                (OBSTRUCTED, obstructed_percent(&shown.status)),
            ];
            for (ui, (metric, value)) in columns.iter_mut().zip(tiles) {
                if tile(ui, &metric, value, samples).clicked() {
                    self.detail = Some(metric);
                }
            }
        });
        ui.add_space(8.0);
        ui.columns(2, |columns| {
            let ui = &mut columns[0];
            ui.horizontal(|ui| self.range.pick(ui));
            let height = ((ui.available_height() - 90.0) / 3.0).max(80.0);
            let chart = Chart {
                title: "Throughput, Mbps",
                height,
                range: self.range,
                reduce: Reduce::Mean,
                lines: &[DOWNLOAD, UPLOAD],
                events: &[],
                gap_ms: GAP_MS,
                at_least: 0.0,
            };
            chart.show(ui, samples);
            let latency = Chart {
                title: "Latency, ms",
                reduce: Reduce::Max,
                lines: &[LATENCY],
                events: &shown.events,
                ..chart
            };
            latency.show(ui, samples);
            let power = Chart {
                title: "Power, W",
                lines: &[POWER],
                ..chart
            };
            power.show(ui, samples);
            let ui = &mut columns[1];
            ui.label(RichText::new("Sky view. Drag to turn, scroll to zoom").color(MUTED));
            self.time_lapse(ui, &shown.skies);
            let past = self.past_sky.as_ref().map(|(_, map)| map);
            match sky {
                Ok(sky) => sky.show(ui, past.or(shown.map.as_ref()), &shown.status),
                Err(error) => {
                    ui.label(RichText::new(error.as_str()).color(CRITICAL));
                }
            }
        });
        if let Some(metric) = self.detail
            && self.show_detail(ui.ctx(), &metric, shown)
        {
            self.detail = None;
        }
    }

    /// Steps back through the hourly copies of the map. The last stop is live.
    fn time_lapse(&mut self, ui: &mut egui::Ui, skies: &[SkySnapshot]) {
        if skies.is_empty() {
            self.past_sky = None;
            return;
        }
        let live = skies.len();
        let shown = self
            .past_sky
            .as_ref()
            .and_then(|(at, _)| skies.iter().position(|sky| sky.taken_ms == *at));
        let mut stop = shown.unwrap_or(live);
        ui.horizontal(|ui| {
            ui.spacing_mut().slider_width = (ui.available_width() - 130.0).max(100.0);
            ui.add(egui::Slider::new(&mut stop, 0..=live).show_value(false));
            match skies.get(stop) {
                Some(sky) => {
                    let at = local(sky.taken_ms).format("%a %b %-d, %H:%M");
                    ui.label(RichText::new(at.to_string()).color(AMBER));
                }
                None => {
                    ui.label(RichText::new("Live").color(GOOD));
                }
            }
        });
        if Some(stop) != shown {
            self.past_sky = skies
                .get(stop)
                .map(|sky| (sky.taken_ms, Arc::new(sky.map())));
        }
    }

    /// Returns whether it was closed.
    fn show_detail(&mut self, ctx: &egui::Context, metric: &Metric, shown: &Shown) -> bool {
        let modal = egui::Modal::new(egui::Id::unique("detail")).show(ctx, |ui| {
            ui.set_width(720.0);
            let mut closed = false;
            ui.horizontal(|ui| {
                ui.heading(metric.name);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    closed = ui.button("Close").clicked();
                });
            });
            if metric.name == OBSTRUCTED.name {
                obstruction_detail(ui, &shown.status);
                return closed;
            }
            ui.horizontal(|ui| self.range.pick(ui));
            let title = format!("{}, {}", metric.name, metric.unit);
            let chart = Chart {
                title: &title,
                height: 300.0,
                range: self.range,
                reduce: if metric.name == LATENCY.name {
                    Reduce::Max
                } else {
                    Reduce::Mean
                },
                lines: &[*metric],
                events: &shown.events,
                gap_ms: GAP_MS,
                at_least: 0.0,
            };
            chart.show(ui, &shown.samples);
            let mut values: Vec<f64> = self
                .range
                .within(&shown.samples)
                .iter()
                .filter_map(metric.of)
                .collect();
            values.sort_by(f64::total_cmp);
            if let (Some(lowest), Some(highest)) = (values.first(), values.last()) {
                let mean = values.iter().sum::<f64>() / values.len() as f64;
                let middle = values[values.len() / 2];
                ui.horizontal(|ui| {
                    for (label, value) in [
                        ("Lowest", *lowest),
                        ("Average", mean),
                        ("Typical", middle),
                        ("Highest", *highest),
                    ] {
                        ui.label(RichText::new(label).color(MUTED));
                        ui.label(format!("{value:.1} {}", metric.unit));
                        ui.add_space(12.0);
                    }
                });
            }
            closed
        });
        modal.inner || modal.should_close()
    }
}

/// Answered pings over the last minute held.
fn ping_success(samples: &[TelemetrySample]) -> Option<f64> {
    let from = samples.last()?.timestamp_ms - PING_WINDOW_MS;
    let recent = &samples[samples.partition_point(|s| s.timestamp_ms <= from)..];
    let rates: Vec<f64> = recent.iter().filter_map(PINGS.of).collect();
    (!rates.is_empty()).then(|| rates.iter().sum::<f64>() / rates.len() as f64)
}

/// proto3 omits a zero, so a status without the field means a clear sky.
fn obstructed_percent(status: &Value) -> Option<f64> {
    let fraction = &status["obstructionStats"]["fractionObstructed"];
    status
        .is_object()
        .then(|| fraction.as_f64().unwrap_or(0.0) * 100.0)
}

fn obstruction_detail(ui: &mut egui::Ui, status: &Value) {
    let Some(percent) = obstructed_percent(status) else {
        ui.label("Your dish has not reported this yet.");
        return;
    };
    ui.label(format!(
        "Something blocks {percent:.2}% of the sky your dish uses."
    ));
    if let Some(watched) = status["obstructionStats"]["validS"].as_f64() {
        let watched = crate::look::duration(watched);
        ui.label(RichText::new(format!("Measured over {watched} of watching.")).color(MUTED));
    }
}
