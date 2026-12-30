//! The Starlink plan the chosen dish is on, and its data use by billing cycle.

use crate::charts::{BarSeries, bar_chart};
use crate::insights::{cycle_forecast, date};
use crate::look::{
    amber, card, chip, down, fact, good, muted, outlined_button, segmented_control, text, track,
};
use chrono::{Days, NaiveDate};
use eframe::egui::{self, Color32, RichText};
use serde_json::Value;
use uplook_cloud::{ServiceLine, number};

/// How Starlink writes "unlimited".
const UNLIMITED_GB: f64 = 100_000.0;

#[derive(Default)]
pub struct Plan {
    /// Counted back from the newest cycle.
    back: usize,
    /// Off until asked, so a screenshot does not say where someone lives.
    personal: bool,
}

fn shown(date: Option<NaiveDate>, format: &str) -> String {
    date.map_or("—".into(), |date| date.format(format).to_string())
}

pub fn gb(amount: f64) -> String {
    if amount >= 1000.0 {
        format!("{:.2} TB", amount / 1000.0)
    } else {
        format!("{amount:.1} GB")
    }
}

impl Plan {
    pub fn show(&mut self, ui: &mut egui::Ui, line: &ServiceLine) {
        egui::ScrollArea::vertical().show(ui, |ui| {
            card(ui, "Data by billing cycle", |ui| {
                self.cycles(ui, &line.usage);
            });
            ui.add_space(12.0);
            card(ui, "Service plan", |ui| self.service(ui, &line.plan));
        });
    }

    fn service(&mut self, ui: &mut egui::Ui, plan: &Value) {
        if !plan.is_object() {
            ui.label(RichText::new("Starlink did not send your plan's details.").color(muted()));
            return;
        }
        let of = |value: &Value| value.as_str().unwrap_or("—").to_owned();
        let subscription = &plan["subscription"];
        fact(ui, "Plan", &of(&subscription["productDescription"]), text());
        if let Some(active) = subscription["active"].as_bool() {
            fact(
                ui,
                "Active",
                if active { "yes" } else { "no" },
                if active { good() } else { amber() },
            );
        }
        ui.add_space(6.0);
        egui::CollapsingHeader::new(RichText::new("Details").color(muted()).size(12.5))
            .id_salt("plan_service_details")
            .default_open(false)
            .show(ui, |ui| {
                ui.add_space(4.0);
                let since = shown(date(&subscription["startDate"]), "%B %-d, %Y");
                fact(ui, "Active since", &since, text());
                if self.personal {
                    fact(ui, "Service line", &of(&plan["serviceLineNumber"]), text());
                    fact(ui, "Account", &of(&plan["accountReferenceId"]), text());
                    let address = &plan["serviceAddress"]["formattedAddress"];
                    fact(ui, "Address", &of(address), text());
                }
                ui.add_space(4.0);
                let label = if self.personal {
                    "Hide account and address"
                } else {
                    "Show account and address"
                };
                if outlined_button(ui, label).clicked() {
                    self.personal = !self.personal;
                }
            });
    }

    fn cycles(&mut self, ui: &mut egui::Ui, usage: &Value) {
        // Oldest first.
        let cycles = usage["billingCyclesAnnotated"].as_array();
        let cycles = cycles.map_or(&[][..], Vec::as_slice);
        self.back = self.back.min(cycles.len().saturating_sub(1));
        let Some(cycle) = cycles.iter().rev().nth(self.back) else {
            ui.label(
                RichText::new("Starlink has not reported a billing cycle yet.").color(muted()),
            );
            return;
        };
        let labels: Vec<String> = cycles
            .iter()
            .rev()
            .map(|cycle| shown(date(&cycle["startDate"]), "%b %Y"))
            .collect();
        let options: Vec<(usize, &str)> = labels
            .iter()
            .enumerate()
            .map(|(back, label)| (back, label.as_str()))
            .collect();
        segmented_control(ui, &mut self.back, &options);
        ui.add_space(10.0);
        let (start, end) = (date(&cycle["startDate"]), date(&cycle["endDate"]));
        let used = number(&cycle["totalAmountGB"]).unwrap_or(0.0);
        let limit = number(&usage["servicePlan"]["usageLimitGB"]);
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(gb(used))
                    .size(28.0)
                    .strong()
                    .color(Color32::WHITE),
            );
            if let Some(lim) = limit
                && lim >= UNLIMITED_GB
            {
                chip(ui, good(), "Unlimited");
            }
        });
        let allowance = match limit {
            Some(limit) if limit >= UNLIMITED_GB => "of unlimited data".to_owned(),
            Some(limit) if limit > 0.0 => format!("of {} included", gb(limit)),
            _ => "used".to_owned(),
        };
        let (from, to) = (shown(start, "%b %-d"), shown(end, "%b %-d, %Y"));
        ui.label(RichText::new(format!("{allowance}  ·  {from} to {to}")).color(muted()));

        if let Some(lim) = limit
            && lim > 0.0
            && lim < UNLIMITED_GB
        {
            ui.add_space(6.0);
            let frac = (used / lim).clamp(0.0, 1.0) as f32;
            let (rect, _) =
                ui.allocate_exact_size(egui::vec2(ui.available_width(), 6.0), egui::Sense::hover());
            ui.painter().rect_filled(rect, 3.0, track());
            let filled =
                egui::Rect::from_min_size(rect.min, egui::vec2(rect.width() * frac, rect.height()));
            let bar_color = if frac > 0.9 { amber() } else { down() };
            ui.painter().rect_filled(filled, 3.0, bar_color);
        }

        let lines = cycle["dataUsageSummaryLines"].as_array();
        let over: f64 = lines
            .into_iter()
            .flatten()
            .filter_map(|line| number(&line["overageAmountGB"]))
            .sum();
        if over > 0.0 {
            ui.add_space(6.0);
            fact(ui, "Over the allowance", &gb(over), amber());
        }
        if self.back == 0
            && let Some(ahead) = cycle_forecast(usage)
        {
            ui.add_space(10.0);
            ahead.show(ui);
        }
        ui.add_space(10.0);
        days(ui, start, &cycle["dailyData"]);
        ui.add_space(6.0);
        ui.label(
            RichText::new(
                "Measured by Starlink. What you were charged is not here: Starlink keeps \
                 invoices on its website.",
            )
            .color(muted())
            .size(12.0),
        );
    }
}

/// One entry a day, each a list with an amount for every kind of data.
fn days(ui: &mut egui::Ui, start: Option<NaiveDate>, daily: &Value) {
    let Some(daily) = daily.as_array().filter(|daily| !daily.is_empty()) else {
        return;
    };
    let values: Vec<Option<f64>> = daily
        .iter()
        .map(|amounts| {
            let sum: f64 = amounts
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(number)
                .sum();
            Some(sum)
        })
        .collect();
    bar_chart(
        ui,
        "days",
        195.0,
        Some("GB"),
        |day| {
            start
                .and_then(|date| date.checked_add_days(Days::new(day as u64)))
                .map_or_else(
                    || format!("Day {}", day + 1),
                    |d| d.format("%b %-d").to_string(),
                )
        },
        |v| format!("{v:.2} GB"),
        &[BarSeries {
            label: "GB",
            color: down(),
            values: &values,
        }],
    );
}
