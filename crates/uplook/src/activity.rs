//! Unified Activity page: active alerts (always shown), past events & outages,
//! and recorded history (energy, data, latency) under one shared time range picker.

use crate::app::Shown;
use crate::charts::{BarSeries, ChartMarker, bar_chart_with_markers};
use crate::events::{alerts, row as event_row};
use crate::feed::now_ms;
use crate::look::{
    amber, card, card_header, critical, down, good, kpi_box, muted, outline, outlined_button,
    sample_data_note, segmented_control, text, up,
};
use crate::plan::gb;
use chrono::{DateTime, Local};
use eframe::egui::{self, Color32, RichText, Stroke};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};
use uplook_core::alert_definitions::AlertSource;
use uplook_core::energy_buckets::MonthBucket;
use uplook_core::energy_summary::{EnergySummary, Range, summarize_energy};
use uplook_core::latency_buckets::LatencyMonthBucket;
use uplook_core::latency_summary::{GradeColor, LatencySummary, percentile, summarize_latency};
use uplook_core::telemetry::{EventKind, OutageEvent, outage_event_kind};
use uplook_recorder::energy_prefs::{DishEnergyPrefs, format_cost};
use uplook_recorder::{FirmwareEntry, Store};

/// Reads the disk only. The recorder adds to it every five minutes.
const LOAD_EVERY: Duration = Duration::from_secs(60);
const INITIAL_EVENTS: usize = 5;

const RANGES: [(Range, &str); 5] = [
    (Range::SixHours, "Last 6 hours"),
    (Range::Today, "Today so far"),
    (Range::Days, "Daily, last 14 days"),
    (Range::Weeks, "Weekly, last 12 weeks"),
    (Range::Months, "Monthly, this year"),
];

struct Loaded {
    dish: String,
    energy: EnergySummary,
    latency: LatencySummary,
    archived_months: Vec<(MonthBucket, LatencyMonthBucket)>,
    firmware: Vec<FirmwareEntry>,
    energy_prefs: DishEnergyPrefs,
}

pub struct Activity {
    range: Range,
    show_all_events: bool,
    folder: Option<PathBuf>,
    loading: Option<Receiver<Result<Loaded, String>>>,
    asked: Option<(Instant, Range, String, PathBuf)>,
    shown: Option<Result<Loaded, String>>,
    pattern: crate::insights::PatternCard,
    health_report: crate::export::HealthReportModal,
}

impl Default for Activity {
    fn default() -> Self {
        Self {
            range: Range::Today,
            show_all_events: false,
            folder: uplook_recorder::folder().ok(),
            loading: None,
            asked: None,
            shown: None,
            pattern: crate::insights::PatternCard::default(),
            health_report: crate::export::HealthReportModal::default(),
        }
    }
}

impl Activity {
    pub fn reset(&mut self) {
        self.loading = None;
        self.asked = None;
        self.shown = None;
        self.pattern.reset();
    }
}

fn load(folder: &Path, dish: String, range: Range) -> Result<Loaded, String> {
    let why = |error| format!("Your history could not be read: {error}");
    let store = Store::open_readonly(folder).map_err(why)?;
    let now = now_ms() as i64;
    let bounds = range.bounds(now);
    let (energy, latency) = store
        .minutes(&dish, bounds.start_sec, bounds.end_sec)
        .map_err(why)?;
    let archived_months = if range == Range::Months {
        let (em, lm) = store.months(&dish).map_err(why)?;
        em.into_iter().zip(lm).collect()
    } else {
        Vec::new()
    };
    let firmware = store.firmware_history(&dish).unwrap_or_default();
    let energy_prefs = uplook_recorder::energy_prefs::load(folder)
        .dishes
        .remove(&dish)
        .unwrap_or_default();
    Ok(Loaded {
        dish,
        energy: summarize_energy(&energy, range, now),
        latency: summarize_latency(&latency, range, now),
        archived_months,
        firmware,
        energy_prefs,
    })
}

impl Activity {
    #[allow(clippy::too_many_arguments)]
    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        shown: &Shown,
        dish: Option<&str>,
        dish_name: Option<&str>,
        signed_in: bool,
        login_expired: bool,
        last_read_ms: Option<f64>,
        fake_mode: bool,
        folder_override: Option<&Path>,
    ) {
        let now = now_ms() as i64;
        let bounds = self.range.bounds(now);
        let start_ms = bounds.start_sec as f64 * 1000.0;
        let end_ms = bounds.end_sec as f64 * 1000.0;

        let active_folder = folder_override
            .map(Path::to_path_buf)
            .or_else(|| self.folder.clone());
        if !fake_mode
            && let Some(folder) = &active_folder
            && let Some(dish_id) = dish
        {
            self.keep_loaded(ui.ctx(), folder, dish_id);
        }

        egui::ScrollArea::vertical().show(ui, |ui| {
            if login_expired {
                let last = last_read_ms.map_or("No readings received yet.".to_owned(), |at| {
                    format!("Showing last readings from {}.", crate::look::time_since(at))
                });
                egui::Frame::new()
                    .fill(amber().gamma_multiply(0.12))
                    .corner_radius(egui::CornerRadius::same(12))
                    .inner_margin(egui::Margin::symmetric(14, 10))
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
                                "Background recording has stopped. {last} Use Sign in again in the top bar to reconnect."
                            ))
                            .color(text())
                            .size(12.5),
                        );
                    });
                ui.add_space(10.0);
            } else if !signed_in {
                sample_data_note(ui);
                ui.add_space(10.0);
            }

            // Active alerts ALWAYS show regardless of selected range.
            ui.scope(|ui| {
                if login_expired {
                    ui.set_opacity(0.6);
                }
                card(ui, "Active alerts", |ui| {
                    if login_expired && !shown.status.is_object() {
                        ui.label(RichText::new("No readings received yet.").color(muted()));
                    } else {
                        alerts(ui, &shown.status, AlertSource::Dish);
                    }
                });
            });
            ui.add_space(12.0);

            // One shared time range picker for past events & charts.
            ui.horizontal_wrapped(|ui| {
                segmented_control(ui, &mut self.range, &RANGES);
                if !fake_mode
                    && let (Some(folder), Some(dish_id)) = (&active_folder, dish)
                    && outlined_button(ui, "Monthly health report").clicked()
                {
                    let label = dish_name.unwrap_or("Starlink Dish").to_owned();
                    self.health_report
                        .open(folder.clone(), dish_id.to_owned(), label);
                }
            });
            ui.add_space(10.0);

            // Filtered events & outages (5 latest + Show all / Show fewer).
            let mut filtered: Vec<&OutageEvent> = shown
                .events
                .iter()
                .filter(|e| e.start_ms >= start_ms && e.start_ms <= end_ms)
                .collect();
            filtered.sort_by(|a, b| b.start_ms.total_cmp(&a.start_ms));

            let show_all = self.show_all_events;
            let mut toggle_events = false;
            card_header(
                ui,
                "Events and outages",
                |ui| {
                    if filtered.len() > INITIAL_EVENTS {
                        let label = if show_all {
                            "Show fewer".to_owned()
                        } else {
                            format!("Show all ({})", filtered.len())
                        };
                        if outlined_button(ui, &label).clicked() {
                            toggle_events = true;
                        }
                    }
                },
                |ui| {
                    events_list(ui, &filtered, show_all);
                },
            );
            if toggle_events {
                self.show_all_events = !self.show_all_events;
            }

            ui.add_space(12.0);

            // Recorded history section
            if fake_mode {
                card(ui, "Recorded history", |ui| {
                    ui.label(RichText::new("Nothing was recorded in this time.").color(muted()));
                });
            } else if let Some(dish_id) = dish {
                self.pattern.show(ui, dish_id, active_folder.as_deref());
                ui.add_space(12.0);
                match &self.shown {
                    None => {
                        card(ui, "Recorded history", |ui| {
                            ui.spinner();
                        });
                    }
                    Some(Err(error)) => {
                        card(ui, "Recorded history", |ui| {
                            ui.label(RichText::new(error).color(critical()));
                        });
                    }
                    Some(Ok(loaded)) if loaded.dish == dish_id => figures(ui, loaded),
                    Some(Ok(_)) => {
                        card(ui, "Recorded history", |ui| {
                            ui.spinner();
                        });
                    }
                }
            } else {
                card(ui, "Recorded history", |ui| {
                    let msg = if login_expired {
                        "Background recording has stopped. Sign in again from the top bar to resume recording."
                    } else {
                        "Sign in from the top bar to record energy, data usage, and latency \
                         over hours, days, weeks, and months in the background."
                    };
                    ui.label(RichText::new(msg).color(muted()).size(13.0));
                });
            }
        });
        self.health_report.show(ui.ctx());
    }

    fn keep_loaded(&mut self, ctx: &egui::Context, folder: &Path, dish: &str) {
        if let Some(loaded) = self.loading.as_ref().and_then(|l| l.try_recv().ok()) {
            self.loading = None;
            self.shown = Some(loaded);
        }
        let current = self.asked.as_ref().is_some_and(|(at, range, asked, f)| {
            at.elapsed() < LOAD_EVERY && *range == self.range && asked == dish && f == folder
        });
        if self.loading.is_none() && !current {
            let (send, loading) = channel();
            let (folder, range) = (folder.to_owned(), self.range);
            let (dish, ctx) = (dish.to_owned(), ctx.clone());
            self.asked = Some((Instant::now(), range, dish.clone(), folder.clone()));
            std::thread::spawn(move || {
                let _ = send.send(load(&folder, dish, range));
                ctx.request_repaint();
            });
            self.loading = Some(loading);
        }
        ctx.request_repaint_after(LOAD_EVERY);
    }
}

fn events_list(ui: &mut egui::Ui, events: &[&OutageEvent], show_all: bool) {
    if events.is_empty() {
        ui.label(RichText::new("No events or outages in this time range.").color(muted()));
        return;
    }
    let is_real_outage = |e: &OutageEvent| {
        outage_event_kind(&e.cause) == EventKind::Outage
            && uplook_core::telemetry::canonical_cause(&e.cause) != "SLEEPING"
    };
    let outages = events.iter().filter(|e| is_real_outage(e)).count();
    let lost = events
        .iter()
        .filter(|e| is_real_outage(e))
        .map(|e| e.duration_ms)
        .sum::<f64>()
        / 1000.0;
    let noun = if outages == 1 { "outage" } else { "outages" };
    ui.label(
        RichText::new(format!(
            "{outages} {noun} lasting {} in this range. Older ones are missing where nothing \
             was recording.",
            crate::look::duration(lost)
        ))
        .color(muted())
        .size(12.5),
    );
    ui.add_space(8.0);
    let shown_slice = if show_all {
        events
    } else {
        &events[..events.len().min(INITIAL_EVENTS)]
    };
    for (idx, event) in shown_slice.iter().enumerate() {
        if idx > 0 {
            let rect = ui.available_rect_before_wrap();
            ui.painter().hline(
                rect.x_range(),
                rect.top(),
                Stroke::new(1.0, outline().gamma_multiply(0.35)),
            );
            ui.add_space(6.0);
        }
        event_row(ui, event);
        ui.add_space(6.0);
    }
}

fn firmware_markers(loaded: &Loaded) -> Vec<ChartMarker> {
    let times: Vec<i64> = loaded.energy.buckets.iter().map(|b| b.t).collect();
    if times.is_empty() {
        return Vec::new();
    }
    let range_bounds = loaded.energy.range.bounds(now_ms() as i64);
    let start_ms = range_bounds.start_sec * 1000;
    let end_ms = range_bounds.end_sec * 1000;
    let mut markers = Vec::new();
    for kind in ["dish", "router"] {
        let mut seen_first = false;
        let label_kind = if kind == "router" { "Router" } else { "Dish" };
        for entry in loaded.firmware.iter().filter(|e| e.kind == kind) {
            if !seen_first {
                seen_first = true;
                continue;
            }
            if entry.at_ms < start_ms || entry.at_ms > end_ms {
                continue;
            }
            let at_sec = entry.at_ms / 1000;
            let idx = times.partition_point(|&t| t <= at_sec).saturating_sub(1);
            markers.push(ChartMarker {
                index: idx,
                label: format!("{label_kind} firmware: {}", entry.version),
            });
        }
    }
    markers
}

fn figures(ui: &mut egui::Ui, loaded: &Loaded) {
    let (energy, latency) = (&loaded.energy, &loaded.latency);
    let energy_prefs = &loaded.energy_prefs;
    if energy.coverage.sampled_seconds == 0.0 {
        card(ui, "Recorded history", |ui| {
            ui.label(RichText::new("Nothing was recorded in this time.").color(muted()));
        });
        if !loaded.archived_months.is_empty() {
            ui.add_space(10.0);
            archived_months_card(ui, &loaded.archived_months, energy_prefs);
        }
        return;
    }
    let ms = |value: Option<f64>| value.map_or("—".into(), |ms| format!("{ms:.0} ms"));
    let grade = match latency.grade.color() {
        GradeColor::Good => good(),
        GradeColor::Warm => amber(),
        GradeColor::Critical => critical(),
    };
    let energy_kpi = match format_cost(energy.total_kwh, energy_prefs) {
        Some(cost) => format!("{:.2} kWh (~{cost})", energy.total_kwh),
        None => format!("{:.2} kWh", energy.total_kwh),
    };
    let narrow = ui.available_width() < 760.0;
    let cols = if narrow { 3 } else { 5 };
    ui.scope(|ui| {
        ui.spacing_mut().item_spacing = egui::vec2(10.0, 10.0);
        if cols == 5 {
            ui.columns(5, |columns| {
                kpi_box(&mut columns[0], "Energy", &energy_kpi, amber());
                kpi_box(
                    &mut columns[1],
                    "Downloaded",
                    &gb(energy.total_down_gb),
                    down(),
                );
                kpi_box(&mut columns[2], "Uploaded", &gb(energy.total_up_gb), up());
                kpi_box(
                    &mut columns[3],
                    "Typical latency",
                    &ms(latency.dish.p50),
                    text(),
                );
                kpi_box(
                    &mut columns[4],
                    "Latency rating",
                    &format!("{:?}", latency.grade),
                    grade,
                );
            });
        } else {
            ui.columns(3, |columns| {
                kpi_box(&mut columns[0], "Energy", &energy_kpi, amber());
                kpi_box(
                    &mut columns[1],
                    "Downloaded",
                    &gb(energy.total_down_gb),
                    down(),
                );
                kpi_box(&mut columns[2], "Uploaded", &gb(energy.total_up_gb), up());
            });
            ui.add_space(8.0);
            ui.columns(2, |columns| {
                kpi_box(
                    &mut columns[0],
                    "Typical latency",
                    &ms(latency.dish.p50),
                    text(),
                );
                kpi_box(
                    &mut columns[1],
                    "Latency rating",
                    &format!("{:?}", latency.grade),
                    grade,
                );
            });
        }
    });
    ui.add_space(6.0);
    let percent = energy.coverage.fraction * 100.0;
    let covered = match percent {
        99.5.. => "Recorded throughout.".into(),
        _ => format!(
            "Recorded {percent:.0}% of this time. The rest is missing, so real totals are higher."
        ),
    };
    ui.label(RichText::new(covered).color(muted()).size(12.5));
    let markers = firmware_markers(loaded);
    if !markers.is_empty() {
        ui.label(
            RichText::new("Dashed lines mark firmware updates.")
                .color(muted())
                .size(12.0),
        );
    }
    ui.add_space(10.0);
    let range = loaded.energy.range;
    let energy_bars: Vec<_> = energy.buckets.iter().map(|bar| (bar.t, bar.kwh)).collect();
    card(ui, "Energy, kWh", |ui| {
        bars_with_markers(
            ui,
            range,
            "Energy, kWh",
            "kWh",
            &[("Energy", amber(), energy_bars)],
            &markers,
            Some(energy_prefs),
        );
    });
    ui.add_space(10.0);
    let down: Vec<_> = energy
        .buckets
        .iter()
        .map(|bar| (bar.t, bar.down_gb))
        .collect();
    let up: Vec<_> = energy
        .buckets
        .iter()
        .map(|bar| (bar.t, bar.up_gb))
        .collect();
    card(ui, "Data, GB", |ui| {
        bars_with_markers(
            ui,
            range,
            "Data, GB",
            "GB",
            &[
                ("Download", crate::look::down(), down),
                ("Upload", crate::look::up(), up),
            ],
            &markers,
            None,
        );
    });
    ui.add_space(10.0);
    let slow: Vec<_> = latency.buckets.iter().map(|bar| (bar.t, bar.p95)).collect();
    card(ui, "Latency, ms (95th percentile)", |ui| {
        bars_with_markers(
            ui,
            range,
            "Latency, ms: 95 in 100 pings were faster",
            "ms",
            &[("Latency", crate::look::down(), slow)],
            &markers,
            None,
        );
    });
    if range == Range::Months && !loaded.archived_months.is_empty() {
        ui.add_space(10.0);
        archived_months_card(ui, &loaded.archived_months, energy_prefs);
    }
}

fn archived_months_card(
    ui: &mut egui::Ui,
    months: &[(MonthBucket, LatencyMonthBucket)],
    energy_prefs: &DishEnergyPrefs,
) {
    card(ui, "Archived earlier months", |ui| {
        ui.label(
            RichText::new(
                "Months older than a year are compacted into monthly summaries to keep history fast and small.",
            )
            .color(muted())
            .size(12.0),
        );
        ui.add_space(6.0);
        egui::Grid::new("archived_months_grid")
            .num_columns(5)
            .spacing([18.0, 6.0])
            .striped(true)
            .show(ui, |ui| {
                for heading in [
                    "Month",
                    "Energy",
                    "Downloaded",
                    "Uploaded",
                    "Typical latency",
                ] {
                    ui.label(RichText::new(heading).strong().color(muted()).size(12.0));
                }
                ui.end_row();
                for (em, lm) in months.iter().rev() {
                    let label = DateTime::from_timestamp(em.month, 0).map_or_else(
                        || em.month.to_string(),
                        |at| at.with_timezone(&Local).format("%Y-%m").to_string(),
                    );
                    let kwh = em.watt_seconds / 3_600_000.0;
                    let down_gb = em.downlink_bits / 8.0 / 1_000_000_000.0;
                    let up_gb = em.uplink_bits / 8.0 / 1_000_000_000.0;
                    let p50 = percentile(&lm.totals.dish.bins, 0.5)
                        .map_or("—".into(), |ms| format!("{ms:.0} ms"));
                    let energy_txt = match format_cost(kwh, energy_prefs) {
                        Some(cost) => format!("{kwh:.2} kWh (~{cost})"),
                        None => format!("{kwh:.2} kWh"),
                    };
                    ui.label(RichText::new(label).color(text()).size(12.5));
                    ui.label(RichText::new(energy_txt).color(amber()).size(12.5));
                    ui.label(RichText::new(gb(down_gb)).color(down()).size(12.5));
                    ui.label(RichText::new(gb(up_gb)).color(up()).size(12.5));
                    ui.label(RichText::new(p50).color(text()).size(12.5));
                    ui.end_row();
                }
            });
    });
}

type Series<'a> = (&'a str, Color32, Vec<(i64, Option<f64>)>);

/// Side by side for each stretch of time. One with nothing recorded stays empty.
fn bars_with_markers(
    ui: &mut egui::Ui,
    range: Range,
    title: &str,
    unit: &str,
    series: &[Series<'_>],
    markers: &[ChartMarker],
    energy_prefs: Option<&DishEnergyPrefs>,
) {
    let Some(first) = series.first() else {
        return;
    };
    let format = match range {
        Range::Days | Range::Weeks | Range::Year => "%b %-d",
        Range::Months => "%b",
        _ => "%H:%M",
    };
    let times: Vec<i64> = first.2.iter().map(|(at, _)| *at).collect();
    let owned_values: Vec<Vec<Option<f64>>> = series
        .iter()
        .map(|(_, _, vals)| vals.iter().map(|(_, v)| *v).collect())
        .collect();
    let bar_series: Vec<BarSeries<'_>> = series
        .iter()
        .zip(&owned_values)
        .map(|((label, color, _), values)| BarSeries {
            label,
            color: *color,
            values,
        })
        .collect();
    bar_chart_with_markers(
        ui,
        title.to_owned(),
        140.0,
        None,
        |idx| {
            times
                .get(idx)
                .copied()
                .and_then(|sec| DateTime::from_timestamp(sec, 0))
                .map_or(String::new(), |at| {
                    at.with_timezone(&Local).format(format).to_string()
                })
        },
        |v| match energy_prefs.and_then(|p| format_cost(v, p)) {
            Some(cost) => format!("{v:.2} {unit} (~{cost})"),
            None => format!("{v:.2} {unit}"),
        },
        &bar_series,
        markers,
    );
}
