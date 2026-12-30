//! On-demand Starlink router speed test page.
//! Before starting, sends one `getSpeedtestStatus` check to follow any test already
//! running and record the previous test's id / sample fingerprint. Only sends
//! `startSpeedtest` once when idle, then polls `getSpeedtestStatus` every ~1.5s
//! strictly while active (stopping immediately on completion, error, cancel, dish
//! switch, or ~90s timeout).

use crate::account::{AccountFeed, SpeedTestOutcome, SpeedTestReply};
use crate::look::{
    amber, canvas, card, card_header, chip, critical, down, duration, good, kpi_box, muted,
    outline, outlined_button, primary, primary_button, status_text, surface_alt, text, track, up,
    warning_icon,
};
use eframe::egui::{
    self, Align2, Color32, CornerRadius, FontId, Margin, Pos2, Rect, RichText, Sense, Stroke, Vec2,
};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

const POLL_EVERY: Duration = Duration::from_millis(1500);
const TIMEOUT: Duration = Duration::from_secs(90);
/// Wait up to 10s after `startSpeedtest` for the router to leave the stale pre-start result.
const START_GRACE: Duration = Duration::from_secs(10);
/// Allow up to 3 consecutive failed status checks before failing (never retries `startSpeedtest`).
const MAX_POLL_FAILURES: u32 = 3;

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
    /// `None` when omitted or `0` (proto3 default).
    id: Option<u64>,
    down: DirectionResult,
    up: DirectionResult,
}

impl SpeedTestReading {
    fn fingerprint(&self) -> Vec<u64> {
        let mut fp =
            Vec::with_capacity(self.down.samples_mbps.len() + self.up.samples_mbps.len() + 1);
        fp.push(self.down.samples_mbps.len() as u64);
        fp.extend(
            self.down
                .samples_mbps
                .iter()
                .map(|v| (v * 100.0).round() as u64),
        );
        fp.extend(
            self.up
                .samples_mbps
                .iter()
                .map(|v| (v * 100.0).round() as u64),
        );
        fp.extend([self.down.err.is_some(), self.up.err.is_some()].map(u64::from));
        fp
    }

    fn is_empty(&self) -> bool {
        let nothing = |way: &DirectionResult| way.samples_mbps.is_empty() && way.err.is_none();
        nothing(&self.down) && nothing(&self.up)
    }

    fn is_stale(&self, baseline_id: Option<u64>, baseline_fp: &[u64]) -> bool {
        if let Some(base_id) = baseline_id {
            if self.id == Some(base_id) {
                return true;
            }
        } else if self.id.is_none() && self.fingerprint() == baseline_fp {
            return true;
        }
        false
    }
}

#[derive(Clone, Debug)]
struct CompletedResult {
    down: DirectionResult,
    up: DirectionResult,
    elapsed_s: f64,
    completed_ms: f64,
    id: Option<u64>,
    attached: bool,
}

#[derive(Clone, Debug)]
pub enum SpeedTestSummary {
    Running {
        elapsed_s: f64,
        down_typical: Option<f64>,
        up_typical: Option<f64>,
    },
    Done {
        completed_ms: f64,
        down_typical: Option<f64>,
        up_typical: Option<f64>,
    },
    Failed,
    Idle,
}

#[derive(Clone, Debug, Default)]
struct RouterMemory {
    last_id: Option<u64>,
    last_fp: Vec<u64>,
}

enum Phase {
    Idle {
        note: Option<String>,
    },
    /// Pre-start `getSpeedtestStatus` check before sending `startSpeedtest`.
    Checking {
        started_at: Instant,
    },
    Starting {
        started_at: Instant,
        baseline_id: Option<u64>,
        baseline_fp: Vec<u64>,
    },
    Running {
        started_at: Instant,
        attached: bool,
        saw_running: bool,
        saw_new_result: bool,
        baseline_id: Option<u64>,
        baseline_fp: Vec<u64>,
        reading: SpeedTestReading,
        next_poll: Instant,
        poll_in_flight: bool,
        consecutive_failures: u32,
        retry_note: Option<String>,
        info_note: Option<String>,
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
    router_memory: HashMap<String, RouterMemory>,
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
            router_memory: HashMap::new(),
        }
    }
}

impl SpeedTest {
    /// Reset immediately whenever the selected dish changes so stale polls never leak.
    pub fn sync_dish(&mut self, dish_id: Option<&str>) {
        if self.active_dish.as_deref() != dish_id {
            let was_running = matches!(
                self.phase,
                Phase::Checking { .. } | Phase::Starting { .. } | Phase::Running { .. }
            );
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
            if matches!(
                self.phase,
                Phase::Checking { .. } | Phase::Starting { .. } | Phase::Running { .. }
            ) {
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
            self.handle_reply(account, reply);
        }

        // Check timeouts and poll schedule.
        match &mut self.phase {
            Phase::Checking { started_at, .. } | Phase::Starting { started_at, .. } => {
                if started_at.elapsed() >= TIMEOUT {
                    let elapsed_s = started_at.elapsed().as_secs_f64();
                    self.run_id += 1;
                    self.tx = None;
                    self.rx = None;
                    self.phase = Phase::Failed {
                        message: "Timed out after 90 seconds waiting for the router to respond."
                            .into(),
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

    pub fn summary(&self) -> SpeedTestSummary {
        match &self.phase {
            Phase::Checking { started_at } => SpeedTestSummary::Running {
                elapsed_s: started_at.elapsed().as_secs_f64(),
                down_typical: None,
                up_typical: None,
            },
            Phase::Starting { started_at, .. } => SpeedTestSummary::Running {
                elapsed_s: started_at.elapsed().as_secs_f64(),
                down_typical: None,
                up_typical: None,
            },
            Phase::Running {
                started_at,
                reading,
                ..
            } => SpeedTestSummary::Running {
                elapsed_s: started_at.elapsed().as_secs_f64(),
                down_typical: reading.down.typical(),
                up_typical: reading.up.typical(),
            },
            Phase::Done(res) => SpeedTestSummary::Done {
                completed_ms: res.completed_ms,
                down_typical: res.down.typical(),
                up_typical: res.up.typical(),
            },
            Phase::Failed { .. } => SpeedTestSummary::Failed,
            Phase::Idle { .. } => SpeedTestSummary::Idle,
        }
    }

    /// Always run one `getSpeedtestStatus` check before sending `startSpeedtest`.
    fn begin_check(&mut self, account: &AccountFeed, dish_id: String, router_id: String) {
        self.run_id += 1;
        let (tx, rx) = channel();
        self.tx = Some(tx.clone());
        self.rx = Some(rx);
        self.active_dish = Some(dish_id.clone());
        self.active_router = Some(router_id.clone());
        self.phase = Phase::Checking {
            started_at: Instant::now(),
        };
        account.poll_speed_test(dish_id, router_id, self.run_id, tx);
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

    fn handle_reply(&mut self, account: &AccountFeed, reply: SpeedTestReply) {
        match reply.outcome {
            SpeedTestOutcome::SignedOut => {
                self.run_id += 1;
                self.tx = None;
                self.rx = None;
                self.phase = Phase::Failed {
                    message: "Starlink did not accept the login.".into(),
                    elapsed_s: 0.0,
                    partial: None,
                };
            }
            SpeedTestOutcome::Started => {
                if let Phase::Starting {
                    started_at,
                    baseline_id,
                    baseline_fp,
                } = &self.phase
                {
                    let started_at = *started_at;
                    let baseline_id = *baseline_id;
                    let baseline_fp = baseline_fp.clone();
                    self.phase = Phase::Running {
                        started_at,
                        attached: false,
                        saw_running: false,
                        saw_new_result: false,
                        baseline_id,
                        baseline_fp,
                        reading: SpeedTestReading::default(),
                        next_poll: Instant::now() + POLL_EVERY,
                        poll_in_flight: false,
                        consecutive_failures: 0,
                        retry_note: None,
                        info_note: None,
                    };
                }
            }
            SpeedTestOutcome::Status(value) => {
                let parsed = parse_status(&value);
                self.handle_status(account, parsed);
            }
            SpeedTestOutcome::Failed(message) => {
                self.handle_failure(message);
            }
        }
    }

    fn handle_status(&mut self, account: &AccountFeed, parsed: SpeedTestReading) {
        if let Phase::Checking { started_at } = &self.phase {
            let started_at = *started_at;
            let prior = self
                .active_router
                .as_ref()
                .and_then(|r| self.router_memory.get(r))
                .cloned();
            let baseline_id = parsed.id.or_else(|| prior.as_ref().and_then(|m| m.last_id));
            // An error left by the last test is an earlier result too.
            let baseline_fp = if parsed.is_empty() {
                prior.map(|m| m.last_fp).unwrap_or_default()
            } else {
                parsed.fingerprint()
            };
            if let Some(router) = &self.active_router {
                self.router_memory.insert(
                    router.clone(),
                    RouterMemory {
                        last_id: baseline_id,
                        last_fp: baseline_fp.clone(),
                    },
                );
            }
            if parsed.running {
                // Attach to the test already running on this router; never start a second one!
                self.phase = Phase::Running {
                    started_at,
                    attached: true,
                    saw_running: true,
                    saw_new_result: true,
                    baseline_id: None,
                    baseline_fp: Vec::new(),
                    reading: parsed,
                    next_poll: Instant::now() + POLL_EVERY,
                    poll_in_flight: false,
                    consecutive_failures: 0,
                    retry_note: None,
                    info_note: Some(
                        "A speed test is already running on this router — following it.".into(),
                    ),
                };
                return;
            }
            // Idle: record baseline and send `startSpeedtest` ONCE.
            self.phase = Phase::Starting {
                started_at,
                baseline_id,
                baseline_fp,
            };
            if let (Some(dish), Some(router), Some(tx)) = (
                self.active_dish.clone(),
                self.active_router.clone(),
                self.tx.clone(),
            ) {
                account.start_speed_test(dish, router, self.run_id, tx);
            }
            return;
        }

        let (
            started_at,
            attached,
            saw_running,
            saw_new_result,
            baseline_id,
            baseline_fp,
            info_note,
        ) = match &self.phase {
            Phase::Running {
                started_at,
                attached,
                saw_running,
                saw_new_result,
                baseline_id,
                baseline_fp,
                info_note,
                ..
            } => (
                *started_at,
                *attached,
                *saw_running,
                *saw_new_result,
                *baseline_id,
                baseline_fp.clone(),
                info_note.clone(),
            ),
            _ => return,
        };

        let elapsed_s = started_at.elapsed().as_secs_f64();
        let has_data = !parsed.down.samples_mbps.is_empty() || !parsed.up.samples_mbps.is_empty();
        let has_err = parsed.down.err.is_some() || parsed.up.err.is_some();

        if parsed.running {
            self.phase = Phase::Running {
                started_at,
                attached,
                saw_running: true,
                saw_new_result: true,
                baseline_id,
                baseline_fp,
                reading: parsed,
                next_poll: Instant::now() + POLL_EVERY,
                poll_in_flight: false,
                consecutive_failures: 0,
                retry_note: None,
                info_note,
            };
            return;
        }

        let is_stale =
            !saw_running && !saw_new_result && parsed.is_stale(baseline_id, &baseline_fp);

        // Ignore stale pre-start results (or completely empty replies) during START_GRACE.
        if !saw_running && (is_stale || (!has_data && !has_err)) {
            if started_at.elapsed() < START_GRACE {
                self.phase = Phase::Running {
                    started_at,
                    attached,
                    saw_running: false,
                    saw_new_result: false,
                    baseline_id,
                    baseline_fp,
                    reading: SpeedTestReading::default(),
                    next_poll: Instant::now() + POLL_EVERY,
                    poll_in_flight: false,
                    consecutive_failures: 0,
                    retry_note: None,
                    info_note: Some("Waiting for the router to start the new speed test…".into()),
                };
                return;
            }
            self.tx = None;
            self.rx = None;
            self.run_id += 1;
            self.phase = Phase::Failed {
                message: if is_stale {
                    "The router did not report a new speed test — only an earlier result was returned."
                        .into()
                } else {
                    "The router finished without reporting any speed measurements.".into()
                },
                elapsed_s,
                partial: None,
            };
            return;
        }

        // Done or errored — stop polling immediately and remember latest result.
        if let Some(router) = &self.active_router {
            self.router_memory.insert(
                router.clone(),
                RouterMemory {
                    last_id: parsed.id,
                    last_fp: parsed.fingerprint(),
                },
            );
        }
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
                message: "The router finished without reporting any speed measurements.".into(),
                elapsed_s,
                partial: None,
            };
        } else {
            if let Some(dish) = &self.active_dish {
                account.keep_speed_test(
                    dish.clone(),
                    uplook_recorder::SpeedTestResult {
                        at_ms: crate::feed::now_ms(),
                        down_mbps: parsed.down.typical(),
                        up_mbps: parsed.up.typical(),
                    },
                );
            }
            self.phase = Phase::Done(CompletedResult {
                down: parsed.down,
                up: parsed.up,
                elapsed_s,
                completed_ms: crate::feed::now_ms(),
                id: parsed.id,
                attached,
            });
        }
    }

    fn handle_failure(&mut self, message: String) {
        if let Phase::Running {
            started_at,
            attached,
            saw_running,
            saw_new_result,
            baseline_id,
            baseline_fp,
            reading,
            consecutive_failures,
            info_note,
            ..
        } = &mut self.phase
        {
            *consecutive_failures += 1;
            if *consecutive_failures < MAX_POLL_FAILURES {
                let n = *consecutive_failures;
                self.phase = Phase::Running {
                    started_at: *started_at,
                    attached: *attached,
                    saw_running: *saw_running,
                    saw_new_result: *saw_new_result,
                    baseline_id: *baseline_id,
                    baseline_fp: baseline_fp.clone(),
                    reading: reading.clone(),
                    next_poll: Instant::now() + POLL_EVERY,
                    poll_in_flight: false,
                    consecutive_failures: n,
                    retry_note: Some(format!(
                        "Status check failed — retrying ({n}/{MAX_POLL_FAILURES})…"
                    )),
                    info_note: info_note.clone(),
                };
                return;
            }
            let elapsed_s = started_at.elapsed().as_secs_f64();
            let partial = reading.clone();
            self.run_id += 1;
            self.tx = None;
            self.rx = None;
            self.phase = Phase::Failed {
                message,
                elapsed_s,
                partial: Some(partial),
            };
            return;
        }

        // Checking or Starting failure: NEVER retry `startSpeedtest`.
        let elapsed_s = match &self.phase {
            Phase::Checking { started_at, .. } | Phase::Starting { started_at, .. } => {
                started_at.elapsed().as_secs_f64()
            }
            _ => 0.0,
        };
        self.run_id += 1;
        self.tx = None;
        self.rx = None;
        self.phase = Phase::Failed {
            message,
            elapsed_s,
            partial: None,
        };
    }

    /// Render an offline demo speed test result with no network activity.
    pub fn show_demo(&mut self, ui: &mut egui::Ui, summary: &SpeedTestSummary) {
        let (down_val, up_val) = match summary {
            SpeedTestSummary::Done {
                down_typical,
                up_typical,
                ..
            } => (down_typical.unwrap_or(218.4), up_typical.unwrap_or(24.6)),
            _ => (218.4, 24.6),
        };
        egui::ScrollArea::vertical().show(ui, |ui| {
            card(ui, "Speed test (Demo)", |ui| {
                ui.label(
                    RichText::new(
                        "Sample router speed test result. Demo mode contacts nothing on the network.",
                    )
                    .color(muted())
                    .size(13.0),
                );
                ui.add_space(12.0);
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = Vec2::splat(12.0);
                    kpi_box(ui, "Download", &format!("{down_val:.1} Mbps"), down());
                    kpi_box(ui, "Upload", &format!("{up_val:.1} Mbps"), up());
                    kpi_box(ui, "Latency", "26 ms", good());
                });
                ui.add_space(10.0);
                ui.add_enabled(false, egui::Button::new("Run speed test (disabled in demo)"));
            });
        });
    }

    /// Render the Speed test page.
    pub fn show(&mut self, ui: &mut egui::Ui, account: &AccountFeed) {
        let (dish_id, dish_label, main_router, loading) = {
            let ov = account.overview();
            let idx = ov
                .dish
                .as_deref()
                .and_then(|id| ov.dish_ids.iter().position(|d| d == id))
                .unwrap_or(ov.chosen);
            let label = ov
                .dish_names
                .get(idx)
                .and_then(|n| n.as_deref())
                .map(str::to_owned)
                .or_else(|| ov.dish.as_ref().map(|_| format!("Dish {}", idx + 1)));
            (ov.dish.clone(), label, ov.main_router.clone(), ov.loading)
        };
        self.sync_dish(dish_id.as_deref());

        let is_active = matches!(
            self.phase,
            Phase::Checking { .. } | Phase::Starting { .. } | Phase::Running { .. }
        );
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
                .fill(amber().gamma_multiply(0.11))
                .corner_radius(CornerRadius::same(14))
                .inner_margin(Margin::symmetric(16, 12))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 10.0;
                        let (icon_rect, _) =
                            ui.allocate_exact_size(Vec2::splat(20.0), Sense::hover());
                        warning_icon(ui.painter(), icon_rect, amber());
                        ui.vertical(|ui| {
                            ui.label(
                                RichText::new("Uses a few hundred MB of data")
                                    .strong()
                                    .color(amber())
                                    .size(13.0),
                            );
                            ui.label(
                                RichText::new(
                                    "A speed test runs on your Starlink router against the internet \
                                     and can consume a few hundred MB of your plan allowance.",
                                )
                                .color(text())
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
                                ui.label(RichText::new("Dish").color(muted()).size(12.5));
                                ui.label(RichText::new(name).color(text()).strong().size(12.5));
                            });
                        }
                        match &main_router {
                            Ok(_) => {
                                status_text(ui, good(), "Main router ready");
                            }
                            Err(_) if is_bypass => {
                                status_text(ui, amber(), "Bypass mode");
                            }
                            Err(_) if loading => {
                                status_text(ui, muted(), "Checking dish…");
                            }
                            Err(_) => {
                                status_text(ui, amber(), "No main router");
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
                                amber(),
                            )
                        } else {
                            ("No main router available", reason.as_str(), muted())
                        };
                        egui::Frame::new()
                            .fill(color.gamma_multiply(0.10))
                            .corner_radius(CornerRadius::same(12))
                            .inner_margin(Margin::symmetric(14, 10))
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.label(RichText::new(title).strong().color(color).size(12.5));
                                ui.label(RichText::new(body).color(text()).size(12.5));
                            });
                    }
                },
            );

            if action_cancel {
                self.cancel();
            } else if let Some((dish, router)) = action_start {
                self.begin_check(account, dish, router);
            }

            ui.add_space(12.0);

            // Phase-specific body
            match &self.phase {
                Phase::Idle { note } => {
                    card(ui, "Ready", |ui| {
                        if let Some(note) = note {
                            ui.label(RichText::new(note).color(amber()).size(12.5));
                            ui.add_space(6.0);
                        }
                        ui.label(
                            RichText::new(
                                "Click Start speed test to measure download and upload speeds directly \
                                 from your Starlink router. Uplook checks whether a test is already \
                                 running first, then reports typical (median) and best (peak) throughput.",
                            )
                            .color(muted())
                            .size(13.0),
                        );
                    });
                }
                Phase::Checking { started_at, .. } => {
                    card(ui, "Checking router…", |ui| {
                        ui.horizontal(|ui| {
                            painted_spinner(ui);
                            ui.label(
                                RichText::new(format!(
                                    "Checking whether a speed test is already running ({}).",
                                    duration(started_at.elapsed().as_secs_f64())
                                ))
                                .color(text())
                                .size(13.0),
                            );
                        });
                        ui.add_space(8.0);
                        progress_bar(ui, 0.06, true);
                    });
                }
                Phase::Starting { started_at, .. } => {
                    card(ui, "Starting speed test…", |ui| {
                        ui.horizontal(|ui| {
                            painted_spinner(ui);
                            ui.label(
                                RichText::new(format!(
                                    "Asking the router to begin ({}).",
                                    duration(started_at.elapsed().as_secs_f64())
                                ))
                                .color(text())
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
                    retry_note,
                    info_note,
                    ..
                } => {
                    let elapsed = started_at.elapsed().as_secs_f64();
                    card_header(
                        ui,
                        "Running speed test",
                        |ui| {
                            ui.spacing_mut().item_spacing.x = 8.0;
                            painted_spinner(ui);
                            ui.label(
                                RichText::new(format!("Elapsed {}", duration(elapsed)))
                                    .color(muted())
                                    .size(12.5),
                            );
                        },
                        |ui| {
                            if let Some(note) = info_note {
                                ui.label(RichText::new(note).color(primary()).size(12.5));
                                ui.add_space(6.0);
                            }
                            if let Some(note) = retry_note {
                                ui.label(RichText::new(note).color(amber()).size(12.5));
                                ui.add_space(6.0);
                            }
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
                            chip(ui, good(), "Complete");
                            ui.label(
                                RichText::new(duration(result.elapsed_s))
                                    .color(muted())
                                    .size(12.0),
                            );
                        },
                        |ui| {
                            if result.attached {
                                ui.label(
                                    RichText::new(
                                        "Followed a speed test that was already running on this router (did not start a second test).",
                                    )
                                    .color(primary())
                                    .size(12.5),
                                );
                                ui.add_space(8.0);
                            }
                            kpi_row(ui, &result.down, &result.up);
                            if result.down.err.is_some() || result.up.err.is_some() {
                                ui.add_space(10.0);
                                let msg = format_errors(&result.down.err, &result.up.err);
                                ui.label(RichText::new(msg).color(amber()).size(12.5));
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
                            ui.label(RichText::new(meta).color(muted()).size(11.5));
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
                            chip(ui, critical(), "Error");
                        },
                        |ui| {
                            egui::Frame::new()
                                .fill(critical().gamma_multiply(0.12))
                                .corner_radius(CornerRadius::same(12))
                                .inner_margin(Margin::symmetric(14, 12))
                                .show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    ui.label(RichText::new(message).color(text()).size(13.0));
                                    if *elapsed_s > 0.0 {
                                        ui.add_space(4.0);
                                        ui.label(
                                            RichText::new(format!(
                                                "Stopped after {}.",
                                                duration(*elapsed_s)
                                            ))
                                            .color(muted())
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

fn painted_spinner(ui: &mut egui::Ui) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(14.0), Sense::hover());
    let t = ui.input(|i| i.time) as f32 * 4.5;
    let center = rect.center();
    let r = 5.5;
    let pts: Vec<Pos2> = (0..=16)
        .map(|i| {
            let a = t + (i as f32 / 16.0) * std::f32::consts::PI * 1.45;
            Pos2::new(center.x + a.cos() * r, center.y + a.sin() * r)
        })
        .collect();
    ui.painter()
        .circle_stroke(center, r, Stroke::new(1.8, track()));
    ui.painter().line(pts, Stroke::new(2.0, primary()));
    ui.ctx().request_repaint();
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
                crate::look::down(),
            );
            kpi_box(
                &mut cols[1],
                "Download · Best",
                &fmt(down.best()),
                crate::look::down(),
            );
            kpi_box(
                &mut cols[2],
                "Upload · Typical",
                &fmt(up.typical()),
                crate::look::up(),
            );
            kpi_box(
                &mut cols[3],
                "Upload · Best",
                &fmt(up.best()),
                crate::look::up(),
            );
        });
    });
}

fn progress_bar(ui: &mut egui::Ui, frac: f32, active: bool) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 6.0), Sense::hover());
    let p = ui.painter();
    p.rect_filled(rect, CornerRadius::same(99), track());
    let fill_w = (rect.width() * frac.clamp(0.0, 1.0)).max(6.0);
    let fill_rect = Rect::from_min_size(rect.min, Vec2::new(fill_w, rect.height()));
    p.rect_filled(
        fill_rect,
        CornerRadius::same(99),
        if active { primary() } else { good() },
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
                crate::look::down(),
            );
            direction_bars(
                &mut cols[1],
                "Upload samples (Mbps)",
                &up.samples_mbps,
                crate::look::up(),
            );
        });
    });
}

fn direction_bars(ui: &mut egui::Ui, title: &str, samples: &[f64], color: Color32) {
    let max_raw = samples.iter().copied().fold(0.0_f64, f64::max);
    let max_val = max_raw.max(10.0);
    egui::Frame::new()
        .fill(surface_alt())
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::same(12))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(RichText::new(title).color(muted()).size(12.0).strong());
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let meta = if samples.is_empty() {
                        "waiting".into()
                    } else {
                        format!("max {max_raw:.1} · {} pts", samples.len())
                    };
                    ui.label(RichText::new(meta).color(muted()).size(11.0));
                });
            });
            ui.add_space(6.0);
            let (rect, response) =
                ui.allocate_exact_size(Vec2::new(ui.available_width(), 120.0), Sense::hover());
            let p = ui.painter();
            p.rect_filled(rect, CornerRadius::same(8), canvas());

            if samples.is_empty() {
                p.text(
                    rect.center(),
                    Align2::CENTER_CENTER,
                    "No samples yet",
                    FontId::proportional(12.0),
                    muted(),
                );
                return;
            }

            let plot = rect.shrink2(Vec2::new(10.0, 12.0));

            for frac in [0.25_f32, 0.5, 0.75] {
                let y = plot.bottom() - plot.height() * frac;
                p.hline(
                    plot.x_range(),
                    y,
                    Stroke::new(1.0, outline().gamma_multiply(0.28)),
                );
            }

            let n = samples.len();
            let gap = 4.0;
            let slot_w = (plot.width() / n.max(1) as f32).min(36.0);
            let bar_w = (slot_w - gap).max(3.0);
            let total_w = slot_w * n as f32;
            let start_x = plot.left() + (plot.width() - total_w) * 0.5 + gap * 0.5;
            let pointer = response.hover_pos();
            let mut hovered: Option<(usize, f64)> = None;

            for (i, &val) in samples.iter().enumerate() {
                let frac = (val / max_val).clamp(0.02, 1.0) as f32;
                let h = plot.height() * frac;
                let x = start_x + i as f32 * slot_w;
                let bar = Rect::from_min_max(
                    Pos2::new(x, plot.bottom() - h),
                    Pos2::new(x + bar_w, plot.bottom()),
                );
                let hit = Rect::from_min_max(
                    Pos2::new(x, plot.top()),
                    Pos2::new(x + bar_w, plot.bottom()),
                );
                let is_hovered = pointer.is_some_and(|pos| hit.contains(pos));
                if is_hovered {
                    hovered = Some((i, val));
                }
                p.rect_filled(
                    bar,
                    CornerRadius::same(3),
                    if is_hovered {
                        color
                    } else {
                        color.gamma_multiply(0.86)
                    },
                );
            }

            if let Some((idx, val)) = hovered {
                egui::Tooltip::always_open(
                    ui.ctx().clone(),
                    response.layer_id,
                    response.id.with(("st_bar", idx)),
                    egui::PopupAnchor::Pointer,
                )
                .show(|ui| {
                    ui.label(
                        RichText::new(format!("Sample #{}", idx + 1))
                            .strong()
                            .color(text())
                            .size(11.5),
                    );
                    ui.label(
                        RichText::new(format!("{val:.1} Mbps"))
                            .color(color)
                            .size(12.0),
                    );
                });
            }
        });
}

fn parse_status(reply: &Value) -> SpeedTestReading {
    let status = reply
        .get("status")
        .filter(|v| v.is_object())
        .unwrap_or(reply);
    let raw_id = uplook_cloud::number(&status["id"]).map(|n| n as u64);
    SpeedTestReading {
        running: status["running"].as_bool().unwrap_or(false),
        id: raw_id.filter(|&id| id > 0),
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
