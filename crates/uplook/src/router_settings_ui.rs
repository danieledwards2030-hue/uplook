//! Router settings page (Part 5B + 5C):
//! - Read-only router details: firmware, country, and mesh nodes with trust state.
//! - Rename a mesh node (with missing/empty/shortened list guard and confirmation).
//! - Custom DNS: up to 4 valid addresses or "Automatic (Starlink)" (available when
//!   current state is unknown or custom, disabled when already Automatic), with warning modal.
//! - Maintenance at the bottom: Reboot router (under `router-write.lock`) and Copy debug data.

use crate::account::{
    AccountFeed, MaintenanceAction, MaintenanceOutcome, RouterConfigReadOutcome, RouterConfigState,
    RouterConfigWriteOutcome,
};
use crate::debug_data::build_debug_json;
use crate::look::{
    AMBER, CRITICAL, GOOD, MUTED, OUTLINE, SURFACE, TEXT, card, fact, outlined_button,
    primary_button, status_text, text_button,
};
use eframe::egui::{self, CornerRadius, Margin, RichText, Stroke};
use serde_json::Value;
use std::sync::mpsc::{Receiver, channel};
use uplook_core::router_config::{MAX_NAMESERVERS, mesh_name_refusal, normalize_nameservers};

#[derive(Clone)]
enum Banner {
    Ok(String),
    Warn(String),
    Err(String),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum WriteTarget {
    Mesh,
    Dns,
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
    write_banner_target: Option<WriteTarget>,
    write_banner_dish: Option<String>,
    write_banner: Option<Banner>,
    write_banner_seen: bool,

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

    // Maintenance (Part 5B)
    confirm_reboot: Option<PendingReboot>,
    rx: Option<Receiver<MaintenanceOutcome>>,
    banner: Option<Banner>,
    banner_seen: bool,
    debug_preview: Option<String>,
    copied_note: bool,
    demo_mode: bool,
}

fn draw_banner(ui: &mut egui::Ui, banner: &Banner) {
    let (color, msg) = match banner {
        Banner::Ok(m) => (GOOD, m.as_str()),
        Banner::Warn(m) => (AMBER, m.as_str()),
        Banner::Err(m) => (CRITICAL, m.as_str()),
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

    fn clear_dish_drafts(&mut self) {
        self.confirm_reboot = None;
        self.confirm_mesh = None;
        self.confirm_dns = None;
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
                    }
                    if target == Some(WriteTarget::Mesh) {
                        self.editing_mesh_id = None;
                        self.draft_mesh_name.clear();
                    }
                    self.write_banner_dish = Some(dish_name.clone());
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
                    self.write_banner = Some(Banner::Warn(format!("{dish_name}: {message}")));
                }
                RouterConfigWriteOutcome::Refused {
                    dish_id,
                    dish_name,
                    message,
                } => {
                    let label = if dish_name.is_empty() {
                        dish_id
                    } else {
                        dish_name
                    };
                    self.write_banner_dish = Some(label.clone());
                    self.write_banner = Some(Banner::Err(format!("{label}: {message}")));
                }
                RouterConfigWriteOutcome::DishSwitched { dish_id, dish_name } => {
                    let label = if dish_name.is_empty() {
                        dish_id
                    } else {
                        dish_name
                    };
                    self.write_banner_dish = Some(label.clone());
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
        account: Option<&AccountFeed>,
    ) {
        if self.dish_id.as_deref() != dish_id {
            self.switch_dish(dish_id, dish_name);
        } else {
            self.dish_name = dish_name.to_owned();
        }
        self.poll_background();

        // Read `wifiGetConfig` once when the page opens (no polling).
        if self.needs_initial_read
            && signed_in
            && !login_expired
            && !router_bypass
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

        let is_bypass = router_bypass || self.loaded.as_ref().is_some_and(|c| c.bypass_mode);
        let can_write = signed_in
            && !login_expired
            && !is_bypass
            && dish_off_reason.is_none()
            && router_id.is_some()
            && dish_id.is_some()
            && self.write_rx.is_none()
            && self.rx.is_none();

        let banner_is_other_dish = self
            .write_banner_dish
            .as_deref()
            .is_some_and(|d| d != self.dish_name);

        egui::ScrollArea::vertical()
            .id_salt("router_settings_scroll")
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        RichText::new(format!("Router settings — {}", self.dish_name))
                            .size(18.0)
                            .strong()
                            .color(TEXT),
                    );
                    if self.read_rx.is_some() {
                        ui.add_space(6.0);
                        ui.spinner();
                        ui.label(RichText::new("Reading settings…").color(MUTED).size(12.5));
                    }
                });
                ui.add_space(6.0);

                if login_expired {
                    status_text(
                        ui,
                        AMBER,
                        "Your Starlink login expired. Sign in again to manage router settings.",
                    );
                    ui.add_space(10.0);
                } else if self.demo_mode {
                    status_text(
                        ui,
                        AMBER,
                        "Demo mode — showing sample router settings. Changes are disabled because demo mode contacts nothing on the network.",
                    );
                    ui.add_space(10.0);
                } else if !signed_in {
                    status_text(
                        ui,
                        MUTED,
                        "Sign in to your Starlink account to view or change router settings.",
                    );
                    ui.add_space(10.0);
                } else if is_bypass {
                    status_text(
                        ui,
                        AMBER,
                        "This router is in bypass mode, so Starlink router settings (mesh names, custom DNS, and reboot) do not apply here.",
                    );
                    ui.add_space(10.0);
                } else if let Some(why) = dish_off_reason {
                    status_text(
                        ui,
                        AMBER,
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
                    status_text(ui, AMBER, err);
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
                    fact(ui, "Firmware", fw, TEXT);
                    fact(ui, "Country", country, TEXT);
                    if router_id.is_none() && signed_in && !login_expired && !is_bypass {
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new(
                                "Main router is not known yet. Open Network or wait for the next check.",
                            )
                            .color(MUTED)
                            .size(12.0),
                        );
                    }
                });

                ui.add_space(14.0);

                // 2. Mesh nodes (read-only trust state + rename).
                card(ui, "Mesh nodes", |ui| {
                    if self.write_target == Some(WriteTarget::Mesh) {
                        if waiting_lock {
                            ui.horizontal(|ui| {
                                ui.spinner();
                                ui.label(
                                    RichText::new("Waiting for a rule to finish…").color(AMBER),
                                );
                            });
                            ui.add_space(6.0);
                        } else if self.write_rx.is_some() {
                            ui.horizontal(|ui| {
                                ui.spinner();
                                ui.label(RichText::new("Saving mesh node name…").color(MUTED));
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
                                        .color(MUTED)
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
                                                .color(TEXT)
                                                .size(13.5),
                                        );
                                        let trust_color = match node.auth_label.as_str() {
                                            "Trusted" => GOOD,
                                            "Not trusted" => CRITICAL,
                                            "New (not yet trusted)" => AMBER,
                                            _ => MUTED,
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
                                                RichText::new(err).color(CRITICAL).size(12.0),
                                            );
                                        }
                                    }
                                    ui.add_space(6.0);
                                }
                            }
                        } else {
                            ui.label(
                                RichText::new("Unknown — your router did not list its mesh nodes.")
                                    .color(MUTED)
                                    .size(12.5),
                            );
                        }
                    } else if self.read_rx.is_some() {
                        ui.label(RichText::new("Loading mesh nodes…").color(MUTED).size(12.5));
                    } else {
                        ui.label(RichText::new("Unknown").color(MUTED).size(12.5));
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
                    fact(ui, "Current setting", &current_label, TEXT);
                    ui.add_space(6.0);

                    if self.write_target == Some(WriteTarget::Dns) {
                        if waiting_lock {
                            ui.horizontal(|ui| {
                                ui.spinner();
                                ui.label(
                                    RichText::new("Waiting for a rule to finish…").color(AMBER),
                                );
                            });
                            ui.add_space(6.0);
                        } else if self.write_rx.is_some() {
                            ui.horizontal(|ui| {
                                ui.spinner();
                                ui.label(RichText::new("Saving DNS setting…").color(MUTED));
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
                                            .color(MUTED)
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
                            ui.label(RichText::new(err).color(CRITICAL).size(12.0));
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

                // 4. Maintenance at the bottom, away from everyday settings.
                card(ui, "Maintenance", |ui| {
                    if self.rx.is_some() {
                        if waiting_lock {
                            ui.horizontal(|ui| {
                                ui.spinner();
                                ui.label(
                                    RichText::new("Waiting for a rule to finish…").color(AMBER),
                                );
                            });
                            ui.add_space(6.0);
                        } else {
                            ui.horizontal(|ui| {
                                ui.spinner();
                                ui.label(RichText::new("Sending router command…").color(MUTED));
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
                        .color(MUTED)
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
                        ui.label(RichText::new(title).size(17.0).strong().color(TEXT));
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new(format!("Dish: {}", pending.dish_name))
                                .size(12.5)
                                .color(MUTED),
                        );
                        ui.add_space(8.0);
                        if let Some(msg) = &pending.missing_message {
                            ui.label(RichText::new(msg).color(AMBER).size(13.0));
                        } else {
                            ui.label(
                                RichText::new(format!(
                                    "\"{}\" will be renamed to \"{}\".",
                                    pending.old_name, pending.new_name
                                ))
                                .color(TEXT)
                                .size(13.0),
                            );
                            ui.add_space(4.0);
                            ui.label(
                                RichText::new("Every other mesh node will be sent back unchanged.")
                                    .color(MUTED)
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
                                            self.write_banner_seen = false;
                                            self.write_target = Some(WriteTarget::Mesh);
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
                        ui.label(RichText::new(title).size(17.0).strong().color(TEXT));
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new(format!("Dish: {}", pending.dish_name))
                                .size(12.5)
                                .color(MUTED),
                        );
                        ui.add_space(8.0);
                        if pending.nameservers.is_empty() {
                            ui.label(
                                RichText::new("Custom DNS will be turned off and your router will use Starlink's DNS.")
                                    .color(TEXT)
                                    .size(13.0),
                            );
                        } else {
                            ui.label(
                                RichText::new("Exact DNS addresses to save:")
                                    .color(MUTED)
                                    .size(12.5),
                            );
                            ui.add_space(4.0);
                            for addr in &pending.nameservers {
                                ui.label(RichText::new(addr).monospace().strong().color(TEXT));
                            }
                            ui.add_space(8.0);
                            ui.label(
                                RichText::new(
                                    "A wrong DNS address can stop websites loading for everyone on this router. You can switch back from Uplook using another internet connection, such as a phone hotspot.",
                                )
                                .color(AMBER)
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
                                    self.write_banner_seen = false;
                                    self.write_target = Some(WriteTarget::Dns);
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
                                .color(TEXT),
                        );
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new(format!("Dish: {}", pending.dish_name))
                                .size(12.5)
                                .color(MUTED),
                        );
                        ui.add_space(8.0);
                        ui.label(
                            RichText::new(
                                "WiFi and wired internet stop for about 1 to 2 minutes while the router restarts.",
                            )
                            .color(AMBER)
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
}

fn modal_frame() -> egui::Frame {
    egui::Frame::new()
        .fill(SURFACE)
        .stroke(Stroke::new(1.0, OUTLINE.gamma_multiply(0.7)))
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
                    .color(TEXT),
            );
            ui.add_space(4.0);
            ui.label(
                RichText::new(
                    "Only approved technical fields from memory are included. Login, account details, address, GPS, device IDs, serial numbers, MAC and IP addresses, prefixes, ports, certificates, WiFi config, WiFi names, passwords, and device names are left out.",
                )
                .size(12.0)
                .color(MUTED),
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
                    ui.label(RichText::new("Copied.").color(GOOD).size(12.5));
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
