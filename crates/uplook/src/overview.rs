//! The dashboard: what the dish is doing now and over the last few hours.

use crate::app::Shown;
use crate::charts::{Chart, GAP_MS, Range, Reduce};
use crate::events::local;
use crate::look::{
    AMBER, CRITICAL, DOWN, GOOD, MUTED, Metric, TEXT, UP, card_header, dot, kpi_box, m3_slider,
    outlined_button, text_button, tile,
};
use crate::sky::Sky;
use eframe::egui::{self, Color32, RichText};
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
    color: CRITICAL,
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
        ui.scope(|ui| {
            ui.spacing_mut().item_spacing.x = 12.0;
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
        });

        ui.add_space(12.0);

        // Compute the exact remaining height so both bottom cards fit cleanly inside the window
        // without clipping their bottom rounded corners.
        let panel_height = ui.available_height().max(320.0);

        ui.scope(|ui| {
            ui.spacing_mut().item_spacing.x = 12.0;
            ui.columns(2, |columns| {
                let ui = &mut columns[0];
                let mut next_range = self.range;
                let range = self.range;
                ui.allocate_ui(egui::vec2(ui.available_width(), panel_height), |ui| {
                    card_header(
                        ui,
                        "Telemetry",
                        |ui| next_range.pick(ui),
                        |ui| {
                            let inner_h = ui.available_height();
                            ui.set_min_height(inner_h);
                            // Account for 3 chart titles, item spacing, and explicit gaps so the
                            // Telemetry card matches Sky obstruction's exact bottom edge.
                            let height = ((inner_h - 118.0) / 3.0).max(60.0);
                            let chart = Chart {
                                title: "Throughput, Mbps",
                                height,
                                range,
                                reduce: Reduce::Mean,
                                lines: &[DOWNLOAD, UPLOAD],
                                events: &[],
                                gap_ms: GAP_MS,
                                at_least: 0.0,
                            };
                            chart.show(ui, samples);
                            ui.add_space(6.0);
                            let latency = Chart {
                                title: "Latency, ms",
                                reduce: Reduce::Max,
                                lines: &[LATENCY],
                                events: &shown.events,
                                ..chart
                            };
                            latency.show(ui, samples);
                            ui.add_space(6.0);
                            let power = Chart {
                                title: "Power, W",
                                lines: &[POWER],
                                ..chart
                            };
                            power.show(ui, samples);
                        },
                    );
                });
                self.range = next_range;

                let ui = &mut columns[1];
                let can_reset = sky.as_ref().is_ok_and(Sky::is_moved);
                let mut reset = false;
                ui.allocate_ui(egui::vec2(ui.available_width(), panel_height), |ui| {
                    card_header(
                        ui,
                        "Sky obstruction",
                        |ui| {
                            ui.spacing_mut().item_spacing.x = 10.0;
                            for (label, color) in [
                                ("Clear", Color32::from_rgb(232, 234, 237)),
                                ("Partial", AMBER),
                                ("Blocked", CRITICAL),
                            ] {
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 4.0;
                                    dot(ui, color);
                                    ui.label(RichText::new(label).color(MUTED).size(11.5));
                                });
                            }
                            if can_reset && text_button(ui, "Reset view").clicked() {
                                reset = true;
                            }
                        },
                        |ui| {
                            let inner_h = ui.available_height();
                            ui.set_min_height(inner_h);
                            self.time_lapse(ui, &shown.skies);
                            let past = self.past_sky.as_ref().map(|(_, map)| map);
                            let sky_height = (ui.available_height() - 26.0).max(180.0);
                            ui.allocate_ui(egui::vec2(ui.available_width(), sky_height), |ui| {
                                match sky {
                                    Ok(sky) => {
                                        sky.show(ui, past.or(shown.map.as_ref()), &shown.status);
                                    }
                                    Err(error) => {
                                        ui.label(RichText::new(error.as_str()).color(CRITICAL));
                                    }
                                }
                            });
                            ui.add_space(4.0);
                            ui.label(
                                RichText::new("Drag to orbit  ·  Scroll to zoom")
                                    .color(MUTED)
                                    .size(11.5),
                            );
                        },
                    );
                });
                if reset && let Ok(sky) = sky {
                    sky.reset_view();
                }
            });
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
            ui.spacing_mut().item_spacing.x = 10.0;
            ui.label(RichText::new("Sky history").color(MUTED).size(12.0))
                .on_hover_text("Scrub through hourly sky maps saved by the background recorder");
            let slider_w = (ui.available_width() - 120.0).max(80.0);
            m3_slider(ui, &mut stop, live, slider_w)
                .on_hover_text("Drag to view earlier hourly sky snapshots");
            match skies.get(stop) {
                Some(sky) => {
                    let at = local(sky.taken_ms).format("%b %-d, %H:%M");
                    ui.label(RichText::new(at.to_string()).color(AMBER).size(12.0));
                }
                None => {
                    ui.label(RichText::new("Live").color(GOOD).size(12.0));
                }
            }
        });
        ui.add_space(6.0);
        if Some(stop) != shown {
            self.past_sky = skies
                .get(stop)
                .map(|sky| (sky.taken_ms, Arc::new(sky.map())));
        }
    }

    /// Returns whether it was closed.
    fn show_detail(&mut self, ctx: &egui::Context, metric: &Metric, shown: &Shown) -> bool {
        let modal = egui::Modal::new(egui::Id::unique("detail")).show(ctx, |ui| {
            ui.set_width(740.0);
            let mut closed = false;
            ui.horizontal(|ui| {
                dot(ui, metric.color);
                ui.label(RichText::new(metric.name).size(18.0).strong().color(TEXT));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    closed = outlined_button(ui, "Close").clicked();
                });
            });
            ui.add_space(10.0);
            if metric.name == OBSTRUCTED.name {
                obstruction_detail(ui, &shown.status);
                return closed;
            }
            ui.horizontal(|ui| self.range.pick(ui));
            ui.add_space(8.0);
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
            ui.add_space(12.0);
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
                ui.columns(4, |columns| {
                    let stats = [
                        ("Lowest", *lowest, TEXT),
                        ("Average", mean, metric.color),
                        ("Typical", middle, TEXT),
                        ("Highest", *highest, Color32::WHITE),
                    ];
                    for (col, (label, val, color)) in columns.iter_mut().zip(stats) {
                        kpi_box(col, label, &format!("{val:.1} {}", metric.unit), color);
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
        ui.label(RichText::new("Your dish has not reported this yet.").color(MUTED));
        return;
    };
    ui.label(
        RichText::new(format!(
            "Something blocks {percent:.2}% of the sky your dish uses."
        ))
        .size(14.5)
        .color(TEXT),
    );
    if let Some(watched) = status["obstructionStats"]["validS"].as_f64() {
        let watched = crate::look::duration(watched);
        ui.add_space(4.0);
        ui.label(RichText::new(format!("Measured over {watched} of watching.")).color(MUTED));
    }
}
