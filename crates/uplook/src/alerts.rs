//! In-app alert bell and popover. System notifications go through
//! `uplook_recorder::notify`, which the background recorder shares.

use crate::events::local;
use crate::look::{
    amber, bell_icon, chip, critical, dot, good, muted, on_primary, outline, outlined_button,
    primary, raised, surface, surface_alt, time_since, track,
};
use crate::text::text;
use eframe::egui::{
    self, Align2, Color32, CornerRadius, FontId, Margin, Pos2, RichText, Sense, Stroke, Vec2,
};
use serde_json::Value;
use std::collections::HashSet;
use std::sync::mpsc::{self, Sender};
use uplook_core::alert_definitions::{AlertFlags, AlertSource, AlertState};
use uplook_core::alert_engine::{
    AlertEngine, AlertObservation, AlertTransition, DishReading, NotificationState, RouterReading,
    SystemReading, TransitionKind,
};
use uplook_core::router_presence::router_presence;
use uplook_core::telemetry::{
    EventKind, OutageEvent, Severity, canonical_cause, outage_event_kind,
};
use uplook_recorder::{Store, notify};

const MAX_HISTORY: usize = 50;
/// Router alerts older than this are shown as stale and excluded from the active badge count.
const ROUTER_STALE_MS: f64 = 3.0 * 60_000.0;

enum NotifyJob {
    DishBackAfterSleep {
        dish: String,
    },
    Alert {
        dish: String,
        transition: AlertTransition,
        live: bool,
        now_ms: f64,
    },
    Settle {
        dish: String,
        source: AlertSource,
        active: Vec<String>,
    },
    Outage {
        dish: String,
        event: OutageEvent,
        now_ms: f64,
    },
    Suspend {
        ack: mpsc::Sender<()>,
    },
}

fn spawn_notify_worker(folder: std::path::PathBuf) -> Sender<NotifyJob> {
    let (tx, rx) = mpsc::channel::<NotifyJob>();
    std::thread::spawn(move || {
        let Ok(store) = Store::open(&folder) else {
            return;
        };
        while let Ok(job) = rx.recv() {
            match job {
                NotifyJob::DishBackAfterSleep { dish } => {
                    notify::dish_back_after_sleep(&store, &dish);
                }
                NotifyJob::Alert {
                    dish,
                    transition,
                    live,
                    now_ms,
                } => {
                    notify::alert(&store, &dish, &transition, live, now_ms);
                }
                NotifyJob::Settle {
                    dish,
                    source,
                    active,
                } => {
                    let refs: Vec<&str> = active.iter().map(String::as_str).collect();
                    notify::settle(&store, &dish, source, &refs);
                }
                NotifyJob::Outage {
                    dish,
                    event,
                    now_ms,
                } => {
                    notify::outage(&store, &dish, &event, true, now_ms);
                }
                NotifyJob::Suspend { ack } => {
                    drop(store);
                    let _ = ack.send(());
                    break;
                }
            }
        }
    });
    tx
}

/// Handle to close `Alerts`' SQLite worker from a background restore thread.
pub struct NotifySuspend(Option<Sender<NotifyJob>>);

impl NotifySuspend {
    pub fn suspend(self) -> Result<(), String> {
        let Some(tx) = self.0 else {
            return Ok(());
        };
        let (ack_tx, ack_rx) = mpsc::channel();
        if tx.send(NotifyJob::Suspend { ack: ack_tx }).is_err() {
            return Ok(());
        }
        ack_rx
            .recv_timeout(std::time::Duration::from_secs(3))
            .map_err(|_| {
                "Uplook is busy saving alert history. Try restoring again in a moment.".into()
            })
    }
}

#[derive(Clone)]
struct TransitionEntry {
    at_ms: f64,
    kind: TransitionKind,
    source: AlertSource,
    severity: Severity,
    message: String,
}

pub struct Alerts {
    engine: AlertEngine,
    notifications: NotificationState,
    notify_tx: Option<Sender<NotifyJob>>,
    history: Vec<TransitionEntry>,
    open: bool,
    opened_just_now: bool,
    feed_key: Option<String>,
    dish_baseline_taken: bool,
    router_baseline_taken: bool,
    system_baseline_taken: bool,
    outages_baseline_taken: bool,
    seen_outages: HashSet<(i64, String)>,
    told_outages: HashSet<(i64, String)>,
    last_dish_status: Option<Value>,
    last_router_id: Option<String>,
    last_router_status: Option<Value>,
    router_status_read_ms: Option<f64>,
    last_dish_unreachable: Option<bool>,
    dish_quiet: bool,
    internet_unreachable: bool,
    persist_prefs: bool,
}

impl Alerts {
    pub fn new(persist_prefs: bool) -> Self {
        let wanted = if persist_prefs {
            notify::load_pref()
        } else {
            Some(false)
        };
        let notify_tx = if persist_prefs {
            uplook_recorder::folder().ok().map(spawn_notify_worker)
        } else {
            None
        };
        let (deliverable, reason) = notify::detect_support();
        Self {
            engine: AlertEngine::default(),
            notifications: NotificationState {
                wanted,
                deliverable,
                reason,
            },
            notify_tx,
            history: Vec::new(),
            open: false,
            opened_just_now: false,
            feed_key: None,
            dish_baseline_taken: false,
            router_baseline_taken: false,
            system_baseline_taken: false,
            outages_baseline_taken: false,
            seen_outages: HashSet::new(),
            told_outages: HashSet::new(),
            last_dish_status: None,
            last_router_id: None,
            last_router_status: None,
            router_status_read_ms: None,
            last_dish_unreachable: None,
            dish_quiet: false,
            internet_unreachable: false,
            persist_prefs,
        }
    }

    /// Take the worker channel so a background restore thread can close its SQLite handle.
    pub fn take_for_restore(&mut self) -> NotifySuspend {
        NotifySuspend(self.notify_tx.take())
    }

    /// Reopen the worker's SQLite handle after a backup restore completes.
    pub fn resume_store(&mut self) {
        if self.persist_prefs && self.notify_tx.is_none() {
            self.notify_tx = uplook_recorder::folder().ok().map(spawn_notify_worker);
        }
    }

    /// Reload notification preferences from disk after a backup restore.
    pub fn reload_after_restore(&mut self) {
        if self.persist_prefs {
            self.notifications.wanted = notify::load_pref();
        }
        self.resume_store();
    }

    pub fn active_dish_alert_keys(&self) -> Vec<String> {
        self.engine
            .active_alerts()
            .into_iter()
            .filter(|a| a.source == AlertSource::Dish)
            .map(|a| a.spec.key.to_string())
            .collect()
    }

    pub fn seed_demo(&mut self, now_ms: f64) {
        self.feed_key = Some("demo-mode".into());
        self.history = vec![
            TransitionEntry {
                at_ms: now_ms - 18.0 * 60_000.0,
                kind: TransitionKind::Fired,
                source: AlertSource::Dish,
                severity: Severity::Advisory,
                message: "Demo: Game Console paused by Kids' Devices daily limit (15.0 GB).".into(),
            },
            TransitionEntry {
                at_ms: now_ms - 2.0 * 3_600_000.0,
                kind: TransitionKind::Cleared,
                source: AlertSource::Dish,
                severity: Severity::Warning,
                message: "Demo: Brief obstruction cleared after 4 seconds.".into(),
            },
            TransitionEntry {
                at_ms: now_ms - 6.0 * 3_600_000.0,
                kind: TransitionKind::Cleared,
                source: AlertSource::Router,
                severity: Severity::Advisory,
                message: "Demo: Router restarted and returned online.".into(),
            },
        ];
    }

    /// Feed already-fetched dish, router, event, and system state into `AlertEngine`.
    /// Never triggers any network poll.
    #[allow(clippy::too_many_arguments)]
    pub fn observe(
        &mut self,
        feed_key: &str,
        dish_status: &Value,
        router_id: Option<&str>,
        router_status: Option<&Value>,
        router_status_read_ms: Option<f64>,
        events: &[OutageEvent],
        dish_unreachable: Option<bool>,
        dish_quiet: bool,
        internet_unreachable: bool,
        now_ms: f64,
    ) {
        if self.feed_key.as_deref() != Some(feed_key) {
            self.feed_key = Some(feed_key.to_owned());
            self.engine = AlertEngine::default();
            self.history.clear();
            self.dish_baseline_taken = false;
            self.router_baseline_taken = false;
            self.system_baseline_taken = false;
            self.outages_baseline_taken = false;
            self.seen_outages.clear();
            self.told_outages.clear();
            self.last_dish_status = None;
            self.last_router_id = None;
            self.last_router_status = None;
            self.router_status_read_ms = None;
            self.last_dish_unreachable = None;
            self.dish_quiet = false;
        }

        if self.last_router_id.as_deref() != router_id {
            self.last_router_id = router_id.map(str::to_owned);
            self.router_baseline_taken = false;
            self.last_router_status = None;
            self.router_status_read_ms = None;
        }

        self.dish_quiet = dish_quiet;
        self.internet_unreachable = internet_unreachable;
        if router_status_read_ms.is_some() {
            self.router_status_read_ms = router_status_read_ms;
        }

        let mut observation = AlertObservation::default();
        let mut changed = false;

        if dish_status.is_object() && self.last_dish_status.as_ref() != Some(dish_status) {
            self.last_dish_status = Some(dish_status.clone());
            let flags = extract_flags(dish_status);
            let eth_speed_mbps = uplook_cloud::number(&dish_status["ethSpeedMbps"]);
            let presence = Some(router_presence(dish_status, now_ms));
            observation.dish = Some(DishReading {
                alerts: Some(flags),
                at_ms: now_ms,
                eth_speed_mbps,
                router_presence: presence,
            });
            changed = true;
        }

        if let Some(status) = router_status.filter(|v| v.is_object())
            && self.last_router_status.as_ref() != Some(status)
        {
            self.last_router_status = Some(status.clone());
            observation.router = Some(RouterReading {
                alerts: Some(extract_flags(status)),
                at_ms: now_ms,
            });
            changed = true;
        }

        // Only update dishUnreachable when we have a real determination:
        // Some(true) after 3 consecutive Device errors, Some(false) on a real dish reply.
        // None (quiet from launch, internet down, waiting) leaves AlertEngine untouched.
        if let Some(unreachable) = dish_unreachable
            && self.last_dish_unreachable != Some(unreachable)
        {
            self.last_dish_unreachable = Some(unreachable);
            let mut sys_flags = AlertFlags::new();
            sys_flags.insert("dishUnreachable".into(), unreachable);
            observation.system = Some(SystemReading {
                alerts: sys_flags,
                at_ms: now_ms,
            });
            changed = true;
        }

        // The recorder knows a dish by its id, so the app must too.
        let dish = feed_key
            .strip_prefix("account:")
            .or(dish_status["deviceInfo"]["id"].as_str())
            .unwrap_or(feed_key);
        // Samples and expired snapshots are not live news.
        let notify_tx = self
            .notify_tx
            .clone()
            .filter(|_| feed_key != "demo" && feed_key != "expired");

        if changed {
            let answers = dish_status.is_object() && dish_unreachable == Some(false);
            if answers && let Some(tx) = &notify_tx {
                let _ = tx.send(NotifyJob::DishBackAfterSleep {
                    dish: dish.to_owned(),
                });
            }
            let transitions = self.engine.update(&observation);
            let had_dish = observation.dish.is_some();
            let had_router = observation.router.is_some();
            let had_system = observation.system.is_some();

            for transition in transitions {
                let notify_live = match transition.source {
                    AlertSource::Dish => self.dish_baseline_taken,
                    AlertSource::Router => self.router_baseline_taken,
                    // dishUnreachable only fires after 3 failures (never from a status dump),
                    // matching the recorder; history.db prevents duplicates.
                    AlertSource::System => true,
                };
                let wording_key = match transition.kind {
                    TransitionKind::Fired => &transition.spec.spec.firing,
                    TransitionKind::Cleared => &transition.spec.spec.ok,
                };
                let message = text(wording_key).unwrap_or(&transition.key).to_owned();
                self.push_history(TransitionEntry {
                    at_ms: transition.at_ms,
                    kind: transition.kind,
                    source: transition.source,
                    severity: transition.spec.spec.severity,
                    message,
                });

                if let Some(tx) = &notify_tx {
                    let _ = tx.send(NotifyJob::Alert {
                        dish: dish.to_owned(),
                        transition,
                        live: notify_live,
                        now_ms,
                    });
                }
            }

            if let Some(tx) = &notify_tx {
                let active = self.engine.active_alerts();
                // Only a real dish reply may settle/release a claimed dishUnreachable notice.
                let answers = dish_status.is_object() && dish_unreachable == Some(false);
                for (source, read) in [
                    (AlertSource::Dish, had_dish),
                    (AlertSource::Router, had_router),
                    (AlertSource::System, had_system && answers),
                ] {
                    if read {
                        let of_it = active.iter().filter(|alert| alert.source == source);
                        let keys: Vec<String> =
                            of_it.map(|alert| alert.spec.key.to_string()).collect();
                        let _ = tx.send(NotifyJob::Settle {
                            dish: dish.to_owned(),
                            source,
                            active: keys,
                        });
                    }
                }
            }
            if had_dish {
                self.dish_baseline_taken = true;
            }
            if had_router {
                self.router_baseline_taken = true;
            }
            if had_system {
                self.system_baseline_taken = true;
            }
        }

        if feed_key != "expired" {
            self.observe_outages(notify_tx.as_ref(), dish, events, now_ms);
        }
    }

    fn observe_outages(
        &mut self,
        notify_tx: Option<&Sender<NotifyJob>>,
        dish: &str,
        events: &[OutageEvent],
        now_ms: f64,
    ) {
        let outages: Vec<_> = events
            .iter()
            .filter(|e| {
                outage_event_kind(&e.cause) == EventKind::Outage
                    && canonical_cause(&e.cause) != "SLEEPING"
            })
            .collect();
        if !self.outages_baseline_taken {
            // Only lock the baseline once we actually have events (or after dish status arrived).
            if outages.is_empty() && self.last_dish_status.is_none() {
                return;
            }
            for event in outages {
                self.seen_outages.insert(outage_key(event));
                self.told_outages.insert(outage_key(event));
            }
            self.outages_baseline_taken = true;
            return;
        }
        for event in outages {
            let key = outage_key(event);
            // It may be seen while short, and grow into news.
            if let Some(tx) = notify_tx
                && notify::outage_is_news(event, now_ms)
                && self.told_outages.insert(key.clone())
            {
                let _ = tx.send(NotifyJob::Outage {
                    dish: dish.to_owned(),
                    event: event.clone(),
                    now_ms,
                });
            }
            if !self.seen_outages.insert(key.clone()) {
                continue;
            }
            let message = format!("Outage: {}", notify::describe_outage(event));
            self.push_history(TransitionEntry {
                at_ms: event.start_ms.max(0.0),
                kind: TransitionKind::Fired,
                source: AlertSource::System,
                severity: Severity::Critical,
                message,
            });
        }
    }

    fn push_history(&mut self, entry: TransitionEntry) {
        self.history.insert(0, entry);
        if self.history.len() > MAX_HISTORY {
            self.history.truncate(MAX_HISTORY);
        }
    }

    fn split_active(&self, now_ms: f64) -> (Vec<AlertState>, Vec<AlertState>, bool, bool) {
        let router_stale = self
            .router_status_read_ms
            .is_some_and(|at| now_ms - at > ROUTER_STALE_MS);
        let mut current = Vec::new();
        let mut stale_router = Vec::new();
        let mut quiet_dish = self.dish_quiet;
        for alert in self.engine.active_alerts() {
            if alert.source == AlertSource::System
                && alert.spec.key == "dishUnreachable"
                && self.dish_quiet
            {
                // Keep dishUnreachable held in AlertEngine so returning sends recovery once,
                // but present it calmly (never as a red active alert) while the dish is quiet.
                quiet_dish = true;
            } else if alert.source == AlertSource::Router && router_stale {
                stale_router.push(alert);
            } else {
                current.push(alert);
            }
        }
        (current, stale_router, router_stale, quiet_dish)
    }

    pub fn set_open(&mut self, open: bool) {
        if open && !self.open {
            self.opened_just_now = true;
        }
        self.open = open;
    }

    pub fn notification_state(&self) -> &NotificationState {
        &self.notifications
    }

    pub fn set_notifications_enabled(&mut self, enabled: bool) {
        self.notifications.wanted = Some(enabled);
        if self.persist_prefs {
            notify::save_pref(enabled);
        }
    }

    /// Draw the top-bar bell button with a severity-colored count badge (excludes stale router alerts).
    pub fn bell_button(&mut self, ui: &mut egui::Ui, now_ms: f64) {
        let (active, stale_router, _, quiet_dish) = self.split_active(now_ms);
        let count = active.len();
        let worst = active.first().map(|a| a.spec.severity);
        let badge_color = worst.map(severity_color);

        let size = Vec2::new(36.0, 30.0);
        let (rect, response) = ui.allocate_exact_size(size, Sense::click());
        let response = response.on_hover_cursor(egui::CursorIcon::PointingHand);
        let hovered = response.hovered();

        let bg = if self.open {
            surface()
        } else if hovered {
            raised()
        } else {
            Color32::TRANSPARENT
        };
        let p = ui.painter();
        p.rect_filled(rect, CornerRadius::same(99), bg);
        if self.open {
            p.rect_stroke(
                rect,
                CornerRadius::same(99),
                Stroke::new(1.0, primary().gamma_multiply(0.6)),
                egui::StrokeKind::Inside,
            );
        }

        let icon_color = match worst {
            Some(Severity::Critical) => critical(),
            Some(Severity::Warning) => amber(),
            Some(Severity::Advisory) => primary(),
            None if hovered || self.open => crate::look::text(),
            None => muted(),
        };
        let icon_rect = egui::Rect::from_center_size(
            rect.center() - Vec2::new(if count > 0 { 2.0 } else { 0.0 }, 0.0),
            Vec2::splat(19.0),
        );
        bell_icon(p, icon_rect, icon_color);

        if let Some(bg_col) = badge_color {
            let label = if count > 99 {
                "99+".into()
            } else {
                count.to_string()
            };
            let badge_w = if label.len() > 1 { 19.0 } else { 15.0 };
            let badge_center = Pos2::new(rect.right() - 7.0, rect.top() + 7.5);
            let badge_rect = egui::Rect::from_center_size(badge_center, Vec2::new(badge_w, 15.0));
            p.rect_filled(badge_rect, CornerRadius::same(99), bg_col);
            let fg = match worst {
                Some(Severity::Advisory) => on_primary(),
                _ => crate::look::on_amber(),
            };
            p.text(
                badge_center,
                Align2::CENTER_CENTER,
                label,
                FontId::proportional(10.0),
                fg,
            );
        }

        let hover = match (count, stale_router.len(), quiet_dish) {
            (0, 0, true) => "Off or not reporting".into(),
            (0, 0, false) => "Alerts — all healthy".into(),
            (0, s, _) => format!("No active alerts ({s} stale router alert(s))"),
            (1, _, _) => "1 active alert".into(),
            (n, _, _) => format!("{n} active alerts"),
        };
        if response.on_hover_text(hover).clicked() {
            self.set_open(!self.open);
        }
    }

    /// Show the alerts modal when open.
    pub fn show_popover(&mut self, ctx: &egui::Context, now_ms: f64) {
        if !self.open {
            return;
        }
        let (active, stale_router, router_stale, quiet_dish) = self.split_active(now_ms);
        let mut close = false;
        let modal = egui::Modal::new(egui::Id::unique("alerts_popover"))
            .frame(
                egui::Frame::new()
                    .fill(surface())
                    .stroke(Stroke::new(1.0, outline().gamma_multiply(0.7)))
                    .corner_radius(CornerRadius::same(18))
                    .inner_margin(Margin::same(20)),
            )
            .show(ctx, |ui| {
                ui.set_width(560.0);

                // Header
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Alerts").size(18.0).strong().color(crate::look::text()));
                    ui.add_space(6.0);
                    match active.len() {
                        0 if self.internet_unreachable => chip(ui, amber(), "Offline"),
                        0 if quiet_dish => chip(ui, muted(), "Not reporting"),
                        0 => chip(ui, good(), "All healthy"),
                        1 => chip(ui, severity_color(active[0].spec.severity), "1 active"),
                        n => chip(
                            ui,
                            severity_color(active[0].spec.severity),
                            &format!("{n} active"),
                        ),
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if outlined_button(ui, "Close").clicked() {
                            close = true;
                        }
                    });
                });

                ui.add_space(10.0);

                if quiet_dish {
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
                                        .color(crate::look::text())
                                        .size(13.0),
                                );
                            });
                            ui.add_space(2.0);
                            ui.label(
                                RichText::new(
                                    "This dish hasn't reported in over an hour. Uplook will let you know once when it answers again.",
                                )
                                .color(muted())
                                .size(12.0),
                            );
                        });
                    ui.add_space(8.0);
                }

                if self.internet_unreachable {
                    egui::Frame::new()
                        .fill(amber().gamma_multiply(0.12))
                        .corner_radius(CornerRadius::same(12))
                        .inner_margin(Margin::symmetric(14, 10))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.label(
                                RichText::new("Cannot reach Starlink")
                                    .strong()
                                    .color(amber())
                                    .size(13.0),
                            );
                            ui.label(
                                RichText::new(
                                    "This computer cannot reach Starlink — check your internet \
                                     connection. Your dish is not marked offline.",
                                )
                                .color(crate::look::text())
                                .size(12.0),
                            );
                        });
                    ui.add_space(8.0);
                }

                // System notifications toggle row
                egui::Frame::new()
                    .fill(surface_alt())
                    .corner_radius(CornerRadius::same(12))
                    .inner_margin(Margin::symmetric(14, 10))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            ui.vertical(|ui| {
                                ui.label(
                                    RichText::new("System notifications")
                                        .color(crate::look::text())
                                        .size(13.0)
                                        .strong(),
                                );
                                let sub = if !self.notifications.deliverable {
                                    self.notifications
                                        .reason
                                        .as_deref()
                                        .unwrap_or("Unavailable on this system.")
                                } else {
                                    "Notify when important alerts fire or clear (each once)."
                                };
                                ui.label(RichText::new(sub).color(muted()).size(11.5));
                            });
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    let mut enabled = self.notifications.requested();
                                    let can_toggle = self.notifications.deliverable;
                                    let changed = ui
                                        .add_enabled_ui(can_toggle, |ui| {
                                            toggle_pill(ui, &mut enabled)
                                        })
                                        .inner;
                                    if changed {
                                        self.notifications.wanted = Some(enabled);
                                        if self.persist_prefs {
                                            notify::save_pref(enabled);
                                        }
                                    }
                                },
                            );
                        });
                        if let Some(problem) = self.notifications.problem() {
                            ui.add_space(4.0);
                            ui.label(RichText::new(problem).color(amber()).size(11.5));
                        }
                    });

                ui.add_space(8.0);

                // Router alert freshness line
                let router_note = match self.router_status_read_ms {
                    None => "Router alerts: Not checked yet — open Network to read router alerts."
                        .to_owned(),
                    Some(at) if router_stale => format!(
                        "Router alerts: Last checked {} (stale) — open Network to refresh.",
                        time_since(at)
                    ),
                    Some(at) => format!(
                        "Router alerts: Checked {} — open Network to refresh.",
                        time_since(at)
                    ),
                };
                ui.label(
                    RichText::new(router_note)
                        .color(if router_stale { amber() } else { muted() })
                        .size(11.5),
                );

                ui.add_space(10.0);

                egui::ScrollArea::vertical()
                    .min_scrolled_height(380.0)
                    .max_height(440.0)
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        // Active alerts
                        ui.label(
                            RichText::new("Active alerts")
                                .color(muted())
                                .size(12.0)
                                .strong(),
                        );
                        ui.add_space(5.0);
                        if active.is_empty() {
                            egui::Frame::new()
                                .fill(good().gamma_multiply(0.10))
                                .corner_radius(CornerRadius::same(12))
                                .inner_margin(Margin::symmetric(14, 10))
                                .show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    ui.horizontal(|ui| {
                                        dot(ui, good());
                                        ui.label(
                                            RichText::new(
                                                "No active alerts from your dish, router, or app.",
                                            )
                                            .color(crate::look::text())
                                            .size(13.0),
                                        );
                                    });
                                });
                        } else {
                            for alert in &active {
                                active_alert_row(ui, alert, false);
                                ui.add_space(5.0);
                            }
                        }

                        if !stale_router.is_empty() {
                            ui.add_space(10.0);
                            ui.label(
                                RichText::new("Last known router alerts (stale)")
                                    .color(amber())
                                    .size(12.0)
                                    .strong(),
                            );
                            ui.add_space(5.0);
                            for alert in &stale_router {
                                active_alert_row(ui, alert, true);
                                ui.add_space(5.0);
                            }
                        }

                        ui.add_space(10.0);

                        // Recent session transitions
                        ui.label(
                            RichText::new("Recent transitions this session")
                                .color(muted())
                                .size(12.0)
                                .strong(),
                        );
                        ui.add_space(6.0);
                        if self.history.is_empty() {
                            ui.label(
                                RichText::new("No alert changes recorded since launch.")
                                    .color(muted())
                                    .size(12.5),
                            );
                        } else {
                            for (idx, entry) in self.history.iter().enumerate() {
                                if idx > 0 {
                                    let rect = ui.available_rect_before_wrap();
                                    ui.painter().hline(
                                        rect.x_range(),
                                        rect.top(),
                                        Stroke::new(1.0, outline().gamma_multiply(0.35)),
                                    );
                                    ui.add_space(5.0);
                                }
                                transition_row(ui, entry);
                                ui.add_space(5.0);
                            }
                        }
                    });
            });

        if close || (!self.opened_just_now && modal.should_close()) {
            self.open = false;
        }
        self.opened_just_now = false;
    }
}

fn outage_key(event: &OutageEvent) -> (i64, String) {
    (
        event.start_ms as i64,
        canonical_cause(&event.cause).to_owned(),
    )
}

fn active_alert_row(ui: &mut egui::Ui, alert: &AlertState, stale: bool) {
    let color = if stale {
        muted()
    } else {
        severity_color(alert.spec.severity)
    };
    let sev_label = severity_label(alert.spec.severity);
    let src_label = source_label(alert.source);
    let title = text(&alert.spec.firing).unwrap_or(&alert.spec.key);
    egui::Frame::new()
        .fill(color.gamma_multiply(0.11))
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::symmetric(12, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                chip(ui, color, sev_label);
                chip(ui, muted(), src_label);
                if stale {
                    chip(ui, amber(), "Stale");
                }
                ui.label(
                    RichText::new(title)
                        .strong()
                        .color(crate::look::text())
                        .size(13.0),
                );
            });
            if let Some(advice) = alert.spec.advice.as_deref().and_then(text) {
                ui.add_space(3.0);
                ui.label(RichText::new(advice).color(muted()).size(12.0));
            }
        });
}

fn transition_row(ui: &mut egui::Ui, entry: &TransitionEntry) {
    let (kind_color, kind_label) = match entry.kind {
        TransitionKind::Fired => (severity_color(entry.severity), "Fired"),
        TransitionKind::Cleared => (good(), "Cleared"),
    };
    let at = local(entry.at_ms).format("%H:%M:%S").to_string();
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        chip(ui, kind_color, kind_label);
        ui.label(RichText::new(at).color(muted()).monospace().size(11.5));
        ui.label(
            RichText::new(source_label(entry.source))
                .color(muted())
                .size(11.5),
        );
        ui.add(
            egui::Label::new(
                RichText::new(&entry.message)
                    .color(crate::look::text())
                    .size(12.5),
            )
            .wrap(),
        );
    });
}

fn toggle_pill(ui: &mut egui::Ui, on: &mut bool) -> bool {
    let (rect, response) = ui.allocate_exact_size(Vec2::new(44.0, 24.0), Sense::click());
    let response = response.on_hover_cursor(egui::CursorIcon::PointingHand);
    let mut changed = false;
    if response.clicked() {
        *on = !*on;
        changed = true;
    }
    let p = ui.painter();
    let (track_fill, thumb_fill, thumb_x) = if *on {
        (primary(), on_primary(), rect.right() - 12.0)
    } else {
        (track(), muted(), rect.left() + 12.0)
    };
    p.rect_filled(rect, CornerRadius::same(99), track_fill);
    if !*on {
        p.rect_stroke(
            rect,
            CornerRadius::same(99),
            Stroke::new(1.0, outline()),
            egui::StrokeKind::Inside,
        );
    }
    p.circle_filled(Pos2::new(thumb_x, rect.center().y), 8.0, thumb_fill);
    changed
}

fn extract_flags(status: &Value) -> AlertFlags {
    let mut flags = AlertFlags::new();
    if let Some(map) = status["alerts"].as_object() {
        for (k, v) in map {
            flags.insert(k.clone(), v == true);
        }
    }
    flags
}

fn severity_color(severity: Severity) -> Color32 {
    match severity {
        Severity::Critical => critical(),
        Severity::Warning => amber(),
        Severity::Advisory => primary(),
    }
}

fn severity_label(severity: Severity) -> &'static str {
    match severity {
        Severity::Critical => "Critical",
        Severity::Warning => "Warning",
        Severity::Advisory => "Advisory",
    }
}

fn source_label(source: AlertSource) -> &'static str {
    match source {
        AlertSource::Dish => "Dish",
        AlertSource::Router => "Router",
        AlertSource::System => "App",
    }
}
