//! Dish settings page (Part 5A): snow melt, sleep schedule, and software updates.
//! Reads `dishGetConfig` once when opened, once per Refresh click, and once after each
//! user-initiated change. Never queues changes for later, keeps in-flight changes and
//! results when leaving the page, and shows "Saved" only when the follow-up check matches.

use crate::account::{
    AccountFeed, DishConfigChange, DishConfigReadOutcome, DishConfigWriteOutcome,
    MaintenanceAction, MaintenanceOutcome,
};
use crate::debug_data::build_debug_json;
use crate::feed::now_ms;
use crate::look::{
    amber, card, critical, fact, good, muted, outline, outlined_button, primary_button,
    status_text, surface, text, text_button, time_since,
};
use crate::router_settings_ui::show_debug_modal;
use eframe::egui::{self, CornerRadius, Margin, RichText, Stroke};
use serde_json::Value;
use std::sync::mpsc::{Receiver, channel};
use uplook_cloud::{SnowMeltMode, UPDATE_WINDOW_HOURS};
use uplook_recorder::dish_settings::{
    DishConfigState, PendingReboot, SleepStatus, canonical_update_window_hour, format_minutes_12h,
    format_minutes_24h, format_sleep_length, format_update_window, local_to_utc_minutes,
    parse_hhmm, sleep_status, utc_offset_minutes_at, utc_to_local_minutes,
};

#[derive(Clone)]
struct PendingConfirm {
    dish_id: String,
    dish_name: String,
    title: String,
    body: String,
    warning: Option<String>,
    change: DishConfigChange,
}

#[derive(Clone)]
struct PendingMaintenance {
    dish_id: String,
    dish_name: String,
    title: String,
    body: String,
    warning: Option<String>,
    confirm_label: String,
    action: MaintenanceAction,
    baseline_uptime_s: Option<f64>,
}

#[derive(Clone)]
enum Banner {
    Saved(String),
    Warning(String),
    Error(String),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DishWriteTarget {
    SnowMelt,
    Sleep,
    Updates,
}

#[derive(Default)]
pub struct DishSettingsPage {
    dish_id: Option<String>,
    dish_name: String,
    loaded: Option<(DishConfigState, f64)>,
    read_error: Option<String>,
    read_rx: Option<Receiver<DishConfigReadOutcome>>,
    write_rx: Option<Receiver<DishConfigWriteOutcome>>,
    write_dish_id: Option<String>,
    write_dish_name: Option<String>,
    write_change: Option<DishConfigChange>,
    write_target: Option<DishWriteTarget>,
    banner: Option<Banner>,
    banner_target: Option<DishWriteTarget>,
    banner_dish_id: Option<String>,
    banner_seen: bool,
    confirm: Option<PendingConfirm>,
    needs_initial_read: bool,

    // Part 5B maintenance & debug data preview
    maint_rx: Option<Receiver<MaintenanceOutcome>>,
    maint_dish_id: Option<String>,
    maint_dish_name: Option<String>,
    maint_confirm: Option<PendingMaintenance>,
    maint_banner: Option<Banner>,
    maint_banner_seen: bool,
    debug_preview: Option<String>,
    debug_copied: bool,

    // Editable form drafts (synced from `loaded` whenever a fresh read arrives).
    draft_snow_melt: Option<SnowMeltMode>,
    draft_sleep_enabled: bool,
    draft_sleep_start_local: String,
    draft_sleep_wake_local: String,
    draft_sleep_error: Option<String>,
    draft_update_hour: Option<u32>,
    draft_defer_updates: bool,
    demo_mode: bool,
}

impl DishSettingsPage {
    /// Called every time Dish settings is opened.
    /// Always triggers one fresh `dishGetConfig` (keeping current values visible while reading),
    /// clears an already-seen banner, and keeps any in-flight write or unseen result banner.
    pub fn on_open(&mut self, dish_id: Option<&str>, dish_name: &str) {
        if self.dish_id.as_deref() == dish_id {
            self.dish_name = dish_name.to_owned();
            if self.banner_seen && self.write_rx.is_none() {
                self.banner = None;
                self.banner_seen = false;
            }
            if self.maint_banner_seen && self.maint_rx.is_none() {
                self.maint_banner = None;
                self.maint_banner_seen = false;
            }
            if self.read_rx.is_none() && self.write_rx.is_none() {
                self.needs_initial_read = true;
            }
            return;
        }
        self.reset_for_dish(dish_id, dish_name);
        self.demo_mode = false;
        self.needs_initial_read = true;
    }

    pub fn seed_demo(
        &mut self,
        dish_id: &str,
        dish_name: &str,
        config: DishConfigState,
        read_ms: f64,
    ) {
        self.reset_for_dish(Some(dish_id), dish_name);
        self.sync_drafts(&config, read_ms);
        self.loaded = Some((config, read_ms));
        self.demo_mode = true;
        self.needs_initial_read = false;
    }

    fn reset_for_dish(&mut self, dish_id: Option<&str>, dish_name: &str) {
        self.dish_id = dish_id.map(str::to_owned);
        self.dish_name = dish_name.to_owned();
        self.loaded = None;
        self.read_error = None;
        self.read_rx = None;
        self.confirm = None;
        self.maint_confirm = None;
        self.debug_preview = None;
        self.debug_copied = false;
        self.draft_snow_melt = None;
        self.draft_sleep_enabled = false;
        self.draft_sleep_start_local.clear();
        self.draft_sleep_wake_local.clear();
        self.draft_sleep_error = None;
        self.draft_update_hour = None;
        self.draft_defer_updates = false;
        // Keep `write_rx`, `maint_rx`, and any result banners (which always name the dish)
        // visible across dish switches until the user leaves the page or starts another change.
    }

    /// Poll async reads and writes every frame (even when the user leaves this page).
    pub fn poll_background(&mut self) {
        if let Some(rx) = &self.read_rx
            && let Ok(outcome) = rx.try_recv()
        {
            self.read_rx = None;
            match outcome {
                DishConfigReadOutcome::Loaded {
                    dish_id: id,
                    config,
                    read_ms,
                } if self.dish_id.as_deref() == Some(id.as_str()) => {
                    self.read_error = None;
                    self.sync_drafts(&config, read_ms);
                    self.loaded = Some((config, read_ms));
                }
                DishConfigReadOutcome::Failed {
                    dish_id: id,
                    message,
                } if self.dish_id.as_deref() == Some(id.as_str()) => {
                    self.loaded = None;
                    self.read_error = Some(message);
                }
                DishConfigReadOutcome::SignedOut => {
                    self.loaded = None;
                    self.read_error = Some("Your Starlink login expired. Sign in again.".into());
                }
                _ => {}
            }
        }

        if let Some(rx) = &self.write_rx
            && let Ok(outcome) = rx.try_recv()
        {
            self.write_rx = None;
            let sent_id = self.write_dish_id.take();
            let sent_name = self.write_dish_name.take();
            self.banner_dish_id = sent_id;
            self.banner_target = self.write_target.take();
            let sent = self.write_change.take();
            self.banner_seen = false;
            let label = |id: &str| {
                sent_name
                    .as_deref()
                    .filter(|n| !n.is_empty())
                    .unwrap_or(id)
                    .to_owned()
            };
            match outcome {
                DishConfigWriteOutcome::Saved {
                    dish_id: id,
                    config,
                    read_ms,
                } => {
                    if self.dish_id.as_deref() == Some(id.as_str()) {
                        self.sync_saved(&config, read_ms, sent.as_ref());
                        self.loaded = Some((config, read_ms));
                    }
                    self.banner = Some(Banner::Saved(format!("{}: Saved", label(&id))));
                }
                DishConfigWriteOutcome::NoEffect {
                    dish_id: id,
                    config,
                    read_ms,
                    message,
                } => {
                    if self.dish_id.as_deref() == Some(id.as_str()) {
                        self.sync_saved(&config, read_ms, sent.as_ref());
                        self.loaded = Some((config, read_ms));
                    }
                    self.banner = Some(Banner::Warning(format!("{}: {message}", label(&id))));
                }
                DishConfigWriteOutcome::Unconfirmed {
                    dish_id: id,
                    read_back,
                    read_ms,
                    message,
                } => {
                    if self.dish_id.as_deref() == Some(id.as_str())
                        && let (Some(cfg), Some(ms)) = (read_back, read_ms)
                    {
                        self.sync_saved(&cfg, ms, sent.as_ref());
                        self.loaded = Some((cfg, ms));
                    }
                    self.banner = Some(Banner::Warning(format!("{}: {message}", label(&id))));
                }
                DishConfigWriteOutcome::Refused { dish_id, message } => {
                    self.banner = Some(Banner::Error(format!("{}: {message}", label(&dish_id))));
                }
                DishConfigWriteOutcome::DishSwitched => {
                    let who = sent_name.unwrap_or_else(|| "Previous dish".into());
                    self.banner = Some(Banner::Warning(format!(
                        "{who}: Cancelled because you switched dishes."
                    )));
                }
            }
        }

        if let Some(rx) = &self.maint_rx
            && let Ok(outcome) = rx.try_recv()
        {
            self.maint_rx = None;
            self.maint_dish_id = None;
            self.maint_dish_name = None;
            self.maint_banner_seen = false;
            self.maint_banner = Some(match outcome {
                MaintenanceOutcome::Sent {
                    dish_name, message, ..
                } => Banner::Saved(format!("{dish_name}: {message}")),
                MaintenanceOutcome::Unconfirmed {
                    dish_name, message, ..
                } => Banner::Warning(format!("{dish_name}: {message}")),
                MaintenanceOutcome::Refused {
                    dish_name, message, ..
                } => Banner::Error(format!("{dish_name}: {message}")),
                MaintenanceOutcome::Cancelled { dish_name, message } => {
                    Banner::Warning(format!("{dish_name}: {message}"))
                }
            });
        }
    }

    /// Show what the dish now has for the setting that was sent. Edits to the others stay.
    fn sync_saved(&mut self, cfg: &DishConfigState, at_ms: f64, sent: Option<&DishConfigChange>) {
        match sent {
            Some(DishConfigChange::SnowMelt(_)) => self.draft_snow_melt = Some(cfg.snow_melt()),
            Some(DishConfigChange::SleepSchedule { .. }) => self.sync_sleep(cfg, at_ms),
            Some(DishConfigChange::UpdateWindow(_)) => {
                self.draft_update_hour =
                    Some(canonical_update_window_hour(cfg.swupdate_reboot_hour));
            }
            Some(DishConfigChange::UpdateDeferral(_)) => {
                self.draft_defer_updates = cfg.swupdate_three_day_deferral_enabled;
            }
            None => self.sync_drafts(cfg, at_ms),
        }
    }

    fn sync_drafts(&mut self, cfg: &DishConfigState, at_ms: f64) {
        self.sync_sleep(cfg, at_ms);
        self.draft_snow_melt = Some(cfg.snow_melt());
        self.draft_update_hour = Some(canonical_update_window_hour(cfg.swupdate_reboot_hour));
        self.draft_defer_updates = cfg.swupdate_three_day_deferral_enabled;
    }

    fn sync_sleep(&mut self, cfg: &DishConfigState, at_ms: f64) {
        let offset = utc_offset_minutes_at(at_ms.floor() as i64);
        let local_start = utc_to_local_minutes(cfg.power_save_start_minutes, offset);
        let dur = if cfg.power_save_duration_minutes > 0 {
            cfg.power_save_duration_minutes
        } else {
            360
        };
        let local_wake = (local_start + dur) % 1440;
        self.draft_sleep_enabled = cfg.power_save_mode;
        self.draft_sleep_start_local = format_minutes_24h(local_start);
        self.draft_sleep_wake_local = format_minutes_24h(local_wake);
        self.draft_sleep_error = None;
    }

    fn queue_sleep_confirm(&mut self, current: &DishConfigState) {
        self.draft_sleep_error = None;
        let Some(local_start) = parse_hhmm(&self.draft_sleep_start_local) else {
            self.draft_sleep_error =
                Some("Enter a start time in 24-hour format (for example, 23:00).".into());
            return;
        };
        let Some(local_wake) = parse_hhmm(&self.draft_sleep_wake_local) else {
            self.draft_sleep_error =
                Some("Enter a wake time in 24-hour format (for example, 06:00).".into());
            return;
        };
        if local_start == local_wake {
            self.draft_sleep_error = Some("Start time and wake time can't be the same.".into());
            return;
        }
        let duration = (local_wake as i32 - local_start as i32).rem_euclid(1440) as u32;
        let offset = utc_offset_minutes_at(now_ms().floor() as i64);
        let new_start_utc = local_to_utc_minutes(local_start, offset);
        let enabled_opt = (self.draft_sleep_enabled != current.power_save_mode)
            .then_some(self.draft_sleep_enabled);
        let start_opt =
            (new_start_utc != current.power_save_start_minutes).then_some(new_start_utc);
        let dur_opt = (duration != current.power_save_duration_minutes).then_some(duration);
        if enabled_opt.is_none() && start_opt.is_none() && dur_opt.is_none() {
            self.draft_sleep_error = Some("No sleep schedule changes to save.".into());
            return;
        }
        let summary = if self.draft_sleep_enabled {
            format!(
                "Sleep from {} to {} ({}).",
                format_minutes_12h(local_start),
                format_minutes_12h(local_wake),
                format_sleep_length(duration),
            )
        } else {
            "Turn off the dish sleep schedule.".to_owned()
        };
        let warning = if self.draft_sleep_enabled {
            Some(
                "Internet is off during those hours. Times shift by an hour when the clocks change, until you save again."
                    .to_owned(),
            )
        } else {
            None
        };
        if let Some(dish_id) = self.dish_id.clone() {
            self.confirm = Some(PendingConfirm {
                dish_id,
                dish_name: self.dish_name.clone(),
                title: format!("Save sleep schedule for {}?", self.dish_name),
                body: summary,
                warning,
                change: DishConfigChange::SleepSchedule {
                    enabled: enabled_opt,
                    start_utc_minutes: start_opt,
                    duration_minutes: dur_opt,
                },
            });
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        signed_in: bool,
        login_expired: bool,
        dish_id: Option<&str>,
        dish_name: &str,
        asleep_info: Option<(&str, bool)>,
        dish_off_reason: Option<&str>,
        pending_reboot: Option<&PendingReboot>,
        dish_status: &Value,
        router_status: Option<&Value>,
        active_alerts: &[String],
        client_count: Option<usize>,
        account: Option<&AccountFeed>,
    ) {
        // Close confirmation and reset drafts if the selected dish changes.
        // If the login expired mid-session, keep the dish name and write banner visible so the
        // user sees that an in-flight change may have been applied.
        if login_expired && dish_id.is_none() {
            self.confirm = None;
            self.maint_confirm = None;
            self.read_rx = None;
        } else if self.dish_id.as_deref() != dish_id {
            self.reset_for_dish(dish_id, dish_name);
            self.needs_initial_read = true;
        } else if self.dish_name != dish_name {
            self.dish_name = dish_name.to_owned();
        }

        // Poll any in-flight read or write immediately.
        self.poll_background();

        let unavailable_reason = asleep_info.is_some() || dish_off_reason.is_some();

        // One `dishGetConfig` when opening the page (never polled).
        if self.needs_initial_read
            && signed_in
            && !login_expired
            && !unavailable_reason
            && self.write_rx.is_none()
            && let (Some(feed), Some(id)) = (account, dish_id)
        {
            self.needs_initial_read = false;
            let (tx, rx) = channel();
            self.read_rx = Some(rx);
            feed.read_dish_config(id.to_owned(), tx);
        }

        let controls_enabled = signed_in
            && !login_expired
            && !unavailable_reason
            && self.loaded.is_some()
            && self.write_rx.is_none()
            && self.read_rx.is_none();

        egui::ScrollArea::vertical()
            .id_salt("dish_settings_scroll")
            .show(ui, |ui| {
            // Dish header (Rule 6: show dish name on every page and confirmation).
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    RichText::new(format!("Dish settings — {}", self.dish_name))
                        .size(18.0)
                        .strong()
                        .color(text()),
                );
                if let Some(feed) = account
                    && let Some(id) = dish_id
                    && signed_in
                    && !login_expired
                    && !unavailable_reason
                    && self.read_rx.is_none()
                    && self.write_rx.is_none()
                    && outlined_button(ui, "Refresh").clicked()
                {
                    let (tx, rx) = channel();
                    self.read_rx = Some(rx);
                    feed.read_dish_config(id.to_owned(), tx);
                }
            });
            ui.add_space(6.0);

            if login_expired {
                status_text(
                    ui,
                    amber(),
                    "Your Starlink login expired. Sign in again to change dish settings.",
                );
                ui.add_space(10.0);
            } else if self.demo_mode {
                status_text(
                    ui,
                    amber(),
                    "Demo mode — showing sample dish settings. Changes are disabled because demo mode contacts nothing on the network.",
                );
                ui.add_space(10.0);
            } else if !signed_in {
                status_text(
                    ui,
                    muted(),
                    "Sign in to your Starlink account to view or change dish settings.",
                );
                ui.add_space(10.0);
            } else if let Some((wake_label, is_stale)) = asleep_info {
                let stale_note = if is_stale {
                    " Saved sleep schedule may be out of date."
                } else {
                    ""
                };
                status_text(
                    ui,
                    muted(),
                    &format!(
                        "Asleep until {wake_label}. Settings can be changed after it wakes.{stale_note}"
                    ),
                );
                ui.add_space(10.0);
            } else if let Some(why) = dish_off_reason {
                status_text(
                    ui,
                    amber(),
                    &format!(
                        "Settings are disabled: {why} Uplook never saves changes to send later."
                    ),
                );
                ui.add_space(10.0);
            } else if self.read_rx.is_some() {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(RichText::new("Reading current dish settings…").color(muted()));
                });
                ui.add_space(10.0);
            }

            let write_is_other_dish = self.write_rx.is_some()
                && self.write_dish_id.as_deref() != self.dish_id.as_deref();
            if write_is_other_dish {
                let who = self.write_dish_name.as_deref().unwrap_or("Previous dish");
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(
                        RichText::new(format!(
                            "Saving your change on {who}… Wait for it to finish before making another change."
                        ))
                        .color(muted()),
                    );
                });
                ui.add_space(10.0);
            }

            if let Some(err) = &self.read_error {
                status_text(
                    ui,
                    critical(),
                    &format!("Could not read dish settings ({err}). Showing Unknown."),
                );
                ui.add_space(10.0);
            }

            let banner_is_other_dish = self.banner.is_some()
                && self.banner_dish_id.as_deref() != self.dish_id.as_deref();
            if banner_is_other_dish && let Some(banner) = &self.banner {
                self.banner_seen = true;
                let (color, msg) = match banner {
                    Banner::Saved(m) => (good(), m.as_str()),
                    Banner::Warning(m) => (amber(), m.as_str()),
                    Banner::Error(m) => (critical(), m.as_str()),
                };
                status_text(ui, color, msg);
                ui.add_space(10.0);
            }

            // Snow melt
            card(ui, "Snow melt", |ui| {
                let current_label = self
                    .loaded
                    .as_ref()
                    .map(|(c, _)| c.snow_melt().label())
                    .unwrap_or("Unknown");
                fact(ui, "Current mode", current_label, text());
                ui.add_space(8.0);
                let mut selected = self.draft_snow_melt;
                ui.add_enabled_ui(controls_enabled, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing.x = 12.0;
                        for mode in [
                            SnowMeltMode::Auto,
                            SnowMeltMode::AlwaysOn,
                            SnowMeltMode::AlwaysOff,
                        ] {
                            let is_sel = selected == Some(mode);
                            if ui.radio(is_sel, mode.label()).clicked() {
                                selected = Some(mode);
                            }
                        }
                    });
                    self.draft_snow_melt = selected;
                    let changed = self
                        .loaded
                        .as_ref()
                        .zip(selected)
                        .is_some_and(|((c, _), m)| c.snow_melt() != m);
                    ui.add_space(8.0);
                    if ui
                        .add_enabled(
                            changed,
                            egui::Button::new(RichText::new("Save snow melt").size(12.5)),
                        )
                        .clicked()
                        && let (Some(mode), Some(id)) = (selected, self.dish_id.clone())
                    {
                        self.confirm = Some(PendingConfirm {
                            dish_id: id,
                            dish_name: self.dish_name.clone(),
                            title: format!("Change snow melt on {}?", self.dish_name),
                            body: format!("Set snow melt mode to {}.", mode.label()),
                            warning: None,
                            change: DishConfigChange::SnowMelt(mode),
                        });
                    }
                });
                render_dish_card_status(
                    ui,
                    DishWriteTarget::SnowMelt,
                    self.write_rx.is_some() && !write_is_other_dish,
                    self.write_target,
                    if banner_is_other_dish {
                        None
                    } else {
                        self.banner.as_ref()
                    },
                    self.banner_target,
                    &mut self.banner_seen,
                );
            });

            ui.add_space(12.0);

            // Sleep schedule
            card(ui, "Sleep schedule", |ui| {
                let now = now_ms();
                let offset = utc_offset_minutes_at(now.floor() as i64);
                let status_label = if let Some((wake_label, _)) = asleep_info {
                    format!("Asleep until {wake_label}")
                } else {
                    match &self.loaded {
                        None => "Unknown".to_owned(),
                        Some((cfg, _)) => match sleep_status(cfg, now) {
                            SleepStatus::Disabled => "Off".to_owned(),
                            SleepStatus::Asleep {
                                wake_local_label, ..
                            } => format!("Asleep until {wake_local_label}"),
                            SleepStatus::WakeGrace { .. } => "Waking up".to_owned(),
                            SleepStatus::Awake { .. } => {
                                let start_l =
                                    utc_to_local_minutes(cfg.power_save_start_minutes, offset);
                                let wake_l = (start_l + cfg.power_save_duration_minutes) % 1440;
                                format!(
                                    "On — {} to {} ({})",
                                    format_minutes_12h(start_l),
                                    format_minutes_12h(wake_l),
                                    format_sleep_length(cfg.power_save_duration_minutes)
                                )
                            }
                        },
                    }
                };
                fact(ui, "Current schedule", &status_label, text());
                if let Some((_, read_ms)) = &self.loaded {
                    let age_label = time_since(*read_ms);
                    let stale = now - *read_ms > uplook_recorder::dish_settings::STALE_CONFIG_MS;
                    let note = if stale {
                        format!("Last checked {age_label} — saved schedule may be out of date.")
                    } else {
                        format!("Last checked {age_label}. Background monitoring uses this saved schedule.")
                    };
                    ui.label(
                        RichText::new(note)
                            .color(if stale { amber() } else { muted() })
                            .size(12.0),
                    );
                }
                ui.add_space(4.0);
                ui.label(
                    RichText::new(
                        "Internet is off during sleep hours. Times shift by an hour when the clocks change, until you save again.",
                    )
                    .color(muted())
                    .size(12.0),
                );
                ui.add_space(8.0);
                ui.add_enabled_ui(controls_enabled, |ui| {
                    ui.checkbox(&mut self.draft_sleep_enabled, "Enable sleep schedule");
                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new("Start time (HH:MM)").color(muted()).size(12.5));
                        ui.add(
                            egui::TextEdit::singleline(&mut self.draft_sleep_start_local)
                                .desired_width(72.0),
                        );
                        ui.label(RichText::new("Wake time (HH:MM)").color(muted()).size(12.5));
                        ui.add(
                            egui::TextEdit::singleline(&mut self.draft_sleep_wake_local)
                                .desired_width(72.0),
                        );
                    });
                    if let (Some(start_l), Some(wake_l)) = (
                        parse_hhmm(&self.draft_sleep_start_local),
                        parse_hhmm(&self.draft_sleep_wake_local),
                    ) {
                        if start_l == wake_l {
                            ui.label(
                                RichText::new("Start time and wake time can't be the same.")
                                    .color(amber())
                                    .size(12.0),
                            );
                        } else {
                            let dur = (wake_l as i32 - start_l as i32).rem_euclid(1440) as u32;
                            ui.label(
                                RichText::new(format!(
                                    "Sleeps from {} to {} ({})",
                                    format_minutes_12h(start_l),
                                    format_minutes_12h(wake_l),
                                    format_sleep_length(dur),
                                ))
                                .color(muted())
                                .size(12.0),
                            );
                        }
                    }
                    if let Some(err) = &self.draft_sleep_error {
                        ui.label(RichText::new(err).color(critical()).size(12.0));
                    }
                    ui.add_space(8.0);
                    if outlined_button(ui, "Save sleep schedule").clicked()
                        && let Some((current, _)) = self.loaded.clone()
                    {
                        self.queue_sleep_confirm(&current);
                    }
                });
                render_dish_card_status(
                    ui,
                    DishWriteTarget::Sleep,
                    self.write_rx.is_some() && !write_is_other_dish,
                    self.write_target,
                    if banner_is_other_dish {
                        None
                    } else {
                        self.banner.as_ref()
                    },
                    self.banner_target,
                    &mut self.banner_seen,
                );
            });

            ui.add_space(12.0);

            // Software updates
            card(ui, "Software updates", |ui| {
                let win_label = self
                    .loaded
                    .as_ref()
                    .map(|(c, _)| format_update_window(c.swupdate_reboot_hour))
                    .unwrap_or_else(|| "Unknown".into());
                let defer_label = self
                    .loaded
                    .as_ref()
                    .map(|(c, _)| {
                        if c.swupdate_three_day_deferral_enabled {
                            "Deferred for 3 days"
                        } else {
                            "Automatic"
                        }
                    })
                    .unwrap_or("Unknown");
                fact(ui, "Update window", &win_label, text());
                fact(ui, "Updates", defer_label, text());
                ui.add_space(8.0);
                ui.add_enabled_ui(controls_enabled, |ui| {
                    ui.label(
                        RichText::new("Preferred six-hour update window:")
                            .color(muted())
                            .size(12.5),
                    );
                    let mut chosen = self.draft_update_hour;
                    for hour in UPDATE_WINDOW_HOURS {
                        if ui
                            .radio(chosen == Some(hour), format_update_window(hour))
                            .clicked()
                        {
                            chosen = Some(hour);
                        }
                    }
                    self.draft_update_hour = chosen;
                    let win_changed = self
                        .loaded
                        .as_ref()
                        .zip(chosen)
                        .is_some_and(|((c, _), h)| {
                            canonical_update_window_hour(c.swupdate_reboot_hour) != h
                        });
                    ui.add_space(6.0);
                    if ui
                        .add_enabled(
                            win_changed,
                            egui::Button::new(RichText::new("Save update window").size(12.5)),
                        )
                        .clicked()
                        && let (Some(hour), Some(id)) = (chosen, self.dish_id.clone())
                    {
                        self.confirm = Some(PendingConfirm {
                            dish_id: id,
                            dish_name: self.dish_name.clone(),
                            title: format!("Change update window on {}?", self.dish_name),
                            body: format!("Set update window to {}.", format_update_window(hour)),
                            warning: None,
                            change: DishConfigChange::UpdateWindow(hour),
                        });
                    }

                    ui.add_space(12.0);
                    ui.checkbox(&mut self.draft_defer_updates, "Defer updates for 3 days");
                    let defer_changed = self.loaded.as_ref().is_some_and(|(c, _)| {
                        c.swupdate_three_day_deferral_enabled != self.draft_defer_updates
                    });
                    ui.add_space(6.0);
                    if ui
                        .add_enabled(
                            defer_changed,
                            egui::Button::new(RichText::new("Save update deferral").size(12.5)),
                        )
                        .clicked()
                        && let Some(id) = self.dish_id.clone()
                    {
                        let on = self.draft_defer_updates;
                        self.confirm = Some(PendingConfirm {
                            dish_id: id,
                            dish_name: self.dish_name.clone(),
                            title: format!("Change update deferral on {}?", self.dish_name),
                            body: if on {
                                "Defer automatic software updates for 3 days.".into()
                            } else {
                                "Resume automatic software updates.".into()
                            },
                            warning: None,
                            change: DishConfigChange::UpdateDeferral(on),
                        });
                    }
                });
                render_dish_card_status(
                    ui,
                    DishWriteTarget::Updates,
                    self.write_rx.is_some() && !write_is_other_dish,
                    self.write_target,
                    if banner_is_other_dish {
                        None
                    } else {
                        self.banner.as_ref()
                    },
                    self.banner_target,
                    &mut self.banner_seen,
                );
            });

            ui.add_space(20.0);

            // Maintenance at the bottom, away from everyday settings.
            card(ui, "Maintenance", |ui| {
                if let Some(reboot) = pending_reboot {
                    status_text(
                        ui,
                        muted(),
                        &format!(
                            "Restarting — started {}. Checking as readings arrive.",
                            time_since(reboot.started_ms)
                        ),
                    );
                    ui.add_space(6.0);
                }
                if self.maint_rx.is_some() {
                    let msg = match (self.maint_dish_id.as_deref(), self.maint_dish_name.as_deref()) {
                        (Some(id), Some(name)) if Some(id) != self.dish_id.as_deref() => {
                            format!("Sending maintenance command for {name}…")
                        }
                        _ => "Sending maintenance command…".to_owned(),
                    };
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(RichText::new(msg).color(muted()));
                    });
                    ui.add_space(6.0);
                }
                if let Some(banner) = &self.maint_banner {
                    self.maint_banner_seen = true;
                    let (color, msg) = match banner {
                        Banner::Saved(m) => (good(), m.as_str()),
                        Banner::Warning(m) => (amber(), m.as_str()),
                        Banner::Error(m) => (critical(), m.as_str()),
                    };
                    status_text(ui, color, msg);
                    ui.add_space(6.0);
                }

                let has_motors = dish_has_motors(dish_status);
                let baseline_uptime = uplook_cloud::number(&dish_status["deviceState"]["uptimeS"]);
                let can_act = signed_in
                    && !login_expired
                    && !unavailable_reason
                    && dish_id.is_some()
                    && self.maint_rx.is_none();

                ui.label(
                    RichText::new(
                        "These actions can interrupt internet service. Copy debug data uses only \
                         information already in memory and leaves out personal details.",
                    )
                    .color(muted())
                    .size(12.5),
                );
                if has_motors {
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new("To stow or unstow this dish, use the Starlink app.")
                            .color(muted())
                            .size(12.5),
                    );
                }
                ui.add_space(10.0);
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 10.0;
                    ui.add_enabled_ui(can_act, |ui| {
                        if outlined_button(ui, "Reboot dish").clicked()
                            && let Some(id) = self.dish_id.clone()
                        {
                            self.maint_confirm = Some(build_maint_confirm(
                                id,
                                self.dish_name.clone(),
                                MaintenanceAction::RebootDish,
                                baseline_uptime,
                            ));
                        }
                        if outlined_button(ui, "Reset obstruction map").clicked()
                            && let Some(id) = self.dish_id.clone()
                        {
                            self.maint_confirm = Some(build_maint_confirm(
                                id,
                                self.dish_name.clone(),
                                MaintenanceAction::ClearObstructionMap,
                                None,
                            ));
                        }
                    });
                    if outlined_button(ui, "Copy debug data").clicked() {
                        let cfg = self.loaded.as_ref().map(|(c, _)| c);
                        self.debug_copied = false;
                        self.debug_preview = Some(build_debug_json(
                            dish_status,
                            cfg,
                            router_status,
                            active_alerts,
                            client_count,
                        ));
                    }
                });
            });
        });

        // Confirmation modal (Rule 6: close if dish changes).
        if let Some(pending) = self.confirm.clone() {
            if self.dish_id.as_deref() != Some(pending.dish_id.as_str()) {
                self.confirm = None;
                return;
            }
            let mut close = false;
            let modal = egui::Modal::new(egui::Id::unique("confirm_dish_setting"))
                .frame(
                    egui::Frame::new()
                        .fill(surface())
                        .stroke(Stroke::new(1.0, outline().gamma_multiply(0.7)))
                        .corner_radius(CornerRadius::same(18))
                        .inner_margin(Margin::same(20)),
                )
                .show(ui.ctx(), |ui| {
                    ui.set_width(420.0);
                    ui.label(
                        RichText::new(&pending.title)
                            .size(17.0)
                            .strong()
                            .color(text()),
                    );
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new(format!("Dish: {}", pending.dish_name))
                            .size(12.5)
                            .color(muted()),
                    );
                    ui.add_space(8.0);
                    ui.label(RichText::new(&pending.body).color(text()).size(13.0));
                    if let Some(warn) = &pending.warning {
                        ui.add_space(8.0);
                        ui.label(RichText::new(warn).color(amber()).size(12.5));
                    }
                    ui.add_space(16.0);
                    ui.horizontal(|ui| {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.spacing_mut().item_spacing.x = 10.0;
                            if primary_button(ui, "Confirm").clicked()
                                && self.write_rx.is_none()
                                && let Some(feed) = account
                            {
                                self.banner = None;
                                self.banner_target = None;
                                self.banner_dish_id = None;
                                let (tx, rx) = channel();
                                self.write_dish_id = Some(pending.dish_id.clone());
                                self.write_dish_name = Some(pending.dish_name.clone());
                                self.write_target = Some(match pending.change {
                                    DishConfigChange::SnowMelt(_) => DishWriteTarget::SnowMelt,
                                    DishConfigChange::SleepSchedule { .. } => {
                                        DishWriteTarget::Sleep
                                    }
                                    DishConfigChange::UpdateWindow(_)
                                    | DishConfigChange::UpdateDeferral(_) => {
                                        DishWriteTarget::Updates
                                    }
                                });
                                self.write_change = Some(pending.change.clone());
                                self.write_rx = Some(rx);
                                feed.write_dish_config(
                                    pending.dish_id.clone(),
                                    pending.change.clone(),
                                    tx,
                                );
                                close = true;
                            }
                            if text_button(ui, "Cancel").clicked() {
                                close = true;
                            }
                        });
                    });
                });
            if close || modal.should_close() {
                self.confirm = None;
            }
        }

        // Maintenance confirmation modal (Rule 6: close if dish changes).
        if let Some(pending) = self.maint_confirm.clone() {
            if self.dish_id.as_deref() != Some(pending.dish_id.as_str()) {
                self.maint_confirm = None;
                return;
            }
            let mut close = false;
            let modal = egui::Modal::new(egui::Id::unique("confirm_dish_maintenance"))
                .frame(
                    egui::Frame::new()
                        .fill(surface())
                        .stroke(Stroke::new(1.0, outline().gamma_multiply(0.7)))
                        .corner_radius(CornerRadius::same(18))
                        .inner_margin(Margin::same(20)),
                )
                .show(ui.ctx(), |ui| {
                    ui.set_width(420.0);
                    ui.label(
                        RichText::new(&pending.title)
                            .size(17.0)
                            .strong()
                            .color(text()),
                    );
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new(format!("Dish: {}", pending.dish_name))
                            .size(12.5)
                            .color(muted()),
                    );
                    ui.add_space(8.0);
                    ui.label(RichText::new(&pending.body).color(text()).size(13.0));
                    if let Some(warn) = &pending.warning {
                        ui.add_space(8.0);
                        ui.label(RichText::new(warn).color(amber()).size(12.5));
                    }
                    ui.add_space(16.0);
                    ui.horizontal(|ui| {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.spacing_mut().item_spacing.x = 10.0;
                            if primary_button(ui, &pending.confirm_label).clicked()
                                && self.maint_rx.is_none()
                            {
                                if let Some(feed) = account {
                                    self.maint_banner = None;
                                    self.maint_banner_seen = false;
                                    let (tx, rx) = channel();
                                    self.maint_dish_id = Some(pending.dish_id.clone());
                                    self.maint_dish_name = Some(pending.dish_name.clone());
                                    self.maint_rx = Some(rx);
                                    feed.run_maintenance(
                                        pending.dish_id.clone(),
                                        pending.dish_name.clone(),
                                        pending.action.clone(),
                                        pending.baseline_uptime_s,
                                        tx,
                                    );
                                } else if login_expired {
                                    self.maint_banner_seen = false;
                                    self.maint_banner = Some(Banner::Error(format!(
                                        "{}: Your Starlink login expired. Nothing was sent. Sign in again.",
                                        pending.dish_name
                                    )));
                                }
                                close = true;
                            }
                            if text_button(ui, "Cancel").clicked() {
                                close = true;
                            }
                        });
                    });
                });
            if close || modal.should_close() {
                self.maint_confirm = None;
            }
        }

        show_debug_modal(ui, &mut self.debug_preview, &mut self.debug_copied);
    }
}

/// True when the dish explicitly reports motors (`HAS_ACTUATORS_YES`).
pub fn dish_has_motors(status: &Value) -> bool {
    match status.get("hasActuators") {
        Some(Value::String(s)) => s == "HAS_ACTUATORS_YES",
        Some(Value::Number(n)) => n.as_u64() == Some(1),
        _ => false,
    }
}

fn build_maint_confirm(
    dish_id: String,
    dish_name: String,
    action: MaintenanceAction,
    baseline_uptime_s: Option<f64>,
) -> PendingMaintenance {
    let (title, body, warning, confirm_label) = match &action {
        MaintenanceAction::RebootDish => (
            format!("Reboot {dish_name}?"),
            "Internet stops for about 2 to 3 minutes while the dish restarts.".into(),
            Some("Uplook will not send an offline alert unless it is still offline after 10 minutes.".into()),
            "Reboot dish".into(),
        ),
        MaintenanceAction::ClearObstructionMap => (
            format!("Reset obstruction map for {dish_name}?"),
            "Clears the saved sky map. Internet stays up, and the dish takes several hours to rebuild the map.".into(),
            None,
            "Reset map".into(),
        ),
        MaintenanceAction::RebootRouter { .. } => (
            format!("Reboot router for {dish_name}?"),
            "WiFi and wired internet stop for about 1 to 2 minutes while the router restarts.".into(),
            None,
            "Reboot router".into(),
        ),
    };
    PendingMaintenance {
        dish_id,
        dish_name,
        title,
        body,
        warning,
        confirm_label,
        action,
        baseline_uptime_s,
    }
}

fn render_dish_card_status(
    ui: &mut egui::Ui,
    target: DishWriteTarget,
    saving_same_dish: bool,
    write_target: Option<DishWriteTarget>,
    banner: Option<&Banner>,
    banner_target: Option<DishWriteTarget>,
    banner_seen: &mut bool,
) {
    if saving_same_dish && write_target == Some(target) {
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label(
                RichText::new(
                    "Saving your change… Wait for it to finish before making another change.",
                )
                .color(muted()),
            );
        });
    }
    if banner_target == Some(target)
        && let Some(banner) = banner
    {
        *banner_seen = true;
        let (color, msg) = match banner {
            Banner::Saved(m) => (good(), m.as_str()),
            Banner::Warning(m) => (amber(), m.as_str()),
            Banner::Error(m) => (critical(), m.as_str()),
        };
        ui.add_space(8.0);
        status_text(ui, color, msg);
    }
}
