//! Router settings page (Part 5B + 5C):
//! - Read-only router details: firmware, country, and mesh nodes with trust state.
//! - Rename a mesh node (with missing/empty/shortened list guard and confirmation).
//! - Custom DNS: up to 4 valid addresses or "Automatic (Starlink)" (available when
//!   current state is unknown or custom, disabled when already Automatic), with warning modal.
//! - Maintenance at the bottom: Reboot router (under `router-write.lock`) and Copy debug data.

use crate::account::{
    AccountFeed, MaintenanceAction, MaintenanceOutcome, RouterConfigReadOutcome, RouterConfigState,
    RouterConfigWriteOutcome, wifi_refusal_message,
};
use crate::debug_data::build_debug_json;
use crate::look::{
    amber, card, critical, fact, good, muted, outline, outlined_button, primary_button,
    status_text, surface, text, text_button,
};
use eframe::egui::{self, CornerRadius, Margin, RichText, Stroke};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::mpsc::{Receiver, channel};
use uplook_core::router_config::{MAX_NAMESERVERS, mesh_name_refusal, normalize_nameservers};
use uplook_core::router_networks::{
    NetworkChange, NetworkMode, NetworkOptions, current_password_refusal, mode_change_allowed,
    networks_update_refusal, new_password_refusal, passwords_needed, split_ssid_refusal,
    ssid_refusal, subnets_available_to, summarize_networks,
};
use uplook_recorder::rules::{ReleaseBatchResult, paused_by_rules};

#[derive(Clone)]
enum Banner {
    Ok(String),
    Warn(String),
    Err(String),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum WriteTarget {
    Wifi,
    Mesh,
    Dns,
    Bypass,
}

#[derive(Clone)]
struct PendingBypass {
    dish_id: String,
    dish_name: String,
    router_id: String,
    enable: bool,
}

#[derive(Clone, PartialEq, Eq)]
enum WifiActionKind {
    Edit {
        domain: String,
        original_ssid: String,
        original_subnet: Option<String>,
        original_split_ssid: Option<String>,
        original_hidden: bool,
        original_mode: NetworkMode,
    },
    Add,
    Remove {
        domain: String,
        ssid: String,
    },
}

struct WifiForm {
    action: WifiActionKind,
    opened_networks: Vec<Value>,
    ssid: String,
    use_split: bool,
    split_ssid: String,
    hidden: bool,
    mode: NetworkMode,
    subnet: String,
    new_password: String,
    current_passwords: BTreeMap<String, (String, String)>, // domain -> (ssid, password)
    error: Option<String>,
}

struct PendingWifi {
    dish_id: String,
    dish_name: String,
    router_id: String,
    opened_networks: Vec<Value>,
    update: Value,
    change: NetworkChange,
    changes_summary: Vec<String>,
    password_changed: bool,
    subnet_changed: bool,
}

fn zeroize_string(s: &mut String) {
    // SAFETY: `Vec::as_mut_ptr` has provenance for `0..cap`; wiping with 0 and clearing
    // leaves an empty valid UTF-8 `String`.
    unsafe {
        let vec = s.as_mut_vec();
        let cap = vec.capacity();
        if cap > 0 {
            let ptr = vec.as_mut_ptr();
            for i in 0..cap {
                std::ptr::write_volatile(ptr.add(i), 0);
            }
            std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
        }
        vec.clear();
    }
    s.shrink_to_fit();
}

fn zeroize_value_passwords(v: &mut Value) {
    if let Some(arr) = v.get_mut("currentPasswords").and_then(Value::as_array_mut) {
        for item in arr {
            if let Some(Value::String(pw)) = item.get_mut("password") {
                zeroize_string(pw);
            }
        }
    }
    if let Some(Value::String(pw)) = v.get_mut("change").and_then(|c| c.get_mut("password")) {
        zeroize_string(pw);
    }
}

fn zeroize_wifi_form(form: &mut WifiForm) {
    zeroize_string(&mut form.new_password);
    for (_, pw) in form.current_passwords.values_mut() {
        zeroize_string(pw);
    }
}

fn zeroize_pending_wifi(pending: &mut PendingWifi) {
    zeroize_value_passwords(&mut pending.update);
    match &mut pending.change {
        NetworkChange::Edit { password, .. } | NetworkChange::Add { password, .. } => {
            zeroize_string(password);
        }
        NetworkChange::Remove { .. } => {}
    }
}

impl Drop for WifiForm {
    fn drop(&mut self) {
        zeroize_wifi_form(self);
    }
}

impl Drop for PendingWifi {
    fn drop(&mut self) {
        zeroize_pending_wifi(self);
    }
}

fn mode_label(mode: NetworkMode) -> &'static str {
    match mode {
        NetworkMode::Default => "Ordinary",
        NetworkMode::Guest => "Guest",
        NetworkMode::Auto => "Off when Starlink is offline",
    }
}

#[derive(Clone)]
struct PendingReboot {
    dish_id: String,
    dish_name: String,
    router_id: String,
}

#[derive(Clone)]
struct PendingMeshRename {
    dish_id: String,
    dish_name: String,
    router_id: String,
    node_id: String,
    old_name: String,
    new_name: String,
    missing_message: Option<String>,
    can_send_anyway: bool,
}

#[derive(Clone)]
struct PendingDns {
    dish_id: String,
    dish_name: String,
    router_id: String,
    nameservers: Vec<String>,
}

#[derive(Default)]
pub struct RouterSettingsPage {
    dish_id: Option<String>,
    dish_name: String,
    router_id: Option<String>,
    needs_initial_read: bool,
    loaded: Option<RouterConfigState>,
    read_error: Option<String>,
    read_rx: Option<Receiver<RouterConfigReadOutcome>>,
    write_rx: Option<Receiver<RouterConfigWriteOutcome>>,
    write_target: Option<WriteTarget>,
    write_dish_id: Option<String>,
    write_dish_name: Option<String>,
    write_banner_target: Option<WriteTarget>,
    write_banner_dish: Option<String>,
    write_banner_dish_id: Option<String>,
    write_banner: Option<Banner>,
    write_banner_seen: bool,

    // WiFi networks drafts (never saved or logged; zeroized on close/cancel/send/drop).
    wifi_form: Option<WifiForm>,
    confirm_wifi: Option<PendingWifi>,

    // Mesh rename drafts
    editing_mesh_id: Option<String>,
    draft_mesh_name: String,
    mesh_error: Option<String>,
    confirm_mesh: Option<PendingMeshRename>,

    // Custom DNS drafts
    draft_dns_custom: bool,
    draft_dns: [String; MAX_NAMESERVERS],
    dns_error: Option<String>,
    confirm_dns: Option<PendingDns>,

    // Bypass mode (Part 5E)
    confirm_bypass: Option<PendingBypass>,
    bypass_confirm_text: String,
    bypass_release_rx: Option<Receiver<ReleaseBatchResult>>,
    bypass_release_status: Option<Banner>,

    // Maintenance (Part 5B)
    confirm_reboot: Option<PendingReboot>,
    rx: Option<Receiver<MaintenanceOutcome>>,
    reboot_dish_id: Option<String>,
    reboot_dish_name: Option<String>,
    banner: Option<Banner>,
    banner_seen: bool,
    debug_preview: Option<String>,
    copied_note: bool,
    demo_mode: bool,
}

impl Drop for RouterSettingsPage {
    fn drop(&mut self) {
        self.clear_wifi_secrets();
    }
}

fn draw_banner(ui: &mut egui::Ui, banner: &Banner) {
    let (color, msg) = match banner {
        Banner::Ok(m) => (good(), m.as_str()),
        Banner::Warn(m) => (amber(), m.as_str()),
        Banner::Err(m) => (critical(), m.as_str()),
    };
    status_text(ui, color, msg);
    ui.add_space(8.0);
}

impl RouterSettingsPage {
    pub fn on_open(&mut self, dish_id: Option<&str>, dish_name: &str) {
        let same_dish = self.dish_id.as_deref() == dish_id;
        self.dish_id = dish_id.map(str::to_owned);
        self.dish_name = dish_name.to_owned();
        if !same_dish {
            self.clear_dish_drafts();
            self.loaded = None;
            self.read_error = None;
            self.read_rx = None;
            self.router_id = None;
        }
        // Keep any unseen banner (or a banner from a switch while still on the page).
        // Clear only when reopening the page with an already-seen banner.
        if self.banner_seen && self.rx.is_none() {
            self.banner = None;
            self.banner_seen = false;
        }
        if self.write_banner_seen && self.write_rx.is_none() {
            self.write_banner = None;
            self.write_banner_target = None;
            self.write_banner_dish = None;
            self.write_banner_dish_id = None;
            self.write_banner_seen = false;
        }
        if self.read_rx.is_none() && self.write_rx.is_none() {
            self.needs_initial_read = true;
        }
        self.demo_mode = false;
    }

    pub fn seed_demo(
        &mut self,
        dish_id: &str,
        dish_name: &str,
        router_id: &str,
        config: RouterConfigState,
    ) {
        self.dish_id = Some(dish_id.to_owned());
        self.dish_name = dish_name.to_owned();
        self.router_id = Some(router_id.to_owned());
        self.clear_dish_drafts();
        self.sync_dns_drafts(&config);
        self.loaded = Some(config);
        self.read_error = None;
        self.read_rx = None;
        self.demo_mode = true;
        self.needs_initial_read = false;
    }

    fn clear_wifi_secrets(&mut self) {
        if let Some(mut form) = self.wifi_form.take() {
            zeroize_wifi_form(&mut form);
        }
        if let Some(mut pending) = self.confirm_wifi.take() {
            zeroize_pending_wifi(&mut pending);
        }
    }

    fn clear_dish_drafts(&mut self) {
        self.clear_wifi_secrets();
        self.confirm_reboot = None;
        self.confirm_mesh = None;
        self.confirm_dns = None;
        self.confirm_bypass = None;
        self.bypass_confirm_text.clear();
        self.bypass_release_rx = None;
        self.bypass_release_status = None;
        self.editing_mesh_id = None;
        self.draft_mesh_name.clear();
        self.mesh_error = None;
        self.dns_error = None;
        self.debug_preview = None;
        self.copied_note = false;
    }

    fn sync_dns_drafts(&mut self, cfg: &RouterConfigState) {
        self.draft_dns_custom = !cfg.nameservers.is_empty();
        self.draft_dns = Default::default();
        for (i, addr) in cfg.nameservers.iter().take(MAX_NAMESERVERS).enumerate() {
            self.draft_dns[i] = addr.clone();
        }
        self.dns_error = None;
    }

    pub fn poll_background(&mut self) {
        if let Some(rx) = &self.read_rx
            && let Ok(outcome) = rx.try_recv()
        {
            self.read_rx = None;
            match outcome {
                RouterConfigReadOutcome::Loaded {
                    dish_id,
                    router_id,
                    config,
                } => {
                    if self.dish_id.as_deref() == Some(dish_id.as_str()) {
                        self.router_id = Some(router_id);
                        self.read_error = None;
                        self.sync_dns_drafts(&config);
                        self.loaded = Some(config);
                    }
                }
                RouterConfigReadOutcome::Failed { dish_id, message } => {
                    if self.dish_id.as_deref() == Some(dish_id.as_str()) {
                        self.read_error = Some(message);
                    }
                }
                RouterConfigReadOutcome::SignedOut => {
                    self.read_error = Some("Your Starlink login expired. Sign in again.".into());
                }
                RouterConfigReadOutcome::DishSwitched => {}
            }
        }

        if let Some(rx) = &self.write_rx
            && let Ok(outcome) = rx.try_recv()
        {
            let target = self.write_target.take();
            self.write_dish_id = None;
            self.write_dish_name = None;
            self.write_rx = None;
            self.write_banner_seen = false;
            self.write_banner_target = target;
            let update_dns = target == Some(WriteTarget::Dns);
            match outcome {
                RouterConfigWriteOutcome::Saved {
                    dish_id,
                    dish_name,
                    config,
                    message,
                } => {
                    if self.dish_id.as_deref() == Some(dish_id.as_str()) {
                        if update_dns {
                            self.sync_dns_drafts(&config);
                        }
                        self.loaded = Some(config);
                        self.read_error = None;
                        if target == Some(WriteTarget::Mesh) {
                            self.editing_mesh_id = None;
                            self.draft_mesh_name.clear();
                        } else if target == Some(WriteTarget::Wifi) {
                            self.clear_wifi_secrets();
                        }
                    }
                    self.write_banner_dish = Some(dish_name.clone());
                    self.write_banner_dish_id = Some(dish_id);
                    self.write_banner = Some(Banner::Ok(format!("{dish_name}: {message}")));
                }
                RouterConfigWriteOutcome::NeedsConfirmMissingMesh {
                    dish_id,
                    dish_name,
                    router_id,
                    node_id,
                    display_name,
                    message,
                    can_send_anyway,
                } => {
                    if self.dish_id.as_deref() == Some(dish_id.as_str()) {
                        let old_name = self
                            .loaded
                            .as_ref()
                            .and_then(|c| c.mesh_nodes.iter().find(|n| n.id == node_id))
                            .map(|n| n.display_name.clone())
                            .unwrap_or_else(|| "Mesh node".into());
                        self.confirm_mesh = Some(PendingMeshRename {
                            dish_id,
                            dish_name,
                            router_id,
                            node_id,
                            old_name,
                            new_name: display_name,
                            missing_message: Some(message),
                            can_send_anyway,
                        });
                    } else {
                        self.write_banner_dish = Some(dish_name.clone());
                        self.write_banner_dish_id = Some(dish_id);
                        self.write_banner = Some(Banner::Warn(format!(
                            "{dish_name}: {message} Because you switched dishes, nothing was sent."
                        )));
                    }
                }
                RouterConfigWriteOutcome::NoEffect {
                    dish_id,
                    dish_name,
                    config,
                    message,
                } => {
                    if self.dish_id.as_deref() == Some(dish_id.as_str()) {
                        if update_dns {
                            self.sync_dns_drafts(&config);
                        }
                        self.loaded = Some(config);
                        self.read_error = None;
                    }
                    self.write_banner_dish = Some(dish_name.clone());
                    self.write_banner_dish_id = Some(dish_id);
                    self.write_banner = Some(Banner::Warn(format!("{dish_name}: {message}")));
                }
                RouterConfigWriteOutcome::Unconfirmed {
                    dish_id,
                    dish_name,
                    read_back,
                    message,
                } => {
                    if let Some(cfg) = read_back
                        && self.dish_id.as_deref() == Some(dish_id.as_str())
                    {
                        if update_dns {
                            self.sync_dns_drafts(&cfg);
                        }
                        self.loaded = Some(cfg);
                        self.read_error = None;
                    }
                    self.write_banner_dish = Some(dish_name.clone());
                    self.write_banner_dish_id = Some(dish_id);
                    self.write_banner = Some(Banner::Warn(format!("{dish_name}: {message}")));
                }
                RouterConfigWriteOutcome::Refused {
                    dish_id,
                    dish_name,
                    message,
                } => {
                    let label = if dish_name.is_empty() {
                        dish_id.clone()
                    } else {
                        dish_name
                    };
                    self.write_banner_dish = Some(label.clone());
                    self.write_banner_dish_id = Some(dish_id);
                    self.write_banner = Some(Banner::Err(format!("{label}: {message}")));
                }
                RouterConfigWriteOutcome::DishSwitched { dish_id, dish_name } => {
                    let label = if dish_name.is_empty() {
                        dish_id.clone()
                    } else {
                        dish_name
                    };
                    self.write_banner_dish = Some(label.clone());
                    self.write_banner_dish_id = Some(dish_id);
                    self.write_banner = Some(Banner::Warn(format!(
                        "{label}: Cancelled because you switched dishes."
                    )));
                }
            }
        }

        if let Some(rx) = &self.rx
            && let Ok(outcome) = rx.try_recv()
        {
            self.rx = None;
            self.reboot_dish_id = None;
            self.reboot_dish_name = None;
            self.banner_seen = false;
            self.banner = Some(match outcome {
                MaintenanceOutcome::Sent {
                    dish_name, message, ..
                } => Banner::Ok(format!("{dish_name}: {message}")),
                MaintenanceOutcome::Unconfirmed {
                    dish_name, message, ..
                } => Banner::Warn(format!("{dish_name}: {message}")),
                MaintenanceOutcome::Refused {
                    dish_name, message, ..
                } => Banner::Err(format!("{dish_name}: {message}")),
                MaintenanceOutcome::Cancelled { dish_name, message } => {
                    Banner::Warn(format!("{dish_name}: {message}"))
                }
            });
        }

        if let Some(rx) = &self.bypass_release_rx {
            match rx.try_recv() {
                Ok(res) => {
                    self.bypass_release_rx = None;
                    if res.still_paused.is_empty() {
                        let count = res.released.len();
                        let msg = if count == 0 {
                            "No devices needed to be released.".to_owned()
                        } else if count == 1 {
                            format!("Released {} from rule pause.", res.released[0])
                        } else {
                            format!("Released {} devices from rule pause.", count)
                        };
                        self.bypass_release_status = Some(Banner::Ok(msg));
                    } else {
                        let still: Vec<String> = res
                            .still_paused
                            .iter()
                            .map(|(name, why)| format!("{name} ({why})"))
                            .collect();
                        self.bypass_release_status =
                            Some(Banner::Warn(format!("Still paused: {}", still.join(", "))));
                    }
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.bypass_release_rx = None;
                    self.bypass_release_status = Some(Banner::Err(
                        "Could not finish releasing paused devices.".into(),
                    ));
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
        }
    }

    pub fn open_debug_preview(
        &mut self,
        dish_status: &Value,
        router_status: Option<&Value>,
        active_alerts: &[String],
        client_count: Option<usize>,
    ) {
        self.copied_note = false;
        self.debug_preview = Some(build_debug_json(
            dish_status,
            None,
            router_status,
            active_alerts,
            client_count,
        ));
    }

    fn switch_dish(&mut self, dish_id: Option<&str>, dish_name: &str) {
        self.dish_id = dish_id.map(str::to_owned);
        self.dish_name = dish_name.to_owned();
        self.router_id = None;
        self.loaded = None;
        self.read_error = None;
        self.read_rx = None;
        self.clear_dish_drafts();
        self.needs_initial_read = true;
        // Keep `banner` and `write_banner` (with dish name) visible across dish switches
        // until the user leaves the page or starts another change.
    }

    #[allow(clippy::too_many_arguments)]
    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        signed_in: bool,
        login_expired: bool,
        dish_id: Option<&str>,
        dish_name: &str,
        router_id: Option<&str>,
        router_bypass: bool,
        dish_off_reason: Option<&str>,
        waiting_lock: bool,
        dish_status: &Value,
        router_status: Option<&Value>,
        active_alerts: &[String],
        client_count: Option<usize>,
        prefs_folder: Option<&Path>,
        account: Option<&AccountFeed>,
    ) {
        if self.dish_id.as_deref() != dish_id {
            self.switch_dish(dish_id, dish_name);
        } else {
            self.dish_name = dish_name.to_owned();
        }
        self.poll_background();

        // Read `wifiGetConfig` once when the page opens (no polling), including while bypassed
        // so the user can see and turn off bypass mode.
        if self.needs_initial_read
            && signed_in
            && !login_expired
            && dish_off_reason.is_none()
            && let (Some(feed), Some(did), Some(rid)) = (account, dish_id, router_id)
            && self.read_rx.is_none()
            && self.write_rx.is_none()
        {
            self.needs_initial_read = false;
            self.router_id = Some(rid.to_owned());
            let (tx, rx) = channel();
            self.read_rx = Some(rx);
            feed.read_router_config(did.to_owned(), rid.to_owned(), tx);
        }

        let is_bypass = self
            .loaded
            .as_ref()
            .map(|c| c.bypass_mode)
            .unwrap_or(router_bypass);
        let can_write_bypass = signed_in
            && !login_expired
            && dish_off_reason.is_none()
            && router_id.is_some()
            && dish_id.is_some()
            && self.write_rx.is_none()
            && self.rx.is_none();
        let can_write = can_write_bypass && !is_bypass;

        let banner_is_other_dish = self
            .write_banner_dish_id
            .as_deref()
            .zip(self.dish_id.as_deref())
            .is_some_and(|(banner_id, cur_id)| banner_id != cur_id);

        egui::ScrollArea::vertical()
            .id_salt("router_settings_scroll")
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        RichText::new(format!("Router settings — {}", self.dish_name))
                            .size(18.0)
                            .strong()
                            .color(text()),
                    );
                    if self.read_rx.is_some() {
                        ui.add_space(6.0);
                        ui.spinner();
                        ui.label(RichText::new("Reading settings…").color(muted()).size(12.5));
                    }
                });
                ui.add_space(6.0);

                if login_expired {
                    status_text(
                        ui,
                        amber(),
                        "Your Starlink login expired. Sign in again to manage router settings.",
                    );
                    ui.add_space(10.0);
                } else if self.demo_mode {
                    status_text(
                        ui,
                        amber(),
                        "Demo mode — showing sample router settings. Changes are disabled because demo mode contacts nothing on the network.",
                    );
                    ui.add_space(10.0);
                } else if !signed_in {
                    status_text(
                        ui,
                        muted(),
                        "Sign in to your Starlink account to view or change router settings.",
                    );
                    ui.add_space(10.0);
                } else if is_bypass {
                    status_text(
                        ui,
                        amber(),
                        "This router is in bypass mode, so Starlink router settings (mesh names, custom DNS, and reboot) do not apply here.",
                    );
                    ui.add_space(10.0);
                } else if let Some(why) = dish_off_reason {
                    status_text(
                        ui,
                        amber(),
                        &format!(
                            "Router settings can't be changed right now: {why} Uplook never saves changes to send later."
                        ),
                    );
                    ui.add_space(10.0);
                }

                // If a change finished for a different dish after switching, show it at the top.
                if banner_is_other_dish && let Some(banner) = &self.write_banner {
                    self.write_banner_seen = true;
                    draw_banner(ui, banner);
                }

                if let Some(err) = &self.read_error {
                    status_text(ui, amber(), err);
                    ui.add_space(10.0);
                }

                // 1. Read-only router details: firmware, country.
                card(ui, "Router details", |ui| {
                    let fw = router_status
                        .and_then(|s| s["deviceInfo"]["softwareVersion"].as_str())
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or("Open Network to load this");
                    let country = self
                        .loaded
                        .as_ref()
                        .and_then(|c| c.country_code.as_deref())
                        .or_else(|| {
                            router_status
                                .and_then(|s| s["deviceInfo"]["countryCode"].as_str())
                                .filter(|s| !s.trim().is_empty())
                        })
                        .unwrap_or("Unknown");
                    fact(ui, "Firmware", fw, text());
                    fact(ui, "Country", country, text());
                    if router_id.is_none() && signed_in && !login_expired && !is_bypass {
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new(
                                "Main router is not known yet. Open Network or wait for the next check.",
                            )
                            .color(muted())
                            .size(12.0),
                        );
                    }
                });

                ui.add_space(14.0);

                // 2. WiFi networks (Part 5D).
                self.render_wifi_card(
                    ui,
                    can_write,
                    waiting_lock,
                    banner_is_other_dish,
                    dish_id,
                    router_id,
                );

                ui.add_space(14.0);

                // 3. Mesh nodes (read-only trust state + rename).
                card(ui, "Mesh nodes", |ui| {
                    if self.write_target == Some(WriteTarget::Mesh) {
                        let suffix = self
                            .write_dish_name
                            .as_deref()
                            .filter(|_| self.write_dish_id.as_deref() != self.dish_id.as_deref())
                            .map_or_else(String::new, |n| format!(" ({n})"));
                        if waiting_lock {
                            ui.horizontal(|ui| {
                                ui.spinner();
                                ui.label(
                                    RichText::new(format!("Waiting for a rule to finish{suffix}…"))
                                        .color(amber()),
                                );
                            });
                            ui.add_space(6.0);
                        } else if self.write_rx.is_some() {
                            ui.horizontal(|ui| {
                                ui.spinner();
                                ui.label(
                                    RichText::new(format!("Saving mesh node name{suffix}…"))
                                        .color(muted()),
                                );
                            });
                            ui.add_space(6.0);
                        }
                    }
                    if !banner_is_other_dish
                        && self.write_banner_target == Some(WriteTarget::Mesh)
                        && let Some(banner) = &self.write_banner
                    {
                        self.write_banner_seen = true;
                        draw_banner(ui, banner);
                    }

                    if let Some(cfg) = &self.loaded {
                        if let Some(map) = &cfg.mesh_configs {
                            if map.is_empty() {
                                ui.label(
                                    RichText::new("No mesh nodes are connected to this router.")
                                        .color(muted())
                                        .size(12.5),
                                );
                            } else {
                                for node in &cfg.mesh_nodes {
                                    let is_editing =
                                        self.editing_mesh_id.as_deref() == Some(node.id.as_str());
                                    ui.horizontal_wrapped(|ui| {
                                        ui.spacing_mut().item_spacing.x = 10.0;
                                        ui.label(
                                            RichText::new(&node.display_name)
                                                .strong()
                                                .color(text())
                                                .size(13.5),
                                        );
                                        let trust_color = match node.auth_label.as_str() {
                                            "Trusted" => good(),
                                            "Not trusted" => critical(),
                                            "New (not yet trusted)" => amber(),
                                            _ => muted(),
                                        };
                                        ui.label(
                                            RichText::new(&node.auth_label)
                                                .color(trust_color)
                                                .size(12.0),
                                        );
                                        if !is_editing {
                                            ui.add_enabled_ui(can_write, |ui| {
                                                if text_button(ui, "Rename").clicked() {
                                                    self.editing_mesh_id = Some(node.id.clone());
                                                    self.draft_mesh_name =
                                                        node.display_name.clone();
                                                    self.mesh_error = None;
                                                }
                                            });
                                        }
                                    });
                                    if is_editing {
                                        ui.add_space(4.0);
                                        ui.horizontal_wrapped(|ui| {
                                            ui.spacing_mut().item_spacing.x = 8.0;
                                            ui.add_enabled_ui(can_write, |ui| {
                                                ui.add(
                                                    egui::TextEdit::singleline(
                                                        &mut self.draft_mesh_name,
                                                    )
                                                    .desired_width(220.0)
                                                    .hint_text("Mesh node name"),
                                                );
                                                if primary_button(ui, "Save name").clicked() {
                                                    let trimmed =
                                                        self.draft_mesh_name.trim().to_owned();
                                                    if mesh_name_refusal(&trimmed).is_some() {
                                                        self.mesh_error = Some(
                                                            "Enter a name for this mesh node."
                                                                .into(),
                                                        );
                                                    } else if let (Some(did), Some(rid)) =
                                                        (dish_id, router_id)
                                                    {
                                                        self.mesh_error = None;
                                                        self.confirm_mesh =
                                                            Some(PendingMeshRename {
                                                                dish_id: did.to_owned(),
                                                                dish_name: self.dish_name.clone(),
                                                                router_id: rid.to_owned(),
                                                                node_id: node.id.clone(),
                                                                old_name: node.display_name.clone(),
                                                                new_name: trimmed,
                                                                missing_message: None,
                                                                can_send_anyway: false,
                                                            });
                                                    }
                                                }
                                                if text_button(ui, "Cancel").clicked() {
                                                    self.editing_mesh_id = None;
                                                    self.draft_mesh_name.clear();
                                                    self.mesh_error = None;
                                                }
                                            });
                                        });
                                        if let Some(err) = &self.mesh_error {
                                            ui.label(
                                                RichText::new(err).color(critical()).size(12.0),
                                            );
                                        }
                                    }
                                    ui.add_space(6.0);
                                }
                            }
                        } else {
                            ui.label(
                                RichText::new("Unknown — your router did not list its mesh nodes.")
                                    .color(muted())
                                    .size(12.5),
                            );
                        }
                    } else if self.read_rx.is_some() {
                        ui.label(RichText::new("Loading mesh nodes…").color(muted()).size(12.5));
                    } else {
                        ui.label(RichText::new("Unknown").color(muted()).size(12.5));
                    }
                });

                ui.add_space(14.0);

                // 3. Custom DNS (Automatic / Starlink available when state is unknown or custom).
                card(ui, "DNS servers", |ui| {
                    let current_is_automatic = self
                        .loaded
                        .as_ref()
                        .is_some_and(|c| c.nameservers.is_empty());
                    let current_label = match &self.loaded {
                        Some(cfg) if cfg.nameservers.is_empty() => {
                            "Automatic (Starlink)".to_owned()
                        }
                        Some(cfg) => cfg.nameservers.join(", "),
                        None => "Unknown".to_owned(),
                    };
                    fact(ui, "Current setting", &current_label, text());
                    ui.add_space(6.0);

                    if self.write_target == Some(WriteTarget::Dns) {
                        let suffix = self
                            .write_dish_name
                            .as_deref()
                            .filter(|_| self.write_dish_id.as_deref() != self.dish_id.as_deref())
                            .map_or_else(String::new, |n| format!(" ({n})"));
                        if waiting_lock {
                            ui.horizontal(|ui| {
                                ui.spinner();
                                ui.label(
                                    RichText::new(format!("Waiting for a rule to finish{suffix}…"))
                                        .color(amber()),
                                );
                            });
                            ui.add_space(6.0);
                        } else if self.write_rx.is_some() {
                            ui.horizontal(|ui| {
                                ui.spinner();
                                ui.label(
                                    RichText::new(format!("Saving DNS setting{suffix}…"))
                                        .color(muted()),
                                );
                            });
                            ui.add_space(6.0);
                        }
                    }
                    if !banner_is_other_dish
                        && self.write_banner_target == Some(WriteTarget::Dns)
                        && let Some(banner) = &self.write_banner
                    {
                        self.write_banner_seen = true;
                        draw_banner(ui, banner);
                    }

                    ui.add_enabled_ui(can_write, |ui| {
                        ui.radio_value(
                            &mut self.draft_dns_custom,
                            false,
                            "Automatic (Starlink)",
                        );
                        ui.radio_value(
                            &mut self.draft_dns_custom,
                            true,
                            "Custom DNS servers (up to 4 IP addresses)",
                        );
                        if self.draft_dns_custom {
                            ui.add_space(6.0);
                            for (i, slot) in self.draft_dns.iter_mut().enumerate() {
                                ui.horizontal(|ui| {
                                    ui.label(
                                        RichText::new(format!("Server {}", i + 1))
                                            .color(muted())
                                            .size(12.5),
                                    );
                                    ui.add(
                                        egui::TextEdit::singleline(slot)
                                            .desired_width(220.0)
                                            .hint_text(if i == 0 {
                                                "e.g. 1.1.1.1"
                                            } else {
                                                "Optional"
                                            }),
                                    );
                                });
                            }
                        }
                        if let Some(err) = &self.dns_error {
                            ui.add_space(4.0);
                            ui.label(RichText::new(err).color(critical()).size(12.0));
                        }
                        ui.add_space(8.0);
                        let btn_label = if self.draft_dns_custom {
                            "Save DNS servers"
                        } else {
                            "Use Automatic (Starlink)"
                        };
                        let btn_enabled = self.draft_dns_custom || !current_is_automatic;
                        if ui
                            .add_enabled_ui(btn_enabled, |ui| primary_button(ui, btn_label))
                            .inner
                            .clicked()
                            && let (Some(did), Some(rid)) = (dish_id, router_id)
                        {
                            if self.draft_dns_custom {
                                let raw_list: Vec<String> = self
                                    .draft_dns
                                    .iter()
                                    .map(|s| s.trim().to_owned())
                                    .filter(|s| !s.is_empty())
                                    .collect();
                                if raw_list.is_empty() {
                                    self.dns_error = Some(
                                        "Enter at least one DNS address, or choose Automatic (Starlink)."
                                            .into(),
                                    );
                                } else if let Some(clean) = normalize_nameservers(&raw_list) {
                                    self.dns_error = None;
                                    self.confirm_dns = Some(PendingDns {
                                        dish_id: did.to_owned(),
                                        dish_name: self.dish_name.clone(),
                                        router_id: rid.to_owned(),
                                        nameservers: clean,
                                    });
                                } else {
                                    self.dns_error = Some(
                                        "Enter up to 4 valid IPv4 or IPv6 addresses.".into(),
                                    );
                                }
                            } else {
                                self.dns_error = None;
                                self.confirm_dns = Some(PendingDns {
                                    dish_id: did.to_owned(),
                                    dish_name: self.dish_name.clone(),
                                    router_id: rid.to_owned(),
                                    nameservers: Vec::new(),
                                });
                            }
                        }
                    });
                });

                ui.add_space(20.0);

                // 4. Bypass mode (Part 5E).
                self.render_bypass_card(
                    ui,
                    is_bypass,
                    router_bypass,
                    can_write_bypass,
                    waiting_lock,
                    banner_is_other_dish,
                    dish_id,
                    router_id,
                );

                ui.add_space(14.0);

                // 5. Maintenance at the bottom, away from everyday settings.
                card(ui, "Maintenance", |ui| {
                    if self.rx.is_some() {
                        let suffix = self
                            .reboot_dish_name
                            .as_deref()
                            .filter(|_| self.reboot_dish_id.as_deref() != self.dish_id.as_deref())
                            .map_or_else(String::new, |n| format!(" ({n})"));
                        if waiting_lock {
                            ui.horizontal(|ui| {
                                ui.spinner();
                                ui.label(
                                    RichText::new(format!("Waiting for a rule to finish{suffix}…"))
                                        .color(amber()),
                                );
                            });
                            ui.add_space(6.0);
                        } else {
                            ui.horizontal(|ui| {
                                ui.spinner();
                                ui.label(
                                    RichText::new(format!("Sending router command{suffix}…"))
                                        .color(muted()),
                                );
                            });
                            ui.add_space(6.0);
                        }
                    }
                    if let Some(banner) = &self.banner {
                        self.banner_seen = true;
                        draw_banner(ui, banner);
                    }
                    ui.label(
                        RichText::new(
                            "Rebooting the router interrupts WiFi and wired internet. \
                             Copy debug data uses only information already in memory and removes personal details.",
                        )
                        .color(muted())
                        .size(12.5),
                    );
                    ui.add_space(10.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing.x = 10.0;
                        ui.add_enabled_ui(can_write, |ui| {
                            if outlined_button(ui, "Reboot router").clicked()
                                && let (Some(did), Some(rid)) = (dish_id, router_id)
                            {
                                self.confirm_reboot = Some(PendingReboot {
                                    dish_id: did.to_owned(),
                                    dish_name: self.dish_name.clone(),
                                    router_id: rid.to_owned(),
                                });
                            }
                        });
                        if outlined_button(ui, "Copy debug data").clicked() {
                            self.open_debug_preview(
                                dish_status,
                                router_status,
                                active_alerts,
                                client_count,
                            );
                        }
                    });
                });
            });

        // Confirmation: WiFi network change (Part 5D).
        self.show_wifi_confirm_modal(ui, account);

        // Confirmation: Bypass mode (Part 5E).
        self.show_bypass_confirm_modal(ui, prefs_folder, account);

        // Confirmation: Mesh node rename (and missing-node guard).
        if let Some(pending) = self.confirm_mesh.clone() {
            if self.dish_id.as_deref() != Some(pending.dish_id.as_str()) {
                self.confirm_mesh = None;
            } else {
                let mut close = false;
                let is_missing_guard = pending.missing_message.is_some();
                let modal = egui::Modal::new(egui::Id::unique("confirm_mesh_rename"))
                    .frame(modal_frame())
                    .show(ui.ctx(), |ui| {
                        ui.set_width((ui.ctx().content_rect().width() - 80.0).clamp(300.0, 440.0));
                        let title = if is_missing_guard {
                            "Mesh nodes missing from router list"
                        } else {
                            "Rename mesh node?"
                        };
                        ui.label(RichText::new(title).size(17.0).strong().color(text()));
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new(format!("Dish: {}", pending.dish_name))
                                .size(12.5)
                                .color(muted()),
                        );
                        ui.add_space(8.0);
                        if let Some(msg) = &pending.missing_message {
                            ui.label(RichText::new(msg).color(amber()).size(13.0));
                        } else {
                            ui.label(
                                RichText::new(format!(
                                    "\"{}\" will be renamed to \"{}\".",
                                    pending.old_name, pending.new_name
                                ))
                                .color(text())
                                .size(13.0),
                            );
                            ui.add_space(4.0);
                            ui.label(
                                RichText::new("Every other mesh node will be sent back unchanged.")
                                    .color(muted())
                                    .size(12.0),
                            );
                        }
                        ui.add_space(16.0);
                        ui.horizontal(|ui| {
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    ui.spacing_mut().item_spacing.x = 10.0;
                                    if is_missing_guard && !pending.can_send_anyway {
                                        if primary_button(ui, "Close").clicked() {
                                            close = true;
                                        }
                                    } else {
                                        let confirm_label = if is_missing_guard {
                                            "Send anyway"
                                        } else {
                                            "Rename node"
                                        };
                                        if primary_button(ui, confirm_label).clicked()
                                            && self.write_rx.is_none()
                                            && let Some(feed) = account
                                        {
                                            self.write_banner = None;
                                            self.write_banner_target = None;
                                            self.write_banner_dish = None;
                                            self.write_banner_dish_id = None;
                                            self.write_banner_seen = false;
                                            self.write_target = Some(WriteTarget::Mesh);
                                            self.write_dish_id = Some(pending.dish_id.clone());
                                            self.write_dish_name = Some(pending.dish_name.clone());
                                            let (tx, rx) = channel();
                                            self.write_rx = Some(rx);
                                            feed.rename_mesh_node(
                                                pending.dish_id.clone(),
                                                pending.dish_name.clone(),
                                                pending.router_id.clone(),
                                                pending.node_id.clone(),
                                                pending.new_name.clone(),
                                                is_missing_guard,
                                                tx,
                                            );
                                            close = true;
                                        }
                                        if text_button(ui, "Cancel").clicked() {
                                            close = true;
                                        }
                                    }
                                },
                            );
                        });
                    });
                if close || modal.should_close() {
                    self.confirm_mesh = None;
                }
            }
        }

        // Confirmation: Custom DNS / Automatic (Starlink).
        if let Some(pending) = self.confirm_dns.clone() {
            if self.dish_id.as_deref() != Some(pending.dish_id.as_str()) {
                self.confirm_dns = None;
            } else {
                let mut close = false;
                let modal = egui::Modal::new(egui::Id::unique("confirm_custom_dns"))
                    .frame(modal_frame())
                    .show(ui.ctx(), |ui| {
                        ui.set_width((ui.ctx().content_rect().width() - 80.0).clamp(300.0, 440.0));
                        let title = if pending.nameservers.is_empty() {
                            "Switch DNS to Automatic (Starlink)?"
                        } else {
                            "Save custom DNS servers?"
                        };
                        ui.label(RichText::new(title).size(17.0).strong().color(text()));
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new(format!("Dish: {}", pending.dish_name))
                                .size(12.5)
                                .color(muted()),
                        );
                        ui.add_space(8.0);
                        if pending.nameservers.is_empty() {
                            ui.label(
                                RichText::new("Custom DNS will be turned off and your router will use Starlink's DNS.")
                                    .color(text())
                                    .size(13.0),
                            );
                        } else {
                            ui.label(
                                RichText::new("Exact DNS addresses to save:")
                                    .color(muted())
                                    .size(12.5),
                            );
                            ui.add_space(4.0);
                            for addr in &pending.nameservers {
                                ui.label(RichText::new(addr).monospace().strong().color(text()));
                            }
                            ui.add_space(8.0);
                            ui.label(
                                RichText::new(
                                    "A wrong DNS address can stop websites loading for everyone on this router. You can switch back from Uplook using another internet connection, such as a phone hotspot.",
                                )
                                .color(amber())
                                .size(12.5),
                            );
                        }
                        ui.add_space(16.0);
                        ui.horizontal(|ui| {
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                ui.spacing_mut().item_spacing.x = 10.0;
                                let label = if pending.nameservers.is_empty() {
                                    "Use Automatic"
                                } else {
                                    "Save DNS"
                                };
                                if primary_button(ui, label).clicked()
                                    && self.write_rx.is_none()
                                    && let Some(feed) = account
                                {
                                    self.write_banner = None;
                                    self.write_banner_target = None;
                                    self.write_banner_dish = None;
                                    self.write_banner_dish_id = None;
                                    self.write_banner_seen = false;
                                    self.write_target = Some(WriteTarget::Dns);
                                    self.write_dish_id = Some(pending.dish_id.clone());
                                    self.write_dish_name = Some(pending.dish_name.clone());
                                    let (tx, rx) = channel();
                                    self.write_rx = Some(rx);
                                    feed.set_custom_dns(
                                        pending.dish_id.clone(),
                                        pending.dish_name.clone(),
                                        pending.router_id.clone(),
                                        pending.nameservers.clone(),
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
                    self.confirm_dns = None;
                }
            }
        }

        // Confirmation modal: Reboot router (close if dish changes).
        if let Some(pending) = self.confirm_reboot.clone() {
            if self.dish_id.as_deref() != Some(pending.dish_id.as_str()) {
                self.confirm_reboot = None;
            } else {
                let mut close = false;
                let modal = egui::Modal::new(egui::Id::unique("confirm_router_reboot"))
                    .frame(modal_frame())
                    .show(ui.ctx(), |ui| {
                        ui.set_width((ui.ctx().content_rect().width() - 80.0).clamp(300.0, 420.0));
                        ui.label(
                            RichText::new(format!("Reboot router for {}?", pending.dish_name))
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
                        ui.label(
                            RichText::new(
                                "WiFi and wired internet stop for about 1 to 2 minutes while the router restarts.",
                            )
                            .color(amber())
                            .size(13.0),
                        );
                        ui.add_space(16.0);
                        ui.horizontal(|ui| {
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                ui.spacing_mut().item_spacing.x = 10.0;
                                if primary_button(ui, "Reboot router").clicked()
                                    && self.rx.is_none()
                                    && let Some(feed) = account
                                {
                                    self.banner = None;
                                    self.banner_seen = false;
                                    self.reboot_dish_id = Some(pending.dish_id.clone());
                                    self.reboot_dish_name = Some(pending.dish_name.clone());
                                    let (tx, rx) = channel();
                                    self.rx = Some(rx);
                                    feed.run_maintenance(
                                        pending.dish_id.clone(),
                                        pending.dish_name.clone(),
                                        MaintenanceAction::RebootRouter {
                                            router_id: pending.router_id.clone(),
                                        },
                                        None,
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
                    self.confirm_reboot = None;
                }
            }
        }

        // Redacted debug data preview modal.
        show_debug_modal(ui, &mut self.debug_preview, &mut self.copied_note);
    }

    fn render_wifi_card(
        &mut self,
        ui: &mut egui::Ui,
        can_write: bool,
        waiting_lock: bool,
        banner_is_other_dish: bool,
        dish_id: Option<&str>,
        router_id: Option<&str>,
    ) {
        let mut cancel_form = false;
        let mut open_confirm: Option<PendingWifi> = None;
        let mut open_form: Option<WifiForm> = None;

        card(ui, "WiFi networks", |ui| {
            if self.write_target == Some(WriteTarget::Wifi) {
                let suffix = self
                    .write_dish_name
                    .as_deref()
                    .filter(|_| self.write_dish_id.as_deref() != self.dish_id.as_deref())
                    .map_or_else(String::new, |n| format!(" ({n})"));
                if waiting_lock {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(
                            RichText::new(format!("Waiting for a rule to finish{suffix}…"))
                                .color(amber()),
                        );
                    });
                    ui.add_space(6.0);
                } else if self.write_rx.is_some() {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(
                            RichText::new(format!(
                                "Waiting about 45 seconds for WiFi to restart before checking{suffix}…"
                            ))
                            .color(muted()),
                        );
                    });
                    ui.add_space(6.0);
                }
            }
            if !banner_is_other_dish
                && self.write_banner_target == Some(WriteTarget::Wifi)
                && let Some(banner) = &self.write_banner
            {
                self.write_banner_seen = true;
                draw_banner(ui, banner);
            }

            if let Some(cfg) = &self.loaded {
                if let Some(raw_nets) = &cfg.networks {
                    if raw_nets.is_empty() {
                        ui.label(
                            RichText::new("No WiFi networks were reported by this router.")
                                .color(muted())
                                .size(12.5),
                        );
                    } else {
                        let summaries = summarize_networks(raw_nets);
                        let all_recognized = summaries.len() == raw_nets.len();
                        if !all_recognized {
                            status_text(
                                ui,
                                amber(),
                                "One or more WiFi networks aren't recognized, so WiFi editing is disabled to keep your settings safe.",
                            );
                            ui.add_space(6.0);
                        }
                        for net in &summaries {
                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing.x = 8.0;
                                ui.label(
                                    RichText::new(&net.options.ssid)
                                        .strong()
                                        .color(text())
                                        .size(13.5),
                                );
                                if net.main {
                                    ui.label(RichText::new("Main").color(good()).size(11.5));
                                }
                                if net.options.mode != NetworkMode::Default {
                                    ui.label(
                                        RichText::new(mode_label(net.options.mode))
                                            .color(amber())
                                            .size(11.5),
                                    );
                                }
                                if net.options.hidden {
                                    ui.label(RichText::new("Hidden").color(muted()).size(11.5));
                                }
                                if let Some(sub) = &net.subnet {
                                    ui.label(RichText::new(sub).color(muted()).size(12.0));
                                }
                                if let Some(split) = &net.options.split_ssid {
                                    ui.label(
                                        RichText::new(format!("2.4 GHz: {split}"))
                                            .color(muted())
                                            .size(12.0),
                                    );
                                }
                                let can_edit_row = can_write
                                    && all_recognized
                                    && net.editable
                                    && self.wifi_form.is_none();
                                if !net.editable {
                                    ui.label(
                                        RichText::new("Not editable in Uplook")
                                            .color(muted())
                                            .size(11.5),
                                    );
                                } else if ui
                                    .add_enabled_ui(can_edit_row, |ui| text_button(ui, "Edit"))
                                    .inner
                                    .clicked()
                                {
                                    let mut current_passwords = BTreeMap::new();
                                    for (dom, name) in passwords_needed(raw_nets, Some(&net.domain))
                                    {
                                        current_passwords.insert(
                                            dom.to_owned(),
                                            (name.to_owned(), String::new()),
                                        );
                                    }
                                    open_form = Some(WifiForm {
                                        action: WifiActionKind::Edit {
                                            domain: net.domain.clone(),
                                            original_ssid: net.options.ssid.clone(),
                                            original_subnet: net.subnet.clone(),
                                            original_split_ssid: net.options.split_ssid.clone(),
                                            original_hidden: net.options.hidden,
                                            original_mode: net.options.mode,
                                        },
                                        opened_networks: raw_nets.clone(),
                                        ssid: net.options.ssid.clone(),
                                        use_split: net.options.split_ssid.is_some(),
                                        split_ssid: net
                                            .options
                                            .split_ssid
                                            .clone()
                                            .unwrap_or_default(),
                                        hidden: net.options.hidden,
                                        mode: net.options.mode,
                                        subnet: net.subnet.clone().unwrap_or_default(),
                                        new_password: String::new(),
                                        current_passwords,
                                        error: None,
                                    });
                                }
                                if !net.main
                                    && ui
                                        .add_enabled_ui(
                                            can_write && all_recognized && self.wifi_form.is_none(),
                                            |ui| text_button(ui, "Remove"),
                                        )
                                        .inner
                                        .clicked()
                                {
                                    let mut current_passwords = BTreeMap::new();
                                    for (dom, name) in passwords_needed(raw_nets, Some(&net.domain))
                                    {
                                        current_passwords.insert(
                                            dom.to_owned(),
                                            (name.to_owned(), String::new()),
                                        );
                                    }
                                    open_form = Some(WifiForm {
                                        action: WifiActionKind::Remove {
                                            domain: net.domain.clone(),
                                            ssid: net.options.ssid.clone(),
                                        },
                                        opened_networks: raw_nets.clone(),
                                        ssid: String::new(),
                                        use_split: false,
                                        split_ssid: String::new(),
                                        hidden: false,
                                        mode: NetworkMode::Default,
                                        subnet: String::new(),
                                        new_password: String::new(),
                                        current_passwords,
                                        error: None,
                                    });
                                }
                            });
                            ui.add_space(4.0);
                        }
                        let free_subnets = subnets_available_to(raw_nets, None);
                        if !free_subnets.is_empty() && self.wifi_form.is_none() {
                            ui.add_space(4.0);
                            if ui
                                .add_enabled_ui(can_write && all_recognized, |ui| {
                                    outlined_button(ui, "Add network")
                                })
                                .inner
                                .clicked()
                            {
                                let mut current_passwords = BTreeMap::new();
                                for (dom, name) in passwords_needed(raw_nets, None) {
                                    current_passwords
                                        .insert(dom.to_owned(), (name.to_owned(), String::new()));
                                }
                                open_form = Some(WifiForm {
                                    action: WifiActionKind::Add,
                                    opened_networks: raw_nets.clone(),
                                    ssid: String::new(),
                                    use_split: false,
                                    split_ssid: String::new(),
                                    hidden: false,
                                    mode: NetworkMode::Guest,
                                    subnet: free_subnets[0].to_owned(),
                                    new_password: String::new(),
                                    current_passwords,
                                    error: None,
                                });
                            }
                        }
                    }
                } else {
                    ui.label(
                        RichText::new("Unknown — your router did not list its WiFi networks.")
                            .color(muted())
                            .size(12.5),
                    );
                }
            } else if self.read_rx.is_some() {
                ui.label(
                    RichText::new("Loading WiFi networks…")
                        .color(muted())
                        .size(12.5),
                );
            } else {
                ui.label(RichText::new("Unknown").color(muted()).size(12.5));
            }

            if let Some(form) = &mut self.wifi_form {
                ui.add_space(10.0);
                ui.separator();
                ui.add_space(8.0);
                let heading = match &form.action {
                    WifiActionKind::Edit { original_ssid, .. } => {
                        format!("Edit \"{original_ssid}\"")
                    }
                    WifiActionKind::Add => "Add WiFi network".to_owned(),
                    WifiActionKind::Remove { ssid, .. } => format!("Remove \"{ssid}\""),
                };
                ui.label(RichText::new(heading).strong().color(text()).size(14.0));
                ui.add_space(6.0);

                let allow_non_default = match &form.action {
                    WifiActionKind::Edit { domain, .. } => {
                        mode_change_allowed(&form.opened_networks, Some(domain))
                    }
                    WifiActionKind::Add => true,
                    WifiActionKind::Remove { .. } => false,
                };

                if !matches!(form.action, WifiActionKind::Remove { .. }) {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("Network name").color(muted()).size(12.5));
                        ui.add(
                            egui::TextEdit::singleline(&mut form.ssid)
                                .desired_width(220.0)
                                .hint_text("SSID (up to 32 bytes)"),
                        );
                    });
                    ui.checkbox(&mut form.use_split, "Separate 2.4 GHz network name");
                    if form.use_split {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new("2.4 GHz name").color(muted()).size(12.5));
                            ui.add(
                                egui::TextEdit::singleline(&mut form.split_ssid)
                                    .desired_width(220.0),
                            );
                        });
                    }
                    ui.checkbox(&mut form.hidden, "Hide network name");
                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new("Type").color(muted()).size(12.5));
                        ui.radio_value(&mut form.mode, NetworkMode::Default, "Ordinary");
                        ui.add_enabled_ui(allow_non_default, |ui| {
                            ui.radio_value(&mut form.mode, NetworkMode::Guest, "Guest");
                            ui.radio_value(
                                &mut form.mode,
                                NetworkMode::Auto,
                                "Off when Starlink is offline",
                            );
                        });
                    });
                    if !allow_non_default {
                        ui.label(
                            RichText::new(
                                "At least one ordinary network must remain, so this network must stay Ordinary.",
                            )
                            .color(muted())
                            .size(11.5),
                        );
                    }
                    if let WifiActionKind::Edit { domain, .. } = &form.action {
                        let available = subnets_available_to(&form.opened_networks, Some(domain));
                        if !available.is_empty() {
                            ui.horizontal(|ui| {
                                ui.label(RichText::new("Subnet").color(muted()).size(12.5));
                                egui::ComboBox::from_id_salt("wifi_subnet_combo")
                                    .selected_text(if form.subnet.is_empty() {
                                        "Keep current"
                                    } else {
                                        form.subnet.as_str()
                                    })
                                    .show_ui(ui, |ui| {
                                        for preset in available {
                                            ui.selectable_value(
                                                &mut form.subnet,
                                                preset.to_owned(),
                                                preset,
                                            );
                                        }
                                    });
                            });
                        }
                    }
                    ui.horizontal(|ui| {
                        let pw_label = match &form.action {
                            WifiActionKind::Edit { .. } => "Password (new or current)",
                            WifiActionKind::Add => "Password",
                            WifiActionKind::Remove { .. } => "",
                        };
                        ui.label(RichText::new(pw_label).color(muted()).size(12.5));
                        ui.add(
                            egui::TextEdit::singleline(&mut form.new_password)
                                .password(true)
                                .desired_width(220.0)
                                .hint_text("8–63 characters"),
                        );
                    });
                }

                if !form.current_passwords.is_empty() {
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new(
                            "Saving replaces every network on the router, and saved passwords read back as dots. Enter the current password for every network being kept. Uplook cannot check these passwords — a wrong one becomes that network's new password.",
                        )
                        .color(amber())
                        .size(12.0),
                    );
                    ui.add_space(4.0);
                    for (ssid, pw) in form.current_passwords.values_mut() {
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(format!("Current password for \"{ssid}\""))
                                    .color(muted())
                                    .size(12.5),
                            );
                            ui.add(
                                egui::TextEdit::singleline(pw)
                                    .password(true)
                                    .desired_width(200.0)
                                    .hint_text("Never saved or logged"),
                            );
                        });
                    }
                }

                if let Some(err) = &form.error {
                    ui.add_space(4.0);
                    ui.label(RichText::new(err).color(critical()).size(12.0));
                }

                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    let submit_label = match &form.action {
                        WifiActionKind::Edit { .. } => "Review changes",
                        WifiActionKind::Add => "Review new network",
                        WifiActionKind::Remove { .. } => "Review removal",
                    };
                    if primary_button(ui, submit_label).clicked()
                        && let (Some(did), Some(rid)) = (dish_id, router_id)
                    {
                        match build_pending_wifi(form, did, &self.dish_name, rid) {
                            Ok(pending) => open_confirm = Some(pending),
                            Err(msg) => form.error = Some(msg),
                        }
                    }
                    if text_button(ui, "Cancel").clicked() {
                        cancel_form = true;
                    }
                });
            }
        });

        if let Some(form) = open_form {
            self.wifi_form = Some(form);
        }
        if let Some(pending) = open_confirm {
            self.confirm_wifi = Some(pending);
        }
        if cancel_form {
            self.clear_wifi_secrets();
        }
    }

    fn show_wifi_confirm_modal(&mut self, ui: &mut egui::Ui, account: Option<&AccountFeed>) {
        if let Some(ref p) = self.confirm_wifi
            && self.dish_id.as_deref() != Some(p.dish_id.as_str())
        {
            self.clear_wifi_secrets();
            return;
        }
        if self.confirm_wifi.is_none() {
            return;
        }
        let (dish_name, changes_summary, subnet_changed) = {
            let p = self.confirm_wifi.as_ref().unwrap();
            (
                p.dish_name.clone(),
                p.changes_summary.clone(),
                p.subnet_changed,
            )
        };
        let mut close = false;
        let mut send = false;
        let modal = egui::Modal::new(egui::Id::unique("confirm_wifi_networks"))
            .frame(modal_frame())
            .show(ui.ctx(), |ui| {
                ui.set_width((ui.ctx().content_rect().width() - 80.0).clamp(320.0, 480.0));
                ui.label(
                    RichText::new("Apply WiFi network changes?")
                        .size(17.0)
                        .strong()
                        .color(text()),
                );
                ui.add_space(4.0);
                ui.label(
                    RichText::new(format!("Dish: {dish_name}"))
                        .size(12.5)
                        .color(muted()),
                );
                ui.add_space(8.0);
                ui.label(
                    RichText::new("What will change:")
                        .color(muted())
                        .size(12.5),
                );
                for line in &changes_summary {
                    ui.label(RichText::new(format!("• {line}")).color(text()).size(12.5));
                }
                ui.add_space(8.0);
                ui.label(
                    RichText::new(
                        "All WiFi on this router drops for about 45 seconds, and this computer may need to rejoin. Uplook cannot check passwords you typed — a wrong one becomes the new password.",
                    )
                    .color(amber())
                    .size(12.5),
                );
                if subnet_changed {
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new(
                            "Devices will get new addresses. Rules will not pause devices until Uplook confirms it still recognizes this computer on Network.",
                        )
                        .color(amber())
                        .size(12.0),
                    );
                }
                ui.add_space(16.0);
                ui.horizontal(|ui| {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 10.0;
                        if primary_button(ui, "Apply WiFi changes").clicked()
                            && self.write_rx.is_none()
                            && account.is_some()
                        {
                            send = true;
                        }
                        if text_button(ui, "Cancel").clicked() {
                            close = true;
                        }
                    });
                });
            });
        if send && let Some(feed) = account {
            if let Some(mut pending) = self.confirm_wifi.take() {
                self.write_banner = None;
                self.write_banner_target = None;
                self.write_banner_dish = None;
                self.write_banner_dish_id = None;
                self.write_banner_seen = false;
                self.write_target = Some(WriteTarget::Wifi);
                self.write_dish_id = Some(pending.dish_id.clone());
                self.write_dish_name = Some(pending.dish_name.clone());
                let (tx, rx) = channel();
                self.write_rx = Some(rx);
                let update = std::mem::take(&mut pending.update);
                let change = std::mem::replace(
                    &mut pending.change,
                    NetworkChange::Remove {
                        domain: String::new(),
                    },
                );
                feed.update_wifi_networks(
                    pending.dish_id.clone(),
                    pending.dish_name.clone(),
                    pending.router_id.clone(),
                    std::mem::take(&mut pending.opened_networks),
                    update,
                    change,
                    pending.password_changed,
                    pending.subnet_changed,
                    tx,
                );
            }
            self.clear_wifi_secrets();
        } else if (close || modal.should_close())
            && let Some(mut pending) = self.confirm_wifi.take()
        {
            zeroize_pending_wifi(&mut pending);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_bypass_card(
        &mut self,
        ui: &mut egui::Ui,
        is_bypass: bool,
        router_bypass: bool,
        can_write_bypass: bool,
        waiting_lock: bool,
        banner_is_other_dish: bool,
        dish_id: Option<&str>,
        router_id: Option<&str>,
    ) {
        let state_label = if is_bypass {
            "On"
        } else if self.loaded.is_some() {
            "Off"
        } else {
            "Unknown"
        };
        let state_color = if is_bypass {
            amber()
        } else if self.loaded.is_some() {
            good()
        } else {
            muted()
        };

        card(ui, "Bypass mode", |ui| {
            if self.write_target == Some(WriteTarget::Bypass) {
                let suffix = self
                    .write_dish_name
                    .as_deref()
                    .filter(|_| self.write_dish_id.as_deref() != self.dish_id.as_deref())
                    .map_or_else(String::new, |n| format!(" ({n})"));
                if waiting_lock {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(
                            RichText::new(format!("Waiting for a rule to finish{suffix}…"))
                                .color(amber()),
                        );
                    });
                    ui.add_space(6.0);
                } else if self.write_rx.is_some() {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(
                            RichText::new(format!("Updating bypass mode{suffix}…")).color(muted()),
                        );
                    });
                    ui.add_space(6.0);
                }
            }
            if !banner_is_other_dish
                && self.write_banner_target == Some(WriteTarget::Bypass)
                && let Some(banner) = &self.write_banner
            {
                self.write_banner_seen = true;
                draw_banner(ui, banner);
            }

            fact(ui, "Status", state_label, state_color);
            ui.add_space(4.0);
            ui.label(
                RichText::new(
                    "Turning bypass mode on switches off the Starlink router and its WiFi. You need your own router wired to the Starlink, and an internet connection to turn bypass mode off from Uplook (otherwise you may need to factory reset the router). Device lists, pausing, network rules, and router speed tests stop working in bypass mode.",
                )
                .color(muted())
                .size(12.5),
            );
            ui.add_space(10.0);

            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 10.0;
                if self.loaded.is_some() && !is_bypass {
                    ui.add_enabled_ui(can_write_bypass, |ui| {
                        if outlined_button(ui, "Turn on bypass mode…").clicked()
                            && let (Some(did), Some(rid)) = (dish_id, router_id)
                        {
                            self.bypass_confirm_text.clear();
                            self.bypass_release_status = None;
                            self.confirm_bypass = Some(PendingBypass {
                                dish_id: did.to_owned(),
                                dish_name: self.dish_name.clone(),
                                router_id: rid.to_owned(),
                                enable: true,
                            });
                        }
                    });
                } else if is_bypass || (self.loaded.is_none() && !router_bypass) {
                    // When bypass state is on or unknown, offer only "Turn off bypass mode".
                    ui.add_enabled_ui(can_write_bypass, |ui| {
                        if primary_button(ui, "Turn off bypass mode").clicked()
                            && let (Some(did), Some(rid)) = (dish_id, router_id)
                        {
                            self.bypass_confirm_text.clear();
                            self.bypass_release_status = None;
                            self.confirm_bypass = Some(PendingBypass {
                                dish_id: did.to_owned(),
                                dish_name: self.dish_name.clone(),
                                router_id: rid.to_owned(),
                                enable: false,
                            });
                        }
                    });
                }
            });
        });
    }

    fn show_bypass_confirm_modal(
        &mut self,
        ui: &mut egui::Ui,
        prefs_folder: Option<&Path>,
        account: Option<&AccountFeed>,
    ) {
        let Some(pending) = self.confirm_bypass.clone() else {
            return;
        };
        if self.dish_id.as_deref() != Some(pending.dish_id.as_str()) {
            self.confirm_bypass = None;
            self.bypass_confirm_text.clear();
            self.bypass_release_rx = None;
            self.bypass_release_status = None;
            return;
        }

        let mut close = false;
        let mut confirm = false;
        let modal = egui::Modal::new(egui::Id::unique("confirm_bypass_mode"))
            .frame(modal_frame())
            .show(ui.ctx(), |ui| {
                ui.set_width((ui.ctx().content_rect().width() - 80.0).clamp(310.0, 480.0));
                let title = if pending.enable {
                    format!("Turn on bypass mode for {}?", pending.dish_name)
                } else {
                    format!("Turn off bypass mode for {}?", pending.dish_name)
                };
                ui.label(RichText::new(title).size(17.0).strong().color(text()));
                ui.add_space(4.0);
                ui.label(
                    RichText::new(format!("Dish: {}", pending.dish_name))
                        .size(12.5)
                        .color(muted()),
                );
                ui.add_space(8.0);

                if pending.enable {
                    ui.label(
                        RichText::new(
                            "This switches off the Starlink router and its WiFi. You need your own router wired to the Starlink, and an internet connection to turn bypass mode off from Uplook. If that doesn't work, you may need to factory reset the router.",
                        )
                        .color(amber())
                        .size(12.5),
                    );
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new(
                            "Device lists, pausing, network rules, and router speed tests will stop working while bypass mode is on.",
                        )
                        .color(muted())
                        .size(12.5),
                    );

                    let paused = prefs_folder
                        .map(|f| paused_by_rules(f, Some(&pending.dish_id), None))
                        .unwrap_or_default();
                    if !paused.is_empty() {
                        ui.add_space(10.0);
                        ui.label(
                            RichText::new(
                                "These devices are currently paused by network rules:",
                            )
                            .strong()
                            .color(amber())
                            .size(12.5),
                        );
                        for dev in &paused {
                            ui.label(
                                RichText::new(format!("• {}", dev.label))
                                    .color(text())
                                    .size(12.5),
                            );
                        }
                        ui.add_space(6.0);
                        if self.bypass_release_rx.is_some() {
                            ui.horizontal(|ui| {
                                ui.spinner();
                                ui.label(
                                    RichText::new("Releasing paused devices…")
                                        .color(muted())
                                        .size(12.5),
                                );
                            });
                        } else if let (Some(feed), Some(folder)) = (account, prefs_folder)
                            && outlined_button(ui, "Release paused devices first").clicked()
                        {
                            self.bypass_release_status = None;
                            let (tx, rx) = channel();
                            self.bypass_release_rx = Some(rx);
                            feed.release_rule_devices(folder.to_path_buf(), paused, tx);
                        }
                    }
                    if let Some(status) = &self.bypass_release_status {
                        ui.add_space(6.0);
                        draw_banner(ui, status);
                    }

                    ui.add_space(10.0);
                    ui.label(
                        RichText::new("Type BYPASS to confirm:")
                            .color(text())
                            .size(12.5),
                    );
                    ui.add_space(4.0);
                    ui.add(
                        egui::TextEdit::singleline(&mut self.bypass_confirm_text)
                            .desired_width(180.0)
                            .hint_text("BYPASS"),
                    );
                } else {
                    ui.label(
                        RichText::new(
                            "This turns the Starlink router and its WiFi back on. Your router may restart while the change takes effect.",
                        )
                        .color(text())
                        .size(12.5),
                    );
                }

                ui.add_space(14.0);
                let ready = !pending.enable || self.bypass_confirm_text.trim() == "BYPASS";
                ui.horizontal(|ui| {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 10.0;
                        let btn = if pending.enable {
                            "Turn on bypass mode"
                        } else {
                            "Turn off bypass mode"
                        };
                        if ui
                            .add_enabled_ui(
                                ready
                                    && self.write_rx.is_none()
                                    && self.bypass_release_rx.is_none(),
                                |ui| primary_button(ui, btn),
                            )
                            .inner
                            .clicked()
                        {
                            confirm = true;
                        }
                        if text_button(ui, "Cancel").clicked() {
                            close = true;
                        }
                    });
                });
            });

        if confirm {
            if let Some(feed) = account
                && self.write_rx.is_none()
            {
                self.write_banner = None;
                self.write_banner_target = None;
                self.write_banner_dish = None;
                self.write_banner_dish_id = None;
                self.write_banner_seen = false;
                self.write_target = Some(WriteTarget::Bypass);
                self.write_dish_id = Some(pending.dish_id.clone());
                self.write_dish_name = Some(pending.dish_name.clone());
                let (tx, rx) = channel();
                self.write_rx = Some(rx);
                feed.set_bypass_mode(
                    pending.dish_id,
                    pending.dish_name,
                    pending.router_id,
                    pending.enable,
                    tx,
                );
            }
            self.confirm_bypass = None;
            self.bypass_confirm_text.clear();
            self.bypass_release_status = None;
        } else if close || modal.should_close() {
            self.confirm_bypass = None;
            self.bypass_confirm_text.clear();
            self.bypass_release_status = None;
        }
    }
}

fn zeroize_json_array_passwords(items: &mut [Value]) {
    for item in items {
        if let Some(Value::String(pw)) = item.get_mut("password") {
            zeroize_string(pw);
        }
    }
}

fn build_pending_wifi(
    form: &WifiForm,
    dish_id: &str,
    dish_name: &str,
    router_id: &str,
) -> Result<PendingWifi, String> {
    struct PasswordsGuard(Vec<Value>);
    impl Drop for PasswordsGuard {
        fn drop(&mut self) {
            zeroize_json_array_passwords(&mut self.0);
        }
    }

    let mut current_passwords_json = PasswordsGuard(Vec::new());
    for (domain, (ssid, pw)) in &form.current_passwords {
        if let Some(key) = current_password_refusal(pw) {
            return Err(format!("\"{ssid}\": {}", wifi_refusal_message(key, &[])));
        }
        current_passwords_json.0.push(json!({
            "domain": domain,
            "ssid": ssid,
            "password": pw,
        }));
    }

    let mut summary = Vec::new();
    let (change, change_json, password_changed, subnet_changed) = match &form.action {
        WifiActionKind::Remove { domain, ssid } => {
            summary.push(format!("Remove WiFi network \"{ssid}\""));
            let c = NetworkChange::Remove {
                domain: domain.clone(),
            };
            let j = json!({ "action": "remove", "domain": domain });
            (c, j, false, false)
        }
        WifiActionKind::Add => {
            let ssid = form.ssid.trim().to_owned();
            let split = form.use_split.then(|| form.split_ssid.trim().to_owned());
            if let Some(k) = ssid_refusal(&ssid) {
                return Err(wifi_refusal_message(k, &[]));
            }
            if let Some(k) = split_ssid_refusal(&ssid, split.as_deref()) {
                return Err(wifi_refusal_message(k, &[]));
            }
            if let Some(k) = new_password_refusal(&form.new_password) {
                return Err(wifi_refusal_message(k, &[]));
            }
            summary.push(format!(
                "Add WiFi network \"{ssid}\" ({})",
                mode_label(form.mode)
            ));
            if let Some(ref s) = split {
                summary.push(format!("Separate 2.4 GHz name: \"{s}\""));
            }
            if form.hidden {
                summary.push("Hidden network name".into());
            }
            summary.push("Set WiFi password (cannot be confirmed automatically)".into());
            let opts = NetworkOptions {
                ssid: ssid.clone(),
                split_ssid: split.clone(),
                hidden: form.hidden,
                mode: form.mode,
            };
            let c = NetworkChange::Add {
                options: opts,
                password: form.new_password.clone(),
            };
            let j = json!({
                "action": "add",
                "ssid": ssid,
                "splitSsid": split,
                "hidden": form.hidden,
                "mode": form.mode,
                "password": form.new_password,
            });
            (c, j, true, false)
        }
        WifiActionKind::Edit {
            domain,
            original_ssid,
            original_subnet,
            original_split_ssid,
            original_hidden,
            original_mode,
        } => {
            let ssid = form.ssid.trim().to_owned();
            let split = form.use_split.then(|| form.split_ssid.trim().to_owned());
            if let Some(k) = ssid_refusal(&ssid) {
                return Err(wifi_refusal_message(k, &[]));
            }
            if let Some(k) = split_ssid_refusal(&ssid, split.as_deref()) {
                return Err(wifi_refusal_message(k, &[]));
            }
            if let Some(k) = new_password_refusal(&form.new_password) {
                return Err(wifi_refusal_message(k, &[]));
            }
            if ssid != *original_ssid {
                summary.push(format!("Rename \"{original_ssid}\" to \"{ssid}\""));
            }
            if split != *original_split_ssid {
                match &split {
                    Some(s) => summary.push(format!("Set 2.4 GHz name to \"{s}\"")),
                    None => summary.push("Merge 2.4 GHz back under the main network name".into()),
                }
            }
            if form.hidden != *original_hidden {
                summary.push(if form.hidden {
                    "Hide network name".into()
                } else {
                    "Show network name".into()
                });
            }
            if form.mode != *original_mode {
                summary.push(format!(
                    "Change network type from {} to {}",
                    mode_label(*original_mode),
                    mode_label(form.mode)
                ));
            }
            let subnet_opt = (!form.subnet.is_empty()).then(|| form.subnet.clone());
            let sub_changed = subnet_opt != *original_subnet && subnet_opt.is_some();
            let changed_subnet = sub_changed.then_some(subnet_opt).flatten();
            if let Some(ref sub) = changed_subnet {
                summary.push(format!("Change subnet to {sub}"));
            }
            summary.push("Apply the password you entered for this network".into());
            let opts = NetworkOptions {
                ssid: ssid.clone(),
                split_ssid: split.clone(),
                hidden: form.hidden,
                mode: form.mode,
            };
            let c = NetworkChange::Edit {
                domain: domain.clone(),
                options: opts,
                password: form.new_password.clone(),
                subnet: changed_subnet.clone(),
            };
            let mut j = json!({
                "action": "edit",
                "domain": domain,
                "ssid": ssid,
                "splitSsid": split,
                "hidden": form.hidden,
                "mode": form.mode,
                "password": form.new_password,
            });
            if let Some(sub) = changed_subnet {
                j["subnet"] = json!(sub);
            }
            (c, j, true, sub_changed)
        }
    };

    let update = json!({
        "change": change_json,
        "currentPasswords": std::mem::take(&mut current_passwords_json.0),
    });
    if let Some(key) = networks_update_refusal(&update) {
        let mut tmp = update;
        zeroize_value_passwords(&mut tmp);
        let mut chg = change;
        match &mut chg {
            NetworkChange::Edit { password, .. } | NetworkChange::Add { password, .. } => {
                zeroize_string(password);
            }
            NetworkChange::Remove { .. } => {}
        }
        return Err(wifi_refusal_message(key, &[]));
    }
    if let Err(err) =
        uplook_core::router_networks::build_networks_write(&form.opened_networks, &update)
    {
        let mut tmp = update;
        zeroize_value_passwords(&mut tmp);
        let mut chg = change;
        match &mut chg {
            NetworkChange::Edit { password, .. } | NetworkChange::Add { password, .. } => {
                zeroize_string(password);
            }
            NetworkChange::Remove { .. } => {}
        }
        return Err(wifi_refusal_message(err.key, &err.vars));
    }

    Ok(PendingWifi {
        dish_id: dish_id.to_owned(),
        dish_name: dish_name.to_owned(),
        router_id: router_id.to_owned(),
        opened_networks: form.opened_networks.clone(),
        update,
        change,
        changes_summary: summary,
        password_changed,
        subnet_changed,
    })
}

fn modal_frame() -> egui::Frame {
    egui::Frame::new()
        .fill(surface())
        .stroke(Stroke::new(1.0, outline().gamma_multiply(0.7)))
        .corner_radius(CornerRadius::same(18))
        .inner_margin(Margin::same(20))
}

/// Shared modal showing redacted debug JSON before copying to clipboard.
pub fn show_debug_modal(
    ui: &mut egui::Ui,
    debug_preview: &mut Option<String>,
    copied_note: &mut bool,
) {
    let Some(text) = debug_preview.clone() else {
        return;
    };
    let mut close = false;
    let modal = egui::Modal::new(egui::Id::unique("debug_data_preview_modal"))
        .frame(modal_frame())
        .show(ui.ctx(), |ui| {
            ui.set_width((ui.ctx().content_rect().width() - 80.0).clamp(320.0, 620.0));
            ui.label(
                RichText::new("Debug data (personal details removed)")
                    .size(16.0)
                    .strong()
                    .color(crate::look::text()),
            );
            ui.add_space(4.0);
            ui.label(
                RichText::new(
                    "Only approved technical fields from memory are included. Login, account details, address, GPS, device IDs, serial numbers, MAC and IP addresses, prefixes, ports, certificates, WiFi config, WiFi names, passwords, and device names are left out.",
                )
                .size(12.0)
                .color(muted()),
            );
            ui.add_space(8.0);
            egui::ScrollArea::vertical()
                .max_height(260.0)
                .id_salt("debug_json_scroll")
                .show(ui, |ui| {
                    let mut buf = text.clone();
                    ui.add(
                        egui::TextEdit::multiline(&mut buf)
                            .font(egui::TextStyle::Monospace)
                            .desired_width(f32::INFINITY)
                            .interactive(false),
                    );
                });
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                if *copied_note {
                    ui.label(RichText::new("Copied.").color(good()).size(12.5));
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 10.0;
                    if primary_button(ui, "Copy to clipboard").clicked() {
                        ui.ctx().copy_text(text.clone());
                        *copied_note = true;
                    }
                    if text_button(ui, "Close").clicked() {
                        close = true;
                    }
                });
            });
        });
    if close || modal.should_close() {
        *debug_preview = None;
        *copied_note = false;
    }
}
