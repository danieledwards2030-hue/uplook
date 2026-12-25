//! Router settings page (Part 5B shell: read-only router info already in memory, plus
//! Maintenance — Reboot router under `router-write.lock` — and Copy debug data preview).
//! Part 5C will add `wifiGetConfig`, mesh node renaming, and custom DNS here.

use crate::account::{AccountFeed, MaintenanceAction, MaintenanceOutcome};
use crate::debug_data::build_debug_json;
use crate::look::{
    AMBER, CRITICAL, GOOD, MUTED, OUTLINE, SURFACE, TEXT, card, fact, outlined_button,
    primary_button, status_text, text_button,
};
use eframe::egui::{self, CornerRadius, Margin, RichText, Stroke};
use serde_json::Value;
use std::sync::mpsc::{Receiver, channel};

#[derive(Clone)]
enum Banner {
    Ok(String),
    Warn(String),
    Err(String),
}

#[derive(Clone)]
struct PendingConfirm {
    dish_id: String,
    dish_name: String,
    router_id: String,
}

#[derive(Default)]
pub struct RouterSettingsPage {
    dish_id: Option<String>,
    dish_name: String,
    confirm_reboot: Option<PendingConfirm>,
    rx: Option<Receiver<MaintenanceOutcome>>,
    banner: Option<Banner>,
    banner_seen: bool,
    debug_preview: Option<String>,
    copied_note: bool,
}

impl RouterSettingsPage {
    pub fn on_open(&mut self, dish_id: Option<&str>, dish_name: &str) {
        let same_dish = self.dish_id.as_deref() == dish_id;
        self.dish_id = dish_id.map(str::to_owned);
        self.dish_name = dish_name.to_owned();
        if !same_dish {
            self.confirm_reboot = None;
            self.debug_preview = None;
            self.copied_note = false;
        }
        // Keep any unseen banner (or a banner from a switch while still on the page).
        // Clear only when reopening the page with an already-seen banner.
        if self.banner_seen && self.rx.is_none() {
            self.banner = None;
            self.banner_seen = false;
        }
    }

    pub fn poll_background(&mut self) {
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

    pub fn is_busy(&self) -> bool {
        self.rx.is_some()
    }

    pub fn last_banner_text(&self) -> Option<&str> {
        match &self.banner {
            Some(Banner::Ok(s) | Banner::Warn(s) | Banner::Err(s)) => Some(s.as_str()),
            None => None,
        }
    }

    pub fn trigger_fake_reboot(
        &mut self,
        account: &AccountFeed,
        dish_id: &str,
        dish_name: &str,
        router_id: &str,
    ) {
        if self.rx.is_none() {
            self.banner = None;
            self.banner_seen = false;
            let (tx, rx) = channel();
            self.rx = Some(rx);
            account.run_maintenance(
                dish_id.to_owned(),
                dish_name.to_owned(),
                MaintenanceAction::RebootRouter {
                    router_id: router_id.to_owned(),
                },
                None,
                tx,
            );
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
        self.confirm_reboot = None;
        self.debug_preview = None;
        self.copied_note = false;
        // Keep `banner` (with its dish name) visible across dish switches until the user
        // leaves the page or starts another action.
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

        egui::ScrollArea::vertical().show(ui, |ui| {
            ui.label(
                RichText::new(format!("Router settings — {}", self.dish_name))
                    .size(18.0)
                    .strong()
                    .color(TEXT),
            );
            ui.add_space(6.0);

            if login_expired {
                status_text(
                    ui,
                    AMBER,
                    "Your Starlink login expired. Sign in again to manage router settings.",
                );
                ui.add_space(10.0);
            } else if !signed_in {
                status_text(
                    ui,
                    MUTED,
                    "Sign in to your Starlink account to view router details or reboot your router.",
                );
                ui.add_space(10.0);
            } else if let Some(why) = dish_off_reason {
                status_text(
                    ui,
                    AMBER,
                    &format!(
                        "Router actions are disabled: {why} Uplook never saves actions to send later."
                    ),
                );
                ui.add_space(10.0);
            }

            if waiting_lock {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(RichText::new("Waiting for a rule to finish…").color(AMBER));
                });
                ui.add_space(10.0);
            } else if self.rx.is_some() {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(RichText::new("Sending router command…").color(MUTED));
                });
                ui.add_space(10.0);
            }

            if let Some(banner) = &self.banner {
                self.banner_seen = true;
                let (color, msg) = match banner {
                    Banner::Ok(m) => (GOOD, m.as_str()),
                    Banner::Warn(m) => (AMBER, m.as_str()),
                    Banner::Err(m) => (CRITICAL, m.as_str()),
                };
                status_text(ui, color, msg);
                ui.add_space(10.0);
            }

            // Read-only router overview from data already in memory (5C adds config controls).
            card(ui, "Router details", |ui| {
                let fw = router_status
                    .and_then(|s| s["deviceInfo"]["softwareVersion"].as_str())
                    .unwrap_or("Open Network to read");
                let country = router_status
                    .and_then(|s| s["deviceInfo"]["countryCode"].as_str())
                    .unwrap_or("—");
                fact(ui, "Firmware", fw, TEXT);
                fact(ui, "Country", country, TEXT);
                if router_id.is_none() && signed_in && !login_expired {
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new("Main router is not known yet. Open Network or wait for the next check.")
                            .color(MUTED)
                            .size(12.0),
                    );
                }
            });

            ui.add_space(20.0);

            // Maintenance at the bottom, away from everyday settings.
            card(ui, "Maintenance", |ui| {
                ui.label(
                    RichText::new(
                        "Rebooting the router interrupts WiFi and wired internet. \
                         Copy debug data uses only information already in memory and removes personal details.",
                    )
                    .color(MUTED)
                    .size(12.5),
                );
                ui.add_space(10.0);
                let can_reboot = signed_in
                    && !login_expired
                    && dish_off_reason.is_none()
                    && router_id.is_some()
                    && dish_id.is_some()
                    && self.rx.is_none();
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 10.0;
                    ui.add_enabled_ui(can_reboot, |ui| {
                        if outlined_button(ui, "Reboot router").clicked()
                            && let (Some(did), Some(rid)) = (dish_id, router_id)
                        {
                            self.confirm_reboot = Some(PendingConfirm {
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

        // Confirmation modal (Rule 6: close if dish changes).
        if let Some(pending) = self.confirm_reboot.clone() {
            if self.dish_id.as_deref() != Some(pending.dish_id.as_str()) {
                self.confirm_reboot = None;
                return;
            }
            let mut close = false;
            let modal = egui::Modal::new(egui::Id::unique("confirm_router_reboot"))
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

        // Redacted debug data preview modal.
        show_debug_modal(ui, &mut self.debug_preview, &mut self.copied_note);
    }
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
        .frame(
            egui::Frame::new()
                .fill(SURFACE)
                .stroke(Stroke::new(1.0, OUTLINE.gamma_multiply(0.7)))
                .corner_radius(CornerRadius::same(18))
                .inner_margin(Margin::same(20)),
        )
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
