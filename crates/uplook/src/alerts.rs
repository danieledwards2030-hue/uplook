//! In-app alert bell, popover, and throttled system notifications.

use crate::events::local;
use crate::look::{
    AMBER, CRITICAL, GOOD, MUTED, ON_PRIMARY, OUTLINE, PRIMARY, SURFACE, SURFACE_ALT, TEXT,
    bell_icon, chip, dot, outlined_button,
};
use crate::text::text;
use eframe::egui::{
    self, Align2, Color32, CornerRadius, FontId, Margin, Pos2, RichText, Sense, Stroke, Vec2,
};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::process::Command;
use uplook_core::alert_definitions::{AlertFlags, AlertSource, AlertState};
use uplook_core::alert_engine::{
    AlertEngine, AlertObservation, DishReading, NotificationState, NotificationThrottle,
    RouterReading, SystemReading, TransitionKind, describe_transition,
};
use uplook_core::router_presence::router_presence;
use uplook_core::telemetry::Severity;

const PREFS_FILE: &str = "alerts-prefs.json";
const MAX_HISTORY: usize = 50;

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
    throttle: NotificationThrottle,
    notifications: NotificationState,
    history: Vec<TransitionEntry>,
    open: bool,
    feed_key: Option<String>,
    baseline_taken: bool,
    last_dish_status: Option<Value>,
    last_router_status: Option<Value>,
    last_dish_unreachable: Option<bool>,
    persist_prefs: bool,
}

impl Alerts {
    pub fn new(persist_prefs: bool) -> Self {
        let wanted = if persist_prefs {
            load_pref()
        } else {
            Some(false)
        };
        let (deliverable, reason) = detect_notification_support();
        Self {
            engine: AlertEngine::default(),
            throttle: NotificationThrottle::default(),
            notifications: NotificationState {
                wanted,
                deliverable,
                reason,
            },
            history: Vec::new(),
            open: false,
            feed_key: None,
            baseline_taken: false,
            last_dish_status: None,
            last_router_status: None,
            last_dish_unreachable: None,
            persist_prefs,
        }
    }

    /// Feed already-fetched dish, router, and system state into `AlertEngine`.
    /// Never triggers any network poll.
    pub fn observe(
        &mut self,
        feed_key: &str,
        dish_status: &Value,
        router_status: Option<&Value>,
        dish_unreachable: bool,
        now_ms: f64,
    ) {
        if self.feed_key.as_deref() != Some(feed_key) {
            self.feed_key = Some(feed_key.to_owned());
            self.engine = AlertEngine::default();
            self.history.clear();
            self.baseline_taken = false;
            self.last_dish_status = None;
            self.last_router_status = None;
            self.last_dish_unreachable = None;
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

        if self.last_dish_unreachable != Some(dish_unreachable) {
            self.last_dish_unreachable = Some(dish_unreachable);
            let mut sys_flags = AlertFlags::new();
            sys_flags.insert("dishUnreachable".into(), dish_unreachable);
            observation.system = Some(SystemReading {
                alerts: sys_flags,
                at_ms: now_ms,
            });
            changed = true;
        }

        if !changed {
            return;
        }

        let transitions = self.engine.update(&observation);
        let notify_live = self.baseline_taken;
        if dish_status.is_object() || dish_unreachable {
            self.baseline_taken = true;
        }

        for transition in transitions {
            let wording_key = match transition.kind {
                TransitionKind::Fired => &transition.spec.spec.firing,
                TransitionKind::Cleared => &transition.spec.spec.ok,
            };
            let message = text(wording_key).unwrap_or(&transition.key).to_owned();
            self.history.insert(
                0,
                TransitionEntry {
                    at_ms: transition.at_ms,
                    kind: transition.kind,
                    source: transition.source,
                    severity: transition.spec.spec.severity,
                    message,
                },
            );
            if self.history.len() > MAX_HISTORY {
                self.history.truncate(MAX_HISTORY);
            }

            if notify_live
                && self.notifications.requested()
                && self.notifications.deliverable
                && let Some(notif) = describe_transition(&transition, &|key, vars| {
                    translate_alert(key, vars.iter().map(|(k, v)| (k.as_str(), v.as_str())))
                })
                && self.throttle.allow(&notif.key, now_ms)
            {
                send_system_notification(notif.title, notif.body);
            }
        }
    }

    pub fn set_open(&mut self, open: bool) {
        self.open = open;
    }

    /// Draw the top-bar bell button with a severity-colored count badge.
    pub fn bell_button(&mut self, ui: &mut egui::Ui) {
        let active = self.engine.active_alerts();
        let count = active.len();
        let worst = active.first().map(|a| a.spec.severity);
        let badge_color = worst.map(severity_color);

        let size = Vec2::new(36.0, 30.0);
        let (rect, response) = ui.allocate_exact_size(size, Sense::click());
        let response = response.on_hover_cursor(egui::CursorIcon::PointingHand);
        let hovered = response.hovered();

        let bg = if self.open {
            SURFACE
        } else if hovered {
            Color32::from_rgb(43, 45, 50)
        } else {
            Color32::TRANSPARENT
        };
        let p = ui.painter();
        p.rect_filled(rect, CornerRadius::same(99), bg);
        if self.open {
            p.rect_stroke(
                rect,
                CornerRadius::same(99),
                Stroke::new(1.0, PRIMARY.gamma_multiply(0.6)),
                egui::StrokeKind::Inside,
            );
        }

        let icon_color = match worst {
            Some(Severity::Critical) => CRITICAL,
            Some(Severity::Warning) => AMBER,
            Some(Severity::Advisory) => PRIMARY,
            None if hovered || self.open => TEXT,
            None => MUTED,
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
                Some(Severity::Advisory) => ON_PRIMARY,
                _ => Color32::from_rgb(20, 20, 22),
            };
            p.text(
                badge_center,
                Align2::CENTER_CENTER,
                label,
                FontId::proportional(10.0),
                fg,
            );
        }

        let hover = match count {
            0 => "Alerts — all healthy".into(),
            1 => "1 active alert".into(),
            n => format!("{n} active alerts"),
        };
        if response.on_hover_text(hover).clicked() {
            self.open = !self.open;
        }
    }

    /// Show the alerts modal when open.
    pub fn show_popover(&mut self, ctx: &egui::Context) {
        if !self.open {
            return;
        }
        let active = self.engine.active_alerts();
        let mut close = false;
        let modal = egui::Modal::new(egui::Id::unique("alerts_popover"))
            .frame(
                egui::Frame::new()
                    .fill(SURFACE)
                    .stroke(Stroke::new(1.0, OUTLINE.gamma_multiply(0.7)))
                    .corner_radius(CornerRadius::same(18))
                    .inner_margin(Margin::same(20)),
            )
            .show(ctx, |ui| {
                ui.set_width(560.0);

                // Header
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Alerts").size(18.0).strong().color(TEXT));
                    ui.add_space(6.0);
                    match active.len() {
                        0 => chip(ui, GOOD, "All healthy"),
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

                // System notifications toggle row
                egui::Frame::new()
                    .fill(SURFACE_ALT)
                    .corner_radius(CornerRadius::same(12))
                    .inner_margin(Margin::symmetric(14, 10))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            ui.vertical(|ui| {
                                ui.label(
                                    RichText::new("System notifications")
                                        .color(TEXT)
                                        .size(13.0)
                                        .strong(),
                                );
                                let sub = if !self.notifications.deliverable {
                                    self.notifications
                                        .reason
                                        .as_deref()
                                        .unwrap_or("Unavailable on this system.")
                                } else {
                                    "Notify when important alerts fire or clear (throttled per alert)."
                                };
                                ui.label(RichText::new(sub).color(MUTED).size(11.5));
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
                                            save_pref(enabled);
                                        }
                                    }
                                },
                            );
                        });
                        if let Some(problem) = self.notifications.problem() {
                            ui.add_space(4.0);
                            ui.label(RichText::new(problem).color(AMBER).size(11.5));
                        }
                    });

                ui.add_space(12.0);

                egui::ScrollArea::vertical()
                    .min_scrolled_height(420.0)
                    .max_height(460.0)
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        // Active alerts
                        ui.label(
                            RichText::new("Active alerts")
                                .color(MUTED)
                                .size(12.0)
                                .strong(),
                        );
                        ui.add_space(5.0);
                        if active.is_empty() {
                            egui::Frame::new()
                                .fill(GOOD.gamma_multiply(0.10))
                                .corner_radius(CornerRadius::same(12))
                                .inner_margin(Margin::symmetric(14, 10))
                                .show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    ui.horizontal(|ui| {
                                        dot(ui, GOOD);
                                        ui.label(
                                            RichText::new(
                                                "No active alerts from your dish, router, or app.",
                                            )
                                            .color(TEXT)
                                            .size(13.0),
                                        );
                                    });
                                });
                        } else {
                            for alert in &active {
                                active_alert_row(ui, alert);
                                ui.add_space(5.0);
                            }
                        }

                        ui.add_space(10.0);

                        // Recent session transitions
                        ui.label(
                            RichText::new("Recent transitions this session")
                                .color(MUTED)
                                .size(12.0)
                                .strong(),
                        );
                        ui.add_space(6.0);
                        if self.history.is_empty() {
                            ui.label(
                                RichText::new("No alert changes recorded since launch.")
                                    .color(MUTED)
                                    .size(12.5),
                            );
                        } else {
                            for (idx, entry) in self.history.iter().enumerate() {
                                if idx > 0 {
                                    let rect = ui.available_rect_before_wrap();
                                    ui.painter().hline(
                                        rect.x_range(),
                                        rect.top(),
                                        Stroke::new(1.0, OUTLINE.gamma_multiply(0.35)),
                                    );
                                    ui.add_space(5.0);
                                }
                                transition_row(ui, entry);
                                ui.add_space(5.0);
                            }
                        }
                    });
            });

        if close || modal.should_close() {
            self.open = false;
        }
    }
}

fn active_alert_row(ui: &mut egui::Ui, alert: &AlertState) {
    let color = severity_color(alert.spec.severity);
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
                chip(ui, MUTED, src_label);
                ui.label(RichText::new(title).strong().color(TEXT).size(13.0));
            });
            if let Some(advice) = alert.spec.advice.as_deref().and_then(text) {
                ui.add_space(3.0);
                ui.label(RichText::new(advice).color(MUTED).size(12.0));
            }
        });
}

fn transition_row(ui: &mut egui::Ui, entry: &TransitionEntry) {
    let (kind_color, kind_label) = match entry.kind {
        TransitionKind::Fired => (severity_color(entry.severity), "Fired"),
        TransitionKind::Cleared => (GOOD, "Cleared"),
    };
    let at = local(entry.at_ms).format("%H:%M:%S").to_string();
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        chip(ui, kind_color, kind_label);
        ui.label(RichText::new(at).color(MUTED).monospace().size(11.5));
        ui.label(
            RichText::new(source_label(entry.source))
                .color(MUTED)
                .size(11.5),
        );
        ui.add(egui::Label::new(RichText::new(&entry.message).color(TEXT).size(12.5)).wrap());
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
        (PRIMARY, ON_PRIMARY, rect.right() - 12.0)
    } else {
        (Color32::from_rgb(56, 59, 66), MUTED, rect.left() + 12.0)
    };
    p.rect_filled(rect, CornerRadius::same(99), track_fill);
    if !*on {
        p.rect_stroke(
            rect,
            CornerRadius::same(99),
            Stroke::new(1.0, OUTLINE),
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
        Severity::Critical => CRITICAL,
        Severity::Warning => AMBER,
        Severity::Advisory => PRIMARY,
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

fn translate_alert<'a>(key: &str, vars: impl Iterator<Item = (&'a str, &'a str)>) -> String {
    let mut out = if key == "alerts.deviceApp" {
        text(key)
            .map(|s| s.replace("Dishylink", "Uplook"))
            .unwrap_or_else(|| "Uplook".into())
    } else {
        text(key).unwrap_or(key).to_owned()
    };
    for (name, value) in vars {
        out = out.replace(&format!("{{{{{name}}}}}"), value);
    }
    out
}

fn prefs_path() -> Option<PathBuf> {
    uplook_recorder::folder().ok().map(|f| f.join(PREFS_FILE))
}

fn load_pref() -> Option<bool> {
    let path = prefs_path()?;
    let content = std::fs::read_to_string(path).ok()?;
    let parsed: Value = serde_json::from_str(&content).ok()?;
    parsed["systemNotifications"].as_bool()
}

fn save_pref(enabled: bool) {
    let Some(path) = prefs_path() else {
        return;
    };
    let payload = json!({ "systemNotifications": enabled });
    if let Ok(text) = serde_json::to_string_pretty(&payload) {
        let _ = std::fs::write(path, text);
    }
}

#[cfg(target_os = "macos")]
fn detect_notification_support() -> (bool, Option<String>) {
    if std::path::Path::new("/usr/bin/osascript").exists() {
        (true, None)
    } else {
        (
            false,
            Some("osascript was not found, so macOS notifications cannot be sent.".into()),
        )
    }
}

#[cfg(target_os = "linux")]
fn detect_notification_support() -> (bool, Option<String>) {
    let found = std::env::var_os("PATH").is_some_and(|paths| {
        std::env::split_paths(&paths).any(|dir| dir.join("notify-send").is_file())
    });
    if found {
        (true, None)
    } else {
        (
            false,
            Some("Install notify-send (libnotify) to receive desktop notifications.".into()),
        )
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn detect_notification_support() -> (bool, Option<String>) {
    (
        false,
        Some("System notifications are not supported on this operating system yet.".into()),
    )
}

#[cfg(target_os = "macos")]
fn escape_applescript(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\r' => out.push_str("\\r"),
            '\n' => out.push_str("\\n"),
            _ => out.push(ch),
        }
    }
    out
}

fn send_system_notification(title: String, body: String) {
    std::thread::spawn(move || {
        #[cfg(target_os = "macos")]
        {
            let script = format!(
                "display notification \"{}\" with title \"{}\"",
                escape_applescript(&body),
                escape_applescript(&title)
            );
            let _ = Command::new("/usr/bin/osascript")
                .args(["-e", &script])
                .status();
        }
        #[cfg(target_os = "linux")]
        {
            let _ = Command::new("notify-send").args([&title, &body]).status();
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        {
            let _ = (title, body);
        }
    });
}
