//! What is wrong now, and what went wrong lately.

use crate::app::Shown;
use crate::look::{AMBER, CRITICAL, GOOD, MUTED, OUTLINE, TEXT, card, chip, dot, duration};
use crate::text::text;
use chrono::{DateTime, Local};
use eframe::egui::{self, CornerRadius, Margin, RichText, Stroke};
use serde_json::Value;
use uplook_core::alert_definitions::{AlertFlags, AlertSource, resolve_alerts, sort_by_severity};
use uplook_core::telemetry::{
    EventKind, OutageEvent, Severity, canonical_cause, outage_event_kind,
};

pub fn show(ui: &mut egui::Ui, shown: &Shown) {
    egui::ScrollArea::vertical().show(ui, |ui| {
        card(ui, "Alerts", |ui| {
            alerts(ui, &shown.status, AlertSource::Dish)
        });
        ui.add_space(12.0);
        card(ui, "Events and outages", |ui| log(ui, &shown.events));
    });
}

pub fn alerts(ui: &mut egui::Ui, status: &Value, source: AlertSource) {
    let whose = match source {
        AlertSource::Dish => "Your dish",
        AlertSource::Router => "Your router",
        AlertSource::System => "This computer",
    };
    if !status.is_object() {
        ui.label(RichText::new(format!("{whose} has not reported yet.")).color(MUTED));
        return;
    }
    let flags = status["alerts"].as_object().map(|flags| {
        flags
            .iter()
            .map(|(name, on)| (name.clone(), on == true))
            .collect::<AlertFlags>()
    });
    let mut firing = resolve_alerts(source.specs(), flags.as_ref(), source);
    firing.retain(|alert| alert.active);
    sort_by_severity(&mut firing);
    if firing.is_empty() {
        egui::Frame::new()
            .fill(GOOD.gamma_multiply(0.10))
            .corner_radius(CornerRadius::same(12))
            .inner_margin(Margin::symmetric(14, 10))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    dot(ui, GOOD);
                    ui.label(RichText::new(format!("{whose} reports no problems.")).color(TEXT));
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
                            .color(TEXT),
                    );
                });
                if let Some(advice) = alert.spec.advice.as_deref().and_then(text) {
                    ui.add_space(2.0);
                    ui.label(RichText::new(advice).color(MUTED).size(12.5));
                }
            });
        ui.add_space(6.0);
    }
}

fn severity_color(severity: Severity) -> egui::Color32 {
    match severity {
        Severity::Critical => CRITICAL,
        Severity::Warning => AMBER,
        Severity::Advisory => MUTED,
    }
}

fn log(ui: &mut egui::Ui, events: &[OutageEvent]) {
    if events.is_empty() {
        ui.label(RichText::new("Your dish has none in its log.").color(MUTED));
        return;
    }
    let outages: Vec<_> = events
        .iter()
        .filter(|event| outage_event_kind(&event.cause) == EventKind::Outage)
        .collect();
    let lost = outages.iter().map(|event| event.duration_ms).sum::<f64>() / 1000.0;
    let since = events
        .iter()
        .map(|event| event.start_ms)
        .fold(f64::MAX, f64::min);
    let noun = if outages.len() == 1 {
        "outage"
    } else {
        "outages"
    };
    ui.label(
        RichText::new(format!(
            "{} {noun} lasting {} in all, since {}. Older ones are missing where nothing was \
             recording.",
            outages.len(),
            duration(lost),
            local(since).format("%b %-d, %H:%M")
        ))
        .color(MUTED)
        .size(12.5),
    );
    ui.add_space(8.0);
    let mut newest_first: Vec<_> = events.iter().collect();
    newest_first.sort_by(|a, b| b.start_ms.total_cmp(&a.start_ms));
    for (idx, event) in newest_first.into_iter().enumerate() {
        if idx > 0 {
            let rect = ui.available_rect_before_wrap();
            ui.painter().hline(
                rect.x_range(),
                rect.top(),
                Stroke::new(1.0, OUTLINE.gamma_multiply(0.35)),
            );
            ui.add_space(6.0);
        }
        row(ui, event);
        ui.add_space(6.0);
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
    let (kind_color, kind_name) = match outage_event_kind(&event.cause) {
        EventKind::Outage => (CRITICAL, "Outage"),
        EventKind::Degraded => (AMBER, "Degraded"),
        EventKind::Info => (MUTED, "Info"),
    };
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        chip(ui, kind_color, kind_name);
        let at = local(event.start_ms).format("%b %-d, %H:%M:%S");
        ui.label(
            RichText::new(at.to_string())
                .color(MUTED)
                .monospace()
                .size(12.0),
        );
        ui.label(RichText::new(label).color(TEXT).strong());
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if event.duration_ms > 0.0 {
                chip(ui, MUTED, &duration(event.duration_ms / 1000.0));
            }
        });
    });
    if let Some(tip) = text(&format!("events.{cause}.tip")) {
        ui.add_space(2.0);
        ui.label(RichText::new(tip).color(MUTED).size(12.0));
    }
}
