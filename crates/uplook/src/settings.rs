//! Settings page: account & plan, notifications, background recording, and about.
//! No empty or "coming soon" sections.

use crate::alerts::Alerts;
use crate::look::{
    AMBER, CRITICAL, GOOD, MUTED, OUTLINE, SURFACE, TEXT, card, fact, outlined_button,
    primary_button, sample_data_note, status_text, time_since,
};
use eframe::egui::{self, CornerRadius, Margin, RichText, Stroke};
use std::path::PathBuf;
use uplook_cloud::ServiceLine;
use uplook_recorder::{Report, Store, autostart};

pub enum SettingsAction {
    None,
    OpenPlan,
    SignOutConfirmed,
}

#[derive(Default)]
pub struct Settings {
    confirm_signout: bool,
    recorder_problem: Option<String>,
    folder: Option<PathBuf>,
    report: Report,
    running: bool,
    checked_ms: Option<f64>,
}

impl Settings {
    pub fn new() -> Self {
        Self {
            folder: uplook_recorder::folder().ok(),
            ..Self::default()
        }
    }

    fn refresh_recorder(&mut self) {
        let now = crate::feed::now_ms();
        if self.checked_ms.is_some_and(|at| now - at < 10_000.0) {
            return;
        }
        self.checked_ms = Some(now);
        let Some(folder) = &self.folder else {
            return;
        };
        if let Ok(store) = Store::open(folder) {
            self.report = Report::read(&store);
        }
        self.running = uplook_recorder::is_running(folder);
    }

    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        signed_in: bool,
        login_expired: bool,
        dish_name: Option<&str>,
        plan: Option<&ServiceLine>,
        alerts: &mut Alerts,
    ) -> SettingsAction {
        self.refresh_recorder();
        let mut action = SettingsAction::None;

        egui::ScrollArea::vertical().show(ui, |ui| {
            if !signed_in && !login_expired {
                sample_data_note(ui);
                ui.add_space(10.0);
            }

            // Account & plan
            card(ui, "Account & plan", |ui| {
                if signed_in {
                    if let Some(name) = dish_name {
                        fact(ui, "Active dish", name, TEXT);
                    }
                    let plan_name = plan
                        .and_then(|l| {
                            l.plan["subscription"]["productDescription"]
                                .as_str()
                                .or_else(|| l.plan["displayName"].as_str())
                        })
                        .unwrap_or("Loading…");
                    fact(ui, "Plan", plan_name, TEXT);
                    ui.add_space(8.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing.x = 10.0;
                        if primary_button(ui, "Open plan").clicked() {
                            action = SettingsAction::OpenPlan;
                        }
                        if outlined_button(ui, "Sign out").clicked() {
                            self.confirm_signout = true;
                        }
                    });
                } else if login_expired {
                    ui.label(
                        RichText::new(
                            "Your Starlink login has expired and background recording has stopped. \
                             Use Sign in again in the top bar to reconnect.",
                        )
                        .color(AMBER)
                        .size(13.0),
                    );
                } else {
                    ui.label(
                        RichText::new(
                            "You are viewing sample data. Use Sign in in the top bar to connect \
                             your Starlink account and view your plan.",
                        )
                        .color(MUTED)
                        .size(13.0),
                    );
                }
            });

            ui.add_space(12.0);

            // Notifications (shared state with Alerts modal)
            card(ui, "Notifications", |ui| {
                let ns = alerts.notification_state();
                let deliverable = ns.deliverable;
                let reason = ns.reason.clone();
                let mut enabled = ns.requested();
                ui.add_enabled_ui(deliverable, |ui| {
                    if ui
                        .checkbox(
                            &mut enabled,
                            "Show system notifications for important alerts and outages",
                        )
                        .changed()
                    {
                        alerts.set_notifications_enabled(enabled);
                    }
                });
                let note = if !deliverable {
                    reason
                        .as_deref()
                        .unwrap_or("System notifications are not available on this OS.")
                } else {
                    "Shared with the alert bell. Notifications are throttled per alert across both the app and background recorder."
                };
                ui.add_space(4.0);
                ui.label(RichText::new(note).color(MUTED).size(12.0));
            });

            ui.add_space(12.0);

            // Background recording
            card(ui, "Background recording", |ui| {
                let Some(folder) = self.folder.clone() else {
                    ui.label(
                        RichText::new("This system names no folder to keep history in.")
                            .color(MUTED),
                    );
                    return;
                };
                if !autostart::SUPPORTED {
                    ui.label(
                        RichText::new("Recording in the background is not set up for this system yet.")
                            .color(MUTED),
                    );
                    return;
                }
                let mut on = !autostart::is_off(&folder);
                if ui
                    .checkbox(
                        &mut on,
                        "Record while the app is closed, starting when you log in",
                    )
                    .changed()
                {
                    let res = if on {
                        autostart::turn_on(&folder)
                    } else {
                        autostart::turn_off(&folder)
                    };
                    self.recorder_problem = res.err();
                    self.checked_ms = None;
                }
                if let Some(problem) = &self.recorder_problem {
                    ui.label(RichText::new(problem).color(CRITICAL).size(12.5));
                }
                let read = self
                    .report
                    .last_read_ms
                    .map_or("Nothing saved yet".into(), |at| {
                        format!("Last saved {}", time_since(at))
                    });
                let (color, text) = match (&self.report.problem, self.running) {
                    _ if !on => (MUTED, format!("Off  ·  {read}")),
                    _ if login_expired => (AMBER, format!("Stopped (login expired)  ·  {read}")),
                    (Some(problem), _) => (AMBER, format!("{problem}  ·  {read}")),
                    (None, true) => (GOOD, format!("Recording  ·  {read}")),
                    (None, false) => (AMBER, format!("Not running  ·  {read}")),
                };
                ui.add_space(4.0);
                status_text(ui, color, &text);
            });

            ui.add_space(12.0);

            // About
            card(ui, "About", |ui| {
                fact(ui, "App", "Uplook 0.1.0", TEXT);
                ui.add_space(4.0);
                ui.label(
                    RichText::new(
                        "Unofficial desktop monitor for Starlink. Not affiliated with SpaceX or Starlink.",
                    )
                    .color(MUTED)
                    .size(12.5),
                );
            });
        });

        if self.confirm_signout {
            let mut close = false;
            let modal = egui::Modal::new(egui::Id::unique("confirm_signout"))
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
                        RichText::new("Sign out of Starlink?")
                            .size(18.0)
                            .strong()
                            .color(TEXT),
                    );
                    ui.add_space(8.0);
                    ui.label(
                        RichText::new(
                            "Signing out stops background recording and removes your saved login \
                             from this computer. Your recorded history stays on disk.",
                        )
                        .color(TEXT)
                        .size(13.0),
                    );
                    ui.add_space(16.0);
                    ui.horizontal(|ui| {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.spacing_mut().item_spacing.x = 10.0;
                            if ui
                                .add(
                                    egui::Button::new(
                                        RichText::new("Sign out")
                                            .size(12.5)
                                            .strong()
                                            .color(egui::Color32::from_rgb(20, 20, 22)),
                                    )
                                    .fill(CRITICAL)
                                    .stroke(Stroke::NONE)
                                    .corner_radius(CornerRadius::same(99)),
                                )
                                .on_hover_cursor(egui::CursorIcon::PointingHand)
                                .clicked()
                            {
                                action = SettingsAction::SignOutConfirmed;
                                close = true;
                            }
                            if outlined_button(ui, "Cancel").clicked() {
                                close = true;
                            }
                        });
                    });
                });
            if close || modal.should_close() {
                self.confirm_signout = false;
            }
        }

        action
    }
}
