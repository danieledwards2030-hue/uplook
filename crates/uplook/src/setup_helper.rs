//! Guided Setup Helper (offered once after first sign-in, always available from Dish).
//!
//! - Remembers progress separately for each dish in `setup-helper.json` (in memory for Demo).
//! - Step 1 (Aim): the dish's status is read every 5 seconds ONLY while visible, capped at
//!   15 minutes before asking the user to continue (replaces the normal status read).
//! - Step 2 (Sky): reads `dishGetObstructionMap` once when opened and once per Refresh click.
//! - Never changes any dish or router setting automatically, and never starts a speed test.

use crate::account::{AccountFeed, MapRead};
use crate::app::Shown;
use crate::events;
use crate::look::{
    amber, card, critical, duration, good, muted, outlined_button, primary, primary_button,
    status_text, surface_alt, time_since,
};
use crate::sky::Sky;
use crate::speedtest::SpeedTestSummary;
use crate::text::text;
use chrono::Utc;
use eframe::egui::{self, Color32, CornerRadius, Margin, RichText};
use serde_json::Value;
use std::path::PathBuf;
use std::time::{Duration, Instant};
use uplook_core::alert_definitions::{AlertSource, AlertState};
use uplook_core::alert_engine::NotificationState;
use uplook_core::alignment::{Alignment, alignment, is_mini};
use uplook_core::obstruction::survey;
use uplook_core::telemetry::Severity;
use uplook_recorder::setup_state::{self, DishSetupProgress, SetupHelperFile};
use uplook_recorder::{autostart, is_device};

/// Older than this, the dish may have been turned since, so guidance would mislead.
const AIM_STALE_MS: f64 = 15_000.0;
/// How often to look for what the recorder changed on disk.
const RELOAD_EVERY: Duration = Duration::from_secs(10);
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

pub enum SetupAction {
    None,
    Close,
    SelectDish(String),
    OpenRouterSettings,
    OpenSpeedTest,
    OpenSettings,
    SetNotifications(bool),
    /// Settings does it, so that devices paused by rules are let go first.
    TurnOffRecording,
}

pub struct SetupHelperContext<'a> {
    pub account: Option<&'a AccountFeed>,
    pub dish_id: Option<&'a str>,
    pub dish_name: &'a str,
    pub dish_choices: &'a [(String, String)],
    pub shown: &'a Shown,
    pub sky: &'a mut Result<Sky, String>,
    pub router_bypass: bool,
    /// None until the router has been read this session.
    pub router_clients: Option<&'a [Value]>,
    pub speedtest: SpeedTestSummary,
    pub notifications: NotificationState,
    pub dish_reachable: bool,
    pub demo_mode: bool,
    /// When the dish's status was last read, and whether the last try failed.
    pub status_ms: Option<f64>,
    pub status_failed: bool,
    pub map_read: MapRead,
}

pub struct SetupHelper {
    folder: Option<PathBuf>,
    state: SetupHelperFile,
    demo_state: SetupHelperFile,
    active_dish: Option<String>,
    aim_session_start: Option<Instant>,
    state_read: Instant,
    aim_paused: bool,
    sky_read_for: Option<String>,
    status_note: Option<(Color32, String)>,
    /// Why Settings could not turn recording off.
    recorder_problem: Option<String>,
}

impl Default for SetupHelper {
    fn default() -> Self {
        let folder = uplook_recorder::folder().ok();
        let state = folder.as_deref().map(setup_state::load).unwrap_or_default();
        Self {
            folder,
            state,
            demo_state: SetupHelperFile::default(),
            active_dish: None,
            aim_session_start: None,
            state_read: Instant::now(),
            aim_paused: false,
            sky_read_for: None,
            status_note: None,
            recorder_problem: None,
        }
    }
}

impl SetupHelper {
    pub fn reload_after_restore(&mut self) {
        self.state = self
            .folder
            .as_deref()
            .map(setup_state::load)
            .unwrap_or_default();
        self.state_read = Instant::now();
    }
}

/// The dish's alerts that are real problems, and those only worth knowing about.
fn dish_alerts(status: &Value) -> (Vec<AlertState>, Vec<AlertState>) {
    events::firing(status, AlertSource::Dish)
        .into_iter()
        .partition(|alert| alert.spec.severity != Severity::Advisory)
}

fn alert_line(alert: &AlertState) -> String {
    let words = text(&alert.spec.firing).unwrap_or("Your dish reports a problem");
    format!("• {words}")
}

fn aim_target_words(aim: &Alignment) -> String {
    format!(
        "Facing {:.0}° and tilted up {:.0}°. Any tilt from {:.0}° to {:.0}° is fine.",
        aim.azimuth_deg,
        aim.elevation_deg,
        aim.lowest_good_elevation_deg,
        aim.highest_good_elevation_deg
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Verdict {
    Good,
    Attention,
    Skipped,
    /// Nothing is known to be wrong, but nothing was checked either.
    Unchecked,
}

impl Verdict {
    fn chip(self) -> (Color32, &'static str) {
        match self {
            Self::Good => (good(), "Good"),
            Self::Attention => (amber(), "Needs attention"),
            Self::Skipped => (muted(), "Skipped"),
            Self::Unchecked => (muted(), "Not checked"),
        }
    }
}

fn is_self_aiming(status: &Value) -> bool {
    status["hasActuators"] == "HAS_ACTUATORS_YES"
}

fn format_turn_guidance(az_err_deg: f64) -> (Color32, String) {
    let mag = az_err_deg.abs();
    if mag < 5.0 {
        (good(), "Direction: Good".to_owned())
    } else if az_err_deg > 0.0 {
        (amber(), format!("Turn {:.0}° left", mag.round()))
    } else {
        (amber(), format!("Turn {:.0}° right", mag.round()))
    }
}

fn format_tilt_guidance(el: f64, low: f64, high: f64) -> (Color32, String) {
    if el >= low && el <= high {
        (good(), "Tilt: Good".to_owned())
    } else if el < low {
        let d = (low - el).round().max(1.0);
        (amber(), format!("Tilt {d:.0}° up"))
    } else {
        let d = (el - high).round().max(1.0);
        (amber(), format!("Tilt {d:.0}° down"))
    }
}

fn sky_blocked_summary(map: &Value, status: &Value) -> (String, Color32) {
    let az = status["boresightAzimuthDeg"].as_f64().unwrap_or(0.0);
    let mini = is_mini(status);
    let Some(s) = survey(map, az, mini) else {
        return (
            "Your dish hasn't built an obstruction map yet.".to_owned(),
            muted(),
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
            amber(),
        )
    } else if !partial_sides.is_empty() {
        (
            format!(
                "Sky mapped: {:.0}%. Partly blocked on the {}.",
                s.percent_of_sky_mapped,
                partial_sides.join(", ")
            ),
            amber(),
        )
    } else {
        (
            format!(
                "Sky mapped: {:.0}%. No clear obstructions found so far.",
                s.percent_of_sky_mapped
            ),
            good(),
        )
    }
}

/// One line of the summary. True when its Open button is clicked.
fn summary_row(ui: &mut egui::Ui, verdict: Verdict, title: &str, detail: &str) -> bool {
    let (color, tag) = verdict.chip();
    let clicked = egui::Frame::new()
        .fill(surface_alt())
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::symmetric(12, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            let clicked = ui
                .horizontal(|ui| {
                    ui.label(RichText::new(tag).color(color).strong().size(12.0));
                    ui.label(
                        RichText::new(title)
                            .color(crate::look::text())
                            .strong()
                            .size(13.0),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        outlined_button(ui, "Open").clicked()
                    })
                    .inner
                })
                .inner;
            ui.label(RichText::new(detail).color(muted()).size(12.0));
            clicked
        })
        .inner;
    ui.add_space(6.0);
    clicked
}

impl SetupHelper {
    /// True when Home should show the one-time Setup Helper offer after real sign-in.
    pub fn should_offer_after_signin(&self, demo_mode: bool) -> bool {
        !demo_mode && !self.state.offered_once
    }

    pub fn mark_offered(&mut self, demo_mode: bool) {
        if !self.current_file(demo_mode).offered_once {
            self.change(demo_mode, |file| file.offered_once = true);
        }
    }

    /// Change the progress, starting from what is on disk because the recorder writes there too.
    fn change(&mut self, demo_mode: bool, change: impl Fn(&mut SetupHelperFile)) {
        if demo_mode {
            change(&mut self.demo_state);
            return;
        }
        let saved = self
            .folder
            .as_deref()
            .and_then(|folder| setup_state::update(folder, &change).ok());
        match saved {
            Some(saved) => self.state = saved,
            None => change(&mut self.state),
        }
        self.state_read = Instant::now();
    }

    fn reload(&mut self) {
        if self.state_read.elapsed() >= RELOAD_EVERY
            && let Some(folder) = &self.folder
        {
            self.state = setup_state::load(folder);
            self.state_read = Instant::now();
        }
    }

    fn current_file(&self, demo_mode: bool) -> &SetupHelperFile {
        if demo_mode {
            &self.demo_state
        } else {
            &self.state
        }
    }

    fn current_step(&self, demo_mode: bool, dish_id: &str) -> usize {
        self.current_file(demo_mode)
            .dishes
            .get(dish_id)
            .map_or(0, |p| p.step.min(STEP_COUNT - 1))
    }

    pub fn set_recorder_problem(&mut self, problem: Option<&str>) {
        self.recorder_problem = problem.map(str::to_owned);
    }

    /// The Setup Helper is no longer the open page.
    pub fn on_leave(&mut self) {
        self.aim_session_start = None;
        self.aim_paused = false;
        self.sky_read_for = None;
    }

    /// Whether the dish's status should be read with its history now: only while the Aim step
    /// is `visible`, and for at most 15 minutes before the user is asked to continue.
    pub fn is_aiming(&mut self, visible: bool, dish_id: Option<&str>, status: &Value) -> bool {
        let on_step = visible && dish_id.is_some_and(|id| self.current_step(false, id) == 1);
        if !on_step {
            self.aim_session_start = None;
            self.aim_paused = false;
            return false;
        }
        // One that aims itself, or gives no target, has nothing to guide.
        if is_self_aiming(status) || alignment(status).desired_elevation_deg.is_none() {
            return false;
        }
        let start = *self.aim_session_start.get_or_insert_with(Instant::now);
        self.aim_paused = start.elapsed() >= AIM_MAX_DURATION;
        !self.aim_paused
    }

    pub fn show(&mut self, ui: &mut egui::Ui, ctx: SetupHelperContext<'_>) -> SetupAction {
        let SetupHelperContext {
            account,
            dish_id,
            dish_name,
            dish_choices,
            shown,
            sky,
            router_bypass,
            router_clients,
            dish_reachable,
            demo_mode,
            speedtest,
            notifications,
            status_ms,
            status_failed,
            map_read,
        } = ctx;
        if !demo_mode {
            self.reload();
        }

        let mut action = SetupAction::None;
        let now_ms = Utc::now().timestamp_millis() as f64;
        let dish_key = dish_id.unwrap_or("sample").to_owned();
        if self.active_dish.as_deref() != Some(dish_key.as_str()) {
            self.active_dish = Some(dish_key.clone());
            self.aim_session_start = None;
            self.aim_paused = false;
            self.sky_read_for = None;
            self.status_note = None;
        }

        let mut progress: DishSetupProgress = self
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
                    .color(crate::look::text()),
            );
            if demo_mode {
                ui.label(RichText::new("Demo").color(amber()).size(12.0).strong());
            }
        });
        ui.label(
            RichText::new(
                "Your dish must already be online. A new kit is activated in the Starlink app.",
            )
            .color(muted())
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
                    (primary(), crate::look::on_primary())
                } else if done {
                    (good().gamma_multiply(0.18), good())
                } else {
                    (surface_alt(), crate::look::text())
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
        let (problems, notes) = dish_alerts(status);
        let aim_data = alignment(status);
        let self_aims = is_self_aiming(status);
        let recording_off = !demo_mode && self.folder.as_deref().is_some_and(autostart::is_off);
        let notif_on = !demo_mode && notifications.requested();
        let mut set_reminder: Option<Option<f64>> = None;
        let router_clients_read = router_clients.is_some();
        let router_clients = router_clients.unwrap_or_default();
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
                                ui.label(RichText::new("Dish").color(muted()).size(12.5));
                                let current_label = dish_choices
                                    .iter()
                                    .find(|(id, _)| Some(id.as_str()) == dish_id)
                                    .map_or(dish_name, |(_, l)| l.as_str());
                                egui::ComboBox::from_id_salt("setup_dish_pick")
                                    .selected_text(current_label)
                                    .show_ui(ui, |ui| {
                                        for (id, lbl) in dish_choices {
                                            let shown = Some(id.as_str()) == dish_id;
                                            if ui.selectable_label(shown, lbl).clicked() {
                                                action = SetupAction::SelectDish(id.clone());
                                            }
                                        }
                                    });
                            });
                            ui.add_space(8.0);
                        }
                        if dish_reachable && status.is_object() {
                            status_text(ui, good(), "Online and answering");
                            if let Some(up) = uplook_cloud::number(&status["deviceState"]["uptimeS"]) {
                                ui.label(
                                    RichText::new(format!("Powered on for {}", duration(up)))
                                        .color(crate::look::text())
                                        .size(13.0),
                                );
                            }
                        } else {
                            status_text(ui, critical(), "Dish is offline or not answering");
                            ui.label(
                                RichText::new(
                                    "Check power and cables. A new kit must be activated in the Starlink app first.",
                                )
                                .color(muted())
                                .size(12.5),
                            );
                        }
                        ui.add_space(8.0);
                        if !status.is_object() {
                            status_text(ui, muted(), "No alerts to show until your dish answers");
                        } else if problems.is_empty() {
                            status_text(ui, good(), "No serious dish alerts");
                        } else {
                            status_text(ui, amber(), "Needs attention");
                            for alert in &problems {
                                ui.label(
                                    RichText::new(alert_line(alert)).color(amber()).size(12.5),
                                );
                            }
                        }
                        if !notes.is_empty() {
                            ui.add_space(6.0);
                            ui.label(RichText::new("Good to know").color(muted()).size(12.5));
                            for alert in &notes {
                                ui.label(
                                    RichText::new(alert_line(alert)).color(muted()).size(12.5),
                                );
                            }
                        }
                    });
                }
                1 => {
                    card(ui, "Aim your dish", |ui| {
                        if !status.is_object() {
                            ui.label(RichText::new("Waiting for dish status...").color(muted()));
                        } else if self_aims {
                            status_text(ui, good(), "This dish aims itself");
                            ui.label(
                                RichText::new(
                                    "Your dish has motors and adjusts its own angle, so you can skip manual aiming.",
                                )
                                .color(crate::look::text())
                                .size(13.0),
                            );
                        } else if aim_data.desired_elevation_deg.is_none() {
                            status_text(ui, muted(), "No aiming target reported");
                            ui.label(
                                RichText::new(
                                    "Your dish didn't report a target angle right now. You can skip this step and check again later.",
                                )
                                .color(crate::look::text())
                                .size(13.0),
                            );
                        } else if self.aim_paused {
                            status_text(ui, amber(), "Live checking paused after 15 minutes");
                            if let Some(at) = status_ms {
                                ui.label(
                                    RichText::new(format!("Last checked {}.", time_since(at)))
                                        .color(muted())
                                        .size(12.0),
                                );
                            }
                            ui.add_space(8.0);
                            if outlined_button(ui, "Keep checking").clicked() {
                                self.aim_paused = false;
                                self.aim_session_start = Some(Instant::now());
                            }
                        } else if !demo_mode
                            && (status_failed
                                || status_ms.is_none_or(|at| now_ms - at > AIM_STALE_MS))
                        {
                            status_text(ui, amber(), "Waiting for your dish");
                            let last = status_ms.map_or(String::new(), |at| {
                                format!(" The last reading was {}.", time_since(at))
                            });
                            ui.label(
                                RichText::new(format!(
                                    "Guidance comes back as soon as it answers.{last}"
                                ))
                                .color(muted())
                                .size(12.5),
                            );
                        } else if !aim_data.is_valid {
                            status_text(ui, amber(), "Working out direction...");
                            ui.label(
                                RichText::new(
                                    "Give the dish a moment to figure out which way it faces.",
                                )
                                .color(muted())
                                .size(12.5),
                            );
                        } else {
                            let (mut turn_color, mut turn_text) =
                                format_turn_guidance(aim_data.azimuth_error_deg);
                            let (tilt_color, tilt_text) = format_tilt_guidance(
                                aim_data.elevation_deg,
                                aim_data.lowest_good_elevation_deg,
                                aim_data.highest_good_elevation_deg,
                            );
                            if aim_data.is_aligned {
                                // Near straight up, direction hardly matters.
                                (turn_color, turn_text) = (good(), "Direction: Good".to_owned());
                                status_text(ui, good(), "Good — your dish is aimed well");
                            } else {
                                status_text(ui, amber(), "Your dish needs adjusting");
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
                                RichText::new(aim_target_words(&aim_data))
                                .color(muted())
                                .size(12.0),
                            );
                            ui.add_space(8.0);
                            if demo_mode {
                                ui.label(
                                    RichText::new("Demo mode — live 5-second checks are simulated.")
                                        .color(muted())
                                        .size(11.5),
                                );
                            } else {
                                ui.label(
                                    RichText::new(format!(
                                        "Last checked {}. Checking every 5 seconds while this step stays open (up to 15 minutes).",
                                        status_ms.map_or("just now".to_owned(), time_since)
                                    ))
                                    .color(muted())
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
                                muted(),
                            ),
                        };
                        status_text(ui, color, &summary);
                        ui.label(
                            RichText::new(
                                "A new spot needs several hours to build a reliable sky map.",
                            )
                            .color(muted())
                            .size(12.5),
                        );
                        ui.add_space(8.0);
                        ui.horizontal_wrapped(|ui| {
                            let asking = map_read == MapRead::Asking;
                            if ui
                                .add_enabled_ui(!asking, |ui| outlined_button(ui, "Refresh map"))
                                .inner
                                .clicked()
                                && !demo_mode
                                && let (Some(acct), Some(id)) = (account, dish_id)
                            {
                                acct.refresh_obstruction_map(id.to_owned());
                            }
                            if let Some(rem) = progress.sky_reminder_ms {
                                let hours_left =
                                    ((rem - now_ms) / 3_600_000.0)
                                        .max(0.0);
                                ui.label(
                                    RichText::new(format!(
                                        "Reminder set ({hours_left:.1} h left)"
                                    ))
                                    .color(good())
                                    .size(12.0),
                                );
                                if outlined_button(ui, "Clear reminder").clicked() {
                                    set_reminder = Some(None);
                                }
                            } else if outlined_button(ui, "Remind me in 6 hours").clicked() {
                                set_reminder = Some(Some(now_ms + SKY_REMINDER_DELAY_MS));
                            }
                        });
                        let (color, note) = match map_read {
                            MapRead::Idle => (muted(), ""),
                            MapRead::Asking => (muted(), "Asking your dish for its latest sky map…"),
                            MapRead::Done => (good(), "This is your dish's latest sky map."),
                            MapRead::Failed => (
                                amber(),
                                "Your dish didn't send a new sky map. Any map below is an earlier one.",
                            ),
                        };
                        if !demo_mode && !note.is_empty() {
                            ui.label(RichText::new(note).color(color).size(11.5));
                        }
                        let needs = match (recording_off, notif_on) {
                            _ if demo_mode => "",
                            (false, true) => "",
                            (true, true) => "The reminder needs background recording, which is off.",
                            (false, false) => "The reminder needs notifications, which are off.",
                            (true, false) => {
                                "The reminder needs background recording and notifications, which are off."
                            }
                        };
                        if !needs.is_empty() {
                            ui.horizontal_wrapped(|ui| {
                                ui.label(RichText::new(needs).color(amber()).size(11.5));
                                if ui.link(RichText::new("Open Settings").size(11.5)).clicked() {
                                    action = SetupAction::OpenSettings;
                                }
                            });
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
                                    ui.label(RichText::new(err.as_str()).color(muted()));
                                }
                            }
                        });
                    });
                }
                3 => {
                    card(ui, "Router and devices", |ui| {
                        if router_bypass {
                            status_text(ui, muted(), "Skipped — router is in bypass mode");
                            ui.label(
                                RichText::new(
                                    "Your Starlink router's WiFi and device list are turned off in bypass mode because your own router handles the network.",
                                )
                                .color(crate::look::text())
                                .size(13.0),
                            );
                        } else if !router_clients_read {
                            status_text(ui, muted(), "Open Network to load this");
                            ui.label(
                                RichText::new(
                                    "Uplook asks your router about its devices only while Network is open.",
                                )
                                .color(muted())
                                .size(12.5),
                            );
                            ui.add_space(8.0);
                            if outlined_button(ui, "Open Router settings").clicked() {
                                action = SetupAction::OpenRouterSettings;
                            }
                        } else {
                            status_text(ui, good(), "Your router is answering");
                            ui.label(
                                RichText::new(format!(
                                    "Connected devices: {device_count} · Mesh nodes: {mesh_count}"
                                ))
                                .color(crate::look::text())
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
                            .color(crate::look::text())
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
                            .color(muted())
                            .size(12.5),
                        );
                        ui.add_space(10.0);
                        if demo_mode {
                            status_text(ui, muted(), "Demo mode — settings are simulated");
                        } else {
                            let mut rec_on = !recording_off;
                            if ui
                                .checkbox(&mut rec_on, "Keep recording in the background")
                                .changed()
                                && let Some(dir) = self.folder.as_deref()
                            {
                                self.status_note = None;
                                if !rec_on {
                                    action = SetupAction::TurnOffRecording;
                                } else {
                                    self.status_note = Some(match autostart::turn_on(dir) {
                                        Ok(()) => {
                                            (good(), "Background recording turned on.".to_owned())
                                        }
                                        Err(err) => (critical(), err),
                                    });
                                }
                            }
                            if let Some(problem) = &self.recorder_problem {
                                ui.label(RichText::new(problem).color(critical()).size(12.0));
                            }
                            let mut want_notif = notif_on;
                            if ui
                                .checkbox(&mut want_notif, "Allow system notifications")
                                .changed()
                            {
                                action = SetupAction::SetNotifications(want_notif);
                            }
                            if let Some(problem) = notifications.problem() {
                                ui.label(RichText::new(problem).color(amber()).size(12.0));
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
                        let verdict = |step: usize, found: Verdict| {
                            if progress.skipped.contains(&step) && found != Verdict::Attention {
                                Verdict::Skipped
                            } else {
                                found
                            }
                        };
                        let check = |good: bool| {
                            if good {
                                Verdict::Good
                            } else {
                                Verdict::Attention
                            }
                        };

                        let dish = if !dish_reachable {
                            (Verdict::Attention, "Dish is offline or not answering.")
                        } else if !status.is_object() {
                            (Verdict::Unchecked, "Your dish hasn't answered yet.")
                        } else if problems.is_empty() {
                            (Verdict::Good, "Online with no serious alerts.")
                        } else {
                            (Verdict::Attention, "Dish reported alerts — check step 1.")
                        };
                        let aim = if self_aims {
                            (Verdict::Good, "Dish aims itself.")
                        } else if aim_data.desired_elevation_deg.is_none() || !aim_data.is_valid {
                            (Verdict::Unchecked, "Your dish hasn't reported its aim.")
                        } else if aim_data.is_aligned {
                            (Verdict::Good, "Pointed well.")
                        } else {
                            (Verdict::Attention, "Could use a small adjustment.")
                        };
                        let (sky_detail, sky_color) = match shown.map.as_deref() {
                            Some(map) => sky_blocked_summary(map, status),
                            None => ("No obstruction map yet.".to_owned(), muted()),
                        };
                        let sky = if sky_color == muted() {
                            Verdict::Unchecked
                        } else {
                            check(sky_color == good())
                        };
                        let devices = format!("{device_count} devices connected.");
                        let router = if router_bypass {
                            (Verdict::Skipped, "Bypass mode — your own router is in charge.")
                        } else if router_clients_read {
                            (Verdict::Good, devices.as_str())
                        } else {
                            (Verdict::Unchecked, "Open Network to load this.")
                        };
                        let speed = match &speedtest {
                            SpeedTestSummary::Done {
                                down_typical,
                                up_typical,
                                ..
                            } => {
                                let mbps = |rate: &Option<f64>| {
                                    rate.map_or("—".to_owned(), |rate| format!("{rate:.0}"))
                                };
                                (
                                    Verdict::Good,
                                    format!(
                                        "{} Mbps down, {} Mbps up.",
                                        mbps(down_typical),
                                        mbps(up_typical)
                                    ),
                                )
                            }
                            SpeedTestSummary::Running { .. } => {
                                (Verdict::Unchecked, "Running now.".to_owned())
                            }
                            SpeedTestSummary::Failed => (
                                Verdict::Attention,
                                "The last test didn't finish.".to_owned(),
                            ),
                            SpeedTestSummary::Idle => {
                                (Verdict::Unchecked, "Not run yet. This is optional.".to_owned())
                            }
                        };
                        let recording = if demo_mode {
                            (Verdict::Unchecked, "Off in demo mode.")
                        } else if recording_off {
                            (Verdict::Attention, "Off, so alerts and rules won't run.")
                        } else {
                            (Verdict::Good, "On.")
                        };
                        let notified = if demo_mode {
                            (Verdict::Unchecked, "Off in demo mode.")
                        } else if let Some(problem) = notifications.problem() {
                            (Verdict::Attention, problem)
                        } else if notif_on {
                            (Verdict::Good, "On.")
                        } else {
                            (Verdict::Unchecked, "Off. This is optional.")
                        };
                        for (title, found, detail, step) in [
                            ("Dish", dish.0, dish.1, 0),
                            ("Alignment", aim.0, aim.1, 1),
                            ("Sky view", sky, sky_detail.as_str(), 2),
                            ("Router and devices", router.0, router.1, 3),
                            ("Speed test", speed.0, speed.1.as_str(), 4),
                            ("Background recording", recording.0, recording.1, 5),
                            ("Notifications", notified.0, notified.1, 5),
                        ] {
                            if summary_row(ui, verdict(step, found), title, detail) {
                                go_step = Some(step);
                            }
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
        if dirty || set_reminder.is_some() {
            self.change(demo_mode, |file| {
                let saved = file.dishes.entry(dish_key.clone()).or_default();
                if dirty {
                    saved.step = progress.step;
                    saved.completed.clone_from(&progress.completed);
                    saved.skipped.clone_from(&progress.skipped);
                }
                if let Some(reminder) = set_reminder {
                    saved.sky_reminder_ms = reminder;
                }
            });
        }
        action
    }
}
