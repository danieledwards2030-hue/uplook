//! Guided Setup Helper (offered once after first sign-in, always available from Dish).
//!
//! - Remembers progress separately for each dish in `setup-helper.json` (in memory for Demo).
//! - Step 1 (Aim): polls `dishGetStatus` every 5 seconds ONLY while visible, capped at
//!   15 minutes before asking the user to continue (replaces the normal status read).
//! - Step 2 (Sky): reads `dishGetObstructionMap` once when opened and once per Refresh click.
//! - Never changes any dish or router setting automatically, and never starts a speed test.

use crate::account::AccountFeed;
use crate::app::Shown;
use crate::look::{
    AMBER, CRITICAL, GOOD, MUTED, PRIMARY, SURFACE_ALT, TEXT, card, duration, outlined_button,
    primary_button, status_text,
};
use crate::sky::Sky;
use chrono::Utc;
use eframe::egui::{self, Color32, CornerRadius, Margin, RichText};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use uplook_cloud::write_private_json;
use uplook_core::alignment::{alignment, is_mini};
use uplook_core::obstruction::survey;
use uplook_recorder::{autostart, is_device, notify};

const FILE_NAME: &str = "setup-helper.json";
pub const AIM_POLL_EVERY: Duration = Duration::from_secs(5);
const AIM_MAX_DURATION: Duration = Duration::from_secs(15 * 60);
const SKY_REMINDER_DELAY_MS: f64 = 6.0 * 3600.0 * 1000.0;

pub const STEP_COUNT: usize = 7;
const STEP_LABELS: [&str; STEP_COUNT] = [
    "1. Dish",
    "2. Aim",
    "3. Sky",
    "4. Router",
    "5. Speed test",
    "6. Alerts",
    "7. Summary",
];

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct DishSetupProgress {
    #[serde(default)]
    pub step: usize,
    #[serde(default)]
    pub completed: HashSet<usize>,
    #[serde(default)]
    pub skipped: HashSet<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sky_reminder_ms: Option<f64>,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct SetupHelperFile {
    #[serde(default)]
    pub offered_once: bool,
    #[serde(default)]
    pub dishes: HashMap<String, DishSetupProgress>,
}

pub enum SetupAction {
    None,
    Close,
    SelectDish(usize),
    OpenRouterSettings,
    OpenSpeedTest,
}

pub struct SetupHelperContext<'a> {
    pub account: Option<&'a AccountFeed>,
    pub dish_id: Option<&'a str>,
    pub dish_name: &'a str,
    pub dish_choices: &'a [(usize, String)],
    pub chosen_dish: usize,
    pub shown: &'a Shown,
    pub sky: &'a mut Result<Sky, String>,
    pub router_bypass: bool,
    pub router_clients: &'a [Value],
    pub dish_reachable: bool,
    pub demo_mode: bool,
}

pub struct SetupHelper {
    folder: Option<PathBuf>,
    state: SetupHelperFile,
    demo_state: SetupHelperFile,
    active_dish: Option<String>,
    aim_session_start: Option<Instant>,
    aim_last_poll: Option<Instant>,
    aim_paused: bool,
    sky_read_for: Option<String>,
    status_note: Option<(Color32, String)>,
}

impl Default for SetupHelper {
    fn default() -> Self {
        let folder = uplook_recorder::folder().ok();
        let state = folder.as_deref().map(load_file).unwrap_or_default();
        Self {
            folder,
            state,
            demo_state: SetupHelperFile::default(),
            active_dish: None,
            aim_session_start: None,
            aim_last_poll: None,
            aim_paused: false,
            sky_read_for: None,
            status_note: None,
        }
    }
}

fn load_file(folder: &Path) -> SetupHelperFile {
    fs::read_to_string(folder.join(FILE_NAME))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn save_file(folder: Option<&Path>, data: &SetupHelperFile) {
    if let Some(dir) = folder {
        let _ = write_private_json(dir, FILE_NAME, data);
    }
}

fn has_serious_alerts(status: &Value) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(map) = status["alerts"].as_object() {
        for (k, v) in map {
            if v == true {
                let label = match k.as_str() {
                    "motorsStuck" => "Motors stuck",
                    "thermalThrottle" => "Overheating (thermal throttle)",
                    "thermalShutdown" => "Thermal shutdown",
                    "mastNotNearVertical" => "Mast not vertical",
                    "unexpectedLocation" => "Unexpected location",
                    "slowEthernetSpeeds" => "Slow Ethernet link",
                    "roaming" => "Roaming outside home area",
                    "installPending" => "Update install pending",
                    "isHeating" => "Snow melt heating active",
                    "powerSupplyThermalThrottle" => "Power supply overheating",
                    "isPowerSaveIdle" => "Power save idle",
                    _ => k.as_str(),
                };
                out.push(label.to_owned());
            }
        }
    }
    out
}

fn is_self_aiming(status: &Value) -> bool {
    status["hasActuators"] == "HAS_ACTUATORS_YES"
}

fn format_turn_guidance(az_err_deg: f64) -> (Color32, String) {
    let mag = az_err_deg.abs();
    if mag < 5.0 {
        (GOOD, "Direction: Good".to_owned())
    } else if az_err_deg > 0.0 {
        (AMBER, format!("Turn {:.0}° left", mag.round()))
    } else {
        (AMBER, format!("Turn {:.0}° right", mag.round()))
    }
}

fn format_tilt_guidance(el: f64, low: f64, high: f64) -> (Color32, String) {
    if el >= low && el <= high {
        (GOOD, "Tilt: Good".to_owned())
    } else if el < low {
        let d = (low - el).round().max(1.0);
        (AMBER, format!("Tilt {d:.0}° up"))
    } else {
        let d = (el - high).round().max(1.0);
        (AMBER, format!("Tilt {d:.0}° down"))
    }
}

fn sky_blocked_summary(map: &Value, status: &Value) -> (String, Color32) {
    let az = status["boresightAzimuthDeg"].as_f64().unwrap_or(0.0);
    let mini = is_mini(status);
    let Some(s) = survey(map, az, mini) else {
        return (
            "Your dish hasn't built an obstruction map yet.".to_owned(),
            MUTED,
        );
    };
    let mut blocked_sides: Vec<String> = Vec::new();
    let mut partial_sides: Vec<String> = Vec::new();
    for sec in &s.sectors {
        if sec.cells_blocked > 0 {
            if let Some(el) = sec.blocked_up_to_elevation_deg {
                blocked_sides.push(format!("{} (up to {el:.0}°)", sec.direction));
            } else {
                blocked_sides.push(sec.direction.to_owned());
            }
        } else if sec.cells_partly_blocked > 0 {
            partial_sides.push(sec.direction.to_owned());
        }
    }
    if !blocked_sides.is_empty() {
        (
            format!(
                "Sky mapped: {:.0}%. Blocked on the {}.",
                s.percent_of_sky_mapped,
                blocked_sides.join(", ")
            ),
            AMBER,
        )
    } else if !partial_sides.is_empty() {
        (
            format!(
                "Sky mapped: {:.0}%. Partly blocked on the {}.",
                s.percent_of_sky_mapped,
                partial_sides.join(", ")
            ),
            AMBER,
        )
    } else {
        (
            format!(
                "Sky mapped: {:.0}%. No clear obstructions found so far.",
                s.percent_of_sky_mapped
            ),
            GOOD,
        )
    }
}

impl SetupHelper {
    /// True when Home should show the one-time Setup Helper offer after real sign-in.
    pub fn should_offer_after_signin(&self, demo_mode: bool) -> bool {
        !demo_mode && !self.state.offered_once
    }

    pub fn mark_offered(&mut self, demo_mode: bool) {
        if demo_mode {
            self.demo_state.offered_once = true;
            return;
        }
        if !self.state.offered_once {
            self.state.offered_once = true;
            save_file(self.folder.as_deref(), &self.state);
        }
    }

    fn current_file(&self, demo_mode: bool) -> &SetupHelperFile {
        if demo_mode {
            &self.demo_state
        } else {
            &self.state
        }
    }

    fn current_file_mut(&mut self, demo_mode: bool) -> &mut SetupHelperFile {
        if demo_mode {
            &mut self.demo_state
        } else {
            &mut self.state
        }
    }

    fn current_step(&self, demo_mode: bool, dish_id: &str) -> usize {
        self.current_file(demo_mode)
            .dishes
            .get(dish_id)
            .map_or(0, |p| p.step.min(STEP_COUNT - 1))
    }

    /// Reset transient timers whenever Setup Helper is hidden or left.
    pub fn on_leave(&mut self) {
        self.aim_session_start = None;
        self.aim_last_poll = None;
        self.aim_paused = false;
        self.sky_read_for = None;
    }

    /// Called from `App::logic()` only while Setup Helper is visible and window is not minimized.
    /// Returns `Some(AIM_POLL_EVERY)` when Aim polling replaced `keep_live`.
    pub fn tick_aim_poll(
        &mut self,
        demo_mode: bool,
        account: Option<&AccountFeed>,
        dish_id: Option<&str>,
        status: &Value,
    ) -> Option<Duration> {
        if demo_mode {
            return None;
        }
        let id = dish_id?;
        if self.current_step(false, id) != 1 {
            self.aim_session_start = None;
            self.aim_last_poll = None;
            self.aim_paused = false;
            return None;
        }
        // Self-aiming dishes or missing target don't need fast polling.
        if is_self_aiming(status) || alignment(status).desired_elevation_deg.is_none() {
            return None;
        }
        let start = *self.aim_session_start.get_or_insert_with(Instant::now);
        if start.elapsed() >= AIM_MAX_DURATION {
            self.aim_paused = true;
            return Some(Duration::from_secs(60));
        }
        self.aim_paused = false;
        let should_poll = self
            .aim_last_poll
            .is_none_or(|t| t.elapsed() >= AIM_POLL_EVERY);
        if should_poll && let Some(acct) = account {
            acct.poll_setup_aim(id.to_owned());
            self.aim_last_poll = Some(Instant::now());
        }
        let wait = self
            .aim_last_poll
            .and_then(|t| AIM_POLL_EVERY.checked_sub(t.elapsed()))
            .unwrap_or(AIM_POLL_EVERY);
        Some(wait.max(Duration::from_millis(250)))
    }

    pub fn show(&mut self, ui: &mut egui::Ui, ctx: SetupHelperContext<'_>) -> SetupAction {
        let SetupHelperContext {
            account,
            dish_id,
            dish_name,
            dish_choices,
            chosen_dish,
            shown,
            sky,
            router_bypass,
            router_clients,
            dish_reachable,
            demo_mode,
        } = ctx;

        let mut action = SetupAction::None;
        let dish_key = dish_id.unwrap_or("sample").to_owned();
        if self.active_dish.as_deref() != Some(dish_key.as_str()) {
            self.active_dish = Some(dish_key.clone());
            self.aim_session_start = None;
            self.aim_last_poll = None;
            self.aim_paused = false;
            self.sky_read_for = None;
            self.status_note = None;
        }

        let mut progress = self
            .current_file(demo_mode)
            .dishes
            .get(&dish_key)
            .cloned()
            .unwrap_or_default();
        progress.step = progress.step.min(STEP_COUNT - 1);

        // One ObstructionMap read when step 2 (Sky) opens (never in demo mode).
        if progress.step == 2
            && !demo_mode
            && self.sky_read_for.as_deref() != Some(dish_key.as_str())
            && let (Some(acct), Some(id)) = (account, dish_id)
        {
            acct.refresh_obstruction_map(id.to_owned());
            self.sky_read_for = Some(dish_key.clone());
        }
        if progress.step != 2 {
            self.sky_read_for = None;
        }

        let mut dirty = false;
        let mut go_step: Option<usize> = None;

        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            ui.label(
                RichText::new(format!("Setup helper · {dish_name}"))
                    .size(20.0)
                    .strong()
                    .color(TEXT),
            );
            if demo_mode {
                ui.label(RichText::new("Demo").color(AMBER).size(12.0).strong());
            }
        });
        ui.label(
            RichText::new(
                "Your dish must already be online. A new kit is activated in the Starlink app.",
            )
            .color(MUTED)
            .size(12.5),
        );
        ui.add_space(10.0);

        // Step selector strip (wraps cleanly at 720x520).
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = egui::vec2(6.0, 6.0);
            for (idx, label) in STEP_LABELS.iter().enumerate() {
                let selected = progress.step == idx;
                let done = progress.completed.contains(&idx);
                let skipped = progress.skipped.contains(&idx);
                let text = if done {
                    format!("{label} ✓")
                } else if skipped {
                    format!("{label} (skipped)")
                } else {
                    (*label).to_owned()
                };
                let (fill, fg) = if selected {
                    (PRIMARY, crate::look::ON_PRIMARY)
                } else if done {
                    (GOOD.gamma_multiply(0.18), GOOD)
                } else {
                    (SURFACE_ALT, TEXT)
                };
                if ui
                    .add(
                        egui::Button::new(RichText::new(text).size(11.5).color(fg))
                            .fill(fill)
                            .corner_radius(CornerRadius::same(99)),
                    )
                    .clicked()
                {
                    go_step = Some(idx);
                }
            }
        });
        ui.add_space(12.0);

        let status = &shown.status;
        let alerts = has_serious_alerts(status);
        let aim_data = alignment(status);
        let self_aims = is_self_aiming(status);
        let recording_off = !demo_mode && self.folder.as_deref().is_some_and(autostart::is_off);
        let notif_on = if demo_mode {
            false
        } else {
            notify::load_pref().unwrap_or(false)
        };
        let device_count = router_clients.iter().filter(|c| is_device(c)).count();
        let mesh_count = router_clients
            .iter()
            .filter(|c| matches!(c["role"].as_str(), Some("REPEATER" | "MESH_NODE")))
            .count();

        egui::ScrollArea::vertical().show(ui, |ui| {
            match progress.step {
                0 => {
                    card(ui, "Check your dish", |ui| {
                        if dish_choices.len() > 1 {
                            ui.horizontal(|ui| {
                                ui.label(RichText::new("Dish").color(MUTED).size(12.5));
                                let current_label = dish_choices
                                    .iter()
                                    .find(|(i, _)| *i == chosen_dish)
                                    .map_or(dish_name, |(_, l)| l.as_str());
                                egui::ComboBox::from_id_salt("setup_dish_pick")
                                    .selected_text(current_label)
                                    .show_ui(ui, |ui| {
                                        for (idx, lbl) in dish_choices {
                                            if ui.selectable_label(*idx == chosen_dish, lbl).clicked()
                                            {
                                                action = SetupAction::SelectDish(*idx);
                                            }
                                        }
                                    });
                            });
                            ui.add_space(8.0);
                        }
                        if dish_reachable && status.is_object() {
                            status_text(ui, GOOD, "Online and answering");
                            if let Some(up) = status["deviceState"]["uptimeS"].as_f64() {
                                ui.label(
                                    RichText::new(format!("Powered on for {}", duration(up)))
                                        .color(TEXT)
                                        .size(13.0),
                                );
                            }
                        } else {
                            status_text(ui, CRITICAL, "Dish is offline or not answering");
                            ui.label(
                                RichText::new(
                                    "Check power and cables. A new kit must be activated in the Starlink app first.",
                                )
                                .color(MUTED)
                                .size(12.5),
                            );
                        }
                        ui.add_space(8.0);
                        if alerts.is_empty() {
                            status_text(ui, GOOD, "No serious dish alerts");
                        } else {
                            status_text(ui, AMBER, "Dish alerts reported");
                            for a in &alerts {
                                ui.label(RichText::new(format!("• {a}")).color(AMBER).size(12.5));
                            }
                        }
                    });
                }
                1 => {
                    card(ui, "Aim your dish", |ui| {
                        if !status.is_object() {
                            ui.label(RichText::new("Waiting for dish status...").color(MUTED));
                        } else if self_aims {
                            status_text(ui, GOOD, "This dish aims itself");
                            ui.label(
                                RichText::new(
                                    "Your dish has motors and adjusts its own angle, so you can skip manual aiming.",
                                )
                                .color(TEXT)
                                .size(13.0),
                            );
                        } else if aim_data.desired_elevation_deg.is_none() {
                            status_text(ui, MUTED, "No aiming target reported");
                            ui.label(
                                RichText::new(
                                    "Your dish didn't report a target angle right now. You can skip this step and check again later.",
                                )
                                .color(TEXT)
                                .size(13.0),
                            );
                        } else if !aim_data.is_valid {
                            status_text(ui, AMBER, "Working out direction...");
                            ui.label(
                                RichText::new(
                                    "Give the dish a moment to figure out which way it faces.",
                                )
                                .color(MUTED)
                                .size(12.5),
                            );
                        } else {
                            let (turn_color, turn_text) =
                                format_turn_guidance(aim_data.azimuth_error_deg);
                            let (tilt_color, tilt_text) = format_tilt_guidance(
                                aim_data.elevation_deg,
                                aim_data.lowest_good_elevation_deg,
                                aim_data.highest_good_elevation_deg,
                            );
                            if aim_data.is_aligned {
                                status_text(ui, GOOD, "Good — your dish is aimed well");
                            } else {
                                status_text(ui, AMBER, "Adjust slightly for best signal");
                            }
                            ui.add_space(10.0);
                            ui.label(
                                RichText::new(turn_text)
                                    .size(28.0)
                                    .strong()
                                    .color(turn_color),
                            );
                            ui.add_space(6.0);
                            ui.label(
                                RichText::new(tilt_text)
                                    .size(28.0)
                                    .strong()
                                    .color(tilt_color),
                            );
                            ui.add_space(10.0);
                            ui.label(
                                RichText::new(format!(
                                    "Now: {:.0}° azimuth, {:.0}° elevation · Pointing error {:.1}°",
                                    aim_data.azimuth_deg,
                                    aim_data.elevation_deg,
                                    aim_data.pointing_error_deg
                                ))
                                .color(MUTED)
                                .size(12.0),
                            );
                            ui.add_space(8.0);
                            if self.aim_paused {
                                ui.horizontal(|ui| {
                                    ui.label(
                                        RichText::new(
                                            "Live checking paused after 15 minutes.",
                                        )
                                        .color(AMBER)
                                        .size(12.0),
                                    );
                                    if outlined_button(ui, "Keep checking").clicked() {
                                        self.aim_paused = false;
                                        self.aim_session_start = Some(Instant::now());
                                        self.aim_last_poll = None;
                                    }
                                });
                            } else if demo_mode {
                                ui.label(
                                    RichText::new("Demo mode — live 5-second checks are simulated.")
                                        .color(MUTED)
                                        .size(11.5),
                                );
                            } else {
                                ui.label(
                                    RichText::new(
                                        "Checking dish angle every 5 seconds while this step stays open (up to 15 minutes).",
                                    )
                                    .color(MUTED)
                                    .size(11.5),
                                );
                            }
                        }
                    });
                }
                2 => {
                    card(ui, "Check the sky", |ui| {
                        let (summary, color) = match shown.map.as_deref() {
                            Some(map) => sky_blocked_summary(map, status),
                            None => (
                                "No obstruction map loaded yet. Click Refresh map to check."
                                    .to_owned(),
                                MUTED,
                            ),
                        };
                        status_text(ui, color, &summary);
                        ui.label(
                            RichText::new(
                                "A new spot needs several hours to build a reliable sky map.",
                            )
                            .color(MUTED)
                            .size(12.5),
                        );
                        ui.add_space(8.0);
                        ui.horizontal_wrapped(|ui| {
                            if outlined_button(ui, "Refresh map").clicked()
                                && !demo_mode
                                && let (Some(acct), Some(id)) = (account, dish_id)
                            {
                                acct.refresh_obstruction_map(id.to_owned());
                                self.status_note = Some((
                                    MUTED,
                                    "Asked your dish for its latest sky map.".to_owned(),
                                ));
                            }
                            if let Some(rem) = progress.sky_reminder_ms {
                                let hours_left =
                                    ((rem - Utc::now().timestamp_millis() as f64) / 3_600_000.0)
                                        .max(0.0);
                                ui.label(
                                    RichText::new(format!(
                                        "Reminder set ({hours_left:.1} h left)"
                                    ))
                                    .color(GOOD)
                                    .size(12.0),
                                );
                                if outlined_button(ui, "Clear reminder").clicked() {
                                    progress.sky_reminder_ms = None;
                                    dirty = true;
                                }
                            } else if outlined_button(ui, "Remind me in 6 hours").clicked() {
                                progress.sky_reminder_ms =
                                    Some(Utc::now().timestamp_millis() as f64 + SKY_REMINDER_DELAY_MS);
                                dirty = true;
                            }
                        });
                        if let Some((c, note)) = &self.status_note {
                            ui.label(RichText::new(note).color(*c).size(11.5));
                        }
                        ui.add_space(8.0);
                        let map_h = if ui.available_width() < 760.0 {
                            220.0
                        } else {
                            300.0
                        };
                        ui.allocate_ui(egui::vec2(ui.available_width(), map_h), |ui| {
                            match sky {
                                Ok(s) => s.show(ui, shown.map.as_ref(), status),
                                Err(err) => {
                                    ui.label(RichText::new(err.as_str()).color(MUTED));
                                }
                            }
                        });
                    });
                }
                3 => {
                    card(ui, "Router and devices", |ui| {
                        if router_bypass {
                            status_text(ui, MUTED, "Skipped — router is in bypass mode");
                            ui.label(
                                RichText::new(
                                    "Your Starlink router's WiFi and device list are turned off in bypass mode because your own router handles the network.",
                                )
                                .color(TEXT)
                                .size(13.0),
                            );
                        } else {
                            status_text(ui, GOOD, "Starlink router active");
                            ui.label(
                                RichText::new(format!(
                                    "Connected devices: {device_count} · Mesh nodes: {mesh_count}"
                                ))
                                .color(TEXT)
                                .size(13.0),
                            );
                            ui.add_space(8.0);
                            if outlined_button(ui, "Open Router settings").clicked() {
                                action = SetupAction::OpenRouterSettings;
                            }
                        }
                    });
                }
                4 => {
                    card(ui, "Speed test (optional)", |ui| {
                        ui.label(
                            RichText::new(
                                "Running a speed test uses real data (often 100–500 MB or more) and may briefly slow other devices. Uplook never starts a speed test automatically.",
                            )
                            .color(TEXT)
                            .size(13.0),
                        );
                        ui.add_space(10.0);
                        if outlined_button(ui, "Open Speed test").clicked() {
                            action = SetupAction::OpenSpeedTest;
                        }
                    });
                }
                5 => {
                    card(ui, "Background recording and alerts", |ui| {
                        ui.label(
                            RichText::new(
                                "Both are optional and stay off until you turn them on. Device alerts, outage notifications, and rules need background recording.",
                            )
                            .color(MUTED)
                            .size(12.5),
                        );
                        ui.add_space(10.0);
                        if demo_mode {
                            status_text(ui, MUTED, "Demo mode — settings are simulated");
                        } else {
                            let mut rec_on = !recording_off;
                            if ui
                                .checkbox(&mut rec_on, "Keep recording in the background")
                                .changed()
                                && let Some(dir) = self.folder.as_deref()
                            {
                                let res = if rec_on {
                                    autostart::turn_on(dir)
                                } else {
                                    autostart::turn_off(dir)
                                };
                                if let Err(err) = res {
                                    self.status_note = Some((CRITICAL, err));
                                } else {
                                    self.status_note = Some((
                                        GOOD,
                                        if rec_on {
                                            "Background recording turned on.".to_owned()
                                        } else {
                                            "Background recording turned off.".to_owned()
                                        },
                                    ));
                                }
                            }
                            let mut want_notif = notif_on;
                            if ui
                                .checkbox(&mut want_notif, "Allow system notifications")
                                .changed()
                            {
                                notify::save_pref(want_notif);
                                self.status_note = Some((
                                    GOOD,
                                    if want_notif {
                                        "System notifications enabled.".to_owned()
                                    } else {
                                        "System notifications turned off.".to_owned()
                                    },
                                ));
                            }
                            if let Some((c, msg)) = &self.status_note {
                                ui.add_space(6.0);
                                ui.label(RichText::new(msg).color(*c).size(12.0));
                            }
                        }
                    });
                }
                _ => {
                    card(ui, "Setup summary", |ui| {
                        let summary_row =
                            |ui: &mut egui::Ui, ok: bool, title: &str, detail: &str, step: usize| -> Option<usize> {
                                let mut clicked = None;
                                egui::Frame::new()
                                    .fill(SURFACE_ALT)
                                    .corner_radius(CornerRadius::same(10))
                                    .inner_margin(Margin::symmetric(12, 8))
                                    .show(ui, |ui| {
                                        ui.set_width(ui.available_width());
                                        ui.horizontal_wrapped(|ui| {
                                            let (c, tag) = if ok {
                                                (GOOD, "Good")
                                            } else {
                                                (AMBER, "Needs attention")
                                            };
                                            ui.label(RichText::new(tag).color(c).strong().size(12.0));
                                            ui.label(RichText::new(title).color(TEXT).strong().size(13.0));
                                            ui.with_layout(
                                                egui::Layout::right_to_left(egui::Align::Center),
                                                |ui| {
                                                    if outlined_button(ui, "Open").clicked() {
                                                        clicked = Some(step);
                                                    }
                                                },
                                            );
                                        });
                                        ui.label(RichText::new(detail).color(MUTED).size(12.0));
                                    });
                                ui.add_space(6.0);
                                clicked
                            };

                        let dish_ok = dish_reachable && alerts.is_empty();
                        if let Some(s) = summary_row(
                            ui,
                            dish_ok,
                            "Dish",
                            if dish_ok {
                                "Online with no serious alerts."
                            } else if !dish_reachable {
                                "Dish is offline or not answering."
                            } else {
                                "Dish reported alerts — check step 1."
                            },
                            0,
                        ) {
                            go_step = Some(s);
                        }
                        let aim_ok = self_aims || aim_data.is_aligned || aim_data.desired_elevation_deg.is_none();
                        if let Some(s) = summary_row(
                            ui,
                            aim_ok,
                            "Alignment",
                            if self_aims {
                                "Dish aims itself."
                            } else if aim_data.is_aligned {
                                "Pointed well."
                            } else if aim_data.desired_elevation_deg.is_none() {
                                "No target reported yet."
                            } else {
                                "Could use a small adjustment."
                            },
                            1,
                        ) {
                            go_step = Some(s);
                        }
                        let (sky_detail, sky_color) = match shown.map.as_deref() {
                            Some(map) => sky_blocked_summary(map, status),
                            None => ("No obstruction map yet.".to_owned(), MUTED),
                        };
                        if let Some(s) =
                            summary_row(ui, sky_color == GOOD, "Sky view", &sky_detail, 2)
                        {
                            go_step = Some(s);
                        }
                        if let Some(s) = summary_row(
                            ui,
                            true,
                            "Router & devices",
                            if router_bypass {
                                "Bypass mode — skipped."
                            } else {
                                "Checked Starlink router."
                            },
                            3,
                        ) {
                            go_step = Some(s);
                        }
                        if let Some(s) = summary_row(
                            ui,
                            !recording_off,
                            "Background recording",
                            if demo_mode {
                                "Demo mode (simulated)."
                            } else if recording_off {
                                "Turned off — alerts and rules won't run."
                            } else {
                                "On."
                            },
                            5,
                        ) {
                            go_step = Some(s);
                        }
                    });
                }
            }

            ui.add_space(12.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                if progress.step > 0 && outlined_button(ui, "Back").clicked() {
                    go_step = Some(progress.step - 1);
                }
                if progress.step + 1 < STEP_COUNT {
                    if outlined_button(ui, "Skip step").clicked() {
                        progress.skipped.insert(progress.step);
                        progress.completed.remove(&progress.step);
                        go_step = Some(progress.step + 1);
                        dirty = true;
                    }
                    if primary_button(ui, "Next").clicked() {
                        progress.completed.insert(progress.step);
                        progress.skipped.remove(&progress.step);
                        go_step = Some(progress.step + 1);
                        dirty = true;
                    }
                } else if primary_button(ui, "Done").clicked() {
                    progress.completed.insert(progress.step);
                    dirty = true;
                    action = SetupAction::Close;
                }
            });
        });

        if let Some(next) = go_step {
            progress.step = next.min(STEP_COUNT - 1);
            self.status_note = None;
            dirty = true;
        }
        if dirty {
            self.current_file_mut(demo_mode)
                .dishes
                .insert(dish_key, progress);
            if !demo_mode {
                save_file(self.folder.as_deref(), &self.state);
            }
        }
        action
    }
}
