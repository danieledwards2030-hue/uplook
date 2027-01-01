//! The router, what is connected to it, and how much each device uses.

use crate::account::{AccountFeed, DeviceWriteOutcome, PauseSafety, Router};
use crate::charts::{Chart, Range, Reduce};
use crate::device_prefs::{
    DevicePrefs, HOST_CLEAR_LABEL, HOST_LONG_LABEL, HOST_SHORT_LABEL, HOST_THIS_LOWER,
    detect_host_identity, host_key_set, resolve_joined_key,
};
use crate::devices::{band, first, kind, maker, name};
use crate::events::{alerts, local, row as event_row};
use crate::look::{
    amber, card, chip, critical, duration, fact, good, muted, outline, outlined_button,
    primary_button, status_text, surface, surface_alt, text, text_button, time_since,
};
use crate::overview::{DOWNLOAD, UPLOAD};
use eframe::egui::{self, Color32, CornerRadius, Margin, RichText, Sense, Stroke};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, channel};
use uplook_cloud::{LIST_UNREADABLE, MAX_DEVICE_NAME_CHARS, SavedRouterConfigs, number};
use uplook_core::alert_definitions::AlertSource;
use uplook_core::client_rates::{throughput_mbps, usage_key};
use uplook_core::client_totals::ClientTotal;
use uplook_core::host_identity::HostNetworkIdentity;
use uplook_recorder::is_device;

/// Devices are read about every fifteen seconds. Longer than two misses is a gap.
const GAP_MS: f64 = 50_000.0;
/// Background chatter makes a device look idle for a few seconds at a time.
const IDLE_AFTER_S: f64 = 30.0;
/// Where each column of the list starts, as a share of its width.
const COLUMNS: [f32; 7] = [0.0, 0.32, 0.49, 0.59, 0.68, 0.80, 1.0];

struct PendingPause {
    dish_id: Option<String>,
    client_key: String,
    client_id: u64,
    display_name: String,
    shared_name_with_host: Option<String>,
    live: Value,
}

struct EmptyConfirm {
    dish_id: Option<String>,
    message: String,
    paused: Option<bool>,
    new_name: Option<String>,
    live: Value,
}

struct MissingConfirm {
    dish_id: Option<String>,
    message: String,
    missing: Vec<String>,
    client_id: u64,
    paused: Option<bool>,
    new_name: Option<String>,
    live: Value,
}

#[derive(Clone)]
struct WriteBanner {
    is_warning: bool,
    message: String,
    detail: Option<String>,
}

pub struct Network {
    /// The device opened, by the key its use is kept under.
    opened: Option<String>,
    /// Per-dish host override and joined record pairs.
    prefs: DevicePrefs,
    prefs_folder: Option<PathBuf>,
    auto_host: HostNetworkIdentity,
    /// Pending manual pause waiting for user confirmation.
    confirm_pause: Option<PendingPause>,
    /// One-time prompt when a router returns no `clientConfigs` and nothing is expected.
    confirm_empty: Option<EmptyConfirm>,
    /// Pending confirmation when the router's saved list is missing expected devices.
    confirm_missing: Option<MissingConfirm>,
    /// Write request currently in flight, and the dish it was sent for.
    in_flight: Option<Receiver<DeviceWriteOutcome>>,
    in_flight_dish: Option<String>,
    in_flight_dish_label: Option<String>,
    /// Status of the most recent write attempt.
    write_banner: Option<WriteBanner>,
    /// Inline rename buffer for the opened device.
    rename_for: Option<String>,
    rename_draft: String,
    /// Target key picked in the "Join with another record" dropdown.
    join_pick: Option<String>,
    /// Keep `in_flight` safe across dish switches.
    active_dish: Option<String>,
    active_dish_label: Option<String>,
    /// Whether the Rules view is selected instead of Connected devices.
    show_rules: bool,
    /// Network rules panel (items 1, 3, 9–15).
    rules_panel: crate::rules_ui::RulesPanel,
    /// Per-dish new-device and watched-device notification state.
    device_notify: uplook_recorder::device_notify::DeviceNotifyFile,
    demo_notify_seeded: bool,
    device_notify_loaded_ms: Option<f64>,
    focus_rename: bool,
    open_settings: bool,
    speed_history_hours: u64,
    speed_history_cache: Option<SpeedHistoryCache>,
    speed_history_rx: Option<Receiver<SpeedHistoryCache>>,
    speed_history_loading: Option<(String, String, u64)>,
    daily_usage_days: usize,
    device_extra_cache: Option<DeviceExtraCache>,
    device_extra_rx: Option<Receiver<DeviceExtraCache>>,
    device_extra_loading: Option<(String, String, usize)>,
    pub device_filter: String,
    pub focus_device_filter: bool,
}

struct SpeedHistoryCache {
    dish: String,
    client_key: String,
    hours: u64,
    loaded_ms: f64,
    points: Vec<uplook_recorder::ClientSpeedPoint>,
}

struct DeviceExtraCache {
    dish: String,
    client_key: String,
    days: usize,
    loaded_ms: f64,
    daily: Vec<uplook_recorder::ClientDailyUsage>,
    rule_log: Vec<uplook_recorder::RuleLogEntry>,
}

/// Say why device alerts would not arrive. True when the user wants to go to Settings.
fn device_alert_warning(ui: &mut egui::Ui, recording_off: bool, notifications_off: bool) -> bool {
    let missing = match (recording_off, notifications_off) {
        (false, false) => return false,
        (true, false) => "Background recording is off, so device alerts won't arrive.",
        (false, true) => "Notifications are off, so device alerts won't arrive.",
        (true, true) => {
            "Background recording and notifications are off, so device alerts won't arrive."
        }
    };
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new(missing).color(amber()).size(11.5));
        ui.link(RichText::new("Open Settings").size(11.5)).clicked()
    })
    .inner
}

impl Network {
    /// Reload device preferences and notification settings and drop cached SQLite reads after a restore.
    pub fn reload_after_restore(&mut self) {
        self.prefs = DevicePrefs::load(self.prefs_folder.as_ref());
        self.device_notify = self
            .prefs_folder
            .as_deref()
            .map(uplook_recorder::device_notify::load)
            .unwrap_or_default();
        self.device_notify_loaded_ms = None;
        self.speed_history_cache = None;
        self.speed_history_rx = None;
        self.speed_history_loading = None;
        self.device_extra_cache = None;
        self.device_extra_rx = None;
        self.device_extra_loading = None;
        self.rules_panel = crate::rules_ui::RulesPanel::default();
    }
}

impl Default for Network {
    fn default() -> Self {
        let prefs_folder = uplook_recorder::folder().ok();
        let prefs = DevicePrefs::load(prefs_folder.as_ref());
        let device_notify = prefs_folder
            .as_deref()
            .map(uplook_recorder::device_notify::load)
            .unwrap_or_default();
        Self {
            opened: None,
            prefs,
            prefs_folder,
            auto_host: detect_host_identity(),
            confirm_pause: None,
            confirm_empty: None,
            confirm_missing: None,
            in_flight: None,
            in_flight_dish: None,
            in_flight_dish_label: None,
            write_banner: None,
            rename_for: None,
            rename_draft: String::new(),
            join_pick: None,
            active_dish: None,
            active_dish_label: None,
            show_rules: false,
            rules_panel: crate::rules_ui::RulesPanel::default(),
            device_notify,
            demo_notify_seeded: false,
            device_notify_loaded_ms: None,
            focus_rename: false,
            open_settings: false,
            speed_history_hours: 6,
            speed_history_cache: None,
            speed_history_rx: None,
            speed_history_loading: None,
            daily_usage_days: 7,
            device_extra_cache: None,
            device_extra_rx: None,
            device_extra_loading: None,
            device_filter: String::new(),
            focus_device_filter: false,
        }
    }
}

pub struct NetworkContext<'a> {
    pub account: Option<&'a AccountFeed>,
    pub dish_id: Option<&'a str>,
    pub dish_name: &'a str,
    pub router_id: Option<&'a str>,
    pub dish_reachable: bool,
    pub switching_dish: bool,
    pub login_expired: bool,
    pub fake_mode: bool,
    pub demo_mode: bool,
    pub notifications_off: bool,
}

pub fn key(client: &Value) -> String {
    usage_key(client["clientId"].as_u64(), client["macAddress"].as_str())
}

/// Download and upload, by the router's own average of the last fifteen seconds.
pub fn rates(client: &Value) -> (f64, f64) {
    (
        throughput_mbps(&client["rxStats"]),
        throughput_mbps(&client["txStats"]),
    )
}

fn bytes(count: f64) -> String {
    match count {
        ..1e6 => format!("{:.0} KB", count / 1e3),
        ..1e9 => format!("{:.0} MB", count / 1e6),
        ..1e12 => format!("{:.2} GB", count / 1e9),
        _ => format!("{:.2} TB", count / 1e12),
    }
}

fn signal(client: &Value) -> Option<(String, Color32)> {
    if client["iface"] == "ETH" {
        return Some(("wired".into(), good()));
    }
    let dbm = number(&client["signalStrength"]).filter(|dbm| *dbm != 0.0)?;
    let (word, color) = match dbm {
        _ if dbm > -55.0 => ("excellent", good()),
        _ if dbm > -67.0 => ("good", good()),
        _ if dbm > -75.0 => ("fair", amber()),
        _ => ("weak", critical()),
    };
    Some((format!("{word}, {dbm:.0} dBm"), color))
}

fn about(client: &Value) -> String {
    let made_by = client["macAddress"].as_str().and_then(maker);
    let parts: Vec<_> = [kind(name(client)), made_by]
        .into_iter()
        .flatten()
        .collect();
    if parts.is_empty() {
        "Unknown device".into()
    } else {
        parts.join(", ")
    }
}

/// Build display names that tell apart any two connected devices sharing the same name.
fn disambiguated_names(devices: &[&Value]) -> HashMap<String, String> {
    let mut by_name: HashMap<String, Vec<&Value>> = HashMap::new();
    for client in devices {
        by_name
            .entry(name(client).to_lowercase())
            .or_default()
            .push(client);
    }
    let mut out = HashMap::with_capacity(devices.len());
    for group in by_name.into_values() {
        if group.len() == 1 {
            let c = group[0];
            out.insert(key(c), name(c).to_owned());
            continue;
        }
        let ips: HashSet<&str> = group
            .iter()
            .filter_map(|c| c["ipAddress"].as_str().filter(|s| !s.is_empty()))
            .collect();
        let all_unique_ips = ips.len() == group.len();
        let mac_suffix = |c: &Value| -> Option<String> {
            let hex: String = c["macAddress"]
                .as_str()?
                .chars()
                .filter(char::is_ascii_hexdigit)
                .collect();
            (hex.len() >= 4).then(|| hex[hex.len() - 4..].to_uppercase())
        };
        let macs: HashSet<String> = group.iter().filter_map(|c| mac_suffix(c)).collect();
        let all_unique_macs = macs.len() == group.len();
        for c in group {
            let base = name(c);
            let label = if all_unique_ips && let Some(ip) = c["ipAddress"].as_str() {
                format!("{base} ({ip})")
            } else if all_unique_macs && let Some(suf) = mac_suffix(c) {
                format!("{base} (·{suf})")
            } else if let Some(cid) = c["clientId"].as_u64() {
                format!("{base} (#{cid})")
            } else {
                base.to_owned()
            };
            out.insert(key(c), label);
        }
    }
    out
}

impl Network {
    /// True once after the user clicked a link to Settings.
    pub fn take_open_settings(&mut self) -> bool {
        std::mem::take(&mut self.open_settings)
    }

    pub fn focus_filter(&mut self) {
        self.show_rules = false;
        self.opened = None;
        self.focus_device_filter = true;
    }

    pub fn is_on_device_list(&self) -> bool {
        !self.show_rules && self.opened.is_none()
    }

    /// Close device detail or Rules view if open. Returns true if something closed.
    pub fn close_inner_view(&mut self) -> bool {
        if self.opened.is_some() {
            self.opened = None;
            true
        } else if self.show_rules {
            self.show_rules = false;
            true
        } else {
            false
        }
    }

    pub fn use_temp_prefs_folder(&mut self, folder: Option<PathBuf>) {
        self.prefs_folder = folder;
        self.prefs = DevicePrefs::load(self.prefs_folder.as_ref());
    }

    fn save_prefs(&mut self) {
        if let Err(error) = self.prefs.save(self.prefs_folder.as_ref()) {
            self.write_banner = Some(WriteBanner {
                is_warning: true,
                message: "Couldn't save your choice. Check that this computer has free space, then try again.".into(),
                detail: Some(error),
            });
        }
    }

    pub fn trigger_pause_write(
        &mut self,
        account: &AccountFeed,
        dish_id: &str,
        router_id: &str,
        client: &Value,
        paused: bool,
    ) {
        self.trigger_pause_write_inner(account, dish_id, router_id, client, paused, false);
    }

    pub fn trigger_pause_write_inner(
        &mut self,
        account: &AccountFeed,
        dish_id: &str,
        router_id: &str,
        client: &Value,
        paused: bool,
        allow_missing: bool,
    ) {
        let Some(client_id) = client["clientId"].as_u64() else {
            self.write_banner = Some(WriteBanner {
                is_warning: true,
                message: "This device has no router ID, so it can't be changed right now.".into(),
                detail: None,
            });
            return;
        };
        if self.in_flight.is_some() {
            return;
        }
        if paused && self.prefs.is_unreadable() {
            self.confirm_pause = None;
            self.write_banner = Some(WriteBanner {
                is_warning: true,
                message: uplook_recorder::host::PREFS_UNREADABLE.into(),
                detail: None,
            });
            return;
        }
        // Refresh this computer's network identity immediately before sending a pause.
        self.auto_host = detect_host_identity();
        let dish_prefs = self.prefs.dish(dish_id);
        let live_clients = account.overview().router.clients.clone();
        let protected_keys = host_key_set(
            &live_clients,
            &self.auto_host,
            dish_prefs.host_client_key.as_deref(),
            &dish_prefs.joined,
        );
        let target_key = key(client);
        if paused && protected_keys.contains(&target_key) {
            self.confirm_pause = None;
            self.write_banner = Some(WriteBanner {
                is_warning: true,
                message: format!(
                    "Refused to pause {HOST_LONG_LABEL} — pausing yourself would disconnect Uplook."
                ),
                detail: None,
            });
            return;
        }
        let safety = PauseSafety {
            protected_keys,
            chosen_host: dish_prefs.host_client_key,
            joined: dish_prefs.joined,
            allow_missing,
        };
        let (tx, rx) = channel();
        self.confirm_pause = None;
        self.confirm_empty = None;
        self.confirm_missing = None;
        self.in_flight = Some(rx);
        self.in_flight_dish = Some(dish_id.to_owned());
        self.in_flight_dish_label = self.active_dish_label.clone();
        self.write_banner = None;
        account.set_device_paused(
            dish_id.to_owned(),
            router_id.to_owned(),
            client_id,
            paused,
            client.clone(),
            safety,
            tx,
        );
    }

    pub fn trigger_rename_write(
        &mut self,
        account: &AccountFeed,
        dish_id: &str,
        router_id: &str,
        client: &Value,
        new_name: &str,
    ) {
        self.trigger_rename_write_inner(account, dish_id, router_id, client, new_name, false);
    }

    pub fn trigger_rename_write_inner(
        &mut self,
        account: &AccountFeed,
        dish_id: &str,
        router_id: &str,
        client: &Value,
        new_name: &str,
        allow_missing: bool,
    ) {
        let trimmed = new_name.trim();
        if trimmed.is_empty() {
            self.write_banner = Some(WriteBanner {
                is_warning: true,
                message: "Enter a name first.".into(),
                detail: None,
            });
            return;
        }
        if trimmed.chars().count() > MAX_DEVICE_NAME_CHARS {
            self.write_banner = Some(WriteBanner {
                is_warning: true,
                message: format!(
                    "Device names must be {MAX_DEVICE_NAME_CHARS} characters or fewer."
                ),
                detail: None,
            });
            return;
        }
        let Some(client_id) = client["clientId"].as_u64() else {
            self.write_banner = Some(WriteBanner {
                is_warning: true,
                message: "This device has no router ID, so it can't be renamed right now.".into(),
                detail: None,
            });
            return;
        };
        if self.in_flight.is_some() {
            return;
        }
        let (tx, rx) = channel();
        self.confirm_pause = None;
        self.confirm_empty = None;
        self.confirm_missing = None;
        self.in_flight = Some(rx);
        self.in_flight_dish = Some(dish_id.to_owned());
        self.in_flight_dish_label = self.active_dish_label.clone();
        self.write_banner = None;
        account.rename_device(
            dish_id.to_owned(),
            router_id.to_owned(),
            client_id,
            trimmed.to_owned(),
            client.clone(),
            allow_missing,
            tx,
        );
    }

    pub fn sync_active_dish(&mut self, dish_id: Option<&str>, dish_name: &str) {
        if dish_id.is_some() && !dish_name.is_empty() {
            self.active_dish_label = Some(dish_name.to_owned());
        } else if dish_id.is_none() {
            self.active_dish_label = None;
        }
        let new_dish = dish_id.map(str::to_owned);
        if new_dish != self.active_dish {
            let switched_dish = self.active_dish.is_some() && new_dish.is_some();
            self.active_dish = new_dish;
            if switched_dish {
                self.opened = None;
                self.rename_for = None;
                self.join_pick = None;
            }
        }
    }

    pub fn poll_write(&mut self) {
        self.rules_panel.poll_release(self.prefs_folder.as_ref());
        let Some(rx) = &self.in_flight else {
            return;
        };
        if let Ok(outcome) = rx.try_recv() {
            let outcome_dish = self.in_flight_dish.take();
            let outcome_label = self.in_flight_dish_label.take();
            self.in_flight = None;
            let cross_dish = outcome_dish.is_some() && outcome_dish != self.active_dish;
            let label_msg = |msg: String| {
                if cross_dish {
                    let dish = outcome_label.as_deref().unwrap_or("Previous dish");
                    format!("{dish}: {msg}")
                } else {
                    msg
                }
            };
            match outcome {
                DeviceWriteOutcome::Confirmed { message } => {
                    self.write_banner = Some(WriteBanner {
                        is_warning: false,
                        message: label_msg(message),
                        detail: None,
                    });
                }
                DeviceWriteOutcome::ConfirmedWithWarning { message } => {
                    self.write_banner = Some(WriteBanner {
                        is_warning: true,
                        message: label_msg(message),
                        detail: None,
                    });
                }
                DeviceWriteOutcome::NeedsConfirmEmpty {
                    message,
                    client_id: _,
                    paused,
                    new_name,
                    live,
                } => {
                    if !cross_dish && outcome_dish.is_some() {
                        self.write_banner = None;
                        self.confirm_empty = Some(EmptyConfirm {
                            dish_id: outcome_dish,
                            message,
                            paused,
                            new_name,
                            live,
                        });
                    } else {
                        self.write_banner = Some(WriteBanner {
                            is_warning: true,
                            message: label_msg(message),
                            detail: None,
                        });
                    }
                }
                DeviceWriteOutcome::NeedsConfirmMissing {
                    message,
                    missing,
                    client_id,
                    paused,
                    new_name,
                    live,
                } => {
                    if !cross_dish && outcome_dish.is_some() {
                        // Show only the popup — never duplicate the same message in the banner.
                        self.write_banner = None;
                        self.confirm_missing = Some(MissingConfirm {
                            dish_id: outcome_dish,
                            message,
                            missing,
                            client_id,
                            paused,
                            new_name,
                            live,
                        });
                    } else {
                        self.write_banner = Some(WriteBanner {
                            is_warning: true,
                            message: label_msg(message),
                            detail: None,
                        });
                    }
                }
                DeviceWriteOutcome::NoEffect { message } => {
                    self.write_banner = Some(WriteBanner {
                        is_warning: true,
                        message: label_msg(message),
                        detail: None,
                    });
                }
                DeviceWriteOutcome::AlreadySet => {}
                DeviceWriteOutcome::Failed { message, detail }
                | DeviceWriteOutcome::Unreachable { message, detail }
                | DeviceWriteOutcome::Unconfirmed { message, detail } => {
                    self.write_banner = Some(WriteBanner {
                        is_warning: true,
                        message: label_msg(message),
                        detail,
                    });
                }
                DeviceWriteOutcome::SignedOut => {
                    self.write_banner = Some(WriteBanner {
                        is_warning: true,
                        message: label_msg(
                            "Your Starlink login expired. Sign in again to make changes.".into(),
                        ),
                        detail: None,
                    });
                }
            }
        }
    }

    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        router: &Router,
        main_router: &Result<String, String>,
        nctx: &NetworkContext<'_>,
    ) -> bool {
        let mut open_router_settings = false;
        let new_dish = nctx.dish_id.map(str::to_owned);
        if new_dish.is_none()
            || nctx.login_expired
            || nctx.switching_dish
            || new_dish != self.active_dish
        {
            self.confirm_pause = None;
            self.confirm_empty = None;
            self.confirm_missing = None;
        }
        if nctx.dish_id.is_some() && !nctx.dish_name.is_empty() {
            self.active_dish_label = Some(nctx.dish_name.to_owned());
        } else if nctx.dish_id.is_none() {
            self.active_dish_label = None;
        }
        if new_dish != self.active_dish {
            let switched_dish = self.active_dish.is_some() && new_dish.is_some();
            self.active_dish = new_dish;
            if switched_dish {
                self.opened = None;
                self.write_banner = None;
                self.rename_for = None;
                self.join_pick = None;
            }
        }
        self.poll_write();
        if self.in_flight.is_some() {
            ui.ctx().request_repaint_after_secs(0.15);
        }

        let is_bypass = main_router
            .as_ref()
            .err()
            .is_some_and(|msg| msg.to_ascii_lowercase().contains("bypass"));
        if is_bypass {
            egui::ScrollArea::vertical().show(ui, |ui| {
                card(ui, "Router is in bypass mode", |ui| {
                    ui.label(
                        RichText::new(
                            "Your Starlink router is passing traffic straight through to another \
                             router, so connected devices and Wi-Fi stats cannot be listed here.",
                        )
                        .color(text())
                        .size(13.0),
                    );
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new(
                            "Manage devices and Wi-Fi settings on your own router instead.",
                        )
                        .color(muted())
                        .size(12.5),
                    );
                });
            });
            return open_router_settings;
        }
        if let Some(problem) = &router.problem {
            ui.label(RichText::new(problem).color(critical()));
        }
        let Some(read_ms) = router.read_ms else {
            if router.problem.is_none() {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(RichText::new("Asking your router").color(muted()));
                });
            }
            return open_router_settings;
        };

        let dish_prefs = nctx.dish_id.map(|d| self.prefs.dish(d)).unwrap_or_default();
        let chosen_host = dish_prefs.host_client_key.as_deref();
        let live_devices: Vec<&Value> = router.clients.iter().filter(|c| is_device(c)).collect();
        let host_keys = host_key_set(
            &router.clients,
            &self.auto_host,
            chosen_host,
            &dish_prefs.joined,
        );
        let host_unknown = !live_devices.iter().any(|c| host_keys.contains(&key(c)));

        // Refresh device_notify state from disk occasionally (or seed once in Demo mode).
        if nctx.demo_mode {
            if !self.demo_notify_seeded
                && let Some(dish_id) = nctx.dish_id
            {
                let d = self
                    .device_notify
                    .dishes
                    .entry(dish_id.to_owned())
                    .or_default();
                d.baseline_taken = true;
                d.new_client_ids.insert(106); // Guest Phone
                d.watch_client_ids.insert(103); // Maya's Tablet
                d.present_client_ids.insert(103);
                self.demo_notify_seeded = true;
            }
        } else if let Some(dir) = self.prefs_folder.as_deref() {
            let now_ms = chrono::Utc::now().timestamp_millis() as f64;
            if self
                .device_notify_loaded_ms
                .is_none_or(|t| now_ms - t > 10_000.0)
            {
                self.device_notify = uplook_recorder::device_notify::load(dir);
                self.device_notify_loaded_ms = Some(now_ms);
            }
        }
        let dish_notify = nctx
            .dish_id
            .and_then(|d| self.device_notify.dishes.get(d))
            .cloned()
            .unwrap_or_default();
        let alerts_blocked = !nctx.demo_mode && nctx.notifications_off;
        let recording_off = !nctx.demo_mode
            && self
                .prefs_folder
                .as_deref()
                .is_some_and(uplook_recorder::autostart::is_off);

        let opened_client = self
            .opened
            .as_ref()
            .and_then(|opened| router.clients.iter().find(|client| key(client) == *opened));

        let mut pending_pause_modal: Option<PendingPause> = None;
        let mut pending_unpause: Option<Value> = None;
        let mut pending_rename: Option<(Value, String)> = None;
        let mut pending_set_host: Option<Option<String>> = None;
        let mut pending_join: Option<(String, String)> = None;
        let mut pending_undo_join: Option<String> = None;
        let mut pending_notify_new: Option<bool> = None;
        let mut pending_ack_new: Option<u64> = None;
        let mut pending_watch: Option<(u64, String, bool)> = None;
        let mut pending_open_rename: Option<String> = None;
        let can_write = nctx.account.is_some()
            && nctx.dish_id.is_some()
            && nctx.router_id.is_some()
            && nctx.dish_reachable
            && !nctx.switching_dish
            && !nctx.login_expired
            && self.in_flight.is_none();

        egui::ScrollArea::vertical().show(ui, |ui| {
            // Devices / Rules view toggle + link to Router settings
            ui.horizontal(|ui| {
                if ui
                    .selectable_label(!self.show_rules, RichText::new("Devices").size(13.0))
                    .clicked()
                {
                    self.show_rules = false;
                }
                if ui
                    .selectable_label(self.show_rules, RichText::new("Rules").size(13.0))
                    .clicked()
                {
                    self.show_rules = true;
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if outlined_button(ui, "Router settings").clicked() {
                        open_router_settings = true;
                    }
                });
            });
            ui.add_space(8.0);

            // Write feedback / offline notice
            if self.in_flight.is_some() {
                egui::Frame::new()
                    .fill(surface_alt())
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(Margin::symmetric(12, 8))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            ui.spinner();
                            let waiting_lock = nctx
                                .account
                                .is_some_and(|a| a.overview().write_waiting_lock);
                            let label = if waiting_lock {
                                "Waiting for a rule to finish"
                            } else {
                                "Saving to your router and confirming…"
                            };
                            ui.label(RichText::new(label).color(text()).size(12.5));
                        });
                    });
                ui.add_space(8.0);
            } else if let Some(banner) = &self.write_banner {
                let color = if banner.is_warning { amber() } else { good() };
                let mut dismiss = false;
                egui::Frame::new()
                    .fill(color.gamma_multiply(0.12))
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(Margin::symmetric(12, 8))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            let resp =
                                ui.label(RichText::new(&banner.message).color(color).size(12.5));
                            if let Some(detail) = &banner.detail {
                                resp.on_hover_text(detail);
                            }
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if text_button(ui, "Dismiss").clicked() {
                                        dismiss = true;
                                    }
                                },
                            );
                        });
                    });
                if dismiss {
                    self.write_banner = None;
                }
                ui.add_space(8.0);
            }

            if self.prefs.is_unreadable() {
                status_text(
                    ui,
                    amber(),
                    "Uplook can't read your saved device choices, so nothing can be paused.",
                );
                ui.label(
                    RichText::new(
                        "Start over keeps the damaged file and clears your choices. Then check that this computer is marked below, and redo any joined devices.",
                    )
                    .color(muted())
                    .size(12.0),
                );
                ui.add_space(4.0);
                if outlined_button(ui, "Start over").clicked() {
                    self.save_prefs();
                    if !nctx.demo_mode
                        && !nctx.fake_mode
                        && let Some(dir) = self.prefs_folder.as_deref()
                    {
                        uplook_recorder::rules::clear_all_host_prefs(dir);
                    }
                }
                ui.add_space(8.0);
            }

            if self.show_rules {
                let owned_clients: Vec<Value> = live_devices.iter().map(|c| (*c).clone()).collect();
                match self.rules_panel.show(
                    ui,
                    self.prefs_folder.as_ref(),
                    nctx.account,
                    nctx.dish_id,
                    nctx.router_id,
                    &owned_clients,
                    &host_keys,
                    nctx.dish_reachable,
                    nctx.switching_dish,
                    nctx.demo_mode,
                ) {
                    crate::rules_ui::RulesAction::None => {}
                    crate::rules_ui::RulesAction::PickHost => {
                        self.show_rules = false;
                    }
                }
                return;
            }

            if !nctx.dish_reachable && !nctx.login_expired {
                egui::Frame::new()
                    .fill(amber().gamma_multiply(0.12))
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(Margin::symmetric(12, 8))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.label(
                            RichText::new(
                                "Can't pause or rename devices right now — your dish isn't reachable. Nothing is saved to send later.",
                            )
                            .color(text())
                            .size(12.5),
                        );
                    });
                ui.add_space(8.0);
            }

            if let Some(client) = opened_client {
                if outlined_button(ui, "< Back to Network").clicked() {
                    self.opened = None;
                    self.rename_for = None;
                    self.join_pick = None;
                    return;
                }
                ui.add_space(10.0);
                let ck = key(client);
                let is_host = host_keys.contains(&ck);
                if self.rename_for.as_deref() != Some(ck.as_str()) {
                    self.rename_for = Some(ck.clone());
                    self.rename_draft = name(client).to_owned();
                }
                self.device_detail(
                    ui,
                    router,
                    client,
                    &dish_prefs.joined,
                    is_host,
                    &host_keys,
                    host_unknown,
                    can_write,
                    &dish_notify,
                    recording_off,
                    alerts_blocked,
                    &mut pending_pause_modal,
                    &mut pending_unpause,
                    &mut pending_rename,
                    &mut pending_set_host,
                    &mut pending_join,
                    &mut pending_undo_join,
                    &mut pending_ack_new,
                    &mut pending_watch,
                );
                return;
            }
            // It has left the network.
            self.opened = None;
            self.rename_for = None;

            if !live_devices.is_empty() && host_unknown {
                egui::Frame::new()
                    .fill(amber().gamma_multiply(0.12))
                    .corner_radius(CornerRadius::same(12))
                    .inner_margin(Margin::symmetric(14, 10))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.label(
                            RichText::new(format!(
                                "Pick which device is {HOST_THIS_LOWER} to enable pausing"
                            ))
                            .strong()
                            .color(amber())
                            .size(13.0),
                        );
                        ui.label(
                            RichText::new(format!(
                                "Uplook never pauses the computer it runs on. A Mac can use a private WiFi address that differs between dishes, so pick your computer below using the \"{HOST_SHORT_LABEL}\" button."
                            ))
                            .color(text())
                            .size(12.0),
                        );
                    });
                ui.add_space(10.0);
            }

            let devices = live_devices.clone();
            card(
                ui,
                &format!("Connected devices ({})", devices.len()),
                |ui| {
                    let source_note = if router.clients_from_status {
                        "From router status fallback."
                    } else {
                        "From router client list."
                    };
                    let read = format!(
                        "Read {}. Speeds are 15-second averages. {source_note}",
                        time_since(read_ms)
                    );
                    ui.label(RichText::new(read).color(muted()).size(12.5));
                    ui.add_space(6.0);
                    let mut notify_new = dish_notify.notify_new_devices;
                    if ui
                        .checkbox(&mut notify_new, "Tell me when a new device joins")
                        .changed()
                    {
                        pending_notify_new = Some(notify_new);
                    }
                    ui.label(
                        RichText::new(
                            "Alerts can be up to 5 minutes late and need background recording. A phone that changes its private address can look new — open it to join it to an existing device.",
                        )
                        .color(muted())
                        .size(11.5),
                    );
                    self.open_settings |= device_alert_warning(ui, recording_off, alerts_blocked);
                    ui.add_space(6.0);
                    if devices.is_empty() {
                        let others = router.clients.len();
                        let text = format!(
                            "Your router lists no devices, only {others} of its own mesh entries. \
                         That is right if nothing is using this Starlink's WiFi or cable now."
                        );
                        ui.label(RichText::new(text).color(amber()));
                        if !router.clients_diag.is_empty() {
                            ui.add_space(6.0);
                            egui::CollapsingHeader::new(
                                RichText::new("Details").color(muted()).size(11.5),
                            )
                            .id_salt("network_clients_diag")
                            .default_open(false)
                            .show(ui, |ui| {
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(&router.clients_diag)
                                            .color(muted())
                                            .monospace()
                                            .size(11.5),
                                    )
                                    .selectable(true),
                                );
                            });
                        }
                        return;
                    }
                    let total_devices = devices.len();
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        let resp = ui.add(
                            egui::TextEdit::singleline(&mut self.device_filter)
                                .desired_width((ui.available_width() - 80.0).clamp(160.0, 320.0))
                                .hint_text("Filter by name, IP, vendor, or status…"),
                        );
                        if self.focus_device_filter {
                            resp.request_focus();
                            self.focus_device_filter = false;
                        }
                        if !self.device_filter.is_empty() && outlined_button(ui, "Clear").clicked()
                        {
                            self.device_filter.clear();
                        }
                    });
                    let q = self.device_filter.trim().to_lowercase();
                    let filtered_devices: Vec<&Value> = if q.is_empty() {
                        devices
                    } else {
                        let dnames = disambiguated_names(&devices);
                        devices
                            .into_iter()
                            .filter(|c| {
                                let ck = key(c);
                                let disp = dnames
                                    .get(&ck)
                                    .map(String::as_str)
                                    .unwrap_or_else(|| name(c));
                                let raw = name(c);
                                let desc = about(c);
                                let ip = c["ipAddress"].as_str().unwrap_or("");
                                let mac = c["macAddress"].as_str().unwrap_or("");
                                let link = if c["iface"] == "ETH" {
                                    "ethernet wired eth"
                                } else {
                                    "wifi wireless"
                                };
                                let paused_s = if c["blocked"] == true { "paused" } else { "" };
                                let is_new = !host_keys.contains(&ck)
                                    && c["clientId"]
                                        .as_u64()
                                        .is_some_and(|id| dish_notify.new_client_ids.contains(&id));
                                let new_s = if is_new { "new" } else { "" };
                                disp.to_lowercase().contains(&q)
                                    || raw.to_lowercase().contains(&q)
                                    || desc.to_lowercase().contains(&q)
                                    || ip.to_lowercase().contains(&q)
                                    || mac.to_lowercase().contains(&q)
                                    || link.contains(&q)
                                    || paused_s.contains(&q)
                                    || new_s.contains(&q)
                            })
                            .collect()
                    };
                    if !q.is_empty() {
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new(if filtered_devices.is_empty() {
                                format!(
                                    "No devices match \"{}\".",
                                    self.device_filter.trim()
                                )
                            } else {
                                format!(
                                    "Showing {} of {total_devices} devices",
                                    filtered_devices.len()
                                )
                            })
                            .color(muted())
                            .size(11.5),
                        );
                    }
                    ui.add_space(6.0);
                    if !filtered_devices.is_empty() {
                        self.list(
                            ui,
                            router,
                            filtered_devices,
                            &dish_prefs.joined,
                            &host_keys,
                            host_unknown,
                            chosen_host,
                            can_write,
                            &dish_notify.new_client_ids,
                            &mut pending_pause_modal,
                            &mut pending_unpause,
                            &mut pending_set_host,
                            &mut pending_ack_new,
                            &mut pending_open_rename,
                        );
                    }
                },
            );
            ui.add_space(12.0);
            card(ui, "Router", |ui| about_router(ui, router));
            away(ui, router, &dish_prefs.joined);
            joined_card(ui, router, &dish_prefs.joined, &mut pending_undo_join);
            nodes(ui, router);
            ui.add_space(12.0);
            card(ui, "Router log", |ui| log(ui, router));
        });

        // Handle pending actions cleanly after borrow ends.
        if let Some(ck) = pending_open_rename {
            self.opened = Some(ck);
            self.focus_rename = true;
        }
        if !nctx.switching_dish
            && let Some(dish_id) = nctx.dish_id
        {
            if let Some(on) = pending_notify_new {
                let d = self
                    .device_notify
                    .dishes
                    .entry(dish_id.to_owned())
                    .or_default();
                d.notify_new_devices = on;
                if !nctx.demo_mode
                    && let Some(dir) = self.prefs_folder.as_deref()
                {
                    let _ = uplook_recorder::device_notify::set_notify_new(dir, dish_id, on);
                }
            }
            if let Some(cid) = pending_ack_new {
                if let Some(d) = self.device_notify.dishes.get_mut(dish_id) {
                    d.new_client_ids.remove(&cid);
                }
                if !nctx.demo_mode
                    && let Some(dir) = self.prefs_folder.as_deref()
                {
                    let _ = uplook_recorder::device_notify::acknowledge_new(dir, dish_id, cid);
                }
            }
            if let Some((cid, label, on)) = pending_watch {
                let d = self
                    .device_notify
                    .dishes
                    .entry(dish_id.to_owned())
                    .or_default();
                if on {
                    d.watch_client_ids.insert(cid);
                    d.present_client_ids.insert(cid);
                } else {
                    d.watch_client_ids.remove(&cid);
                    d.present_client_ids.remove(&cid);
                    d.missed_reads.remove(&cid);
                }
                if !nctx.demo_mode
                    && let Some(dir) = self.prefs_folder.as_deref()
                {
                    let _ = uplook_recorder::device_notify::set_watch_device(
                        dir, dish_id, cid, &label, true, on,
                    );
                }
            }
        }
        if !nctx.switching_dish
            && let Some(mut p) = pending_pause_modal
        {
            p.dish_id = nctx.dish_id.map(str::to_owned);
            self.confirm_pause = Some(p);
        }
        if !nctx.switching_dish
            && let Some(dish_id) = nctx.dish_id
        {
            if let Some(host_choice) = pending_set_host {
                let picked_host = host_choice.is_some();
                self.prefs.set_host(dish_id, host_choice);
                if !nctx.fake_mode || self.prefs_folder.is_some() {
                    self.save_prefs();
                    if !nctx.demo_mode
                        && !nctx.fake_mode
                        && let Some(dir) = self.prefs_folder.as_deref()
                    {
                        let dp = self.prefs.dish(dish_id);
                        uplook_recorder::rules::sync_host_prefs(
                            dir,
                            dish_id,
                            dp.host_client_key.as_deref(),
                            &dp.joined,
                        );
                        if picked_host {
                            uplook_recorder::rules::clear_subnet_recheck(dir, dish_id);
                        }
                    }
                }
            }
            if let Some((from_k, to_k)) = pending_join {
                if self.prefs.add_join(dish_id, from_k, to_k)
                    && (!nctx.fake_mode || self.prefs_folder.is_some())
                {
                    self.save_prefs();
                    if !nctx.demo_mode
                        && !nctx.fake_mode
                        && let Some(dir) = self.prefs_folder.as_deref()
                    {
                        let dp = self.prefs.dish(dish_id);
                        uplook_recorder::rules::sync_host_prefs(
                            dir,
                            dish_id,
                            dp.host_client_key.as_deref(),
                            &dp.joined,
                        );
                    }
                }
                self.join_pick = None;
            }
            if let Some(from_k) = pending_undo_join
                && self.prefs.undo_join(dish_id, &from_k)
                && (!nctx.fake_mode || self.prefs_folder.is_some())
            {
                self.save_prefs();
                if !nctx.demo_mode
                    && !nctx.fake_mode
                    && let Some(dir) = self.prefs_folder.as_deref()
                {
                    let dp = self.prefs.dish(dish_id);
                    uplook_recorder::rules::sync_host_prefs(
                        dir,
                        dish_id,
                        dp.host_client_key.as_deref(),
                        &dp.joined,
                    );
                }
            }
        }
        if !nctx.switching_dish
            && let (Some(account), Some(dish_id), Some(router_id)) =
                (nctx.account, nctx.dish_id, nctx.router_id)
        {
            if let Some(client) = pending_unpause {
                self.trigger_pause_write(account, dish_id, router_id, &client, false);
            }
            if let Some((client, new_name)) = pending_rename {
                if let Some(cid) = client["clientId"].as_u64() {
                    if let Some(d) = self.device_notify.dishes.get_mut(dish_id) {
                        d.new_client_ids.remove(&cid);
                    }
                    if !nctx.demo_mode
                        && let Some(dir) = self.prefs_folder.as_deref()
                    {
                        let _ = uplook_recorder::device_notify::acknowledge_new(dir, dish_id, cid);
                    }
                }
                self.trigger_rename_write(account, dish_id, router_id, &client, &new_name);
            }
        }

        // Manual pause confirmation modal
        let mut confirmed_pause: Option<PendingPause> = None;
        let mut close_confirm = false;
        if let Some(pending) = &self.confirm_pause {
            let modal = egui::Modal::new(egui::Id::unique("confirm_pause_device"))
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
                        RichText::new(format!("Pause {}?", pending.display_name))
                            .size(18.0)
                            .strong()
                            .color(text()),
                    );
                    ui.add_space(8.0);
                    ui.label(
                        RichText::new(format!(
                            "This stops {} from accessing the internet through this Starlink until you unpause it.",
                            pending.display_name
                        ))
                        .color(text())
                        .size(13.0),
                    );
                    if let Some(shared) = &pending.shared_name_with_host {
                        ui.add_space(10.0);
                        egui::Frame::new()
                            .fill(amber().gamma_multiply(0.14))
                            .stroke(Stroke::new(1.0, amber().gamma_multiply(0.5)))
                            .corner_radius(CornerRadius::same(10))
                            .inner_margin(Margin::symmetric(10, 8))
                            .show(ui, |ui| {
                                ui.label(
                                    RichText::new(format!(
                                        "Another device on this network shares the name \"{shared}\", and it may be {HOST_THIS_LOWER}. Check that {} is the right device before pausing.",
                                        pending.display_name
                                    ))
                                    .color(amber())
                                    .size(12.0),
                                );
                            });
                    }
                    ui.add_space(16.0);
                    let pause_label = if pending.shared_name_with_host.is_some() {
                        "Yes, pause this one"
                    } else {
                        "Pause"
                    };
                    ui.horizontal(|ui| {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.spacing_mut().item_spacing.x = 10.0;
                            if ui
                                .add(
                                    egui::Button::new(
                                        RichText::new(pause_label)
                                            .size(12.5)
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
                                confirmed_pause = Some(PendingPause {
                                    dish_id: pending.dish_id.clone(),
                                    client_key: pending.client_key.clone(),
                                    client_id: pending.client_id,
                                    display_name: pending.display_name.clone(),
                                    shared_name_with_host: pending.shared_name_with_host.clone(),
                                    live: pending.live.clone(),
                                });
                                close_confirm = true;
                            }
                            if outlined_button(ui, "Cancel").clicked() {
                                close_confirm = true;
                            }
                        });
                    });
                });
            if close_confirm || modal.should_close() {
                self.confirm_pause = None;
            }
        }
        if let (Some(p), Some(account), Some(dish_id), Some(router_id)) =
            (confirmed_pause, nctx.account, nctx.dish_id, nctx.router_id)
            && p.dish_id.as_deref() == Some(dish_id)
        {
            self.trigger_pause_write(account, dish_id, router_id, &p.live, true);
        }

        // One-time prompt per router when `clientConfigs` is empty and nothing is expected.
        let mut proceed_empty: Option<EmptyConfirm> = None;
        let mut close_empty = false;
        if let Some(ec) = &self.confirm_empty {
            let modal = egui::Modal::new(egui::Id::unique("confirm_empty_configs"))
                .frame(
                    egui::Frame::new()
                        .fill(surface())
                        .stroke(Stroke::new(1.0, outline().gamma_multiply(0.7)))
                        .corner_radius(CornerRadius::same(18))
                        .inner_margin(Margin::same(20)),
                )
                .show(ui.ctx(), |ui| {
                    ui.set_width(440.0);
                    ui.label(
                        RichText::new("No saved device settings")
                            .size(18.0)
                            .strong()
                            .color(amber()),
                    );
                    ui.add_space(8.0);
                    ui.label(RichText::new(&ec.message).color(text()).size(13.0));
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new(
                            "Your router returned an empty saved-settings list. If you say no, Uplook will remember that for this router and won't ask again unless it starts returning saved settings.",
                        )
                        .color(muted())
                        .size(12.0),
                    );
                    ui.add_space(16.0);
                    ui.horizontal(|ui| {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.spacing_mut().item_spacing.x = 10.0;
                            if ui
                                .add(
                                    egui::Button::new(
                                        RichText::new("No, nothing customized")
                                            .size(12.5)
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
                                proceed_empty = Some(EmptyConfirm {
                                    dish_id: ec.dish_id.clone(),
                                    message: ec.message.clone(),
                                    paused: ec.paused,
                                    new_name: ec.new_name.clone(),
                                    live: ec.live.clone(),
                                });
                                close_empty = true;
                            }
                            if outlined_button(ui, "Yes, wait").clicked() {
                                close_empty = true;
                            }
                        });
                    });
                });
            if close_empty || modal.should_close() {
                self.confirm_empty = None;
            }
        }
        if let (Some(ec), Some(account), Some(dish_id), Some(router_id)) =
            (proceed_empty, nctx.account, nctx.dish_id, nctx.router_id)
            && ec.dish_id.as_deref() == Some(dish_id)
        {
            let mut saved = SavedRouterConfigs::load(self.prefs_folder.clone());
            saved.confirm_empty(router_id);
            if let Some(paused) = ec.paused {
                self.trigger_pause_write_inner(
                    account, dish_id, router_id, &ec.live, paused, false,
                );
            } else if let Some(name) = ec.new_name {
                self.trigger_rename_write_inner(
                    account, dish_id, router_id, &ec.live, &name, false,
                );
            }
        }

        // Confirmation modal when the router's saved device list is missing expected entries.
        let mut proceed_missing: Option<MissingConfirm> = None;
        let mut close_missing = false;
        if let Some(mc) = &self.confirm_missing {
            let modal = egui::Modal::new(egui::Id::unique("confirm_missing_configs"))
                .frame(
                    egui::Frame::new()
                        .fill(surface())
                        .stroke(Stroke::new(1.0, outline().gamma_multiply(0.7)))
                        .corner_radius(CornerRadius::same(18))
                        .inner_margin(Margin::same(20)),
                )
                .show(ui.ctx(), |ui| {
                    ui.set_width(440.0);
                    let damaged = mc.message == LIST_UNREADABLE;
                    let title = if damaged {
                        "Uplook's saved list is damaged"
                    } else if mc.missing.is_empty() {
                        "No saved device settings"
                    } else {
                        "Some saved devices are missing"
                    };
                    ui.label(
                        RichText::new(title)
                            .size(18.0)
                            .strong()
                            .color(amber()),
                    );
                    ui.add_space(8.0);
                    ui.label(RichText::new(&mc.message).color(text()).size(13.0));
                    ui.add_space(8.0);
                    let advice = if damaged {
                        "Check that your device names and schedules look right in the Starlink app first. If you continue, Uplook starts a new list and keeps the damaged one."
                    } else if mc.missing.is_empty() {
                        "If you have never saved device names or schedules on this router, it is safe to continue. Otherwise cancel and refresh Network first."
                    } else {
                        "If you removed those devices elsewhere, it is safe to continue. Otherwise cancel and refresh Network first."
                    };
                    ui.label(RichText::new(advice).color(muted()).size(12.0));
                    ui.add_space(16.0);
                    ui.horizontal(|ui| {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.spacing_mut().item_spacing.x = 10.0;
                            if ui
                                .add(
                                    egui::Button::new(
                                        RichText::new("Save anyway")
                                            .size(12.5)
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
                                proceed_missing = Some(MissingConfirm {
                                    dish_id: mc.dish_id.clone(),
                                    message: mc.message.clone(),
                                    missing: mc.missing.clone(),
                                    client_id: mc.client_id,
                                    paused: mc.paused,
                                    new_name: mc.new_name.clone(),
                                    live: mc.live.clone(),
                                });
                                close_missing = true;
                            }
                            if outlined_button(ui, "Cancel").clicked() {
                                close_missing = true;
                            }
                        });
                    });
                });
            if close_missing || modal.should_close() {
                self.confirm_missing = None;
            }
        }
        if let (Some(mc), Some(account), Some(dish_id), Some(router_id)) =
            (proceed_missing, nctx.account, nctx.dish_id, nctx.router_id)
            && mc.dish_id.as_deref() == Some(dish_id)
        {
            let _ = mc.client_id;
            if let Some(paused) = mc.paused {
                self.trigger_pause_write_inner(account, dish_id, router_id, &mc.live, paused, true);
            } else if let Some(name) = mc.new_name {
                self.trigger_rename_write_inner(account, dish_id, router_id, &mc.live, &name, true);
            }
        }
        open_router_settings
    }

    #[allow(clippy::too_many_arguments)]
    fn list(
        &mut self,
        ui: &mut egui::Ui,
        router: &Router,
        mut devices: Vec<&Value>,
        joined: &[(String, String)],
        host_keys: &HashSet<String>,
        host_unknown: bool,
        chosen_host: Option<&str>,
        can_write: bool,
        new_client_ids: &HashSet<u64>,
        pending_pause: &mut Option<PendingPause>,
        pending_unpause: &mut Option<Value>,
        pending_set_host: &mut Option<Option<String>>,
        pending_ack_new: &mut Option<u64>,
        pending_open_rename: &mut Option<String>,
    ) {
        let busy = |client: &Value| {
            let (down, up) = rates(client);
            down + up
        };
        devices.sort_by(|a, b| {
            // Paused devices stand out right at the top.
            let paused_cmp = (b["blocked"] == true).cmp(&(a["blocked"] == true));
            paused_cmp
                .then_with(|| busy(b).total_cmp(&busy(a)))
                .then_with(|| name(a).to_lowercase().cmp(&name(b).to_lowercase()))
        });
        let display_names = disambiguated_names(&devices);
        let host_shared_names: HashSet<String> = devices
            .iter()
            .filter(|c| host_keys.contains(&key(c)))
            .map(|c| name(c).to_lowercase())
            .collect();
        let compact = ui.available_width() < 760.0;
        cells(ui, 26.0, false, false, |at, ui| {
            let title = if compact {
                ["Device", "Link", "Down", "Up", "Month", ""][at]
            } else {
                [
                    "Device",
                    "Connection",
                    "Down, Mbps",
                    "Up, Mbps",
                    "This month",
                    "",
                ][at]
            };
            ui.label(RichText::new(title).color(muted()).size(11.5).strong());
        });
        for client in devices {
            let ck = key(client);
            let shown_name = display_names
                .get(&ck)
                .map(String::as_str)
                .unwrap_or_else(|| name(client));
            let (down, up) = rates(client);
            let month_bytes = router.combined_bytes(&ck, joined);
            let has_joined = joined
                .iter()
                .any(|(_, to)| resolve_joined_key(joined, to) == ck);
            let paused = client["blocked"] == true;
            let is_host = host_keys.contains(&ck);
            let is_chosen = chosen_host == Some(ck.as_str());
            let cid = client["clientId"].as_u64();
            let is_new = !is_host && cid.is_some_and(|id| new_client_ids.contains(&id));
            let row_h = if is_new { 70.0 } else { 48.0 };
            let id = ui.scope_id().with(("device", &ck));
            let hovered = ui.ctx().pointer_hover_pos().is_some_and(|pos| {
                ui.ctx()
                    .data(|d| d.get_temp::<egui::Rect>(id))
                    .is_some_and(|rect| rect.contains(pos))
            });
            let mut action_clicked = false;
            let shown = cells(ui, row_h, hovered, paused, |at, ui| {
                let words = |ui: &mut egui::Ui, text: String, color: Color32| {
                    ui.add(
                        egui::Label::new(RichText::new(text).color(color))
                            .truncate()
                            .selectable(false),
                    );
                };
                match at {
                    0 => {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 6.0;
                            words(ui, shown_name.into(), text());
                            if paused {
                                chip(ui, amber(), "Paused");
                            } else if is_host {
                                chip(ui, good(), HOST_SHORT_LABEL);
                            }
                            if is_new {
                                chip(ui, amber(), "New");
                            }
                        });
                        let sub = if has_joined {
                            format!("{} (joined)", about(client))
                        } else {
                            about(client)
                        };
                        words(ui, sub, muted());
                        if is_new && let Some(id_val) = cid {
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 6.0;
                                if ui
                                    .add(
                                        egui::Button::new(
                                            RichText::new("I know this device")
                                                .size(11.0)
                                                .color(text()),
                                        )
                                        .fill(surface_alt())
                                        .stroke(Stroke::new(1.0, outline()))
                                        .corner_radius(CornerRadius::same(99)),
                                    )
                                    .clicked()
                                {
                                    *pending_ack_new = Some(id_val);
                                    action_clicked = true;
                                }
                                if ui
                                    .add(
                                        egui::Button::new(
                                            RichText::new("Rename").size(11.0).color(text()),
                                        )
                                        .fill(Color32::TRANSPARENT)
                                        .stroke(Stroke::new(1.0, outline()))
                                        .corner_radius(CornerRadius::same(99)),
                                    )
                                    .clicked()
                                {
                                    *pending_open_rename = Some(ck.clone());
                                    action_clicked = true;
                                }
                            });
                        }
                    }
                    1 => {
                        words(
                            ui,
                            band(client["iface"].as_str().unwrap_or("")).into(),
                            text(),
                        );
                        if client["iface"] != "ETH"
                            && let Some((signal, color)) = signal(client)
                        {
                            words(ui, signal, color);
                        }
                    }
                    2 => words(ui, format!("{down:.1}"), (DOWNLOAD.color)()),
                    3 => words(ui, format!("{up:.1}"), (UPLOAD.color)()),
                    4 => words(ui, month_bytes.map_or("—".into(), bytes), text()),
                    _ => {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if paused {
                                let resp = ui.add_enabled(
                                    can_write,
                                    egui::Button::new(
                                        RichText::new("Unpause")
                                            .size(11.5)
                                            .strong()
                                            .color(crate::look::on_amber()),
                                    )
                                    .fill(amber())
                                    .stroke(Stroke::NONE)
                                    .corner_radius(CornerRadius::same(99)),
                                );
                                if resp.clicked() {
                                    *pending_unpause = Some(client.clone());
                                    action_clicked = true;
                                }
                            } else if is_host {
                                if is_chosen {
                                    if ui
                                        .add(
                                            egui::Button::new(
                                                RichText::new(HOST_CLEAR_LABEL)
                                                    .size(11.0)
                                                    .color(muted()),
                                            )
                                            .fill(Color32::TRANSPARENT)
                                            .stroke(Stroke::new(1.0, outline()))
                                            .corner_radius(CornerRadius::same(99)),
                                        )
                                        .clicked()
                                    {
                                        *pending_set_host = Some(None);
                                        action_clicked = true;
                                    }
                                } else {
                                    ui.label(RichText::new("Protected").color(muted()).size(11.0));
                                }
                            } else if host_unknown {
                                if ui
                                    .add(
                                        egui::Button::new(
                                            RichText::new(HOST_SHORT_LABEL)
                                                .size(11.0)
                                                .color(text()),
                                        )
                                        .fill(surface_alt())
                                        .stroke(Stroke::new(1.0, outline()))
                                        .corner_radius(CornerRadius::same(99)),
                                    )
                                    .on_hover_text(
                                        "Mark this device as the computer Uplook runs on",
                                    )
                                    .clicked()
                                {
                                    *pending_set_host = Some(Some(ck.clone()));
                                    action_clicked = true;
                                }
                            } else {
                                let resp = ui.add_enabled(
                                    can_write && client["clientId"].as_u64().is_some(),
                                    egui::Button::new(
                                        RichText::new("Pause").size(11.5).color(text()),
                                    )
                                    .fill(Color32::TRANSPARENT)
                                    .stroke(Stroke::new(1.0, outline()))
                                    .corner_radius(CornerRadius::same(99)),
                                );
                                if resp.clicked()
                                    && let Some(cid) = client["clientId"].as_u64()
                                {
                                    let raw = name(client);
                                    let shared_name_with_host = host_shared_names
                                        .contains(&raw.to_lowercase())
                                        .then(|| raw.to_owned());
                                    *pending_pause = Some(PendingPause {
                                        dish_id: None,
                                        client_key: ck.clone(),
                                        client_id: cid,
                                        display_name: shown_name.to_owned(),
                                        shared_name_with_host,
                                        live: client.clone(),
                                    });
                                    action_clicked = true;
                                }
                            }
                        });
                    }
                }
            });
            // Click anywhere outside the action column opens the device detail view.
            let row_click_rect = egui::Rect::from_min_max(
                shown.min,
                egui::pos2(shown.left() + shown.width() * COLUMNS[5], shown.bottom()),
            );
            ui.ctx().data_mut(|d| d.insert_temp(id, row_click_rect));
            let response = ui
                .interact(row_click_rect, id, Sense::click())
                .on_hover_cursor(egui::CursorIcon::PointingHand);
            response
                .widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, shown_name));
            if response.has_focus() {
                let edge = Stroke::new(1.5, crate::look::down());
                ui.painter()
                    .rect_stroke(shown, 10, edge, egui::StrokeKind::Inside);
            }
            if response.clicked() && !action_clicked {
                self.opened = Some(ck);
            }
        }
        ui.add_space(6.0);
        ui.label(
            RichText::new(router.counted_since())
                .color(muted())
                .size(12.0),
        );
    }
}

/// One row of the list, cell by cell. Returns where it is.
fn cells(
    ui: &mut egui::Ui,
    height: f32,
    highlighted: bool,
    paused: bool,
    mut cell: impl FnMut(usize, &mut egui::Ui),
) -> egui::Rect {
    let size = egui::vec2(ui.available_width(), height);
    let (row, _) = ui.allocate_exact_size(size, Sense::hover());
    if paused {
        ui.painter()
            .rect_filled(row, 10.0, amber().gamma_multiply(0.11));
    } else if highlighted {
        ui.painter().rect_filled(row, 10.0, surface_alt());
    }
    let edge = |share: f32| row.left() + row.width() * share;
    for (at, pair) in COLUMNS.windows(2).enumerate() {
        let place = egui::Rect::from_x_y_ranges(
            edge(pair[0]) + 6.0..=edge(pair[1]) - 6.0,
            row.top() + 4.0..=row.bottom() - 4.0,
        );
        // Not a scope, which would move the next row up under this one.
        let mut ui = ui.new_child(egui::UiBuilder::new().max_rect(place));
        ui.spacing_mut().item_spacing.y = 2.0;
        cell(at, &mut ui);
    }
    ui.painter().hline(
        row.x_range(),
        row.bottom() + 1.0,
        Stroke::new(1.0, outline().gamma_multiply(0.35)),
    );
    row
}

fn about_router(ui: &mut egui::Ui, router: &Router) {
    let status = &router.status;
    if !status.is_object() {
        ui.label(RichText::new("Your router has not reported its status yet.").color(muted()));
        return;
    }
    // Warnings & alerts stay directly visible on the page.
    alerts(ui, status, AlertSource::Router);

    // Radio temperatures stay directly visible on the page.
    let mut radios = Vec::new();
    for radio in router.radios["radioStats"].as_array().into_iter().flatten() {
        let heat = &radio["thermalStatus"];
        let Some(temp) = number(&heat["temp2"]).or_else(|| number(&heat["temp"])) else {
            continue;
        };
        let allowed = number(&heat["dutyCycle"]).unwrap_or(100.0);
        let (text, color) = if allowed < 100.0 {
            (format!("{temp:.0} °C, slowed to {allowed:.0}%"), critical())
        } else {
            (format!("{temp:.0} °C"), text())
        };
        let band_name = band(radio["band"].as_str().unwrap_or(""));
        radios.push((format!("{band_name} radio"), text, color));
    }
    if !radios.is_empty() {
        ui.add_space(8.0);
        in_columns(ui, &radios);
    }
    if let Some(why) = &router.radios_problem {
        ui.add_space(4.0);
        let text = "Radio temperatures are not available through your account.";
        ui.label(RichText::new(text).color(muted()).size(12.0))
            .on_hover_text(format!("The router refused: {why}"));
    }

    // Technical facts tucked neatly behind Details.
    let info = &status["deviceInfo"];
    let owned = |value: &Value| value.as_str().unwrap_or("—").to_owned();
    let mut facts = vec![
        (
            "Hardware".to_owned(),
            owned(&info["hardwareVersion"]),
            text(),
        ),
        ("Firmware".into(), owned(&info["softwareVersion"]), text()),
        ("Country".into(), owned(&info["countryCode"]), text()),
    ];
    if let Some(up) = number(&status["deviceState"]["uptimeS"]) {
        facts.push(("Uptime".into(), duration(up), text()));
    }
    if let Some(ms) = number(&status["popPingLatencyMs"]).filter(|ms| *ms > 0.0) {
        facts.push(("Latency to Starlink".into(), format!("{ms:.0} ms"), text()));
        let lost = number(&status["popPingDropRate5m"]).unwrap_or(0.0) * 100.0;
        let color = if lost < 1.0 { good() } else { amber() };
        facts.push((
            "Pings lost, last 5 min".into(),
            format!("{lost:.1}%"),
            color,
        ));
    }
    ui.add_space(8.0);
    egui::CollapsingHeader::new(RichText::new("Details").color(muted()).size(12.5))
        .id_salt("router_details")
        .default_open(false)
        .show(ui, |ui| {
            ui.add_space(4.0);
            in_columns(ui, &facts);
        });
}

fn in_columns(ui: &mut egui::Ui, facts: &[(String, String, Color32)]) {
    ui.scope(|ui| {
        ui.spacing_mut().item_spacing.x = 32.0;
        ui.columns(2, |columns| {
            for (at, (label, value, color)) in facts.iter().enumerate() {
                fact(&mut columns[at % 2], label, value, *color);
            }
        });
    });
}

/// Devices counted this month that are not connected now (skipping records joined into another).
fn away(ui: &mut egui::Ui, router: &Router, joined: &[(String, String)]) {
    let here: Vec<_> = router.clients.iter().map(key).collect();
    let away: Vec<_> = router
        .usage
        .devices
        .iter()
        .filter(|device| {
            let dk = key_of(device);
            !here.contains(&dk) && !joined.iter().any(|(from, _)| from == &dk)
        })
        .collect();
    if away.is_empty() {
        return;
    }
    ui.add_space(12.0);
    card(ui, &format!("Not connected now ({})", away.len()), |ui| {
        for device in away {
            let dk = key_of(device);
            let used = router
                .combined_bytes(&dk, joined)
                .unwrap_or(device.rx_bytes + device.tx_bytes);
            let seen = time_since(device.last_seen_ms);
            let label = device.name.as_deref().unwrap_or(&device.mac_address);
            fact(
                ui,
                label,
                &format!("{} this month, last seen {seen}", bytes(used)),
                text(),
            );
        }
    });
}

fn joined_card(
    ui: &mut egui::Ui,
    router: &Router,
    joined: &[(String, String)],
    pending_undo: &mut Option<String>,
) {
    if joined.is_empty() {
        return;
    }
    ui.add_space(12.0);
    card(ui, "Joined device records", |ui| {
        for (from, to) in joined {
            let from_label = router.label_for_key(from);
            let to_label = router.label_for_key(to);
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(format!("{from_label}  →  {to_label}"))
                        .color(text())
                        .size(12.5),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if outlined_button(ui, "Undo join").clicked() {
                        *pending_undo = Some(from.clone());
                    }
                });
            });
            ui.add_space(4.0);
        }
    });
}

fn key_of(device: &ClientTotal) -> String {
    usage_key(device.client_id, Some(&device.mac_address))
}

fn nodes(ui: &mut egui::Ui, router: &Router) {
    let configured = router.status["config"]["meshConfigs"].as_object();
    let live: Vec<_> = router
        .clients
        .iter()
        .filter(|client| !is_device(client) && client["role"] != "CONTROLLER")
        .collect();
    let gone: Vec<_> = configured
        .into_iter()
        .flatten()
        .filter(|(id, _)| !live.iter().any(|node| node["deviceId"] == id.as_str()))
        .collect();
    if live.is_empty() && gone.is_empty() {
        return;
    }
    ui.add_space(12.0);
    card(ui, "Mesh nodes", |ui| {
        for node in live {
            let label = router.node_name(node);
            let served = router
                .clients
                .iter()
                .filter(|c| is_device(c) && c["upstreamMacAddress"].is_string())
                .filter(|c| c["upstreamMacAddress"] == node["macAddress"])
                .count();
            let noun = if served == 1 { "device" } else { "devices" };
            fact(ui, label, &format!("Connected, {served} {noun}"), good());
        }
        for (id, _) in gone {
            fact(
                ui,
                router.node_called(id).unwrap_or("Mesh node"),
                "Not connected",
                muted(),
            );
        }
    });
}

fn log(ui: &mut egui::Ui, router: &Router) {
    let Some(events) = &router.events else {
        ui.label(RichText::new("Your router's log has not been read yet.").color(muted()));
        return;
    };
    if events.is_empty() {
        ui.label(RichText::new("Your router has nothing in its log.").color(muted()));
        return;
    }
    let mut newest_first: Vec<_> = events.iter().collect();
    newest_first.sort_by(|a, b| b.start_ms.total_cmp(&a.start_ms));
    for (idx, event) in newest_first.into_iter().enumerate() {
        if idx > 0 {
            let rect = ui.available_rect_before_wrap();
            ui.painter().hline(
                rect.x_range(),
                rect.top(),
                Stroke::new(1.0, outline().gamma_multiply(0.35)),
            );
            ui.add_space(6.0);
        }
        event_row(ui, event);
        ui.add_space(6.0);
    }
}

impl Network {
    #[allow(clippy::too_many_arguments)]
    fn device_detail(
        &mut self,
        ui: &mut egui::Ui,
        router: &Router,
        client: &Value,
        joined: &[(String, String)],
        is_host: bool,
        host_keys: &HashSet<String>,
        host_unknown: bool,
        can_write: bool,
        dish_notify: &uplook_recorder::device_notify::DishDeviceNotify,
        recording_off: bool,
        alerts_blocked: bool,
        pending_pause: &mut Option<PendingPause>,
        pending_unpause: &mut Option<Value>,
        pending_rename: &mut Option<(Value, String)>,
        pending_set_host: &mut Option<Option<String>>,
        pending_join: &mut Option<(String, String)>,
        pending_undo_join: &mut Option<String>,
        pending_ack_new: &mut Option<u64>,
        pending_watch: &mut Option<(u64, String, bool)>,
    ) {
        let ck = key(client);
        let paused = client["blocked"] == true;
        let cid = client["clientId"].as_u64();
        let is_new = !is_host && cid.is_some_and(|id| dish_notify.new_client_ids.contains(&id));
        card(ui, name(client), |ui| {
            let idle = number(&client["noDataIdleS"]).unwrap_or(0.0);
            let (color, state) = if paused {
                (amber(), "Paused".to_owned())
            } else if idle < IDLE_AFTER_S {
                (good(), "Active".into())
            } else {
                (muted(), format!("Idle for {}", duration(idle)))
            };
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 10.0;
                status_text(ui, color, &state);
                if is_host {
                    chip(ui, good(), HOST_LONG_LABEL);
                }
                ui.label(RichText::new(about(client)).color(muted()));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if paused {
                        if ui
                            .add_enabled(
                                can_write,
                                egui::Button::new(
                                    RichText::new("Unpause")
                                        .size(12.5)
                                        .strong()
                                        .color(crate::look::on_amber()),
                                )
                                .fill(amber())
                                .stroke(Stroke::NONE)
                                .corner_radius(CornerRadius::same(99)),
                            )
                            .clicked()
                        {
                            *pending_unpause = Some(client.clone());
                        }
                    } else if is_host {
                        ui.label(
                            RichText::new(format!("Cannot pause {HOST_THIS_LOWER}"))
                                .color(muted())
                                .size(12.0),
                        );
                    } else if host_unknown {
                        if outlined_button(ui, &format!("Mark as {}", HOST_LONG_LABEL)).clicked() {
                            *pending_set_host = Some(Some(ck.clone()));
                        }
                    } else if ui
                        .add_enabled(
                            can_write && client["clientId"].as_u64().is_some(),
                            egui::Button::new(
                                RichText::new("Pause device").size(12.5).color(text()),
                            )
                            .fill(surface_alt())
                            .stroke(Stroke::new(1.0, outline()))
                            .corner_radius(CornerRadius::same(99)),
                        )
                        .clicked()
                        && let Some(cid) = client["clientId"].as_u64()
                    {
                        let live_devices: Vec<&Value> =
                            router.clients.iter().filter(|c| is_device(c)).collect();
                        let display_names = disambiguated_names(&live_devices);
                        let shown_name = display_names
                            .get(&ck)
                            .map(String::as_str)
                            .unwrap_or_else(|| name(client));
                        let raw = name(client);
                        let shared_name_with_host = live_devices
                            .iter()
                            .any(|c| {
                                host_keys.contains(&key(c))
                                    && name(c).eq_ignore_ascii_case(raw)
                                    && key(c) != ck
                            })
                            .then(|| raw.to_owned());
                        *pending_pause = Some(PendingPause {
                            dish_id: None,
                            client_key: ck.clone(),
                            client_id: cid,
                            display_name: shown_name.to_owned(),
                            shared_name_with_host,
                            live: client.clone(),
                        });
                    }
                });
            });
            ui.add_space(10.0);

            // Rename device (limited to 64 Unicode characters)
            let name_len = self.rename_draft.trim().chars().count();
            let name_too_long = name_len > MAX_DEVICE_NAME_CHARS;
            ui.horizontal(|ui| {
                ui.label(RichText::new("Name").color(muted()).size(12.5));
                let edit = ui.add(
                    egui::TextEdit::singleline(&mut self.rename_draft)
                        .desired_width(220.0)
                        .char_limit(MAX_DEVICE_NAME_CHARS)
                        .hint_text("Device name"),
                );
                if self.focus_rename {
                    edit.request_focus();
                    self.focus_rename = false;
                }
                if ui
                    .add_enabled(
                        can_write && name_len > 0 && !name_too_long,
                        egui::Button::new(
                            RichText::new("Save name")
                                .size(12.0)
                                .strong()
                                .color(crate::look::on_primary()),
                        )
                        .fill(crate::look::primary())
                        .stroke(Stroke::NONE)
                        .corner_radius(CornerRadius::same(99)),
                    )
                    .clicked()
                {
                    *pending_rename = Some((client.clone(), self.rename_draft.trim().to_owned()));
                }
                if name_too_long {
                    ui.label(
                        RichText::new(format!("Max {MAX_DEVICE_NAME_CHARS} characters"))
                            .color(critical())
                            .size(11.5),
                    );
                }
            });
            ui.add_space(10.0);

            // Device alerts (new acknowledgement + per-device join/leave watch)
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                ui.label(
                    RichText::new("Device alerts")
                        .color(text())
                        .strong()
                        .size(13.0),
                );
                if is_new && let Some(id_val) = cid {
                    chip(ui, amber(), "New");
                    if outlined_button(ui, "I know this device").clicked() {
                        *pending_ack_new = Some(id_val);
                    }
                }
            });
            if is_host {
                ui.label(
                    RichText::new(format!(
                        "Uplook never sends join or leave alerts for {HOST_THIS_LOWER}."
                    ))
                    .color(muted())
                    .size(11.5),
                );
            } else if let Some(id_val) = cid {
                let mut watched = dish_notify.watch_client_ids.contains(&id_val);
                if ui
                    .checkbox(&mut watched, "Tell me when this device joins or leaves")
                    .changed()
                {
                    *pending_watch = Some((id_val, name(client).to_owned(), watched));
                }
                ui.label(
                    RichText::new(
                        "Alerts can be up to 5 minutes late and need background recording. Identified by the router's device ID — a phone that changes its private address can look new; use Join duplicate record below to combine them.",
                    )
                    .color(muted())
                    .size(11.5),
                );
                self.open_settings |= device_alert_warning(ui, recording_off, alerts_blocked);
            } else {
                ui.label(
                    RichText::new(
                        "Join/leave alerts aren't available because the router didn't report a device ID for this device.",
                    )
                    .color(muted())
                    .size(11.5),
                );
            }
            ui.add_space(8.0);

            let text = |field: &str| first(client, &[field]).map(str::to_owned);
            let rate = |stats: &str| {
                let mbps = number(&client[stats]["rateMbps"]).filter(|mbps| *mbps > 0.0)?;
                Some(format!("{mbps:.0} Mbps"))
            };
            let through = router.clients.iter().find(|node| {
                !is_device(node)
                    && node["macAddress"].is_string()
                    && node["macAddress"] == client["upstreamMacAddress"]
            });
            let through = through.map(|node| match node["role"].as_str() {
                Some("CONTROLLER") => "Main router".to_owned(),
                _ => router.node_name(node).into(),
            });
            let measured = |field: &str, unit: &str| {
                let value = number(&client[field]).filter(|value| *value > 0.0)?;
                Some(format!("{value:.0} {unit}"))
            };
            let connected = number(&client["associatedTimeS"]).filter(|s| *s > 0.0);
            let both = |down: f64, up: f64| format!("{} down, {} up", bytes(down), bytes(up));
            let since_connected = || {
                let of = |stats: &str| number(&client[stats]["bytes"]);
                Some(both(of("rxStats")?, of("txStats")?))
            };
            let month_total = router.combined_bytes(&ck, joined);
            let mut facts = Vec::new();
            let mut add = |label: &str, value: Option<String>, color| {
                facts.extend(value.map(|value| (label.to_owned(), value, color)));
            };
            add(
                "Name it reports",
                text("name").filter(|n| n != name(client)),
                crate::look::text(),
            );
            add("Connected through", through, crate::look::text());
            add(
                "Connection",
                Some(band(client["iface"].as_str().unwrap_or("")).into()),
                crate::look::text(),
            );
            if client["iface"] != "ETH"
                && let Some((signal, color)) = signal(client)
            {
                add("Signal", Some(signal), color);
            }
            add(
                "Signal above noise",
                measured("snr", "dB"),
                crate::look::text(),
            );
            add(
                "Channel width",
                measured("channelWidth", "MHz"),
                crate::look::text(),
            );
            add(
                "Link speed, receiving",
                rate("rxStats"),
                crate::look::text(),
            );
            add("Link speed, sending", rate("txStats"), crate::look::text());
            add("IP address", text("ipAddress"), crate::look::text());
            add("Hardware address", text("macAddress"), crate::look::text());
            add(
                "Connected for",
                connected.map(duration),
                crate::look::text(),
            );
            add(
                "Used since it connected",
                since_connected(),
                crate::look::text(),
            );
            add(
                "Used this month",
                month_total.map(bytes),
                crate::look::text(),
            );
            in_columns(ui, &facts);
            ui.add_space(4.0);
            ui.label(
                RichText::new(router.counted_since())
                    .color(muted())
                    .size(12.0),
            );

            // Join with another record of the same device (reversible)
            let others: Vec<(String, String)> = router
                .all_record_keys()
                .into_iter()
                .filter(|(k, _)| k != &ck && !joined.iter().any(|(f, _)| f == k))
                .collect();
            let merged_here: Vec<&String> = joined
                .iter()
                .filter(|(_, to)| resolve_joined_key(joined, to) == ck)
                .map(|(from, _)| from)
                .collect();
            if !others.is_empty() || !merged_here.is_empty() {
                ui.add_space(10.0);
                ui.label(
                    RichText::new("Join duplicate record")
                        .color(crate::look::text())
                        .strong()
                        .size(13.0),
                );
                if !others.is_empty() {
                    ui.horizontal(|ui| {
                        let selected_label = self
                            .join_pick
                            .as_deref()
                            .and_then(|pk| others.iter().find(|(k, _)| k == pk))
                            .map_or("Choose another record…", |(_, lbl)| lbl.as_str());
                        egui::ComboBox::from_id_salt("join_record_pick")
                            .width(220.0)
                            .selected_text(selected_label)
                            .show_ui(ui, |ui| {
                                for (k, lbl) in &others {
                                    if ui
                                        .selectable_label(self.join_pick.as_deref() == Some(k), lbl)
                                        .clicked()
                                    {
                                        self.join_pick = Some(k.clone());
                                    }
                                }
                            });
                        if let Some(from_k) = self.join_pick.clone()
                            && primary_button(ui, "Join").clicked()
                        {
                            *pending_join = Some((from_k, ck.clone()));
                        }
                    });
                }
                for from_k in merged_here {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(format!("Joined with {}", router.label_for_key(from_k)))
                                .color(muted())
                                .size(12.0),
                        );
                        if outlined_button(ui, "Undo join").clicked() {
                            *pending_undo_join = Some(from_k.clone());
                        }
                    });
                }
            }

            ui.add_space(12.0);
            let speeds = router.speeds.get(&ck).map_or(&[][..], Vec::as_slice);
            Chart {
                title: "Throughput while this page is open, Mbps",
                height: 200.0,
                range: Range::Quarter,
                reduce: Reduce::Mean,
                lines: &[DOWNLOAD, UPLOAD],
                events: &[],
                gap_ms: GAP_MS,
                at_least: 1.0,
                dimmed: false,
            }
            .show(ui, speeds);

            ui.add_space(12.0);
            self.render_device_speed_history(ui, &ck, joined);

            ui.add_space(14.0);
            self.render_device_usage_and_rule_log(ui, &ck, joined);
        });
    }

    fn render_device_speed_history(
        &mut self,
        ui: &mut egui::Ui,
        client_key: &str,
        joined: &[(String, String)],
    ) {
        ui.horizontal_wrapped(|ui| {
            ui.label(
                RichText::new("Speed history, Mbps")
                    .color(text())
                    .strong()
                    .size(13.5),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                const WINDOWS: [(u64, &str); 2] = [(6, "6 hours"), (24, "24 hours")];
                crate::look::segmented_control(ui, &mut self.speed_history_hours, &WINDOWS);
            });
        });
        ui.add_space(6.0);

        let Some(dish) = self.active_dish.clone() else {
            ui.label(
                RichText::new("Select a dish to see recorded device speeds.")
                    .color(muted())
                    .size(12.0),
            );
            return;
        };
        let Some(folder) = self
            .prefs_folder
            .clone()
            .or_else(|| uplook_recorder::folder().ok())
        else {
            ui.label(
                RichText::new("No history folder is available on this system.")
                    .color(muted())
                    .size(12.0),
            );
            return;
        };

        let now = crate::feed::now_ms();
        let hours = self.speed_history_hours;
        if let Some(rx) = &self.speed_history_rx {
            match rx.try_recv() {
                Ok(loaded) => {
                    self.speed_history_cache = Some(loaded);
                    self.speed_history_rx = None;
                    self.speed_history_loading = None;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.speed_history_rx = None;
                    self.speed_history_loading = None;
                }
            }
        }
        let fresh = self.speed_history_cache.as_ref().is_some_and(|c| {
            c.dish == dish
                && c.client_key == client_key
                && c.hours == hours
                && now - c.loaded_ms < 60_000.0
        });
        let req_key = (dish.clone(), client_key.to_owned(), hours);
        let loading_this = self.speed_history_loading.as_ref() == Some(&req_key);
        if !fresh && !loading_this {
            let mut keys = vec![client_key.to_owned()];
            for (from, _) in joined {
                if resolve_joined_key(joined, from) == client_key && !keys.contains(from) {
                    keys.push(from.clone());
                }
            }
            let since_ms = (now - hours as f64 * 3_600_000.0) as i64;
            let (tx, rx) = std::sync::mpsc::channel();
            self.speed_history_rx = Some(rx);
            self.speed_history_loading = Some(req_key);
            let ctx = ui.ctx().clone();
            let dish_bg = dish.clone();
            let key_bg = client_key.to_owned();
            std::thread::spawn(move || {
                let points = uplook_recorder::Store::open_readonly(&folder)
                    .ok()
                    .and_then(|store| store.client_speeds(&dish_bg, &keys, since_ms).ok())
                    .unwrap_or_default();
                let _ = tx.send(SpeedHistoryCache {
                    dish: dish_bg,
                    client_key: key_bg,
                    hours,
                    loaded_ms: now,
                    points,
                });
                ctx.request_repaint();
            });
        }

        let cache_matches = self
            .speed_history_cache
            .as_ref()
            .filter(|c| c.dish == dish && c.client_key == client_key && c.hours == hours);
        let Some(cache) = cache_matches else {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(
                    RichText::new("Loading speed history…")
                        .color(muted())
                        .size(12.0),
                );
            });
            return;
        };
        let points = cache.points.as_slice();
        if points.is_empty() {
            ui.label(
                RichText::new(
                    "No recorded speeds for this device yet. The background recorder saves readings every five minutes.",
                )
                .color(muted())
                .size(12.0),
            );
            return;
        }

        let window_start = now - hours as f64 * 3_600_000.0;
        let to_x = |ms: i64| (ms as f64 - window_start) / 60_000.0; // minutes from window start
        let max_y = points
            .iter()
            .map(|p| p.down_mbps.max(p.up_mbps))
            .fold(1.0_f64, f64::max)
            * 1.12;
        let mut down_vec = Vec::with_capacity(points.len());
        let mut up_vec = Vec::with_capacity(points.len());
        let mut prev_ms: Option<i64> = None;
        for p in points {
            if let Some(prev) = prev_ms
                && p.at_ms.saturating_sub(prev) > 600_000
            {
                down_vec.push([f64::NAN, f64::NAN]);
                up_vec.push([f64::NAN, f64::NAN]);
            }
            let x = to_x(p.at_ms);
            down_vec.push([x, p.down_mbps]);
            up_vec.push([x, p.up_mbps]);
            prev_ms = Some(p.at_ms);
        }
        let down_pts = egui_plot::PlotPoints::new(down_vec);
        let up_pts = egui_plot::PlotPoints::new(up_vec);
        let x_span_min = hours as f64 * 60.0;

        egui_plot::Plot::new(("device_speed_history", client_key, hours))
            .height(170.0)
            .allow_zoom(false)
            .allow_drag(false)
            .allow_scroll(false)
            .allow_boxed_zoom(false)
            .include_x(0.0)
            .include_x(x_span_min)
            .include_y(0.0)
            .include_y(max_y)
            .x_axis_formatter(move |mark, _range| {
                let at_ms = window_start + mark.value * 60_000.0;
                local(at_ms).format("%H:%M").to_string()
            })
            .label_formatter(move |hover| match hover {
                egui_plot::HoverPosition::NearDataPoint {
                    plot_name,
                    position,
                    ..
                } => {
                    let at_ms = window_start + position.x * 60_000.0;
                    let time = local(at_ms).format("%H:%M");
                    Some(format!("{plot_name}: {:.1} Mbps at {time}", position.y))
                }
                egui_plot::HoverPosition::Elsewhere { position } => {
                    let at_ms = window_start + position.x * 60_000.0;
                    Some(local(at_ms).format("%H:%M").to_string())
                }
            })
            .show(ui, |plot| {
                plot.line(
                    egui_plot::Line::new("Download", down_pts)
                        .color(crate::look::down())
                        .width(1.7)
                        .fill(0.0)
                        .fill_alpha(0.06),
                );
                plot.line(
                    egui_plot::Line::new("Upload", up_pts)
                        .color(crate::look::up())
                        .width(1.7)
                        .fill(0.0)
                        .fill_alpha(0.06),
                );
            });
    }

    fn render_device_usage_and_rule_log(
        &mut self,
        ui: &mut egui::Ui,
        client_key: &str,
        joined: &[(String, String)],
    ) {
        let Some(dish) = self.active_dish.clone() else {
            return;
        };
        let Some(folder) = self
            .prefs_folder
            .clone()
            .or_else(|| uplook_recorder::folder().ok())
        else {
            return;
        };

        let now = crate::feed::now_ms();
        let days = self.daily_usage_days;
        if let Some(rx) = &self.device_extra_rx {
            match rx.try_recv() {
                Ok(loaded) => {
                    self.device_extra_cache = Some(loaded);
                    self.device_extra_rx = None;
                    self.device_extra_loading = None;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.device_extra_rx = None;
                    self.device_extra_loading = None;
                }
            }
        }
        let fresh = self.device_extra_cache.as_ref().is_some_and(|c| {
            c.dish == dish
                && c.client_key == client_key
                && c.days == days
                && now - c.loaded_ms < 60_000.0
        });
        let req_key = (dish.clone(), client_key.to_owned(), days);
        let loading_this = self.device_extra_loading.as_ref() == Some(&req_key);
        if !fresh && !loading_this {
            let mut keys = vec![client_key.to_owned()];
            for (from, _) in joined {
                if resolve_joined_key(joined, from) == client_key && !keys.contains(from) {
                    keys.push(from.clone());
                }
            }
            let today = chrono::Local::now().date_naive();
            let cutoff_day = (today - chrono::Days::new(days.saturating_sub(1) as u64))
                .format("%Y-%m-%d")
                .to_string();
            let (tx, rx) = std::sync::mpsc::channel();
            self.device_extra_rx = Some(rx);
            self.device_extra_loading = Some(req_key);
            let ctx = ui.ctx().clone();
            let dish_bg = dish.clone();
            let key_bg = client_key.to_owned();
            std::thread::spawn(move || {
                let (daily, rule_log) = uplook_recorder::Store::open_readonly(&folder)
                    .ok()
                    .map(|store| {
                        let daily = store
                            .client_daily_usage(&dish_bg, &keys, &cutoff_day)
                            .unwrap_or_default();
                        let log = store
                            .client_rule_log(&dish_bg, &keys, 12)
                            .unwrap_or_default();
                        (daily, log)
                    })
                    .unwrap_or_default();
                let _ = tx.send(DeviceExtraCache {
                    dish: dish_bg,
                    client_key: key_bg,
                    days,
                    loaded_ms: now,
                    daily,
                    rule_log,
                });
                ctx.request_repaint();
            });
        }

        // Daily usage, GB
        ui.horizontal_wrapped(|ui| {
            ui.label(
                RichText::new("Daily usage, GB")
                    .color(text())
                    .strong()
                    .size(13.5),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                const WINDOWS: [(usize, &str); 2] = [(7, "7 days"), (30, "30 days")];
                crate::look::segmented_control(ui, &mut self.daily_usage_days, &WINDOWS);
            });
        });
        ui.add_space(6.0);

        let cache = self
            .device_extra_cache
            .as_ref()
            .filter(|c| c.dish == dish && c.client_key == client_key && c.days == days);
        let Some(cache) = cache else {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(
                    RichText::new("Loading daily usage and rule log…")
                        .color(muted())
                        .size(12.0),
                );
            });
            return;
        };

        if cache.daily.is_empty() {
            ui.label(
                RichText::new(
                    "No daily usage recorded for this device yet. The background recorder saves usage every five minutes.",
                )
                .color(muted())
                .size(12.0),
            );
        } else {
            let today = chrono::Local::now().date_naive();
            let mut by_day: HashMap<&str, (f64, f64)> = HashMap::with_capacity(cache.daily.len());
            for row in &cache.daily {
                by_day.insert(row.day.as_str(), (row.down_gb, row.up_gb));
            }
            let mut labels: Vec<String> = Vec::with_capacity(days);
            let mut down_vals: Vec<Option<f64>> = Vec::with_capacity(days);
            let mut up_vals: Vec<Option<f64>> = Vec::with_capacity(days);
            for back in (0..days).rev() {
                let d = today - chrono::Days::new(back as u64);
                let iso = d.format("%Y-%m-%d").to_string();
                labels.push(d.format("%b %-d").to_string());
                if let Some(&(dn, up)) = by_day.get(iso.as_str()) {
                    down_vals.push(Some(dn));
                    up_vals.push(Some(up));
                } else {
                    down_vals.push(None);
                    up_vals.push(None);
                }
            }
            let series = [
                crate::charts::BarSeries {
                    label: "Download",
                    color: crate::look::down(),
                    values: &down_vals,
                },
                crate::charts::BarSeries {
                    label: "Upload",
                    color: crate::look::up(),
                    values: &up_vals,
                },
            ];
            crate::charts::bar_chart(
                ui,
                ("device_daily_usage", client_key, days),
                150.0,
                Some("GB"),
                |i| labels.get(i).cloned().unwrap_or_default(),
                |v| format!("{v:.2} GB"),
                &series,
            );
        }

        ui.add_space(14.0);
        ui.label(RichText::new("Rule log").color(text()).strong().size(13.5));
        ui.add_space(6.0);
        if cache.rule_log.is_empty() {
            ui.label(
                RichText::new("No rule actions recorded for this device in the last 30 days.")
                    .color(muted())
                    .size(12.0),
            );
        } else {
            for entry in &cache.rule_log {
                let when = local(entry.at_ms as f64)
                    .format("%b %-d, %H:%M")
                    .to_string();
                let (dot_color, verb) = match entry.action.as_str() {
                    "paused" => (amber(), "Paused"),
                    "released" => (good(), "Unpaused"),
                    "snoozed" => (crate::look::down(), "Snoozed"),
                    "resumed" => (text(), "Resumed"),
                    "pause_stopped" | "release_failed" => (critical(), "Attention"),
                    "unpaused_by_hand" => (muted(), "Unpaused by you"),
                    other => (muted(), other),
                };
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new("●").color(dot_color).size(10.0));
                    ui.label(RichText::new(when).color(muted()).size(11.5).monospace());
                    ui.label(RichText::new(verb).color(text()).strong().size(12.0));
                    if !entry.detail.is_empty() {
                        ui.label(RichText::new(&entry.detail).color(muted()).size(12.0));
                    }
                });
            }
        }
    }
}

impl Router {
    /// What the user named a mesh node, by its id.
    fn node_called(&self, id: &str) -> Option<&str> {
        let named = self.status["config"]["meshConfigs"].get(id)?;
        first(named, &["displayName"])
    }

    fn node_name<'a>(&'a self, node: &'a Value) -> &'a str {
        let id = node["deviceId"].as_str();
        id.and_then(|id| self.node_called(id))
            .or_else(|| first(node, &["givenName", "name"]))
            .unwrap_or("Mesh node")
    }

    fn use_of(&self, key: &str) -> Option<&ClientTotal> {
        self.usage
            .devices
            .iter()
            .find(|device| key_of(device) == key)
    }

    fn combined_bytes(&self, target_key: &str, joined: &[(String, String)]) -> Option<f64> {
        let mut sum = 0.0;
        let mut any = false;
        if let Some(d) = self.use_of(target_key) {
            sum += d.rx_bytes + d.tx_bytes;
            any = true;
        }
        for (from, _) in joined {
            if resolve_joined_key(joined, from) == target_key
                && let Some(d) = self.use_of(from)
            {
                sum += d.rx_bytes + d.tx_bytes;
                any = true;
            }
        }
        any.then_some(sum)
    }

    fn all_record_keys(&self) -> Vec<(String, String)> {
        let mut out = Vec::new();
        for c in self.clients.iter().filter(|c| is_device(c)) {
            let k = key(c);
            out.push((k, format!("{} (connected)", name(c))));
        }
        for d in &self.usage.devices {
            let k = key_of(d);
            if !out.iter().any(|(existing, _)| existing == &k) {
                let lbl = d.name.as_deref().unwrap_or(&d.mac_address);
                out.push((k, format!("{lbl} (offline)")));
            }
        }
        out
    }

    fn label_for_key(&self, k: &str) -> String {
        if let Some(c) = self.clients.iter().find(|c| key(c) == k) {
            return name(c).to_owned();
        }
        if let Some(d) = self.usage.devices.iter().find(|d| key_of(d) == k) {
            return d.name.as_deref().unwrap_or(&d.mac_address).to_owned();
        }
        k.to_owned()
    }

    /// Where the month's figures come from, and what they miss.
    fn counted_since(&self) -> String {
        match self.usage.since_ms {
            None => "Monthly use is counted by the background recorder, which has not read your \
                     router yet."
                .into(),
            Some(since) => format!(
                "Monthly use covers all traffic over your router, counted every five minutes \
                 since {}. A device that leaves and rejoins can lose a few minutes of it.",
                local(since).format("%b %-d, %H:%M")
            ),
        }
    }
}
