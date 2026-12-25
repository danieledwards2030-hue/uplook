//! On-demand Starlink router speed test page.
//! Sends `startSpeedtest` once when clicked, then polls `getSpeedtestStatus` every ~1.5s
//! strictly while `running` is true (stopping immediately on completion, error, cancel,
//! dish switch, or ~90s timeout).

use crate::account::{AccountFeed, SpeedTestReply};
use crate::look::{
    AMBER, CANVAS, CRITICAL, DOWN, GOOD, MUTED, OUTLINE, PRIMARY, SURFACE_ALT, TEXT, TRACK, UP,
    card, card_header, chip, duration, kpi_box, outlined_button, primary_button, status_text,
    warning_icon,
};
use eframe::egui::{
    self, Align2, Color32, CornerRadius, FontId, Margin, Pos2, Rect, RichText, Sense, Stroke, Vec2,
};
use serde_json::Value;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

const POLL_EVERY: Duration = Duration::from_millis(1500);
const TIMEOUT: Duration = Duration::from_secs(90);
/// Brief grace window when a router takes a moment after `startSpeedtest` to flip `running: true`.
const START_GRACE: Duration = Duration::from_secs(5);

#[derive(Clone, Debug, Default)]
struct DirectionResult {
    samples_mbps: Vec<f64>,
    err: Option<String>,
}

impl DirectionResult {
    fn typical(&self) -> Option<f64> {
        median(&self.samples_mbps)
    }

    fn best(&self) -> Option<f64> {
        self.samples_mbps.iter().copied().reduce(f64::max)
    }
}

#[derive(Clone, Debug, Default)]
struct SpeedTestReading {
    running: bool,
    id: Option<u64>,
    down: DirectionResult,
    up: DirectionResult,
}

#[derive(Clone, Debug)]
struct CompletedResult {
    down: DirectionResult,
    up: DirectionResult,
    elapsed_s: f64,
    id: Option<u64>,
}

enum Phase {
    Idle {
        note: Option<String>,
    },
    Starting {
        started_at: Instant,
    },
    Running {
        started_at: Instant,
        saw_running: bool,
        reading: SpeedTestReading,
        next_poll: Instant,
        poll_in_flight: bool,
    },
    Done(CompletedResult),
    Failed {
        message: String,
        elapsed_s: f64,
        partial: Option<SpeedTestReading>,
    },
}

pub struct SpeedTest {
    phase: Phase,
    run_id: u64,
    active_dish: Option<String>,
    active_router: Option<String>,
    tx: Option<Sender<SpeedTestReply>>,
    rx: Option<Receiver<SpeedTestReply>>,
}

impl Default for SpeedTest {
    fn default() -> Self {
        Self {
            phase: Phase::Idle { note: None },
            run_id: 0,
            active_dish: None,
            active_router: None,
            tx: None,
            rx: None,
        }
    }
}

impl SpeedTest {
    /// Reset immediately whenever the selected dish changes so stale polls never leak.
    pub fn sync_dish(&mut self, dish_id: Option<&str>) {
        if self.active_dish.as_deref() != dish_id {
            let was_running = matches!(self.phase, Phase::Starting { .. } | Phase::Running { .. });
            self.run_id += 1;
            self.tx = None;
            self.rx = None;
            self.active_dish = dish_id.map(str::to_owned);
            self.active_router = None;
            self.phase = Phase::Idle {
                note: was_running.then(|| "Cancelled because you switched dishes.".into()),
            };
        }
    }

    /// Drive active speed test polling and handle replies. Called from `App::logic`.
    pub fn tick(&mut self, ctx: &egui::Context, account: Option<&AccountFeed>) {
        let Some(account) = account else {
            if matches!(self.phase, Phase::Starting { .. } | Phase::Running { .. }) {
                self.run_id += 1;
                self.tx = None;
                self.rx = None;
                self.active_dish = None;
                self.active_router = None;
                self.phase = Phase::Idle { note: None };
            }
            return;
        };

        let dish_id = account.dish();
        self.sync_dish(dish_id.as_deref());

        // Drain replies matching the active run and dish.
        while let Some(reply) = self.rx.as_ref().and_then(|rx| rx.try_recv().ok()) {
            if reply.run_id != self.run_id
                || self.active_dish.as_deref() != Some(reply.dish_id.as_str())
            {
                continue;
            }
            self.handle_reply(reply);
        }

        // Check timeout and poll schedule.
        match &mut self.phase {
            Phase::Starting { started_at } => {
                if started_at.elapsed() >= TIMEOUT {
                    let elapsed_s = started_at.elapsed().as_secs_f64();
                    self.run_id += 1;
                    self.tx = None;
                    self.rx = None;
                    self.phase = Phase::Failed {
                        message: "Timed out after 90 seconds waiting for the router to start the speed test.".into(),
                        elapsed_s,
                        partial: None,
                    };
                } else {
                    ctx.request_repaint_after(Duration::from_millis(200));
                }
            }
            Phase::Running {
                started_at,
                next_poll,
                poll_in_flight,
                reading,
                ..
            } => {
                if started_at.elapsed() >= TIMEOUT {
                    let elapsed_s = started_at.elapsed().as_secs_f64();
                    let partial = reading.clone();
                    self.run_id += 1;
                    self.tx = None;
                    self.rx = None;
                    self.phase = Phase::Failed {
                        message: "Timed out after 90 seconds waiting for the speed test to finish."
                            .into(),
                        elapsed_s,
                        partial: Some(partial),
                    };
                    return;
                }
                if !*poll_in_flight
                    && Instant::now() >= *next_poll
                    && let (Some(dish), Some(router), Some(tx)) = (
                        self.active_dish.clone(),
                        self.active_router.clone(),
                        self.tx.clone(),
                    )
                {
                    *poll_in_flight = true;
                    account.poll_speed_test(dish, router, self.run_id, tx);
                }
                let wait = next_poll
                    .saturating_duration_since(Instant::now())
                    .min(Duration::from_millis(250));
                ctx.request_repaint_after(wait);
            }
            _ => {}
        }
    }

    pub fn trigger_start(&mut self, account: &AccountFeed) -> bool {
        let (dish_id, main_router) = {
            let ov = account.overview();
            (ov.dish.clone(), ov.main_router.clone())
        };
        let (Some(dish), Ok(router)) = (dish_id, main_router) else {
            return false;
        };
        self.start(account, dish, router);
        true
    }

    pub fn is_running_with_samples(&self) -> bool {
        matches!(
            &self.phase,
            Phase::Running { reading, .. }
                if !reading.down.samples_mbps.is_empty() || !reading.up.samples_mbps.is_empty()
        )
    }

    pub fn is_done(&self) -> bool {
        matches!(self.phase, Phase::Done(_) | Phase::Failed { .. })
    }

    fn start(&mut self, account: &AccountFeed, dish_id: String, router_id: String) {
        self.run_id += 1;
        let (tx, rx) = channel();
        self.tx = Some(tx.clone());
        self.rx = Some(rx);
        self.active_dish = Some(dish_id.clone());
        self.active_router = Some(router_id.clone());
        self.phase = Phase::Starting {
            started_at: Instant::now(),
        };
        account.start_speed_test(dish_id, router_id, self.run_id, tx);
    }

    fn cancel(&mut self) {
        self.run_id += 1;
        self.tx = None;
        self.rx = None;
        self.phase = Phase::Idle {
            note: Some(
                "Stopped watching this speed test. If already started, the router may finish on its own."
                    .into(),
            ),
        };
    }

    fn handle_reply(&mut self, reply: SpeedTestReply) {
        match reply.outcome {
            crate::account::SpeedTestOutcome::Started => {
                if let Phase::Starting { started_at } = &self.phase {
                    let started_at = *started_at;
                    self.phase = Phase::Running {
                        started_at,
                        saw_running: false,
                        reading: SpeedTestReading::default(),
                        next_poll: Instant::now() + POLL_EVERY,
                        poll_in_flight: false,
                    };
                }
            }
            crate::account::SpeedTestOutcome::Status(value) => {
                let parsed = parse_status(&value);
                let (started_at, saw_running) = match &self.phase {
                    Phase::Running {
                        started_at,
                        saw_running,
                        ..
                    } => (*started_at, *saw_running),
                    _ => return,
                };
                let elapsed_s = started_at.elapsed().as_secs_f64();
                let has_data =
                    !parsed.down.samples_mbps.is_empty() || !parsed.up.samples_mbps.is_empty();
                let has_err = parsed.down.err.is_some() || parsed.up.err.is_some();

                if parsed.running {
                    self.phase = Phase::Running {
                        started_at,
                        saw_running: true,
                        reading: parsed,
                        next_poll: Instant::now() + POLL_EVERY,
                        poll_in_flight: false,
                    };
                    return;
                }

                // If the router hasn't flipped `running` yet and returned completely empty
                // status within the first few seconds, give it a brief grace window.
                if !saw_running && !has_data && !has_err && started_at.elapsed() < START_GRACE {
                    self.phase = Phase::Running {
                        started_at,
                        saw_running: false,
                        reading: parsed,
                        next_poll: Instant::now() + POLL_EVERY,
                        poll_in_flight: false,
                    };
                    return;
                }

                // Done or errored — stop polling immediately.
                self.tx = None;
                self.rx = None;
                self.run_id += 1;
                if has_err && !has_data {
                    let msg = format_errors(&parsed.down.err, &parsed.up.err);
                    self.phase = Phase::Failed {
                        message: msg,
                        elapsed_s,
                        partial: Some(parsed),
                    };
                } else if !has_data {
                    self.phase = Phase::Failed {
                        message: "The router finished without reporting any speed measurements."
                            .into(),
                        elapsed_s,
                        partial: None,
                    };
                } else {
                    self.phase = Phase::Done(CompletedResult {
                        down: parsed.down,
                        up: parsed.up,
                        elapsed_s,
                        id: parsed.id,
                    });
                }
            }
            crate::account::SpeedTestOutcome::Failed(message) => {
                let (elapsed_s, partial) = match &self.phase {
                    Phase::Starting { started_at } => (started_at.elapsed().as_secs_f64(), None),
                    Phase::Running {
                        started_at,
                        reading,
                        ..
                    } => (started_at.elapsed().as_secs_f64(), Some(reading.clone())),
                    _ => (0.0, None),
                };
                self.run_id += 1;
                self.tx = None;
                self.rx = None;
                self.phase = Phase::Failed {
                    message,
                    elapsed_s,
                    partial,
                };
            }
        }
    }

    /// Render the Speed test page.
    pub fn show(&mut self, ui: &mut egui::Ui, account: &AccountFeed) {
        let (dish_id, dish_label, main_router, loading) = {
            let ov = account.overview();
            let label = ov
                .dish_names
                .get(ov.chosen)
                .and_then(|n| n.as_deref())
                .map(str::to_owned)
                .or_else(|| ov.dish.as_ref().map(|_| format!("Dish {}", ov.chosen + 1)));
            (ov.dish.clone(), label, ov.main_router.clone(), ov.loading)
        };
        self.sync_dish(dish_id.as_deref());

        let is_active = matches!(self.phase, Phase::Starting { .. } | Phase::Running { .. });
        let is_bypass = main_router
            .as_ref()
            .err()
            .is_some_and(|msg| msg.to_ascii_lowercase().contains("bypass"));
        let ready_router = match (&dish_id, &main_router) {
            (Some(dish), Ok(router)) => Some((dish.clone(), router.clone())),
            _ => None,
        };

        egui::ScrollArea::vertical().show(ui, |ui| {
            // Top data-use warning banner
            egui::Frame::new()
                .fill(AMBER.gamma_multiply(0.11))
                .corner_radius(CornerRadius::same(14))
                .inner_margin(Margin::symmetric(16, 12))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 10.0;
                        let (icon_rect, _) =
                            ui.allocate_exact_size(Vec2::splat(20.0), Sense::hover());
                        warning_icon(ui.painter(), icon_rect, AMBER);
                        ui.vertical(|ui| {
                            ui.label(
                                RichText::new("Uses a few hundred MB of data")
                                    .strong()
                                    .color(AMBER)
                                    .size(13.0),
                            );
                            ui.label(
                                RichText::new(
                                    "A speed test runs on your Starlink router against the internet \
                                     and can consume a few hundred MB of your plan allowance.",
                                )
                                .color(TEXT)
                                .size(12.5),
                            );
                        });
                    });
                });

            ui.add_space(12.0);

            // Control card
            let mut action_start = None;
            let mut action_cancel = false;

            card_header(
                ui,
                "Speed test",
                |ui| {
                    if is_active {
                        if outlined_button(ui, "Cancel").clicked() {
                            action_cancel = true;
                        }
                    } else {
                        let label = match self.phase {
                            Phase::Done(_) | Phase::Failed { .. } => "Run again",
                            _ => "Start speed test",
                        };
                        ui.add_enabled_ui(ready_router.is_some(), |ui| {
                            if primary_button(ui, label).clicked() {
                                action_start = ready_router.clone();
                            }
                        });
                    }
                },
                |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing.x = 12.0;
                        if let Some(name) = &dish_label {
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 5.0;
                                ui.label(RichText::new("Dish").color(MUTED).size(12.5));
                                ui.label(RichText::new(name).color(TEXT).strong().size(12.5));
                            });
                        }
                        match &main_router {
                            Ok(_) => {
                                status_text(ui, GOOD, "Main router ready");
                            }
                            Err(_) if is_bypass => {
                                status_text(ui, AMBER, "Bypass mode");
                            }
                            Err(_) if loading => {
                                status_text(ui, MUTED, "Checking dish…");
                            }
                            Err(_) => {
                                status_text(ui, AMBER, "No main router");
                            }
                        }
                    });

                    if let Err(reason) = &main_router {
                        ui.add_space(8.0);
                        let (title, body, color) = if is_bypass {
                            (
                                "Router is in bypass mode",
                                "Starlink's router cannot run a speed test while bypass mode is enabled. \
                                 Run a test from a device behind your own router instead.",
                                AMBER,
                            )
                        } else {
                            (
                                "No main router available",
                                reason.as_str(),
                                MUTED,
                            )
                        };
                        egui::Frame::new()
                            .fill(color.gamma_multiply(0.10))
                            .corner_radius(CornerRadius::same(12))
                            .inner_margin(Margin::symmetric(14, 10))
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.label(RichText::new(title).strong().color(color).size(12.5));
                                ui.label(RichText::new(body).color(TEXT).size(12.5));
                            });
                    }
                },
            );

            if action_cancel {
                self.cancel();
            } else if let Some((dish, router)) = action_start {
                self.start(account, dish, router);
            }

            ui.add_space(12.0);

            // Phase-specific body
            match &self.phase {
                Phase::Idle { note } => {
                    card(ui, "Ready", |ui| {
                        if let Some(note) = note {
                            ui.label(RichText::new(note).color(AMBER).size(12.5));
                            ui.add_space(6.0);
                        }
                        ui.label(
                            RichText::new(
                                "Click Start speed test to measure download and upload speeds directly \
                                 from your Starlink router. Uplook reports the typical (median) and \
                                 best (peak) throughput across the router's samples.",
                            )
                            .color(MUTED)
                            .size(13.0),
                        );
                    });
                }
                Phase::Starting { started_at } => {
                    card(ui, "Starting speed test…", |ui| {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label(
                                RichText::new(format!(
                                    "Asking the router to begin ({}).",
                                    duration(started_at.elapsed().as_secs_f64())
                                ))
                                .color(TEXT)
                                .size(13.0),
                            );
                        });
                        ui.add_space(8.0);
                        progress_bar(ui, 0.08, true);
                    });
                }
                Phase::Running {
                    started_at,
                    reading,
                    ..
                } => {
                    let elapsed = started_at.elapsed().as_secs_f64();
                    card_header(
                        ui,
                        "Running speed test",
                        |ui| {
                            ui.spacing_mut().item_spacing.x = 8.0;
                            let (rect, _) =
                                ui.allocate_exact_size(Vec2::splat(14.0), Sense::hover());
                            let t = ui.input(|i| i.time) as f32 * 4.5;
                            let center = rect.center();
                            let r = 5.5;
                            let pts: Vec<Pos2> = (0..=16)
                                .map(|i| {
                                    let a = t + (i as f32 / 16.0) * std::f32::consts::PI * 1.45;
                                    Pos2::new(center.x + a.cos() * r, center.y + a.sin() * r)
                                })
                                .collect();
                            ui.painter().circle_stroke(center, r, Stroke::new(1.8, TRACK));
                            ui.painter().line(pts, Stroke::new(2.0, PRIMARY));
                            ui.ctx().request_repaint();
                            ui.label(
                                RichText::new(format!("Elapsed {}", duration(elapsed)))
                                    .color(MUTED)
                                    .size(12.5),
                            );
                        },
                        |ui| {
                            let approx_frac = (elapsed / 30.0).clamp(0.08, 0.96) as f32;
                            progress_bar(ui, approx_frac, true);
                            ui.add_space(14.0);
                            kpi_row(ui, &reading.down, &reading.up);
                            ui.add_space(14.0);
                            sample_bars_card(ui, &reading.down, &reading.up);
                        },
                    );
                }
                Phase::Done(result) => {
                    card_header(
                        ui,
                        "Speed test results",
                        |ui| {
                            ui.spacing_mut().item_spacing.x = 8.0;
                            chip(ui, GOOD, "Complete");
                            ui.label(
                                RichText::new(duration(result.elapsed_s))
                                    .color(MUTED)
                                    .size(12.0),
                            );
                        },
                        |ui| {
                            kpi_row(ui, &result.down, &result.up);
                            if result.down.err.is_some() || result.up.err.is_some() {
                                ui.add_space(10.0);
                                let msg = format_errors(&result.down.err, &result.up.err);
                                ui.label(RichText::new(msg).color(AMBER).size(12.5));
                            }
                            ui.add_space(14.0);
                            sample_bars_card(ui, &result.down, &result.up);
                            ui.add_space(8.0);
                            let mut meta = format!(
                                "{} download samples · {} upload samples · Typical = median, Best = max",
                                result.down.samples_mbps.len(),
                                result.up.samples_mbps.len()
                            );
                            if let Some(id) = result.id {
                                meta.push_str(&format!(" · Run #{id}"));
                            }
                            ui.label(RichText::new(meta).color(MUTED).size(11.5));
                        },
                    );
                }
                Phase::Failed {
                    message,
                    elapsed_s,
                    partial,
                } => {
                    card_header(
                        ui,
                        "Speed test failed",
                        |ui| {
                            chip(ui, CRITICAL, "Error");
                        },
                        |ui| {
                            egui::Frame::new()
                                .fill(CRITICAL.gamma_multiply(0.12))
                                .corner_radius(CornerRadius::same(12))
                                .inner_margin(Margin::symmetric(14, 12))
                                .show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    ui.label(RichText::new(message).color(TEXT).size(13.0));
                                    if *elapsed_s > 0.0 {
                                        ui.add_space(4.0);
                                        ui.label(
                                            RichText::new(format!(
                                                "Stopped after {}.",
                                                duration(*elapsed_s)
                                            ))
                                            .color(MUTED)
                                            .size(11.5),
                                        );
                                    }
                                });
                            if let Some(partial) = partial
                                && (!partial.down.samples_mbps.is_empty()
                                    || !partial.up.samples_mbps.is_empty())
                            {
                                ui.add_space(12.0);
                                kpi_row(ui, &partial.down, &partial.up);
                                ui.add_space(12.0);
                                sample_bars_card(ui, &partial.down, &partial.up);
                            }
                        },
                    );
                }
            }
        });
    }
}

fn kpi_row(ui: &mut egui::Ui, down: &DirectionResult, up: &DirectionResult) {
    let fmt = |v: Option<f64>| v.map_or("—".into(), |mbps| format!("{mbps:.1} Mbps"));
    ui.scope(|ui| {
        ui.spacing_mut().item_spacing.x = 12.0;
        ui.columns(4, |cols| {
            kpi_box(
                &mut cols[0],
                "Download · Typical",
                &fmt(down.typical()),
                DOWN,
            );
            kpi_box(&mut cols[1], "Download · Best", &fmt(down.best()), DOWN);
            kpi_box(&mut cols[2], "Upload · Typical", &fmt(up.typical()), UP);
            kpi_box(&mut cols[3], "Upload · Best", &fmt(up.best()), UP);
        });
    });
}

fn progress_bar(ui: &mut egui::Ui, frac: f32, active: bool) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 6.0), Sense::hover());
    let p = ui.painter();
    p.rect_filled(rect, CornerRadius::same(99), TRACK);
    let fill_w = (rect.width() * frac.clamp(0.0, 1.0)).max(6.0);
    let fill_rect = Rect::from_min_size(rect.min, Vec2::new(fill_w, rect.height()));
    p.rect_filled(
        fill_rect,
        CornerRadius::same(99),
        if active { PRIMARY } else { GOOD },
    );
}

fn sample_bars_card(ui: &mut egui::Ui, down: &DirectionResult, up: &DirectionResult) {
    ui.scope(|ui| {
        ui.spacing_mut().item_spacing.x = 14.0;
        ui.columns(2, |cols| {
            direction_bars(
                &mut cols[0],
                "Download samples (Mbps)",
                &down.samples_mbps,
                DOWN,
            );
            direction_bars(&mut cols[1], "Upload samples (Mbps)", &up.samples_mbps, UP);
        });
    });
}

fn direction_bars(ui: &mut egui::Ui, title: &str, samples: &[f64], color: Color32) {
    egui::Frame::new()
        .fill(SURFACE_ALT)
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::same(12))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(RichText::new(title).color(MUTED).size(12.0).strong());
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let count = if samples.is_empty() {
                        "waiting".into()
                    } else {
                        format!("{} pts", samples.len())
                    };
                    ui.label(RichText::new(count).color(MUTED).size(11.0));
                });
            });
            ui.add_space(6.0);
            let (rect, _) =
                ui.allocate_exact_size(Vec2::new(ui.available_width(), 120.0), Sense::hover());
            let p = ui.painter();
            p.rect_filled(rect, CornerRadius::same(8), CANVAS);

            if samples.is_empty() {
                p.text(
                    rect.center(),
                    Align2::CENTER_CENTER,
                    "No samples yet",
                    FontId::proportional(12.0),
                    MUTED,
                );
                return;
            }

            let max_val = samples.iter().copied().fold(0.0_f64, f64::max).max(10.0);
            let pad = 10.0;
            let plot = rect.shrink2(Vec2::new(pad, 14.0));

            // Horizontal reference lines
            for frac in [0.25_f32, 0.5, 0.75] {
                let y = plot.bottom() - plot.height() * frac;
                p.hline(
                    plot.x_range(),
                    y,
                    Stroke::new(1.0, OUTLINE.gamma_multiply(0.28)),
                );
            }

            let n = samples.len();
            let gap = 4.0;
            let slot_w = (plot.width() / n.max(1) as f32).min(36.0);
            let bar_w = (slot_w - gap).max(3.0);
            let total_w = slot_w * n as f32;
            let start_x = plot.left() + (plot.width() - total_w) * 0.5 + gap * 0.5;

            for (i, &val) in samples.iter().enumerate() {
                let frac = (val / max_val).clamp(0.02, 1.0) as f32;
                let h = plot.height() * frac;
                let x = start_x + i as f32 * slot_w;
                let bar = Rect::from_min_max(
                    Pos2::new(x, plot.bottom() - h),
                    Pos2::new(x + bar_w, plot.bottom()),
                );
                p.rect_filled(bar, CornerRadius::same(3), color.gamma_multiply(0.88));
            }

            p.text(
                Pos2::new(rect.left() + 8.0, rect.top() + 3.0),
                Align2::LEFT_TOP,
                format!("max {max_val:.1}"),
                FontId::proportional(10.0),
                MUTED,
            );
        });
}

fn parse_status(reply: &Value) -> SpeedTestReading {
    let status = reply
        .get("status")
        .filter(|v| v.is_object())
        .unwrap_or(reply);
    SpeedTestReading {
        running: status["running"].as_bool().unwrap_or(false),
        id: uplook_cloud::number(&status["id"]).map(|n| n as u64),
        down: parse_direction(&status["down"]),
        up: parse_direction(&status["up"]),
    }
}

fn parse_direction(val: &Value) -> DirectionResult {
    if !val.is_object() {
        return DirectionResult::default();
    }
    let samples_mbps = val["throughputsMbps"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(uplook_cloud::number)
        .filter(|n| *n >= 0.0)
        .collect();
    let err = parse_error(&val["err"]).map(str::to_owned);
    DirectionResult { samples_mbps, err }
}

fn parse_error(val: &Value) -> Option<&'static str> {
    if val.is_null() {
        return None;
    }
    if let Some(s) = val.as_str() {
        return match s {
            "" | "SPEEDTEST_ERROR_NONE" | "NONE" => None,
            "SPEEDTEST_ERROR_TOKEN" | "TOKEN" => {
                Some("Could not get a speed test token from Starlink. Try again shortly.")
            }
            "SPEEDTEST_ERROR_API" | "API" => {
                Some("The Starlink speed test service returned an error. Try again later.")
            }
            "SPEEDTEST_ERROR_NO_RESULT" | "NO_RESULT" => {
                Some("The router finished without reporting any speed measurements.")
            }
            "SPEEDTEST_ERROR_OFFLINE" | "OFFLINE" => {
                Some("The router appears offline and cannot reach the speed test server.")
            }
            _ => Some("The router reported an unknown speed test error."),
        };
    }
    if let Some(code) = val.as_u64() {
        return match code {
            0 => None,
            2 => Some("Could not get a speed test token from Starlink. Try again shortly."),
            3 => Some("The Starlink speed test service returned an error. Try again later."),
            4 => Some("The router finished without reporting any speed measurements."),
            5 => Some("The router appears offline and cannot reach the speed test server."),
            _ => Some("The router reported an unknown speed test error."),
        };
    }
    None
}

fn format_errors(down: &Option<String>, up: &Option<String>) -> String {
    match (down, up) {
        (Some(d), Some(u)) if d == u => d.clone(),
        (Some(d), Some(u)) => format!("Download: {d} Upload: {u}"),
        (Some(d), None) => format!("Download: {d}"),
        (None, Some(u)) => format!("Upload: {u}"),
        (None, None) => "The router reported a speed test error.".into(),
    }
}

fn median(values: &[f64]) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    let mut sorted = values.to_vec();
    sorted.sort_by(f64::total_cmp);
    let mid = sorted.len() / 2;
    if sorted.len().is_multiple_of(2) {
        Some((sorted[mid - 1] + sorted[mid]) * 0.5)
    } else {
        Some(sorted[mid])
    }
}
