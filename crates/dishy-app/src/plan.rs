//! The Starlink plan the chosen dish is on, and its data use by billing cycle.

use crate::look::{DOWN, MUTED, TEXT, card, fact};
use chrono::{DateTime, Days, NaiveDate};
use dishy_cloud::{ServiceLine, number};
use eframe::egui::{self, RichText};
use egui_plot::{Bar, BarChart, Plot};
use serde_json::Value;

/// How Starlink writes "unlimited".
const UNLIMITED_GB: f64 = 100_000.0;

#[derive(Default)]
pub struct Plan {
    /// Counted back from the newest cycle.
    back: usize,
    /// Off until asked, so a screenshot does not say where someone lives.
    personal: bool,
}

/// `2026-12-10` or a full timestamp.
fn date(value: &Value) -> Option<NaiveDate> {
    let text = value.as_str()?;
    DateTime::parse_from_rfc3339(text)
        .map(|at| at.date_naive())
        .ok()
        .or_else(|| text.get(..10)?.parse().ok())
}

fn shown(date: Option<NaiveDate>, format: &str) -> String {
    date.map_or("—".into(), |date| date.format(format).to_string())
}

fn gb(amount: f64) -> String {
    if amount >= 1000.0 {
        format!("{:.2} TB", amount / 1000.0)
    } else {
        format!("{amount:.1} GB")
    }
}

impl Plan {
    pub fn show(&mut self, ui: &mut egui::Ui, line: &ServiceLine) {
        egui::ScrollArea::vertical().show(ui, |ui| {
            card(ui, "Service plan", |ui| self.service(ui, &line.plan));
            ui.add_space(8.0);
            card(ui, "Data by billing cycle", |ui| {
                self.cycles(ui, &line.usage);
            });
        });
    }

    fn service(&mut self, ui: &mut egui::Ui, plan: &Value) {
        if !plan.is_object() {
            ui.label(RichText::new("Starlink did not send your plan's details.").color(MUTED));
            return;
        }
        let of = |value: &Value| value.as_str().unwrap_or("—").to_owned();
        let subscription = &plan["subscription"];
        fact(ui, "Plan", &of(&subscription["productDescription"]), TEXT);
        if let Some(active) = subscription["active"].as_bool() {
            fact(ui, "Active", if active { "yes" } else { "no" }, TEXT);
        }
        let since = shown(date(&subscription["startDate"]), "%B %-d, %Y");
        fact(ui, "Active since", &since, TEXT);
        if self.personal {
            fact(ui, "Service line", &of(&plan["serviceLineNumber"]), TEXT);
            fact(ui, "Account", &of(&plan["accountReferenceId"]), TEXT);
            let address = &plan["serviceAddress"]["formattedAddress"];
            fact(ui, "Address", &of(address), TEXT);
        }
        let label = if self.personal {
            "Hide account and address"
        } else {
            "Show account and address"
        };
        if ui.button(label).clicked() {
            self.personal = !self.personal;
        }
    }

    fn cycles(&mut self, ui: &mut egui::Ui, usage: &Value) {
        // Oldest first.
        let cycles = usage["billingCyclesAnnotated"].as_array();
        let cycles = cycles.map_or(&[][..], Vec::as_slice);
        self.back = self.back.min(cycles.len().saturating_sub(1));
        let Some(cycle) = cycles.iter().rev().nth(self.back) else {
            ui.label(RichText::new("Starlink has not reported a billing cycle yet.").color(MUTED));
            return;
        };
        ui.horizontal_wrapped(|ui| {
            for (back, cycle) in cycles.iter().rev().enumerate() {
                let name = shown(date(&cycle["startDate"]), "%b %Y");
                ui.selectable_value(&mut self.back, back, name);
            }
        });
        let (start, end) = (date(&cycle["startDate"]), date(&cycle["endDate"]));
        let used = number(&cycle["totalAmountGB"]).unwrap_or(0.0);
        ui.label(RichText::new(gb(used)).size(28.0).strong());
        let allowance = match number(&usage["servicePlan"]["usageLimitGB"]) {
            Some(limit) if limit >= UNLIMITED_GB => "of unlimited data".to_owned(),
            Some(limit) if limit > 0.0 => format!("of {} included", gb(limit)),
            _ => "used".to_owned(),
        };
        let (from, to) = (shown(start, "%b %-d"), shown(end, "%b %-d, %Y"));
        ui.label(RichText::new(format!("{allowance}, {from} to {to}")).color(MUTED));
        let lines = cycle["dataUsageSummaryLines"].as_array();
        let over: f64 = lines
            .into_iter()
            .flatten()
            .filter_map(|line| number(&line["overageAmountGB"]))
            .sum();
        if over > 0.0 {
            fact(ui, "Over the allowance", &gb(over), TEXT);
        }
        days(ui, start, &cycle["dailyData"]);
        ui.label(
            RichText::new(
                "Measured by Starlink. What you were charged is not here: Starlink keeps \
                 invoices on its website.",
            )
            .color(MUTED)
            .size(12.0),
        );
    }
}

/// One entry a day, each a list with an amount for every kind of data.
fn days(ui: &mut egui::Ui, start: Option<NaiveDate>, daily: &Value) {
    let Some(daily) = daily.as_array().filter(|daily| !daily.is_empty()) else {
        return;
    };
    let bars = daily.iter().enumerate().map(|(day, amounts)| {
        let amounts = amounts.as_array().into_iter().flatten();
        Bar::new(day as f64, amounts.filter_map(number).sum()).width(0.7)
    });
    let name = move |day: f64| {
        let whole = day.round();
        let near = (day - whole).abs() < 0.01 && whole >= 0.0;
        let date = start.filter(|_| near)?;
        Some(
            date.checked_add_days(Days::new(whole as u64))?
                .format("%b %-d")
                .to_string(),
        )
    };
    let chart = BarChart::new("GB", bars.collect())
        .color(DOWN)
        .element_formatter(Box::new(move |bar, _| {
            let day = name(bar.argument).unwrap_or_default();
            format!("{day}\n{:.2} GB", bar.value)
        }));
    Plot::new("days")
        .y_axis_label("GB")
        .y_grid_spacer(egui_plot::uniform_grid_spacer(|input| {
            // Whole, round steps, about four to the chart.
            let rough = (input.bounds.1 - input.bounds.0).max(0.1) / 4.0;
            let power = 10f64.powf(rough.log10().floor());
            let steps = [1.0, 2.0, 5.0, 10.0].map(|n| n * power);
            let step = steps.into_iter().find(|s| *s >= rough).unwrap_or(rough);
            [step, step * 10.0, step * 100.0]
        }))
        .y_axis_formatter(|mark, _| format!("{}", (mark.value * 100.0).round() / 100.0))
        .height(190.0)
        .allow_drag(false)
        .allow_zoom(false)
        .allow_scroll(false)
        .allow_boxed_zoom(false)
        .show_background(false)
        .show_grid([false, true])
        .x_axis_formatter(move |mark, _| name(mark.value).unwrap_or_default())
        .show(ui, |plot| plot.bar_chart(chart));
}
