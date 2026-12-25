//! Network Rules UI: rule list, empty state, rule form/summary, warnings with
//! action buttons, and delete/release confirmation modal (items 1, 3, 9–15).

use crate::account::AccountFeed;
use crate::look::{
    AMBER, CRITICAL, GOOD, MUTED, OUTLINE, SURFACE, SURFACE_ALT, TEXT, card, outlined_button,
    text_button,
};
use crate::network;
use eframe::egui::{self, Color32, CornerRadius, Margin, RichText, Stroke};
use serde_json::Value;
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, channel};
use uplook_core::data_meter::{MeterCycle, format_allowance, format_duration};
use uplook_core::schedule::{Schedule, ScheduleMode, ScheduleWindow};
use uplook_recorder::rules::{
    DishRules, PAUSE_STOPPED_MESSAGE, PauseOwnership, ReleaseBatchResult, RulePausedDevice,
    countdown_explanation, delete_rule, load_rules, paused_by_rules, restart_rule,
    retry_rule_pause, set_rule_enabled, upsert_device_rule, would_pause_immediately,
};

const WEEKDAYS: [&str; 7] = [
    "Sunday",
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CycleChoice {
    Daily,
    Weekly,
    Monthly,
    Once,
}

#[derive(Debug, Clone)]
pub struct RuleForm {
    pub client_key: String,
    pub client_id: Option<u64>,
    pub label: String,
    pub mac_address: Option<String>,
    pub auto_pause: bool,
    // Data limit
    pub data_enabled: bool,
    pub data_gb: String,
    cycle: CycleChoice,
    weekly_weekday: u8,
    monthly_day: u8,
    // Countdown
    pub countdown_enabled: bool,
    pub countdown_hours: u32,
    pub countdown_minutes: u32,
    // Schedule
    pub schedule_enabled: bool,
    pub schedule_mode: ScheduleMode,
    pub schedule_days: [bool; 7],
    pub start_hour: u8,
    pub start_minute: u8,
    pub end_hour: u8,
    pub end_minute: u8,
}

impl RuleForm {
    pub fn for_device(client: &Value) -> Self {
        let label = crate::devices::name(client).to_owned();
        Self {
            client_key: network::key(client),
            client_id: client["clientId"].as_u64(),
            label,
            mac_address: client["macAddress"].as_str().map(str::to_owned),
            auto_pause: true,
            data_enabled: false,
            data_gb: "10".into(),
            cycle: CycleChoice::Daily,
            weekly_weekday: 1, // Monday
            monthly_day: 1,
            countdown_enabled: false,
            countdown_hours: 2,
            countdown_minutes: 0,
            schedule_enabled: false,
            schedule_mode: ScheduleMode::Block,
            schedule_days: [true; 7],
            start_hour: 22,
            start_minute: 0,
            end_hour: 7,
            end_minute: 0,
        }
    }

    pub fn build_cycle(&self) -> MeterCycle {
        match self.cycle {
            CycleChoice::Daily => MeterCycle::Daily,
            CycleChoice::Weekly => MeterCycle::Weekly {
                weekday: f64::from(self.weekly_weekday.min(6)),
            },
            CycleChoice::Monthly => MeterCycle::Monthly {
                day: f64::from(self.monthly_day.clamp(1, 31)),
            },
            CycleChoice::Once => MeterCycle::Once,
        }
    }

    pub fn build_allocation_bytes(&self) -> f64 {
        if !self.data_enabled {
            return 0.0;
        }
        self.data_gb
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|n| n.is_finite() && *n > 0.0)
            .map_or(0.0, |gb| gb * 1e9)
    }

    pub fn build_countdown_ms(&self) -> Option<f64> {
        if !self.countdown_enabled {
            return None;
        }
        let total_min = u64::from(self.countdown_hours) * 60 + u64::from(self.countdown_minutes);
        (total_min > 0).then_some(total_min as f64 * 60_000.0)
    }

    pub fn build_schedule(&self) -> Option<Schedule> {
        if !self.schedule_enabled {
            return None;
        }
        let weekdays: Vec<u8> = self
            .schedule_days
            .iter()
            .enumerate()
            .filter(|(_, on)| **on)
            .map(|(idx, _)| idx as u8)
            .collect();
        if weekdays.is_empty() {
            return None;
        }
        Some(Schedule {
            mode: self.schedule_mode,
            windows: vec![ScheduleWindow {
                weekdays,
                start_minute: i64::from(self.start_hour) * 60 + i64::from(self.start_minute),
                end_minute: i64::from(self.end_hour) * 60 + i64::from(self.end_minute),
                from_date: None,
                to_date: None,
            }],
        })
    }

    pub fn summary_lines(&self, now_ms: f64) -> (Vec<String>, Option<String>) {
        let mut lines = Vec::new();
        if self.data_enabled {
            let bytes = self.build_allocation_bytes();
            let cycle_desc = match self.cycle {
                CycleChoice::Daily => "per day (resets at midnight)".to_owned(),
                CycleChoice::Weekly => {
                    format!(
                        "per week (resets on {})",
                        WEEKDAYS[self.weekly_weekday.min(6) as usize]
                    )
                }
                CycleChoice::Monthly => format!(
                    "per month (resets on day {})",
                    self.monthly_day.clamp(1, 31)
                ),
                CycleChoice::Once => "total (does not reset)".to_owned(),
            };
            if bytes > 0.0 {
                lines.push(format!(
                    "Data limit: {} {cycle_desc}.",
                    format_allowance(bytes)
                ));
            }
        }
        if let Some(cd) = self.build_countdown_ms() {
            lines.push(countdown_explanation(cd));
        }
        let sched = self.build_schedule();
        if let Some(s) = &sched {
            let verb = match s.mode {
                ScheduleMode::Block => "Paused",
                ScheduleMode::Allow => "Allowed",
            };
            lines.push(format!(
                "Schedule: {verb} {:02}:{:02}–{:02}:{:02}.",
                self.start_hour, self.start_minute, self.end_hour, self.end_minute
            ));
        }
        if !self.auto_pause {
            lines.push("Notify only — this rule won't pause the device automatically.".into());
        }
        let immediate = would_pause_immediately(
            self.auto_pause,
            sched.as_ref(),
            self.build_countdown_ms(),
            now_ms,
        )
        .then(|| format!("This rule will pause {} immediately.", self.label));
        (lines, immediate)
    }
}

struct PendingDelete {
    dish_id: String,
    rule_key: String,
    label: String,
    paused_devices: Vec<RulePausedDevice>,
    error: Option<String>,
}

pub enum RulesAction {
    None,
    /// User tapped Unpause on a "Still paused" warning (delegates to Network's pause writer).
    UnpauseDevice(String),
    /// User tapped Pick This Mac on a host-unknown warning.
    PickHost,
}

#[derive(Default)]
pub struct RulesPanel {
    pub form: Option<RuleForm>,
    pub form_error: Option<String>,
    pub banner: Option<(bool, String)>,
    pending_delete: Option<PendingDelete>,
    release_rx: Option<Receiver<ReleaseBatchResult>>,
}

impl RulesPanel {
    pub fn open_new_rule(&mut self, live_devices: &[Value]) {
        if let Some(first) = live_devices.first() {
            self.form = Some(RuleForm::for_device(first));
            self.form_error = None;
        } else {
            self.banner = Some((
                true,
                "No devices are connected yet. Connect a device to create a rule.".into(),
            ));
        }
    }

    pub fn poll_release(&mut self, folder: Option<&PathBuf>) {
        let Some(rx) = &self.release_rx else {
            return;
        };
        if let Ok(result) = rx.try_recv() {
            self.release_rx = None;
            if result.still_paused.is_empty() {
                if let (Some(pending), Some(dir)) = (self.pending_delete.take(), folder) {
                    let _ = delete_rule(dir, &pending.dish_id, &pending.rule_key);
                    self.banner = Some((
                        false,
                        format!(
                            "Released paused devices and deleted rule for {}.",
                            pending.label
                        ),
                    ));
                }
            } else {
                let names: Vec<String> = result
                    .still_paused
                    .iter()
                    .map(|(name, why)| format!("{name} ({why})"))
                    .collect();
                let msg = format!("Still paused: {}. Rule was not deleted.", names.join(", "));
                if let Some(pending) = &mut self.pending_delete {
                    pending.error = Some(msg.clone());
                }
                self.banner = Some((true, msg));
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        folder: Option<&PathBuf>,
        account: Option<&AccountFeed>,
        dish_id: Option<&str>,
        router_id: Option<&str>,
        live_devices: &[Value],
        dish_reachable: bool,
    ) -> RulesAction {
        let mut action = RulesAction::None;
        self.poll_release(folder);
        let now_ms = crate::feed::now_ms();

        let (Some(dir), Some(dish)) = (folder, dish_id) else {
            card(ui, "Rules", |ui| {
                ui.label(
                    RichText::new("Sign in to Starlink to create network rules.")
                        .color(MUTED)
                        .size(13.0),
                );
            });
            return action;
        };

        let dish_rules: DishRules = load_rules(dir)
            .dishes
            .get(dish)
            .cloned()
            .unwrap_or_default();

        // Status / warning banner (every warning has a button for what to do next — item 14).
        if let Some((is_warn, msg)) = self.banner.clone() {
            let color = if is_warn { AMBER } else { GOOD };
            egui::Frame::new()
                .fill(color.gamma_multiply(0.12))
                .corner_radius(CornerRadius::same(10))
                .inner_margin(Margin::symmetric(12, 8))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(&msg).color(color).size(12.5));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if text_button(ui, "Dismiss").clicked() {
                                self.banner = None;
                            }
                        });
                    });
                });
            ui.add_space(8.0);
        }

        // Item 1: Keep "Still paused" with an Unpause button on screen until released!
        for own in dish_rules.ownership.values() {
            if own.still_paused && !own.by_hand {
                let name = if own.label.is_empty() {
                    own.client_key.as_str()
                } else {
                    own.label.as_str()
                };
                egui::Frame::new()
                    .fill(CRITICAL.gamma_multiply(0.12))
                    .stroke(Stroke::new(1.0, CRITICAL.gamma_multiply(0.45)))
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(Margin::symmetric(12, 8))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(format!(
                                    "Still paused: {name}. Uplook will keep trying to release it."
                                ))
                                .color(CRITICAL)
                                .size(12.5),
                            );
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if outlined_button(ui, "Unpause").clicked() {
                                        action = RulesAction::UnpauseDevice(own.client_key.clone());
                                    }
                                },
                            );
                        });
                    });
                ui.add_space(8.0);
            }
        }

        // Item 15: Empty state — one short sentence and "New rule".
        if dish_rules.rules.is_empty() && self.form.is_none() {
            card(ui, "Rules", |ui| {
                ui.label(
                    RichText::new("Limit a device's data, time, or schedule.")
                        .color(MUTED)
                        .size(13.0),
                );
                ui.add_space(10.0);
                if outlined_button(ui, "New rule").clicked() {
                    self.open_new_rule(live_devices);
                }
            });
            return action;
        }

        // Header row with "New rule" and private-address escape note (item 13).
        if self.form.is_none() {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(
                        "A device can escape a rule by rejoining with a new private address.",
                    )
                    .color(MUTED)
                    .size(12.0),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if outlined_button(ui, "New rule").clicked() {
                        self.open_new_rule(live_devices);
                    }
                });
            });
            ui.add_space(8.0);
        }

        // Rule list
        if !dish_rules.rules.is_empty() && self.form.is_none() {
            for rule in &dish_rules.rules {
                let rk = rule.key();
                let meta = dish_rules.meta.get(&rk);
                let enabled = meta.is_none_or(|m| m.enabled);
                let label = meta
                    .map(|m| m.label.as_str())
                    .filter(|s| !s.is_empty())
                    .unwrap_or(&rule.client_key);
                let own = dish_rules.ownership.get(&rule.client_key);
                let is_online = live_devices
                    .iter()
                    .any(|c| network::key(c) == rule.client_key);

                card(ui, label, |ui| {
                    ui.horizontal(|ui| {
                        let status_color = if !enabled {
                            MUTED
                        } else if own.is_some_and(|o| o.pause_stopped() || o.still_paused) {
                            CRITICAL
                        } else if own.is_some_and(|o| o.rule_paused) {
                            AMBER
                        } else {
                            GOOD
                        };
                        let status_label = if !enabled {
                            "Off"
                        } else if own.is_some_and(PauseOwnership::pause_stopped) {
                            PAUSE_STOPPED_MESSAGE
                        } else if own.is_some_and(|o| o.still_paused) {
                            "Still paused"
                        } else if own.is_some_and(|o| o.rule_paused) {
                            "Paused by rule"
                        } else if own.is_some_and(|o| o.by_hand) {
                            "Paused by hand"
                        } else if !is_online {
                            "Will apply when it reconnects"
                        } else if !rule.auto_pause {
                            "Notify only"
                        } else {
                            "Active"
                        };
                        ui.label(
                            RichText::new(status_label)
                                .color(status_color)
                                .size(12.5)
                                .strong(),
                        );

                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if text_button(ui, "Delete").clicked() {
                                let paused_list = paused_by_rules(dir, Some(dish), Some(&rk));
                                if paused_list.is_empty() {
                                    let _ = delete_rule(dir, dish, &rk);
                                    self.banner =
                                        Some((false, format!("Deleted rule for {label}.")));
                                } else {
                                    self.pending_delete = Some(PendingDelete {
                                        dish_id: dish.to_owned(),
                                        rule_key: rk.clone(),
                                        label: label.to_owned(),
                                        paused_devices: paused_list,
                                        error: None,
                                    });
                                }
                            }
                            let toggle_lbl = if enabled { "Turn off" } else { "Turn on" };
                            if text_button(ui, toggle_lbl).clicked() {
                                let _ = set_rule_enabled(dir, dish, &rk, !enabled);
                            }
                            if rule.countdown_ms.is_some()
                                && enabled
                                && text_button(ui, "Restart").clicked()
                            {
                                let _ = restart_rule(dir, dish, &rk, now_ms);
                            }
                        });
                    });

                    ui.add_space(4.0);
                    if rule.allocation_bytes > 0.0 {
                        let used = rule.usage_bytes();
                        ui.label(
                            RichText::new(format!(
                                "Data limit: {} / {}",
                                format_allowance(used),
                                format_allowance(rule.allocation_bytes)
                            ))
                            .color(MUTED)
                            .size(12.5),
                        );
                    }
                    // Item 9: Off should not show time running.
                    if let Some(cd) = rule.countdown_ms {
                        let text = if enabled {
                            let left = rule.countdown_left_ms(now_ms).unwrap_or(cd);
                            format!(
                                "{} ({} left)",
                                countdown_explanation(cd),
                                format_duration(left)
                            )
                        } else {
                            countdown_explanation(cd)
                        };
                        ui.label(RichText::new(text).color(MUTED).size(12.5));
                    }
                    if let Some(sched) = &rule.schedule {
                        let mode_lbl = match sched.mode {
                            ScheduleMode::Block => "Block schedule active",
                            ScheduleMode::Allow => "Allow schedule active",
                        };
                        ui.label(RichText::new(mode_lbl).color(MUTED).size(12.5));
                    }
                    if !rule.auto_pause {
                        ui.label(
                            RichText::new(
                                "Notify only — this rule won't pause the device automatically.",
                            )
                            .color(MUTED)
                            .size(12.0),
                        );
                    }
                    if !dish_reachable {
                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new("Dish isn't reachable right now — doesn't count as a failed try.")
                                    .color(AMBER)
                                    .size(12.0),
                            );
                        });
                    }
                    // Item 14: Exact warning text + actionable button.
                    if let Some(o) = own
                        && o.pause_stopped()
                    {
                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(PAUSE_STOPPED_MESSAGE)
                                    .color(CRITICAL)
                                    .size(12.0),
                            );
                            if outlined_button(ui, "Retry pause").clicked() {
                                let _ = retry_rule_pause(dir, dish, &rule.client_key);
                            }
                            if let Some(err) = &o.last_error
                                && err.to_lowercase().contains("doesn't know")
                                && outlined_button(ui, "Pick This Mac").clicked()
                            {
                                action = RulesAction::PickHost;
                            }
                        });
                    }
                });
                ui.add_space(8.0);
            }
        }

        // New / Edit rule form
        if let Some(mut form) = self.form.take() {
            let mut keep_open = true;
            let mut save_now = false;
            card(ui, "New rule", |ui| {
                // Device picker
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Device").color(TEXT).size(12.5));
                    egui::ComboBox::from_id_salt("rule_device_picker")
                        .selected_text(&form.label)
                        .show_ui(ui, |ui| {
                            for c in live_devices {
                                let ck = network::key(c);
                                let nm = crate::devices::name(c);
                                if ui.selectable_label(form.client_key == ck, nm).clicked() {
                                    form.client_key = ck;
                                    form.client_id = c["clientId"].as_u64();
                                    form.label = nm.to_owned();
                                    form.mac_address = c["macAddress"].as_str().map(str::to_owned);
                                }
                            }
                        });
                });
                ui.add_space(6.0);

                // Item 13: private address escape note
                ui.label(
                    RichText::new(
                        "A device can escape a rule by rejoining with a new private address.",
                    )
                    .color(MUTED)
                    .size(11.5),
                );
                ui.add_space(8.0);

                // Data limit (item 11: start time + weekly/monthly reset day)
                ui.checkbox(&mut form.data_enabled, "Data limit");
                if form.data_enabled {
                    ui.indent("rule_data_indent", |ui| {
                        ui.horizontal(|ui| {
                            ui.label("Allowance (GB)");
                            ui.add(
                                egui::TextEdit::singleline(&mut form.data_gb).desired_width(80.0),
                            );
                        });
                        ui.horizontal(|ui| {
                            ui.label("Resets");
                            egui::ComboBox::from_id_salt("rule_cycle_picker")
                                .selected_text(match form.cycle {
                                    CycleChoice::Daily => "Daily",
                                    CycleChoice::Weekly => "Weekly",
                                    CycleChoice::Monthly => "Monthly",
                                    CycleChoice::Once => "Once",
                                })
                                .show_ui(ui, |ui| {
                                    ui.selectable_value(&mut form.cycle, CycleChoice::Daily, "Daily");
                                    ui.selectable_value(&mut form.cycle, CycleChoice::Weekly, "Weekly");
                                    ui.selectable_value(&mut form.cycle, CycleChoice::Monthly, "Monthly");
                                    ui.selectable_value(&mut form.cycle, CycleChoice::Once, "Once");
                                });
                        });
                        if form.cycle == CycleChoice::Weekly {
                            ui.horizontal(|ui| {
                                ui.label("Reset day");
                                egui::ComboBox::from_id_salt("rule_weekday_picker")
                                    .selected_text(WEEKDAYS[form.weekly_weekday.min(6) as usize])
                                    .show_ui(ui, |ui| {
                                        for (idx, day_name) in WEEKDAYS.iter().enumerate() {
                                            ui.selectable_value(
                                                &mut form.weekly_weekday,
                                                idx as u8,
                                                *day_name,
                                            );
                                        }
                                    });
                            });
                        } else if form.cycle == CycleChoice::Monthly {
                            ui.horizontal(|ui| {
                                ui.label("Reset day of month");
                                ui.add(
                                    egui::DragValue::new(&mut form.monthly_day).range(1..=31),
                                );
                                ui.label(
                                    RichText::new("(shorter months use the last day)")
                                        .color(MUTED)
                                        .size(11.5),
                                );
                            });
                        }
                        ui.label(
                            RichText::new(
                                "Starts counting from the router's reading when you save (usage before now isn't counted).",
                            )
                            .color(MUTED)
                            .size(11.5),
                        );
                    });
                }
                ui.add_space(6.0);

                // Countdown (item 9)
                ui.checkbox(&mut form.countdown_enabled, "Countdown timer");
                if form.countdown_enabled {
                    ui.indent("rule_countdown_indent", |ui| {
                        ui.horizontal(|ui| {
                            ui.add(egui::DragValue::new(&mut form.countdown_hours).range(0..=24));
                            ui.label("hours");
                            ui.add(egui::DragValue::new(&mut form.countdown_minutes).range(0..=59));
                            ui.label("minutes");
                        });
                        if let Some(cd) = form.build_countdown_ms() {
                            ui.label(
                                RichText::new(countdown_explanation(cd))
                                    .color(MUTED)
                                    .size(12.0),
                            );
                        }
                    });
                }
                ui.add_space(6.0);

                // Schedule
                ui.checkbox(&mut form.schedule_enabled, "Schedule");
                if form.schedule_enabled {
                    ui.indent("rule_sched_indent", |ui| {
                        ui.horizontal(|ui| {
                            ui.radio_value(
                                &mut form.schedule_mode,
                                ScheduleMode::Block,
                                "Pause during",
                            );
                            ui.radio_value(
                                &mut form.schedule_mode,
                                ScheduleMode::Allow,
                                "Allow only during",
                            );
                        });
                        ui.horizontal(|ui| {
                            for (i, short) in ["Su", "Mo", "Tu", "We", "Th", "Fr", "Sa"]
                                .iter()
                                .enumerate()
                            {
                                ui.checkbox(&mut form.schedule_days[i], *short);
                            }
                        });
                        ui.horizontal(|ui| {
                            ui.label("From");
                            ui.add(egui::DragValue::new(&mut form.start_hour).range(0..=23));
                            ui.label(":");
                            ui.add(egui::DragValue::new(&mut form.start_minute).range(0..=59));
                            ui.label("to");
                            ui.add(egui::DragValue::new(&mut form.end_hour).range(0..=23));
                            ui.label(":");
                            ui.add(egui::DragValue::new(&mut form.end_minute).range(0..=59));
                        });
                    });
                }
                ui.add_space(8.0);

                // Auto-pause vs notify-only (item 12)
                ui.checkbox(&mut form.auto_pause, "Pause automatically");
                if !form.auto_pause {
                    ui.label(
                        RichText::new(
                            "Notify only — this rule won't pause the device automatically.",
                        )
                        .color(AMBER)
                        .size(12.0),
                    );
                }

                // Summary before saving (item 10: warn if it will pause immediately)
                let (summary, immediate_warn) = form.summary_lines(now_ms);
                if !summary.is_empty() || immediate_warn.is_some() {
                    ui.add_space(8.0);
                    egui::Frame::new()
                        .fill(SURFACE_ALT)
                        .corner_radius(CornerRadius::same(8))
                        .inner_margin(Margin::symmetric(10, 8))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.label(RichText::new("Summary").strong().color(TEXT).size(12.0));
                            for line in summary {
                                ui.label(RichText::new(line).color(MUTED).size(12.0));
                            }
                            if let Some(warn) = immediate_warn {
                                ui.add_space(4.0);
                                ui.label(RichText::new(warn).color(AMBER).strong().size(12.0));
                            }
                        });
                }

                if let Some(err) = &self.form_error {
                    ui.add_space(6.0);
                    ui.label(RichText::new(err).color(CRITICAL).size(12.0));
                }

                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    if outlined_button(ui, "Save rule").clicked() {
                        save_now = true;
                    }
                    if text_button(ui, "Cancel").clicked() {
                        keep_open = false;
                        self.form_error = None;
                    }
                });
            });

            if save_now {
                let bytes = form.build_allocation_bytes();
                let cd = form.build_countdown_ms();
                let sched = form.build_schedule();
                if bytes <= 0.0 && cd.is_none() && sched.is_none() {
                    self.form_error = Some(
                        "Choose at least one limit (data limit, countdown, or schedule).".into(),
                    );
                } else {
                    let live = live_devices
                        .iter()
                        .find(|c| network::key(c) == form.client_key);
                    let rx = live
                        .and_then(|c| uplook_cloud::number(&c["rxStats"]["bytes"]))
                        .unwrap_or(0.0);
                    let tx = live
                        .and_then(|c| uplook_cloud::number(&c["txStats"]["bytes"]))
                        .unwrap_or(0.0);
                    match upsert_device_rule(
                        dir,
                        dish,
                        router_id,
                        &form.client_key,
                        form.client_id,
                        &form.label,
                        form.mac_address.as_deref(),
                        bytes,
                        form.auto_pause,
                        form.build_cycle(),
                        cd,
                        sched,
                        true,
                        rx,
                        tx,
                        now_ms,
                    ) {
                        Ok(_) => {
                            self.banner = Some((false, format!("Saved rule for {}.", form.label)));
                            self.form_error = None;
                            keep_open = false;
                        }
                        Err(err) => {
                            self.form_error = Some(err);
                        }
                    }
                }
            }
            if keep_open {
                self.form = Some(form);
            }
        }

        // Item 3: Delete rule modal offering to release paused devices first.
        if let Some(pending) = self.pending_delete.take() {
            let mut keep = true;
            let mut close = false;
            egui::Modal::new(egui::Id::unique("confirm_delete_rule"))
                .frame(
                    egui::Frame::new()
                        .fill(SURFACE)
                        .stroke(Stroke::new(1.0, OUTLINE.gamma_multiply(0.7)))
                        .corner_radius(CornerRadius::same(18))
                        .inner_margin(Margin::same(20)),
                )
                .show(ui.ctx(), |ui| {
                    ui.set_width(420.0);
                    ui.label(
                        RichText::new(format!("Delete rule for {}?", pending.label))
                            .size(18.0)
                            .strong()
                            .color(TEXT),
                    );
                    ui.add_space(8.0);
                    ui.label(
                        RichText::new("This rule currently has paused:")
                            .color(TEXT)
                            .size(13.0),
                    );
                    for dev in &pending.paused_devices {
                        ui.label(
                            RichText::new(format!("• {}", dev.label))
                                .color(AMBER)
                                .size(13.0),
                        );
                    }
                    if let Some(err) = &pending.error {
                        ui.add_space(8.0);
                        ui.label(RichText::new(err).color(CRITICAL).size(12.5));
                    }
                    ui.add_space(14.0);
                    let releasing = self.release_rx.is_some();
                    ui.horizontal(|ui| {
                        if releasing {
                            ui.spinner();
                            ui.label(RichText::new("Releasing…").color(MUTED).size(12.5));
                        } else {
                            if outlined_button(ui, "Release and delete").clicked()
                                && let Some(feed) = account
                            {
                                let (tx, rx) = channel();
                                self.release_rx = Some(rx);
                                feed.release_rule_devices(
                                    dir.clone(),
                                    pending.paused_devices.clone(),
                                    tx,
                                );
                            }
                            if ui
                                .add(
                                    egui::Button::new(
                                        RichText::new("Keep paused and delete")
                                            .size(12.5)
                                            .color(Color32::from_rgb(20, 20, 22)),
                                    )
                                    .fill(AMBER)
                                    .stroke(Stroke::NONE)
                                    .corner_radius(CornerRadius::same(99)),
                                )
                                .clicked()
                            {
                                let _ = delete_rule(dir, &pending.dish_id, &pending.rule_key);
                                self.banner = Some((
                                    true,
                                    format!(
                                        "Deleted rule for {}. Devices stayed paused.",
                                        pending.label
                                    ),
                                ));
                                close = true;
                            }
                            if text_button(ui, "Cancel").clicked() {
                                close = true;
                            }
                        }
                    });
                });
            if close {
                keep = false;
            }
            if keep {
                self.pending_delete = Some(pending);
            }
        }

        action
    }
}
