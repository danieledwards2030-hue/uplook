//! What is wrong now, and what went wrong lately.

use crate::app::Shown;
use crate::look::{AMBER, CRITICAL, GOOD, MUTED, TEXT, card, dot, duration};
use crate::text::text;
use chrono::{DateTime, Local};
use eframe::egui::{self, RichText};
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
        ui.add_space(8.0);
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
        ui.horizontal(|ui| {
            dot(ui, GOOD);
            ui.label(format!("{whose} reports no problems."));
        });
    }
    for alert in &firing {
        ui.horizontal(|ui| {
            dot(ui, severity_color(alert.spec.severity));
            ui.label(text(&alert.spec.firing).unwrap_or(&alert.spec.key));
        });
        if let Some(advice) = alert.spec.advice.as_deref().and_then(text) {
            ui.label(RichText::new(advice).color(MUTED));
        }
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
        .color(MUTED),
    );
    ui.add_space(6.0);
    let mut newest_first: Vec<_> = events.iter().collect();
    newest_first.sort_by(|a, b| b.start_ms.total_cmp(&a.start_ms));
    for event in newest_first {
        ui.separator();
        row(ui, event);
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
    ui.horizontal(|ui| {
        dot(
            ui,
            match outage_event_kind(&event.cause) {
                EventKind::Outage => CRITICAL,
                EventKind::Degraded => AMBER,
                EventKind::Info => MUTED,
            },
        );
        let at = local(event.start_ms).format("%b %-d, %H:%M:%S");
        ui.label(RichText::new(at.to_string()).color(MUTED).monospace());
        ui.label(RichText::new(label).color(TEXT));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if event.duration_ms > 0.0 {
                ui.label(duration(event.duration_ms / 1000.0));
            }
        });
    });
    if let Some(tip) = text(&format!("events.{cause}.tip")) {
        ui.label(RichText::new(tip).color(MUTED).size(12.0));
    }
}
