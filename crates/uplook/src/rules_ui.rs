//! Network Rules UI: device rules, groups (shared or per-device allowance), editing,
//! empty state, form warnings, schedule summaries, Still paused Unpause (including
//! offline devices), and delete/release confirmation modal (items 1, 3, 5, 7, 9–15).

use crate::account::AccountFeed;
use crate::device_prefs::HOST_THIS_LOWER;
use crate::look::{
    amber, card, critical, good, muted, outline, outlined_button, surface, surface_alt, text,
    text_button,
};
use crate::network;
use eframe::egui::{self, Color32, CornerRadius, Margin, RichText, Stroke};
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, channel};
use uplook_core::data_meter::{
    MeterCycle, MeterRule, format_allowance, format_duration, shared_usage_by_group,
};
use uplook_core::device_group::{DeviceGroup, GroupAllowance};
use uplook_core::schedule::{Schedule, ScheduleMode, ScheduleWindow};
use uplook_recorder::rules::{
    DishRules, PAUSE_STOPPED_MESSAGE, RULES_FILE, ReleaseBatchResult, RulePausedDevice, RulesFile,
    confirm_router_empty_ok, countdown_explanation, decline_router_empty_ok, delete_group,
    delete_rule, format_local_day_time, format_next_apply, format_schedule_summary,
    next_morning_7am_ms, paused_by_rules, read_rules, recheck_router_settings, restart_group,
    restart_rule, retry_rule_pause, set_group_enabled, set_rule_enabled,
    set_unreadable_rules_aside, snooze_group, snooze_rule, unsnooze_group, unsnooze_rule,
    upsert_device_rule, upsert_group_rule, would_pause_immediately,
};
use uplook_recorder::{FileCache, autostart};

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

/// Parse `HH:MM` (e.g. `"22:00"` or `"7:05"`) into minutes since midnight.
fn parse_hhmm(text: &str) -> Option<i64> {
    let trimmed = text.trim();
    let (h, m) = trimmed.split_once(':')?;
    let hour: i64 = h.trim().parse().ok()?;
    let min: i64 = m.trim().parse().ok()?;
    if (0..=23).contains(&hour) && (0..=59).contains(&min) {
        Some(hour * 60 + min)
    } else if hour == 24 && min == 0 {
        Some(1440)
    } else {
        None
    }
}

fn format_hhmm(minute: i64) -> String {
    let h = (minute / 60).clamp(0, 24);
    let m = (minute % 60).clamp(0, 59);
    format!("{h:02}:{m:02}")
}

#[derive(Debug, Clone)]
pub struct RuleForm {
    pub is_group: bool,
    pub editing_group_id: Option<String>,
    pub editing_existing_rule: bool,
    /// A new rule as it was before picking a device loaded that device's own rule.
    before_loading: Option<Box<RuleForm>>,
    /// Kept as it was, so that editing a rule that is off leaves it off.
    enabled: bool,
    pub group_name: String,
    pub group_mode: GroupAllowance,
    pub selected_members: HashSet<String>,
    /// Preserved `(client_id, label, mac_address)` for existing (possibly offline) group members.
    pub saved_member_meta: BTreeMap<String, (Option<u64>, String, Option<String>)>,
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
    // Schedule (clean HH:MM strings — item 15)
    pub schedule_enabled: bool,
    pub schedule_mode: ScheduleMode,
    pub schedule_days: [bool; 7],
    pub start_time: String,
    pub end_time: String,
}

impl RuleForm {
    fn base() -> Self {
        Self {
            is_group: false,
            editing_group_id: None,
            editing_existing_rule: false,
            before_loading: None,
            group_name: String::new(),
            group_mode: GroupAllowance::Pooled,
            selected_members: HashSet::new(),
            saved_member_meta: BTreeMap::new(),
            client_key: String::new(),
            client_id: None,
            label: String::new(),
            mac_address: None,
            auto_pause: true,
            enabled: true,
            data_enabled: false,
            data_gb: "10".into(),
            cycle: CycleChoice::Daily,
            weekly_weekday: 1,
            monthly_day: 1,
            countdown_enabled: false,
            countdown_hours: 2,
            countdown_minutes: 0,
            schedule_enabled: false,
            schedule_mode: ScheduleMode::Block,
            schedule_days: [true; 7],
            start_time: "22:00".into(),
            end_time: "07:00".into(),
        }
    }

    pub fn for_device(client: &Value) -> Self {
        let mut form = Self::base();
        form.client_key = network::key(client);
        form.client_id = client["clientId"].as_u64();
        form.label = crate::devices::name(client).to_owned();
        form.mac_address = client["macAddress"].as_str().map(str::to_owned);
        form
    }

    pub fn for_group() -> Self {
        let mut form = Self::base();
        form.is_group = true;
        form.group_name = "Kids devices".into();
        form.data_enabled = true;
        form
    }

    pub fn from_existing_rule(
        rule: &MeterRule,
        label: &str,
        client_id: Option<u64>,
        mac: Option<String>,
        enabled: bool,
    ) -> Self {
        let mut form = Self::base();
        form.editing_existing_rule = true;
        form.enabled = enabled;
        form.client_key = rule.client_key.clone();
        form.client_id = client_id;
        form.label = label.to_owned();
        form.mac_address = mac;
        form.auto_pause = rule.auto_pause;
        if rule.allocation_bytes > 0.0 {
            form.data_enabled = true;
            form.data_gb = format!("{:.1}", rule.allocation_bytes / 1e9)
                .trim_end_matches(".0")
                .to_owned();
        }
        match rule.cycle {
            MeterCycle::Daily => form.cycle = CycleChoice::Daily,
            MeterCycle::Weekly { weekday } => {
                form.cycle = CycleChoice::Weekly;
                form.weekly_weekday = (weekday.round().clamp(0.0, 6.0)) as u8;
            }
            MeterCycle::Monthly { day } | MeterCycle::Billing { day } => {
                form.cycle = CycleChoice::Monthly;
                form.monthly_day = (day.round().clamp(1.0, 31.0)) as u8;
            }
            MeterCycle::Once | MeterCycle::Custom { .. } => form.cycle = CycleChoice::Once,
        }
        if let Some(cd) = rule.countdown_ms {
            form.countdown_enabled = true;
            let mins = (cd / 60_000.0).round().max(0.0) as u32;
            form.countdown_hours = mins / 60;
            form.countdown_minutes = mins % 60;
        }
        if let Some(sched) = &rule.schedule
            && let Some(w) = sched.windows.first()
        {
            form.schedule_enabled = true;
            form.schedule_mode = sched.mode;
            form.schedule_days = [false; 7];
            for &d in &w.weekdays {
                if (d as usize) < 7 {
                    form.schedule_days[d as usize] = true;
                }
            }
            form.start_time = format_hhmm(w.start_minute);
            form.end_time = format_hhmm(w.end_minute);
        }
        form
    }

    pub fn from_existing_group(group: &DeviceGroup, dish_rules: &DishRules) -> Self {
        let mut form = Self::base();
        form.is_group = true;
        form.editing_group_id = Some(group.group_id.clone());
        form.group_name = group.name.clone();
        form.group_mode = group.mode;
        form.selected_members = group.member_keys.iter().cloned().collect();
        for mk in &group.member_keys {
            let rk = uplook_core::data_meter::rule_key(mk, Some(&group.group_id));
            let meta = dish_rules.meta.get(&rk).or_else(|| {
                dish_rules
                    .meta
                    .get(&uplook_core::data_meter::rule_key(mk, None))
            });
            let own = dish_rules.ownership.get(mk);
            let label = meta
                .map(|m| m.label.as_str())
                .filter(|s| !s.is_empty())
                .or_else(|| own.map(|o| o.label.as_str()).filter(|s| !s.is_empty()))
                .unwrap_or(mk.as_str())
                .to_owned();
            let client_id = meta
                .and_then(|m| m.client_id)
                .or_else(|| own.and_then(|o| o.client_id));
            let mac = meta
                .and_then(|m| m.mac_address.clone())
                .or_else(|| own.and_then(|o| o.mac_address.clone()));
            form.saved_member_meta
                .insert(mk.clone(), (client_id, label, mac));
        }
        form.auto_pause = group.auto_pause;
        if group.allocation_bytes > 0.0 {
            form.data_enabled = true;
            form.data_gb = format!("{:.1}", group.allocation_bytes / 1e9)
                .trim_end_matches(".0")
                .to_owned();
        }
        match group.cycle {
            MeterCycle::Daily => form.cycle = CycleChoice::Daily,
            MeterCycle::Weekly { weekday } => {
                form.cycle = CycleChoice::Weekly;
                form.weekly_weekday = (weekday.round().clamp(0.0, 6.0)) as u8;
            }
            MeterCycle::Monthly { day } | MeterCycle::Billing { day } => {
                form.cycle = CycleChoice::Monthly;
                form.monthly_day = (day.round().clamp(1.0, 31.0)) as u8;
            }
            MeterCycle::Once | MeterCycle::Custom { .. } => form.cycle = CycleChoice::Once,
        }
        if let Some(cd) = group.countdown_ms {
            form.countdown_enabled = true;
            let mins = (cd / 60_000.0).round().max(0.0) as u32;
            form.countdown_hours = mins / 60;
            form.countdown_minutes = mins % 60;
        }
        if let Some(sched) = &group.schedule
            && let Some(w) = sched.windows.first()
        {
            form.schedule_enabled = true;
            form.schedule_mode = sched.mode;
            form.schedule_days = [false; 7];
            for &d in &w.weekdays {
                if (d as usize) < 7 {
                    form.schedule_days[d as usize] = true;
                }
            }
            form.start_time = format_hhmm(w.start_minute);
            form.end_time = format_hhmm(w.end_minute);
        }
        form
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
        let start_minute = parse_hhmm(&self.start_time)?;
        let end_minute = parse_hhmm(&self.end_time)?;
        Some(Schedule {
            mode: self.schedule_mode,
            windows: vec![ScheduleWindow {
                weekdays,
                start_minute,
                end_minute,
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
                CycleChoice::Weekly => format!(
                    "per week (resets on {})",
                    WEEKDAYS[self.weekly_weekday.min(6) as usize]
                ),
                CycleChoice::Monthly => format!(
                    "per month (resets on day {})",
                    self.monthly_day.clamp(1, 31)
                ),
                CycleChoice::Once => "total (does not reset)".to_owned(),
            };
            if bytes > 0.0 {
                if self.is_group {
                    let mode_str = match self.group_mode {
                        GroupAllowance::Pooled => "shared across the group",
                        GroupAllowance::PerMember => "per device in the group",
                    };
                    lines.push(format!(
                        "Data limit: {} {cycle_desc} ({mode_str}).",
                        format_allowance(bytes)
                    ));
                } else {
                    lines.push(format!(
                        "Data limit: {} {cycle_desc}.",
                        format_allowance(bytes)
                    ));
                }
            }
        }
        if let Some(cd) = self.build_countdown_ms() {
            lines.push(countdown_explanation(cd));
        }
        let sched = self.build_schedule();
        if let Some(s) = &sched {
            lines.push(format_schedule_summary(s, now_ms));
        }
        if !self.auto_pause {
            lines.push("Notify only — this rule won't pause the device automatically.".into());
        }
        let target_label = if self.is_group {
            format!("devices in {}", self.group_name)
        } else {
            self.label.clone()
        };
        if !self.enabled {
            lines.push("This rule is off, and stays off when you save.".into());
        }
        let immediate = would_pause_immediately(
            self.auto_pause && self.enabled,
            sched.as_ref(),
            self.build_countdown_ms(),
            now_ms,
        )
        .then(|| format!("This rule will pause {target_label} immediately."));
        (lines, immediate)
    }
}

struct PendingDelete {
    dish_id: String,
    rule_key: Option<String>,
    group_id: Option<String>,
    label: String,
    paused_devices: Vec<RulePausedDevice>,
    error: Option<String>,
}

pub enum RulesAction {
    None,
    /// User tapped Pick This Mac on a host-unknown warning.
    PickHost,
}

#[derive(Default)]
pub struct RulesPanel {
    active_dish: Option<String>,
    pub form: Option<RuleForm>,
    pub form_error: Option<String>,
    pub banner: Option<(bool, String)>,
    kept: FileCache<Result<Arc<RulesFile>, String>>,
    pending_delete: Option<PendingDelete>,
    release_rx: Option<Receiver<ReleaseBatchResult>>,
    manual_unpause_pending: Vec<(String, Receiver<ReleaseBatchResult>)>,
}

impl RulesPanel {
    pub fn open_new_rule(&mut self, live_devices: &[Value], host_keys: &HashSet<String>) {
        // Item 13: never select This Mac by default.
        if let Some(first) = live_devices
            .iter()
            .find(|c| !host_keys.contains(&network::key(c)))
        {
            self.form = Some(RuleForm::for_device(first));
            self.form_error = None;
        } else if live_devices.is_empty() {
            self.banner = Some((
                true,
                "No devices are connected yet. Connect a device to create a rule.".into(),
            ));
        } else {
            self.banner = Some((
                true,
                format!(
                    "Only {HOST_THIS_LOWER} is connected right now, and it's protected from rules."
                ),
            ));
        }
    }

    pub fn open_new_group(&mut self) {
        self.form = Some(RuleForm::for_group());
        self.form_error = None;
    }

    pub fn poll_release(&mut self, folder: Option<&PathBuf>) {
        if let Some(rx) = &self.release_rx
            && let Ok(result) = rx.try_recv()
        {
            self.release_rx = None;
            if result.still_paused.is_empty() {
                if let (Some(pending), Some(dir)) = (self.pending_delete.take(), folder) {
                    if let Some(gid) = &pending.group_id {
                        let _ = delete_group(dir, &pending.dish_id, gid, false);
                    } else if let Some(rk) = &pending.rule_key {
                        let _ = delete_rule(dir, &pending.dish_id, rk, false);
                    }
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
        // Item 5: always show the result of Unpause from "Still paused" (works offline too!).
        let mut still_pending = Vec::new();
        let mut done = Vec::new();
        for (lbl, rx) in self.manual_unpause_pending.drain(..) {
            match rx.try_recv() {
                Ok(result) => done.push((lbl, result)),
                Err(std::sync::mpsc::TryRecvError::Empty) => still_pending.push((lbl, rx)),
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    done.push((
                        lbl.clone(),
                        ReleaseBatchResult {
                            released: Vec::new(),
                            still_paused: vec![(lbl, "Unpause stopped unexpectedly.".into())],
                        },
                    ));
                }
            }
        }
        self.manual_unpause_pending = still_pending;
        if !done.is_empty() {
            let mut released = Vec::new();
            let mut failures = Vec::new();
            for (lbl, result) in done {
                if result.still_paused.is_empty() {
                    released.push(lbl);
                } else {
                    for (n, why) in result.still_paused {
                        failures.push(format!("{n}: {why}"));
                    }
                }
            }
            if !failures.is_empty() {
                self.banner = Some((true, format!("Still paused — {}", failures.join(", "))));
            } else if !released.is_empty() {
                self.banner = Some((
                    false,
                    format!(
                        "Unpaused {} (confirmed by your router).",
                        released.join(", ")
                    ),
                ));
            }
        }
    }

    /// Nothing is changed until the user says so: the file may still be saved.
    fn unreadable(&mut self, ui: &mut egui::Ui, dir: &Path, why: &str) {
        card(ui, "Rules", |ui| {
            ui.label(RichText::new(why).color(critical()).size(12.5));
            ui.add_space(4.0);
            ui.label(
                RichText::new(
                    "A device a rule paused stays paused until you unpause it under Devices. Starting over keeps the damaged file next to the new one.",
                )
                .color(muted())
                .size(12.0),
            );
            ui.add_space(8.0);
            if outlined_button(ui, "Start over with no rules").clicked() {
                self.banner = match set_unreadable_rules_aside(dir) {
                    Ok(()) => Some((false, "You can add your rules again.".into())),
                    Err(err) => Some((true, err)),
                };
                self.kept = FileCache::default();
            }
        });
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
        host_keys: &HashSet<String>,
        dish_reachable: bool,
        switching_dish: bool,
        demo_mode: bool,
    ) -> RulesAction {
        let mut action = RulesAction::None;
        if switching_dish || dish_id != self.active_dish.as_deref() {
            if dish_id != self.active_dish.as_deref() {
                self.active_dish = dish_id.map(str::to_owned);
                self.banner = None;
            }
            self.form = None;
            self.form_error = None;
            if self.release_rx.is_none() {
                self.pending_delete = None;
            }
        }
        self.poll_release(folder);
        let now_ms = crate::feed::now_ms();
        if switching_dish {
            card(ui, "Rules", |ui| {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(
                        RichText::new(
                            "Switching dishes… Rules will unlock once the selected dish loads.",
                        )
                        .color(muted())
                        .size(13.0),
                    );
                });
            });
            return action;
        }

        let (Some(dir), Some(dish)) = (folder, dish_id) else {
            card(ui, "Rules", |ui| {
                ui.label(
                    RichText::new("Sign in to Starlink to create network rules.")
                        .color(muted())
                        .size(13.0),
                );
            });
            return action;
        };

        if demo_mode {
            egui::Frame::new()
                .fill(amber().gamma_multiply(0.12))
                .corner_radius(CornerRadius::same(10))
                .inner_margin(Margin::symmetric(12, 8))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(
                        RichText::new(
                            "Demo mode — showing sample rules. Changes here do not affect any real Starlink equipment.",
                        )
                        .color(amber())
                        .size(12.5),
                    );
                });
            ui.add_space(8.0);
        } else if autostart::is_off(dir) {
            egui::Frame::new()
                .fill(amber().gamma_multiply(0.14))
                .stroke(Stroke::new(1.0, amber().gamma_multiply(0.5)))
                .corner_radius(CornerRadius::same(10))
                .inner_margin(Margin::symmetric(12, 8))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal_wrapped(|ui| {
                        ui.label(
                            RichText::new("Background recording is off, so no rules will run.")
                                .color(amber())
                                .strong()
                                .size(12.5),
                        );
                        if outlined_button(ui, "Turn on").clicked() {
                            match autostart::turn_on(dir) {
                                Ok(()) => {
                                    self.banner =
                                        Some((false, "Background recording turned on.".into()));
                                }
                                Err(err) => {
                                    self.banner = Some((true, err));
                                }
                            }
                        }
                    });
                });
            ui.add_space(8.0);
        }

        let kept = self
            .kept
            .get(&dir.join(RULES_FILE), || read_rules(dir).map(Arc::new));
        let kept = match kept {
            Ok(kept) => kept,
            Err(why) => {
                self.unreadable(ui, dir, &why);
                return action;
            }
        };
        let dish_rules: DishRules = kept.dishes.get(dish).cloned().unwrap_or_default();

        // Status / warning banner (every warning has a button for what to do next — item 14).
        if let Some((is_warn, msg)) = self.banner.clone() {
            let color = if is_warn { amber() } else { good() };
            egui::Frame::new()
                .fill(color.gamma_multiply(0.12))
                .corner_radius(CornerRadius::same(10))
                .inner_margin(Margin::symmetric(12, 8))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new(&msg).color(color).size(12.5));
                        if text_button(ui, "Dismiss").clicked() {
                            self.banner = None;
                        }
                    });
                });
            ui.add_space(8.0);
        }

        // Item 1 & 5: Keep "Still paused" with an Unpause button on screen until released,
        // and use saved client_id/mac so Unpause works even when the device is disconnected!
        for own in dish_rules.ownership.values() {
            if own.still_paused && !own.by_hand {
                let name = if own.label.is_empty() {
                    own.client_key.as_str()
                } else {
                    own.label.as_str()
                };
                egui::Frame::new()
                    .fill(critical().gamma_multiply(0.12))
                    .stroke(Stroke::new(1.0, critical().gamma_multiply(0.45)))
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(Margin::symmetric(12, 8))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal_wrapped(|ui| {
                            ui.label(
                                RichText::new(format!(
                                    "Still paused: {name}. Uplook will keep trying to release it."
                                ))
                                .color(critical())
                                .size(12.5),
                            );
                            if self
                                .manual_unpause_pending
                                .iter()
                                .any(|(lbl, _)| lbl == name)
                            {
                                ui.spinner();
                            } else if outlined_button(ui, "Unpause").clicked() {
                                if let Some(feed) = account {
                                    let target = RulePausedDevice {
                                        dish_id: dish.to_owned(),
                                        router_id: router_id
                                            .map(str::to_owned)
                                            .or_else(|| dish_rules.router_id.clone()),
                                        client_key: own.client_key.clone(),
                                        client_id: own.client_id,
                                        label: name.to_owned(),
                                        mac_address: own.mac_address.clone(),
                                    };
                                    let (tx, rx) = channel();
                                    self.manual_unpause_pending.push((name.to_owned(), rx));
                                    feed.release_rule_devices(dir.clone(), vec![target], tx);
                                } else {
                                    self.banner = Some((
                                        true,
                                        format!(
                                            "Can't unpause {name} — sign in to Starlink first."
                                        ),
                                    ));
                                }
                            }
                        });
                    });
                ui.add_space(8.0);
            }
        }

        // Part 1: If a rule was blocked because the router returned no saved device settings
        // and nothing is expected, show the question right here on the Rules page.
        if dish_rules.needs_empty_confirm {
            let target_router = dish_rules.empty_confirm_router_id.as_deref().or(router_id);
            egui::Frame::new()
                .fill(amber().gamma_multiply(0.12))
                .stroke(Stroke::new(1.0, amber().gamma_multiply(0.5)))
                .corner_radius(CornerRadius::same(12))
                .inner_margin(Margin::symmetric(14, 12))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(
                        RichText::new("No saved device settings")
                            .color(amber())
                            .strong()
                            .size(13.5),
                    );
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new(
                            "Has any device on this router been renamed, paused or given a schedule?",
                        )
                        .color(text())
                        .size(12.5),
                    );
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new(
                            "Your router returned an empty saved-settings list, so rules are waiting for your answer. If you say no, Uplook remembers that for this router until it starts returning saved settings.",
                        )
                        .color(muted())
                        .size(12.0),
                    );
                    ui.add_space(8.0);
                    ui.horizontal_wrapped(|ui| {
                        if let Some(rid) = target_router
                            && ui
                                .add(
                                    egui::Button::new(
                                        RichText::new("No, let rules run")
                                            .size(12.0)
                                            .strong()
                                            .color(crate::look::on_amber()),
                                    )
                                    .fill(amber())
                                    .stroke(Stroke::NONE)
                                    .corner_radius(CornerRadius::same(99)),
                                )
                                .on_hover_cursor(egui::CursorIcon::PointingHand)
                                .clicked()
                        {
                            match confirm_router_empty_ok(dir, dish, rid) {
                                Ok(()) => {
                                    self.banner = Some((
                                        false,
                                        "Saved for this router. Waiting rules will try again shortly."
                                            .into(),
                                    ));
                                }
                                Err(err) => {
                                    self.banner = Some((true, err));
                                }
                            }
                        }
                        if outlined_button(ui, "Yes, keep waiting").clicked() {
                            let _ = decline_router_empty_ok(dir, dish);
                        }
                    });
                });
            ui.add_space(8.0);
        }

        if dish_rules.empty_declined_ms.is_some() {
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    RichText::new(
                        "Rules are waiting for your router to return its saved device settings. Uplook looks again once a day.",
                    )
                    .color(muted())
                    .size(12.0),
                );
                if outlined_button(ui, "Check again").clicked()
                    && let Err(err) = recheck_router_settings(dir, dish)
                {
                    self.banner = Some((true, err));
                }
            });
            ui.add_space(8.0);
        }

        // Item 15: Empty state — one short sentence and "New rule".
        if dish_rules.rules.is_empty() && dish_rules.groups.is_empty() && self.form.is_none() {
            card(ui, "Rules", |ui| {
                ui.label(
                    RichText::new("Limit a device's data, time, or schedule.")
                        .color(muted())
                        .size(13.0),
                );
                ui.add_space(10.0);
                ui.horizontal_wrapped(|ui| {
                    if outlined_button(ui, "New rule").clicked() {
                        self.open_new_rule(live_devices, host_keys);
                    }
                    if text_button(ui, "New group").clicked() {
                        self.open_new_group();
                    }
                });
            });
            return action;
        }

        // Header row with "New rule", "New group", and private-address escape note (item 13).
        if self.form.is_none() {
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    RichText::new(
                        "A device can escape a rule by rejoining with a new private address.",
                    )
                    .color(muted())
                    .size(12.0),
                );
                if outlined_button(ui, "New rule").clicked() {
                    self.open_new_rule(live_devices, host_keys);
                }
                if outlined_button(ui, "New group").clicked() {
                    self.open_new_group();
                }
            });
            ui.add_space(8.0);
        }

        let shared_usage = shared_usage_by_group(&dish_rules.rules);
        let status_for = |rule: &MeterRule, enabled: bool, is_online: bool| -> (Color32, String) {
            let own = dish_rules.ownership.get(&rule.client_key);
            let overridden = dish_rules
                .pauses
                .get(&rule.client_key)
                .is_some_and(|p| p.overridden == Some(true));
            if !enabled {
                (muted(), "Off".to_owned())
            } else if own.is_some_and(|o| o.pause_stopped()) {
                (critical(), PAUSE_STOPPED_MESSAGE.to_owned())
            } else if own.is_some_and(|o| o.still_paused) {
                (critical(), "Still paused".to_owned())
            } else if own.is_some_and(|o| o.rule_paused) {
                (amber(), "Paused by rule".to_owned())
            } else if own.is_some_and(|o| o.by_hand) {
                (amber(), "Paused by hand".to_owned())
            } else if overridden {
                (
                    amber(),
                    format!("Unpaused by you — {}", format_next_apply(rule, now_ms)),
                )
            } else if !is_online {
                (muted(), "Will apply when it reconnects".to_owned())
            } else if !rule.auto_pause {
                (good(), "Notify only".to_owned())
            } else {
                (good(), "Active".to_owned())
            }
        };

        // Group cards (items 3, 4, 11).
        if !dish_rules.groups.is_empty() && self.form.is_none() {
            for group in &dish_rules.groups {
                let group_rules: Vec<&MeterRule> = dish_rules
                    .rules
                    .iter()
                    .filter(|r| r.group_id.as_deref() == Some(group.group_id.as_str()))
                    .collect();
                let group_enabled = group_rules.is_empty()
                    || group_rules
                        .iter()
                        .any(|r| dish_rules.meta.get(&r.key()).is_none_or(|m| m.enabled));
                let paused_count = group
                    .member_keys
                    .iter()
                    .filter(|mk| {
                        dish_rules
                            .ownership
                            .get(*mk)
                            .is_some_and(|o| o.rule_paused || o.still_paused)
                    })
                    .count();
                let group_snooze_until = group_rules
                    .iter()
                    .filter_map(|r| {
                        dish_rules
                            .meta
                            .get(&r.key())
                            .and_then(|m| m.snoozed_until_ms)
                            .filter(|u| *u > now_ms)
                    })
                    .max_by(f64::total_cmp);
                card(ui, &format!("Group: {}", group.name), |ui| {
                    ui.horizontal_wrapped(|ui| {
                        let mode_lbl = match group.mode {
                            GroupAllowance::Pooled => "Shared allowance",
                            GroupAllowance::PerMember => "Per device",
                        };
                        let (hdr_color, hdr_text) = if !group_enabled {
                            (muted(), format!("Off · {mode_lbl}"))
                        } else if let Some(until) = group_snooze_until {
                            (
                                amber(),
                                format!(
                                    "Snoozed until {} · {mode_lbl}",
                                    format_local_day_time(until as i64, now_ms)
                                ),
                            )
                        } else if paused_count > 0 {
                            (
                                amber(),
                                format!(
                                    "{paused_count} of {} paused · {mode_lbl}",
                                    group.member_keys.len()
                                ),
                            )
                        } else {
                            (
                                good(),
                                format!("{} device(s) · {mode_lbl}", group.member_keys.len()),
                            )
                        };
                        ui.label(RichText::new(hdr_text).color(hdr_color).size(12.5).strong());
                        if text_button(ui, "Edit").clicked() {
                            self.form = Some(RuleForm::from_existing_group(group, &dish_rules));
                            self.form_error = None;
                        }
                        if group_enabled {
                            if group_snooze_until.is_some() {
                                if text_button(ui, "Resume now").clicked() {
                                    let _ = unsnooze_group(dir, dish, &group.group_id);
                                    self.banner =
                                        Some((false, format!("Resumed group {}.", group.name)));
                                }
                            } else {
                                let mut snooze_until = None;
                                if text_button(ui, "Allow 1h").clicked() {
                                    snooze_until = Some(now_ms + 3_600_000.0);
                                }
                                if text_button(ui, "Until 7 AM").clicked() {
                                    snooze_until = Some(next_morning_7am_ms(now_ms));
                                }
                                if let Some(until) = snooze_until
                                    && let Ok(to_release) =
                                        snooze_group(dir, dish, &group.group_id, until)
                                {
                                    if !to_release.is_empty()
                                        && let Some(feed) = account
                                    {
                                        let (tx, rx) = channel();
                                        self.manual_unpause_pending
                                            .push((format!("group {}", group.name), rx));
                                        feed.release_rule_devices(dir.clone(), to_release, tx);
                                    }
                                    self.banner = Some((
                                        false,
                                        format!(
                                            "Snoozed group {} until {}.",
                                            group.name,
                                            format_local_day_time(until as i64, now_ms)
                                        ),
                                    ));
                                }
                            }
                        }
                        // Item 4: Restart button for group countdowns.
                        if group.countdown_ms.is_some()
                            && group_enabled
                            && text_button(ui, "Restart").clicked()
                        {
                            let _ = restart_group(dir, dish, &group.group_id, now_ms);
                        }
                        // Item 4: Turn off / Turn on for the whole group.
                        let toggle_lbl = if group_enabled { "Turn off" } else { "Turn on" };
                        if text_button(ui, toggle_lbl).clicked() {
                            let _ = set_group_enabled(dir, dish, &group.group_id, !group_enabled);
                        }
                        if text_button(ui, "Delete").clicked() {
                            let paused_list: Vec<RulePausedDevice> = group
                                .member_keys
                                .iter()
                                .flat_map(|mk| {
                                    let rk = uplook_core::data_meter::rule_key(
                                        mk,
                                        Some(&group.group_id),
                                    );
                                    paused_by_rules(dir, Some(dish), Some(&rk))
                                })
                                .collect();
                            if paused_list.is_empty() {
                                let _ = delete_group(dir, dish, &group.group_id, false);
                                self.banner =
                                    Some((false, format!("Deleted group {}.", group.name)));
                            } else {
                                self.pending_delete = Some(PendingDelete {
                                    dish_id: dish.to_owned(),
                                    rule_key: None,
                                    group_id: Some(group.group_id.clone()),
                                    label: group.name.clone(),
                                    paused_devices: paused_list,
                                    error: None,
                                });
                            }
                        }
                    });
                    if group.allocation_bytes > 0.0 {
                        let usage_line = match group.mode {
                            GroupAllowance::Pooled => {
                                let used =
                                    shared_usage.get(&group.group_id).copied().unwrap_or(0.0);
                                format!(
                                    "Data limit: {} / {} (shared)",
                                    format_allowance(used),
                                    format_allowance(group.allocation_bytes)
                                )
                            }
                            GroupAllowance::PerMember => {
                                format!(
                                    "Data limit: {} per device",
                                    format_allowance(group.allocation_bytes)
                                )
                            }
                        };
                        ui.label(RichText::new(usage_line).color(muted()).size(12.5));
                    }
                    if let Some(cd) = group.countdown_ms {
                        let cd_text = if group_enabled {
                            let left = group_rules
                                .first()
                                .and_then(|r| r.countdown_left_ms(now_ms))
                                .unwrap_or(cd);
                            format!(
                                "{} ({} left)",
                                countdown_explanation(cd),
                                format_duration(left)
                            )
                        } else {
                            countdown_explanation(cd)
                        };
                        ui.label(RichText::new(cd_text).color(muted()).size(12.5));
                    }
                    if let Some(sched) = &group.schedule {
                        ui.label(
                            RichText::new(format_schedule_summary(sched, now_ms))
                                .color(muted())
                                .size(12.5),
                        );
                    }
                    // Item 3: list each member with its state (and per-device usage if PerMember).
                    if !group.member_keys.is_empty() {
                        ui.add_space(4.0);
                        for mk in &group.member_keys {
                            let rk = uplook_core::data_meter::rule_key(mk, Some(&group.group_id));
                            let meta = dish_rules.meta.get(&rk);
                            let member_rule = group_rules.iter().find(|r| r.client_key == *mk);
                            let member_label = meta
                                .map(|m| m.label.as_str())
                                .filter(|s| !s.is_empty())
                                .or_else(|| {
                                    dish_rules
                                        .ownership
                                        .get(mk)
                                        .map(|o| o.label.as_str())
                                        .filter(|s| !s.is_empty())
                                })
                                .unwrap_or(mk.as_str());
                            let is_online = live_devices.iter().any(|c| network::key(c) == *mk);
                            let (m_color, m_status) = match member_rule {
                                Some(r) => {
                                    let m_enabled = meta.is_none_or(|m| m.enabled);
                                    status_for(r, m_enabled, is_online)
                                }
                                None => (
                                    muted(),
                                    if group_enabled {
                                        if is_online {
                                            "Active".to_owned()
                                        } else {
                                            "Will apply when it reconnects".to_owned()
                                        }
                                    } else {
                                        "Off".to_owned()
                                    },
                                ),
                            };
                            let usage_suffix = if group.mode == GroupAllowance::PerMember
                                && group.allocation_bytes > 0.0
                                && let Some(r) = member_rule
                            {
                                format!(
                                    " · {} / {}",
                                    format_allowance(r.usage_bytes()),
                                    format_allowance(group.allocation_bytes)
                                )
                            } else {
                                String::new()
                            };
                            let offline_tag = if !is_online { " (offline)" } else { "" };
                            ui.horizontal_wrapped(|ui| {
                                ui.label(
                                    RichText::new(format!("• {member_label}{offline_tag}:"))
                                        .color(text())
                                        .size(12.0),
                                );
                                ui.label(
                                    RichText::new(format!("{m_status}{usage_suffix}"))
                                        .color(m_color)
                                        .size(12.0),
                                );
                            });
                        }
                    }
                });
                ui.add_space(8.0);
            }
        }

        // Individual device rules (exclude group-projected member rules, shown under Groups above).
        let device_rules: Vec<&MeterRule> = dish_rules
            .rules
            .iter()
            .filter(|r| r.group_id.is_none())
            .collect();
        if !device_rules.is_empty() && self.form.is_none() {
            for rule in device_rules {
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

                let snooze_until = meta
                    .and_then(|m| m.snoozed_until_ms)
                    .filter(|u| *u > now_ms);
                card(ui, label, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        let (status_color, status_label) =
                            if let (true, Some(until)) = (enabled, snooze_until) {
                                (
                                    amber(),
                                    format!(
                                        "Snoozed until {}",
                                        format_local_day_time(until as i64, now_ms)
                                    ),
                                )
                            } else {
                                status_for(rule, enabled, is_online)
                            };
                        ui.label(
                            RichText::new(status_label)
                                .color(status_color)
                                .size(12.5)
                                .strong(),
                        );

                        // Item 12: Edit button on every rule card!
                        if text_button(ui, "Edit").clicked() {
                            self.form = Some(RuleForm::from_existing_rule(
                                rule,
                                label,
                                meta.and_then(|m| m.client_id),
                                meta.and_then(|m| m.mac_address.clone()),
                                enabled,
                            ));
                            self.form_error = None;
                        }
                        if enabled {
                            if snooze_until.is_some() {
                                if text_button(ui, "Resume now").clicked() {
                                    let _ = unsnooze_rule(dir, dish, &rk);
                                    self.banner =
                                        Some((false, format!("Resumed rule for {label}.")));
                                }
                            } else {
                                let mut picked_until = None;
                                if text_button(ui, "Allow 1h").clicked() {
                                    picked_until = Some(now_ms + 3_600_000.0);
                                }
                                if text_button(ui, "Until 7 AM").clicked() {
                                    picked_until = Some(next_morning_7am_ms(now_ms));
                                }
                                if let Some(until) = picked_until
                                    && let Ok(to_release) = snooze_rule(dir, dish, &rk, until)
                                {
                                    if !to_release.is_empty()
                                        && let Some(feed) = account
                                    {
                                        let (tx, rx) = channel();
                                        self.manual_unpause_pending.push((label.to_owned(), rx));
                                        feed.release_rule_devices(dir.clone(), to_release, tx);
                                    }
                                    self.banner = Some((
                                        false,
                                        format!(
                                            "Snoozed rule for {label} until {}.",
                                            format_local_day_time(until as i64, now_ms)
                                        ),
                                    ));
                                }
                            }
                        }
                        if rule.countdown_ms.is_some()
                            && enabled
                            && text_button(ui, "Restart").clicked()
                        {
                            let _ = restart_rule(dir, dish, &rk, now_ms);
                        }
                        let toggle_lbl = if enabled { "Turn off" } else { "Turn on" };
                        if text_button(ui, toggle_lbl).clicked() {
                            let _ = set_rule_enabled(dir, dish, &rk, !enabled);
                        }
                        if text_button(ui, "Delete").clicked() {
                            let paused_list = paused_by_rules(dir, Some(dish), Some(&rk));
                            if paused_list.is_empty() {
                                let _ = delete_rule(dir, dish, &rk, false);
                                self.banner = Some((false, format!("Deleted rule for {label}.")));
                            } else {
                                self.pending_delete = Some(PendingDelete {
                                    dish_id: dish.to_owned(),
                                    rule_key: Some(rk.clone()),
                                    group_id: None,
                                    label: label.to_owned(),
                                    paused_devices: paused_list,
                                    error: None,
                                });
                            }
                        }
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
                            .color(muted())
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
                        ui.label(RichText::new(text).color(muted()).size(12.5));
                    }
                    // Item 15: show days, times, and next change!
                    if let Some(sched) = &rule.schedule {
                        ui.label(
                            RichText::new(format_schedule_summary(sched, now_ms))
                                .color(muted())
                                .size(12.5),
                        );
                    }
                    if !rule.auto_pause {
                        ui.label(
                            RichText::new(
                                "Notify only — this rule won't pause the device automatically.",
                            )
                            .color(muted())
                            .size(12.0),
                        );
                    }
                    if !dish_reachable {
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new(
                                "Dish isn't reachable right now — doesn't count as a failed try.",
                            )
                            .color(amber())
                            .size(12.0),
                        );
                    }
                    // Item 14: Exact warning text + actionable button.
                    if let Some(o) = own
                        && o.pause_stopped()
                    {
                        ui.add_space(4.0);
                        ui.horizontal_wrapped(|ui| {
                            ui.label(
                                RichText::new(PAUSE_STOPPED_MESSAGE)
                                    .color(critical())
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

        // New / Edit rule or group form
        if let Some(mut form) = self.form.take() {
            let mut keep_open = true;
            let mut save_now = false;
            let title = if form.is_group {
                if form.editing_group_id.is_some() {
                    "Edit group"
                } else {
                    "New group"
                }
            } else if form.editing_existing_rule {
                "Edit rule"
            } else {
                "New rule"
            };
            card(ui, title, |ui| {
                if !form.editing_existing_rule && form.editing_group_id.is_none() {
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        ui.label(RichText::new("Quick presets:").color(muted()).size(12.0));
                        if text_button(ui, "Bedtime (22:00–07:00)").clicked() {
                            form.auto_pause = true;
                            form.data_enabled = false;
                            form.countdown_enabled = false;
                            form.schedule_enabled = true;
                            form.schedule_mode = ScheduleMode::Block;
                            form.schedule_days = [true; 7];
                            form.start_time = "22:00".into();
                            form.end_time = "07:00".into();
                        }
                        if text_button(ui, "School nights (21:30–06:30)").clicked() {
                            form.auto_pause = true;
                            form.data_enabled = false;
                            form.countdown_enabled = false;
                            form.schedule_enabled = true;
                            form.schedule_mode = ScheduleMode::Block;
                            form.schedule_days = [true, true, true, true, true, false, false];
                            form.start_time = "21:30".into();
                            form.end_time = "06:30".into();
                        }
                        if text_button(ui, "2-hour timer").clicked() {
                            form.auto_pause = true;
                            form.data_enabled = false;
                            form.schedule_enabled = false;
                            form.countdown_enabled = true;
                            form.countdown_hours = 2;
                            form.countdown_minutes = 0;
                        }
                        if text_button(ui, "Daily 5 GB").clicked() {
                            form.auto_pause = true;
                            form.countdown_enabled = false;
                            form.schedule_enabled = false;
                            form.data_enabled = true;
                            form.data_gb = "5".into();
                            form.cycle = CycleChoice::Daily;
                        }
                        if text_button(ui, "Weekend 20 GB").clicked() {
                            form.auto_pause = true;
                            form.countdown_enabled = false;
                            form.schedule_enabled = false;
                            form.data_enabled = true;
                            form.data_gb = "20".into();
                            form.cycle = CycleChoice::Weekly;
                            form.weekly_weekday = 6;
                        }
                    });
                    ui.add_space(6.0);
                }
                if form.is_group {
                    ui.horizontal_wrapped(|ui| {
                        ui.label("Group name");
                        ui.add(
                            egui::TextEdit::singleline(&mut form.group_name).desired_width(180.0),
                        );
                    });
                    ui.add_space(4.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.radio_value(
                            &mut form.group_mode,
                            GroupAllowance::Pooled,
                            "Shared allowance",
                        );
                        ui.radio_value(
                            &mut form.group_mode,
                            GroupAllowance::PerMember,
                            "Per device",
                        );
                    });
                    ui.add_space(4.0);
                    ui.label(RichText::new("Devices in group").color(text()).size(12.5));
                    let mut live_keys = HashSet::new();
                    for c in live_devices {
                        let ck = network::key(c);
                        let nm = crate::devices::name(c);
                        live_keys.insert(ck.clone());
                        if host_keys.contains(&ck) {
                            // Item 13: show This Mac as protected and not selectable.
                            ui.label(
                                RichText::new(format!("{nm} (protected — {HOST_THIS_LOWER})"))
                                    .color(muted())
                                    .size(12.0),
                            );
                        } else {
                            let mut checked = form.selected_members.contains(&ck);
                            if ui.checkbox(&mut checked, nm).changed() {
                                if checked {
                                    form.selected_members.insert(ck.clone());
                                    form.saved_member_meta.insert(
                                        ck,
                                        (
                                            c["clientId"].as_u64(),
                                            nm.to_owned(),
                                            c["macAddress"].as_str().map(str::to_owned),
                                        ),
                                    );
                                } else {
                                    form.selected_members.remove(&ck);
                                }
                            }
                        }
                    }
                    // Item 5: keep offline members visible so they can be kept or removed without losing details.
                    let offline_keys: Vec<String> = form
                        .saved_member_meta
                        .keys()
                        .filter(|k| !live_keys.contains(*k))
                        .cloned()
                        .collect();
                    for ck in offline_keys {
                        let nm = form
                            .saved_member_meta
                            .get(&ck)
                            .map(|(_, lbl, _)| lbl.as_str())
                            .filter(|s| !s.is_empty())
                            .unwrap_or(ck.as_str());
                        let mut checked = form.selected_members.contains(&ck);
                        if ui
                            .checkbox(&mut checked, format!("{nm} (offline)"))
                            .changed()
                        {
                            if checked {
                                form.selected_members.insert(ck);
                            } else {
                                form.selected_members.remove(&ck);
                            }
                        }
                    }
                } else {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new("Device").color(text()).size(12.5));
                        egui::ComboBox::from_id_salt("rule_device_picker")
                            .selected_text(&form.label)
                            .show_ui(ui, |ui| {
                                for c in live_devices {
                                    let ck = network::key(c);
                                    let nm = crate::devices::name(c);
                                    if host_keys.contains(&ck) {
                                        // Item 13: protected and not selectable.
                                        ui.add_enabled(
                                            false,
                                            egui::Button::new(format!(
                                                "{nm} (protected — {HOST_THIS_LOWER})"
                                            )),
                                        );
                                        continue;
                                    }
                                    let is_picked = form.client_key == ck;
                                    if ui.selectable_label(is_picked, nm).clicked()
                                        && !(is_picked && form.editing_existing_rule)
                                    {
                                        // A rule that was loaded belongs to the device it
                                        // came from, and so do its limits and its off state.
                                        if form.editing_existing_rule {
                                            form = form
                                                .before_loading
                                                .take()
                                                .map_or_else(RuleForm::base, |form| *form);
                                        }
                                        form.client_key = ck.clone();
                                        form.client_id = c["clientId"].as_u64();
                                        form.label = nm.to_owned();
                                        form.mac_address =
                                            c["macAddress"].as_str().map(str::to_owned);
                                        // Item 12: warn/load if this device already has a rule.
                                        let rk = uplook_core::data_meter::rule_key(&ck, None);
                                        if let Some(existing) =
                                            dish_rules.rules.iter().find(|r| r.key() == rk)
                                        {
                                            let before = Box::new(form.clone());
                                            form = RuleForm::from_existing_rule(
                                                existing,
                                                nm,
                                                form.client_id,
                                                form.mac_address.clone(),
                                                dish_rules.meta.get(&rk).is_none_or(|m| m.enabled),
                                            );
                                            form.before_loading = Some(before);
                                        }
                                    }
                                }
                            });
                    });
                    if !form.editing_existing_rule
                        && dish_rules
                            .rules
                            .iter()
                            .any(|r| r.group_id.is_none() && r.client_key == form.client_key)
                    {
                        ui.label(
                            RichText::new(
                                "This device already has a rule — saving will update it.",
                            )
                            .color(amber())
                            .size(12.0),
                        );
                    }
                }
                ui.add_space(6.0);

                // Items 13 & 14: clear honesty notes in the form.
                ui.label(
                    RichText::new(
                        "A device can escape a rule by rejoining with a new private address.",
                    )
                    .color(muted())
                    .size(11.5),
                );
                ui.label(
                    RichText::new(
                        "Usage is counted every 5 minutes, so a limit can overshoot. Rules don't run while this computer is asleep, offline, or signed out.",
                    )
                    .color(muted())
                    .size(11.5),
                );
                ui.add_space(8.0);

                // Data limit (item 11)
                ui.checkbox(&mut form.data_enabled, "Data limit");
                if form.data_enabled {
                    ui.indent("rule_data_indent", |ui| {
                        ui.horizontal_wrapped(|ui| {
                            ui.label("Allowance (GB)");
                            ui.add(
                                egui::TextEdit::singleline(&mut form.data_gb).desired_width(80.0),
                            );
                        });
                        ui.horizontal_wrapped(|ui| {
                            ui.label("Resets");
                            egui::ComboBox::from_id_salt("rule_cycle_picker")
                                .selected_text(match form.cycle {
                                    CycleChoice::Daily => "Daily",
                                    CycleChoice::Weekly => "Weekly",
                                    CycleChoice::Monthly => "Monthly",
                                    CycleChoice::Once => "Once",
                                })
                                .show_ui(ui, |ui| {
                                    ui.selectable_value(
                                        &mut form.cycle,
                                        CycleChoice::Daily,
                                        "Daily",
                                    );
                                    ui.selectable_value(
                                        &mut form.cycle,
                                        CycleChoice::Weekly,
                                        "Weekly",
                                    );
                                    ui.selectable_value(
                                        &mut form.cycle,
                                        CycleChoice::Monthly,
                                        "Monthly",
                                    );
                                    ui.selectable_value(&mut form.cycle, CycleChoice::Once, "Once");
                                });
                        });
                        if form.cycle == CycleChoice::Weekly {
                            ui.horizontal_wrapped(|ui| {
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
                            ui.horizontal_wrapped(|ui| {
                                ui.label("Reset day of month");
                                ui.add(egui::DragValue::new(&mut form.monthly_day).range(1..=31));
                                ui.label(
                                    RichText::new("(shorter months use the last day)")
                                        .color(muted())
                                        .size(11.5),
                                );
                            });
                        }
                        ui.label(
                            RichText::new(
                                "Starts counting from the router's reading when you save (usage before now isn't counted).",
                            )
                            .color(muted())
                            .size(11.5),
                        );
                    });
                }
                ui.add_space(6.0);

                // Countdown (item 9)
                ui.checkbox(&mut form.countdown_enabled, "Countdown timer");
                if form.countdown_enabled {
                    ui.indent("rule_countdown_indent", |ui| {
                        ui.horizontal_wrapped(|ui| {
                            ui.add(egui::DragValue::new(&mut form.countdown_hours).range(0..=24));
                            ui.label("hours");
                            ui.add(egui::DragValue::new(&mut form.countdown_minutes).range(0..=59));
                            ui.label("minutes");
                        });
                        if let Some(cd) = form.build_countdown_ms() {
                            ui.label(
                                RichText::new(countdown_explanation(cd))
                                    .color(muted())
                                    .size(12.0),
                            );
                        }
                    });
                }
                ui.add_space(6.0);

                // Schedule (item 15: clean 22:00 / 07:00 inputs!)
                ui.checkbox(&mut form.schedule_enabled, "Schedule");
                if form.schedule_enabled {
                    ui.indent("rule_sched_indent", |ui| {
                        ui.horizontal_wrapped(|ui| {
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
                        ui.horizontal_wrapped(|ui| {
                            for (i, short) in ["Su", "Mo", "Tu", "We", "Th", "Fr", "Sa"]
                                .iter()
                                .enumerate()
                            {
                                ui.checkbox(&mut form.schedule_days[i], *short);
                            }
                        });
                        ui.horizontal_wrapped(|ui| {
                            ui.label("From");
                            ui.add(
                                egui::TextEdit::singleline(&mut form.start_time)
                                    .desired_width(60.0),
                            );
                            ui.label("to");
                            ui.add(
                                egui::TextEdit::singleline(&mut form.end_time).desired_width(60.0),
                            );
                            ui.label(
                                RichText::new("(24-hour, e.g. 22:00)")
                                    .color(muted())
                                    .size(11.5),
                            );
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
                        .color(amber())
                        .size(12.0),
                    );
                }

                // Summary before saving (item 10: warn if it will pause immediately)
                let (summary, immediate_warn) = form.summary_lines(now_ms);
                if !summary.is_empty() || immediate_warn.is_some() {
                    ui.add_space(8.0);
                    egui::Frame::new()
                        .fill(surface_alt())
                        .corner_radius(CornerRadius::same(8))
                        .inner_margin(Margin::symmetric(10, 8))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.label(RichText::new("Summary").strong().color(text()).size(12.0));
                            for line in summary {
                                ui.label(RichText::new(line).color(muted()).size(12.0));
                            }
                            if let Some(warn) = immediate_warn {
                                ui.add_space(4.0);
                                ui.label(RichText::new(warn).color(amber()).strong().size(12.0));
                            }
                        });
                }

                if let Some(err) = &self.form_error {
                    ui.add_space(6.0);
                    ui.label(RichText::new(err).color(critical()).size(12.0));
                }

                ui.add_space(10.0);
                ui.horizontal_wrapped(|ui| {
                    let save_lbl = if form.is_group {
                        "Save group"
                    } else {
                        "Save rule"
                    };
                    if outlined_button(ui, save_lbl).clicked() {
                        save_now = true;
                    }
                    if text_button(ui, "Cancel").clicked() {
                        keep_open = false;
                        self.form_error = None;
                    }
                });
            });

            if save_now {
                if form.schedule_enabled
                    && (parse_hhmm(&form.start_time).is_none()
                        || parse_hhmm(&form.end_time).is_none())
                {
                    self.form_error = Some("Enter times like 22:00 and 07:00.".into());
                } else {
                    let bytes = form.build_allocation_bytes();
                    let cd = form.build_countdown_ms();
                    let sched = form.build_schedule();
                    if bytes <= 0.0 && cd.is_none() && sched.is_none() {
                        self.form_error = Some(
                            "Choose at least one limit (data limit, countdown, or schedule)."
                                .into(),
                        );
                    } else if form.is_group {
                        if form.group_name.trim().is_empty() {
                            self.form_error = Some("Enter a group name.".into());
                        } else if form.selected_members.is_empty() {
                            self.form_error =
                                Some("Pick at least one device for this group.".into());
                        } else {
                            let member_keys: Vec<String> =
                                form.selected_members.iter().cloned().collect();
                            let member_meta: Vec<_> = member_keys
                                .iter()
                                .map(|ck| {
                                    if let Some(c) =
                                        live_devices.iter().find(|d| network::key(d) == *ck)
                                    {
                                        return (
                                            ck.clone(),
                                            c["clientId"].as_u64(),
                                            crate::devices::name(c).to_owned(),
                                            c["macAddress"].as_str().map(str::to_owned),
                                        );
                                    }
                                    if let Some((cid, lbl, mac)) = form.saved_member_meta.get(ck) {
                                        return (ck.clone(), *cid, lbl.clone(), mac.clone());
                                    }
                                    let rk = form.editing_group_id.as_deref().map(|gid| {
                                        uplook_core::data_meter::rule_key(ck, Some(gid))
                                    });
                                    let meta = rk
                                        .as_deref()
                                        .and_then(|k| dish_rules.meta.get(k))
                                        .or_else(|| {
                                            dish_rules
                                                .meta
                                                .get(&uplook_core::data_meter::rule_key(ck, None))
                                        });
                                    let own = dish_rules.ownership.get(ck);
                                    (
                                        ck.clone(),
                                        meta.and_then(|m| m.client_id)
                                            .or_else(|| own.and_then(|o| o.client_id)),
                                        meta.map(|m| m.label.as_str())
                                            .filter(|s| !s.is_empty())
                                            .or_else(|| {
                                                own.map(|o| o.label.as_str())
                                                    .filter(|s| !s.is_empty())
                                            })
                                            .unwrap_or(ck.as_str())
                                            .to_owned(),
                                        meta.and_then(|m| m.mac_address.clone())
                                            .or_else(|| own.and_then(|o| o.mac_address.clone())),
                                    )
                                })
                                .collect();
                            match upsert_group_rule(
                                dir,
                                dish,
                                router_id,
                                form.editing_group_id.as_deref(),
                                form.group_name.trim(),
                                member_keys,
                                &member_meta,
                                bytes,
                                form.auto_pause,
                                form.build_cycle(),
                                form.group_mode,
                                cd,
                                sched,
                                live_devices,
                                now_ms,
                            ) {
                                Ok(_) => {
                                    self.banner = Some((
                                        false,
                                        format!("Saved group {}.", form.group_name.trim()),
                                    ));
                                    self.form_error = None;
                                    keep_open = false;
                                }
                                Err(err) => self.form_error = Some(err),
                            }
                        }
                    } else if host_keys.contains(&form.client_key) {
                        self.form_error = Some(format!(
                            "Refused — {HOST_THIS_LOWER} is protected and can't have a rule."
                        ));
                    } else {
                        let live = live_devices
                            .iter()
                            .find(|c| network::key(c) == form.client_key);
                        let counters = live.and_then(|c| {
                            let bytes = |stats: &str| uplook_cloud::number(&c[stats]["bytes"]);
                            Some((bytes("rxStats")?, bytes("txStats")?))
                        });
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
                            form.enabled,
                            counters,
                            now_ms,
                        ) {
                            Ok(_) => {
                                self.banner =
                                    Some((false, format!("Saved rule for {}.", form.label)));
                                self.form_error = None;
                                keep_open = false;
                            }
                            Err(err) => self.form_error = Some(err),
                        }
                    }
                }
            }
            if keep_open {
                self.form = Some(form);
            }
        }

        // Item 3 & 7: Delete rule/group modal. "Keep paused" hands devices over as by_hand = true!
        if let Some(pending) = self.pending_delete.take() {
            if self.active_dish.as_deref() != Some(pending.dish_id.as_str()) {
                if self.release_rx.is_some() {
                    self.pending_delete = Some(pending);
                }
                return action;
            }
            let mut keep = true;
            let mut close = false;
            egui::Modal::new(egui::Id::unique("confirm_delete_rule"))
                .frame(
                    egui::Frame::new()
                        .fill(surface())
                        .stroke(Stroke::new(1.0, outline().gamma_multiply(0.7)))
                        .corner_radius(CornerRadius::same(18))
                        .inner_margin(Margin::same(20)),
                )
                .show(ui.ctx(), |ui| {
                    ui.set_width(400.0);
                    ui.label(
                        RichText::new(format!("Delete {}?", pending.label))
                            .size(18.0)
                            .strong()
                            .color(text()),
                    );
                    ui.add_space(8.0);
                    ui.label(
                        RichText::new("This rule currently has paused:")
                            .color(text())
                            .size(13.0),
                    );
                    for dev in &pending.paused_devices {
                        ui.label(
                            RichText::new(format!("• {}", dev.label))
                                .color(amber())
                                .size(13.0),
                        );
                    }
                    if let Some(err) = &pending.error {
                        ui.add_space(8.0);
                        ui.label(RichText::new(err).color(critical()).size(12.5));
                    }
                    ui.add_space(14.0);
                    let releasing = self.release_rx.is_some();
                    ui.horizontal_wrapped(|ui| {
                        if releasing {
                            ui.spinner();
                            ui.label(RichText::new("Releasing…").color(muted()).size(12.5));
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
                                            .color(crate::look::on_amber()),
                                    )
                                    .fill(amber())
                                    .stroke(Stroke::NONE)
                                    .corner_radius(CornerRadius::same(99)),
                                )
                                .clicked()
                            {
                                if let Some(gid) = &pending.group_id {
                                    let _ = delete_group(dir, &pending.dish_id, gid, true);
                                } else if let Some(rk) = &pending.rule_key {
                                    let _ = delete_rule(dir, &pending.dish_id, rk, true);
                                }
                                self.banner = Some((
                                    true,
                                    format!(
                                        "Deleted {}. Devices stayed paused (marked paused by hand).",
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
