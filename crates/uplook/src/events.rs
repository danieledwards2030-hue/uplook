//! What is wrong now, and what went wrong lately.

use crate::look::{amber, chip, critical, dot, duration, good, muted};
use crate::text::text;
use chrono::{DateTime, Local};
use eframe::egui::{self, CornerRadius, Margin, RichText};
use serde_json::Value;
use uplook_core::alert_definitions::{
    AlertFlags, AlertSource, AlertState, resolve_alerts, sort_by_severity,
};
use uplook_core::telemetry::{
    EventKind, OutageEvent, Severity, canonical_cause, outage_event_kind,
};

/// The alerts a device's status reports now, worst first.
pub fn firing(status: &Value, source: AlertSource) -> Vec<AlertState> {
    let flags = status["alerts"].as_object().map(|flags| {
        flags
            .iter()
            .map(|(name, on)| (name.clone(), on == true))
            .collect::<AlertFlags>()
    });
    let mut firing = resolve_alerts(source.specs(), flags.as_ref(), source);
    firing.retain(|alert| alert.active);
    sort_by_severity(&mut firing);
    firing
}

pub fn alerts(ui: &mut egui::Ui, status: &Value, source: AlertSource) {
    let whose = match source {
        AlertSource::Dish => "Your dish",
        AlertSource::Router => "Your router",
        AlertSource::System => "This computer",
    };
    if !status.is_object() {
        ui.label(RichText::new(format!("{whose} has not reported yet.")).color(muted()));
        return;
    }
    let firing = firing(status, source);
    if firing.is_empty() {
        egui::Frame::new()
            .fill(good().gamma_multiply(0.10))
            .corner_radius(CornerRadius::same(12))
            .inner_margin(Margin::symmetric(14, 10))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    dot(ui, good());
                    ui.label(
                        RichText::new(format!("{whose} reports no problems."))
                            .color(crate::look::text()),
                    );
                });
            });
    }
    for alert in &firing {
        let color = severity_color(alert.spec.severity);
        egui::Frame::new()
            .fill(color.gamma_multiply(0.12))
            .corner_radius(CornerRadius::same(12))
            .inner_margin(Margin::symmetric(14, 10))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    dot(ui, color);
                    ui.label(
                        RichText::new(text(&alert.spec.firing).unwrap_or(&alert.spec.key))
                            .strong()
                            .color(crate::look::text()),
                    );
                });
                if let Some(advice) = alert.spec.advice.as_deref().and_then(text) {
                    ui.add_space(2.0);
                    ui.label(RichText::new(advice).color(muted()).size(12.5));
                }
            });
        ui.add_space(6.0);
    }
}

fn severity_color(severity: Severity) -> egui::Color32 {
    match severity {
        Severity::Critical => critical(),
        Severity::Warning => amber(),
        Severity::Advisory => muted(),
    }
}

pub fn local(at_ms: f64) -> DateTime<Local> {
    DateTime::from_timestamp_millis(at_ms as i64)
        .unwrap_or_default()
        .into()
}

pub fn row(ui: &mut egui::Ui, event: &OutageEvent) {
    let cause = canonical_cause(&event.cause);
    let label = text(&format!("events.{cause}.label"))
        .map_or_else(|| cause.replace('_', " ").to_lowercase(), ToOwned::to_owned);
    let is_sleep = cause == "SLEEPING";
    let (kind_color, kind_name) = if is_sleep {
        (muted(), "Sleep")
    } else {
        match outage_event_kind(&event.cause) {
            EventKind::Outage => (critical(), "Outage"),
            EventKind::Degraded => (amber(), "Degraded"),
            EventKind::Info => (muted(), "Info"),
        }
    };
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        chip(ui, kind_color, kind_name);
        let at = local(event.start_ms).format("%b %-d, %H:%M:%S");
        ui.label(
            RichText::new(at.to_string())
                .color(muted())
                .monospace()
                .size(12.0),
        );
        ui.label(RichText::new(label).color(crate::look::text()).strong());
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if event.duration_ms > 0.0 {
                let len = if is_sleep {
                    uplook_recorder::notify::format_readable_seconds(event.duration_ms / 1000.0)
                } else {
                    duration(event.duration_ms / 1000.0)
                };
                chip(ui, muted(), &len);
            }
        });
    });
    if let Some(tip) = text(&format!("events.{cause}.tip")) {
        ui.add_space(2.0);
        ui.label(RichText::new(tip).color(muted()).size(12.0));
    }
}
