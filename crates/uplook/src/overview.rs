//! Home view: compact status strip, 6 KPI tiles, 3 summary cards (Dish, Data this
//! cycle, Speed test), Telemetry charts, and Sky view.

use crate::app::Shown;
use crate::charts::{Chart, GAP_MS, Range, Reduce};
use crate::events::local;
use crate::look::{
    Metric, amber, card_header, critical, dot, down, duration, good, kpi_box, m3_slider, muted,
    outlined_button, refresh_button, sample_data_note, signal_quality_label, status_text, surface,
    surface_alt, text, text_button, tile, time_since, up,
};
use crate::plan::gb;
use crate::sky::Sky;
use crate::speedtest::SpeedTestSummary;
use chrono::{DateTime, NaiveDate};
use eframe::egui::{self, CornerRadius, Margin, RichText, Sense};
use serde_json::Value;
use std::sync::Arc;
use uplook_cloud::{ServiceLine, number};
use uplook_core::alignment::alignment;
use uplook_core::telemetry::TelemetrySample;
use uplook_recorder::SkySnapshot;

pub const DOWNLOAD: Metric = Metric {
    name: "Download",
    unit: "Mbps",
    digits: 1,
    color: down,
    of: |s| Some(s.downlink_bps / 1e6),
};
pub const UPLOAD: Metric = Metric {
    name: "Upload",
    unit: "Mbps",
    digits: 1,
    color: up,
    of: |s| Some(s.uplink_bps / 1e6),
};
const LATENCY: Metric = Metric {
    name: "Latency",
    unit: "ms",
    digits: 0,
    color: down,
    of: |s| s.latency_ms,
};
const POWER: Metric = Metric {
    name: "Power",
    unit: "W",
    digits: 0,
    color: amber,
    of: |s| Some(s.power_w),
};
const PINGS: Metric = Metric {
    name: "Ping replies",
    unit: "%",
    digits: 1,
    color: good,
    of: |s| Some((1.0 - s.drop_rate) * 100.0).filter(|percent| percent.is_finite()),
};
const OBSTRUCTED: Metric = Metric {
    name: "Obstructed",
    unit: "%",
    digits: 2,
    color: critical,
    of: |_| None,
};
const PING_WINDOW_MS: f64 = 60_000.0;
const UNLIMITED_GB: f64 = 100_000.0;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum HomeAction {
    None,
    Refresh,
    OpenDish,
    OpenPlan,
    OpenSpeedTest,
    OpenSatellites,
}

pub struct HomeContext<'a> {
    pub signed_in: bool,
    pub demo_mode: bool,
    pub login_expired: bool,
    pub local_dish_mode: bool,
    pub local_dish_error: Option<&'a str>,
    pub account_shown: bool,
    pub dish_offline: bool,
    pub dish_quiet: bool,
    pub asleep_until: Option<&'a str>,
    pub asleep_stale: bool,
    pub restarting_since_ms: Option<f64>,
    pub internet_unreachable: bool,
    pub loaded_ms: Option<f64>,
    pub loading: bool,
    pub uptime_s: Option<f64>,
    pub signal_quality: Option<f64>,
    pub account_error: Option<&'a str>,
    pub account_error_detail: Option<&'a str>,
    pub plan: Option<&'a ServiceLine>,
    pub router_bypass: bool,
    pub speedtest: SpeedTestSummary,
}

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
    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        shown: &Shown,
        sky: &mut Result<Sky, String>,
        info: &HomeContext<'_>,
    ) -> HomeAction {
        let mut action = HomeAction::None;
        let samples = &shown.samples[..];
        let newest = samples.last();
        let wide = ui.available_width() >= 860.0;
        let stale = info.dish_quiet
            || info.dish_offline
            || info.asleep_until.is_some()
            || info.restarting_since_ms.is_some()
            || info.login_expired;

        egui::ScrollArea::vertical()
            .id_salt("home_scroll")
            .show(ui, |ui| {
                // Sample data / expired login / restarting / asleep / offline / quiet / local dish banners
                if info.login_expired {
                    action = expired_login_banner(ui, info.loaded_ms, action);
                    ui.add_space(10.0);
                } else if !info.signed_in && !info.local_dish_mode {
                    sample_data_note(ui);
                    ui.add_space(10.0);
                }

                if info.signed_in || (info.login_expired && info.loaded_ms.is_some()) {
                    action = status_strip(ui, info, stale, action);
                    ui.add_space(10.0);
                } else if info.local_dish_mode && !info.login_expired {
                    local_dish_banner(ui, info);
                    ui.add_space(10.0);
                }

                if let Some(started_ms) = info.restarting_since_ms
                    && !info.login_expired
                {
                    dish_restarting_banner(ui, started_ms);
                    ui.add_space(10.0);
                } else if let Some(wake) = info.asleep_until
                    && !info.login_expired
                {
                    dish_asleep_banner(ui, wake, info.asleep_stale);
                    ui.add_space(10.0);
                } else if info.dish_quiet && !info.login_expired {
                    quiet_dish_banner(ui, info.loaded_ms);
                    ui.add_space(10.0);
                } else if info.dish_offline && !info.login_expired {
                    dish_offline_banner(ui, info.loaded_ms);
                    ui.add_space(10.0);
                } else if info.internet_unreachable && !info.login_expired {
                    internet_banner(ui);
                    ui.add_space(10.0);
                }

                // 6 KPI tiles (6x1 when wide, 3x2 when narrow like 720x520)
                let tiles = [
                    (DOWNLOAD, newest.and_then(DOWNLOAD.of)),
                    (UPLOAD, newest.and_then(UPLOAD.of)),
                    (LATENCY, newest.and_then(LATENCY.of)),
                    (POWER, newest.and_then(POWER.of)),
                    (PINGS, ping_success(samples)),
                    (OBSTRUCTED, obstructed_percent(&shown.status)),
                ];
                if wide {
                    ui.scope(|ui| {
                        ui.spacing_mut().item_spacing.x = 10.0;
                        ui.columns(6, |columns| {
                            for (ui, (metric, value)) in columns.iter_mut().zip(tiles) {
                                if tile(ui, &metric, value, samples, stale).clicked() {
                                    self.detail = Some(metric);
                                }
                            }
                        });
                    });
                } else {
                    ui.scope(|ui| {
                        ui.spacing_mut().item_spacing = egui::vec2(10.0, 10.0);
                        ui.columns(3, |columns| {
                            for (ui, (metric, value)) in columns.iter_mut().zip(&tiles[..3]) {
                                if tile(ui, metric, *value, samples, stale).clicked() {
                                    self.detail = Some(*metric);
                                }
                            }
                        });
                        ui.add_space(8.0);
                        ui.columns(3, |columns| {
                            for (ui, (metric, value)) in columns.iter_mut().zip(&tiles[3..]) {
                                if tile(ui, metric, *value, samples, stale).clicked() {
                                    self.detail = Some(*metric);
                                }
                            }
                        });
                    });
                }

                ui.add_space(12.0);

                // 3 summary cards directly UNDER the tiles, ABOVE charts & sky view.
                if ui.available_width() >= 680.0 {
                    ui.scope(|ui| {
                        ui.spacing_mut().item_spacing.x = 10.0;
                        ui.columns(3, |cols| {
                            if dish_summary_card(&mut cols[0], &shown.status, stale) {
                                action = HomeAction::OpenDish;
                            }
                            if data_summary_card(&mut cols[1], info, info.login_expired) {
                                action = HomeAction::OpenPlan;
                            }
                            if speedtest_summary_card(&mut cols[2], info) {
                                action = HomeAction::OpenSpeedTest;
                            }
                        });
                    });
                } else {
                    if dish_summary_card(ui, &shown.status, stale) {
                        action = HomeAction::OpenDish;
                    }
                    ui.add_space(8.0);
                    if data_summary_card(ui, info, info.login_expired) {
                        action = HomeAction::OpenPlan;
                    }
                    ui.add_space(8.0);
                    if speedtest_summary_card(ui, info) {
                        action = HomeAction::OpenSpeedTest;
                    }
                }

                ui.add_space(12.0);

                // Telemetry charts & Sky view
                if wide {
                    let panel_height = (ui.available_height() - 4.0).clamp(320.0, 440.0);
                    ui.scope(|ui| {
                        ui.spacing_mut().item_spacing.x = 12.0;
                        ui.columns(2, |columns| {
                            self.show_telemetry_card(&mut columns[0], shown, panel_height, stale);
                            if self.show_sky_card(
                                &mut columns[1],
                                shown,
                                sky,
                                panel_height,
                                stale,
                                info.loaded_ms,
                                info.login_expired,
                            ) {
                                action = HomeAction::OpenSatellites;
                            }
                        });
                    });
                } else {
                    self.show_telemetry_card(ui, shown, 360.0, stale);
                    ui.add_space(12.0);
                    if self.show_sky_card(
                        ui,
                        shown,
                        sky,
                        320.0,
                        stale,
                        info.loaded_ms,
                        info.login_expired,
                    ) {
                        action = HomeAction::OpenSatellites;
                    }
                }
            });

        if let Some(metric) = self.detail
            && self.show_detail(ui.ctx(), &metric, shown)
        {
            self.detail = None;
        }
        action
    }

    fn show_telemetry_card(
        &mut self,
        ui: &mut egui::Ui,
        shown: &Shown,
        panel_height: f32,
        dimmed: bool,
    ) {
        let mut next_range = self.range;
        let range = self.range;
        let samples = &shown.samples[..];
        ui.allocate_ui(egui::vec2(ui.available_width(), panel_height), |ui| {
            card_header(
                ui,
                "Telemetry",
                |ui| next_range.pick(ui),
                |ui| {
                    let inner_h = ui.available_height();
                    ui.set_min_height(inner_h);
                    // Reserve space for 3 title rows, 3 X-axis rows, and gaps so nothing clips.
                    let height = ((inner_h - 144.0) / 3.0).max(58.0);
                    let chart = Chart {
                        title: "Throughput, Mbps",
                        height,
                        range,
                        reduce: Reduce::Mean,
                        lines: &[DOWNLOAD, UPLOAD],
                        events: &[],
                        gap_ms: GAP_MS,
                        at_least: 0.0,
                        dimmed,
                    };
                    chart.show(ui, samples);
                    ui.add_space(4.0);
                    let latency = Chart {
                        title: "Latency, ms",
                        reduce: Reduce::Max,
                        lines: &[LATENCY],
                        events: &shown.events,
                        ..chart
                    };
                    latency.show(ui, samples);
                    ui.add_space(4.0);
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
    }

    #[allow(clippy::too_many_arguments)]
    fn show_sky_card(
        &mut self,
        ui: &mut egui::Ui,
        shown: &Shown,
        sky: &mut Result<Sky, String>,
        panel_height: f32,
        dimmed: bool,
        loaded_ms: Option<f64>,
        login_expired: bool,
    ) -> bool {
        let can_reset = sky.as_ref().is_ok_and(Sky::is_moved);
        let mut reset = false;
        let mut open_satellites = false;
        ui.allocate_ui(egui::vec2(ui.available_width(), panel_height), |ui| {
            card_header(
                ui,
                "Sky view",
                |ui| {
                    ui.spacing_mut().item_spacing.x = 10.0;
                    for (label, color) in [
                        ("Clear", text()),
                        ("Partial", amber()),
                        ("Blocked", critical()),
                    ] {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 4.0;
                            dot(ui, color);
                            ui.label(RichText::new(label).color(muted()).size(11.5));
                        });
                    }
                    if can_reset && text_button(ui, "Reset view").clicked() {
                        reset = true;
                    }
                    if outlined_button(ui, "Satellites").clicked() {
                        open_satellites = true;
                    }
                },
                |ui| {
                    let inner_h = ui.available_height();
                    ui.set_min_height(inner_h);
                    self.time_lapse(ui, &shown.skies);
                    let past = self.past_sky.as_ref().map(|(_, map)| map);
                    let sky_height = (ui.available_height() - 26.0).max(180.0);
                    let map_to_show = past.or(shown.map.as_ref());
                    ui.allocate_ui(egui::vec2(ui.available_width(), sky_height), |ui| {
                        if map_to_show.is_none() && (login_expired || dimmed) {
                            ui.centered_and_justified(|ui| {
                                ui.label(
                                    RichText::new("No sky map received yet.")
                                        .color(muted())
                                        .size(12.5),
                                );
                            });
                        } else {
                            match sky {
                                Ok(sky) => {
                                    sky.show(ui, map_to_show, &shown.status);
                                }
                                Err(error) => {
                                    ui.label(RichText::new(error.as_str()).color(critical()));
                                }
                            }
                        }
                    });
                    ui.add_space(4.0);
                    let foot = if dimmed && map_to_show.is_some() {
                        loaded_ms.map_or("Last sky map  ·  Drag to orbit".to_owned(), |at| {
                            format!("Last sky map ({})  ·  Drag to orbit", time_since(at))
                        })
                    } else {
                        "Drag to orbit  ·  Scroll to zoom".into()
                    };
                    ui.label(RichText::new(foot).color(muted()).size(11.5));
                },
            );
        });
        if reset && let Ok(sky) = sky {
            sky.reset_view();
        }
        open_satellites
    }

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
            ui.label(RichText::new("Sky history").color(muted()).size(12.0))
                .on_hover_text("Scrub through hourly sky maps saved by the background recorder");
            let slider_w = (ui.available_width() - 120.0).max(80.0);
            m3_slider(ui, &mut stop, live, slider_w)
                .on_hover_text("Drag to view earlier hourly sky snapshots");
            match skies.get(stop) {
                Some(sky) => {
                    let at = local(sky.taken_ms).format("%b %-d, %H:%M");
                    ui.label(RichText::new(at.to_string()).color(amber()).size(12.0));
                }
                None => {
                    ui.label(RichText::new("Live").color(good()).size(12.0));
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

    fn show_detail(&mut self, ctx: &egui::Context, metric: &Metric, shown: &Shown) -> bool {
        let modal = egui::Modal::new(egui::Id::unique("detail")).show(ctx, |ui| {
            ui.set_width(700.0);
            let mut closed = false;
            ui.horizontal(|ui| {
                dot(ui, (metric.color)());
                ui.label(RichText::new(metric.name).size(18.0).strong().color(text()));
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
                height: 280.0,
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
                dimmed: false,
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
                        ("Lowest", *lowest, text()),
                        ("Average", mean, (metric.color)()),
                        ("Typical", middle, text()),
                        ("Highest", *highest, text()),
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

fn status_strip(
    ui: &mut egui::Ui,
    info: &HomeContext<'_>,
    stale: bool,
    mut action: HomeAction,
) -> HomeAction {
    const LIVE_WITHIN_MS: f64 = 20_000.0;
    let (sig_word, sig_color) = if stale {
        ("Unavailable", muted())
    } else {
        signal_quality_label(info.signal_quality)
    };

    egui::Frame::new()
        .fill(surface())
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::symmetric(14, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 14.0;
                let live = !stale
                    && info
                        .loaded_ms
                        .is_some_and(|at| crate::feed::now_ms() - at < LIVE_WITHIN_MS);
                if stale {
                    let age = info
                        .loaded_ms
                        .map_or("No readings received yet".to_owned(), |at| {
                            format!("Last readings {}", time_since(at))
                        });
                    status_text(ui, muted(), &age);
                } else if info.internet_unreachable {
                    let age = info
                        .loaded_ms
                        .map_or("Waiting for Starlink".to_owned(), |at| {
                            format!("Last readings {}", time_since(at))
                        });
                    status_text(ui, amber(), &age);
                } else if live {
                    status_text(ui, good(), "Live").on_hover_text(
                        "Read from your dish every five seconds while this window shows",
                    );
                } else if let Some(at) = info.loaded_ms {
                    status_text(ui, amber(), &format!("Read {}", time_since(at)));
                } else {
                    status_text(ui, muted(), "Connecting…");
                }

                // Never present last uptime as current when offline, quiet, or expired.
                if !stale && let Some(up) = info.uptime_s.filter(|&u| u > 0.0) {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        ui.label(RichText::new("Uptime").color(muted()).size(12.5));
                        ui.label(RichText::new(duration(up)).color(text()).size(12.5));
                    });
                }

                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    ui.label(RichText::new("Signal:").color(muted()).size(12.5));
                    ui.label(RichText::new(sig_word).color(sig_color).size(12.5));
                });

                if !stale && let Some(raw) = info.signal_quality {
                    egui::CollapsingHeader::new(RichText::new("Details").color(muted()).size(11.5))
                        .id_salt("home_status_details")
                        .default_open(false)
                        .show(ui, |ui| {
                            ui.label(
                                RichText::new(format!("Signal quality score: {raw:.2}"))
                                    .color(muted())
                                    .size(12.0),
                            );
                        });
                }

                if info.signed_in {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if info.loading {
                            ui.spinner();
                        } else if refresh_button(ui).clicked() {
                            action = HomeAction::Refresh;
                        }
                    });
                }
            });

            if let Some(err) = info.account_error
                && info.restarting_since_ms.is_none()
                && info.asleep_until.is_none()
                && !info.dish_quiet
                && !info.dish_offline
                && !info.internet_unreachable
                && !info.login_expired
            {
                ui.add_space(4.0);
                let resp = ui.label(RichText::new(err).color(amber()).size(12.0));
                if let Some(detail) = info.account_error_detail {
                    resp.on_hover_text(detail);
                }
            }
        });
    ui.ctx().request_repaint_after_secs(20.0);
    action
}

fn expired_login_banner(
    ui: &mut egui::Ui,
    loaded_ms: Option<f64>,
    action: HomeAction,
) -> HomeAction {
    let last = loaded_ms.map_or("No readings received yet.".to_owned(), |at| {
        format!("Showing last readings from {}.", time_since(at))
    });
    egui::Frame::new()
        .fill(amber().gamma_multiply(0.12))
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::symmetric(14, 10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(
                RichText::new("Your Starlink login expired")
                    .strong()
                    .color(amber())
                    .size(13.0),
            );
            ui.label(
                RichText::new(format!(
                    "Background recording has stopped. {last} Use Sign in again in the top bar to resume live readings and history."
                ))
                .color(text())
                .size(12.5),
            );
        });
    action
}

fn quiet_dish_banner(ui: &mut egui::Ui, loaded_ms: Option<f64>) {
    let last = loaded_ms.map_or("No readings received yet.".to_owned(), |at| {
        format!("Last readings {}.", time_since(at))
    });
    egui::Frame::new()
        .fill(surface_alt())
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::symmetric(14, 10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                dot(ui, amber());
                ui.label(
                    RichText::new("Off or not reporting")
                        .strong()
                        .color(text())
                        .size(13.0),
                );
            });
            ui.add_space(2.0);
            ui.label(
                RichText::new(format!(
                    "This dish has not reported to Starlink in over an hour, which is normal if it is switched off. Uplook will not send repeated offline alerts for it. {last}"
                ))
                .color(muted())
                .size(12.0),
            );
        });
}

fn dish_restarting_banner(ui: &mut egui::Ui, started_ms: f64) {
    egui::Frame::new()
        .fill(surface_alt())
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::symmetric(14, 10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                dot(ui, muted());
                ui.label(
                    RichText::new("Restarting")
                        .strong()
                        .color(text())
                        .size(13.0),
                );
            });
            ui.add_space(2.0);
            ui.label(
                RichText::new(format!(
                    "Reboot started {}. Uplook will show when it is back online. No offline alert will be sent unless it is still offline after 10 minutes.",
                    time_since(started_ms)
                ))
                .color(muted())
                .size(12.0),
            );
        });
}

fn dish_asleep_banner(ui: &mut egui::Ui, wake_label: &str, is_stale: bool) {
    let stale_note = if is_stale {
        " Saved sleep schedule may be out of date."
    } else {
        ""
    };
    egui::Frame::new()
        .fill(surface_alt())
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::symmetric(14, 10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                dot(ui, muted());
                ui.label(
                    RichText::new(format!("Asleep until {wake_label}"))
                        .strong()
                        .color(text())
                        .size(13.0),
                );
            });
            ui.add_space(2.0);
            ui.label(
                RichText::new(format!(
                    "Your dish is asleep on its schedule. Internet is off until it wakes.{stale_note}"
                ))
                .color(muted())
                .size(12.0),
            );
        });
}

fn dish_offline_banner(ui: &mut egui::Ui, loaded_ms: Option<f64>) {
    let last = loaded_ms.map_or("No readings received yet.".to_owned(), |at| {
        format!("Last reading {}.", time_since(at))
    });
    egui::Frame::new()
        .fill(critical().gamma_multiply(0.12))
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::symmetric(14, 10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(
                RichText::new("Dish offline")
                    .strong()
                    .color(critical())
                    .size(13.0),
            );
            ui.label(
                RichText::new(format!(
                    "Your dish did not answer three checks in a row through Starlink. {last}"
                ))
                .color(text())
                .size(12.5),
            );
        });
}

fn internet_banner(ui: &mut egui::Ui) {
    egui::Frame::new()
        .fill(amber().gamma_multiply(0.12))
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::symmetric(14, 10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(
                RichText::new("Can't reach Starlink")
                    .strong()
                    .color(amber())
                    .size(13.0),
            );
            ui.label(
                RichText::new(
                    "This computer cannot reach Starlink — check your internet connection. Your dish is not marked offline.",
                )
                .color(text())
                .size(12.5),
            );
        });
}

fn local_dish_banner(ui: &mut egui::Ui, info: &HomeContext<'_>) {
    let (color, title, body) = if info.account_shown {
        (
            amber(),
            "Dish unreachable locally — showing account data",
            "Uplook could not reach the dish directly on your home network, so it switched to Starlink's cloud readings.",
        )
    } else if let Some(err) = info.local_dish_error {
        (critical(), "Dish unreachable locally", err)
    } else {
        (
            good(),
            "Reading your dish directly on your home network",
            "Connected in local dish mode. Uplook polls your dish every five seconds and never contacts the router.",
        )
    };
    egui::Frame::new()
        .fill(color.gamma_multiply(0.10))
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::symmetric(14, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new(title).strong().color(color).size(12.5));
            ui.label(RichText::new(body).color(muted()).size(12.0));
        });
}

fn summary_card(
    ui: &mut egui::Ui,
    id: &'static str,
    title: &str,
    content: impl FnOnce(&mut egui::Ui),
) -> bool {
    let eid = ui.scope_id().with(("summary_card", id));
    let hovered = ui.ctx().pointer_hover_pos().is_some_and(|pos| {
        ui.ctx()
            .data(|d| d.get_temp::<egui::Rect>(eid))
            .is_some_and(|r| r.contains(pos))
    });
    let frame = egui::Frame::new()
        .fill(if hovered { surface_alt() } else { surface() })
        .corner_radius(CornerRadius::same(14))
        .inner_margin(Margin::symmetric(14, 12))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(RichText::new(title).size(13.5).strong().color(text()));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(RichText::new("Open").color(muted()).size(11.5));
                });
            });
            ui.add_space(6.0);
            content(ui);
        });
    let rect = frame.response.rect;
    ui.ctx().data_mut(|d| d.insert_temp(eid, rect));
    let resp = ui
        .interact(rect, eid, Sense::click())
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, title));
    resp.clicked()
}

fn dish_summary_card(ui: &mut egui::Ui, status: &Value, dimmed: bool) -> bool {
    summary_card(ui, "dish", "Dish", |ui| {
        if !status.is_object() {
            ui.label(RichText::new("—").color(muted()).size(13.5));
            ui.label(
                RichText::new("No readings received yet")
                    .color(muted())
                    .size(11.5),
            );
            return;
        }
        let aim = alignment(status);
        let (mut color, verdict) = if !aim.is_valid {
            (amber(), "Calibrating")
        } else if aim.is_aligned {
            (good(), "Aligned")
        } else {
            (critical(), "Needs adjustment")
        };
        if dimmed {
            color = muted().gamma_multiply(0.75);
        }
        status_text(ui, color, if dimmed { "Last reading" } else { verdict });
        let fw = status["deviceInfo"]["softwareVersion"]
            .as_str()
            .unwrap_or("—");
        ui.add_space(3.0);
        ui.label(
            RichText::new(format!("Tilt {:.1}°  ·  {fw}", aim.tilt_deg))
                .color(if dimmed {
                    muted().gamma_multiply(0.7)
                } else {
                    muted()
                })
                .size(11.5),
        );
    })
}

fn data_summary_card(ui: &mut egui::Ui, info: &HomeContext<'_>, dimmed: bool) -> bool {
    summary_card(ui, "data", "Data this cycle", |ui| {
        if !info.signed_in && !info.demo_mode && !info.login_expired {
            ui.label(RichText::new("Sample data").color(muted()).size(12.5));
            ui.label(
                RichText::new("Sign in to view billing cycle usage")
                    .color(muted())
                    .size(11.5),
            );
            return;
        }
        let Some(line) = info.plan else {
            let msg = if info.login_expired {
                "—"
            } else if info.loading {
                "Loading plan…"
            } else {
                "No plan reported"
            };
            ui.label(RichText::new(msg).color(muted()).size(12.5));
            if info.login_expired {
                ui.label(
                    RichText::new("Sign in again to view billing cycle usage")
                        .color(muted())
                        .size(11.5),
                );
            }
            return;
        };
        let usage = &line.usage;
        let Some(cycle) = usage["billingCyclesAnnotated"]
            .as_array()
            .and_then(|a| a.last())
        else {
            ui.label(
                RichText::new("No billing cycle yet")
                    .color(muted())
                    .size(12.5),
            );
            return;
        };
        let used = number(&cycle["totalAmountGB"]).unwrap_or(0.0);
        let limit = number(&usage["servicePlan"]["usageLimitGB"]);
        let allowance = match limit {
            Some(l) if l >= UNLIMITED_GB => "of unlimited".to_owned(),
            Some(l) if l > 0.0 => format!("of {}", gb(l)),
            _ => "used".to_owned(),
        };
        ui.label(
            RichText::new(format!("{} {allowance}", gb(used)))
                .color(if dimmed {
                    text().gamma_multiply(0.5)
                } else {
                    text()
                })
                .strong()
                .size(13.5),
        );
        let parse_d = |v: &Value| {
            let s = v.as_str()?;
            DateTime::parse_from_rfc3339(s)
                .map(|d| d.date_naive())
                .ok()
                .or_else(|| s.get(..10)?.parse::<NaiveDate>().ok())
        };
        if let (Some(s), Some(e)) = (parse_d(&cycle["startDate"]), parse_d(&cycle["endDate"])) {
            let note = if dimmed {
                format!(
                    "Last reading · {} – {}",
                    s.format("%b %-d"),
                    e.format("%b %-d")
                )
            } else {
                format!("{} – {}", s.format("%b %-d"), e.format("%b %-d"))
            };
            ui.label(RichText::new(note).color(muted()).size(11.5));
        }
        if !dimmed && let Some(ahead) = crate::insights::cycle_forecast(usage) {
            let color = if ahead.is_urgent() { amber() } else { muted() };
            ui.label(RichText::new(ahead.short()).color(color).size(11.5));
        }
    })
}

fn speedtest_summary_card(ui: &mut egui::Ui, info: &HomeContext<'_>) -> bool {
    summary_card(ui, "speedtest", "Speed test", |ui| {
        if info.login_expired {
            ui.label(
                RichText::new("Sign in again to run")
                    .color(muted())
                    .size(12.5),
            );
            ui.label(RichText::new("Login expired").color(muted()).size(11.5));
            return;
        }
        if !info.signed_in && !info.demo_mode {
            ui.label(RichText::new("Sign in to run").color(muted()).size(12.5));
            ui.label(
                RichText::new("Tests your Starlink router on demand")
                    .color(muted())
                    .size(11.5),
            );
            return;
        }
        if info.router_bypass {
            status_text(ui, amber(), "Bypass mode");
            ui.label(
                RichText::new("Unavailable while router is bypassed")
                    .color(muted())
                    .size(11.5),
            );
            return;
        }
        match &info.speedtest {
            SpeedTestSummary::Running {
                elapsed_s,
                down_typical,
                up_typical,
            } => {
                status_text(ui, down(), &format!("Running · {}", duration(*elapsed_s)));
                let line = match (down_typical, up_typical) {
                    (Some(d), Some(u)) => format!("{d:.1} down / {u:.1} up Mbps"),
                    _ => "Measuring throughput…".into(),
                };
                ui.label(RichText::new(line).color(muted()).size(11.5));
            }
            SpeedTestSummary::Done {
                completed_ms,
                down_typical,
                up_typical,
            } => {
                let d = down_typical.map_or("—".into(), |v| format!("{v:.1}"));
                let u = up_typical.map_or("—".into(), |v| format!("{v:.1}"));
                ui.label(
                    RichText::new(format!("{d} down / {u} up Mbps"))
                        .color(text())
                        .strong()
                        .size(13.0),
                );
                ui.label(
                    RichText::new(format!("Tested {}", time_since(*completed_ms)))
                        .color(muted())
                        .size(11.5),
                );
            }
            SpeedTestSummary::Failed => {
                status_text(ui, critical(), "Last test failed");
                ui.label(
                    RichText::new("Open to see details or retry")
                        .color(muted())
                        .size(11.5),
                );
            }
            SpeedTestSummary::Idle => {
                ui.label(RichText::new("Not run yet").color(muted()).size(12.5));
                ui.label(
                    RichText::new("On demand · uses a few hundred MB")
                        .color(muted())
                        .size(11.5),
                );
            }
        }
    })
}

fn ping_success(samples: &[TelemetrySample]) -> Option<f64> {
    let from = samples.last()?.timestamp_ms - PING_WINDOW_MS;
    let recent = &samples[samples.partition_point(|s| s.timestamp_ms <= from)..];
    let rates: Vec<f64> = recent.iter().filter_map(PINGS.of).collect();
    (!rates.is_empty()).then(|| rates.iter().sum::<f64>() / rates.len() as f64)
}

fn obstructed_percent(status: &Value) -> Option<f64> {
    let fraction = &status["obstructionStats"]["fractionObstructed"];
    status
        .is_object()
        .then(|| fraction.as_f64().unwrap_or(0.0) * 100.0)
}

fn obstruction_detail(ui: &mut egui::Ui, status: &Value) {
    let Some(percent) = obstructed_percent(status) else {
        ui.label(RichText::new("Your dish has not reported this yet.").color(muted()));
        return;
    };
    ui.label(
        RichText::new(format!(
            "Something blocks {percent:.2}% of the sky your dish uses."
        ))
        .size(14.5)
        .color(text()),
    );
    if let Some(watched) = status["obstructionStats"]["validS"].as_f64() {
        let watched = duration(watched);
        ui.add_space(4.0);
        ui.label(RichText::new(format!("Measured over {watched} of watching.")).color(muted()));
    }
}
