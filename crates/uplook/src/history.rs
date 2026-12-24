//! What the background recorder has kept: energy, data use and latency over time.

use crate::charts::{plain, round_steps};
use crate::feed::now_ms;
use crate::look::{AMBER, CRITICAL, DOWN, GOOD, MUTED, TEXT, UP, card, dot, time_since};
use crate::plan::gb;
use chrono::{DateTime, Local};
use eframe::egui::{self, Color32, RichText};
use egui_plot::{Bar, BarChart, Plot};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};
use uplook_core::energy_summary::{EnergySummary, Range, summarize_energy};
use uplook_core::latency_summary::{GradeColor, LatencySummary, summarize_latency};
use uplook_recorder::{Report, Store, autostart};

/// Reads the disk only. The recorder adds to it every five minutes.
const LOAD_EVERY: Duration = Duration::from_secs(60);

const RANGES: [(Range, &str); 5] = [
    (Range::SixHours, "6 hours"),
    (Range::Today, "Today"),
    (Range::Days, "By day"),
    (Range::Weeks, "By week"),
    (Range::Months, "By month"),
];

struct Loaded {
    dish: String,
    energy: EnergySummary,
    latency: LatencySummary,
    report: Report,
    running: bool,
}

pub struct History {
    range: Range,
    folder: Option<PathBuf>,
    loading: Option<Receiver<Result<Loaded, String>>>,
    asked: Option<(Instant, Range, String)>,
    shown: Option<Result<Loaded, String>>,
    problem: Option<String>,
}

impl Default for History {
    fn default() -> Self {
        Self {
            range: Range::Today,
            folder: uplook_recorder::folder().ok(),
            loading: None,
            asked: None,
            shown: None,
            problem: None,
        }
    }
}

fn load(folder: &Path, dish: String, range: Range) -> Result<Loaded, String> {
    let why = |error| format!("Your history could not be read: {error}");
    let store = Store::open(folder).map_err(why)?;
    let now = now_ms() as i64;
    let bounds = range.bounds(now);
    let (energy, latency) = store
        .minutes(&dish, bounds.start_sec, bounds.end_sec)
        .map_err(why)?;
    Ok(Loaded {
        dish,
        energy: summarize_energy(&energy, range, now),
        latency: summarize_latency(&latency, range, now),
        report: Report::read(&store),
        running: uplook_recorder::is_running(folder),
    })
}

impl History {
    pub fn show(&mut self, ui: &mut egui::Ui, dish: Option<&str>) {
        let Some(folder) = self.folder.clone() else {
            ui.label("This system names no folder to keep history in.");
            return;
        };
        let Some(dish) = dish else {
            let text = "Sign in to Starlink to record your dish's history.";
            ui.label(RichText::new(text).color(MUTED));
            return;
        };
        ui.horizontal(|ui| {
            for (range, name) in RANGES {
                ui.selectable_value(&mut self.range, range, name);
            }
        });
        self.keep_loaded(ui.ctx(), &folder, dish);
        ui.add_space(8.0);
        egui::ScrollArea::vertical().show(ui, |ui| {
            self.recording(ui, &folder);
            ui.add_space(8.0);
            match &self.shown {
                None => {
                    ui.spinner();
                }
                Some(Err(error)) => {
                    ui.label(RichText::new(error).color(CRITICAL));
                }
                Some(Ok(loaded)) if loaded.dish == dish => figures(ui, loaded),
                Some(Ok(_)) => {
                    ui.spinner();
                }
            }
        });
    }

    fn keep_loaded(&mut self, ctx: &egui::Context, folder: &Path, dish: &str) {
        if let Some(loaded) = self.loading.as_ref().and_then(|l| l.try_recv().ok()) {
            self.loading = None;
            self.shown = Some(loaded);
        }
        let current = self.asked.as_ref().is_some_and(|(at, range, asked)| {
            at.elapsed() < LOAD_EVERY && *range == self.range && asked == dish
        });
        if self.loading.is_none() && !current {
            let (send, loading) = channel();
            let (folder, range) = (folder.to_owned(), self.range);
            let (dish, ctx) = (dish.to_owned(), ctx.clone());
            self.asked = Some((Instant::now(), range, dish.clone()));
            std::thread::spawn(move || {
                let _ = send.send(load(&folder, dish, range));
                ctx.request_repaint();
            });
            self.loading = Some(loading);
        }
        ctx.request_repaint_after(LOAD_EVERY);
    }

    fn recording(&mut self, ui: &mut egui::Ui, folder: &Path) {
        card(ui, "Background recording", |ui| {
            if !autostart::SUPPORTED {
                ui.label("Recording in the background is not set up for this system yet.");
                return;
            }
            let mut on = !autostart::is_off(folder);
            let label = "Record while the app is closed, starting when you log in";
            if ui.checkbox(&mut on, label).changed() {
                let change = if on {
                    autostart::turn_on(folder)
                } else {
                    autostart::turn_off(folder)
                };
                self.problem = change.err();
                self.asked = None;
            }
            if let Some(problem) = &self.problem {
                ui.label(RichText::new(problem).color(CRITICAL));
            }
            let Some(Ok(loaded)) = &self.shown else {
                return;
            };
            let read = loaded.report.last_read_ms;
            let read = read.map_or("Nothing saved yet".into(), |at| {
                format!("Last saved {}", time_since(at))
            });
            let (color, text) = match (&loaded.report.problem, loaded.running) {
                _ if !on => (MUTED, format!("Off. {read}")),
                (Some(problem), _) => (AMBER, format!("{problem}. {read}")),
                (None, true) => (GOOD, format!("Recording. {read}")),
                (None, false) => (AMBER, format!("Not running. {read}")),
            };
            ui.horizontal(|ui| {
                dot(ui, color);
                ui.label(RichText::new(text).color(color));
            });
        });
    }
}

fn figure(ui: &mut egui::Ui, name: &str, value: String, color: Color32) {
    ui.vertical(|ui| {
        ui.label(RichText::new(name).color(MUTED));
        ui.label(RichText::new(value).size(22.0).strong().color(color));
    });
    ui.add_space(24.0);
}

fn figures(ui: &mut egui::Ui, loaded: &Loaded) {
    let (energy, latency) = (&loaded.energy, &loaded.latency);
    if energy.coverage.sampled_seconds == 0.0 {
        ui.label(RichText::new("Nothing was recorded in this time.").color(MUTED));
        return;
    }
    let ms = |value: Option<f64>| value.map_or("—".into(), |ms| format!("{ms:.0} ms"));
    let grade = match latency.grade.color() {
        GradeColor::Good => GOOD,
        GradeColor::Warm => AMBER,
        GradeColor::Critical => CRITICAL,
    };
    ui.horizontal(|ui| {
        figure(ui, "Energy", format!("{:.2} kWh", energy.total_kwh), TEXT);
        figure(ui, "Downloaded", gb(energy.total_down_gb), DOWN);
        figure(ui, "Uploaded", gb(energy.total_up_gb), UP);
        figure(ui, "Typical latency", ms(latency.dish.p50), TEXT);
        figure(ui, "Latency quality", format!("{:?}", latency.grade), grade);
    });
    let percent = energy.coverage.fraction * 100.0;
    let covered = match percent {
        99.5.. => "Recorded throughout.".into(),
        _ => format!(
            "Recorded {percent:.0}% of this time. The rest is missing, so real totals are higher."
        ),
    };
    ui.label(RichText::new(covered).color(MUTED));
    ui.add_space(8.0);
    let range = loaded.energy.range;
    let energy_bars = energy.buckets.iter().map(|bar| (bar.t, bar.kwh));
    bars(
        ui,
        range,
        "Energy, kWh",
        &[("Energy", AMBER, energy_bars.collect())],
    );
    let down = energy.buckets.iter().map(|bar| (bar.t, bar.down_gb));
    let up = energy.buckets.iter().map(|bar| (bar.t, bar.up_gb));
    bars(
        ui,
        range,
        "Data, GB",
        &[
            ("Download", DOWN, down.collect()),
            ("Upload", UP, up.collect()),
        ],
    );
    let slow = latency.buckets.iter().map(|bar| (bar.t, bar.p95));
    bars(
        ui,
        range,
        "Latency, ms: 95 in 100 pings were faster",
        &[("Latency", DOWN, slow.collect())],
    );
}

type Series<'a> = (&'a str, Color32, Vec<(i64, Option<f64>)>);

/// Side by side for each stretch of time. One with nothing recorded stays empty.
fn bars(ui: &mut egui::Ui, range: Range, title: &str, series: &[Series<'_>]) {
    ui.horizontal(|ui| {
        ui.label(RichText::new(title).color(MUTED));
        for (name, color, _) in series.iter().filter(|_| series.len() > 1) {
            dot(ui, *color);
            ui.label(RichText::new(*name).color(*color).size(12.0));
        }
    });
    let format = match range {
        Range::Days | Range::Weeks | Range::Year => "%b %-d",
        Range::Months => "%b",
        _ => "%H:%M",
    };
    let times: Vec<i64> = series[0].2.iter().map(|(at, _)| *at).collect();
    let name = move |mark: f64| {
        let place = mark.round();
        if (mark - place).abs() > 0.01 || place < 0.0 {
            return String::new();
        }
        let at = times.get(place as usize).copied();
        let at = at.and_then(|sec| DateTime::from_timestamp(sec, 0));
        at.map_or(String::new(), |at| {
            at.with_timezone(&Local).format(format).to_string()
        })
    };
    let width = 0.8 / series.len() as f64;
    let charts: Vec<_> = series
        .iter()
        .enumerate()
        .map(|(which, (label, color, values))| {
            let shift = (which as f64 - (series.len() - 1) as f64 / 2.0) * width;
            let bars = values.iter().enumerate().filter_map(|(at, (_, value))| {
                Some(Bar::new(at as f64 + shift, (*value)?).width(width * 0.92))
            });
            let (label, name) = ((*label).to_owned(), name.clone());
            BarChart::new(label.clone(), bars.collect())
                .color(*color)
                .element_formatter(Box::new(move |bar, _| {
                    format!("{}\n{label} {:.2}", name(bar.argument - shift), bar.value)
                }))
        })
        .collect();
    let count = series[0].2.len() as f64;
    Plot::new(title.to_owned())
        .height(130.0)
        .allow_drag(false)
        .allow_zoom(false)
        .allow_scroll(false)
        .allow_boxed_zoom(false)
        .show_background(false)
        .show_grid([false, true])
        .include_x(-0.5)
        .include_x(count - 0.5)
        .include_y(0.0)
        .y_grid_spacer(round_steps())
        .y_axis_formatter(|mark, _| plain(mark.value))
        .x_axis_formatter(move |mark, _| name(mark.value))
        .show(ui, |plot| {
            for chart in charts {
                plot.bar_chart(chart);
            }
        });
    ui.add_space(6.0);
}
