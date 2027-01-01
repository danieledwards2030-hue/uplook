//! What the recorded history adds up to, as cards: whether moving the dish helped,
//! when it drops out, where data use is heading, and every dish side by side.
//! Reads the disk only.

use crate::charts::{BarSeries, bar_chart};
use crate::feed::now_ms;
use crate::look::{
    amber, card, critical, down, duration, fact, good, muted, outline, outlined_button,
    signal_quality_label, status_text, surface, text, time_since, up,
};
use crate::plan::gb;
use chrono::{DateTime, Days, Local, NaiveDate};
use eframe::egui::{self, Color32, CornerRadius, Margin, RichText, Stroke};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};
use uplook_cloud::number;
use uplook_core::insights::{
    self, DropoutPattern, Forecast, JUDGED_AFTER_H, Move, PATTERN_SPAN, Spell, Verdict,
    dropout_pattern, is_dropout, spell, verdict,
};
use uplook_recorder::Store;

const DAY_MS: f64 = 86_400_000.0;
/// How far either side of a move is compared.
const COMPARED_MS: f64 = 7.0 * DAY_MS;
const PATTERN_DAYS: f64 = 30.0;
/// How long ago a move the user tells of can have been.
const TOLD_DAYS: u64 = 14;
/// How Starlink writes "unlimited".
const UNLIMITED_GB: f64 = 100_000.0;

/// Something read from the history off the main thread, and read again now and then.
struct Loader<K, T> {
    every: Duration,
    loading: Option<Receiver<(K, Result<T, String>)>>,
    asked: Option<(Instant, K)>,
    shown: Option<(K, Result<T, String>)>,
}

impl<K: Clone + PartialEq + Send + 'static, T: Send + 'static> Loader<K, T> {
    const fn new(every: Duration) -> Self {
        Self {
            every,
            loading: None,
            asked: None,
            shown: None,
        }
    }

    fn forget(&mut self) {
        self.asked = None;
    }

    /// `None` until the first read for `key` is in.
    fn get(
        &mut self,
        ctx: &egui::Context,
        key: &K,
        read: impl FnOnce(&Store) -> Result<T, String> + Send + 'static,
    ) -> Option<&Result<T, String>> {
        if let Some(done) = self.loading.as_ref().and_then(|l| l.try_recv().ok()) {
            self.loading = None;
            self.shown = Some(done);
        }
        let is_current = self
            .asked
            .as_ref()
            .is_some_and(|(at, asked)| at.elapsed() < self.every && asked == key);
        if self.loading.is_none() && !is_current {
            let (send, loading) = channel();
            let (key, ctx) = (key.clone(), ctx.clone());
            self.asked = Some((Instant::now(), key.clone()));
            std::thread::spawn(move || {
                let _ = send.send((key, open().and_then(|store| read(&store))));
                ctx.request_repaint();
            });
            self.loading = Some(loading);
        }
        ctx.request_repaint_after(self.every);
        self.shown
            .as_ref()
            .filter(|(of, _)| of == key)
            .map(|(_, result)| result)
    }
}

fn open() -> Result<Store, String> {
    let folder: PathBuf = uplook_recorder::folder()?;
    open_in(&folder)
}

fn open_in(folder: &Path) -> Result<Store, String> {
    Store::open_readonly(folder).map_err(unread)
}

fn unread(error: impl std::fmt::Display) -> String {
    format!("Your history could not be read: {error}")
}

fn local(at_ms: f64) -> DateTime<Local> {
    DateTime::from_timestamp_millis(at_ms as i64)
        .unwrap_or_default()
        .into()
}

fn note(ui: &mut egui::Ui, text: impl Into<String>) {
    ui.label(RichText::new(text).color(muted()).size(12.0));
}

// ---- Before and after a move ----

struct Moved {
    by: Move,
    before: Spell,
    after: Spell,
    /// The middle download speed test on each side, and how many there were.
    tests: [(Option<f64>, usize); 2],
}

pub struct MoveCard {
    loader: Loader<String, Option<Moved>>,
    /// Days ago, while the user is telling of a move.
    telling: Option<u64>,
    saving: Option<Receiver<Result<(), String>>>,
    problem: Option<String>,
}

impl Default for MoveCard {
    fn default() -> Self {
        Self {
            loader: Loader::new(Duration::from_secs(60)),
            telling: None,
            saving: None,
            problem: None,
        }
    }
}

impl MoveCard {
    pub fn reset(&mut self) {
        self.loader.forget();
        self.loader.shown = None;
    }
}

fn read_move(store: &Store, dish: &str) -> Result<Option<Moved>, String> {
    let seen = insights::moves(&store.aims(dish).map_err(unread)?);
    let told = store.told_move(dish).map_err(unread)?;
    // What the user says stands until the dish is seen to move again.
    let told = told.filter(|(_, told_ms)| seen.last().is_none_or(|last| last.to_ms < *told_ms));
    let Some(by) = told.map(|(by, _)| by).or(seen.last().copied()) else {
        return Ok(None);
    };
    let now = now_ms();
    // Not past the moves either side, when the dish pointed somewhere else again.
    let earlier = seen.iter().filter(|other| other.to_ms < by.from_ms);
    let since = earlier.map(|other| other.to_ms).fold(0.0, f64::max);
    let later = seen.iter().filter(|other| other.from_ms > by.to_ms);
    let until = later.map(|other| other.from_ms).fold(now, f64::min);
    let sides = [
        ((by.from_ms - COMPARED_MS).max(since), by.from_ms),
        (by.to_ms, until.min(by.to_ms + COMPARED_MS)),
    ];
    let events = store.events(dish).map_err(unread)?;
    let speed_tests = store.speed_tests(dish).map_err(unread)?;
    let mut spells = Vec::new();
    let mut tests = [(None, 0); 2];
    for (side, (from, to)) in sides.into_iter().enumerate() {
        // Whole minutes only, so that none falls on both sides.
        let sec = |ms: f64| (ms / 60_000.0).ceil() as i64 * 60;
        let (energy, latency) = store.minutes(dish, sec(from), sec(to)).map_err(unread)?;
        spells.push(spell(&energy, &latency, &events));
        let mut down: Vec<f64> = speed_tests
            .iter()
            .filter(|test| (from..to).contains(&test.at_ms))
            .filter_map(|test| test.down_mbps)
            .collect();
        down.sort_by(f64::total_cmp);
        tests[side] = (down.get(down.len() / 2).copied(), down.len());
    }
    let after = spells.pop().unwrap_or_default();
    let before = spells.pop().unwrap_or_default();
    Ok(Some(Moved {
        by,
        before,
        after,
        tests,
    }))
}

impl MoveCard {
    pub fn show(&mut self, ui: &mut egui::Ui, dish: &str) {
        if let Some(rx) = &self.saving
            && let Ok(res) = rx.try_recv()
        {
            self.saving = None;
            self.problem = res.err();
            if self.problem.is_none() {
                self.telling = None;
                self.loader.forget();
            }
        }
        let key = dish.to_owned();
        let id = key.clone();
        let moved = self
            .loader
            .get(ui.ctx(), &key, move |store| read_move(store, &id));
        let mut tell = None;
        card(ui, "Before and after moving", |ui| {
            match moved {
                None => {
                    ui.spinner();
                }
                Some(Err(error)) => {
                    ui.label(RichText::new(error).color(critical()));
                }
                Some(Ok(None)) => note(
                    ui,
                    "When the dish is moved, Uplook compares dropouts, latency and speed tests \
                     from before and after. It has not seen a move yet.",
                ),
                Some(Ok(Some(moved))) => compared(ui, moved),
            }
            ui.add_space(8.0);
            if self.saving.is_some() {
                ui.horizontal(|ui| {
                    ui.spinner();
                    note(ui, "Saving…");
                });
            } else {
                match &mut self.telling {
                    None => {
                        let label = if matches!(moved, Some(Ok(Some(_)))) {
                            "I moved it on another day"
                        } else {
                            "I moved it recently"
                        };
                        if outlined_button(ui, label).clicked() {
                            self.telling = Some(0);
                        }
                    }
                    Some(days) => {
                        ui.horizontal_wrapped(|ui| {
                            ui.label(RichText::new("Moved").color(text()).size(12.5));
                            let label = |ago: u64| match ago {
                                0 => "Today".to_owned(),
                                1 => "Yesterday".to_owned(),
                                _ => day_before(ago)
                                    .map_or(String::new(), |d| d.format("%A, %b %-d").to_string()),
                            };
                            egui::ComboBox::from_id_salt("told_move")
                                .width(170.0)
                                .selected_text(label(*days))
                                .show_ui(ui, |ui| {
                                    for ago in 0..=TOLD_DAYS {
                                        ui.selectable_value(days, ago, label(ago));
                                    }
                                });
                            if outlined_button(ui, "Compare").clicked() {
                                tell = Some(*days);
                            }
                            if outlined_button(ui, "Cancel").clicked() {
                                self.problem = None;
                                tell = Some(u64::MAX);
                            }
                        });
                        note(ui, "The day of the move itself is left out.");
                    }
                }
            }
            if let Some(problem) = &self.problem {
                ui.label(RichText::new(problem).color(critical()).size(12.5));
            }
        });
        match tell {
            Some(u64::MAX) => self.telling = None,
            Some(days) => {
                let (tx, rx) = channel();
                let dish = dish.to_owned();
                let ctx = ui.ctx().clone();
                self.saving = Some(rx);
                self.problem = None;
                std::thread::spawn(move || {
                    let _ = tx.send(save_told(&dish, days));
                    ctx.request_repaint();
                });
            }
            None => {}
        }
    }
}

fn day_before(ago: u64) -> Option<NaiveDate> {
    Local::now().date_naive().checked_sub_days(Days::new(ago))
}

fn save_told(dish: &str, days: u64) -> Result<(), String> {
    let start = |date: Option<NaiveDate>| {
        let noonless = date?.and_hms_opt(0, 0, 0)?;
        // A day whose midnight a clock change skips starts an hour later.
        let at = noonless.and_local_timezone(Local).earliest().or_else(|| {
            (noonless + chrono::Duration::hours(1))
                .and_local_timezone(Local)
                .earliest()
        })?;
        Some(at.timestamp_millis() as f64)
    };
    let from = start(day_before(days)).ok_or("That day could not be worked out.")?;
    // Today's is over already, as far as the user is concerned.
    let to = match days {
        0 => now_ms(),
        _ => start(day_before(days - 1)).ok_or("That day could not be worked out.")?,
    };
    let folder = uplook_recorder::folder()?;
    Store::open(&folder)
        .map_err(unread)?
        .set_told_move(dish, from, to)
        .map_err(unread)
}

fn compared(ui: &mut egui::Ui, moved: &Moved) {
    let (before, after) = (&moved.before, &moved.after);
    let percent = |part: f64| format!("{:.0}%", part * 100.0);
    let (color, text) = match verdict(before, after) {
        Verdict::TooEarly(hours) => (
            muted(),
            format!(
                "Too early to tell. Uplook needs about {:.0} more hours of recording.",
                hours.ceil()
            ),
        ),
        Verdict::NothingBefore => (
            muted(),
            format!(
                "Can't compare: less than {JUDGED_AFTER_H:.0} hours were recorded before the move."
            ),
        ),
        Verdict::Calm => (good(), "Hardly any dropouts before or since.".into()),
        Verdict::Same => (muted(), "Dropouts are about the same as before.".into()),
        Verdict::Fewer(part) => (
            good(),
            format!("{} fewer dropouts since the move", percent(part)),
        ),
        Verdict::More(Some(part)) => (
            amber(),
            format!("{} more dropouts since the move", percent(part)),
        ),
        Verdict::More(None) => (amber(), "Dropouts started after the move".into()),
    };
    status_text(ui, color, &text);
    let when = local(moved.by.to_ms).format("%A, %b %-d");
    note(
        ui,
        match moved.by.aims {
            Some((from, to)) => format!(
                "Moved around {when}, from {:.0}° up facing {:.0}° to {:.0}° up facing {:.0}°.",
                from.elevation_deg,
                from.azimuth_deg.rem_euclid(360.0),
                to.elevation_deg,
                to.azimuth_deg.rem_euclid(360.0),
            ),
            None => format!(
                "You said it was moved on {}.",
                local(moved.by.from_ms).format("%A, %b %-d")
            ),
        },
    );
    ui.add_space(8.0);
    let known = |spell: &Spell, text: String| {
        if spell.recorded_hours > 0.0 {
            text
        } else {
            "—".into()
        }
    };
    let row = |of: &dyn Fn(&Spell) -> String| [known(before, of(before)), known(after, of(after))];
    let test = |(typical, count): (Option<f64>, usize)| match typical {
        Some(mbps) if count == 1 => format!("{mbps:.0} Mbps (1 test)"),
        Some(mbps) => format!("{mbps:.0} Mbps ({count} tests)"),
        None => "no tests".into(),
    };
    let rows = [
        (
            "Dropouts a day",
            row(&|s| format!("{:.1}", s.dropouts_per_day)),
        ),
        (
            "From obstructions",
            row(&|s| format!("{:.1}", s.obstructed_per_day)),
        ),
        ("Time lost a day", row(&|s| duration(s.lost_s_per_day))),
        (
            "Typical latency",
            row(&|s| s.latency_ms.map_or("—".into(), |ms| format!("{ms:.0} ms"))),
        ),
        (
            "Pings lost",
            row(&|s| {
                s.ping_loss_pct
                    .map_or("—".into(), |pct| format!("{pct:.2}%"))
            }),
        ),
        ("Download speed test", moved.tests.map(test)),
        (
            "Recorded",
            row(&|s| duration((s.recorded_hours * 3600.0).max(10.0))),
        ),
    ];
    egui::Grid::new("before_after")
        .num_columns(3)
        .spacing([28.0, 7.0])
        .show(ui, |ui| {
            let cell = |ui: &mut egui::Ui, text: &str, color: Color32| {
                ui.label(RichText::new(text).color(color).size(13.0));
            };
            for heading in ["", "Before", "After"] {
                cell(ui, heading, muted());
            }
            ui.end_row();
            for (name, [before, after]) in &rows {
                cell(ui, name, muted());
                cell(ui, before, crate::look::text());
                cell(ui, after, crate::look::text());
                ui.end_row();
            }
        });
    ui.add_space(6.0);
    note(
        ui,
        "Up to 7 days on each side. Weather and how busy Starlink is change these too. \
         Speeds come only from speed tests run in Uplook.",
    );
}

// ---- Firmware change timeline & before/after impact ----

struct FirmwareComparison {
    from_version: String,
    to_version: String,
    at_ms: f64,
    before: Spell,
    after: Spell,
    before_watts: Option<f64>,
    after_watts: Option<f64>,
    tests: [(Option<f64>, usize); 2],
}

struct FirmwareImpact {
    entries: Vec<uplook_recorder::FirmwareEntry>,
    comparison: Option<FirmwareComparison>,
}

pub struct FirmwareCard {
    loader: Loader<(Option<PathBuf>, String), FirmwareImpact>,
}

impl Default for FirmwareCard {
    fn default() -> Self {
        Self {
            loader: Loader::new(Duration::from_secs(60)),
        }
    }
}

impl FirmwareCard {
    pub fn reset(&mut self) {
        self.loader.forget();
        self.loader.shown = None;
    }
}

fn read_firmware(store: &Store, dish: &str) -> Result<FirmwareImpact, String> {
    let entries = store.firmware_history(dish).map_err(unread)?;
    let dish_entries: Vec<_> = entries.iter().filter(|e| e.kind == "dish").collect();
    let comparison = if dish_entries.len() >= 2 {
        let idx = dish_entries.len() - 1;
        let prev = dish_entries[idx - 1];
        let curr = dish_entries[idx];
        let at_ms = curr.at_ms as f64;
        let now = now_ms();
        let prev_start = prev.at_ms as f64;
        let sides = [
            (prev_start.max(at_ms - COMPARED_MS), at_ms),
            (at_ms, now.min(at_ms + COMPARED_MS)),
        ];
        let events = store.events(dish).map_err(unread)?;
        let speed_tests = store.speed_tests(dish).map_err(unread)?;
        let mut spells = Vec::with_capacity(2);
        let mut watts = [None, None];
        let mut tests = [(None, 0); 2];
        for (side, (from, to)) in sides.into_iter().enumerate() {
            let sec = |ms: f64| (ms / 60_000.0).ceil() as i64 * 60;
            let (energy, latency) = store.minutes(dish, sec(from), sec(to)).map_err(unread)?;
            let total_ws: f64 = energy.iter().map(|b| b.watt_seconds).sum();
            let total_s: f64 = energy.iter().map(|b| b.samples).sum();
            if total_s > 0.0 {
                watts[side] = Some(total_ws / total_s);
            }
            spells.push(spell(&energy, &latency, &events));
            let mut down: Vec<f64> = speed_tests
                .iter()
                .filter(|t| (from..to).contains(&t.at_ms))
                .filter_map(|t| t.down_mbps)
                .collect();
            down.sort_by(f64::total_cmp);
            tests[side] = (down.get(down.len() / 2).copied(), down.len());
        }
        let after = spells.pop().unwrap_or_default();
        let before = spells.pop().unwrap_or_default();
        Some(FirmwareComparison {
            from_version: prev.version.clone(),
            to_version: curr.version.clone(),
            at_ms,
            before,
            after,
            before_watts: watts[0],
            after_watts: watts[1],
            tests,
        })
    } else {
        None
    };
    Ok(FirmwareImpact {
        entries,
        comparison,
    })
}

impl FirmwareCard {
    pub fn show(&mut self, ui: &mut egui::Ui, dish: &str, folder_override: Option<&Path>) {
        let key = (folder_override.map(Path::to_path_buf), dish.to_owned());
        let id = dish.to_owned();
        let folder_bg = key.0.clone();
        if let Some(done) = self.loader.loading.as_ref().and_then(|l| l.try_recv().ok()) {
            self.loader.loading = None;
            self.loader.shown = Some(done);
        }
        let is_current = self
            .loader
            .asked
            .as_ref()
            .is_some_and(|(at, asked)| at.elapsed() < self.loader.every && asked == &key);
        if self.loader.loading.is_none() && !is_current {
            let (send, loading) = channel();
            let ctx = ui.ctx().clone();
            let key_bg = key.clone();
            self.loader.asked = Some((Instant::now(), key.clone()));
            std::thread::spawn(move || {
                let opened = match folder_bg {
                    Some(f) => open_in(&f),
                    None => open(),
                };
                let _ = send.send((key_bg, opened.and_then(|store| read_firmware(&store, &id))));
                ctx.request_repaint();
            });
            self.loader.loading = Some(loading);
        }
        ui.ctx().request_repaint_after(self.loader.every);
        let loaded = self
            .loader
            .shown
            .as_ref()
            .filter(|(of, _)| of == &key)
            .map(|(_, result)| result);

        card(ui, "Firmware history", |ui| match loaded {
            None => {
                ui.spinner();
            }
            Some(Err(err)) => {
                ui.label(RichText::new(err).color(critical()));
            }
            Some(Ok(impact)) if impact.entries.is_empty() => {
                note(
                    ui,
                    "Uplook logs dish and router firmware versions automatically from status reads. \
                         None have been recorded yet.",
                );
            }
            Some(Ok(impact)) => {
                if let Some(cmp) = &impact.comparison {
                    let (color, msg) = match verdict(&cmp.before, &cmp.after) {
                        Verdict::TooEarly(hours) => (
                            muted(),
                            format!(
                                "Updated {} to {}. Too early to compare — needs about {:.0} more hours.",
                                cmp.from_version,
                                cmp.to_version,
                                hours.ceil()
                            ),
                        ),
                        Verdict::NothingBefore => (
                            muted(),
                            format!(
                                "Updated {} to {}. Less than {JUDGED_AFTER_H:.0} hours recorded before the update.",
                                cmp.from_version, cmp.to_version
                            ),
                        ),
                        Verdict::Calm => (
                            good(),
                            "Hardly any dropouts before or since the update.".into(),
                        ),
                        Verdict::Same => (
                            muted(),
                            "Dropouts are about the same as before the update.".into(),
                        ),
                        Verdict::Fewer(part) => (
                            good(),
                            format!("{:.0}% fewer dropouts since the update", part * 100.0),
                        ),
                        Verdict::More(Some(part)) => (
                            amber(),
                            format!("{:.0}% more dropouts since the update", part * 100.0),
                        ),
                        Verdict::More(None) => {
                            (amber(), "Dropouts started after the update".into())
                        }
                    };
                    status_text(ui, color, &msg);
                    let when = local(cmp.at_ms).format("%A, %b %-d at %H:%M");
                    note(
                        ui,
                        format!(
                            "Dish updated around {when} ({} → {}).",
                            cmp.from_version, cmp.to_version
                        ),
                    );
                    ui.add_space(6.0);
                    let known = |s: &Spell, val: String| {
                        if s.recorded_hours > 0.0 {
                            val
                        } else {
                            "—".into()
                        }
                    };
                    let watts_txt =
                        |w: Option<f64>| w.map_or("—".into(), |v| format!("{v:.1} W"));
                    let test_txt = |(typical, count): (Option<f64>, usize)| match typical {
                        Some(mbps) if count == 1 => format!("{mbps:.0} Mbps (1 test)"),
                        Some(mbps) => format!("{mbps:.0} Mbps ({count} tests)"),
                        None => "no tests".into(),
                    };
                    let rows = [
                        (
                            "Dropouts a day",
                            [
                                known(&cmp.before, format!("{:.1}", cmp.before.dropouts_per_day)),
                                known(&cmp.after, format!("{:.1}", cmp.after.dropouts_per_day)),
                            ],
                        ),
                        (
                            "Typical latency",
                            [
                                known(
                                    &cmp.before,
                                    cmp.before
                                        .latency_ms
                                        .map_or("—".into(), |ms| format!("{ms:.0} ms")),
                                ),
                                known(
                                    &cmp.after,
                                    cmp.after
                                        .latency_ms
                                        .map_or("—".into(), |ms| format!("{ms:.0} ms")),
                                ),
                            ],
                        ),
                        (
                            "Average power",
                            [watts_txt(cmp.before_watts), watts_txt(cmp.after_watts)],
                        ),
                        ("Download speed test", cmp.tests.map(test_txt)),
                        (
                            "Recorded",
                            [
                                known(
                                    &cmp.before,
                                    duration((cmp.before.recorded_hours * 3600.0).max(10.0)),
                                ),
                                known(
                                    &cmp.after,
                                    duration((cmp.after.recorded_hours * 3600.0).max(10.0)),
                                ),
                            ],
                        ),
                    ];
                    egui::Grid::new("firmware_before_after")
                        .num_columns(3)
                        .spacing([28.0, 6.0])
                        .show(ui, |ui| {
                            for h in ["", "Before", "After"] {
                                ui.label(RichText::new(h).color(muted()).size(12.5));
                            }
                            ui.end_row();
                            for (label, [b, a]) in &rows {
                                ui.label(RichText::new(*label).color(muted()).size(12.5));
                                ui.label(RichText::new(b).color(text()).size(12.5));
                                ui.label(RichText::new(a).color(text()).size(12.5));
                                ui.end_row();
                            }
                        });
                    ui.add_space(10.0);
                }
                let newest_first: Vec<_> = impact.entries.iter().rev().collect();
                let render_rows = |ui: &mut egui::Ui, slice: &[&uplook_recorder::FirmwareEntry]| {
                    for e in slice {
                        let label = if e.kind == "router" { "Router" } else { "Dish" };
                        let first = local(e.at_ms as f64).format("%b %-d, %Y %H:%M");
                        let last = local(e.seen_ms as f64).format("%b %-d, %H:%M");
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing.x = 8.0;
                            ui.label(RichText::new(label).strong().color(muted()).size(12.0));
                            ui.label(
                                RichText::new(&e.version)
                                    .color(text())
                                    .monospace()
                                    .size(12.0),
                            );
                            ui.label(
                                RichText::new(format!("(seen {first} – {last})"))
                                    .color(muted())
                                    .size(11.5),
                            );
                        });
                    }
                };
                let head = &newest_first[..newest_first.len().min(5)];
                render_rows(ui, head);
                if newest_first.len() > 5 {
                    ui.add_space(4.0);
                    egui::CollapsingHeader::new(
                        RichText::new(format!("Show all ({})", newest_first.len()))
                            .color(muted())
                            .size(12.0),
                    )
                    .id_salt("firmware_timeline_all")
                    .show(ui, |ui| {
                        render_rows(ui, &newest_first[5..]);
                    });
                }
            }
        });
    }
}

// ---- When dropouts happen ----

pub struct PatternCard(Loader<(Option<PathBuf>, String), DropoutPattern>);

impl Default for PatternCard {
    fn default() -> Self {
        Self(Loader::new(Duration::from_secs(600)))
    }
}

pub fn hour_label(hour: usize) -> String {
    match hour % 24 {
        0 => "12 AM".into(),
        12 => "12 PM".into(),
        h if h < 12 => format!("{h} AM"),
        h => format!("{} PM", h - 12),
    }
}

impl PatternCard {
    pub fn reset(&mut self) {
        self.0.forget();
        self.0.shown = None;
    }

    pub fn show(&mut self, ui: &mut egui::Ui, dish: &str, folder_override: Option<&Path>) {
        let key = (folder_override.map(Path::to_path_buf), dish.to_owned());
        let id = dish.to_owned();
        let folder_bg = key.0.clone();
        if let Some(done) = self.0.loading.as_ref().and_then(|l| l.try_recv().ok()) {
            self.0.loading = None;
            self.0.shown = Some(done);
        }
        let is_current = self
            .0
            .asked
            .as_ref()
            .is_some_and(|(at, asked)| at.elapsed() < self.0.every && asked == &key);
        if self.0.loading.is_none() && !is_current {
            let (send, loading) = channel();
            let ctx = ui.ctx().clone();
            let key_bg = key.clone();
            self.0.asked = Some((Instant::now(), key.clone()));
            std::thread::spawn(move || {
                let opened = match folder_bg {
                    Some(f) => open_in(&f),
                    None => open(),
                };
                let result = opened.and_then(|store| {
                    let now = now_ms();
                    let from = ((now - PATTERN_DAYS * DAY_MS) / 1000.0) as i64;
                    let (energy, _) = store
                        .minutes(&id, from, (now / 1000.0) as i64)
                        .map_err(unread)?;
                    Ok(dropout_pattern(
                        &energy,
                        &store.events(&id).map_err(unread)?,
                    ))
                });
                let _ = send.send((key_bg, result));
                ctx.request_repaint();
            });
            self.0.loading = Some(loading);
        }
        ui.ctx().request_repaint_after(self.0.every);
        let pattern = self
            .0
            .shown
            .as_ref()
            .filter(|(of, _)| of == &key)
            .map(|(_, result)| result);
        card(ui, "When dropouts happen", |ui| match pattern {
            None => {
                ui.spinner();
            }
            Some(Err(error)) => {
                ui.label(RichText::new(error).color(critical()));
            }
            Some(Ok(pattern)) => pattern_chart(ui, pattern),
        });
    }
}

fn pattern_chart(ui: &mut egui::Ui, pattern: &DropoutPattern) {
    let days = pattern.recorded_days;
    if pattern.dropouts == 0 {
        note(
            ui,
            if days < 0.05 {
                "Nothing was recorded in the last 30 days.".to_owned()
            } else {
                format!("No dropouts in the {days:.1} days recorded over the last 30.")
            },
        );
        return;
    }
    let text = match pattern.worst {
        Some((from, share)) => format!(
            "Most common between {} and {}: {:.0}% of dropouts, in an eighth of the day",
            hour_label(from),
            hour_label(from + PATTERN_SPAN),
            share * 100.0
        ),
        None if pattern.enough => "Spread through the day, with no clear pattern".into(),
        None => "Not enough recorded yet to see a pattern".into(),
    };
    let color = if pattern.worst.is_some() {
        amber()
    } else {
        muted()
    };
    status_text(ui, color, &text);
    let noun = if pattern.dropouts == 1 {
        "dropout"
    } else {
        "dropouts"
    };
    note(
        ui,
        format!(
            "{} {noun} in the {days:.1} days recorded over the last 30. {} came from obstructions.",
            pattern.dropouts, pattern.obstructed
        ),
    );
    ui.add_space(8.0);
    bar_chart(
        ui,
        "dropout_hours",
        150.0,
        None,
        hour_label,
        |rate| format!("{rate:.2} a day"),
        &[
            BarSeries {
                label: "Obstructions",
                color: amber(),
                values: &pattern.obstructed_by_hour,
            },
            BarSeries {
                label: "Everything else",
                color: down(),
                values: &pattern.other_by_hour,
            },
        ],
    );
    note(
        ui,
        "Dropouts on an average day, by hour. Hours with little recording are left empty.",
    );
}

// ---- Data forecast ----

pub fn date(value: &Value) -> Option<NaiveDate> {
    let text = value.as_str()?;
    DateTime::parse_from_rfc3339(text)
        .map(|at| at.date_naive())
        .ok()
        .or_else(|| text.get(..10)?.parse().ok())
}

pub struct CycleForecast {
    pub forecast: Forecast,
    start: NaiveDate,
    pub last_day: NaiveDate,
    limit_gb: Option<f64>,
    used_gb: f64,
}

/// For the cycle under way. `None` between cycles, or before it has a few whole days.
pub fn cycle_forecast(usage: &Value) -> Option<CycleForecast> {
    let cycles = usage["billingCyclesAnnotated"].as_array()?;
    let cycle = cycles.last()?;
    let (start, end) = (date(&cycle["startDate"])?, date(&cycle["endDate"])?);
    // Starlink's end can be the last day or the next cycle's first. The last one tells.
    let before = cycles.len().checked_sub(2).map(|at| &cycles[at]);
    let ends_on_next_start =
        before.is_none_or(|before| date(&before["endDate"]).is_some_and(|end| end >= start));
    let last_day = if ends_on_next_start {
        end.pred_opt()?
    } else {
        end
    };
    let daily: Vec<f64> = cycle["dailyData"]
        .as_array()?
        .iter()
        .map(|kinds| {
            kinds
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(number)
                .sum()
        })
        .collect();
    let day_of = |date: NaiveDate| usize::try_from((date - start).num_days()).ok();
    let limit_gb = number(&usage["servicePlan"]["usageLimitGB"])
        .filter(|limit| *limit > 0.0 && *limit < UNLIMITED_GB);
    let used_gb = number(&cycle["totalAmountGB"])?;
    let forecast = insights::forecast(
        &daily,
        used_gb,
        day_of(Local::now().date_naive())?,
        day_of(last_day)? + 1,
        limit_gb,
    )?;
    Some(CycleForecast {
        forecast,
        start,
        last_day,
        limit_gb,
        used_gb,
    })
}

impl CycleForecast {
    pub fn key(&self) -> String {
        self.start.to_string()
    }

    fn limit_date(&self) -> Option<NaiveDate> {
        let day = self.forecast.limit_on_day?;
        self.start.checked_add_days(Days::new(day as u64))
    }

    /// What the allowance has coming, when it will not last.
    pub fn warning(&self) -> Option<String> {
        let limit = self.limit_gb?;
        if self.used_gb >= limit {
            return Some(format!(
                "You have used all {} of this cycle's data",
                gb(limit)
            ));
        }
        let on = self.limit_date()?.format("%b %-d");
        Some(format!("At this pace you reach {} around {on}", gb(limit)))
    }

    pub fn is_urgent(&self) -> bool {
        self.warning().is_some()
    }

    pub fn short(&self) -> String {
        self.warning().unwrap_or_else(|| {
            format!(
                "About {} by {}",
                gb(self.forecast.total_gb),
                self.last_day.format("%b %-d")
            )
        })
    }

    pub fn show(&self, ui: &mut egui::Ui) {
        let total = format!(
            "At this pace, about {} by {}",
            gb(self.forecast.total_gb),
            self.last_day.format("%b %-d")
        );
        match self.warning() {
            Some(warning) => {
                status_text(ui, amber(), &warning);
                note(ui, format!("{total}."));
            }
            None => {
                status_text(ui, down(), &total);
            }
        }
        note(
            ui,
            format!(
                "Goes by the last {} full days, at {} a day.",
                self.forecast.full_days.min(7),
                gb(self.forecast.per_day_gb)
            ),
        );
    }
}

// ---- Dishes side by side ----

/// What the account's own list says of a dish.
#[derive(Clone, Default)]
pub struct Glance {
    pub id: String,
    pub name: String,
    pub reported_ms: f64,
    pub is_quiet: bool,
    pub down_mbps: Option<f64>,
    pub up_mbps: Option<f64>,
    pub latency_ms: Option<f64>,
    pub ping_loss: Option<f64>,
    pub obstructed_pct: Option<f64>,
    pub signal: Option<f64>,
    pub uptime_s: Option<f64>,
    pub alerts: Option<usize>,
}

/// The last day, as recorded.
#[derive(Clone)]
pub struct Day {
    pub recorded_s: f64,
    pub dropouts: usize,
    pub lost_s: f64,
    pub gb: f64,
}

pub struct Compare(Loader<Vec<String>, Vec<Day>>);

impl Default for Compare {
    fn default() -> Self {
        Self(Loader::new(Duration::from_secs(60)))
    }
}

fn read_day(store: &Store, dish: &str) -> Result<Day, String> {
    let now = now_ms();
    let from = now - DAY_MS;
    let (energy, _) = store
        .minutes(dish, (from / 1000.0) as i64, (now / 1000.0) as i64)
        .map_err(unread)?;
    let events = store.events(dish).map_err(unread)?;
    let dropouts: Vec<_> = events
        .iter()
        .filter(|event| event.start_ms >= from && is_dropout(event))
        .collect();
    let bits = |minute: &uplook_core::energy_buckets::MinuteBucket| {
        minute.downlink_bits.unwrap_or(0.0) + minute.uplink_bits.unwrap_or(0.0)
    };
    Ok(Day {
        recorded_s: energy.iter().map(|minute| minute.samples).sum(),
        dropouts: dropouts.len(),
        lost_s: dropouts.iter().map(|event| event.duration_ms).sum::<f64>() / 1000.0,
        gb: energy.iter().map(bits).sum::<f64>() / 8e9,
    })
}

impl Compare {
    pub fn reset(&mut self) {
        self.0.forget();
    }

    /// `demo_days` stands in for the disk. Returns the dish the user asked to open.
    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        dishes: &[Glance],
        chosen: Option<&str>,
        demo_days: Option<&[Day]>,
    ) -> Option<String> {
        let mut open = None;
        let ids: Vec<String> = dishes.iter().map(|dish| dish.id.clone()).collect();
        let read = match demo_days {
            Some(days) => Some(Ok(days.to_vec())),
            None => {
                let wanted = ids.clone();
                let read = self.0.get(ui.ctx(), &ids, move |store| {
                    wanted.iter().map(|id| read_day(store, id)).collect()
                });
                read.cloned()
            }
        };
        egui::ScrollArea::vertical().show(ui, |ui| {
            if dishes.is_empty() {
                note(ui, "Your account has not listed any dishes yet.");
                return;
            }
            let fits = ((ui.available_width() / 300.0) as usize)
                .clamp(1, 3)
                .min(dishes.len());
            for (row, dishes) in dishes.chunks(fits).enumerate() {
                ui.columns(fits, |columns| {
                    for (at, dish) in dishes.iter().enumerate() {
                        let day = read
                            .as_ref()
                            .and_then(|read| read.as_ref().ok()?.get(row * fits + at));
                        let is_chosen = chosen == Some(dish.id.as_str());
                        if glance(&mut columns[at], dish, day, is_chosen, demo_days.is_none()) {
                            open = Some(dish.id.clone());
                        }
                    }
                });
                ui.add_space(12.0);
            }
            if let Some(Err(error)) = &read {
                ui.label(RichText::new(error).color(critical()));
            }
            note(
                ui,
                "Live figures are the averages each dish sends Starlink, renewed every minute. \
                 The last 24 hours come from background recording.",
            );
        });
        open
    }
}

fn glance(
    ui: &mut egui::Ui,
    dish: &Glance,
    day: Option<&Day>,
    is_chosen: bool,
    can_open: bool,
) -> bool {
    let edge = if is_chosen { down() } else { outline() };
    let mut open = false;
    egui::Frame::new()
        .fill(surface())
        .stroke(Stroke::new(1.0, edge.gamma_multiply(0.6)))
        .corner_radius(CornerRadius::same(14))
        .inner_margin(Margin::symmetric(16, 14))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.add(
                egui::Label::new(RichText::new(&dish.name).color(text()).strong().size(16.0))
                    .truncate(),
            );
            let (color, text) = if dish.is_quiet {
                (amber(), "Off or not reporting")
            } else {
                (good(), "Reporting")
            };
            status_text(ui, color, text);
            let heard = if dish.reported_ms > 0.0 {
                format!("Last heard from {}", time_since(dish.reported_ms))
            } else {
                "Not heard from yet".to_owned()
            };
            note(ui, heard);
            ui.add_space(8.0);
            // An old average is not what a dish that is off is doing now.
            let live = |value: Option<f64>, show: &dyn Fn(f64) -> String| {
                let value = value.filter(|_| !dish.is_quiet);
                value.map_or("—".to_owned(), show)
            };
            let mbps = |v: f64| format!("{v:.1} Mbps");
            fact(ui, "Download", &live(dish.down_mbps, &mbps), down());
            fact(ui, "Upload", &live(dish.up_mbps, &mbps), up());
            let latency = live(dish.latency_ms, &|v| format!("{v:.0} ms"));
            fact(ui, "Latency", &latency, crate::look::text());
            let replies = live(dish.ping_loss, &|v| {
                format!("{:.1}%", (1.0 - v).clamp(0.0, 1.0) * 100.0)
            });
            fact(ui, "Ping replies", &replies, crate::look::text());
            let (quality, quality_color) =
                signal_quality_label(dish.signal.filter(|_| !dish.is_quiet));
            fact(ui, "Signal", quality, quality_color);
            let blocked = live(dish.obstructed_pct, &|v| format!("{v:.2}%"));
            fact(ui, "Obstructed", &blocked, crate::look::text());
            fact(
                ui,
                "Uptime",
                &live(dish.uptime_s, &duration),
                crate::look::text(),
            );
            let alerts = dish.alerts.filter(|_| !dish.is_quiet);
            let (text, color) = match alerts {
                None => ("—".to_owned(), crate::look::text()),
                Some(0) => ("None".to_owned(), good()),
                Some(count) => (count.to_string(), amber()),
            };
            fact(ui, "Alerts", &text, color);
            ui.add_space(8.0);
            ui.label(RichText::new("Last 24 hours").color(muted()).size(12.5));
            match day {
                Some(day) if day.recorded_s > 0.0 || day.dropouts > 0 => {
                    let lost = match day.dropouts {
                        0 => "None".to_owned(),
                        count => format!("{count}, {} in all", duration(day.lost_s)),
                    };
                    fact(ui, "Dropouts", &lost, crate::look::text());
                    fact(ui, "Data", &gb(day.gb), crate::look::text());
                    fact(ui, "Recorded", &duration(day.recorded_s), muted());
                }
                Some(_) => note(ui, "Nothing recorded."),
                None => note(ui, "—"),
            }
            ui.add_space(10.0);
            if is_chosen {
                note(ui, "Shown on the other pages");
            } else if can_open {
                // A row of its own, or the column would stretch it.
                ui.horizontal(|ui| open = outlined_button(ui, "Open this dish").clicked());
            }
        });
    open
}
